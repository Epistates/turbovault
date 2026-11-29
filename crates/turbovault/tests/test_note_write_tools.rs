//! The single-note write tools, called by name through the MCP server:
//! write_note, edit_note, update_frontmatter and manage_tags. What each one
//! changes, what it leaves alone, what it refuses, and what it tells the
//! caller afterwards.

mod output_schema;

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;

/// A successful call's structured result, held to the tool's outputSchema.
async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    let result = server
        .call_tool(name, arguments, &RequestContext::new())
        .await
        .unwrap_or_else(|error| panic!("{name} failed: {error}"));
    assert!(
        !result.is_error(),
        "{name} returned an error: {:?}",
        result.first_text()
    );
    let structured = result.structured_content.expect("structured content");
    output_schema::assert_matches_output_schema(server, name, &structured);
    structured
}

/// A failed call's text and the category in its error data.
async fn call_failure(server: &ObsidianMcpServer, name: &str, arguments: Value) -> (String, Value) {
    let result = server
        .call_tool(name, arguments, &RequestContext::new())
        .await
        .unwrap_or_else(|error| panic!("{name} should fail inside its result, got {error}"));
    assert!(
        result.is_error(),
        "{name} unexpectedly succeeded: {:?}",
        result.structured_content
    );
    let meta = result.meta.clone().unwrap_or_default();
    let category = meta
        .get("io.turbomcp/errorData")
        .and_then(|data| data.get("category"))
        .cloned()
        .unwrap_or(Value::Null);
    (
        result.first_text().unwrap_or_default().to_string(),
        category,
    )
}

/// A plain-folder vault holding `notes`, registered and active.
async fn vault_with_notes(notes: &[(&str, &str)]) -> (TempDir, ObsidianMcpServer) {
    let temp = TempDir::new().unwrap();
    for (path, content) in notes {
        let full = temp.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }
    let server = ObsidianMcpServer::new().unwrap();
    call(
        &server,
        "add_vault",
        json!({"name": "notes", "path": temp.path().to_string_lossy()}),
    )
    .await;
    (temp, server)
}

fn read(temp: &TempDir, path: &str) -> String {
    std::fs::read_to_string(temp.path().join(path)).unwrap()
}

fn modified(temp: &TempDir, path: &str) -> std::time::SystemTime {
    std::fs::metadata(temp.path().join(path))
        .unwrap()
        .modified()
        .unwrap()
}

const PLAN: &str = "\
---
# reviewed quarterly
title: \"Plan\"   # shown in dashboards
version: 1.10
phone: +15551234567
empty:
aliases: [QP, \"Q-Plan\"]
tags: [work, home]
status: draft
---
# Body
";

// ==================== update_frontmatter ====================

#[tokio::test]
async fn update_frontmatter_rewrites_only_the_keys_that_change() {
    let (temp, server) = vault_with_notes(&[("plan.md", PLAN)]).await;

    let updated = call(
        &server,
        "update_frontmatter",
        json!({"path": "plan.md", "frontmatter": {"status": "done", "empty": null, "title": "Plan"}}),
    )
    .await;

    assert_eq!(
        read(&temp, "plan.md"),
        PLAN.replace("status: draft", "status: done")
            .replace("empty:\n", "")
    );
    assert_eq!(updated["data"]["status"], "updated");
    assert_eq!(updated["data"]["keys_set"], json!(["status"]));
    assert_eq!(updated["data"]["keys_removed"], json!(["empty"]));
}

#[tokio::test]
async fn update_frontmatter_that_changes_nothing_writes_nothing() {
    let (temp, server) = vault_with_notes(&[("plan.md", PLAN)]).await;
    let before = modified(&temp, "plan.md");

    let unchanged = call(
        &server,
        "update_frontmatter",
        json!({"path": "plan.md", "frontmatter": {"status": "draft", "gone": null}}),
    )
    .await;

    assert_eq!(unchanged["data"]["status"], "unchanged");
    assert_eq!(unchanged["data"]["keys_set"], json!([]));
    assert_eq!(unchanged["data"]["keys_removed"], json!([]));
    assert_eq!(read(&temp, "plan.md"), PLAN);
    assert_eq!(modified(&temp, "plan.md"), before);
}

/// A note saved on Windows, with a byte order mark, Windows line endings
/// and values a YAML serializer would rewrite. Only the changed keys' lines
/// change, and they take the note's line ending.
#[tokio::test]
async fn frontmatter_changes_keep_a_windows_note_as_it_was_written() {
    const WINDOWS: &str = "\u{feff}---\r\n\
        weight: 007\r\n\
        ratio: 1e3\r\n\
        summary: >\r\n  folded\r\n  text\r\n\
        tags:\r\n  - work\r\n\
        status: draft\r\n\
        ---\r\n# Body\r\n";
    let (temp, server) = vault_with_notes(&[("win.md", WINDOWS)]).await;

    let updated = call(
        &server,
        "update_frontmatter",
        json!({"path": "win.md", "frontmatter": {"status": "done", "owner": "Dana"}}),
    )
    .await;
    assert_eq!(updated["data"]["keys_set"], json!(["status", "owner"]));
    let tagged = call(
        &server,
        "manage_tags",
        json!({"path": "win.md", "operation": "add", "tags": ["urgent"]}),
    )
    .await;
    assert_eq!(tagged["data"]["tags"], json!(["work", "urgent"]));

    assert_eq!(
        read(&temp, "win.md"),
        WINDOWS
            .replace("status: draft\r\n", "status: done\r\nowner: Dana\r\n")
            .replace("  - work\r\n", "  - work\r\n  - urgent\r\n")
    );
}

// ==================== manage_tags ====================

#[tokio::test]
async fn manage_tags_rewrites_only_the_tags_entry() {
    let (temp, server) = vault_with_notes(&[("plan.md", PLAN)]).await;

    let added = call(
        &server,
        "manage_tags",
        json!({"path": "plan.md", "operation": "add", "tags": ["#urgent", "work"]}),
    )
    .await;

    assert_eq!(
        read(&temp, "plan.md"),
        PLAN.replace("tags: [work, home]", "tags: [work, home, urgent]")
    );
    assert_eq!(added["data"]["status"], "updated");
    assert_eq!(added["data"]["tags"], json!(["work", "home", "urgent"]));
}

#[tokio::test]
async fn manage_tags_that_changes_nothing_writes_nothing() {
    let (temp, server) = vault_with_notes(&[("plan.md", PLAN)]).await;
    let before = modified(&temp, "plan.md");

    for (operation, tag) in [("remove", "nonexistent"), ("add", "work")] {
        let unchanged = call(
            &server,
            "manage_tags",
            json!({"path": "plan.md", "operation": operation, "tags": [tag]}),
        )
        .await;
        assert_eq!(unchanged["data"]["status"], "unchanged", "{operation}");
        assert_eq!(unchanged["data"]["tags"], json!(["work", "home"]));
    }

    assert_eq!(read(&temp, "plan.md"), PLAN);
    assert_eq!(modified(&temp, "plan.md"), before);
}

#[tokio::test]
async fn manage_tags_refuses_to_add_text_that_cannot_be_a_tag() {
    let (temp, server) = vault_with_notes(&[("plan.md", PLAN)]).await;

    for bad in ["two words", "1984"] {
        let (text, category) = call_failure(
            &server,
            "manage_tags",
            json!({"path": "plan.md", "operation": "add", "tags": [bad]}),
        )
        .await;
        assert_eq!(category, "invalid_input", "{bad}: {text}");
        assert!(text.contains("can't be a tag"), "{text}");
        assert!(text.contains(bad), "{text}");
    }
    assert_eq!(read(&temp, "plan.md"), PLAN);
}

// ==================== write_note ====================

/// A path with no extension would make a file that isn't a note, so it is
/// refused with the fix. Any extension is written as asked.
#[tokio::test]
async fn write_note_refuses_a_path_with_no_extension() {
    let (temp, server) = vault_with_notes(&[]).await;

    let (text, category) = call_failure(
        &server,
        "write_note",
        json!({"path": "inbox/NoExtension", "content": "# Idea\n"}),
    )
    .await;
    assert_eq!(category, "invalid_input", "{text}");
    assert!(text.contains("inbox/NoExtension.md"), "{text}");
    assert!(!temp.path().join("inbox").exists());

    for path in ["inbox/Idea.md", "inbox/Shout.MD", "inbox/data.txt"] {
        call(
            &server,
            "write_note",
            json!({"path": path, "content": "# Idea\n"}),
        )
        .await;
        assert_eq!(read(&temp, path), "# Idea\n");
    }
}

// ==================== edit_note ====================

const LOG: &str = "## 2026-11-27\nShipped the importer.\n\n## 2026-11-29\nFixed the build.\n";

fn block(search: &str, replace: &str) -> String {
    format!("<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE")
}

/// A block for an entry the note doesn't have. The entry most like it used
/// to be rewritten, with a success and a warning that named no text.
#[tokio::test]
async fn edit_note_refuses_text_that_is_only_similar_and_shows_the_closest_passage() {
    let (temp, server) = vault_with_notes(&[("log.md", LOG)]).await;

    let (text, category) = call_failure(
        &server,
        "edit_note",
        json!({
            "path": "log.md",
            "edits": block(
                "## 2026-11-28\nShipped the importer.",
                "## 2026-11-28\nShipped the exporter."
            ),
        }),
    )
    .await;

    assert_eq!(category, "invalid_input", "{text}");
    assert!(text.contains("not in the note"), "{text}");
    assert!(text.contains("lines 1 to 2 (97% similar)"), "{text}");
    assert!(
        text.contains("## 2026-11-27\nShipped the importer."),
        "{text}"
    );
    assert_eq!(read(&temp, "log.md"), LOG);
}

/// An empty SEARCH used to put the new text in front of the frontmatter.
#[tokio::test]
async fn edit_note_refuses_an_empty_search_and_says_how_to_add_text() {
    let (temp, server) = vault_with_notes(&[("plan.md", PLAN)]).await;

    let (text, category) = call_failure(
        &server,
        "edit_note",
        json!({
            "path": "plan.md",
            "edits": "<<<<<<< SEARCH\n=======\n## Next steps\n>>>>>>> REPLACE",
        }),
    )
    .await;

    assert_eq!(category, "invalid_input", "{text}");
    assert!(text.contains("SEARCH text is empty"), "{text}");
    assert!(text.contains("`append` or `prepend`"), "{text}");
    assert_eq!(read(&temp, "plan.md"), PLAN);
}

/// Whitespace and indentation may differ, and the edit says when they did.
#[tokio::test]
async fn edit_note_accepts_a_difference_in_whitespace_and_reports_it() {
    let (temp, server) =
        vault_with_notes(&[("list.md", "- one\n    - nested   item\n- two\n")]).await;

    let edited = call(
        &server,
        "edit_note",
        json!({"path": "list.md", "edits": block("- nested item", "- nested item, done")}),
    )
    .await;

    assert_eq!(
        read(&temp, "list.md"),
        "- one\n- nested item, done\n- two\n"
    );
    assert_eq!(
        edited["data"]["warnings"],
        json!(["Block 1 used whitespace-insensitive matching"])
    );
}

/// A dry run of a one-line edit to a long note used to return the whole
/// note as its diff (150 KB for a 150 KB note), and the edit itself returned
/// none.
#[tokio::test]
async fn edit_note_returns_a_small_unified_diff_on_a_dry_run_and_on_the_edit() {
    let long: String = (1..=5_000)
        .map(|n| format!("- item {n} of a long list\n"))
        .collect();
    assert!(long.len() > 100_000);
    let (temp, server) = vault_with_notes(&[("long.md", &long)]).await;
    let arguments = json!({
        "path": "long.md",
        "edits": block("- item 2500 of a long list", "- item 2500, done"),
    });
    let expected = "@@ -2497,7 +2497,7 @@\n \
                    - item 2497 of a long list\n \
                    - item 2498 of a long list\n \
                    - item 2499 of a long list\n\
                    -- item 2500 of a long list\n\
                    +- item 2500, done\n \
                    - item 2501 of a long list\n \
                    - item 2502 of a long list\n \
                    - item 2503 of a long list\n";

    let mut dry_run = arguments.clone();
    dry_run["dry_run"] = json!(true);
    let preview = call(&server, "edit_note", dry_run).await;
    assert_eq!(preview["data"]["diff_preview"], expected);
    assert_eq!(read(&temp, "long.md"), long);

    let edited = call(&server, "edit_note", arguments).await;
    assert_eq!(edited["data"]["diff_preview"], expected);
    assert_eq!(
        read(&temp, "long.md"),
        long.replace("- item 2500 of a long list\n", "- item 2500, done\n")
    );
}

// ==================== The hash a write returns ====================

/// The `hash` read_note reports for `chain.md`.
async fn read_hash(server: &ObsidianMcpServer) -> Value {
    call(server, "read_note", json!({"path": "chain.md"})).await["data"]["hash"].clone()
}

/// Every write returns the note's new `hash`, the value read_note reports,
/// so a run of changes to one note needs no read between them.
async fn each_write_returns_the_hash_for_the_next(server: &ObsidianMcpServer, message: bool) {
    let with_message = |mut arguments: Value, tool: &str| {
        if message {
            arguments["commit_message"] = json!(format!("{tool} chain.md"));
        }
        arguments
    };
    let written = call(
        server,
        "write_note",
        with_message(
            json!({"path": "chain.md", "content": "---\nstatus: draft\n---\n# Chain\n\nFirst line.\n"}),
            "write_note",
        ),
    )
    .await;
    assert_eq!(written["data"]["hash"], read_hash(server).await);

    let appended = call(
        server,
        "write_note",
        with_message(
            json!({
                "path": "chain.md",
                "content": "Second line.",
                "mode": "append",
                "expected_hash": written["data"]["hash"],
            }),
            "write_note",
        ),
    )
    .await;
    assert_eq!(appended["data"]["hash"], read_hash(server).await);
    assert_ne!(appended["data"]["hash"], written["data"]["hash"]);

    let edit = json!({
        "path": "chain.md",
        "edits": block("First line.", "First line, edited."),
        "expected_hash": appended["data"]["hash"],
    });
    let mut dry_run = edit.clone();
    dry_run["dry_run"] = json!(true);
    let preview = call(server, "edit_note", dry_run).await;
    assert_eq!(
        preview["data"]["hash"], appended["data"]["hash"],
        "a dry run leaves the note, and its hash, as they were"
    );
    let edited = call(server, "edit_note", with_message(edit, "edit_note")).await;
    assert_eq!(edited["data"]["hash"], read_hash(server).await);
    assert_eq!(edited["data"]["hash"], edited["data"]["new_hash"]);
    assert_eq!(edited["data"]["hash"], preview["data"]["new_hash"]);

    let updated = call(
        server,
        "update_frontmatter",
        with_message(
            json!({
                "path": "chain.md",
                "frontmatter": {"status": "done"},
                "expected_hash": edited["data"]["hash"],
            }),
            "update_frontmatter",
        ),
    )
    .await;
    assert_eq!(updated["data"]["hash"], read_hash(server).await);

    let tagged = call(
        server,
        "manage_tags",
        with_message(
            json!({
                "path": "chain.md",
                "operation": "add",
                "tags": ["chained"],
                "expected_hash": updated["data"]["hash"],
            }),
            "manage_tags",
        ),
    )
    .await;
    assert_eq!(tagged["data"]["hash"], read_hash(server).await);

    // A hash from earlier in the chain is stale now, for every write tool.
    let (text, category) = call_failure(
        server,
        "manage_tags",
        json!({
            "path": "chain.md",
            "operation": "add",
            "tags": ["late"],
            "expected_hash": updated["data"]["hash"],
            "commit_message": "late",
        }),
    )
    .await;
    assert_eq!(category, "conflict", "{text}");

    // get_notes_info reports the same hash on request, and only then.
    let info = call(
        server,
        "get_notes_info",
        json!({"paths": ["chain.md", "missing.md"], "include_hash": true}),
    )
    .await;
    assert_eq!(info["data"][0]["hash"], tagged["data"]["hash"]);
    assert!(info["data"][1].get("hash").is_none());
    let info = call(server, "get_notes_info", json!({"paths": ["chain.md"]})).await;
    assert!(info["data"][0].get("hash").is_none());
}

#[tokio::test]
async fn each_write_returns_the_hash_for_the_next_on_a_plain_folder_vault() {
    let (_temp, server) = vault_with_notes(&[]).await;
    each_write_returns_the_hash_for_the_next(&server, false).await;
}

/// On a Git-backed vault the hash is a Git blob id, as it is for read_note.
#[tokio::test]
#[serial_test::serial]
async fn each_write_returns_the_hash_for_the_next_on_a_git_vault() {
    let (_temp, server) = git_vault_requiring_commit_messages().await;
    each_write_returns_the_hash_for_the_next(&server, true).await;
    let read = call(&server, "read_note", json!({"path": "chain.md"})).await;
    assert_eq!(read["data"]["hash"].as_str().unwrap().len(), 40);
}

/// get_notes_info lists a file it can't read as a note without a hash.
#[tokio::test]
async fn get_notes_info_omits_the_hash_of_a_file_that_is_not_text() {
    let (temp, server) = vault_with_notes(&[("note.md", "# Note\n")]).await;
    std::fs::write(temp.path().join("latin1.md"), b"Caf\xe9\n").unwrap();

    let info = call(
        &server,
        "get_notes_info",
        json!({"paths": ["note.md", "latin1.md"], "include_hash": true}),
    )
    .await;
    assert!(info["data"][0]["hash"].is_string());
    assert_eq!(info["data"][1]["exists"], true);
    assert!(info["data"][1].get("hash").is_none());
}

// ==================== Commit messages ====================

/// A Git-backed vault that requires a commit message, holding `PLAN` in
/// `plan.md`, committed.
async fn git_vault_requiring_commit_messages() -> (TempDir, ObsidianMcpServer) {
    use turbovault_core::config::{VaultConfig, VaultGitConfig, WriteBackend};

    let temp = TempDir::new().unwrap();
    let mut options = git2::RepositoryInitOptions::new();
    options.initial_head("main");
    let repo = git2::Repository::init_opts(temp.path(), &options).unwrap();
    std::fs::write(temp.path().join("plan.md"), PLAN).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("plan.md")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let signature = git2::Signature::now("Init", "init@example").unwrap();
    repo.commit(Some("HEAD"), &signature, &signature, "init", &tree, &[])
        .unwrap();

    let config = VaultConfig::builder("notes", temp.path())
        .write_backend(WriteBackend::Git)
        .git(VaultGitConfig::default().with_require_commit_message(true))
        .build()
        .unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    server.multi_vault().add_vault(config).await.unwrap();
    server
        .multi_vault()
        .set_active_vault("notes")
        .await
        .unwrap();
    (temp, server)
}

/// A vault that requires a commit message needs one for a commit. A call
/// that changes nothing, or an edit_note dry run, commits nothing, so it is
/// answered without one.
#[tokio::test]
#[serial_test::serial]
async fn a_call_that_changes_nothing_needs_no_commit_message() {
    let (temp, server) = git_vault_requiring_commit_messages().await;

    let unchanged = call(
        &server,
        "update_frontmatter",
        json!({"path": "plan.md", "frontmatter": {"status": "draft"}}),
    )
    .await;
    assert_eq!(unchanged["data"]["status"], "unchanged");
    let unchanged = call(
        &server,
        "manage_tags",
        json!({"path": "plan.md", "operation": "add", "tags": ["work"]}),
    )
    .await;
    assert_eq!(unchanged["data"]["status"], "unchanged");

    // The hash a caller gave still holds when nothing needs committing.
    let stale = "0".repeat(40);
    for (tool, arguments) in [
        (
            "update_frontmatter",
            json!({"path": "plan.md", "frontmatter": {"status": "draft"}, "expected_hash": stale}),
        ),
        (
            "manage_tags",
            json!({"path": "plan.md", "operation": "add", "tags": ["work"], "expected_hash": stale}),
        ),
    ] {
        let (text, category) = call_failure(&server, tool, arguments).await;
        assert_eq!(category, "conflict", "{tool}: {text}");
    }
    let current =
        call(&server, "read_note", json!({"path": "plan.md"})).await["data"]["hash"].clone();
    let unchanged = call(
        &server,
        "update_frontmatter",
        json!({"path": "plan.md", "frontmatter": {"status": "draft"}, "expected_hash": current}),
    )
    .await;
    assert_eq!(unchanged["data"]["status"], "unchanged");

    // A dry run commits nothing either, and leaves the note as it was.
    let preview = call(
        &server,
        "edit_note",
        json!({
            "path": "plan.md",
            "edits": block("status: draft", "status: done"),
            "dry_run": true,
        }),
    )
    .await;
    assert!(
        preview["data"]["diff_preview"]
            .as_str()
            .unwrap()
            .contains("+status: done"),
        "{preview}"
    );
    assert_eq!(read(&temp, "plan.md"), PLAN);
    let (text, _) = call_failure(
        &server,
        "edit_note",
        json!({"path": "plan.md", "edits": block("status: draft", "status: done")}),
    )
    .await;
    assert!(text.contains("commit message"), "{text}");

    let done = PLAN.replace("status: draft", "status: done");
    let tagged = done.replace("tags: [work, home]", "tags: [work, home, urgent]");
    for (tool, arguments, before, after) in [
        (
            "update_frontmatter",
            json!({"path": "plan.md", "frontmatter": {"status": "done"}}),
            PLAN,
            done.as_str(),
        ),
        (
            "manage_tags",
            json!({"path": "plan.md", "operation": "add", "tags": ["urgent"]}),
            done.as_str(),
            tagged.as_str(),
        ),
    ] {
        let (text, _) = call_failure(&server, tool, arguments.clone()).await;
        assert!(text.contains("commit message"), "{tool}: {text}");
        assert_eq!(read(&temp, "plan.md"), before, "{tool}");

        let mut with_message = arguments;
        with_message["commit_message"] = json!(format!("{tool}: plan"));
        let updated = call(&server, tool, with_message).await;
        assert_eq!(updated["data"]["status"], "updated", "{tool}");
        assert_eq!(read(&temp, "plan.md"), after, "{tool}");
    }
}
