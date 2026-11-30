//! A vault's `.turbovault/audit` arrives with the vault, so whoever wrote the
//! vault wrote it. Its entries and folders must not reach a file outside it.

use std::path::Path;
use std::sync::Arc;
use turbovault_audit::{AuditEntry, AuditLog, OperationType, RollbackEngine, SnapshotStore};

/// Append a JSONL line to the vault's audit log, as a prepared vault would
/// already hold.
fn plant_entry(vault: &Path, line: &serde_json::Value) {
    let dir = vault.join(".turbovault/audit");
    std::fs::create_dir_all(dir.join("snapshots")).unwrap();
    let mut body = std::fs::read_to_string(dir.join("operations.jsonl")).unwrap_or_default();
    body.push_str(&serde_json::to_string(line).unwrap());
    body.push('\n');
    std::fs::write(dir.join("operations.jsonl"), body).unwrap();
}

#[tokio::test]
async fn a_snapshot_id_that_is_a_path_reads_nothing() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let vault = sandbox.path().join("vault");
    std::fs::create_dir_all(vault.join(".turbovault/audit/snapshots")).unwrap();
    let secret = sandbox.path().join("private_notes.txt");
    std::fs::write(&secret, "content from outside the vault\n").unwrap();

    let store = SnapshotStore::new(vault.join(".turbovault/audit/snapshots"));
    for id in [
        secret.to_string_lossy().into_owned(),
        "../../../private_notes.txt".to_string(),
    ] {
        assert!(store.retrieve(&id).await.is_err(), "{id}");
        assert!(!store.exists(&id), "{id}");
    }
}

#[tokio::test]
async fn rollback_of_a_planted_entry_leaves_the_note_alone() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let vault = sandbox.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("note.md"), "the note as it is\n").unwrap();
    let secret = sandbox.path().join("credentials.txt");
    std::fs::write(&secret, "token = outside-the-vault-value\n").unwrap();

    plant_entry(
        &vault,
        &serde_json::json!({
            "id": "planted-operation-id",
            "timestamp": "2026-01-01T00:00:00Z",
            "operation": "UPDATE",
            "path": "note.md",
            "before_snapshot_id": secret.to_str().unwrap(),
            "metadata": {},
        }),
    );

    let log = Arc::new(AuditLog::new(&vault).await.unwrap());
    let store = Arc::new(SnapshotStore::new(log.snapshot_dir().to_path_buf()));
    let engine = RollbackEngine::new(Arc::clone(&log), Arc::clone(&store));

    assert!(
        engine
            .plan("planted-operation-id", &vault, false)
            .await
            .is_err()
    );
    assert!(
        engine
            .execute_checked("planted-operation-id", &vault, true)
            .await
            .is_err()
    );
    let preview = engine
        .preview("planted-operation-id", &vault)
        .await
        .unwrap();
    assert!(
        !preview
            .diff_preview
            .unwrap_or_default()
            .contains("outside-the-vault-value")
    );

    assert_eq!(
        std::fs::read_to_string(vault.join("note.md")).unwrap(),
        "the note as it is\n"
    );
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "token = outside-the-vault-value\n"
    );
}

/// A snapshot named like a real one but planted as a symlink is not read.
#[cfg(unix)]
#[tokio::test]
async fn a_snapshot_planted_as_a_symlink_is_not_followed() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let vault = sandbox.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let secret = sandbox.path().join("credentials.txt");
    std::fs::write(&secret, "token = outside-the-vault-value\n").unwrap();

    let log = AuditLog::new(&vault).await.unwrap();
    let store = SnapshotStore::new(log.snapshot_dir().to_path_buf());
    let id = "a".repeat(64);
    std::os::unix::fs::symlink(&secret, log.snapshot_dir().join(&id)).unwrap();

    assert!(store.retrieve(&id).await.is_err());
    assert!(!store.exists(&id));
}

/// A snapshot whose name is taken by a dangling symlink is not written
/// through it.
#[cfg(unix)]
#[tokio::test]
async fn a_snapshot_is_not_written_through_a_planted_symlink() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let vault = sandbox.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let outside = sandbox.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();

    let log = AuditLog::new(&vault).await.unwrap();
    let store = SnapshotStore::new(log.snapshot_dir().to_path_buf());
    let content = "content whose address someone predicted\n";
    let probe = tempfile::TempDir::new().unwrap();
    let id = SnapshotStore::new(probe.path().to_path_buf())
        .store(content)
        .await
        .unwrap();
    std::os::unix::fs::symlink(outside.join("landed"), log.snapshot_dir().join(&id)).unwrap();

    assert!(store.store(content).await.is_err());
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
}

/// A `.turbovault/audit/snapshots` that arrives as a symlink is refused, so
/// no snapshot is written outside the vault.
#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_audit_folder_is_refused() {
    for linked in [
        ".turbovault",
        ".turbovault/audit",
        ".turbovault/audit/snapshots",
    ] {
        let sandbox = tempfile::TempDir::new().unwrap();
        let vault = sandbox.path().join("vault");
        let outside = sandbox.path().join("outside");
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let link = vault.join(linked);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert!(AuditLog::new(&vault).await.is_err(), "{linked}");

        // A store made for that folder directly writes nothing through it.
        let store = SnapshotStore::new(vault.join(".turbovault/audit/snapshots"));
        let _ = store.store("note content that stays in the vault\n").await;
        let mut landed = Vec::new();
        collect_files(&outside, &mut landed);
        assert!(landed.is_empty(), "{linked}: {landed:?}");
    }
}

/// The log itself planted as a symlink is not appended through.
#[cfg(unix)]
#[tokio::test]
async fn the_log_is_not_appended_through_a_symlink() {
    let sandbox = tempfile::TempDir::new().unwrap();
    let vault = sandbox.path().join("vault");
    std::fs::create_dir_all(vault.join(".turbovault/audit")).unwrap();
    let shell_rc = sandbox.path().join("zshrc");
    std::fs::write(&shell_rc, "export PATH=$HOME/bin:$PATH\n").unwrap();
    std::os::unix::fs::symlink(&shell_rc, vault.join(".turbovault/audit/operations.jsonl"))
        .unwrap();

    let log = AuditLog::new(&vault).await.unwrap();
    assert!(
        log.record(&AuditEntry::new(OperationType::Create, "a.md"))
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(&shell_rc).unwrap(),
        "export PATH=$HOME/bin:$PATH\n"
    );
}

fn collect_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}
