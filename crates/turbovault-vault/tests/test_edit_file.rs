//! `VaultManager::edit_file`, the SEARCH/REPLACE edit behind edit_note, on
//! real notes: what it changes, what it refuses, and what it leaves in the
//! note when it refuses.

use std::path::Path;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, Error, Precondition, VaultConfig};
use turbovault_vault::{EditResult, VaultManager};

/// A vault holding `content` in `n.md`.
async fn vault_with_note(content: &str) -> (TempDir, VaultManager) {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("n.md"), content).unwrap();
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("test", dir.path()).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (dir, manager)
}

fn block(search: &str, replace: &str) -> String {
    format!("<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE")
}

async fn edit(manager: &VaultManager, edits: &str) -> Result<EditResult, Error> {
    manager
        .edit_file(
            Path::new("n.md"),
            edits,
            Precondition::ExpectExists,
            false,
            "edit_note n.md",
        )
        .await
}

fn note(dir: &TempDir) -> String {
    std::fs::read_to_string(dir.path().join("n.md")).unwrap()
}

/// An empty SEARCH is how some agents ask to add text. It matched at byte 0,
/// so the new text went in front of the opening `---`, on the same line, and
/// the note no longer had frontmatter. Nothing was reported.
#[tokio::test]
async fn an_empty_search_is_refused_and_the_frontmatter_stays() {
    let original = "---\ntitle: Plan\ntags: [work]\n---\n# Plan\n";
    let (dir, manager) = vault_with_note(original).await;

    let error = edit(
        &manager,
        "<<<<<<< SEARCH\n=======\n## Next steps\n- ship it\n>>>>>>> REPLACE",
    )
    .await
    .unwrap_err();

    assert!(matches!(error, Error::ValidationError { .. }), "{error:?}");
    let text = error.to_string();
    assert!(text.contains("SEARCH text is empty"), "{text}");
    assert!(text.contains("write_note"), "{text}");
    assert_eq!(note(&dir), original);
    let parsed = manager.parse_file(Path::new("n.md")).await.unwrap();
    assert_eq!(parsed.frontmatter.unwrap().data["title"], "Plan");
}

/// A block's lines reach the engine joined by `\n`. A multi-line edit of a
/// note with Windows line endings used to leave bare `\n` inside the lines
/// it replaced, and to report a close match for text that was there exactly.
#[tokio::test]
async fn a_multi_line_edit_keeps_crlf_line_endings() {
    let (dir, manager) =
        vault_with_note("# Tasks\r\n- [ ] one\r\n- [ ] two\r\n- [ ] three\r\n").await;

    let result = edit(
        &manager,
        &block("- [ ] one\n- [ ] two", "- [x] one\n- [x] two"),
    )
    .await
    .unwrap();

    assert_eq!(
        note(&dir),
        "# Tasks\r\n- [x] one\r\n- [x] two\r\n- [ ] three\r\n"
    );
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}
