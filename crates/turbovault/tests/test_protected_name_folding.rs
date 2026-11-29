//! Protected and excluded folder names are compared the way the filesystem
//! finds them: whatever their case, Unicode form or trailing dots, and with
//! the long `ſ` as `s`. The note tools and the index both use that test, so a
//! folder the tools refuse is never searchable either.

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

async fn server_excluding(vault: &Path, excluded: &str) -> ObsidianMcpServer {
    let mut config = VaultConfig::builder("notes", vault).build().unwrap();
    config.excluded_paths = Some([excluded.to_string()].into());
    let server = ObsidianMcpServer::new().unwrap();
    server.multi_vault().add_vault(config).await.unwrap();
    server
        .multi_vault()
        .set_active_vault("notes")
        .await
        .unwrap();
    server
}

#[tokio::test]
async fn an_excluded_folder_in_another_case_is_neither_readable_nor_searchable() {
    let vault = TempDir::new().unwrap();
    write(
        vault.path(),
        "Public.md",
        "# Public\n\nzebracase in the open.\n",
    );
    write(
        vault.path(),
        "Private/salary.md",
        "# Salary\n\nzebracase token: the figure is 123456.\n",
    );
    let server = server_excluding(vault.path(), "private").await;

    let refused = call(&server, "read_note", json!({"path": "Private/salary.md"}))
        .await
        .unwrap_err();
    assert!(refused.contains("Protected path"), "{refused}");
    let found = call(&server, "search", json!({"query": "zebracase"}))
        .await
        .unwrap();
    let found = found["data"].to_string();
    assert!(found.contains("Public.md"), "{found}");
    assert!(!found.contains("123456"), "{found}");
}

/// The settings name the folder in one Unicode form and the filesystem
/// holds it in the other, as a name typed into a YAML file and a folder made
/// in Finder do.
#[tokio::test]
async fn an_excluded_folder_in_another_unicode_form_is_protected() {
    let composed = "Priv\u{e9}";
    let decomposed = "Prive\u{301}";
    let vault = TempDir::new().unwrap();
    write(
        vault.path(),
        "Public.md",
        "# Public\n\nzebraform in the open.\n",
    );
    write(
        vault.path(),
        &format!("{decomposed}/journal.md"),
        "zebraform token: the diagnosis.\n",
    );
    let server = server_excluding(vault.path(), composed).await;

    for spelling in [composed, decomposed] {
        let refused = call(
            &server,
            "read_note",
            json!({"path": format!("{spelling}/journal.md")}),
        )
        .await
        .unwrap_err();
        assert!(
            refused.contains("Protected path"),
            "{spelling:?}: {refused}"
        );
    }
    let found = call(&server, "search", json!({"query": "zebraform"}))
        .await
        .unwrap();
    let found = found["data"].to_string();
    assert!(found.contains("Public.md"), "{found}");
    assert!(!found.contains("diagnosis"), "{found}");
}

/// APFS finds `.obsidian` under a name spelled with U+017F, which lower-casing
/// leaves alone and case folding makes an `s`.
#[tokio::test]
async fn a_protected_folder_under_a_folded_alias_is_refused() {
    let vault = TempDir::new().unwrap();
    write(vault.path(), "A.md", "# A\n");
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("notes", vault.path()).build().unwrap())
        .await
        .unwrap();
    server
        .multi_vault()
        .set_active_vault("notes")
        .await
        .unwrap();

    for alias in [
        ".ob\u{17f}idian/plugins/x/main.js",
        ".OBSIDIAN/plugins/x/main.js",
        ".obsidian./plugins/x/main.js",
        ".turbovault /audit/operations.jsonl",
    ] {
        let refused = call(
            &server,
            "write_note",
            json!({"path": alias, "content": "/* plugin code */\n"}),
        )
        .await
        .unwrap_err();
        assert!(refused.contains("Protected path"), "{alias:?}: {refused}");
    }
    assert!(!vault.path().join(".obsidian/plugins").exists());
    let names: Vec<String> = std::fs::read_dir(vault.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names
            .iter()
            .all(|name| name == "A.md" || name == ".turbovault"),
        "{names:?}"
    );
}
