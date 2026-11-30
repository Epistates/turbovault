//! Vaults the operator configures, with `--vault` or the config file, are
//! registered with the configured settings on every start, whatever the
//! registry saved by an earlier session says. The registry keeps the vaults
//! added at runtime and which vault was active.
//!
//! Each test drives the real binary over stdio, with the registry in a temp
//! directory.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp_client::Client;
use turbomcp_transport::child_process::{ChildProcessConfig, ChildProcessTransport};

fn child_config(args: Vec<String>, cache_home: &Path) -> ChildProcessConfig {
    ChildProcessConfig {
        command: env!("CARGO_BIN_EXE_turbovault").to_string(),
        args,
        // The registry goes to a temp directory, never the real one.
        environment: Some(vec![(
            "XDG_CACHE_HOME".to_string(),
            cache_home.display().to_string(),
        )]),
        kill_on_drop: true,
        ..Default::default()
    }
}

async fn start_with(args: Vec<String>, cache_home: &Path) -> Client<ChildProcessTransport> {
    let client = Client::new(ChildProcessTransport::new(child_config(args, cache_home)));
    client.initialize().await.expect("initialize over stdio");
    client
}

/// Run the binary with `args` and stdin closed, and return what it printed
/// to stderr if it refused to start. A server that starts serves stdio until
/// stdin closes, so it exits at once either way.
fn startup_error(args: &[String], cache_home: &Path) -> Option<String> {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_turbovault"))
        .args(args)
        .env("XDG_CACHE_HOME", cache_home)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run the binary");
    (!output.status.success()).then(|| String::from_utf8_lossy(&output.stderr).into_owned())
}

/// A config file in its own temp directory.
fn config_file(yaml: &str) -> (TempDir, Vec<String>) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("turbovault.yaml");
    std::fs::write(&path, yaml).unwrap();
    let args = vec!["--config".to_string(), path.display().to_string()];
    (dir, args)
}

async fn start(vault: &Path, cache_home: &Path) -> Client<ChildProcessTransport> {
    start_with(
        vec!["--vault".to_string(), vault.display().to_string()],
        cache_home,
    )
    .await
}

fn arguments(args: Value) -> HashMap<String, Value> {
    match args {
        Value::Object(map) => map.into_iter().collect(),
        _ => HashMap::new(),
    }
}

/// The tool's result as JSON, error or not.
async fn call_raw(client: &Client<ChildProcessTransport>, name: &str, args: Value) -> Value {
    let result = client
        .call_tool(name, Some(arguments(args)), None)
        .await
        .unwrap_or_else(|e| panic!("{name} failed: {e}"));
    serde_json::to_value(&result).unwrap()
}

/// The tool's structured result; panics on a tool error.
async fn call(client: &Client<ChildProcessTransport>, name: &str, args: Value) -> Value {
    let value = call_raw(client, name, args).await;
    assert_ne!(value["isError"], json!(true), "{name} errored: {value}");
    value["structuredContent"].clone()
}

/// A restart with `--vault` pointing at another folder works on that folder,
/// though the registry saved `default` at the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_vault_flag_names_the_folder_the_server_works_on() {
    let old = TempDir::new().unwrap();
    let new = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    std::fs::write(old.path().join("Note.md"), "# In the old folder\n").unwrap();
    std::fs::write(new.path().join("Note.md"), "# In the new folder\n").unwrap();

    // set_active_vault saves the registry.
    {
        let client = start(old.path(), cache.path()).await;
        call(&client, "set_active_vault", json!({"name": "default"})).await;
    }

    let client = start(new.path(), cache.path()).await;
    let read = call(&client, "read_note", json!({"path": "Note.md"})).await;
    assert_eq!(read["data"]["content"], "# In the new folder\n");
    call(
        &client,
        "write_note",
        json!({"path": "Written.md", "content": "written in the second session\n"}),
    )
    .await;
    assert!(
        new.path().join("Written.md").exists() && !old.path().join("Written.md").exists(),
        "a write must land in the folder --vault names"
    );
}

/// A config file change to a vault the registry also holds takes effect on
/// the next start: here the vault is made read-only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_config_file_change_to_a_saved_vault_takes_effect() {
    let vault = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let config_dir = TempDir::new().unwrap();
    let config_path = config_dir.path().join("turbovault.yaml");
    let config_args = vec!["--config".to_string(), config_path.display().to_string()];
    let yaml = |extra: &str| {
        format!(
            "vaults:\n  - name: notes\n    path: {}\n{extra}",
            vault.path().display()
        )
    };

    std::fs::write(&config_path, yaml("")).unwrap();
    {
        let client = start_with(config_args.clone(), cache.path()).await;
        call(&client, "set_active_vault", json!({"name": "notes"})).await;
    }

    std::fs::write(&config_path, yaml("    allowed_operations: read\n")).unwrap();
    let client = start_with(config_args, cache.path()).await;
    let listed = call(&client, "list_vaults", json!({"name": "notes"})).await;
    assert_eq!(
        listed["data"]["config"]["allowed_operations"],
        json!(["read"])
    );
    let written = call_raw(
        &client,
        "write_note",
        json!({"path": "Written.md", "content": "written to a read-only vault\n"}),
    )
    .await;
    assert_eq!(written["isError"], json!(true), "{written}");
    assert!(!vault.path().join("Written.md").exists());
}

/// A vault added at runtime is remembered, and so is the active vault, while
/// the configured vault is registered from the configuration again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_registry_remembers_runtime_vaults_and_the_active_one() {
    let configured = TempDir::new().unwrap();
    let added = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();

    {
        let client = start(configured.path(), cache.path()).await;
        call(
            &client,
            "add_vault",
            json!({"name": "extra", "path": added.path().display().to_string()}),
        )
        .await;
        call(&client, "set_active_vault", json!({"name": "extra"})).await;
    }

    // The vault is remembered, but --vault decides where a new process
    // starts: what the operator configured wins over what an earlier session
    // left active.
    let client = start(configured.path(), cache.path()).await;
    let listed = call(&client, "list_vaults", json!({})).await;
    assert_eq!(listed["data"]["active_vault"], "default", "{listed}");
    let mut names: Vec<&str> = listed["data"]["vaults"]
        .as_array()
        .unwrap()
        .iter()
        .map(|vault| vault["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["default", "extra"]);
}

/// With no active vault remembered, the configured vault marked `is_default`
/// is active, wherever it is in the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_vault_marked_is_default_is_active_on_a_first_start() {
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let (_config, args) = config_file(&format!(
        "vaults:\n  - name: first\n    path: {}\n  - name: second\n    path: {}\n    is_default: true\n",
        first.path().display(),
        second.path().display()
    ));
    let client = start_with(args, cache.path()).await;
    let listed = call(&client, "list_vaults", json!({})).await;
    assert_eq!(listed["data"]["active_vault"], "second", "{listed}");
}

/// Two vaults marked `is_default` is a configuration error naming both.
#[test]
fn two_vaults_marked_is_default_stop_startup() {
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let (_config, args) = config_file(&format!(
        "vaults:\n  - name: first\n    path: {}\n    is_default: true\n  - name: second\n    path: {}\n    is_default: true\n",
        first.path().display(),
        second.path().display()
    ));
    let error = startup_error(&args, cache.path()).expect("startup is refused");
    assert!(
        error.contains("'first'") && error.contains("'second'") && error.contains("is_default"),
        "{error}"
    );
    assert!(error.contains("Remove is_default from all but"), "{error}");
}

/// A `--vault` folder that doesn't exist stops startup, naming it, and isn't
/// created: a mistyped path would otherwise serve an empty vault.
#[test]
fn a_missing_vault_folder_stops_startup() {
    let parent = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let missing = parent.path().join("Obsidain");
    let args = vec!["--vault".to_string(), missing.display().to_string()];
    let error = startup_error(&args, cache.path()).expect("startup is refused");
    assert!(error.contains("Obsidain"), "{error}");
    assert!(error.contains("create: true"), "{error}");
    assert!(!missing.exists(), "the folder must not be created");
}

/// The same for a config file vault, whose error names the vault too.
#[test]
fn a_missing_config_file_vault_folder_stops_startup() {
    let parent = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let missing = parent.path().join("Notse");
    let (_config, args) = config_file(&format!(
        "vaults:\n  - name: notes\n    path: {}\n",
        missing.display()
    ));
    let error = startup_error(&args, cache.path()).expect("startup is refused");
    assert!(
        error.contains("'notes'") && error.contains("Notse"),
        "{error}"
    );
    assert!(error.contains("create: true"), "{error}");
    assert!(!missing.exists(), "the folder must not be created");
}

/// An `allowed_operations` name TurboVault doesn't know stops startup, naming
/// the vault and the value, without `--init` as with it.
#[test]
fn an_unknown_allowed_operation_stops_startup() {
    let vault = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let (_config, args) = config_file(&format!(
        "vaults:\n  - name: notes\n    path: {}\n    allowed_operations: [read, wirte]\n",
        vault.path().display()
    ));
    let error = startup_error(&args, cache.path()).expect("startup is refused");
    assert!(
        error.contains("'notes'") && error.contains("wirte"),
        "{error}"
    );
    assert!(
        error.contains("Use any of") && error.contains("read") && error.contains("write"),
        "{error}"
    );
}

/// What the server logged while starting with `args` and stdin closed.
fn startup_log(args: &[String], cache_home: &Path) -> String {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_turbovault"))
        .args(args)
        .env("XDG_CACHE_HOME", cache_home)
        .env("RUST_LOG", "info")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run the binary");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The server says which vault is active at startup and why, so a person
/// whose startup vault changed (is_default counts since 4.2) can see the
/// reason.
#[test]
fn startup_says_which_vault_is_active_and_why() {
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let (_config, args) = config_file(&format!(
        "vaults:\n  - name: first\n    path: {}\n  - name: second\n    path: {}\n    is_default: true\n",
        first.path().display(),
        second.path().display()
    ));
    let log = startup_log(&args, cache.path());
    assert!(
        log.contains("Active vault: 'second', because it is the configured startup vault"),
        "{log}"
    );

    let only = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let args = vec!["--vault".to_string(), only.path().display().to_string()];
    let log = startup_log(&args, cache.path());
    assert!(
        log.contains("Active vault: 'default', because it is the configured startup vault"),
        "{log}"
    );
}

/// An empty folder is a vault the server starts on, as the container image
/// does with a fresh mount at its vault folder.
#[test]
fn an_empty_vault_folder_starts_the_server() {
    let empty = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let args = vec![
        "--vault".to_string(),
        empty.path().display().to_string(),
        "--profile".to_string(),
        "production".to_string(),
        "--init".to_string(),
    ];
    startup_log(&args, cache.path());
}
