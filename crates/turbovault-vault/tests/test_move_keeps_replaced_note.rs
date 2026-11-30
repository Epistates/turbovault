//! On a plain-folder vault, a move that replaces the note at its destination
//! keeps a copy of the replaced note: the audit trail records it as an update
//! of the destination, with the replaced content as its before-image, in the
//! move's transaction.

use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_audit::{AuditFilter, AuditLog, OperationType, SnapshotStore};
use turbovault_core::{ConfigProfile, Precondition, VaultConfig};
use turbovault_vault::VaultManager;

#[tokio::test]
async fn a_move_that_replaces_a_note_keeps_the_replaced_content() {
    let dir = TempDir::new().unwrap();
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("test", dir.path()).build().unwrap());
    let mut manager = VaultManager::new(config).unwrap();
    let audit = Arc::new(AuditLog::new(dir.path()).await.unwrap());
    let snapshots = Arc::new(SnapshotStore::new(audit.snapshot_dir().to_path_buf()));
    manager.set_audit_log(Arc::clone(&audit), Arc::clone(&snapshots));
    manager.initialize().await.unwrap();

    let replaced = "# Roadmap\n\nA year of planning, about to be replaced.\n";
    std::fs::write(dir.path().join("roadmap.md"), replaced).unwrap();
    std::fs::write(dir.path().join("draft.md"), "# Draft\n").unwrap();

    // What the `move_file` tool calls.
    manager
        .move_file(
            Path::new("draft.md"),
            Path::new("roadmap.md"),
            Precondition::ExpectExists,
            Precondition::Blind,
            "move_file draft.md -> roadmap.md",
        )
        .await
        .unwrap();

    let entries = audit
        .query(&AuditFilter::new().with_limit(50))
        .await
        .unwrap();
    let moved = entries
        .iter()
        .find(|e| e.operation == OperationType::Move)
        .expect("a MOVE entry");
    let kept = entries
        .iter()
        .find(|e| e.operation == OperationType::Update && e.path == "roadmap.md")
        .expect("an UPDATE of the replaced note");
    assert_eq!(
        kept.before_hash.as_deref(),
        Some(SnapshotStore::compute_hash(replaced).as_str())
    );
    assert_eq!(kept.transaction_id, moved.transaction_id);
    assert_eq!(
        snapshots
            .retrieve(kept.before_snapshot_id.as_deref().unwrap())
            .await
            .unwrap(),
        replaced
    );
}
