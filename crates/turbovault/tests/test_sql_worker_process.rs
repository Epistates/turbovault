//! The CLI's SQL worker process runs end to end.
//!
//! `query_frontmatter_sql` runs in a child of the server's own executable
//! when the CLI starts the server (`--internal-sql-worker`, private pipes,
//! an empty environment). Nothing started the real binary, so the spawn, the
//! worker cap, the output limit and the kill on timeout had no test. Each
//! test here starts the real `turbovault` over stdio, makes a small vault,
//! and calls the tool over the wire.

#![cfg(feature = "sql")]

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp_client::Client;
use turbomcp_transport::child_process::{ChildProcessConfig, ChildProcessTransport};

/// A server over stdio, with the temp dirs it needs kept alive.
struct Server {
    client: Client<ChildProcessTransport>,
    /// Unique to this server, so its process can be found by command line.
    config_path: String,
    _dirs: (TempDir, TempDir),
}

async fn start_server() -> Server {
    let vault = TempDir::new().expect("vault tempdir");
    for (name, status, priority) in [("alpha", "draft", 5), ("beta", "done", 3)] {
        std::fs::write(
            vault.path().join(format!("{name}.md")),
            format!("---\nstatus: {status}\npriority: {priority}\ntags: [seed]\n---\n# {name}\n"),
        )
        .expect("write note");
    }

    // The config lives outside the vault, and the cache is the test's own,
    // so a run never touches the shared cache of the person running it.
    let cfg_dir = TempDir::new().expect("config tempdir");
    let config_path = cfg_dir.path().join("turbovault.yaml");
    let yaml = format!(
        "vaults:\n  - name: sqlvault\n    path: {}\n    is_default: true\n",
        vault.path().display()
    );
    std::fs::write(&config_path, yaml).expect("write config yaml");
    let config_path = config_path.display().to_string();

    let client = Client::new(ChildProcessTransport::new(ChildProcessConfig {
        command: env!("CARGO_BIN_EXE_turbovault").to_string(),
        args: vec!["--config".to_string(), config_path.clone()],
        environment: Some(vec![(
            "XDG_CACHE_HOME".to_string(),
            cfg_dir.path().join("cache").display().to_string(),
        )]),
        kill_on_drop: true,
        ..Default::default()
    }));
    client
        .initialize()
        .await
        .expect("MCP initialize handshake over stdio");
    Server {
        client,
        config_path,
        _dirs: (vault, cfg_dir),
    }
}

impl Server {
    /// Run `sql` and return the tool's answer, or its error text.
    async fn sql(&self, sql: &str) -> Result<Value, String> {
        let args = HashMap::from([("sql".to_string(), json!(sql))]);
        let result = self
            .client
            .call_tool("query_frontmatter_sql", Some(args), None)
            .await
            .map_err(|e| e.to_string())?;
        let value = serde_json::to_value(&result).expect("serialize CallToolResult");
        let text = value["content"]
            .as_array()
            .and_then(|blocks| blocks.iter().find_map(|b| b["text"].as_str()))
            .unwrap_or_default()
            .to_string();
        if result.is_error == Some(true) {
            return Err(text);
        }
        match value.get("structuredContent") {
            Some(structured) if !structured.is_null() => Ok(structured.clone()),
            _ => Ok(serde_json::from_str(&text).expect("tool text content is JSON")),
        }
    }

    /// The pids of this server's processes: the server first, then its
    /// children. `None` where `pgrep` is missing or can't see them.
    fn processes(&self) -> Option<(String, Vec<String>)> {
        let pgrep = |args: &[&str]| -> Option<Vec<String>> {
            let output = std::process::Command::new("pgrep")
                .args(args)
                .output()
                .ok()?;
            Some(
                String::from_utf8_lossy(&output.stdout)
                    .split_whitespace()
                    .map(str::to_string)
                    .collect(),
            )
        };
        let pids = pgrep(&["-f", &self.config_path])?;
        let [server] = pids.as_slice() else {
            return None;
        };
        let children = pgrep(&["-P", server])?;
        Some((server.clone(), children))
    }
}

/// SQL that no limit shortens: a count over a cross join of four 1,000 row
/// series has a trillion rows to visit and nothing for `LIMIT` to cut.
const SLOW_SQL: &str = "SELECT COUNT(*) AS n FROM SERIES(1000) a JOIN SERIES(1000) b ON 1 = 1 JOIN SERIES(1000) c ON 1 = 1 JOIN SERIES(1000) d ON 1 = 1";

#[tokio::test]
async fn select_and_show_columns_run_in_the_worker() {
    let server = start_server().await;

    let select = server
        .sql("SELECT path, status, priority FROM files ORDER BY path")
        .await
        .expect("a SELECT runs");
    assert_eq!(select["data"]["file_count"], 2);
    let rows = select["data"]["result"]["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["path"], "alpha.md");
    assert_eq!(rows[0]["status"], "draft");
    assert_eq!(rows[1]["priority"], 3);

    let columns = server
        .sql("SHOW COLUMNS FROM tags")
        .await
        .expect("SHOW COLUMNS runs");
    assert!(
        columns["data"]["result"].to_string().contains("tag"),
        "the tags table has a tag column: {columns}"
    );
}

#[tokio::test]
async fn one_statement_of_at_most_64_kib_is_allowed() {
    let server = start_server().await;

    let two = server
        .sql("SELECT path FROM files; SELECT path FROM files")
        .await
        .expect_err("two statements are refused");
    assert!(two.contains("exactly one"), "unexpected refusal: {two}");

    // A comment pads the statement to just over 64 KiB.
    let long = format!("SELECT path FROM files /* {} */", "x".repeat(64 * 1024));
    let refusal = server.sql(&long).await.expect_err("long SQL is refused");
    assert!(refusal.contains("64 KiB"), "unexpected refusal: {refusal}");

    server
        .sql("SELECT path FROM files")
        .await
        .expect("the server answers after the refusals");
}

#[tokio::test]
async fn a_result_over_the_output_limit_is_refused() {
    let server = start_server().await;

    // 1,000 rows of 10,000 characters each is 10 MB, past the 8 MiB limit.
    let refusal = server
        .sql("SELECT REPEAT('x', 10000) AS blob FROM SERIES(1000)")
        .await
        .expect_err("an oversized result is refused");
    assert!(
        refusal.contains("byte limit") || refusal.contains("8 MiB"),
        "the refusal names the limit: {refusal}"
    );

    let rows = server
        .sql("SELECT REPEAT('x', 10000) AS blob FROM SERIES(100)")
        .await
        .expect("a result under the limit still runs");
    assert_eq!(rows["data"]["result"]["count"], 100);
}

#[tokio::test]
async fn a_slow_query_times_out_and_leaves_no_worker_behind() {
    let server = start_server().await;
    server
        .sql("SELECT path FROM files")
        .await
        .expect("the worker runs a first query");

    // Two slow queries fill both worker slots. A third is refused at once,
    // while they run, and the two end at the 10 second deadline.
    let started = Instant::now();
    let slow = async { tokio::join!(server.sql(SLOW_SQL), server.sql(SLOW_SQL)) };
    let third = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let asked = Instant::now();
        let refusal = server.sql("SELECT path FROM files").await;
        (asked.elapsed(), refusal)
    };
    let ((first, second), (refused_in, refusal)) = tokio::join!(slow, third);

    let refusal = refusal.expect_err("a third query is refused while two run");
    assert!(
        refusal.contains("SQL capacity reached"),
        "unexpected refusal: {refusal}"
    );
    assert!(
        refused_in < Duration::from_secs(2),
        "the refusal came after {refused_in:?}, not at once"
    );

    for timed_out in [first, second] {
        let error = timed_out.expect_err("a slow query times out");
        assert!(error.contains("exceeded 10s"), "unexpected error: {error}");
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(9) && elapsed < Duration::from_secs(20),
        "the deadline is about 10 seconds, took {elapsed:?}"
    );

    server
        .sql("SELECT path FROM files")
        .await
        .expect("the server answers after the timeout");

    // The killed workers are reaped, not left to run or to linger.
    if let Some((_, _)) = server.processes() {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (server_pid, children) = server.processes().expect("server is still running");
            if children.is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "workers left under server {server_pid}: {children:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    } else {
        eprintln!("pgrep is unavailable here, so the leftover worker check is skipped");
    }
}
