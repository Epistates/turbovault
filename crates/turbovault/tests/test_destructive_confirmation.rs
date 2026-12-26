//! A call that replaces or removes an existing note asks the user first,
//! when the client supports elicitation, and the question names what it
//! is about: every note, and the folder a vault path really leads to.
//!
//! Several such calls went ahead without asking: a blind `write_note`, a
//! batch `CreateNote` with `force`, `visualize` onto any file, and
//! `generate_index` and the rollback of a create, which replace or delete
//! a note. A batch's prompt named its first ten deletes and counted the
//! rest, so the one that mattered could hide past the cut, and `add_vault`
//! showed a path as typed, so a symlink read as the folder holding it.

mod mcp_session;
use mcp_session::Direct;

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;
use turbovault::ObsidianMcpServer;

use mcp_session::RecordingSession;

/// Who makes a call: a client that can't be asked anything, or one whose
/// user answers as `session` says.
enum Caller {
    Plain,
    Session(Arc<RecordingSession>),
}

fn context(session: &Arc<RecordingSession>) -> Caller {
    Caller::Session(Arc::clone(session))
}

fn declining() -> Arc<RecordingSession> {
    RecordingSession::eliciting(json!({"action": "decline"}))
}

fn accepting() -> Arc<RecordingSession> {
    RecordingSession::eliciting(json!({"action": "accept", "content": {"confirm": true}}))
}

/// The tool's structured result, or the text of its refusal.
async fn call(
    server: &ObsidianMcpServer,
    name: &str,
    arguments: Value,
    ctx: &Caller,
) -> Result<Value, String> {
    let result = match ctx {
        Caller::Plain => server
            .call(name, arguments)
            .await
            .map_err(|e| e.to_string()),
        Caller::Session(session) => session
            .connect(server)
            .await
            .call_tool(name)
            .arguments(arguments)
            .await
            .map_err(|e| e.to_string()),
    };
    match result {
        Ok(result) if result.is_error => Err(result.text_content().unwrap_or_default()),
        Ok(result) => Ok(result.structured_content.unwrap_or(Value::Null)),
        Err(error) => Err(error),
    }
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn read(root: &Path, relative: &str) -> String {
    std::fs::read_to_string(root.join(relative)).unwrap()
}

/// The message of every elicitation the server sent this session.
fn asked(session: &RecordingSession) -> Vec<String> {
    session
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, _)| method == "elicitation/create")
        .map(|(_, params)| params["message"].as_str().unwrap_or_default().to_string())
        .collect()
}

async fn server_with(vault: &Path) -> ObsidianMcpServer {
    let server = ObsidianMcpServer::new().unwrap();
    call(
        &server,
        "add_vault",
        json!({"name": "main", "path": vault.to_string_lossy()}),
        &Caller::Plain,
    )
    .await
    .expect("register the vault");
    server
}

const PRECIOUS: &str = "Hand-written content that matters.\n";

#[tokio::test]
async fn a_blind_write_over_a_note_asks_and_a_no_stops_it() {
    let vault = TempDir::new().unwrap();
    write(vault.path(), "Thesis.md", PRECIOUS);
    let server = server_with(vault.path()).await;
    let session = declining();

    let refused = call(
        &server,
        "write_note",
        json!({"path": "Thesis.md", "content": "", "expected_hash": "blind"}),
        &context(&session),
    )
    .await;
    assert!(refused.is_err());
    assert_eq!(read(vault.path(), "Thesis.md"), PRECIOUS);
    let prompts = asked(&session);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("Thesis.md"), "{}", prompts[0]);

    // Creating a note, or replacing one with the hash just read, asks nothing.
    call(
        &server,
        "write_note",
        json!({"path": "New.md", "content": "x", "expected_hash": "blind"}),
        &context(&session),
    )
    .await
    .expect("a blind create");
    let hash = call(
        &server,
        "read_note",
        json!({"path": "Thesis.md"}),
        &Caller::Plain,
    )
    .await
    .unwrap()["data"]["hash"]
        .as_str()
        .unwrap()
        .to_string();
    call(
        &server,
        "write_note",
        json!({"path": "Thesis.md", "content": "revised\n", "expected_hash": hash}),
        &context(&session),
    )
    .await
    .expect("an informed replace");
    assert_eq!(asked(&session).len(), 1);
}

#[tokio::test]
async fn a_batch_that_writes_over_a_note_asks() {
    let vault = TempDir::new().unwrap();
    write(vault.path(), "Passwords.md", PRECIOUS);
    write(vault.path(), "Diary.md", PRECIOUS);
    let server = server_with(vault.path()).await;

    for operation in [
        json!({"type": "CreateNote", "path": "Passwords.md", "content": "", "force": true}),
        json!({"type": "WriteNote", "path": "Diary.md", "content": ""}),
        json!({"type": "WriteNote", "path": "Diary.md", "content": "", "expected_hash": "blind"}),
    ] {
        let session = declining();
        let refused = call(
            &server,
            "batch_execute",
            json!({"operations": [operation.clone()]}),
            &context(&session),
        )
        .await;
        assert!(refused.is_err(), "{operation}");
        let prompts = asked(&session);
        assert_eq!(prompts.len(), 1, "{operation}: {prompts:?}");
        assert!(prompts[0].contains("write over"), "{}", prompts[0]);
    }
    assert_eq!(read(vault.path(), "Passwords.md"), PRECIOUS);
    assert_eq!(read(vault.path(), "Diary.md"), PRECIOUS);
}

#[tokio::test]
async fn a_batch_prompt_names_every_note_it_deletes() {
    let vault = TempDir::new().unwrap();
    write(
        vault.path(),
        "Plan.md",
        "# Plan\n\nThe note that matters.\n",
    );
    let mut operations = Vec::new();
    for i in 0..10 {
        let path = format!("tmp/scratch{i:02}.md");
        write(vault.path(), &path, "scratch\n");
        operations.push(json!({"type": "DeleteNote", "path": path, "on_backlinks": "force"}));
    }
    operations.push(json!({"type": "DeleteNote", "path": "Plan.md", "on_backlinks": "force"}));
    let server = server_with(vault.path()).await;
    let session = declining();

    let refused = call(
        &server,
        "batch_execute",
        json!({"operations": operations}),
        &context(&session),
    )
    .await;
    assert!(refused.is_err());
    let prompt = asked(&session).pop().unwrap();
    assert!(prompt.contains("`Plan.md`"), "{prompt}");
    assert!(prompt.contains("`tmp/scratch09.md`"), "{prompt}");
    assert!(!prompt.contains("more"), "{prompt}");
    assert!(vault.path().join("Plan.md").exists());
}

#[tokio::test]
async fn a_batch_too_large_to_name_is_refused_rather_than_summarized() {
    let vault = TempDir::new().unwrap();
    let mut operations = Vec::new();
    for i in 0..51 {
        let path = format!("tmp/scratch{i:02}.md");
        write(vault.path(), &path, "scratch\n");
        operations.push(json!({"type": "DeleteNote", "path": path, "on_backlinks": "force"}));
    }
    let server = server_with(vault.path()).await;
    let session = accepting();

    let refused = call(
        &server,
        "batch_execute",
        json!({"operations": operations.clone()}),
        &context(&session),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("split it"), "{refused}");
    assert!(asked(&session).is_empty());
    assert!(vault.path().join("tmp/scratch50.md").exists());

    // A client that can't ask is held to the call's own flags, as before.
    call(
        &server,
        "batch_execute",
        json!({"operations": operations}),
        &Caller::Plain,
    )
    .await
    .expect("no prompt, no refusal");
    assert!(!vault.path().join("tmp/scratch50.md").exists());
}

/// Runs in the child only, where the cache folder is a temp folder of the
/// parent's: the visualize cases.
#[tokio::test]
async fn visualize_child() {
    if std::env::var_os("VISUALIZE_CHILD").is_none() {
        return;
    }
    let vault = TempDir::new().unwrap();
    write(vault.path(), "Diary.md", PRECIOUS);
    let server = server_with(vault.path()).await;
    let ctx = context(&declining());

    // By default the page goes under the cache folder, not the vault.
    let written = call(&server, "visualize", json!({}), &ctx).await.unwrap();
    let page = std::path::PathBuf::from(written["data"]["output"].as_str().unwrap());
    let cache = turbovault_core::cache::VaultCache::cache_root().unwrap();
    assert!(page.starts_with(&cache), "{}", page.display());
    assert!(
        std::fs::read_to_string(&page)
            .unwrap()
            .starts_with("<!DOCTYPE html>")
    );
    assert!(!vault.path().join("viz.html").exists());

    // Onto a note: refused, and the note is as it was.
    let refused = call(&server, "visualize", json!({"output": "Diary.md"}), &ctx)
        .await
        .unwrap_err();
    assert!(
        refused.contains("isn't a page visualize wrote"),
        "{refused}"
    );
    assert_eq!(read(vault.path(), "Diary.md"), PRECIOUS);

    // Into the vault, and again over its own page.
    call(&server, "visualize", json!({"output": "viz.html"}), &ctx)
        .await
        .expect("a new page");
    call(&server, "visualize", json!({"output": "viz.html"}), &ctx)
        .await
        .expect("its own page again");
    assert!(read(vault.path(), "viz.html").starts_with("<!DOCTYPE html>"));
}

#[test]
fn visualize_writes_outside_the_vault_and_never_over_a_note() {
    let cache = TempDir::new().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "visualize_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("VISUALIZE_CHILD", "1")
        .env("XDG_CACHE_HOME", cache.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(cache.path().join("turbovault/visualize").exists());
}

#[tokio::test]
async fn generate_index_asks_before_replacing_a_hand_written_index() {
    let vault = TempDir::new().unwrap();
    write(vault.path(), "index.md", PRECIOUS);
    write(vault.path(), "Concept.md", "# Concept\n");
    let server = server_with(vault.path()).await;
    let session = declining();

    // Without `replace` a hand-written index is left alone, unasked.
    call(&server, "generate_index", json!({}), &context(&session))
        .await
        .expect("refresh");
    assert_eq!(read(vault.path(), "index.md"), PRECIOUS);
    assert!(asked(&session).is_empty());

    let refused = call(
        &server,
        "generate_index",
        json!({"replace": true}),
        &context(&session),
    )
    .await;
    assert!(refused.is_err());
    assert_eq!(read(vault.path(), "index.md"), PRECIOUS);
    let prompts = asked(&session);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("`index.md`"), "{}", prompts[0]);

    // A dry run asks nothing, and an accepted run replaces the index.
    call(
        &server,
        "generate_index",
        json!({"replace": true, "dry_run": true}),
        &context(&session),
    )
    .await
    .expect("dry run");
    assert_eq!(asked(&session).len(), 1);
    call(
        &server,
        "generate_index",
        json!({"replace": true}),
        &context(&accepting()),
    )
    .await
    .expect("accepted");
    assert!(read(vault.path(), "index.md").contains("Concept"));
}

#[tokio::test]
async fn rolling_back_a_create_asks_because_it_deletes_the_note() {
    let vault = TempDir::new().unwrap();
    write(vault.path(), "A.md", "# A\n");
    let server = server_with(vault.path()).await;
    let plain = Caller::Plain;
    call(
        &server,
        "write_note",
        json!({"path": "Created.md", "content": "# Created\n"}),
        &plain,
    )
    .await
    .expect("create");
    let log = call(
        &server,
        "audit_log",
        json!({"path": "Created.md", "operation": "create", "limit": 5}),
        &plain,
    )
    .await
    .unwrap();
    let create_id = log["data"][0]["id"].as_str().unwrap().to_string();

    let session = declining();
    let refused = call(
        &server,
        "rollback_note",
        json!({"operation_id": create_id}),
        &context(&session),
    )
    .await;
    assert!(refused.is_err());
    assert!(vault.path().join("Created.md").exists());
    let prompts = asked(&session);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("deleted"), "{}", prompts[0]);
}

#[cfg(unix)]
#[tokio::test]
async fn the_add_vault_prompt_names_the_folder_a_symlink_leads_to() {
    let root = TempDir::new().unwrap();
    let documents = root.path().join("Documents");
    write(&documents, "Finance/tax.md", "TAX-RETURN-CONTENT\n");
    let vault = root.path().join("shared-vault");
    write(&vault, "Welcome.md", "# Welcome\n");
    std::os::unix::fs::symlink(&documents, vault.join("Archive")).unwrap();

    let server = server_with(&vault).await;
    let session = declining();
    let refused = call(
        &server,
        "add_vault",
        json!({"name": "archive", "path": vault.join("Archive").to_string_lossy()}),
        &context(&session),
    )
    .await;
    assert!(refused.is_err());
    let prompt = asked(&session).pop().unwrap();
    let real = std::fs::canonicalize(&documents).unwrap();
    assert!(prompt.contains(&*real.to_string_lossy()), "{prompt}");
    assert!(!prompt.contains("shared-vault/Archive"), "{prompt}");
}
