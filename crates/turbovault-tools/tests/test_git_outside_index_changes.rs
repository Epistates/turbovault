//! A Git-backed vault's manager keeps one repository handle for the life of
//! the process. What other git processes do to `.git/index` meanwhile (a
//! `git commit`, a `git add`, a fanout merged through its own handle) must be
//! seen by the next write, not hidden behind the index the handle loaded at
//! its first write.

use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::Precondition;
use turbovault_core::config::{ServerConfig, VaultConfig, WriteBackend};
use turbovault_tools::{FileTools, GitMergeStrategy, VaultRepo, WriteMode};
use turbovault_vault::VaultManager;

fn init_repo(dir: &Path) {
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main").unwrap();
    git2::Repository::init_opts(dir, &opts).unwrap();
}

fn git_vault(tmp: &TempDir) -> Arc<VaultManager> {
    init_repo(tmp.path());
    git_vault_at(tmp.path())
}

/// A manager on a repository that already exists: a server (re)start.
fn git_vault_at(dir: &Path) -> Arc<VaultManager> {
    let mut cfg = ServerConfig::new();
    cfg.vaults.push(
        VaultConfig::builder("vault", dir)
            .write_backend(WriteBackend::Git)
            .build()
            .unwrap(),
    );
    Arc::new(VaultManager::new(cfg).unwrap())
}

async fn blind_write(files: &FileTools, path: &str, content: &str) -> turbovault_core::Result<()> {
    files
        .write_file_with_mode(
            path,
            content,
            WriteMode::Overwrite,
            Precondition::Blind,
            &format!("write {path}"),
        )
        .await
}

/// What `git status` would print, from a handle that reads `.git/index` anew.
fn status_from_disk(dir: &Path) -> Vec<(String, git2::Status)> {
    let repo = git2::Repository::open(dir).unwrap();
    let statuses = repo.statuses(None).unwrap();
    statuses
        .iter()
        .map(|entry| (entry.path().unwrap_or_default().to_string(), entry.status()))
        .collect()
}

/// `git commit -am` from another process: a fresh repository handle stages
/// `rel` from the working tree and commits it on the checked-out branch.
fn commit_from_another_process(dir: &Path, rel: &str, message: &str) {
    let repo = git2::Repository::open(dir).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new(rel)).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().unwrap().peel_to_commit().unwrap();
    let sig = git2::Signature::now("Human", "human@example.com").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[&parent])
        .unwrap();
}

#[tokio::test]
async fn a_write_after_an_outside_commit_goes_ahead() {
    let tmp = TempDir::new().unwrap();
    let manager = git_vault(&tmp);
    let files = FileTools::new(Arc::clone(&manager));
    // The first writes load the index into the cached handle.
    blind_write(&files, "a.md", "a v1").await.unwrap();
    blind_write(&files, "b.md", "b v1").await.unwrap();

    // The user edits b.md and commits it with git.
    std::fs::write(tmp.path().join("b.md"), "b v2, committed by hand").unwrap();
    commit_from_another_process(tmp.path(), "b.md", "hand commit");
    assert!(status_from_disk(tmp.path()).is_empty());

    blind_write(&files, "a.md", "a v2").await.unwrap();
    blind_write(&files, "c.md", "a new note").await.unwrap();
    assert!(
        status_from_disk(tmp.path()).is_empty(),
        "{:?}",
        status_from_disk(tmp.path())
    );
}

/// A fanout merged through its own repository handle rewrites `.git/index`;
/// the base vault's cached handle sees that too.
#[tokio::test]
async fn the_base_vault_still_writes_after_a_fanout_commit() {
    let tmp = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let manager = git_vault(&tmp);
    let files = FileTools::new(Arc::clone(&manager));
    blind_write(&files, "a.md", "a v1").await.unwrap();
    blind_write(&files, "b.md", "b v1").await.unwrap();

    let worktree = scratch.path().join("worktree");
    let info = VaultRepo::open(tmp.path())
        .unwrap()
        .open_fanout_worktree("index-reload", &worktree)
        .unwrap();
    let fanout_files = FileTools::new(git_vault_at(&worktree));
    blind_write(&fanout_files, "b.md", "b v2 from the fanout")
        .await
        .unwrap();
    VaultRepo::open(tmp.path())
        .unwrap()
        .merge_fanout_back(&info, GitMergeStrategy::MergeCommit, None)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("b.md")).unwrap(),
        "b v2 from the fanout"
    );
    assert!(status_from_disk(tmp.path()).is_empty());

    blind_write(&files, "a.md", "a v2").await.unwrap();
}

/// A change the user staged with `git add` refuses the write (the dirty-tree
/// policy), and stays staged: the write never puts back an index without it.
#[tokio::test]
async fn an_outside_git_add_is_seen_and_kept() {
    let tmp = TempDir::new().unwrap();
    let manager = git_vault(&tmp);
    let files = FileTools::new(Arc::clone(&manager));
    blind_write(&files, "a.md", "a v1").await.unwrap();
    blind_write(&files, "b.md", "b v1").await.unwrap();

    std::fs::write(tmp.path().join("b.md"), "b v2, staged by hand").unwrap();
    {
        let repo = git2::Repository::open(tmp.path()).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("b.md")).unwrap();
        index.write().unwrap();
    }
    let staged = |dir: &Path| {
        status_from_disk(dir)
            .iter()
            .any(|(path, status)| path == "b.md" && status.contains(git2::Status::INDEX_MODIFIED))
    };
    assert!(staged(tmp.path()), "precondition: b.md is staged");

    let result = blind_write(&files, "a.md", "a v2").await;
    assert!(
        matches!(result, Err(turbovault_core::Error::ConcurrencyError { .. })),
        "{result:?}"
    );
    assert!(staged(tmp.path()), "the user's staged change was dropped");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("a.md")).unwrap(),
        "a v1"
    );
}
