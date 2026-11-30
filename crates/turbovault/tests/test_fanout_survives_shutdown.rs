//! An orderly shutdown (the client closing stdin, which ends every desktop
//! conversation, or SIGTERM) keeps the open fanouts' work: their branches and
//! worktrees stay on disk for `list_orphan_fanouts` in the next session.

use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::{VaultConfig, VaultGitConfig, WriteBackend};

async fn call(
    server: &ObsidianMcpServer,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let result = server
        .call_tool(name, arguments, &RequestContext::new())
        .await
        .unwrap_or_else(|error| panic!("tool {name:?} failed: {error}"));
    assert!(
        !result.is_error(),
        "tool {name:?} returned an error: {:?}",
        result.first_text()
    );
    result.structured_content.unwrap_or_default()
}

#[tokio::test]
#[serial_test::serial]
async fn work_in_an_open_fanout_survives_the_client_disconnecting() {
    let tmp = TempDir::new().unwrap();
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    let repo = git2::Repository::init_opts(tmp.path(), &opts).unwrap();
    {
        let tree = repo
            .find_tree(repo.index().unwrap().write_tree().unwrap())
            .unwrap();
        let sig = git2::Signature::now("Human", "human@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
    }
    let vault = VaultConfig::builder("base", tmp.path())
        .write_backend(WriteBackend::Git)
        .git(VaultGitConfig::default())
        .build()
        .unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    server.multi_vault().add_vault(vault).await.unwrap();
    server.multi_vault().set_active_vault("base").await.unwrap();

    let begun = call(&server, "fanout", serde_json::json!({ "action": "begin" })).await;
    let fanout_vault = begun["data"]["fanout_vault"].as_str().unwrap().to_string();
    let fanout_id = begun["data"]["fanout_id"].as_str().unwrap().to_string();
    let worktree = std::path::PathBuf::from(begun["data"]["worktree_path"].as_str().unwrap());
    for n in 0..5 {
        call(
            &server,
            "write_note",
            serde_json::json!({
                "path": format!("research/{n}.md"),
                "content": format!("finding {n}"),
                "vault": fanout_vault,
            }),
        )
        .await;
    }
    let wip_ref = format!("refs/heads/wip/{fanout_id}");
    let wip_tip = repo.refname_to_id(&wip_ref).unwrap();

    server.shutdown().await;

    assert_eq!(repo.refname_to_id(&wip_ref).ok(), Some(wip_tip));
    assert!(worktree.join("research/4.md").exists());
    let names: Vec<String> = server
        .multi_vault()
        .list_vaults()
        .await
        .unwrap()
        .into_iter()
        .map(|vault| vault.name)
        .collect();
    assert_eq!(names, ["base"], "the fanout's vault is unregistered");

    // The next session finds it.
    let orphans = call(&server, "list_orphan_fanouts", serde_json::json!({})).await;
    assert_eq!(orphans["data"]["count"], 1, "{orphans}");
    assert_eq!(
        orphans["data"]["orphans"][0]["wip_branch"],
        format!("wip/{fanout_id}")
    );
    std::fs::remove_dir_all(&worktree).ok();
}
