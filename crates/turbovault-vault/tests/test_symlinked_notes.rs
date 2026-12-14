//! A note that is a symlink inside the vault is read, copied and parsed as the
//! note it leads to, as it was before reads were made to refuse links. A link
//! is followed only to a regular file inside the vault and outside the
//! protected folders; anywhere else it is refused. Writing to a symlinked note
//! replaces the link and never the file the link points to, and what undo
//! keeps is the text the note had.
//!
//! The scan never lists a note that is a symlink, so a read of one has to
//! work by name, and the scan and the reads must still agree about the notes
//! the scan does list.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use tempfile::TempDir;
use turbovault_core::{Error, Precondition, ServerConfig, VaultConfig, compute_hash};
use turbovault_vault::VaultManager;

/// A vault, and a folder beside it standing in for the rest of the machine.
struct Fixture {
    _root: TempDir,
    vault: PathBuf,
    outside: PathBuf,
    manager: VaultManager,
}

fn fixture() -> Fixture {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(vault.join("real.md"), "# Real\n").unwrap();

    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("test", &vault).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    Fixture {
        _root: root,
        vault,
        outside,
        manager,
    }
}

fn link(target: impl AsRef<Path>, at: impl AsRef<Path>) {
    std::os::unix::fs::symlink(target, at).unwrap();
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).unwrap().is_symlink()
}

#[tokio::test]
async fn a_symlinked_note_reads_copies_and_parses_as_the_note_it_leads_to() {
    let f = fixture();
    link("real.md", f.vault.join("alias.md"));
    std::fs::create_dir(f.vault.join("folder")).unwrap();
    std::fs::write(f.vault.join("folder/deep.md"), "# Deep\n").unwrap();
    link("folder", f.vault.join("shelf"));

    let alias = f.manager.read_file(Path::new("alias.md")).await.unwrap();
    assert_eq!(alias, "# Real\n");
    let shelved = f
        .manager
        .read_file(Path::new("shelf/deep.md"))
        .await
        .unwrap();
    assert_eq!(shelved, "# Deep\n");

    f.manager
        .copy_file(
            Path::new("alias.md"),
            Path::new("copy.md"),
            Precondition::ExpectAbsent,
            "copy",
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(f.vault.join("copy.md")).unwrap(),
        "# Real\n"
    );
    assert!(!is_link(&f.vault.join("copy.md")));

    let parsed = f.manager.parse_file(Path::new("alias.md")).await.unwrap();
    assert!(parsed.content.contains("Real"));
}

/// The scan lists a link to a file that is not a note as an attachment, and
/// does not list a link named like a note. What it lists can be read, and a
/// note it does not list can still be read by name.
#[tokio::test]
async fn the_scan_and_the_reads_agree_about_symlinks() {
    let f = fixture();
    std::fs::write(f.vault.join("photo.png"), "png").unwrap();
    link("photo.png", f.vault.join("photo-link.png"));
    link("real.md", f.vault.join("alias.md"));

    let listed: Vec<String> = f
        .manager
        .scan_vault()
        .await
        .unwrap()
        .iter()
        .map(|path| f.manager.relative_path(path))
        .collect();
    assert_eq!(listed, ["real.md"], "the scan lists no symlinked note");

    // The attachment link is listed to the link graph and copies as bytes.
    f.manager
        .copy_file(
            Path::new("photo-link.png"),
            Path::new("copied.png"),
            Precondition::ExpectAbsent,
            "copy",
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(f.vault.join("copied.png")).unwrap(), b"png");
    // And the note it does not list reads by name.
    assert_eq!(
        f.manager.read_file(Path::new("alias.md")).await.unwrap(),
        "# Real\n"
    );
}

#[tokio::test]
async fn a_symlink_out_of_the_vault_is_refused_by_every_read() {
    let f = fixture();
    std::fs::write(f.outside.join("secret.md"), "secret").unwrap();
    link(f.outside.join("secret.md"), f.vault.join("leak.md"));
    link(&f.outside, f.vault.join("elsewhere"));

    for path in ["leak.md", "elsewhere/secret.md"] {
        match f.manager.read_file(Path::new(path)).await {
            Err(Error::PathTraversalAttempt { .. }) => {}
            other => panic!("read of {path} should leave the vault: {other:?}"),
        }
        assert!(matches!(
            f.manager.parse_file(Path::new(path)).await,
            Err(Error::PathTraversalAttempt { .. })
        ));
        assert!(matches!(
            f.manager
                .copy_file(
                    Path::new(path),
                    Path::new("stolen.md"),
                    Precondition::ExpectAbsent,
                    "copy"
                )
                .await,
            Err(Error::PathTraversalAttempt { .. })
        ));
    }
    assert!(!f.vault.join("stolen.md").exists());
}

#[tokio::test]
async fn a_symlink_into_a_protected_folder_is_refused_by_every_read() {
    let f = fixture();
    for folder in [".obsidian", ".turbovault", ".git"] {
        std::fs::create_dir_all(f.vault.join(folder)).unwrap();
        std::fs::write(f.vault.join(folder).join("file"), "inside").unwrap();
        link(
            format!("{folder}/file"),
            f.vault.join(format!("via{folder}.md")),
        );
        let name = format!("via{folder}.md");
        match f.manager.read_file(Path::new(&name)).await {
            Err(Error::ProtectedPath { .. }) => {}
            other => panic!("{name} should be refused as protected: {other:?}"),
        }
        assert!(matches!(
            f.manager
                .copy_file(
                    Path::new(&name),
                    Path::new("copied.md"),
                    Precondition::ExpectAbsent,
                    "copy"
                )
                .await,
            Err(Error::ProtectedPath { .. })
        ));
    }
}

/// Replacing a symlinked note replaces the link, as it always has. The file it
/// pointed to is another note, and is left as it was. The write is held to the
/// text the note showed, which is the text of the file it leads to.
#[tokio::test]
async fn writing_a_symlinked_note_replaces_the_link_and_not_its_target() {
    let f = fixture();
    link("real.md", f.vault.join("alias.md"));

    let stale = f
        .manager
        .write_file(
            Path::new("alias.md"),
            "new",
            Precondition::ExpectBlob(compute_hash("# Other\n")),
            "write",
        )
        .await;
    assert!(
        matches!(stale, Err(Error::ConcurrencyError { .. })),
        "{stale:?}"
    );
    assert!(is_link(&f.vault.join("alias.md")));

    f.manager
        .write_file(
            Path::new("alias.md"),
            "new",
            Precondition::ExpectBlob(compute_hash("# Real\n")),
            "write",
        )
        .await
        .unwrap();
    assert!(!is_link(&f.vault.join("alias.md")));
    assert_eq!(
        std::fs::read_to_string(f.vault.join("alias.md")).unwrap(),
        "new"
    );
    assert_eq!(
        std::fs::read_to_string(f.vault.join("real.md")).unwrap(),
        "# Real\n"
    );
}

#[tokio::test]
async fn deleting_a_symlinked_note_removes_the_link_and_not_its_target() {
    let f = fixture();
    link("real.md", f.vault.join("alias.md"));

    f.manager
        .delete_file(
            Path::new("alias.md"),
            Precondition::ExpectBlob(compute_hash("# Real\n")),
            "delete",
        )
        .await
        .unwrap();
    assert!(std::fs::symlink_metadata(f.vault.join("alias.md")).is_err());
    assert_eq!(
        std::fs::read_to_string(f.vault.join("real.md")).unwrap(),
        "# Real\n"
    );
}

#[tokio::test]
async fn moving_a_symlinked_note_moves_the_link_and_not_its_target() {
    let f = fixture();
    link("real.md", f.vault.join("alias.md"));

    f.manager
        .move_file(
            Path::new("alias.md"),
            Path::new("moved.md"),
            Precondition::Blind,
            Precondition::ExpectAbsent,
            "move",
        )
        .await
        .unwrap();
    assert!(std::fs::symlink_metadata(f.vault.join("alias.md")).is_err());
    assert_eq!(
        std::fs::read_to_string(f.vault.join("real.md")).unwrap(),
        "# Real\n"
    );
    assert_eq!(
        std::fs::read_to_string(f.vault.join("moved.md")).unwrap(),
        "# Real\n"
    );
}

/// A link to a note that is not there yet is a name a note may be created at.
/// Creating it replaces the link, and nothing outside the vault is touched.
#[tokio::test]
async fn a_note_can_be_created_where_a_dangling_symlink_is() {
    let f = fixture();
    link("later.md", f.vault.join("alias.md"));

    f.manager
        .write_file(
            Path::new("alias.md"),
            "created",
            Precondition::ExpectAbsent,
            "write",
        )
        .await
        .unwrap();
    assert!(!is_link(&f.vault.join("alias.md")));
    assert_eq!(
        std::fs::read_to_string(f.vault.join("alias.md")).unwrap(),
        "created"
    );
    assert!(!f.vault.join("later.md").exists());
}

/// A link to somewhere outside the vault is never written through, and the
/// write does not get as far as reading what it points to.
#[tokio::test]
async fn nothing_is_written_through_a_symlink_to_outside_the_vault() {
    let f = fixture();
    std::fs::write(f.outside.join("secret.md"), "secret").unwrap();
    link(f.outside.join("secret.md"), f.vault.join("leak.md"));
    link(f.outside.join("new.md"), f.vault.join("fresh.md"));

    for path in ["leak.md", "fresh.md"] {
        let written = f
            .manager
            .write_file(Path::new(path), "overwritten", Precondition::Blind, "write")
            .await;
        assert!(
            matches!(written, Err(Error::PathTraversalAttempt { .. })),
            "{written:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(f.outside.join("secret.md")).unwrap(),
        "secret"
    );
    assert!(!f.outside.join("new.md").exists());
}
