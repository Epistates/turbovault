//! An immutable folder holds against every operation `batch_execute` can
//! run, on both backends: each one that would change, move or delete a file
//! there is refused, and the batch writes nothing. Adding a file there is
//! allowed.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::{VaultConfig, WriteBackend};

const SOURCE: &str = "---\ntags: [paper]\n---\n# The source\n\nAs captured. See [[page]].\n";

async fn vault(backend: WriteBackend) -> (TempDir, ObsidianMcpServer) {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("raw")).unwrap();
    std::fs::create_dir_all(dir.path().join("wiki")).unwrap();
    std::fs::write(dir.path().join("raw/source.md"), SOURCE).unwrap();
    std::fs::write(dir.path().join("wiki/page.md"), "# Page\n").unwrap();
    std::fs::write(dir.path().join(".turbovault.yaml"), "immutable: raw\n").unwrap();
    if backend == WriteBackend::Git {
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
    }
    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(
            VaultConfig::builder("vault", dir.path())
                .write_backend(backend)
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
    (dir, server)
}

async fn batch(server: &ObsidianMcpServer, operation: Value) -> Value {
    let result = server
        .call_tool(
            "batch_execute",
            json!({"operations": [operation]}),
            &RequestContext::new(),
        )
        .await
        .unwrap();
    result.structured_content.unwrap_or(Value::Null)
}

/// Every batch operation that would change, move or delete
/// `raw/source.md`, or put another note in its place.
fn operations_on_the_source() -> Vec<(&'static str, Value)> {
    vec![
        (
            "WriteNote",
            json!({"type": "WriteNote", "path": "raw/source.md", "content": "rewritten", "expected_hash": "blind"}),
        ),
        (
            "EditNote",
            json!({"type": "EditNote", "path": "raw/source.md",
                   "edits": "<<<<<<< SEARCH\nAs captured.\n=======\nAs improved.\n>>>>>>> REPLACE"}),
        ),
        (
            "DeleteNote",
            json!({"type": "DeleteNote", "path": "raw/source.md", "on_backlinks": "force"}),
        ),
        (
            "MoveNote out",
            json!({"type": "MoveNote", "from": "raw/source.md", "to": "wiki/source.md"}),
        ),
        (
            "MoveNote within",
            json!({"type": "MoveNote", "from": "raw/source.md", "to": "raw/renamed.md"}),
        ),
        (
            "MoveNote over",
            json!({"type": "MoveNote", "from": "wiki/page.md", "to": "raw/source.md",
                   "dest_expected_hash": "blind", "update_backlinks": false}),
        ),
        (
            "UpdateFrontmatter",
            json!({"type": "UpdateFrontmatter", "path": "raw/source.md",
                   "frontmatter": {"status": "read"}, "merge": true}),
        ),
        (
            "ManageTags",
            json!({"type": "ManageTags", "path": "raw/source.md", "operation": "add", "tags": ["read"]}),
        ),
        (
            "UpdateLinks",
            json!({"type": "UpdateLinks", "file": "raw/source.md", "old_target": "page", "new_target": "other"}),
        ),
        (
            "CreateFromTemplate over",
            json!({"type": "CreateFromTemplate", "template_id": "doc", "path": "raw/source.md",
                   "fields": {"title": "Over it", "summary": "A page over a source"}, "force": true}),
        ),
    ]
}

async fn every_operation_on_an_immutable_file_is_refused(backend: WriteBackend) {
    let (dir, server) = vault(backend).await;
    for (name, operation) in operations_on_the_source() {
        let result = batch(&server, operation).await;
        assert_eq!(
            result["data"]["success"], false,
            "{backend:?} {name}: {result}"
        );
        // Refused by the vault's rules, not for some other reason.
        assert!(
            result["data"]["errors"][0]
                .as_str()
                .is_some_and(|error| error.contains("immutable")),
            "{backend:?} {name}: {result}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("raw/source.md")).unwrap(),
            SOURCE,
            "{backend:?} {name}"
        );
        assert!(
            dir.path().join("wiki/page.md").exists(),
            "{backend:?} {name}"
        );
        assert!(
            !dir.path().join("wiki/source.md").exists(),
            "{backend:?} {name}"
        );
        assert!(
            !dir.path().join("raw/renamed.md").exists(),
            "{backend:?} {name}"
        );
    }

    // Adding a file under the folder is allowed.
    let added = batch(
        &server,
        json!({"type": "CreateNote", "path": "raw/second.md", "content": "# Another source\n"}),
    )
    .await;
    assert_eq!(added["data"]["success"], true, "{backend:?}: {added}");
    assert!(dir.path().join("raw/second.md").exists());
}

#[tokio::test]
async fn on_a_plain_folder_vault() {
    every_operation_on_an_immutable_file_is_refused(WriteBackend::Direct).await;
}

#[tokio::test]
async fn on_a_git_backed_vault() {
    every_operation_on_an_immutable_file_is_refused(WriteBackend::Git).await;
}
