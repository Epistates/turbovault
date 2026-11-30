//! `write_note` says whether a note already exists only for a path inside
//! the vault. For any other path it refuses the path, the same way whether
//! or not a file is there.

use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::VaultConfig;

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

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[tokio::test]
async fn a_path_outside_the_vault_gets_the_same_answer_whether_or_not_it_exists() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "A.md", "# A\n");
    write(root.path(), "outside/private.md", "FAKE\n");
    write(&vault, ".git/notes.md", "[core]\n");
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("main", &vault).build().unwrap())
        .await
        .unwrap();
    server.multi_vault().set_active_vault("main").await.unwrap();

    let there = call(
        &server,
        "write_note",
        json!({"path": "../outside/private.md", "content": "x"}),
    )
    .await
    .unwrap_err();
    let absent = call(
        &server,
        "write_note",
        json!({"path": "../outside/absent.md", "content": "x"}),
    )
    .await
    .unwrap_err();
    assert!(there.contains("Path traversal"), "{there}");
    assert!(absent.contains("Path traversal"), "{absent}");
    assert!(!there.contains("exists"), "{there}");

    let protected = call(
        &server,
        "write_note",
        json!({"path": ".git/notes.md", "content": "x"}),
    )
    .await
    .unwrap_err();
    assert!(protected.contains("Protected path"), "{protected}");

    assert_eq!(
        std::fs::read_to_string(root.path().join("outside/private.md")).unwrap(),
        "FAKE\n"
    );
    assert!(!root.path().join("outside/absent.md").exists());
    assert_eq!(
        std::fs::read_to_string(vault.join(".git/notes.md")).unwrap(),
        "[core]\n"
    );

    // Inside the vault the friendly answer stays.
    let exists = call(
        &server,
        "write_note",
        json!({"path": "A.md", "content": "x"}),
    )
    .await
    .unwrap_err();
    assert!(exists.contains("exists"), "{exists}");
}
