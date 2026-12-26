//! `add_vault` refuses what it would refuse before it asks the user, so the
//! user is only ever asked about a registration that can go ahead, and
//! `remove_vault` says which vault is active after it removes the active one.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbovault::ObsidianMcpServer;

mod mcp_session;
use mcp_session::{Direct, RecordingSession};

/// Call `name` through a session that confirms, and return the result's
/// text, whether it's an error, and how many questions the user was asked.
async fn call_asking(
    server: &ObsidianMcpServer,
    name: &str,
    arguments: Value,
) -> (String, bool, usize) {
    let session =
        RecordingSession::eliciting(json!({"action": "accept", "content": {"confirm": true}}));
    let client = session.connect(server).await;
    let result = client
        .call_tool(name)
        .arguments(arguments)
        .await
        .unwrap_or_else(|error| panic!("{name} failed: {error}"));
    let asked = session.asked().len();
    (
        result.text_content().unwrap_or_default(),
        result.is_error,
        asked,
    )
}

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    let result = server
        .call(name, arguments.clone())
        .await
        .unwrap_or_else(|error| panic!("{name} {arguments} failed: {error}"));
    assert!(
        !result.is_error,
        "{name} returned an error: {}",
        result.text_content().unwrap_or_default()
    );
    result.structured_content.expect("structured content")
}

#[tokio::test]
async fn add_vault_refuses_before_it_asks() {
    let parent = TempDir::new().unwrap();
    let existing = TempDir::new().unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    call(
        &server,
        "add_vault",
        json!({"name": "notes", "path": existing.path().to_string_lossy()}),
    )
    .await;

    let other = TempDir::new().unwrap();
    let missing = parent.path().join("missing");
    let refused = [
        json!({"name": "new", "path": missing.to_string_lossy()}),
        json!({"name": "notes", "path": other.path().to_string_lossy()}),
        json!({"name": "has space", "path": other.path().to_string_lossy()}),
        json!({"name": "home", "path": "~"}),
        json!({
            "name": "opts",
            "path": other.path().to_string_lossy(),
            "write_backend": "direct",
            "backend_opts": {"branch": "main"},
        }),
        json!({
            "name": "git",
            "path": other.path().to_string_lossy(),
            "write_backend": "git",
        }),
    ];
    for arguments in refused {
        let (text, is_error, asked) = call_asking(&server, "add_vault", arguments.clone()).await;
        assert!(is_error, "{arguments} should be refused: {text}");
        assert_eq!(asked, 0, "{arguments} was put to the user: {text}");
    }

    let (text, is_error, asked) = call_asking(
        &server,
        "add_vault",
        json!({"name": "other", "path": other.path().to_string_lossy()}),
    )
    .await;
    assert!(!is_error, "{text}");
    assert_eq!(asked, 1);
}

/// The missing-folder refusal names the way to make one, which is
/// `create: true` on the same tool.
#[tokio::test]
async fn a_missing_folder_points_at_create() {
    let parent = TempDir::new().unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    let (text, is_error, _) = call_asking(
        &server,
        "add_vault",
        json!({"name": "new", "path": parent.path().join("missing").to_string_lossy()}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("create: true"), "{text}");
    assert!(!text.contains("create_vault"), "{text}");
}

/// Removing the active vault makes another active and says which, or says
/// none is left.
#[tokio::test]
async fn removing_the_active_vault_says_which_is_active_now() {
    let alpha = TempDir::new().unwrap();
    let beta = TempDir::new().unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    for (name, dir) in [("alpha", &alpha), ("beta", &beta)] {
        call(
            &server,
            "add_vault",
            json!({"name": name, "path": dir.path().to_string_lossy()}),
        )
        .await;
    }
    call(&server, "set_active_vault", json!({"name": "alpha"})).await;

    let removed = call(&server, "remove_vault", json!({"name": "alpha"})).await;
    assert_eq!(removed["data"]["active_vault"], "beta", "{removed}");
    assert!(
        removed["warnings"][0].as_str().unwrap().contains("'beta'"),
        "{removed}"
    );

    let removed = call(&server, "remove_vault", json!({"name": "beta"})).await;
    assert!(removed["data"].get("active_vault").is_none(), "{removed}");
    assert!(
        removed["warnings"][0]
            .as_str()
            .unwrap()
            .contains("none is active"),
        "{removed}"
    );
}
