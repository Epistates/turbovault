//! A fanout is a checkout of its base vault, so it is held to the base
//! vault's settings: what it may do (`allowed_operations`) and what it may
//! not reach (`excluded_paths`), in the fanout and when it merges back.

use std::collections::HashSet;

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

/// A Git-backed vault that only allows reading and keeps `Private/` out of
/// reach, with a committed note in each place.
async fn read_only_git_vault() -> (TempDir, ObsidianMcpServer) {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("Private")).unwrap();
    std::fs::write(dir.path().join("Public.md"), "# Public\n").unwrap();
    std::fs::write(
        dir.path().join("Private/secret.md"),
        "the figure is 123456\n",
    )
    .unwrap();
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    let repo = git2::Repository::init_opts(dir.path(), &opts).unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("Init", "init@example").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    let mut config = VaultConfig::builder("base", dir.path())
        .write_backend(WriteBackend::Git)
        .build()
        .unwrap();
    config.allowed_operations = Some(HashSet::from(["read".to_string()]));
    config.excluded_paths = Some(HashSet::from(["Private".to_string()]));
    let server = ObsidianMcpServer::new().unwrap();
    server.multi_vault().add_vault(config).await.unwrap();
    server.multi_vault().set_active_vault("base").await.unwrap();
    (dir, server)
}

#[tokio::test]
async fn a_fanout_of_a_read_only_vault_cannot_write_or_reach_an_excluded_folder() {
    let (dir, server) = read_only_git_vault().await;
    let begun = call(&server, "fanout", json!({"action": "begin"}))
        .await
        .unwrap();
    let fanout_vault = begun["data"]["fanout_vault"].as_str().unwrap().to_string();

    let write = call(
        &server,
        "write_note",
        json!({"vault": fanout_vault, "path": "New.md", "content": "landed\n"}),
    )
    .await;
    assert!(
        write.is_err(),
        "the fanout wrote to a read-only vault: {write:?}"
    );

    let read = call(
        &server,
        "read_note",
        json!({"vault": fanout_vault, "path": "Private/secret.md"}),
    )
    .await;
    assert!(
        read.is_err(),
        "the fanout read an excluded folder: {read:?}"
    );

    call(&server, "fanout", json!({"action": "abandon"}))
        .await
        .unwrap();
    assert!(!dir.path().join("New.md").exists());
}

#[tokio::test]
async fn a_fanout_merge_into_a_read_only_vault_is_refused() {
    let (dir, server) = read_only_git_vault().await;
    let begun = call(&server, "fanout", json!({"action": "begin"}))
        .await
        .unwrap();
    let worktree = std::path::PathBuf::from(begun["data"]["worktree_path"].as_str().unwrap());

    // A change committed in the fanout's checkout by any route, here Git
    // itself, is held to the base vault's settings when it merges.
    std::fs::write(worktree.join("New.md"), "landed\n").unwrap();
    std::fs::remove_file(worktree.join("Public.md")).unwrap();
    let repo = git2::Repository::open(&worktree).unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.update_all(["*"].iter(), None).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    let sig = git2::Signature::now("Fanout", "fanout@example").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "in the fanout", &tree, &[&head])
        .unwrap();

    let refused = call(&server, "fanout", json!({"action": "commit"}))
        .await
        .unwrap_err();
    assert!(refused.contains("does not allow"), "{refused}");
    assert!(!dir.path().join("New.md").exists());
    assert!(dir.path().join("Public.md").exists());

    call(&server, "fanout", json!({"action": "abandon"}))
        .await
        .unwrap();
}
