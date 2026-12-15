//! Resources, prompts and completion over the wire: the real binary, spawned
//! with a vault and driven over stdio by `turbomcp-client`, so the router's
//! handling of `resources/*`, `prompts/*` and `completion/complete` (paging,
//! capability negotiation, serialization) is exercised end to end.

mod child_server;

use std::collections::BTreeMap;

use tempfile::TempDir;
use turbomcp::client::{ClientBuilder, ConnectMode};
use turbomcp::neutral::{
    CompleteParams, CompletionArgument, CompletionReference, Content, ResourceContents,
};

use child_server::ChildServer;

/// A vault with two notes, one with a space in its name, and the server
/// started on it, connected with `builder`.
async fn connect_with(builder: ClientBuilder) -> (TempDir, TempDir, ChildServer) {
    let vault = TempDir::new().unwrap();
    std::fs::create_dir_all(vault.path().join("projects")).unwrap();
    std::fs::write(vault.path().join("projects/Plan.md"), "# Plan\n").unwrap();
    std::fs::write(vault.path().join("My Notes.md"), "# Notes\n").unwrap();
    let cache = TempDir::new().unwrap();
    let args = [
        "--vault".to_string(),
        vault.path().display().to_string(),
        "--init".to_string(),
    ];
    let server = child_server::spawn_with(builder, &args, cache.path()).await;
    (vault, cache, server)
}

async fn connect() -> (TempDir, TempDir, ChildServer) {
    connect_with(ClientBuilder::new("turbovault-tests", "1.0.0")).await
}

/// The handshake carries the server's instructions: what it is for and how
/// its tools fit together, which a client shows the model before any tool.
#[tokio::test]
#[serial_test::serial]
async fn wire_initialize_carries_instructions() {
    let (_vault, _cache, client) = connect().await;
    let instructions = client
        .instructions()
        .expect("the handshake carries instructions");
    assert!(instructions.contains("get_vault_context"), "{instructions}");
    assert!(instructions.contains("expected_hash"), "{instructions}");
}

#[tokio::test]
#[serial_test::serial]
async fn wire_notes_are_resources_and_prompts_complete() {
    let (_vault, _cache, client) = connect().await;

    let resources = client.list_all_resources().await.unwrap();
    let uris: Vec<&str> = resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .filter(|uri| uri.starts_with("obsidian://note/"))
        .collect();
    assert_eq!(uris.len(), 2, "{uris:?}");
    let plan = uris
        .iter()
        .find(|uri| uri.ends_with("/projects/Plan.md"))
        .expect("Plan.md is listed")
        .to_string();
    assert!(
        uris.iter().any(|uri| uri.ends_with("/My%20Notes.md")),
        "a space is escaped: {uris:?}"
    );

    let read = client.read_resource(&plan).await.unwrap();
    let ResourceContents::Text {
        text, mime_type, ..
    } = &read.contents[0]
    else {
        panic!("a note is text: {:?}", read.contents);
    };
    assert_eq!(text, "# Plan\n");
    assert_eq!(mime_type.as_deref(), Some("text/markdown"));

    let templates = client.list_all_resource_templates().await.unwrap();
    assert!(
        templates
            .iter()
            .any(|template| template.uri_template == "obsidian://note/{vault}/{+path}"),
        "{templates:?}"
    );

    let prompts = client.list_all_prompts().await.unwrap();
    assert!(
        prompts.iter().any(|prompt| prompt.name == "summarize_note"),
        "{prompts:?}"
    );
    let prompt = client
        .get_prompt("summarize_note")
        .arguments(BTreeMap::from([(
            "path".to_string(),
            "projects/Plan.md".to_string(),
        )]))
        .await
        .unwrap();
    let Content::Text { text, .. } = &prompt.messages[0].content else {
        panic!("{:?}", prompt.messages[0].content);
    };
    assert!(text.contains("projects/Plan.md"), "{text}");

    let completed = client
        .complete(CompleteParams::new(
            CompletionReference::prompt("summarize_note"),
            CompletionArgument::new("path", "proj"),
        ))
        .await
        .unwrap();
    assert_eq!(completed.values, ["projects/Plan.md"]);

    assert!(
        client
            .server_capabilities()
            .resources
            .as_ref()
            .is_some_and(|resources| resources.subscribe),
        "subscribing is advertised"
    );
}

/// On 2025-11-25 a client subscribes with `resources/subscribe`.
#[tokio::test]
#[serial_test::serial]
async fn wire_a_stateful_client_subscribes_to_a_note() {
    let (_vault, _cache, client) = connect_with(
        ClientBuilder::new("turbovault-tests", "1.0.0").with_connect_mode(ConnectMode::Stateful),
    )
    .await;
    let plan = client
        .list_all_resources()
        .await
        .unwrap()
        .into_iter()
        .find(|resource| resource.uri.ends_with("/projects/Plan.md"))
        .expect("Plan.md is listed")
        .uri;
    let subscribed = client.subscribe_resource(&plan).await;
    assert!(
        subscribed.is_ok(),
        "subscribing is supported: {subscribed:?}"
    );
}
