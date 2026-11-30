//! `add_vault` registers a folder of its own. A vault's folder under a second
//! name, a folder inside or around a vault, and a protected folder such as a
//! vault's `.git` would each get none of that vault's settings, so they are
//! refused.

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

/// A read-only vault that keeps `Private` out of reach.
async fn restricted_server(vault: &Path) -> ObsidianMcpServer {
    let mut config = VaultConfig::builder("reference", vault).build().unwrap();
    config.allowed_operations = Some(["read".to_string()].into());
    config.excluded_paths = Some(["Private".to_string()].into());
    let server = ObsidianMcpServer::new().unwrap();
    server.multi_vault().add_vault(config).await.unwrap();
    server
        .multi_vault()
        .set_active_vault("reference")
        .await
        .unwrap();
    server
}

async fn add_vault(server: &ObsidianMcpServer, name: &str, path: &Path) -> Result<Value, String> {
    call(
        server,
        "add_vault",
        json!({"name": name, "path": path.to_string_lossy()}),
    )
    .await
}

#[tokio::test]
async fn a_registered_vaults_folder_and_what_overlaps_it_are_refused() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "Public.md", "# Public\n");
    write(&vault, "Private/secret.md", "PRIVATE-FOLDER-CONTENT\n");
    let server = restricted_server(&vault).await;

    let attempts = [
        ("same", vault.clone()),
        ("inside", vault.join("Private")),
        ("around", root.path().to_path_buf()),
    ];
    for (name, path) in attempts {
        let refused = add_vault(&server, name, &path).await.unwrap_err();
        assert!(
            refused.contains("the vault 'reference'"),
            "{name}: {refused}"
        );
    }
    #[cfg(unix)]
    {
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&vault, &alias).unwrap();
        let refused = add_vault(&server, "alias", &alias).await.unwrap_err();
        assert!(refused.contains("the vault 'reference'"), "{refused}");
    }

    let vaults = server.multi_vault().list_vaults().await.unwrap();
    assert_eq!(vaults.len(), 1, "{vaults:?}");
    assert!(
        call(
            &server,
            "write_note",
            json!({"path": "New.md", "content": "x"})
        )
        .await
        .unwrap_err()
        .contains("does not allow write")
    );
    assert!(!vault.join("New.md").exists());
}

#[tokio::test]
async fn create_inside_a_registered_vault_is_refused_before_anything_is_made() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "Public.md", "# Public\n");
    let server = restricted_server(&vault).await;

    let refused = call(
        &server,
        "add_vault",
        json!({"name": "nested", "path": vault.join("Nested").to_string_lossy(), "create": true}),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("the vault 'reference'"), "{refused}");
    assert!(!vault.join("Nested").exists(), "{refused}");
}

#[tokio::test]
async fn a_protected_folder_is_never_a_vault() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "Public.md", "# Public\n");
    write(&vault, ".git/config", "[core]\n\tbare = false\n");
    std::fs::create_dir_all(vault.join(".git/hooks")).unwrap();
    std::fs::create_dir_all(vault.join(".obsidian/plugins")).unwrap();
    std::fs::create_dir_all(vault.join(".turbovault")).unwrap();
    std::fs::create_dir_all(vault.join("node_modules/pkg")).unwrap();
    // No vault is registered here: the folder names alone are refused.
    let server = ObsidianMcpServer::new().unwrap();

    for (name, relative) in [
        ("git", ".git"),
        ("hooks", ".git/hooks"),
        ("obsidian", ".obsidian"),
        ("plugins", ".obsidian/plugins"),
        ("turbovault", ".turbovault"),
        ("packages", "node_modules/pkg"),
    ] {
        let refused = add_vault(&server, name, &vault.join(relative))
            .await
            .unwrap_err();
        assert!(refused.contains("out of reach"), "{relative}: {refused}");
    }
    #[cfg(unix)]
    {
        let alias = root.path().join("hooks-alias");
        std::os::unix::fs::symlink(vault.join(".git/hooks"), &alias).unwrap();
        let refused = add_vault(&server, "alias", &alias).await.unwrap_err();
        assert!(refused.contains("out of reach"), "{refused}");
    }

    assert!(server.multi_vault().list_vaults().await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(vault.join(".git/hooks")).unwrap().count(),
        0
    );
}
