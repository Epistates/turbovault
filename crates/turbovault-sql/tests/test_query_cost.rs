//! What one `query_frontmatter_sql` call can cost is bounded: an expression
//! too deep for GlueSQL's recursion is refused before it is parsed, the
//! functions that make rows or text out of nothing are refused, and a
//! result past the row cap is never built in full.
//!
//! The deep cases run in a child process, so a regression fails the test
//! instead of aborting the test run with a stack overflow.

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use turbovault_core::{ServerConfig, VaultConfig};
use turbovault_sql::{FrontmatterSqlEngine, MAX_RESULT_ROWS, MAX_SQL_EXPRESSION_DEPTH};
use turbovault_vault::VaultManager;

async fn engine(notes: usize) -> (TempDir, FrontmatterSqlEngine) {
    let temp = TempDir::new().unwrap();
    for i in 0..notes {
        std::fs::write(
            temp.path().join(format!("note{i}.md")),
            format!("---\nstatus: draft\nrank: {i}\n---\n# Note {i}\n"),
        )
        .unwrap();
    }
    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("sql", temp.path()).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (temp, FrontmatterSqlEngine::new(manager))
}

/// The SQL for one deep case.
fn deep_sql(shape: &str, terms: usize) -> String {
    match shape {
        "sum" => format!("SELECT 1{} AS total", " + 1".repeat(terms)),
        "or" => {
            let conditions: Vec<String> = (0..=terms).map(|i| format!("status = 'x{i}'")).collect();
            format!("SELECT path FROM files WHERE {}", conditions.join(" OR "))
        }
        _ => format!(
            "SELECT {}1{} AS total",
            "(".repeat(terms),
            ")".repeat(terms)
        ),
    }
}

/// Runs in the child only: one query, then what it returned.
#[test]
fn child() {
    let (Ok(shape), Ok(terms)) = (
        std::env::var("SQL_COST_SHAPE"),
        std::env::var("SQL_COST_TERMS"),
    ) else {
        return;
    };
    let sql = deep_sql(&shape, terms.parse().unwrap());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let outcome = runtime.block_on(async {
        let (_temp, engine) = engine(2).await;
        engine
            .query(&sql)
            .await
            .map(|value| value["result"]["rows"].to_string())
            .map_err(|error| error.to_string())
    });
    println!("OUTCOME {outcome:?}");
}

fn query_in_child(shape: &str, terms: usize) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--nocapture", "--test-threads=1"])
        .env("SQL_COST_SHAPE", shape)
        .env("SQL_COST_TERMS", terms.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{shape} x {terms}: the child died ({:?}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .split("OUTCOME ")
        .nth(1)
        .map(|rest| rest.lines().next().unwrap_or_default().to_string())
        .expect("the child reported an outcome")
}

#[test]
fn an_expression_past_the_depth_limit_is_refused() {
    for shape in ["sum", "or", "parens"] {
        for terms in [200, 1_000, 100_000] {
            let outcome = query_in_child(shape, terms);
            assert!(
                outcome.starts_with("Err(") && outcome.contains("levels deep"),
                "{shape} x {terms}: {outcome}"
            );
        }
    }
}

#[test]
fn an_expression_at_the_depth_limit_is_answered() {
    let outcome = query_in_child("sum", MAX_SQL_EXPRESSION_DEPTH);
    assert!(
        outcome.contains(&format!(":{}", MAX_SQL_EXPRESSION_DEPTH + 1)),
        "{outcome}"
    );
    // Each condition is two operators, `=` and `OR`, as the bound counts.
    let outcome = query_in_child("or", MAX_SQL_EXPRESSION_DEPTH / 2 - 1);
    assert!(outcome.starts_with("Ok("), "{outcome}");
    let outcome = query_in_child("parens", 30);
    assert!(outcome.starts_with("Ok("), "{outcome}");
}

#[tokio::test]
async fn functions_that_make_output_from_nothing_are_refused() {
    let (_temp, engine) = engine(2).await;
    for sql in [
        "SELECT * FROM SERIES(1600000)",
        "SELECT a.N FROM SERIES(1200) a JOIN SERIES(1200) b",
        "SELECT REPEAT('x', 100000000) AS s",
        "SELECT REPEAT('x', -1) AS s",
        "SELECT LPAD('a', 5, '') AS s",
        "select rpad(path, 100000000) from files",
    ] {
        let error = engine.query(sql).await.expect_err(sql).to_string();
        assert!(error.contains("not available"), "{sql}: {error}");
    }
    // The names are fine as names.
    let result = engine
        .query("SELECT path AS repeat FROM files ORDER BY repeat")
        .await
        .unwrap();
    assert_eq!(result["result"]["rows"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_result_past_the_cap_is_not_built_in_full() {
    // 40 notes joined with themselves twice is 64,000 rows; only the first
    // thousand and one are made.
    let (_temp, engine) = engine(40).await;
    let started = Instant::now();
    let result = engine
        .query("SELECT a.path FROM files a JOIN files b JOIN files c")
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        result["result"]["rows"].as_array().unwrap().len(),
        MAX_RESULT_ROWS
    );
    assert_eq!(result["result"]["truncated"], true);
}

#[tokio::test]
async fn a_query_keeps_its_own_smaller_limit() {
    let (_temp, engine) = engine(40).await;
    let result = engine
        .query("SELECT path FROM files ORDER BY rank LIMIT 5")
        .await
        .unwrap();
    assert_eq!(result["result"]["rows"].as_array().unwrap().len(), 5);
    assert!(result["result"].get("truncated").is_none());

    let result = engine
        .query("SELECT a.path FROM files a JOIN files b LIMIT 5000")
        .await
        .unwrap();
    assert_eq!(
        result["result"]["rows"].as_array().unwrap().len(),
        MAX_RESULT_ROWS
    );
    assert_eq!(result["result"]["truncated"], true);

    let error = engine
        .query("SELECT path FROM files LIMIT 2 + 3")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("LIMIT"), "{error}");
}
