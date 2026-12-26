//! A vault's `git.branch` and `git.author` settings: commits land only on
//! the configured branch, and are authored as configured.

use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::Precondition;
use turbovault_core::config::{GitAuthor, ServerConfig, VaultConfig, VaultGitConfig, WriteBackend};
use turbovault_tools::{FileTools, WriteMode};
use turbovault_vault::VaultManager;

/// A repository with one commit on `main` and `checked_out` checked out at
/// it. Returns the seed commit.
fn repo_on(dir: &Path, checked_out: &str) -> git2::Oid {
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main").unwrap();
    let repo = git2::Repository::init_opts(dir, &opts).unwrap();
    std::fs::write(dir.join("seed.md"), "seed").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("seed.md")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("Human", "human@example.com").unwrap();
    let seed = repo
        .commit(Some("HEAD"), &sig, &sig, "seed", &tree, &[])
        .unwrap();
    if checked_out != "main" {
        repo.branch(checked_out, &repo.find_commit(seed).unwrap(), false)
            .unwrap();
        repo.set_head(&format!("refs/heads/{checked_out}")).unwrap();
    }
    seed
}

fn vault(dir: &Path) -> Arc<VaultManager> {
    let git = VaultGitConfig::default()
        .with_branch("main")
        .with_author(GitAuthor {
            name: "Vault Bot".to_string(),
            email: "bot@example.com".to_string(),
        });
    let mut cfg = ServerConfig::new();
    cfg.vaults.push(
        VaultConfig::builder("vault", dir)
            .write_backend(WriteBackend::Git)
            .git(git)
            .build()
            .unwrap(),
    );
    Arc::new(VaultManager::new(cfg).unwrap())
}

async fn write(manager: &Arc<VaultManager>) -> turbovault_core::Result<()> {
    FileTools::new(Arc::clone(manager))
        .write_file_with_mode(
            "note.md",
            "written by the agent",
            WriteMode::Overwrite,
            Precondition::ExpectAbsent,
            "write_note note.md",
        )
        .await
}

fn tip(dir: &Path, branch: &str) -> git2::Oid {
    git2::Repository::open(dir)
        .unwrap()
        .refname_to_id(&format!("refs/heads/{branch}"))
        .unwrap()
}

#[tokio::test]
async fn a_write_is_refused_while_another_branch_is_checked_out() {
    let tmp = TempDir::new().unwrap();
    let seed = repo_on(tmp.path(), "scratch");
    let manager = vault(tmp.path());

    let error = write(&manager).await.unwrap_err();
    assert!(
        matches!(error, turbovault_core::Error::ConfigError { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("`main`") && message.contains("`scratch`"),
        "{message}"
    );
    assert_eq!(tip(tmp.path(), "scratch"), seed);
    assert_eq!(tip(tmp.path(), "main"), seed);
    assert!(!tmp.path().join("note.md").exists());
}

#[tokio::test]
async fn a_write_on_the_configured_branch_is_authored_as_configured() {
    let tmp = TempDir::new().unwrap();
    let seed = repo_on(tmp.path(), "main");
    let manager = vault(tmp.path());
    write(&manager).await.unwrap();
    assert_ne!(tip(tmp.path(), "main"), seed);

    let repo = git2::Repository::open(tmp.path()).unwrap();
    let commit = repo.head().unwrap().peel_to_commit().unwrap();
    for signature in [commit.author(), commit.committer()] {
        assert_eq!(signature.name().ok(), Some("Vault Bot"));
        assert_eq!(signature.email().ok(), Some("bot@example.com"));
    }
}
