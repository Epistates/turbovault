//! A vault's own rules, from `.turbovault.yaml` at its root.
//!
//! The rule tested here is the one a knowledge base needs most: a folder of
//! sources that an agent can read, link to and add to, and can never change.
//! It is enforced where every write passes, so no tool can be the exception.

use std::path::{Path, PathBuf};
use tempfile::TempDir;
use turbovault_core::{Error, Precondition, ServerConfig, VaultConfig};
use turbovault_vault::{VAULT_POLICY_FILE, VaultManager};

struct Fixture {
    _root: TempDir,
    vault: PathBuf,
    manager: VaultManager,
}

/// A vault holding `raw/source.md` and `wiki/page.md`, with `policy` as its
/// `.turbovault.yaml` when one is given.
fn fixture(policy: Option<&str>) -> Fixture {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    std::fs::create_dir_all(vault.join("raw")).unwrap();
    std::fs::create_dir_all(vault.join("wiki")).unwrap();
    std::fs::write(vault.join("raw/source.md"), "# Source\n\nAs captured.\n").unwrap();
    std::fs::write(vault.join("wiki/page.md"), "# Page\n\nSee [[source]].\n").unwrap();
    if let Some(policy) = policy {
        std::fs::write(vault.join(VAULT_POLICY_FILE), policy).unwrap();
    }

    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("test", &vault).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    Fixture {
        _root: root,
        vault,
        manager,
    }
}

fn assert_immutable<T: std::fmt::Debug>(result: turbovault_core::Result<T>, what: &str) {
    match result {
        Err(Error::OperationNotAllowed { reason }) => {
            assert!(reason.contains("immutable"), "{what}: {reason}");
            assert!(reason.contains("raw"), "{what}: {reason}");
        }
        other => panic!("{what} should be refused as immutable, got {other:?}"),
    }
}

const SOURCE: &str = "# Source\n\nAs captured.\n";

#[tokio::test]
async fn a_file_under_an_immutable_folder_cannot_be_changed_moved_or_deleted() {
    let fx = fixture(Some("immutable: raw\n"));
    let source = Path::new("raw/source.md");

    // Every way of replacing it, whatever the caller claims to have read.
    let hash = fx.manager.hash_bytes(SOURCE.as_bytes()).unwrap();
    for precondition in [
        Precondition::Blind,
        Precondition::ExpectExists,
        Precondition::ExpectBlob(hash),
    ] {
        assert_immutable(
            fx.manager
                .write_file(source, "rewritten", precondition.clone(), "write")
                .await,
            &format!("overwrite under {precondition:?}"),
        );
    }
    assert_immutable(
        fx.manager
            .edit_file(
                source,
                "<<<<<<< SEARCH\nAs captured.\n=======\nAs improved.\n>>>>>>> REPLACE",
                Precondition::ExpectExists,
                false,
                "edit",
            )
            .await,
        "edit",
    );
    assert_immutable(
        fx.manager
            .delete_file(source, Precondition::ExpectExists, "delete")
            .await,
        "delete",
    );
    assert_immutable(
        fx.manager
            .move_file(
                source,
                Path::new("wiki/source.md"),
                Precondition::ExpectExists,
                Precondition::ExpectAbsent,
                "move out",
            )
            .await,
        "move out",
    );
    assert_immutable(
        fx.manager
            .move_file(
                source,
                Path::new("raw/renamed.md"),
                Precondition::ExpectExists,
                Precondition::ExpectAbsent,
                "rename",
            )
            .await,
        "rename inside",
    );
    // Replacing it by moving another note over it.
    assert_immutable(
        fx.manager
            .move_file(
                Path::new("wiki/page.md"),
                source,
                Precondition::ExpectExists,
                Precondition::Blind,
                "move over",
            )
            .await,
        "move over",
    );

    assert_eq!(
        std::fs::read_to_string(fx.vault.join("raw/source.md")).unwrap(),
        SOURCE
    );
    assert!(fx.vault.join("wiki/page.md").exists());
}

#[tokio::test]
async fn a_file_can_be_added_under_an_immutable_folder_and_is_then_immutable() {
    let fx = fixture(Some("immutable: [raw]\n"));

    // A blind write of a new file is a creation.
    fx.manager
        .write_file(
            Path::new("raw/clipped.md"),
            "# Clipped\n",
            Precondition::Blind,
            "capture",
        )
        .await
        .unwrap();
    // So is moving a note in.
    fx.manager
        .move_file(
            Path::new("wiki/page.md"),
            Path::new("raw/deep/page.md"),
            Precondition::ExpectExists,
            Precondition::ExpectAbsent,
            "file a source",
        )
        .await
        .unwrap();
    assert!(fx.vault.join("raw/deep/page.md").exists());

    assert_immutable(
        fx.manager
            .write_file(
                Path::new("raw/clipped.md"),
                "# Changed\n",
                Precondition::Blind,
                "again",
            )
            .await,
        "second write",
    );
    assert_eq!(
        std::fs::read_to_string(fx.vault.join("raw/clipped.md")).unwrap(),
        "# Clipped\n"
    );
}

#[tokio::test]
async fn the_rest_of_the_vault_and_reads_are_unaffected() {
    let fx = fixture(Some("immutable: raw\n"));

    assert_eq!(
        fx.manager
            .read_file(Path::new("raw/source.md"))
            .await
            .unwrap(),
        SOURCE
    );
    fx.manager
        .write_file(
            Path::new("wiki/page.md"),
            "# Page\n\nRewritten.\n",
            Precondition::Blind,
            "write",
        )
        .await
        .unwrap();
    // A folder whose name only starts the same way is not covered.
    fx.manager
        .write_file(
            Path::new("rawhide/note.md"),
            "one",
            Precondition::Blind,
            "write",
        )
        .await
        .unwrap();
    fx.manager
        .write_file(
            Path::new("rawhide/note.md"),
            "two",
            Precondition::Blind,
            "write",
        )
        .await
        .unwrap();
}

/// Names compare the way the filesystem does, so another spelling of the
/// folder is not a way around the rule.
#[tokio::test]
async fn another_spelling_of_the_folder_is_still_immutable() {
    let fx = fixture(Some("immutable: raw\n"));
    for path in ["RAW/source.md", "raw/../raw/source.md", "./raw/source.md"] {
        let result = fx
            .manager
            .write_file(Path::new(path), "rewritten", Precondition::Blind, "write")
            .await;
        // On a filesystem that tells `RAW` from `raw`, `RAW/source.md` is a
        // new file under the immutable folder's other spelling, which is
        // still covered and still doesn't exist: creating it is allowed.
        if result.is_ok() {
            assert_eq!(path, "RAW/source.md");
            assert!(!turbovault_test_same_file(&fx.vault, path));
            continue;
        }
        assert_immutable(result, path);
    }
    assert_eq!(
        std::fs::read_to_string(fx.vault.join("raw/source.md")).unwrap(),
        SOURCE
    );
}

/// Whether `path` names the fixture's `raw/source.md` on this filesystem.
fn turbovault_test_same_file(vault: &Path, path: &str) -> bool {
    match (
        std::fs::canonicalize(vault.join(path)),
        std::fs::canonicalize(vault.join("raw/source.md")),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[tokio::test]
async fn the_policy_file_is_out_of_the_tools_reach() {
    let fx = fixture(Some("immutable: raw\n"));
    for path in [VAULT_POLICY_FILE, ".TurboVault.yaml", "./.turbovault.yaml"] {
        assert!(
            matches!(
                fx.manager.read_file(Path::new(path)).await,
                Err(Error::ProtectedPath { .. })
            ),
            "{path} should not be readable"
        );
        assert!(
            matches!(
                fx.manager
                    .write_file(Path::new(path), "immutable: []\n", Precondition::Blind, "w")
                    .await,
                Err(Error::ProtectedPath { .. })
            ),
            "{path} should not be writable"
        );
    }
    assert_eq!(
        std::fs::read_to_string(fx.vault.join(VAULT_POLICY_FILE)).unwrap(),
        "immutable: raw\n"
    );
}

#[tokio::test]
async fn a_vault_without_the_file_has_no_rules_of_its_own() {
    let fx = fixture(None);
    assert!(fx.manager.policy().unwrap().immutable.is_empty());
    fx.manager
        .write_file(
            Path::new("raw/source.md"),
            "rewritten",
            Precondition::Blind,
            "write",
        )
        .await
        .unwrap();
}

/// The owner edits the file while the server runs: the next write follows
/// the rules as they are now.
#[tokio::test]
async fn a_change_to_the_file_takes_effect_without_a_restart() {
    let fx = fixture(None);
    fx.manager
        .write_file(
            Path::new("raw/source.md"),
            "first",
            Precondition::Blind,
            "write",
        )
        .await
        .unwrap();

    std::fs::write(fx.vault.join(VAULT_POLICY_FILE), "immutable: raw\n").unwrap();
    assert_immutable(
        fx.manager
            .write_file(
                Path::new("raw/source.md"),
                "second",
                Precondition::Blind,
                "write",
            )
            .await,
        "write after the rule was added",
    );

    std::fs::remove_file(fx.vault.join(VAULT_POLICY_FILE)).unwrap();
    fx.manager
        .write_file(
            Path::new("raw/source.md"),
            "third",
            Precondition::Blind,
            "write",
        )
        .await
        .unwrap();
}

/// A file that can't be used must not read as "no rules": the rules it
/// meant to set can't be known, so nothing is written until it is fixed.
#[tokio::test]
async fn a_policy_that_cannot_be_read_refuses_every_write_and_no_read() {
    let fx = fixture(Some("imutable: raw\n"));

    let error = fx
        .manager
        .write_file(
            Path::new("wiki/page.md"),
            "rewritten",
            Precondition::Blind,
            "write",
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::ConfigError { .. }), "{error:?}");
    let text = error.to_string();
    assert!(
        text.contains(VAULT_POLICY_FILE) && text.contains("imutable"),
        "{text}"
    );

    assert!(
        fx.manager
            .read_file(Path::new("wiki/page.md"))
            .await
            .is_ok()
    );
    assert!(fx.manager.policy().is_err());
}

/// A repository holding `raw/source.md` and the policy, committed, so HEAD,
/// index and working tree agree as a Git-backed write requires.
fn git_fixture() -> (TempDir, VaultManager) {
    use turbovault_core::{VaultGitConfig, WriteBackend};

    let root = TempDir::new().unwrap();
    let dir = root.path();
    let repo = git2::Repository::init(dir).unwrap();
    std::fs::create_dir_all(dir.join("raw")).unwrap();
    std::fs::write(dir.join("raw/source.md"), SOURCE).unwrap();
    std::fs::write(dir.join(VAULT_POLICY_FILE), "immutable: raw\n").unwrap();

    let mut index = repo.index().unwrap();
    index.add_path(Path::new("raw/source.md")).unwrap();
    index.add_path(Path::new(VAULT_POLICY_FILE)).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let signature = git2::Signature::now("seed", "seed@example").unwrap();
    repo.commit(Some("HEAD"), &signature, &signature, "seed", &tree, &[])
        .unwrap();

    let mut config = ServerConfig::new();
    config.vaults.push(
        VaultConfig::builder("test", dir)
            .write_backend(WriteBackend::Git)
            .git(VaultGitConfig::default())
            .build()
            .unwrap(),
    );
    (root, VaultManager::new(config).unwrap())
}

/// The rule is enforced before the write substrate is chosen, so a commit
/// can't do what a plain write can't.
#[tokio::test]
async fn the_rule_holds_on_a_git_backed_vault() {
    let (root, manager) = git_fixture();
    let source = Path::new("raw/source.md");

    assert_immutable(
        manager
            .write_file(source, "rewritten", Precondition::Blind, "write")
            .await,
        "overwrite",
    );
    assert_immutable(
        manager
            .delete_file(source, Precondition::ExpectExists, "delete")
            .await,
        "delete",
    );
    assert_immutable(
        manager
            .move_file(
                source,
                Path::new("notes/source.md"),
                Precondition::ExpectExists,
                Precondition::ExpectAbsent,
                "move",
            )
            .await,
        "move",
    );
    manager
        .write_file(
            Path::new("raw/clipped.md"),
            "# Clipped\n",
            Precondition::Blind,
            "capture",
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(root.path().join("raw/source.md")).unwrap(),
        SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("raw/clipped.md")).unwrap(),
        "# Clipped\n"
    );
}
