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

/// A block for an entry the note doesn't have used to rewrite the entry
/// most like it and report success. It is refused now, the note is left
/// alone, and the error shows the text the block was closest to.
#[tokio::test]
async fn a_search_that_is_not_in_the_note_changes_nothing_and_shows_the_closest_text() {
    let original = "## 2026-11-27\nShipped the importer.\n\n## 2026-11-29\nFixed the build.\n";
    let (dir, manager) = vault_with_note(original).await;

    let error = edit(
        &manager,
        &block(
            "## 2026-11-28\nShipped the importer.",
            "## 2026-11-28\nShipped the exporter.",
        ),
    )
    .await
    .unwrap_err();

    assert!(matches!(error, Error::ValidationError { .. }), "{error:?}");
    let text = error.to_string();
    assert!(text.contains("not in the note"), "{text}");
    assert!(text.contains("lines 1 to 2 (97% similar)"), "{text}");
    assert!(
        text.contains("## 2026-11-27\nShipped the importer."),
        "{text}"
    );
    assert_eq!(note(&dir), original);

    // The same refusal on a dry run, which must not report a diff for an
    // edit that would not be made.
    let dry_run = manager
        .edit_file(
            Path::new("n.md"),
            &block("## 2026-11-28\nShipped the importer.", "x"),
            Precondition::ExpectExists,
            true,
            "edit_note n.md",
        )
        .await;
    assert!(dry_run.is_err());
}

/// The text shown in the refusal is the text to retry with: the same edit
/// with SEARCH copied from the error applies exactly.
#[tokio::test]
async fn retrying_with_the_text_from_the_refusal_applies() {
    let (dir, manager) = vault_with_note("---\nstatus: active\nstate: archived\n---\nBody\n").await;

    let error = edit(&manager, &block("status: archived", "status: done"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("line 3 (87% similar):\nstate: archived\n"),
        "{error}"
    );

    let result = edit(&manager, &block("state: archived", "state: done"))
        .await
        .unwrap();
    assert!(result.warnings.is_empty());
    assert_eq!(note(&dir), "---\nstatus: active\nstate: done\n---\nBody\n");
}

/// A dry run used to return the whole note with a marker on each line as its
/// diff, and a real edit returned no diff at all. Both return the same small
/// unified diff now, and only the real edit changes the note.
#[tokio::test]
async fn a_dry_run_and_the_edit_itself_report_the_same_unified_diff() {
    let original: String = (1..=200).map(|n| format!("line {n}\n")).collect();
    let (dir, manager) = vault_with_note(&original).await;
    let edits = block("line 100", "line one hundred");
    let expected = "@@ -97,7 +97,7 @@\n line 97\n line 98\n line 99\n-line 100\n+line one hundred\n line 101\n line 102\n line 103\n";

    let preview = manager
        .edit_file(
            Path::new("n.md"),
            &edits,
            Precondition::ExpectExists,
            true,
            "edit_note n.md",
        )
        .await
        .unwrap();
    assert_eq!(preview.diff_preview.as_deref(), Some(expected));
    assert_eq!(note(&dir), original);

    let edited = edit(&manager, &edits).await.unwrap();
    assert_eq!(edited.diff_preview.as_deref(), Some(expected));
    assert_eq!(
        note(&dir),
        original.replace("line 100\n", "line one hundred\n")
    );
}
