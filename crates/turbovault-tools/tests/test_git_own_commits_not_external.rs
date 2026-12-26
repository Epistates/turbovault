//! The HEAD watcher sees every move of HEAD, TurboVault's own commits
//! included. Those are already queued by the commit hook as local, so the
//! watcher must not queue them again as outside changes, which the server
//! would publish to the plugin change feed as somebody else's edit.
//!
//! Waits out the watcher's 5 s poll, so it takes about 7 s.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use turbovault_core::Precondition;
use turbovault_core::config::{ServerConfig, VaultConfig, WriteBackend};
use turbovault_tools::{FileTools, WriteMode};
use turbovault_vault::{ChangeListener, CommitOrigin, VaultManager};

fn init_repo(dir: &Path) {
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main").unwrap();
    git2::Repository::init_opts(dir, &opts).unwrap();
}

/// A commit made by another process, as `git commit` would.
fn commit_from_outside(dir: &Path, rel: &str, content: &str) {
    std::fs::write(dir.join(rel), content).unwrap();
    let repo = git2::Repository::open(dir).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new(rel)).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().unwrap().peel_to_commit().unwrap();
    let sig = git2::Signature::now("Human", "human@example.com").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "by hand", &tree, &[&parent])
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_through_turbovault_is_never_announced_as_external() {
    let tmp = TempDir::new().unwrap();
    init_repo(tmp.path());
    let mut cfg = ServerConfig::new();
    cfg.vaults.push(
        VaultConfig::builder("vault", tmp.path())
            .write_backend(WriteBackend::Git)
            .build()
            .unwrap(),
    );
    let manager = Arc::new(VaultManager::new(cfg).unwrap());
    manager.initialize().await.unwrap();

    let seen: Arc<Mutex<Vec<(String, bool, CommitOrigin)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let listener: ChangeListener = Arc::new(move |changed| {
        sink.lock().unwrap().extend(changed);
        Box::pin(async {})
    });
    manager.set_change_listener(listener);
    manager.ensure_reindex_started();
    // Let the watcher take its first look at HEAD before anything moves it.
    tokio::time::sleep(Duration::from_millis(500)).await;

    FileTools::new(Arc::clone(&manager))
        .write_file_with_mode(
            "note.md",
            "written through TurboVault",
            WriteMode::Overwrite,
            Precondition::ExpectAbsent,
            "write_note note.md",
        )
        .await
        .unwrap();
    // An outside commit is still announced as one.
    commit_from_outside(tmp.path(), "outside.md", "committed by hand");

    tokio::time::sleep(Duration::from_secs(7)).await;
    manager.ensure_fresh().await;

    let seen = seen.lock().unwrap().clone();
    let external: Vec<&str> = seen
        .iter()
        .filter(|(_, _, origin)| *origin == CommitOrigin::External)
        .map(|(path, _, _)| path.as_str())
        .collect();
    assert!(
        !external.contains(&"note.md"),
        "TurboVault's own write was announced as an outside change: {seen:?}"
    );
    assert!(
        external.contains(&"outside.md"),
        "the outside commit was not announced: {seen:?}"
    );
}
