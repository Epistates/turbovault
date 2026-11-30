//! A fanout's commits reach the base vault when it merges, so the merge is
//! held to the base vault's own rules. The fanout works in a checkout of its
//! own, which lacks a `.turbovault.yaml` the base vault keeps uncommitted, so
//! its writes there aren't checked against the base vault's immutable
//! folders; the merge is.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::{VaultConfig, WriteBackend};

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

/// A Git-backed vault with `raw/` kept immutable by an uncommitted
/// `.turbovault.yaml`, and a source already filed there.
async fn ruled_git_vault() -> (TempDir, ObsidianMcpServer) {
    let tmp = TempDir::new().unwrap();
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    let repo = git2::Repository::init_opts(tmp.path(), &opts).unwrap();
    let tree = repo
        .find_tree(repo.index().unwrap().write_tree().unwrap())
        .unwrap();
    let sig = git2::Signature::now("Init", "init@example").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    std::fs::write(tmp.path().join(".turbovault.yaml"), "immutable:\n  - raw\n").unwrap();

    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(
            VaultConfig::builder("base", tmp.path())
                .write_backend(WriteBackend::Git)
                .build()
                .unwrap(),
        )
        .await
        .unwrap();
    server.multi_vault().set_active_vault("base").await.unwrap();
    call(
        &server,
        "write_note",
        json!({"path": "raw/source.md", "content": "# The source\n"}),
    )
    .await
    .unwrap();
    (tmp, server)
}

#[tokio::test]
async fn a_fanout_that_changed_an_immutable_file_is_not_merged() {
    let (tmp, server) = ruled_git_vault().await;
    let begun = call(&server, "fanout", json!({"action": "begin"}))
        .await
        .unwrap();
    let fanout_vault = begun["data"]["fanout_vault"].as_str().unwrap().to_string();

    // The fanout's own vault has no rules, so the edit is let through there.
    call(
        &server,
        "write_note",
        json!({
            "vault": fanout_vault,
            "path": "raw/source.md",
            "content": "# Rewritten\n",
            "expected_hash": "blind",
        }),
    )
    .await
    .unwrap();

    let refused = call(&server, "fanout", json!({"action": "commit"}))
        .await
        .unwrap_err();
    assert!(refused.contains("raw/source.md"), "{refused}");
    assert!(refused.contains("immutable"), "{refused}");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("raw/source.md")).unwrap(),
        "# The source\n"
    );

    // The fanout is still open, so its work can be undone or abandoned.
    call(&server, "fanout", json!({"action": "abandon"}))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_fanout_that_only_adds_to_an_immutable_folder_is_merged() {
    let (tmp, server) = ruled_git_vault().await;
    let begun = call(&server, "fanout", json!({"action": "begin"}))
        .await
        .unwrap();
    let fanout_vault = begun["data"]["fanout_vault"].as_str().unwrap().to_string();

    call(
        &server,
        "write_note",
        json!({"vault": fanout_vault, "path": "raw/second.md", "content": "# Another source\n"}),
    )
    .await
    .unwrap();
    call(
        &server,
        "write_note",
        json!({"vault": fanout_vault, "path": "wiki/Summary.md", "content": "# Summary\n"}),
    )
    .await
    .unwrap();

    call(&server, "fanout", json!({"action": "commit"}))
        .await
        .unwrap();
    assert!(tmp.path().join("raw/second.md").exists());
    assert!(tmp.path().join("wiki/Summary.md").exists());
}
