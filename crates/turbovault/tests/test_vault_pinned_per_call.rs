//! A tool call settles its vault once, as it begins, and works on that vault
//! to the end, whatever `set_active_vault` does meanwhile.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbovault::ObsidianMcpServer;

mod mcp_session;
use mcp_session::{Direct, RecordingSession};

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
async fn a_confirmed_delete_removes_the_note_the_user_was_asked_about() {
    let alpha = TempDir::new().unwrap();
    let beta = TempDir::new().unwrap();
    std::fs::write(alpha.path().join("Inbox.md"), "# Inbox of alpha\n").unwrap();
    std::fs::write(beta.path().join("Inbox.md"), "# Inbox of beta\n").unwrap();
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

    // While the user reads the question, another client makes beta active.
    let vaults = server.multi_vault();
    let session = RecordingSession::eliciting_after(
        json!({"action": "accept", "content": {"confirm": true}}),
        async move {
            vaults.set_active_vault("beta").await.unwrap();
        },
    );
    let client = session.connect(&server).await;
    let result = client
        .call_tool("delete_note")
        .arguments(json!({"path": "Inbox.md", "confirm_path": "Inbox.md"}))
        .await
        .unwrap();

    assert!(
        !result.is_error,
        "{}",
        result.text_content().unwrap_or_default()
    );
    let asked = session.asked();
    assert!(asked.len() == 1 && asked[0].contains("alpha"), "{asked:?}");
    assert!(!alpha.path().join("Inbox.md").exists());
    assert!(
        beta.path().join("Inbox.md").exists(),
        "the user confirmed deleting Inbox.md from `alpha`; beta's note must survive"
    );
}

/// A note that isn't there gets suggestions from the vault the call named,
/// never from the active vault.
#[tokio::test]
async fn not_found_suggestions_come_from_the_named_vault() {
    let active = TempDir::new().unwrap();
    let named = TempDir::new().unwrap();
    std::fs::write(active.path().join("Salary review 2026.md"), "# private\n").unwrap();
    std::fs::write(named.path().join("Salary notes 2025.md"), "# notes\n").unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    for (name, dir) in [("active", &active), ("named", &named)] {
        call(
            &server,
            "add_vault",
            json!({"name": name, "path": dir.path().to_string_lossy()}),
        )
        .await;
    }
    call(&server, "set_active_vault", json!({"name": "active"})).await;

    let result = server
        .call(
            "read_note",
            json!({"path": "Salary review 2025.md", "vault": "named"}),
        )
        .await
        .unwrap();
    let text = result.text_content().unwrap_or_default();
    assert!(result.is_error, "{text}");
    assert!(!text.contains("Salary review 2026.md"), "{text}");
    assert!(text.contains("Salary notes 2025.md"), "{text}");
}
