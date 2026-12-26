//! A note Git checks out with CRLF line endings (`*.md text eol=crlf`, or
//! `core.autocrlf=true`, Git for Windows' default) from a commit that holds
//! LF. Git calls the tree clean, so TurboVault has to as well: the working
//! file is compared with HEAD through Git's filters, and the token
//! `read_note` returns (the blob id of the bytes it read) is accepted as the
//! commit's, while the file still holds those bytes.

use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::Precondition;
use turbovault_core::config::{ServerConfig, VaultConfig, WriteBackend};
use turbovault_tools::{FileTools, WriteMode};
use turbovault_vault::VaultManager;

const EDIT: &str = "<<<<<<< SEARCH\nline two\n=======\nline 2\n>>>>>>> REPLACE";

/// A vault as a clone has it: CRLF in the working tree, LF in the commit.
/// Returns the committed blob of `note.md`.
fn crlf_checkout(dir: &Path) -> git2::Oid {
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main").unwrap();
    let repo = git2::Repository::init_opts(dir, &opts).unwrap();
    std::fs::write(dir.join(".gitattributes"), "*.md text eol=crlf\n").unwrap();
    std::fs::write(dir.join("note.md"), "line one\r\nline two\r\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new(".gitattributes")).unwrap();
    index.add_path(Path::new("note.md")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("Human", "human@example.com").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "seed", &tree, &[])
        .unwrap();
    let committed = tree.get_path(Path::new("note.md")).unwrap().id();
    assert_eq!(
        repo.find_blob(committed).unwrap().content(),
        b"line one\nline two\n",
        "precondition: the commit holds LF"
    );
    assert!(repo.statuses(None).unwrap().is_empty());
    committed
}

fn manager(dir: &Path) -> Arc<VaultManager> {
    let mut cfg = ServerConfig::new();
    cfg.vaults.push(
        VaultConfig::builder("vault", dir)
            .write_backend(WriteBackend::Git)
            .build()
            .unwrap(),
    );
    Arc::new(VaultManager::new(cfg).unwrap())
}

fn clean(dir: &Path) -> bool {
    git2::Repository::open(dir)
        .unwrap()
        .statuses(None)
        .unwrap()
        .is_empty()
}

#[tokio::test]
async fn a_note_checked_out_with_crlf_can_be_read_and_edited() {
    let tmp = TempDir::new().unwrap();
    let committed = crlf_checkout(tmp.path());
    let manager = manager(tmp.path());
    let files = FileTools::new(Arc::clone(&manager));

    let content = files.read_file("note.md").await.unwrap();
    // What read_note returns: the blob id of the bytes it read, CRLF and all.
    let hash = manager.hash_bytes(content.as_bytes()).unwrap();
    assert_ne!(hash, committed.to_string());

    files
        .edit_file(
            "note.md",
            EDIT,
            Precondition::ExpectBlob(hash),
            false,
            "edit_note note.md",
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(tmp.path().join("note.md")).unwrap(),
        b"line one\r\nline 2\r\n",
        "the note keeps its CRLF line endings"
    );
    assert!(clean(tmp.path()), "git status is clean after the edit");

    // The commit holds what `git add` would have stored: LF.
    let repo = git2::Repository::open(tmp.path()).unwrap();
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    let blob = tree.get_path(Path::new("note.md")).unwrap().id();
    assert_eq!(
        repo.find_blob(blob).unwrap().content(),
        b"line one\nline 2\n"
    );

    // And the next write, against the token read now, goes ahead too.
    let content = files.read_file("note.md").await.unwrap();
    let hash = manager.hash_bytes(content.as_bytes()).unwrap();
    files
        .write_file_with_mode(
            "note.md",
            "replaced\r\n",
            WriteMode::Overwrite,
            Precondition::ExpectBlob(hash),
            "write_note note.md",
        )
        .await
        .unwrap();
    assert!(clean(tmp.path()));
}

#[tokio::test]
async fn an_edit_without_a_hash_is_not_refused_as_a_local_change() {
    let tmp = TempDir::new().unwrap();
    crlf_checkout(tmp.path());
    let files = FileTools::new(manager(tmp.path()));
    files
        .edit_file(
            "note.md",
            EDIT,
            Precondition::ExpectExists,
            false,
            "edit_note note.md",
        )
        .await
        .unwrap();
    assert!(clean(tmp.path()));
}
