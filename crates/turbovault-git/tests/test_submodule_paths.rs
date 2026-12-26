//! A submodule is one tree entry, a gitlink, at its folder's path. A write
//! at or under it is refused: building the commit's tree would replace the
//! gitlink with a plain folder and drop the submodule from the vault.

use std::path::Path;
use tempfile::TempDir;
use turbovault_core::ChangePlan;
use turbovault_git::VaultRepo;

const GITLINK: i32 = 0o160000;

/// A vault whose HEAD has `note.md` and a submodule at `sub`, checked out.
fn vault_with_submodule() -> TempDir {
    let dir = TempDir::new().unwrap();
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main").unwrap();
    let repo = git2::Repository::init_opts(dir.path(), &opts).unwrap();
    let sig = git2::Signature::now("Human", "human@example.com").unwrap();

    let note = repo.blob(b"a note").unwrap();
    let mut builder = repo.treebuilder(None).unwrap();
    builder.insert("note.md", note, 0o100644).unwrap();
    let first_tree = repo.find_tree(builder.write().unwrap()).unwrap();
    let first = repo
        .commit(Some("HEAD"), &sig, &sig, "seed", &first_tree, &[])
        .unwrap();

    // `git submodule add`: a gitlink at `sub` pinning a commit. Any commit id
    // does for the pin; the superproject never reads the object.
    let mut builder = repo.treebuilder(Some(&first_tree)).unwrap();
    builder.insert("sub", first, GITLINK).unwrap();
    let tree = repo.find_tree(builder.write().unwrap()).unwrap();
    let parent = repo.find_commit(first).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "add submodule", &tree, &[&parent])
        .unwrap();

    let mut index = repo.index().unwrap();
    index.read_tree(&tree).unwrap();
    index.write().unwrap();
    std::fs::write(dir.path().join("note.md"), "a note").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/existing.md"), "in the submodule").unwrap();
    dir
}

fn mode_of(dir: &Path, rel: &str) -> Option<i32> {
    let repo = git2::Repository::open(dir).unwrap();
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    tree.get_path(Path::new(rel)).ok().map(|e| e.filemode())
}

fn assert_refused(result: turbovault_git::Result<turbovault_git::ChangesetResult>) {
    match result {
        Err(turbovault_git::Error::Core(turbovault_core::Error::ValidationError { reason })) => {
            assert!(reason.contains("submodule"), "{reason}")
        }
        other => panic!("expected a refusal naming the submodule, got {other:?}"),
    }
}

#[test]
fn a_note_in_a_submodule_folder_is_refused_and_the_submodule_stays() {
    let dir = vault_with_submodule();
    let vault = VaultRepo::open(dir.path()).unwrap();
    let head = vault.head_oid();

    assert_refused(
        vault.commit_changeset(&ChangePlan::new("new").create("sub/new.md", "by the agent")),
    );
    assert_refused(
        vault.commit_changeset(&ChangePlan::new("edit").upsert("sub/existing.md", "by the agent")),
    );
    assert_refused(vault.commit_changeset(&ChangePlan::new("replace").upsert("sub", "a file")));

    assert_eq!(vault.head_oid(), head, "nothing was committed");
    assert_eq!(mode_of(dir.path(), "sub"), Some(GITLINK));
    assert!(!dir.path().join("sub/new.md").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("sub/existing.md")).unwrap(),
        "in the submodule"
    );

    // The vault's own notes are still written.
    vault
        .commit_changeset(&ChangePlan::new("own").create("other.md", "x"))
        .unwrap();
    assert_eq!(mode_of(dir.path(), "sub"), Some(GITLINK));
}
