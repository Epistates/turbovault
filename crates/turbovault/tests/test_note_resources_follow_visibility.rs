//! A note resource is read_note by another name. When tool visibility keeps a
//! client from calling read_note, notes are not listed, read, subscribed to
//! or completed as resources either.

mod mcp_session;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;
use turbomcp::client::Client;
use turbovault::ObsidianMcpServer;
use turbovault::tool_visibility::ToolVisibilitySettings;
use turbovault_core::config::VaultConfig;

use mcp_session::{Direct, RecordingSession};

const NOTE: &str = "obsidian://note/main/Secret.md";

async fn server_with_vault() -> (TempDir, ObsidianMcpServer) {
    let vault = TempDir::new().unwrap();
    std::fs::write(vault.path().join("Secret.md"), "# Secret\n\nzebranote\n").unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("main", vault.path()).build().unwrap())
        .await
        .unwrap();
    server.multi_vault().set_active_vault("main").await.unwrap();
    (vault, server)
}

/// A client of `server` built with `settings`, on 2025-11-25, where a
/// client subscribes to a resource, and the session recording what it hears.
async fn client_with(
    server: &ObsidianMcpServer,
    settings: &ToolVisibilitySettings,
) -> (Arc<RecordingSession>, Client) {
    let builder = settings.apply_to_server(server);
    let session = RecordingSession::plain();
    let client = session.connect_stateful_to(server, builder).await;
    (session, client)
}

/// Whether the client of `session` can reach the note through resources.
async fn notes_reachable(
    server: &ObsidianMcpServer,
    session: &RecordingSession,
    client: &Client,
) -> Vec<&'static str> {
    let mut reached = Vec::new();
    // A call that publishes the vault's notes, as any first tool call does.
    let _ = client
        .call_tool("search")
        .arguments(json!({"query": "zebranote"}))
        .await;
    if client
        .list_all_resources()
        .await
        .unwrap()
        .iter()
        .any(|resource| resource.uri == NOTE)
    {
        reached.push("listed");
    }
    if client
        .list_all_resource_templates()
        .await
        .unwrap()
        .iter()
        .any(|template| template.uri_template.starts_with("obsidian://note/"))
    {
        reached.push("template");
    }
    if client.read_resource(NOTE).await.is_ok() {
        reached.push("read");
    }
    // A subscription to a URI the client cannot read is answered as one to
    // a URI the server does not have (a plain success, so the answer gives
    // nothing away), and the subscriber hears nothing about it.
    client.subscribe_resource(NOTE).await.unwrap();
    let read = server
        .call("read_note", json!({"path": "Secret.md"}))
        .await
        .unwrap();
    let hash = read.structured_content.unwrap()["data"]["hash"].clone();
    let written = server
        .call(
            "write_note",
            json!({"path": "Secret.md", "content": "# Secret\n\nchanged\n", "expected_hash": hash}),
        )
        .await
        .unwrap();
    assert!(!written.is_error, "{:?}", written.text_content());
    if session
        .wait_for(
            "notifications/resources/updated",
            Duration::from_secs(3),
            |params| params["uri"] == NOTE,
        )
        .await
    {
        reached.push("subscribed");
    }
    reached
}

#[tokio::test]
async fn with_read_note_disabled_notes_are_not_resources() {
    for settings in [
        ToolVisibilitySettings {
            disabled: vec!["read_note".to_string()],
            ..Default::default()
        },
        ToolVisibilitySettings {
            allowed: vec!["search".to_string()],
            ..Default::default()
        },
        ToolVisibilitySettings {
            disabled_tags: vec!["read".to_string()],
            ..Default::default()
        },
    ] {
        let (_vault, server) = server_with_vault().await;
        let shown = format!("{settings:?}");
        let (session, client) = client_with(&server, &settings).await;
        assert!(
            client
                .call_tool("read_note")
                .arguments(json!({"path": "Secret.md"}))
                .await
                .is_err(),
            "{shown}: read_note is callable"
        );
        assert_eq!(
            notes_reachable(&server, &session, &client).await,
            Vec::<&str>::new(),
            "{shown}"
        );
    }
}

#[tokio::test]
async fn with_read_note_callable_notes_are_resources() {
    for settings in [
        ToolVisibilitySettings::default(),
        ToolVisibilitySettings {
            hidden: vec!["read_note".to_string()],
            ..Default::default()
        },
        ToolVisibilitySettings {
            require_read_only: true,
            ..Default::default()
        },
    ] {
        let (_vault, server) = server_with_vault().await;
        let shown = format!("{settings:?}");
        let (session, client) = client_with(&server, &settings).await;
        assert_eq!(
            notes_reachable(&server, &session, &client).await,
            vec!["listed", "template", "read", "subscribed"],
            "{shown}"
        );
    }
}
