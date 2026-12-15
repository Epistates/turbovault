//! SQL over frontmatter answers what the notes say: broken links are in the
//! `links` table, and numbers keep their fractions when notes mix integers
//! and floats under one property.

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ServerConfig, VaultConfig};
use turbovault_sql::FrontmatterSqlEngine;
use turbovault_vault::VaultManager;

async fn engine(notes: &[(&str, &str)]) -> (TempDir, FrontmatterSqlEngine) {
    let temp = TempDir::new().unwrap();
    for (name, content) in notes {
        std::fs::write(temp.path().join(name), content).unwrap();
    }
    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("sql", temp.path()).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (temp, FrontmatterSqlEngine::new(manager))
}

#[tokio::test]
async fn the_links_table_holds_broken_links_as_invalid() {
    let (_temp, engine) = engine(&[
        ("a.md", "# A\n\n[[b]] and [[missing]]\n"),
        ("b.md", "# B\n"),
    ])
    .await;

    let result = engine
        .query("SELECT source, target, is_valid FROM links ORDER BY target")
        .await
        .unwrap();
    assert_eq!(
        result["result"]["rows"],
        serde_json::json!([
            {"source": "a.md", "target": "b", "is_valid": true},
            {"source": "a.md", "target": "missing", "is_valid": false},
        ]),
        "{result}"
    );
    assert_eq!(result["link_count"], 2);

    let broken = engine
        .query("SELECT COUNT(*) AS broken FROM links WHERE is_valid = FALSE")
        .await
        .unwrap();
    assert_eq!(broken["result"]["rows"][0]["broken"], 1, "{broken}");
}

#[tokio::test]
async fn aggregates_over_mixed_integers_and_floats_keep_the_fractions() {
    let (_temp, engine) = engine(&[
        ("one.md", "---\nr1: 4\nr2: 4.5\ncount: 2\n---\n# One\n"),
        ("two.md", "---\nr1: 4.5\nr2: 4\ncount: 3\n---\n# Two\n"),
    ])
    .await;

    let result = engine
        .query(
            "SELECT SUM(r1) AS s1, SUM(r2) AS s2, MAX(r1) AS m1, MAX(r2) AS m2, SUM(count) AS c FROM files",
        )
        .await
        .unwrap();
    let row = &result["result"]["rows"][0];
    for column in ["s1", "s2"] {
        assert_eq!(row[column].as_f64(), Some(8.5), "{result}");
    }
    for column in ["m1", "m2"] {
        assert_eq!(row[column].as_f64(), Some(4.5), "{result}");
    }
    // A property that is an integer in every note stays one.
    assert_eq!(row["c"], 5, "{result}");
}

#[tokio::test]
async fn an_integer_no_longer_equals_a_float_it_would_truncate_to() {
    let (_temp, engine) = engine(&[
        ("int.md", "---\nrating: 4\n---\n# Int\n"),
        ("float.md", "---\nrating: 4.5\n---\n# Float\n"),
    ])
    .await;

    let result = engine
        .query(
            "SELECT a.path AS x, b.path AS y FROM files a JOIN files b ON a.rating = b.rating \
             WHERE a.path <> b.path",
        )
        .await
        .unwrap();
    assert_eq!(result["result"]["rows"], serde_json::json!([]), "{result}");
}

#[tokio::test]
async fn explicit_nulls_and_missing_keys_are_nullable_and_one_statement_is_the_limit() {
    let (_tmp, db) = engine(&[
        ("a.md", "---\nstatus: null\nrank: 1\n---\n"),
        ("b.md", "---\nstatus: draft\n---\n"),
    ])
    .await;
    let schema = db.inspect().await.unwrap();
    for key in ["status", "rank"] {
        assert_eq!(schema["schema"][key]["nullable"], true);
    }
    assert_eq!(schema["schema"]["path"]["nullable"], false);
    let result = db
        .query("SELECT path FROM files WHERE status IS NULL")
        .await
        .unwrap();
    assert!(result["result"].to_string().contains("a.md"));
    assert!(!result["result"].to_string().contains("b.md"));
    assert!(db.query("SELECT 1; SELECT 2").await.is_err());
}

#[tokio::test]
async fn show_columns_lists_the_columns_it_is_allowed_to_ask_for() {
    let (_tmp, db) = engine(&[("a.md", "---\nstatus: draft\n---\n")]).await;
    let result = db.query("SHOW COLUMNS FROM tags").await.unwrap();
    let rows = &result["result"]["rows"];
    let fields: Vec<_> = rows
        .as_array()
        .unwrap_or_else(|| panic!("no column rows: {result}"))
        .iter()
        .map(|row| row["field"].as_str().unwrap())
        .collect();
    assert_eq!(fields, ["path", "tag"], "{result}");
    assert_eq!(result["result"]["count"], 2);
}
