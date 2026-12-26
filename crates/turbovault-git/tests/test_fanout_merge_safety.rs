//! Merging a fanout back moves the base branch and writes into the base
//! vault's working tree, so it takes the same guards as any other write: it
//! refuses to overwrite uncommitted work, and a failure after the branch
//! moved is finished by the next write or start.

use std::path::Path;
use tempfile::TempDir;
use turbovault_core::ChangePlan;
use turbovault_git::{MergeStrategy, VaultRepo};

fn open_seeded(notes: &[(&str, &str)]) -> (TempDir, TempDir, VaultRepo) {
    let main_dir = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main").unwrap();
    git2::Repository::init_opts(main_dir.path(), &opts).unwrap();
    let repo = VaultRepo::open(main_dir.path()).unwrap();
    let mut plan = ChangePlan::new("seed");
    for (path, content) in notes {
        plan = plan.create(*path, *content);
    }
    repo.commit_changeset(&plan).unwrap();
    (main_dir, scratch, repo)
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap()
}

fn blob(content: &str) -> String {
    VaultRepo::blob_oid_of(content.as_bytes())
        .unwrap()
        .to_string()
}

/// The user keeps working in the base vault while an agent works in a
/// fanout. Their edits are in no commit, so the merge must not overwrite them.
#[test]
fn a_fanout_commit_leaves_uncommitted_work_in_the_base_vault_alone() {
    let (main_dir, scratch, repo) = open_seeded(&[("note.md", "v1")]);
    let head_before = repo.head_oid();
    let fanout = repo
        .begin_fanout("dirty-base", &scratch.path().join("worktree"))
        .unwrap();
    fanout
        .worktree_repo()
        .commit_changeset(
            &ChangePlan::new("fanout work")
                .update("note.md", "v2 written in the fanout", blob("v1"))
                .create("new.md", "created in the fanout"),
        )
        .unwrap();

    std::fs::write(main_dir.path().join("note.md"), "v1 plus typing by hand").unwrap();
    std::fs::write(main_dir.path().join("new.md"), "my own draft").unwrap();

    let merged = fanout.commit_fanout(MergeStrategy::MergeCommit);
    assert!(
        matches!(
            merged,
            Err(turbovault_git::Error::Core(
                turbovault_core::Error::ConcurrencyError { .. }
            ))
        ),
        "{merged:?}"
    );
    assert_eq!(repo.head_oid(), head_before, "the base branch moved");
    assert_eq!(read(main_dir.path(), "note.md"), "v1 plus typing by hand");
    assert_eq!(read(main_dir.path(), "new.md"), "my own draft");
}

/// Another git process holds `index.lock` while the fanout is merged. The
/// merge lands but can't write the index; the next start finishes it, and
/// the vault keeps writing.
#[test]
fn a_fanout_commit_that_fails_after_the_ref_moved_is_finished_later() {
    let (main_dir, scratch, repo) = open_seeded(&[("note.md", "v1")]);
    let fanout = repo
        .begin_fanout("index-lock", &scratch.path().join("worktree"))
        .unwrap();
    fanout
        .worktree_repo()
        .commit_changeset(&ChangePlan::new("fanout work").update(
            "note.md",
            "v2 written in the fanout",
            blob("v1"),
        ))
        .unwrap();

    let lock = main_dir.path().join(".git/index.lock");
    std::fs::write(&lock, b"").unwrap();
    let merged = fanout.commit_fanout(MergeStrategy::MergeCommit);
    std::fs::remove_file(&lock).unwrap();
    let error = merged.unwrap_err().to_string();
    assert!(error.contains("will be written out"), "{error}");
    drop(repo);

    let restarted = VaultRepo::open(main_dir.path()).unwrap();
    restarted.recover_interrupted_write().unwrap();
    assert_eq!(read(main_dir.path(), "note.md"), "v2 written in the fanout");
    restarted
        .commit_changeset(&ChangePlan::new("next").create("other.md", "x"))
        .unwrap();
    let status = git2::Repository::open(main_dir.path())
        .unwrap()
        .statuses(None)
        .unwrap()
        .len();
    assert_eq!(status, 0, "the base vault is clean");
}
