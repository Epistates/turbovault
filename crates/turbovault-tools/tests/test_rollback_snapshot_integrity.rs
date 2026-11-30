//! A snapshot is addressed by the SHA-256 of its content, and is checked
//! against that address before anything trusts it. One cut short on disk (a
//! full disk, a crash before the data was flushed) is never restored into a
//! note as if it were whole: storing the content again repairs it, and a
//! rollback of a snapshot still cut short is refused.

use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_audit::{AuditFilter, AuditLog, OperationType, SnapshotStore};
use turbovault_core::{ConfigProfile, Precondition, VaultConfig};
use turbovault_tools::AuditTools;
use turbovault_vault::VaultManager;

async fn vault() -> (TempDir, VaultManager, AuditTools) {
    let temp_dir = TempDir::new().unwrap();
    let mut config = ConfigProfile::Development.create_config();
    config.vaults.push(
        VaultConfig::builder("test", temp_dir.path())
            .build()
            .unwrap(),
    );
    let audit_log = Arc::new(AuditLog::new(temp_dir.path()).await.unwrap());
    let snapshots = Arc::new(SnapshotStore::new(audit_log.snapshot_dir().to_path_buf()));
    let mut manager = VaultManager::new(config).unwrap();
    manager.set_audit_log(Arc::clone(&audit_log), Arc::clone(&snapshots));
    manager.initialize().await.unwrap();
    (temp_dir, manager, AuditTools::new(audit_log, snapshots))
}

const ORIGINAL: &str = "# Meeting notes\n\nDecision: ship on Friday.\nOwner: Dana.\nBudget: 40k.\n";

async fn last(tools: &AuditTools, operation: OperationType) -> turbovault_audit::AuditEntry {
    tools
        .query_log(&AuditFilter::new().with_operation(operation))
        .await
        .unwrap()
        .remove(0)
}

fn cut_short(dir: &TempDir, snapshot_id: &str) {
    let file = dir
        .path()
        .join(".turbovault/audit/snapshots")
        .join(snapshot_id);
    std::fs::write(file, &ORIGINAL.as_bytes()[..24]).unwrap();
}

/// The snapshot is cut short, then the next write records the same content
/// as its before-image: the store finds the file wrong and writes it again,
/// so the rollback restores the whole note.
#[tokio::test]
async fn a_snapshot_cut_short_is_repaired_by_the_next_store() {
    let (dir, manager, tools) = vault().await;
    let note = Path::new("note.md");
    manager
        .write_file(note, ORIGINAL, Precondition::ExpectAbsent, "create")
        .await
        .unwrap();
    let create = last(&tools, OperationType::Create).await;
    cut_short(&dir, create.after_snapshot_id.as_deref().unwrap());

    let hash = manager.hash_bytes(ORIGINAL.as_bytes()).unwrap();
    manager
        .write_file(
            note,
            "# Meeting notes\n\nrewritten\n",
            Precondition::ExpectBlob(hash),
            "rewrite",
        )
        .await
        .unwrap();
    let update = last(&tools, OperationType::Update).await;
    assert_eq!(update.before_snapshot_id, create.after_snapshot_id);

    tools.rollback(&manager, &update.id, false).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.md")).unwrap(),
        ORIGINAL
    );
}

/// A rollback whose snapshot is cut short when it runs is refused, and the
/// note is left as it is.
#[tokio::test]
async fn a_rollback_from_a_snapshot_cut_short_is_refused() {
    let (dir, manager, tools) = vault().await;
    let note = Path::new("note.md");
    manager
        .write_file(note, ORIGINAL, Precondition::ExpectAbsent, "create")
        .await
        .unwrap();
    let hash = manager.hash_bytes(ORIGINAL.as_bytes()).unwrap();
    manager
        .write_file(
            note,
            "rewritten\n",
            Precondition::ExpectBlob(hash),
            "rewrite",
        )
        .await
        .unwrap();
    let update = last(&tools, OperationType::Update).await;
    cut_short(&dir, update.before_snapshot_id.as_deref().unwrap());

    let error = tools
        .rollback(&manager, &update.id, false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("can't be restored"), "{error}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.md")).unwrap(),
        "rewritten\n"
    );
}
