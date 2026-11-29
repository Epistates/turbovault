//! The periodic-note tools read Obsidian's settings from the vault's
//! `.obsidian` folder, which arrives with the vault. Only a regular file
//! really inside the vault is read, and never more than the size limit.

use std::path::Path;
use std::time::Duration;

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

async fn server_for(vault: &Path) -> ObsidianMcpServer {
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("notes", vault).build().unwrap())
        .await
        .unwrap();
    server
        .multi_vault()
        .set_active_vault("notes")
        .await
        .unwrap();
    server
}

/// `get_periodic_note`, which must answer within a few seconds whatever the
/// settings path holds.
async fn daily(server: &ObsidianMcpServer, create: bool) -> Result<Value, String> {
    tokio::time::timeout(
        Duration::from_secs(20),
        call(
            server,
            "get_periodic_note",
            json!({"period": "daily", "date": "2026-10-13", "create": create}),
        ),
    )
    .await
    .expect("the settings read waited on what the path holds")
}

/// Only Public.md and the folders the test made are in the vault.
fn assert_no_note_made(vault: &Path) {
    let mut notes = Vec::new();
    let mut stack = vec![vault.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                notes.push(path);
            }
        }
    }
    assert_eq!(notes, vec![vault.join("Public.md")]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settings_file_that_is_a_symlink_is_not_followed() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "Public.md", "# Public\n");
    std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
    let outside = root.path().join("elsewhere.json");
    std::fs::write(&outside, r#"{"folder":"FromOutside"}"#).unwrap();
    std::os::unix::fs::symlink(&outside, vault.join(".obsidian/daily-notes.json")).unwrap();
    let server = server_for(&vault).await;

    let refused = daily(&server, true).await.unwrap_err();
    assert!(refused.contains("symbolic link"), "{refused}");
    assert!(
        !refused.contains(&root.path().to_string_lossy().to_string()),
        "{refused}"
    );
    assert_no_note_made(&vault);
    assert!(!vault.join("FromOutside").exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_symlinked_obsidian_folder_is_not_followed() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "Public.md", "# Public\n");
    let shared = root.path().join("shared-settings");
    write(&shared, "daily-notes.json", r#"{"folder":"FromOutside"}"#);
    std::os::unix::fs::symlink(&shared, vault.join(".obsidian")).unwrap();
    let server = server_for(&vault).await;

    let refused = daily(&server, true).await.unwrap_err();
    assert!(refused.contains("symbolic link"), "{refused}");
    assert_no_note_made(&vault);
}

/// A pipe never ends and reports a size of zero, so a reader that trusts the
/// size reads it until it closes, and an open waits for a writer.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settings_path_that_is_a_pipe_is_refused_without_waiting() {
    use std::os::unix::ffi::OsStrExt;

    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "Public.md", "# Public\n");
    std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
    let fifo = vault.join(".obsidian/daily-notes.json");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(mkfifo(&c_path), 0);
    let server = server_for(&vault).await;

    let refused = daily(&server, false).await.unwrap_err();
    assert!(refused.contains("not a regular file"), "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settings_file_past_the_limit_is_refused() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "Public.md", "# Public\n");
    let padded = format!("{{\"folder\":\"Journal\"{}}}", " ".repeat(1 << 20));
    write(&vault, ".obsidian/daily-notes.json", &padded);
    let server = server_for(&vault).await;

    let refused = daily(&server, false).await.unwrap_err();
    assert!(refused.contains("larger than a settings file"), "{refused}");
}

/// Settings in a real file are read as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settings_file_inside_the_vault_is_read() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("vault");
    write(&vault, "Public.md", "# Public\n");
    write(
        &vault,
        ".obsidian/daily-notes.json",
        r#"{"folder":"Journal"}"#,
    );
    let server = server_for(&vault).await;

    let note = daily(&server, false).await.unwrap();
    assert_eq!(note["data"]["path"], "Journal/2026-10-13.md", "{note}");
}

/// `mkfifo(2)`, through the libc the standard library already links.
#[cfg(unix)]
#[allow(unsafe_code)]
fn mkfifo(path: &std::ffi::CStr) -> i32 {
    // `mode_t` is 16 bits on macOS and 32 elsewhere.
    #[cfg(target_os = "macos")]
    type Mode = u16;
    #[cfg(not(target_os = "macos"))]
    type Mode = u32;
    unsafe extern "C" {
        fn mkfifo(path: *const std::ffi::c_char, mode: Mode) -> i32;
    }
    // SAFETY: `path` is a valid NUL-terminated string for the whole call.
    unsafe { mkfifo(path.as_ptr(), 0o600) }
}
