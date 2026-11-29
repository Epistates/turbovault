//! A tool call settles its vault once, as it begins, and works on that vault
//! to the end, whatever `set_active_vault` does meanwhile.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbomcp_core::session::{McpSession, SessionFuture};
use turbomcp_types::{ClientCapabilities, ElicitationCapabilities};
use turbovault::ObsidianMcpServer;
use turbovault_core::MultiVaultManager;

/// A client that confirms every question. While its user is reading the
/// question, another client makes `switch_to` the active vault.
struct ConfirmingSession {
    vaults: Arc<MultiVaultManager>,
    switch_to: &'static str,
    asked: Mutex<Vec<String>>,
}

impl std::fmt::Debug for ConfirmingSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfirmingSession").finish_non_exhaustive()
    }
}

impl McpSession for ConfirmingSession {
    fn client_capabilities<'a>(&'a self) -> SessionFuture<'a, Option<ClientCapabilities>> {
        Box::pin(async move {
            Ok(Some(ClientCapabilities {
                elicitation: Some(ElicitationCapabilities::default()),
                ..ClientCapabilities::default()
            }))
        })
    }

    fn call<'a>(&'a self, method: &'a str, params: Value) -> SessionFuture<'a, Value> {
        Box::pin(async move {
            assert_eq!(method, "elicitation/create");
            self.asked
                .lock()
                .unwrap()
                .push(params["message"].as_str().unwrap_or_default().to_string());
            // Another client: set_active_vault(switch_to).
            self.vaults.set_active_vault(self.switch_to).await.unwrap();
            Ok(json!({"action": "accept", "content": {"confirm": true}}))
        })
    }

    fn notify<'a>(&'a self, _method: &'a str, _params: Value) -> SessionFuture<'a, ()> {
        Box::pin(async move { Ok(()) })
    }
}

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    let result = server
        .call_tool(name, arguments.clone(), &RequestContext::new())
        .await
        .unwrap_or_else(|error| panic!("{name} {arguments} failed: {error}"));
    assert!(
        !result.is_error(),
        "{name} returned an error: {}",
        result.first_text().unwrap_or_default()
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

    let session = Arc::new(ConfirmingSession {
        vaults: server.multi_vault(),
        switch_to: "beta",
        asked: Mutex::new(Vec::new()),
    });
    let ctx = RequestContext::new().with_session(session.clone() as Arc<dyn McpSession>);
    let result = server
        .call_tool(
            "delete_note",
            json!({"path": "Inbox.md", "confirm_path": "Inbox.md"}),
            &ctx,
        )
        .await
        .unwrap();

    assert!(
        !result.is_error(),
        "{}",
        result.first_text().unwrap_or_default()
    );
    let asked = session.asked.lock().unwrap().clone();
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
        .call_tool(
            "read_note",
            json!({"path": "Salary review 2025.md", "vault": "named"}),
            &RequestContext::new(),
        )
        .await
        .unwrap();
    let text = result.first_text().unwrap_or_default().to_string();
    assert!(result.is_error(), "{text}");
    assert!(!text.contains("Salary review 2026.md"), "{text}");
    assert!(text.contains("Salary notes 2025.md"), "{text}");
}
