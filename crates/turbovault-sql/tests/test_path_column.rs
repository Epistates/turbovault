//! The `path` column is where a note really is. A note's own `path:`
//! frontmatter key can't claim another note's path in the results.

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ServerConfig, VaultConfig};
use turbovault_sql::FrontmatterSqlEngine;
use turbovault_vault::VaultManager;

#[tokio::test]
async fn a_frontmatter_path_key_does_not_replace_the_real_path() {
    let temp = TempDir::new().unwrap();
    std::fs::write(
        temp.path().join("real.md"),
        "---\npath: finance/approved.md\nstatus: approved\n---\nbody\n",
    )
    .unwrap();
    std::fs::write(
        temp.path().join("other.md"),
        "---\nstatus: draft\n---\nbody\n",
    )
    .unwrap();
    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("sql", temp.path()).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    let engine = FrontmatterSqlEngine::new(manager);

    let result = engine
        .query("SELECT path, status FROM files ORDER BY status")
        .await
        .unwrap();
    assert_eq!(
        result["result"]["rows"],
        serde_json::json!([
            {"path": "real.md", "status": "approved"},
            {"path": "other.md", "status": "draft"},
        ]),
        "{result}"
    );

    // And the schema reports `path` as the real path, not a frontmatter key.
    let schema = engine.inspect().await.unwrap();
    assert_eq!(
        schema["schema"]["path"],
        serde_json::json!({"type": "string", "nullable": false, "count": 2}),
        "{schema}"
    );
}
