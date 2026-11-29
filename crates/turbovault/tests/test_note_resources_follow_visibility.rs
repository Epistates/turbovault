//! A note resource is read_note by another name. When tool visibility keeps a
//! client from calling read_note, notes are not listed, read, subscribed to
//! or completed as resources either.

mod mcp_session;

use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault::tool_visibility::ToolVisibilitySettings;
use turbovault_core::config::VaultConfig;

use mcp_session::RecordingSession;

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

/// Whether a client of `layer` can reach the note through resources.
async fn notes_reachable(layer: &impl McpHandler) -> Vec<&'static str> {
    let session = RecordingSession::eliciting(json!({"action": "decline"}));
    let ctx = RequestContext::new()
        .with_session(session.clone() as Arc<dyn turbomcp_core::session::McpSession>);
    let mut reached = Vec::new();
    // A call that publishes the vault's notes, as any first tool call does.
    let _ = layer
        .call_tool("search", json!({"query": "zebranote"}), &ctx)
        .await;
    if layer
        .list_resources_for(&ctx)
        .iter()
        .any(|resource| resource.uri == NOTE)
    {
        reached.push("listed");
    }
    if layer
        .list_resource_templates_for(&ctx)
        .iter()
        .any(|template| template.uri_template.starts_with("obsidian://note/"))
    {
        reached.push("template");
    }
    if layer.read_resource(NOTE, &ctx).await.is_ok() {
        reached.push("read");
    }
    if layer.subscribe(NOTE, &ctx).await.is_ok() {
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
        let layer = settings.apply_to_server(server);
        assert!(
            layer
                .call_tool(
                    "read_note",
                    json!({"path": "Secret.md"}),
                    &RequestContext::new()
                )
                .await
                .is_err(),
            "{shown}: read_note is callable"
        );
        assert_eq!(notes_reachable(&layer).await, Vec::<&str>::new(), "{shown}");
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
        let layer = settings.apply_to_server(server);
        assert_eq!(
            notes_reachable(&layer).await,
            vec!["listed", "template", "read", "subscribed"],
            "{shown}"
        );
    }
}
