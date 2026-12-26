//! A fanout whose merge doesn't land keeps its work: the `wip/<id>` branch is
//! the only ref reaching the fanout's commits, so it is deleted only after a
//! merge that landed or an explicit abandon.

use tempfile::TempDir;
use turbovault_core::ChangePlan;
use turbovault_git::{MergeStrategy, Oid, VaultRepo};

fn open_seeded() -> (TempDir, TempDir, VaultRepo) {
    let main_dir = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main").unwrap();
    git2::Repository::init_opts(main_dir.path(), &opts).unwrap();
    let repo = VaultRepo::open(main_dir.path()).unwrap();
    repo.commit_changeset(&ChangePlan::new("seed").create("note.md", "v1"))
        .unwrap();
    (main_dir, scratch, repo)
}

fn blob(content: &str) -> String {
    VaultRepo::blob_oid_of(content.as_bytes())
        .unwrap()
        .to_string()
}

/// Whether any ref in the repository still reaches `commit`.
fn reachable_from_a_ref(main_dir: &TempDir, commit: Oid) -> bool {
    let repo = git2::Repository::open(main_dir.path()).unwrap();
    let tips: Vec<Oid> = repo
        .references()
        .unwrap()
        .filter_map(|r| r.ok())
        .filter_map(|r| r.resolve().ok()?.target())
        .collect();
    tips.iter()
        .any(|tip| *tip == commit || repo.graph_descendant_of(*tip, commit).unwrap_or(false))
}

/// Ten notes written in the fanout, and one edit that conflicts with a write
/// made in the base vault meanwhile.
fn work_in_fanout(repo: &VaultRepo) -> Oid {
    let mut plan = ChangePlan::new("fanout work").update("note.md", "fanout version", blob("v1"));
    for n in 0..10 {
        plan = plan.create(format!("research/{n}.md"), format!("finding {n}"));
    }
    repo.commit_changeset(&plan).unwrap().commit
}

#[test]
fn a_fanout_that_conflicts_keeps_its_work() {
    let (main_dir, scratch, repo) = open_seeded();
    let worktree = scratch.path().join("worktree");
    let fanout = repo.begin_fanout("conflict", &worktree).unwrap();
    let info = fanout.info().clone();
    let fanout_tip = work_in_fanout(fanout.worktree_repo());
    repo.commit_changeset(&ChangePlan::new("base edit").update(
        "note.md",
        "base version",
        blob("v1"),
    ))
    .unwrap();

    let merged = fanout.commit_fanout(MergeStrategy::MergeCommit);
    assert!(merged.unwrap_err().to_string().contains("conflict"));
    assert!(reachable_from_a_ref(&main_dir, fanout_tip));
    assert!(worktree.exists(), "the worktree was removed");

    // Abandoning it is still possible, and removes it.
    repo.abandon_fanout_by_info(&info).unwrap();
    assert!(!worktree.exists());
    assert!(!reachable_from_a_ref(&main_dir, fanout_tip));
}

#[test]
fn a_fanout_refused_as_fast_forward_can_be_retried_as_a_merge() {
    let (main_dir, scratch, repo) = open_seeded();
    let worktree = scratch.path().join("worktree");
    let fanout = repo.begin_fanout("ff", &worktree).unwrap();
    let info = fanout.info().clone();
    let fanout_tip = work_in_fanout(fanout.worktree_repo());
    repo.commit_changeset(&ChangePlan::new("base edit").create("other.md", "x"))
        .unwrap();

    let refused = fanout.commit_fanout(MergeStrategy::FastForward);
    assert!(refused.unwrap_err().to_string().contains("MergeCommit"));

    let retried = repo
        .merge_fanout_back(&info, MergeStrategy::MergeCommit, None)
        .unwrap();
    assert!(retried.merge_commit.is_some());
    assert!(reachable_from_a_ref(&main_dir, fanout_tip));
    // Once landed, the branch and worktree go.
    assert!(!worktree.exists());
    let repo = git2::Repository::open(main_dir.path()).unwrap();
    assert!(repo.find_branch("wip/ff", git2::BranchType::Local).is_err());
}
