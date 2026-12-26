//! A vault folder can arrive prepared, from an archive or a sync, with a Git
//! repository set up to send its writes elsewhere. Opening such a repository
//! is refused, and the paths a commit or a resync marker names are held to
//! the working tree.

use std::path::Path;

use git2::{Repository, RepositoryInitOptions, Signature};
use tempfile::TempDir;
use turbovault_git::VaultRepo;

fn init(path: &Path) -> Repository {
    let mut opts = RepositoryInitOptions::new();
    opts.initial_head("main").unwrap();
    Repository::init_opts(path, &opts).unwrap()
}

/// Commit `files` on top of HEAD, straight through git2.
fn commit(repo: &Repository, files: &[(&str, &str)], message: &str) -> git2::Oid {
    let mut index = git2::Index::new().unwrap();
    if let Ok(head) = repo.head() {
        index.read_tree(&head.peel_to_tree().unwrap()).unwrap();
    }
    for (path, content) in files {
        let blob = repo.blob(content.as_bytes()).unwrap();
        index
            .add(&git2::IndexEntry {
                ctime: git2::IndexTime::new(0, 0),
                mtime: git2::IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode: 0o100644,
                uid: 0,
                gid: 0,
                file_size: content.len() as u32,
                id: blob,
                flags: 0,
                flags_extended: 0,
                path: path.as_bytes().to_vec(),
            })
            .unwrap();
    }
    let tree = repo.find_tree(index.write_tree_to(repo).unwrap()).unwrap();
    let sig = Signature::now("Test", "test@example").unwrap();
    let parents: Vec<git2::Commit> = repo
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok())
        .into_iter()
        .collect();
    let parents: Vec<&git2::Commit> = parents.iter().collect();
    repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
        .unwrap()
}

#[test]
fn a_working_tree_set_elsewhere_is_refused() {
    let vault = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    let repo = init(vault.path());
    repo.config()
        .unwrap()
        .set_str("core.worktree", &elsewhere.path().display().to_string())
        .unwrap();
    drop(repo);

    let error = VaultRepo::open(vault.path()).err().expect("refused");
    assert!(error.to_string().contains("core.worktree"), "{error}");
}

#[test]
fn a_git_file_naming_another_repository_is_refused() {
    let vault = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let other_repo = init(other.path());
    commit(&other_repo, &[("theirs.md", "theirs\n")], "theirs");
    std::fs::write(
        vault.path().join(".git"),
        format!("gitdir: {}\n", other.path().join(".git").display()),
    )
    .unwrap();

    let error = VaultRepo::open(vault.path()).err().expect("refused");
    assert!(error.to_string().contains("outside the folder"), "{error}");
}

#[test]
fn a_linked_worktree_of_its_own_repository_still_opens() {
    let main = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let repo = init(main.path());
    commit(&repo, &[("a.md", "a\n")], "seed");
    let worktree = scratch.path().join("wt");
    repo.worktree("wt", &worktree, None).unwrap();

    VaultRepo::open(&worktree).expect("a fanout's checkout opens");
    VaultRepo::open(main.path()).expect("the vault itself opens");
}

#[cfg(unix)]
#[test]
fn a_planted_resync_marker_does_not_write_through_a_symlinked_folder() {
    let vault = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let repo = init(vault.path());
    let parent = commit(&repo, &[("a.md", "a\n")], "seed");
    // A later commit names a path under `linked`, which on disk is a symlink
    // out of the vault, and a marker says that write was never finished.
    commit(&repo, &[("linked/x.md", "planted\n")], "planted");
    std::os::unix::fs::symlink(outside.path(), vault.path().join("linked")).unwrap();
    std::fs::write(
        vault.path().join(".git/turbovault-resync"),
        format!("{parent}\0linked/x.md"),
    )
    .unwrap();
    drop(repo);

    let repo = VaultRepo::open(vault.path()).unwrap();
    let error = repo.recover_interrupted_write().expect_err("refused");
    assert!(error.to_string().contains("symlinked folder"), "{error}");
    assert!(
        !outside.path().join("x.md").exists(),
        "nothing is written outside the vault"
    );
}
