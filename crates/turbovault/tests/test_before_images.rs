//! Every write that replaces content keeps a copy of what it replaced, so the
//! audit trail can bring it back: a move onto an existing note, and an
//! overwrite of a note that isn't UTF-8 text.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    match server
        .call_tool(name, arguments.clone(), &RequestContext::new())
        .await
    {
        Ok(result) if !result.is_error() => result.structured_content.unwrap_or(Value::Null),
        Ok(result) => panic!(
            "{name} {arguments} failed: {}",
            result.first_text().unwrap_or_default()
        ),
        Err(error) => panic!("{name} {arguments} failed: {error}"),
    }
}

async fn server_with(vault: &TempDir) -> ObsidianMcpServer {
    let server = ObsidianMcpServer::new().unwrap();
    call(
        &server,
        "add_vault",
        json!({"name": "main", "path": vault.path().to_string_lossy()}),
    )
    .await;
    server
}

#[tokio::test]
async fn undoing_a_move_that_replaced_a_note_brings_both_back() {
    let vault = TempDir::new().unwrap();
    // Written in Obsidian, before TurboVault ever saw the vault.
    std::fs::write(
        vault.path().join("Keep.md"),
        "# Keep\n\nthe only copy of this text\n",
    )
    .unwrap();
    let server = server_with(&vault).await;
    call(
        &server,
        "write_note",
        json!({"path": "Draft.md", "content": "# Draft\n"}),
    )
    .await;
    call(
        &server,
        "move_file",
        json!({
            "from": "Draft.md", "to": "Keep.md",
            "confirm_from": "Draft.md", "confirm_to": "Keep.md",
            "dest_expected_hash": "blind",
        }),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(vault.path().join("Keep.md")).unwrap(),
        "# Draft\n"
    );

    let log = call(&server, "audit_log", json!({"operation": "MOVE"})).await;
    let moved = log["data"][0]["id"].as_str().unwrap().to_string();
    call(&server, "rollback_note", json!({"operation_id": moved})).await;

    assert_eq!(
        std::fs::read_to_string(vault.path().join("Draft.md")).unwrap(),
        "# Draft\n"
    );
    assert_eq!(
        std::fs::read_to_string(vault.path().join("Keep.md")).unwrap(),
        "# Keep\n\nthe only copy of this text\n"
    );
}

#[tokio::test]
async fn a_note_that_isnt_utf8_is_overwritten_and_rolled_back() {
    let vault = TempDir::new().unwrap();
    // A note saved as Latin-1 by another editor.
    let original: &[u8] = b"caf\xe9 notes: the only copy of this text\n";
    std::fs::write(vault.path().join("Latin.md"), original).unwrap();
    let server = server_with(&vault).await;

    call(
        &server,
        "write_note",
        json!({"path": "Latin.md", "content": "replaced\n", "expected_hash": "blind"}),
    )
    .await;
    let log = call(&server, "audit_log", json!({"path": "Latin.md"})).await;
    let update = &log["data"][0];
    assert!(update["before_snapshot_id"].is_string(), "{log}");

    call(
        &server,
        "rollback_note",
        json!({"operation_id": update["id"]}),
    )
    .await;
    assert_eq!(
        std::fs::read(vault.path().join("Latin.md")).unwrap(),
        original
    );
}
