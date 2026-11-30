//! What `delete_note` and `move_note` do about the links to a note when the
//! caller leaves the backlink options out, on both backends.
//!
//! These defaults used to differ by backend: on a plain-folder vault a move
//! left every link to the note broken, and a delete removed a linked note
//! (with `on_backlinks` ignored unless `force: false` was given too). Both
//! backends now protect the links the same way.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::config::{VaultConfig, WriteBackend};

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    let result = server
        .call_tool(name, arguments.clone(), &RequestContext::new())
        .await
        .unwrap_or_else(|error| panic!("{name} {arguments} failed: {error}"));
    assert!(
        !result.is_error(),
        "{name} {arguments}: {:?}",
        result.first_text()
    );
    result.structured_content.unwrap_or(Value::Null)
}

/// The error text of a call that must fail.
async fn call_error(server: &ObsidianMcpServer, name: &str, arguments: Value) -> String {
    match server
        .call_tool(name, arguments.clone(), &RequestContext::new())
        .await
    {
        Ok(result) => {
            assert!(result.is_error(), "{name} {arguments} succeeded");
            result.first_text().unwrap_or_default().to_string()
        }
        Err(error) => error.to_string(),
    }
}

/// A vault on `backend` where `index.md` links to `old.md`.
async fn vault_with_a_linked_note(backend: WriteBackend) -> (TempDir, ObsidianMcpServer) {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("old.md"), "# Old\n").unwrap();
    std::fs::write(dir.path().join("index.md"), "See [[old]].\n").unwrap();
    if backend == WriteBackend::Git {
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(dir.path(), &options).unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let author = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &author, &author, "seed", &tree, &[])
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

fn index(dir: &TempDir) -> String {
    std::fs::read_to_string(dir.path().join("index.md")).unwrap()
}

const BACKENDS: [WriteBackend; 2] = [WriteBackend::Direct, WriteBackend::Git];

#[tokio::test]
#[serial_test::serial]
async fn deleting_a_linked_note_is_refused_by_default() {
    for backend in BACKENDS {
        let (dir, server) = vault_with_a_linked_note(backend).await;
        let error = call_error(
            &server,
            "delete_note",
            json!({"path": "old.md", "confirm_path": "old.md"}),
        )
        .await;
        assert!(error.contains("index.md"), "{backend:?}: {error}");
        assert!(dir.path().join("old.md").exists(), "{backend:?}");
        assert_eq!(index(&dir), "See [[old]].\n", "{backend:?}");
    }
}

/// `on_backlinks` is honored whatever `force` is: on a plain-folder vault it
/// used to be read only when `force: false` was passed as well.
#[tokio::test]
#[serial_test::serial]
async fn on_backlinks_is_honored_without_force() {
    for backend in BACKENDS {
        for force in [None, Some(true), Some(false)] {
            let (dir, server) = vault_with_a_linked_note(backend).await;
            let mut arguments = json!({"path": "old.md", "confirm_path": "old.md",
                                       "on_backlinks": "rewrite-stale-callout"});
            if let Some(force) = force {
                arguments["force"] = json!(force);
            }
            let result = call(&server, "delete_note", arguments).await;
            assert_eq!(
                result["data"]["link_sources_updated"],
                json!(["index.md"]),
                "{backend:?} force={force:?}"
            );
            assert_eq!(
                index(&dir),
                "See ~~[[old]]~~.\n",
                "{backend:?} force={force:?}"
            );
            assert!(!dir.path().join("old.md").exists());
        }
    }
}

#[tokio::test]
#[serial_test::serial]
async fn force_or_on_backlinks_force_leaves_the_links_broken() {
    for backend in BACKENDS {
        for arguments in [
            json!({"path": "old.md", "confirm_path": "old.md", "force": true}),
            json!({"path": "old.md", "confirm_path": "old.md", "on_backlinks": "force"}),
        ] {
            let (dir, server) = vault_with_a_linked_note(backend).await;
            call(&server, "delete_note", arguments.clone()).await;
            assert!(
                !dir.path().join("old.md").exists(),
                "{backend:?} {arguments}"
            );
            assert_eq!(index(&dir), "See [[old]].\n", "{backend:?} {arguments}");
        }
    }
}

#[tokio::test]
#[serial_test::serial]
async fn an_unknown_on_backlinks_is_refused() {
    let (dir, server) = vault_with_a_linked_note(WriteBackend::Direct).await;
    let error = call_error(
        &server,
        "delete_note",
        json!({"path": "old.md", "confirm_path": "old.md", "on_backlinks": "rewrite"}),
    )
    .await;
    assert!(error.contains("rewrite-stale-callout"), "{error}");
    assert!(dir.path().join("old.md").exists());
}

#[tokio::test]
#[serial_test::serial]
async fn a_move_updates_the_links_by_default() {
    for backend in BACKENDS {
        let (dir, server) = vault_with_a_linked_note(backend).await;
        let result = call(
            &server,
            "move_note",
            json!({"from": "old.md", "to": "archive/new.md"}),
        )
        .await;
        assert_eq!(
            result["data"]["link_sources_updated"],
            json!(["index.md"]),
            "{backend:?}"
        );
        assert!(result["warnings"].as_array().is_none_or(|w| w.is_empty()));
        assert_eq!(index(&dir), "See [[new]].\n", "{backend:?}");
        assert!(dir.path().join("archive/new.md").exists());
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_move_asked_not_to_leaves_the_links_and_says_so() {
    for backend in BACKENDS {
        let (dir, server) = vault_with_a_linked_note(backend).await;
        let result = call(
            &server,
            "move_note",
            json!({"from": "old.md", "to": "archive/new.md", "update_backlinks": false}),
        )
        .await;
        assert_eq!(index(&dir), "See [[old]].\n", "{backend:?}");
        assert!(
            result["warnings"][0]
                .as_str()
                .unwrap_or_default()
                .contains("not updated"),
            "{backend:?}: {result}"
        );
    }
}
