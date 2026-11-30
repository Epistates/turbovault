//! A note a person edited in a Git-backed vault, and never committed. The
//! agent is told what changed and how to go ahead: a write is refused with
//! the hash `read_note` returns, and a write holding that hash commits the
//! person's edit on its own before the agent's.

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

#[tokio::test]
async fn an_agent_can_write_a_note_a_person_is_editing_once_it_has_read_it() {
    let tmp = TempDir::new().unwrap();
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    git2::Repository::init_opts(tmp.path(), &opts).unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(
            VaultConfig::builder("vault", tmp.path())
                .write_backend(WriteBackend::Git)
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

    call(
        &server,
        "write_note",
        json!({"path": "Plan.md", "content": "# Plan\n"}),
    )
    .await
    .unwrap();
    let first = call(&server, "read_note", json!({"path": "Plan.md"}))
        .await
        .unwrap();
    let stale = first["data"]["hash"].as_str().unwrap().to_string();

    // A person types into the note in Obsidian.
    std::fs::write(tmp.path().join("Plan.md"), "# Plan\n\nShip on Friday.\n").unwrap();

    let refused = call(
        &server,
        "write_note",
        json!({"path": "Plan.md", "content": "# Plan\n\nby the agent\n", "expected_hash": stale}),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("outside TurboVault"), "{refused}");

    let read = call(&server, "read_note", json!({"path": "Plan.md"}))
        .await
        .unwrap();
    assert_eq!(read["data"]["content"], "# Plan\n\nShip on Friday.\n");
    let hash = read["data"]["hash"].as_str().unwrap().to_string();
    // The refusal sends the agent to read the note. It doesn't hand over the
    // hash, which would let a write go ahead over an edit nobody read.
    assert!(
        !refused.contains(&hash),
        "the refusal must not name the hash: {refused}"
    );
    assert!(refused.contains("read_note"), "{refused}");

    call(
        &server,
        "write_note",
        json!({
            "path": "Plan.md",
            "content": "# Plan\n\nShip on Friday.\n\nAgent: booked the room.\n",
            "expected_hash": hash,
        }),
    )
    .await
    .unwrap();

    let repo = git2::Repository::open(tmp.path()).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    let outside = head.parent(0).unwrap();
    assert_eq!(outside.message().ok(), Some("Outside edit to Plan.md"));
    let at = |commit: &git2::Commit<'_>| {
        let tree = commit.tree().unwrap();
        let blob = tree.get_path(std::path::Path::new("Plan.md")).unwrap().id();
        String::from_utf8(repo.find_blob(blob).unwrap().content().to_vec()).unwrap()
    };
    assert_eq!(at(&outside), "# Plan\n\nShip on Friday.\n");
    assert_eq!(
        at(&head),
        "# Plan\n\nShip on Friday.\n\nAgent: booked the room.\n"
    );
    assert!(repo.statuses(None).unwrap().is_empty());
}
