//! A call that names its vault in `vault` is decided by that vault's
//! settings, not the active vault's: the format of `read_note`'s hash, the
//! backend defaults of `delete_note` and `move_note`, a required commit
//! message and the audit trail all follow the named vault.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::{VaultConfig, VaultGitConfig, WriteBackend};

async fn call_raw(
    server: &ObsidianMcpServer,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    match server
        .call_tool(name, arguments, &RequestContext::new())
        .await
    {
        Ok(result) if result.is_error() => Err(result.first_text().unwrap_or_default().to_string()),
        Ok(result) => Ok(result.structured_content.unwrap_or(Value::Null)),
        Err(error) => Err(error.to_string()),
    }
}

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    call_raw(server, name, arguments.clone())
        .await
        .unwrap_or_else(|error| panic!("{name} {arguments} failed: {error}"))
}

fn init_git_repo(dir: &std::path::Path) {
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    let repo = git2::Repository::init_opts(dir, &opts).unwrap();
    let tree_oid = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree_oid).unwrap();
    let sig = git2::Signature::now("Init", "init@example").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
}

/// A server with a plain-folder vault `plain` and a Git-backed vault `repo`.
/// `active` names the one that is the server's active vault.
async fn plain_and_git(active: &str, git: VaultGitConfig) -> (TempDir, TempDir, ObsidianMcpServer) {
    let plain = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("plain", plain.path()).build().unwrap())
        .await
        .unwrap();
    server
        .multi_vault()
        .add_vault(
            VaultConfig::builder("repo", repo.path())
                .write_backend(WriteBackend::Git)
                .git(git)
                .build()
                .unwrap(),
        )
        .await
        .unwrap();
    server.multi_vault().set_active_vault(active).await.unwrap();
    (plain, repo, server)
}

/// `read_note`'s `hash` is the token a later write to the same vault takes
/// as `expected_hash`, so a Git-backed vault named while a plain one is
/// active returns a Git blob id.
#[tokio::test]
#[serial_test::serial]
async fn read_note_hash_is_in_the_named_vaults_format() {
    let (_plain, _repo, server) = plain_and_git("plain", VaultGitConfig::default()).await;
    call(
        &server,
        "write_note",
        json!({"path": "Note.md", "content": "one\n", "vault": "repo"}),
    )
    .await;

    let read = call(
        &server,
        "read_note",
        json!({"path": "Note.md", "vault": "repo"}),
    )
    .await;
    let hash = read["data"]["hash"].as_str().unwrap().to_string();

    let written = call_raw(
        &server,
        "write_note",
        json!({"path": "Note.md", "content": "two\n", "vault": "repo", "expected_hash": hash}),
    )
    .await;
    assert_eq!(
        hash.len(),
        40,
        "a Git-backed vault's token is a 40-char blob oid"
    );
    assert!(
        written.is_ok(),
        "the hash read_note returned must be accepted"
    );
}

/// The reverse: the Git vault is active, the plain vault is named.
#[tokio::test]
#[serial_test::serial]
async fn read_note_hash_round_trips_on_a_named_plain_vault() {
    let (_plain, _repo, server) = plain_and_git("repo", VaultGitConfig::default()).await;
    call(
        &server,
        "write_note",
        json!({"path": "Note.md", "content": "one\n", "vault": "plain"}),
    )
    .await;
    let read = call(
        &server,
        "read_note",
        json!({"path": "Note.md", "vault": "plain"}),
    )
    .await;
    let hash = read["data"]["hash"].as_str().unwrap().to_string();
    let written = call_raw(
        &server,
        "write_note",
        json!({"path": "Note.md", "content": "two\n", "vault": "plain", "expected_hash": hash}),
    )
    .await;
    assert!(
        written.is_ok(),
        "the hash read_note returned must be accepted"
    );
}

/// On a Git-backed vault `delete_note` refuses a note other notes link to,
/// unless told otherwise, also when it's named while a plain vault is
/// active.
#[tokio::test]
#[serial_test::serial]
async fn delete_note_keeps_the_named_git_vaults_backlink_refusal() {
    let (_plain, repo, server) = plain_and_git("plain", VaultGitConfig::default()).await;
    for (path, content) in [
        ("Target.md", "# Target\n"),
        ("Source.md", "See [[Target]].\n"),
    ] {
        call(
            &server,
            "write_note",
            json!({"path": path, "content": content, "vault": "repo"}),
        )
        .await;
    }

    let deleted = call_raw(
        &server,
        "delete_note",
        json!({"path": "Target.md", "confirm_path": "Target.md", "vault": "repo"}),
    )
    .await;
    assert!(
        deleted.is_err() && repo.path().join("Target.md").exists(),
        "a linked note in a Git-backed vault must not be deleted by default"
    );
}

/// On a Git-backed vault `move_note` rewrites the links to the note by
/// default, also when it's named while a plain vault is active.
#[tokio::test]
#[serial_test::serial]
async fn move_note_keeps_the_named_git_vaults_link_rewrite() {
    let (_plain, repo, server) = plain_and_git("plain", VaultGitConfig::default()).await;
    for (path, content) in [
        ("Target.md", "# Target\n"),
        ("Source.md", "See [[Target]].\n"),
    ] {
        call(
            &server,
            "write_note",
            json!({"path": path, "content": content, "vault": "repo"}),
        )
        .await;
    }

    call(
        &server,
        "move_note",
        json!({"from": "Target.md", "to": "Renamed.md", "vault": "repo"}),
    )
    .await;
    let source = std::fs::read_to_string(repo.path().join("Source.md")).unwrap();
    assert!(
        source.contains("[[Renamed]]"),
        "the link in Source.md should follow the move: {source:?}"
    );
}

/// A Git-backed vault that requires a commit message refuses a write
/// without one, also when it's named while a plain vault is active.
#[tokio::test]
#[serial_test::serial]
async fn a_named_vaults_commit_message_requirement_applies() {
    let (_plain, repo, server) = plain_and_git(
        "plain",
        VaultGitConfig::default().with_require_commit_message(true),
    )
    .await;

    let written = call_raw(
        &server,
        "write_note",
        json!({"path": "Note.md", "content": "one\n", "vault": "repo"}),
    )
    .await;
    assert!(
        written.is_err(),
        "the vault requires a commit message and none was given"
    );
    assert!(!repo.path().join("Note.md").exists(), "nothing was written");
}

/// The audit trail of a plain-folder vault is served when a Git-backed vault
/// is active.
#[tokio::test]
#[serial_test::serial]
async fn audit_log_of_a_named_plain_vault_is_served() {
    let (_plain, _repo, server) = plain_and_git("repo", VaultGitConfig::default()).await;
    call(
        &server,
        "write_note",
        json!({"path": "Note.md", "content": "one\n", "vault": "plain"}),
    )
    .await;
    let log = call_raw(&server, "audit_log", json!({"vault": "plain"})).await;
    assert!(log.is_ok(), "a plain-folder vault has an audit trail");
}
