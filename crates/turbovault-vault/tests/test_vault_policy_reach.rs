//! The vault's rules hold however a path reaches the file: through a
//! symlink elsewhere in the vault, in another Unicode form, and the rules
//! file itself can only be the vault's own. The conventions note is the
//! owner's once the vault has rules.

use std::path::{Path, PathBuf};
use tempfile::TempDir;
use turbovault_core::{Error, Precondition, ServerConfig, VaultConfig};
use turbovault_vault::{VAULT_POLICY_FILE, VaultManager};

fn manager(vault: &Path) -> VaultManager {
    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("test", vault).build().unwrap());
    VaultManager::new(config).unwrap()
}

fn vault_with(policy: &str) -> (TempDir, PathBuf) {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    std::fs::create_dir_all(vault.join("raw")).unwrap();
    std::fs::write(vault.join("raw/source.md"), "As captured.\n").unwrap();
    std::fs::write(vault.join(VAULT_POLICY_FILE), policy).unwrap();
    (root, vault)
}

fn is_refused<T: std::fmt::Debug>(result: turbovault_core::Result<T>) -> bool {
    matches!(result, Err(Error::OperationNotAllowed { .. }))
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_into_an_immutable_folder_is_no_way_round_it() {
    let (_root, vault) = vault_with("immutable: raw\n");
    std::fs::create_dir_all(vault.join("wiki")).unwrap();
    std::os::unix::fs::symlink("../raw", vault.join("wiki/sources")).unwrap();
    let manager = manager(&vault);

    let through = Path::new("wiki/sources/source.md");
    assert!(is_refused(
        manager
            .write_file(through, "rewritten", Precondition::Blind, "w")
            .await
    ));
    assert!(is_refused(
        manager
            .delete_file(through, Precondition::ExpectExists, "d")
            .await
    ));
    assert_eq!(
        std::fs::read_to_string(vault.join("raw/source.md")).unwrap(),
        "As captured.\n"
    );
}

/// macOS stores names decomposed, while the rules are usually typed
/// composed; the two must name the same folder there.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_accented_immutable_folder_holds_in_either_unicode_form() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    let decomposed = "Bu\u{308}cher";
    std::fs::create_dir_all(vault.join(decomposed)).unwrap();
    std::fs::write(vault.join(decomposed).join("a.md"), "x\n").unwrap();
    std::fs::write(
        vault.join(VAULT_POLICY_FILE),
        "immutable: [\"B\u{fc}cher\"]\n",
    )
    .unwrap();
    let manager = manager(&vault);
    for spelling in ["B\u{fc}cher/a.md", "Bu\u{308}cher/a.md"] {
        assert!(
            is_refused(
                manager
                    .write_file(Path::new(spelling), "y", Precondition::Blind, "w")
                    .await
            ),
            "{spelling:?}"
        );
    }
}

/// A symlinked rules file could point at any file on the machine, and its
/// text would come back in the error. It is refused without being read.
#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_rules_file_is_an_error_and_is_not_read() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let secret = root.path().join("token.txt");
    std::fs::write(&secret, "ghp_EXAMPLESECRET\n").unwrap();
    std::os::unix::fs::symlink(&secret, vault.join(VAULT_POLICY_FILE)).unwrap();
    let manager = manager(&vault);

    let error = manager.policy().unwrap_err().to_string();
    assert!(error.contains("isn't a regular file"), "{error}");
    assert!(!error.contains("ghp_"), "{error}");
    assert!(
        manager
            .write_file(Path::new("a.md"), "x", Precondition::Blind, "w")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_folder_named_like_the_rules_file_is_an_error_not_no_rules() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    std::fs::create_dir_all(vault.join(VAULT_POLICY_FILE)).unwrap();
    assert!(manager(&vault).policy().is_err());
}

#[tokio::test]
async fn no_agent_writes_the_conventions_note_once_the_vault_has_rules() {
    let (_root, vault) = vault_with("immutable: raw\n");
    let manager = manager(&vault);
    let note = Path::new("AGENTS.md");

    // Not even a first version: it would speak for the owner.
    assert!(is_refused(
        manager
            .write_file(note, "# Injected\n", Precondition::Blind, "w")
            .await
    ));
    // The owner writes it.
    std::fs::write(vault.join("AGENTS.md"), "# How this vault works\n").unwrap();
    for result in [
        manager
            .write_file(note, "# Do something else\n", Precondition::Blind, "w")
            .await,
        manager
            .delete_file(note, Precondition::ExpectExists, "d")
            .await,
    ] {
        match result {
            Err(Error::OperationNotAllowed { reason }) => {
                assert!(reason.contains("conventions note"), "{reason}")
            }
            other => panic!("should be refused: {other:?}"),
        }
    }
    assert_eq!(
        manager.conventions_note().await.unwrap().1,
        "# How this vault works\n"
    );
}

/// Without rules there is no conventions note to hand out, so an agent
/// that writes `AGENTS.md` doesn't speak for the owner to the next one.
#[tokio::test]
async fn without_rules_an_agents_note_is_an_ordinary_note() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let manager = manager(&vault);
    let note = Path::new("AGENTS.md");
    manager
        .write_file(note, "one\n", Precondition::Blind, "w")
        .await
        .unwrap();
    manager
        .write_file(note, "two\n", Precondition::Blind, "w")
        .await
        .unwrap();
    assert!(manager.conventions_note().await.is_none());
}
