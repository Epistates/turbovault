//! A server with `snapshot_retention` set applies it when it opens a vault,
//! not only after it has written snapshots of its own, so a fresh process
//! (one per conversation) prunes what earlier ones left.

use serde_json::json;
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::{ServerConfig, SnapshotRetention, VaultConfig};

#[tokio::test]
async fn a_fresh_process_prunes_snapshots_when_it_opens_the_vault() {
    let vault = TempDir::new().unwrap();
    std::fs::write(vault.path().join("a.md"), "# A\n").unwrap();
    let snapshots = vault.path().join(".turbovault/audit/snapshots");
    std::fs::create_dir_all(&snapshots).unwrap();
    for n in 0..6 {
        std::fs::write(
            snapshots.join(format!("left-by-an-earlier-process-{n}")),
            "x",
        )
        .unwrap();
    }

    let mut config = ServerConfig::default();
    config.snapshot_retention = SnapshotRetention::default().with_max_count(2);
    let server = ObsidianMcpServer::with_config(config).unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("vault", vault.path()).build().unwrap())
        .await
        .unwrap();
    server
        .multi_vault()
        .set_active_vault("vault")
        .await
        .unwrap();

    // Opening the vault is all it takes; no snapshot is written.
    let read = server
        .call_tool("read_note", json!({"path": "a.md"}), &RequestContext::new())
        .await
        .unwrap();
    assert!(!read.is_error());

    // The pass runs in the background, so the vault opens without waiting.
    let count = || std::fs::read_dir(&snapshots).unwrap().count();
    for _ in 0..100 {
        if count() <= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(count(), 2);
}
