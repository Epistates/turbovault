//! The defaults 4.2 made safer, on a plain-folder vault, where they changed.
//! Each refusal says how to get the 4.1 behavior back, and doing what it
//! says gets it.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::VaultConfig;

async fn vault(files: &[(&str, &str)]) -> (TempDir, ObsidianMcpServer) {
    let dir = TempDir::new().unwrap();
    for (path, content) in files {
        let full = dir.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("vault", dir.path()).build().unwrap())
        .await
        .unwrap();
    server
        .multi_vault()
        .set_active_vault("vault")
        .await
        .unwrap();
    (dir, server)
}

/// The tool's structured result, or the text of its error.
async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Result<Value, String> {
    match server
        .call_tool(name, arguments, &RequestContext::new())
        .await
    {
        Ok(result) if result.is_error() => Err(result.first_text().unwrap_or_default().to_string()),
        Ok(result) => Ok(result.structured_content.unwrap_or(Value::Null)),
        Err(error) => Err(error.to_string()),
    }
}

fn read(dir: &TempDir, path: &str) -> String {
    std::fs::read_to_string(dir.path().join(path)).unwrap()
}

#[tokio::test]
async fn delete_note_refuses_a_linked_note_and_says_force_deletes_it() {
    let (dir, server) = vault(&[
        ("target.md", "# Target\n"),
        ("index.md", "See [[target]].\n"),
    ])
    .await;

    let refused = call(
        &server,
        "delete_note",
        json!({"path": "target.md", "confirm_path": "target.md"}),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("index.md"), "{refused}");
    assert!(refused.contains("force: true"), "{refused}");
    assert!(refused.contains("rewrite-stale-callout"), "{refused}");
    assert!(dir.path().join("target.md").exists());

    call(
        &server,
        "delete_note",
        json!({"path": "target.md", "confirm_path": "target.md", "force": true}),
    )
    .await
    .unwrap();
    assert!(!dir.path().join("target.md").exists());
    assert_eq!(read(&dir, "index.md"), "See [[target]].\n");
}

#[tokio::test]
async fn move_note_rewrites_links_unless_update_backlinks_is_false() {
    let (dir, server) = vault(&[
        ("a.md", "# A\n"),
        ("b.md", "# B\n"),
        ("index.md", "[[a]] and [[b]]\n"),
    ])
    .await;

    call(
        &server,
        "move_note",
        json!({"from": "a.md", "to": "moved-a.md"}),
    )
    .await
    .unwrap();
    call(
        &server,
        "move_note",
        json!({"from": "b.md", "to": "moved-b.md", "update_backlinks": false}),
    )
    .await
    .unwrap();

    assert_eq!(read(&dir, "index.md"), "[[moved-a]] and [[b]]\n");
}

#[tokio::test]
async fn move_file_refuses_a_taken_destination_and_says_how_to_replace_it() {
    let (dir, server) = vault(&[("new.png", "new"), ("old.png", "old")]).await;

    let refused = call(
        &server,
        "move_file",
        json!({"from": "new.png", "to": "old.png", "confirm_from": "new.png", "confirm_to": "old.png"}),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("old.png"), "{refused}");
    assert!(refused.contains("dest_expected_hash"), "{refused}");
    assert!(refused.contains("blind"), "{refused}");
    assert_eq!(read(&dir, "old.png"), "old");

    call(
        &server,
        "move_file",
        json!({"from": "new.png", "to": "old.png", "confirm_from": "new.png", "confirm_to": "old.png", "dest_expected_hash": "blind"}),
    )
    .await
    .unwrap();
    assert_eq!(read(&dir, "old.png"), "new");
    assert!(!dir.path().join("new.png").exists());
}

#[tokio::test]
async fn move_note_refuses_a_file_that_is_not_a_note_and_names_move_file() {
    let (dir, server) = vault(&[("chart.png", "png")]).await;

    let refused = call(
        &server,
        "move_note",
        json!({"from": "chart.png", "to": "assets/chart.png"}),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("move_file"), "{refused}");

    call(
        &server,
        "move_file",
        json!({"from": "chart.png", "to": "assets/chart.png", "confirm_from": "chart.png", "confirm_to": "assets/chart.png"}),
    )
    .await
    .unwrap();
    assert!(dir.path().join("assets/chart.png").exists());
}

/// The first error a batch reports.
fn batch_error(result: &Value) -> String {
    assert_eq!(result["data"]["success"], false, "{result}");
    result["data"]["errors"][0]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn a_batch_write_with_no_hash_only_creates_and_says_blind_replaces() {
    let (dir, server) = vault(&[("n.md", "# Old\n")]).await;

    let refused = call(
        &server,
        "batch_execute",
        json!({"operations": [{"type": "WriteNote", "path": "n.md", "content": "# New\n"}]}),
    )
    .await
    .unwrap();
    let error = batch_error(&refused);
    assert!(error.contains("expected_hash"), "{error}");
    assert!(error.contains("\"blind\""), "{error}");
    assert_eq!(read(&dir, "n.md"), "# Old\n");

    let replaced = call(
        &server,
        "batch_execute",
        json!({"operations": [
            {"type": "WriteNote", "path": "n.md", "content": "# New\n", "expected_hash": "blind"}
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(replaced["data"]["success"], true, "{replaced}");
    assert_eq!(read(&dir, "n.md"), "# New\n");
}

#[tokio::test]
async fn a_batch_create_never_replaces_and_says_write_note_does() {
    let (dir, server) = vault(&[("n.md", "# Old\n")]).await;

    let refused = call(
        &server,
        "batch_execute",
        json!({"operations": [
            {"type": "CreateNote", "path": "n.md", "content": "# New\n", "force": true}
        ]}),
    )
    .await
    .unwrap();
    let error = batch_error(&refused);
    assert!(error.contains("WriteNote"), "{error}");
    assert!(error.contains("\"blind\""), "{error}");
    assert_eq!(read(&dir, "n.md"), "# Old\n");
}

#[tokio::test]
async fn a_batch_delete_refuses_a_linked_note_and_says_force_deletes_it() {
    let (dir, server) = vault(&[
        ("target.md", "# Target\n"),
        ("index.md", "See [[target]].\n"),
    ])
    .await;

    let refused = call(
        &server,
        "batch_execute",
        json!({"operations": [{"type": "DeleteNote", "path": "target.md"}]}),
    )
    .await
    .unwrap();
    let error = batch_error(&refused);
    assert!(error.contains("index.md"), "{error}");
    assert!(error.contains("on_backlinks"), "{error}");
    assert!(error.contains("force"), "{error}");
    assert!(dir.path().join("target.md").exists());

    let deleted = call(
        &server,
        "batch_execute",
        json!({"operations": [
            {"type": "DeleteNote", "path": "target.md", "on_backlinks": "force"}
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(deleted["data"]["success"], true, "{deleted}");
    assert!(!dir.path().join("target.md").exists());
}
