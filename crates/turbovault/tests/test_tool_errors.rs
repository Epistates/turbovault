//! A failed tool call tells the model what went wrong and what to do next.
//!
//! The error's kind travels in the result's `_meta`, so a client can tell a
//! missing note from bad input from a server fault; the text adds a next
//! step where there is one; and no absolute server path reaches the model.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;

/// A failed call's text, error kind and error data.
struct Failure {
    text: String,
    kind: Value,
    data: Value,
}

async fn call_failure(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Failure {
    let result = server
        .call_tool(name, arguments, &RequestContext::new())
        .await
        .unwrap_or_else(|error| panic!("{name} should fail inside its result, got {error}"));
    assert!(result.is_error(), "{name} unexpectedly succeeded");
    let meta = result.meta.clone().unwrap_or_default();
    Failure {
        text: result.first_text().unwrap_or_default().to_string(),
        kind: meta
            .get("io.turbomcp/errorKind")
            .cloned()
            .unwrap_or(Value::Null),
        data: meta
            .get("io.turbomcp/errorData")
            .cloned()
            .unwrap_or(Value::Null),
    }
}

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    let result = server
        .call_tool(name, arguments, &RequestContext::new())
        .await
        .expect("tool call");
    assert!(
        !result.is_error(),
        "{name} failed: {:?}",
        result.first_text()
    );
    result.structured_content.expect("structured content")
}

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
        json!({"name": "errors", "path": temp.path().to_string_lossy()}),
    )
    .await;
    (temp, server)
}

fn assert_no_server_path(failure: &Failure, temp: &TempDir) {
    let root = temp.path().to_string_lossy().to_string();
    let real = temp
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    for text in [failure.text.clone(), failure.data.to_string()] {
        assert!(
            !text.contains(&root) && !text.contains(&real),
            "absolute vault path leaked: {text}"
        );
    }
}

#[tokio::test]
async fn a_missing_note_is_not_found_with_close_matches() {
    let (temp, server) = vault_with_notes(&[
        ("projects/Plan.md", "# Plan\n"),
        ("projects/Plans archive.md", "# Old\n"),
        ("Unrelated.md", "# Other\n"),
    ])
    .await;

    let failure = call_failure(&server, "read_note", json!({"path": "Plan.md"})).await;
    assert_eq!(failure.kind, "resource_not_found");
    assert_eq!(failure.data["category"], "not_found");
    assert_eq!(failure.data["path"], "Plan.md");
    assert_eq!(failure.data["suggestions"][0], "projects/Plan.md");
    assert!(
        !failure.data["suggestions"]
            .as_array()
            .unwrap()
            .contains(&json!("Unrelated.md"))
    );
    assert!(
        failure.text.contains("Did you mean: projects/Plan.md"),
        "{}",
        failure.text
    );
    assert!(failure.text.contains("Use search"), "{}", failure.text);
    assert_no_server_path(&failure, &temp);

    let typo = call_failure(&server, "read_note", json!({"path": "projects/Plam.md"})).await;
    assert_eq!(typo.data["suggestions"][0], "projects/Plan.md");
}

#[tokio::test]
async fn a_protected_path_says_what_lives_there() {
    let (temp, server) = vault_with_notes(&[(".obsidian/app.json", "{}")]).await;

    let failure = call_failure(&server, "read_note", json!({"path": ".obsidian/app.json"})).await;
    assert_eq!(failure.kind, "permission_denied");
    assert_eq!(failure.data["category"], "permission_denied");
    assert!(
        failure.text.contains("Obsidian's settings and plugin code"),
        "{}",
        failure.text
    );
    assert_no_server_path(&failure, &temp);
}

#[tokio::test]
async fn a_path_leaving_the_vault_is_invalid_input() {
    let (temp, server) = vault_with_notes(&[]).await;

    let failure = call_failure(&server, "read_note", json!({"path": "../outside.md"})).await;
    assert_eq!(failure.kind, "invalid_params");
    assert_eq!(failure.data["category"], "invalid_input");
    assert!(
        failure.text.contains("relative to the vault root"),
        "{}",
        failure.text
    );
    assert_no_server_path(&failure, &temp);
}

#[tokio::test]
async fn a_stale_hash_says_to_read_again() {
    let (_temp, server) = vault_with_notes(&[("note.md", "first\n")]).await;

    let failure = call_failure(
        &server,
        "write_note",
        json!({"path": "note.md", "content": "second\n", "expected_hash": "0".repeat(64)}),
    )
    .await;
    assert_eq!(failure.kind, "invalid_params");
    assert_eq!(failure.data["category"], "conflict");
    assert!(failure.text.contains("Read it again"), "{}", failure.text);
}

#[tokio::test]
async fn no_active_vault_says_how_to_choose_one() {
    let server = ObsidianMcpServer::new().unwrap();

    let failure = call_failure(&server, "read_note", json!({"path": "note.md"})).await;
    assert_eq!(failure.kind, "unavailable");
    assert!(
        failure.text.contains("set_active_vault"),
        "{}",
        failure.text
    );
}

/// No message carries Rust's own wording: type names, `Some(...)`, or the
/// internal ticket ids the code once quoted.
fn assert_plain(failure: &Failure) {
    for rust in [
        "expected usize",
        "expected struct",
        "Some(",
        "None",
        "Not found in graph",
        "turbovault-",
    ] {
        assert!(
            !failure.text.contains(rust),
            "{rust:?} in: {}",
            failure.text
        );
    }
}

/// `read_note` on a folder or a file that isn't UTF-8 is bad input, said
/// plainly, not an I/O fault inside the server.
#[tokio::test]
async fn reading_a_folder_or_binary_file_is_bad_input() {
    let (temp, server) = vault_with_notes(&[("projects/Plan.md", "# Plan\n")]).await;
    std::fs::write(temp.path().join("Photo.md"), [0xff, 0xfe, 0x00, 0x9f]).unwrap();

    let folder = call_failure(&server, "read_note", json!({"path": "projects"})).await;
    assert_eq!(folder.data["category"], "invalid_input", "{}", folder.text);
    assert!(folder.text.contains("is a folder"), "{}", folder.text);
    assert!(!folder.text.contains("I/O error"), "{}", folder.text);

    let binary = call_failure(&server, "read_note", json!({"path": "Photo.md"})).await;
    assert_eq!(binary.data["category"], "invalid_input", "{}", binary.text);
    assert!(binary.text.contains("isn't UTF-8"), "{}", binary.text);
}

/// An unknown vault, as `list_vaults`'s `name` or any tool's `vault`, is
/// a tool error that lists the vaults there are.
#[tokio::test]
async fn an_unknown_vault_name_lists_the_registered_ones() {
    let (_temp, server) = vault_with_notes(&[]).await;
    let listed = call_failure(&server, "list_vaults", json!({"name": "nope"})).await;
    assert!(
        listed.text.contains("'nope'") && listed.text.contains("Registered vaults: errors"),
        "{}",
        listed.text
    );
    assert_plain(&listed);

    let named = call_failure(
        &server,
        "read_note",
        json!({"path": "a.md", "vault": "nope"}),
    )
    .await;
    assert!(
        named.text.contains("Registered vaults: errors"),
        "{}",
        named.text
    );
    let wrong_type = call_failure(&server, "read_note", json!({"path": "a.md", "vault": 7})).await;
    assert!(
        wrong_type.text.contains("Registered vaults: errors"),
        "{}",
        wrong_type.text
    );
}

/// What wasn't found is named for what it is.
#[tokio::test]
async fn a_missing_template_is_named() {
    let (_temp, server) = vault_with_notes(&[]).await;
    let failure = call_failure(
        &server,
        "create_from_template",
        json!({"template_id": "nope", "file_path": "New.md", "fields": "{}"}),
    )
    .await;
    assert!(
        failure.text.contains("Template nope not found"),
        "{}",
        failure.text
    );
    assert_plain(&failure);
}

/// A malformed argument is described in the schema's terms.
#[tokio::test]
async fn a_malformed_argument_is_described_plainly() {
    let (_temp, server) = vault_with_notes(&[("a.md", "# A\n")]).await;
    let limit = call_failure(&server, "search", json!({"query": "a", "limit": "ten"})).await;
    assert!(limit.text.contains("a whole number"), "{}", limit.text);
    assert_plain(&limit);

    let canvas = call_failure(
        &server,
        "write_canvas",
        json!({"path": "Board.canvas", "canvas": "not a canvas"}),
    )
    .await;
    assert!(canvas.text.contains("an object"), "{}", canvas.text);
    assert_plain(&canvas);
}

/// Each kind of conflict gets its own next step: a note that already exists
/// is not answered with "read it again and retry with that hash".
#[tokio::test]
async fn an_existing_note_conflict_says_how_to_replace_it() {
    let (_temp, server) = vault_with_notes(&[("a.md", "# A\n")]).await;
    let failure = call_failure(
        &server,
        "create_from_template",
        json!({"template_id": "doc", "file_path": "a.md", "fields": "{\"title\": \"A\", \"summary\": \"S\"}"}),
    )
    .await;
    assert!(failure.text.contains("already exists"), "{}", failure.text);
    assert!(
        failure.text.contains("choose another path"),
        "{}",
        failure.text
    );
    assert!(
        !failure.text.contains("changed since you read it"),
        "{}",
        failure.text
    );
}

/// A stale hash on a Git-backed vault says what changed, without Rust's
/// `Some(...)`, and to read the note again.
#[tokio::test]
#[serial_test::serial]
async fn a_stale_hash_on_a_git_vault_is_said_plainly() {
    let temp = TempDir::new().unwrap();
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    let repo = git2::Repository::init_opts(temp.path(), &opts).unwrap();
    let tree = repo
        .find_tree(repo.index().unwrap().write_tree().unwrap())
        .unwrap();
    let sig = git2::Signature::now("Init", "init@example").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    call(
        &server,
        "add_vault",
        json!({"name": "repo", "path": temp.path().to_string_lossy(), "write_backend": "git"}),
    )
    .await;
    call(
        &server,
        "write_note",
        json!({"path": "a.md", "content": "one\n"}),
    )
    .await;

    let failure = call_failure(
        &server,
        "write_note",
        json!({
            "path": "a.md",
            "content": "two\n",
            "expected_hash": "0123456789012345678901234567890123456789",
        }),
    )
    .await;
    assert!(
        failure.text.contains("changed since it was read"),
        "{}",
        failure.text
    );
    assert!(failure.text.contains("Read it again"), "{}", failure.text);
    assert_plain(&failure);
}
