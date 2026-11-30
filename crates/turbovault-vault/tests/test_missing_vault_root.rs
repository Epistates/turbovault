//! A write to a vault whose root folder is gone.
//!
//! A vault on a removable drive or a network share loses its root when the
//! volume goes away. The freshness sweep handles that on purpose: a scan that
//! can't read the root leaves the index as it was. A write has to refuse too.
//! One that recreated the folder would put a single note in a new, empty
//! vault, and the next sweep would then drop every other note from the cache,
//! the graph and search.

use std::path::{Path, PathBuf};
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, ErrorCategory, Precondition, VaultConfig};
use turbovault_vault::VaultManager;

/// A vault of three notes at `<temp>/volume/vault`, so the test can take the
/// whole volume away.
async fn vault_on_a_volume() -> (TempDir, PathBuf, VaultManager) {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("volume").join("vault");
    std::fs::create_dir_all(&root).unwrap();
    for name in ["a.md", "b.md", "c.md"] {
        std::fs::write(root.join(name), "text\n").unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("test", &root).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    assert_eq!(manager.notes_validated().await.len(), 3);
    (parent, root, manager)
}

#[tokio::test]
async fn a_write_does_not_recreate_a_vault_root_that_went_away() {
    let (parent, root, manager) = vault_on_a_volume().await;

    // The volume is unmounted: its mount point goes with it.
    std::fs::remove_dir_all(parent.path().join("volume")).unwrap();
    manager.reconcile_now().await;

    for path in ["new.md", "folder/deeper/new.md"] {
        let error = manager
            .write_file(
                Path::new(path),
                "written while the volume was away\n",
                Precondition::ExpectAbsent,
                "write_note",
            )
            .await
            .expect_err("a write to a missing vault must fail");
        assert_eq!(error.category(), ErrorCategory::Unavailable, "{error}");
        assert!(
            error.to_string().contains("vault folder is missing"),
            "{error}"
        );
        assert!(!root.exists(), "{path} brought the vault folder back");
    }
    assert!(!parent.path().join("volume").exists());

    // The index still holds the notes it knew, for when the volume returns.
    manager.reconcile_now().await;
    assert_eq!(manager.cached_notes().await.len(), 3);
}

#[tokio::test]
async fn a_move_does_not_recreate_a_vault_root_that_went_away() {
    let (parent, root, manager) = vault_on_a_volume().await;
    std::fs::remove_dir_all(parent.path().join("volume")).unwrap();

    let moved = manager
        .move_file(
            Path::new("a.md"),
            Path::new("archive/a.md"),
            Precondition::ExpectExists,
            Precondition::ExpectAbsent,
            "move_note",
        )
        .await;
    assert!(moved.is_err(), "{moved:?}");
    assert!(!root.exists());
}

#[tokio::test]
async fn writes_work_again_once_the_vault_root_is_back() {
    let (parent, root, manager) = vault_on_a_volume().await;
    std::fs::remove_dir_all(parent.path().join("volume")).unwrap();
    assert!(
        manager
            .write_file(
                Path::new("new.md"),
                "x\n",
                Precondition::Blind,
                "write_note"
            )
            .await
            .is_err()
    );

    std::fs::create_dir_all(&root).unwrap();
    manager
        .write_file(
            Path::new("folder/new.md"),
            "x\n",
            Precondition::Blind,
            "write_note",
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("folder/new.md")).unwrap(),
        "x\n"
    );
}
