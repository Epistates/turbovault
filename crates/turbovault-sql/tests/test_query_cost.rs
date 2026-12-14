//! What one `query_frontmatter_sql` call can cost is bounded: an expression
//! too deep for GlueSQL's recursion is refused before it is parsed, the
//! functions that make rows or text out of nothing are held to a limit, and
//! a result past the row cap is never built in full.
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
                outcome.starts_with("Err(")
                    && (outcome.contains("levels deep")
                        || (terms == 100_000 && outcome.contains("64 KiB"))),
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
async fn functions_that_make_output_past_their_limit_are_refused() {
    let (_temp, engine) = engine(2).await;
    for (sql, limit) in [
        ("SELECT * FROM SERIES(1600000)", "at most 1000 rows"),
        (
            "SELECT a.N FROM SERIES(1200) a JOIN SERIES(5) b",
            "at most 1000 rows",
        ),
        ("SELECT * FROM SERIES(999 + 2)", "at most 1000 rows"),
        (
            "SELECT REPEAT('x', 100000000) AS s",
            "at most 10000 characters",
        ),
        ("SELECT REPEAT('x', -1) AS s", "a count of 0 or more"),
        // The length counts, not only the count.
        (
            "SELECT REPEAT('abcdef', 2000) AS s",
            "at most 10000 characters",
        ),
        (
            "SELECT LPAD('a', 5, '') AS s",
            "a fill of at least one character",
        ),
        (
            "select rpad(path, 100000000) from files",
            "at most 10000 characters",
        ),
        // Computed arguments are held to the limit as literals are.
        (
            "SELECT REPEAT(path, rank * 100000) AS s FROM files WHERE rank = 1",
            "at most 10000 characters",
        ),
        (
            "SELECT REPEAT(REPEAT('ab', 100), 100) AS s",
            "at most 10000 characters",
        ),
        (
            "SELECT REPEAT(REPEAT(REPEAT('a', 2), 2), 2) AS s",
            "more than 2 deep",
        ),
    ] {
        let error = engine.query(sql).await.expect_err(sql).to_string();
        assert!(error.contains(limit), "{sql}: {error}");
        assert!(error.contains("query_frontmatter_sql"), "{sql}: {error}");
        assert!(!error.contains("turbovault limit"), "{sql}: {error}");
    }
}

#[tokio::test]
async fn functions_within_their_limit_still_work() {
    let (_temp, engine) = engine(2).await;
    let rows = |value: serde_json::Value| value["result"]["rows"].clone();

    let result = engine.query("SELECT N FROM SERIES(3)").await.unwrap();
    assert_eq!(rows(result).as_array().unwrap().len(), 3);
    let result = engine.query("SELECT N FROM SERIES(1 + 2)").await.unwrap();
    assert_eq!(rows(result).as_array().unwrap().len(), 3);

    let result = engine
        .query(
            "SELECT REPEAT('-', 3) AS bar, LPAD('7', 3, '0') AS padded, RPAD('ab', 4) AS wide, \
             REPEAT(REPEAT('ab', 2), 2) AS nested",
        )
        .await
        .unwrap();
    let row = &rows(result)[0];
    assert_eq!(row["bar"], "---", "{row}");
    assert_eq!(row["padded"], "007", "{row}");
    assert_eq!(row["wide"], "ab  ", "{row}");
    assert_eq!(row["nested"], "abababab", "{row}");

    // Computed from a column, under the limit.
    let result = engine
        .query("SELECT REPEAT('x', rank + 1) AS s FROM files ORDER BY rank")
        .await
        .unwrap();
    assert_eq!(rows(result)[1]["s"], "xx");

    // NULL stays NULL, as before.
    let result = engine
        .query("SELECT REPEAT(NULL, 2) AS s, LPAD('a', NULL) AS p")
        .await
        .unwrap();
    assert!(rows(result)[0]["s"].is_null());

    // The names are fine as names.
    let result = engine
        .query("SELECT path AS repeat FROM files ORDER BY repeat")
        .await
        .unwrap();
    assert_eq!(rows(result).as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_query_the_sql_engine_panics_on_is_an_error() {
    let (_temp, engine) = engine(2).await;
    // GlueSQL cuts text by bytes, inside the `é`.
    let error = engine
        .query("SELECT LPAD('héllo', 2) AS p")
        .await
        .expect_err("cut inside a character")
        .to_string();
    assert!(error.contains("inside the SQL engine"), "{error}");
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
