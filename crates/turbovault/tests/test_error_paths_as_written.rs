//! An error names a path the way the caller wrote it, or relative to the
//! vault, never as the server's absolute path: that path says where the
//! server keeps the vault and whose home folder it is in.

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

/// Whether `text` holds any spelling of `root`, the folder the vault is in.
fn names_the_server_folder(text: &str, root: &Path) -> bool {
    let real = root.canonicalize().unwrap();
    [root, real.as_path()]
        .iter()
        .any(|folder| text.contains(&*folder.to_string_lossy()))
}

#[tokio::test]
async fn traversal_and_resource_errors_show_the_path_as_written() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "A.md", "# A\n");
    write(&vault, ".obsidian/hidden.md", "# hidden\n");
    write(&vault, "Big.md", &"x".repeat(2048));
    write(root.path(), "outside.md", "# outside\n");
    let mut config = VaultConfig::builder("main", &vault).build().unwrap();
    config.max_file_size = Some(1024);
    let server = ObsidianMcpServer::new().unwrap();
    server.multi_vault().add_vault(config).await.unwrap();
    server.multi_vault().set_active_vault("main").await.unwrap();

    let refused = call(&server, "read_note", json!({"path": "../outside.md"}))
        .await
        .unwrap_err();
    assert!(refused.contains("Path traversal"), "{refused}");
    assert!(refused.contains("../outside.md"), "{refused}");
    assert!(!names_the_server_folder(&refused, root.path()), "{refused}");

    let ctx = RequestContext::new();
    for (uri, shown) in [
        ("obsidian://note/main/../outside.md", "../outside.md"),
        (
            "obsidian://note/main/.obsidian/hidden.md",
            ".obsidian/hidden.md",
        ),
        ("obsidian://note/main/Big.md", "Big.md"),
    ] {
        let error = server.read_resource(uri, &ctx).await.unwrap_err();
        let text = format!(
            "{} {}",
            error.message,
            error.data().map(Value::to_string).unwrap_or_default()
        );
        assert!(text.contains(shown), "{uri}: {text}");
        assert!(
            !names_the_server_folder(&text, root.path()),
            "{uri}: {text}"
        );
    }
}
