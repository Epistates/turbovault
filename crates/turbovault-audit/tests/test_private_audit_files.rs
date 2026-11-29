//! Snapshots are copies of notes and the log names every note changed, so
//! both are private to the user the server runs as, whatever mode the vault
//! gives its notes.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use turbovault_audit::{AuditEntry, AuditLog, OperationType, SnapshotStore};

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn snapshots_and_the_log_are_owner_only() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let vault = sandbox.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();

    let log = AuditLog::new(&vault).await.unwrap();
    let store = SnapshotStore::new(log.snapshot_dir().to_path_buf());
    let id = store.store("sensitive note body\n").await.unwrap();
    log.record(&AuditEntry::new(OperationType::Update, "private.md"))
        .await
        .unwrap();

    let audit = vault.join(".turbovault/audit");
    assert_eq!(mode(&audit), 0o700);
    assert_eq!(mode(log.snapshot_dir()), 0o700);
    assert_eq!(mode(&log.snapshot_dir().join(&id)), 0o600);
    assert_eq!(mode(&audit.join("operations.jsonl")), 0o600);
}

/// Audit folders and a log from before are made private when the vault is
/// opened.
#[tokio::test]
async fn audit_state_from_before_is_made_private() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let vault = sandbox.path().join("vault");
    let audit = vault.join(".turbovault/audit");
    std::fs::create_dir_all(audit.join("snapshots")).unwrap();
    std::fs::write(audit.join("operations.jsonl"), "").unwrap();
    for (path, old) in [
        (audit.clone(), 0o755),
        (audit.join("snapshots"), 0o755),
        (audit.join("operations.jsonl"), 0o644),
    ] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(old)).unwrap();
    }

    AuditLog::new(&vault).await.unwrap();

    assert_eq!(mode(&audit), 0o700);
    assert_eq!(mode(&audit.join("snapshots")), 0o700);
    assert_eq!(mode(&audit.join("operations.jsonl")), 0o600);
}
