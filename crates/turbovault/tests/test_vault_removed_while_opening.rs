//! A vault removed while its first tool call is still opening it leaves
//! nothing behind: registering another folder under the same name serves
//! that folder, never the removed one.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::VaultConfig;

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
async fn a_vault_re_added_under_the_same_name_uses_its_new_folder() {
    let old = TempDir::new().unwrap();
    let new = TempDir::new().unwrap();
    std::fs::write(old.path().join("Note.md"), "# In the old folder\n").unwrap();
    std::fs::write(new.path().join("Note.md"), "# In the new folder\n").unwrap();

    // `notes` is registered but not opened yet, as a vault restored from the
    // registry cache at startup is (cli.rs registers those the same way).
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("notes", old.path()).build().unwrap())
        .await
        .unwrap();

    // The first call for the vault opens it; the vault is removed meanwhile.
    let ctx = RequestContext::new();
    let (_first_read, removed) = tokio::join!(
        server.call_tool("read_note", json!({"path": "Note.md"}), &ctx),
        server.call_tool("remove_vault", json!({"name": "notes"}), &ctx),
    );
    assert!(removed.is_ok_and(|result| !result.is_error()));
    let listed = call(&server, "list_vaults", json!({})).await;
    assert_eq!(listed["data"]["vaults"], json!([]));

    // The same name now points at another folder.
    call(
        &server,
        "add_vault",
        json!({"name": "notes", "path": new.path().to_string_lossy()}),
    )
    .await;

    let read = call(
        &server,
        "read_note",
        json!({"path": "Note.md", "vault": "notes"}),
    )
    .await;
    call(
        &server,
        "write_note",
        json!({"path": "Written.md", "content": "written after the re-add\n", "vault": "notes"}),
    )
    .await;

    assert_eq!(
        read["data"]["content"].as_str().unwrap(),
        "# In the new folder\n",
        "`notes` is registered at the new folder, so its notes come from there"
    );
    assert!(
        new.path().join("Written.md").exists() && !old.path().join("Written.md").exists(),
        "a write to `notes` must land in the folder it is registered at"
    );
}
