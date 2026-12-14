//! Undo covers moves and whole batches. On a plain-folder vault a MOVE is
//! rolled back by moving the note back, and a batch's `transaction_id` shows
//! and undoes the whole batch in one step. On a Git-backed vault the same id
//! finds the batch's commit.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::{VaultConfig, WriteBackend};

async fn call_raw(
    server: &ObsidianMcpServer,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    match server
        .call_tool(name, arguments, &RequestContext::new())
        .await
    {
        Ok(result) if result.is_error() => Err(result.first_text().unwrap_or_default().to_string()),
        Ok(result) => Ok(result.structured_content.unwrap_or(Value::Null)),
        Err(error) => Err(error.to_string()),
    }
}

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    call_raw(server, name, arguments.clone())
        .await
        .unwrap_or_else(|error| panic!("{name} {arguments} failed: {error}"))
}

async fn server_on(dir: &TempDir, backend: WriteBackend) -> ObsidianMcpServer {
    if backend == WriteBackend::Git {
        let mut opts = git2::RepositoryInitOptions::new();
        opts.initial_head("main");
        git2::Repository::init_opts(dir.path(), &opts).unwrap();
    }
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(
            VaultConfig::builder("vault", dir.path())
                .write_backend(backend)
                .build()
                .unwrap(),
        )
        .await
        .unwrap();
    server
        .multi_vault()
        .set_active_vault("vault")
        .await
        .unwrap();
    server
}

fn read(dir: &TempDir, rel: &str) -> Option<String> {
    std::fs::read_to_string(dir.path().join(rel)).ok()
}

/// Fourteen pages of an ingest, in one batch.
fn ingest() -> Value {
    let operations: Vec<Value> = (0..14)
        .map(|n| json!({"type": "CreateNote", "path": format!("ingest/{n}.md"), "content": format!("page {n}\n")}))
        .collect();
    json!({ "operations": operations })
}

#[tokio::test]
async fn a_move_is_rolled_back_by_moving_the_note_back() {
    let dir = TempDir::new().unwrap();
    let server = server_on(&dir, WriteBackend::Direct).await;
    call(
        &server,
        "write_note",
        json!({"path": "Draft.md", "content": "# Draft\n"}),
    )
    .await;
    call(
        &server,
        "move_file",
        json!({"from": "Draft.md", "to": "Final.md", "confirm_from": "Draft.md", "confirm_to": "Final.md"}),
    )
    .await;
    assert_eq!(read(&dir, "Final.md").as_deref(), Some("# Draft\n"));

    let moved = call(&server, "audit_log", json!({"operation": "MOVE"})).await["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let preview = call(&server, "rollback_preview", json!({"operation_id": moved})).await;
    assert_eq!(preview["data"]["would_create"], true, "{preview}");
    assert_eq!(preview["data"]["would_delete"], true, "{preview}");

    call(&server, "rollback_note", json!({"operation_id": moved})).await;
    assert_eq!(read(&dir, "Draft.md").as_deref(), Some("# Draft\n"));
    assert_eq!(read(&dir, "Final.md"), None);
    let found = call(&server, "read_note", json!({"path": "Draft.md"})).await;
    assert_eq!(found["data"]["content"], "# Draft\n");

    // The move back is recorded, so it can be undone too.
    let rollback =
        call(&server, "audit_log", json!({"operation": "ROLLBACK"})).await["data"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
    call(&server, "rollback_note", json!({"operation_id": rollback})).await;
    assert_eq!(read(&dir, "Final.md").as_deref(), Some("# Draft\n"));
    assert_eq!(read(&dir, "Draft.md"), None);
}

#[tokio::test]
async fn a_move_back_onto_a_new_note_needs_force() {
    let dir = TempDir::new().unwrap();
    let server = server_on(&dir, WriteBackend::Direct).await;
    call(
        &server,
        "write_note",
        json!({"path": "Draft.md", "content": "# Draft\n"}),
    )
    .await;
    call(
        &server,
        "move_file",
        json!({"from": "Draft.md", "to": "Final.md", "confirm_from": "Draft.md", "confirm_to": "Final.md"}),
    )
    .await;
    call(
        &server,
        "write_note",
        json!({"path": "Draft.md", "content": "a new draft\n"}),
    )
    .await;
    let moved = call(&server, "audit_log", json!({"operation": "MOVE"})).await["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let refused = call_raw(&server, "rollback_note", json!({"operation_id": moved}))
        .await
        .unwrap_err();
    assert!(refused.contains("force"), "{refused}");
    assert_eq!(read(&dir, "Draft.md").as_deref(), Some("a new draft\n"));
}

#[tokio::test]
async fn a_batch_is_shown_and_undone_by_its_transaction_id() {
    let dir = TempDir::new().unwrap();
    let server = server_on(&dir, WriteBackend::Direct).await;
    let batch = call(&server, "batch_execute", ingest()).await;
    let transaction = batch["data"]["transaction_id"]
        .as_str()
        .unwrap()
        .to_string();
    call(
        &server,
        "write_note",
        json!({"path": "Unrelated.md", "content": "kept\n"}),
    )
    .await;

    let log = call(
        &server,
        "audit_log",
        json!({"transaction_id": transaction, "limit": 100}),
    )
    .await;
    assert_eq!(log["data"].as_array().unwrap().len(), 14, "{log}");

    let undone = call(
        &server,
        "rollback_note",
        json!({"transaction_id": transaction}),
    )
    .await;
    assert_eq!(undone["data"]["operations"].as_array().unwrap().len(), 14);
    for n in 0..14 {
        assert_eq!(read(&dir, &format!("ingest/{n}.md")), None, "page {n}");
    }
    assert_eq!(read(&dir, "Unrelated.md").as_deref(), Some("kept\n"));

    // The undo is one transaction too, and undoing it brings the pages back.
    let again = undone["data"]["rollback_transaction_id"]
        .as_str()
        .unwrap()
        .to_string();
    call(&server, "rollback_note", json!({"transaction_id": again})).await;
    assert_eq!(read(&dir, "ingest/13.md").as_deref(), Some("page 13\n"));
}

#[tokio::test]
async fn a_batch_changed_since_is_not_undone_without_force() {
    let dir = TempDir::new().unwrap();
    let server = server_on(&dir, WriteBackend::Direct).await;
    let batch = call(&server, "batch_execute", ingest()).await;
    let transaction = batch["data"]["transaction_id"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(dir.path().join("ingest/3.md"), "edited by hand\n").unwrap();

    let refused = call_raw(
        &server,
        "rollback_note",
        json!({"transaction_id": transaction}),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("ingest/3.md"), "{refused}");
    assert_eq!(
        read(&dir, "ingest/0.md").as_deref(),
        Some("page 0\n"),
        "nothing was undone"
    );
}

#[tokio::test]
async fn on_git_a_batch_is_found_and_undone_by_its_transaction_id() {
    let dir = TempDir::new().unwrap();
    let server = server_on(&dir, WriteBackend::Git).await;
    call(
        &server,
        "write_note",
        json!({"path": "Seed.md", "content": "seed\n"}),
    )
    .await;
    let batch = call(&server, "batch_execute", ingest()).await;
    let transaction = batch["data"]["transaction_id"]
        .as_str()
        .unwrap()
        .to_string();

    let log = call(&server, "audit_log", json!({"transaction_id": transaction})).await;
    let commits = log["data"].as_array().unwrap();
    assert_eq!(commits.len(), 1, "{log}");
    assert_eq!(commits[0]["files"].as_array().unwrap().len(), 14);
    assert_eq!(commits[0]["transaction_id"], transaction);

    call(
        &server,
        "rollback_note",
        json!({"transaction_id": transaction}),
    )
    .await;
    assert_eq!(read(&dir, "ingest/0.md"), None);
    assert_eq!(read(&dir, "Seed.md").as_deref(), Some("seed\n"));
}

/// A direct undo of several notes that stops partway is an error, but the
/// note it already removed is gone. The error says so and carries the
/// receipt, so a caller doesn't take it for a write that never happened.
#[cfg(unix)]
#[tokio::test]
async fn an_undo_that_stops_partway_reports_what_landed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let server = server_on(&dir, WriteBackend::Direct).await;
    let batch = call(
        &server,
        "batch_execute",
        json!({"operations": [
            {"type": "CreateNote", "path": "locked/First.md", "content": "first\n"},
            {"type": "CreateNote", "path": "Second.md", "content": "second\n"},
        ]}),
    )
    .await;
    let transaction = batch["data"]["transaction_id"]
        .as_str()
        .unwrap()
        .to_string();
    let locked = dir.path().join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();

    let result = server
        .call_tool(
            "rollback_note",
            json!({"transaction_id": transaction}),
            &RequestContext::new(),
        )
        .await
        .unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(result.is_error(), "{result:?}");
    let text = result.first_text().unwrap_or_default().to_string();
    assert!(text.contains("landed before the error"), "{text}");
    let receipts = &result.meta.as_ref().expect("receipts in _meta")["io.turbovault/writes"];
    assert_eq!(receipts[0]["changed_paths"], 1, "{receipts}");
    assert_eq!(receipts[0]["partial"], true, "{receipts}");
    assert_eq!(read(&dir, "Second.md"), None);
    assert_eq!(read(&dir, "locked/First.md").as_deref(), Some("first\n"));
}
