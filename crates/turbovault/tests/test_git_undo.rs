//! Undo on a Git-backed vault, through the same tools as on a plain folder:
//! `audit_log` lists the branch's commits, an operation id is a commit id,
//! `rollback_preview` and `diff_notes` show a commit's change, and
//! `rollback_note` undoes it as a new commit, refusing (unless forced) when a
//! later commit changed the same notes.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::{VaultConfig, WriteBackend};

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

async fn git_server(dir: &TempDir) -> ObsidianMcpServer {
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    git2::Repository::init_opts(dir.path(), &opts).unwrap();
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(
            VaultConfig::builder("vault", dir.path())
                .write_backend(WriteBackend::Git)
                .build()
                .unwrap(),
        )
        .await
        .unwrap();
    server
        .multi_vault()
        .set_active_vault("vault")
        .await
        .unwrap();
    server
}

fn read(dir: &TempDir, rel: &str) -> Option<String> {
    std::fs::read_to_string(dir.path().join(rel)).ok()
}

async fn hash(server: &ObsidianMcpServer, path: &str) -> String {
    call(server, "read_note", json!({"path": path})).await["data"]["hash"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn a_commit_is_listed_previewed_and_undone() {
    let dir = TempDir::new().unwrap();
    let server = git_server(&dir).await;
    call(
        &server,
        "write_note",
        json!({"path": "Plan.md", "content": "v1\n"}),
    )
    .await;
    let h = hash(&server, "Plan.md").await;
    call(
        &server,
        "write_note",
        json!({"path": "Plan.md", "content": "v2\n", "expected_hash": h}),
    )
    .await;
    call(
        &server,
        "write_note",
        json!({"path": "Other.md", "content": "x\n"}),
    )
    .await;

    let log = call(&server, "audit_log", json!({"path": "Plan.md"})).await;
    let commits = log["data"].as_array().unwrap();
    assert_eq!(commits.len(), 2, "{log}");
    assert_eq!(
        commits[0]["files"],
        json!([{"path": "Plan.md", "change": "modified"}])
    );
    assert_eq!(
        commits[1]["files"],
        json!([{"path": "Plan.md", "change": "added"}])
    );
    let update = commits[0]["id"].as_str().unwrap().to_string();
    let all = call(&server, "audit_log", json!({"limit": 1})).await;
    assert_eq!(all["meta"]["pagination"]["truncated"], true);

    let diff = call(
        &server,
        "diff_notes",
        json!({"left": "Plan.md", "operation_id": update}),
    )
    .await;
    assert!(
        diff["data"]["unified_diff"]
            .as_str()
            .unwrap()
            .contains("-v1"),
        "{diff}"
    );

    let preview = call(&server, "rollback_preview", json!({"operation_id": update})).await;
    assert_eq!(preview["data"]["files"][0]["action"], "restore");
    assert_eq!(preview["data"]["files"][0]["changed_since"], false);

    let undone = call(&server, "rollback_note", json!({"operation_id": update})).await;
    assert_eq!(read(&dir, "Plan.md").as_deref(), Some("v1\n"));
    let rollback_commit = undone["data"]["commit"].as_str().unwrap().to_string();
    let latest = call(&server, "audit_log", json!({"operation": "ROLLBACK"})).await;
    assert_eq!(latest["data"][0]["id"], rollback_commit);

    // The rollback is a commit too, so it can be rolled back.
    call(
        &server,
        "rollback_note",
        json!({"operation_id": rollback_commit}),
    )
    .await;
    assert_eq!(read(&dir, "Plan.md").as_deref(), Some("v2\n"));
    assert_eq!(
        call(&server, "read_note", json!({"path": "Plan.md"})).await["data"]["content"],
        "v2\n",
        "the note cache follows the rollback"
    );
}

#[tokio::test]
async fn undoing_a_commit_a_later_one_built_on_needs_force() {
    let dir = TempDir::new().unwrap();
    let server = git_server(&dir).await;
    call(
        &server,
        "write_note",
        json!({"path": "Plan.md", "content": "v1\n"}),
    )
    .await;
    let created = call(&server, "audit_log", json!({})).await["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let h = hash(&server, "Plan.md").await;
    call(
        &server,
        "write_note",
        json!({"path": "Plan.md", "content": "v2\n", "expected_hash": h}),
    )
    .await;

    let preview = call(
        &server,
        "rollback_preview",
        json!({"operation_id": created}),
    )
    .await;
    assert_eq!(preview["data"]["files"][0]["changed_since"], true);
    assert_eq!(preview["data"]["files"][0]["action"], "delete");

    let refused = call_raw(&server, "rollback_note", json!({"operation_id": created}))
        .await
        .unwrap_err();
    assert!(refused.contains("force"), "{refused}");
    assert_eq!(read(&dir, "Plan.md").as_deref(), Some("v2\n"));

    call(
        &server,
        "rollback_note",
        json!({"operation_id": created, "force": true}),
    )
    .await;
    assert_eq!(
        read(&dir, "Plan.md"),
        None,
        "undoing the create removed the note"
    );
}

#[tokio::test]
async fn an_unknown_commit_is_not_found() {
    let dir = TempDir::new().unwrap();
    let server = git_server(&dir).await;
    call(
        &server,
        "write_note",
        json!({"path": "Plan.md", "content": "v1\n"}),
    )
    .await;
    let error = call_raw(
        &server,
        "rollback_note",
        json!({"operation_id": "0123456789abcdef0123456789abcdef01234567"}),
    )
    .await
    .unwrap_err();
    assert!(error.contains("audit_log"), "{error}");
}
