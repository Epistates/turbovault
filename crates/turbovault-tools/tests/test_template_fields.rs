//! Templates write every field they're given, take their defaults, check
//! dates, and list notes the way every other tool does.

use std::collections::HashMap;
use std::sync::Arc;

use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::TemplateEngine;
use turbovault_vault::VaultManager;

async fn vault(notes: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().unwrap();
    for (name, content) in notes {
        let path = temp.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config.vaults.push(
        VaultConfig::builder("templates", temp.path())
            .build()
            .unwrap(),
    );
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (temp, manager)
}

fn fields(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[tokio::test]
async fn due_date_and_tags_are_written_as_properties() {
    let (_temp, manager) = vault(&[]).await;
    let engine = TemplateEngine::new(manager);

    let (task, _) = engine
        .compute_from_template(
            "task",
            "tasks/ship.md",
            fields(&[
                ("title", "Ship it"),
                ("priority", "high"),
                ("due_date", "2026-12-31"),
            ]),
        )
        .await
        .unwrap();
    assert!(task.contains("\ndue_date: 2026-12-31\n"), "{task}");

    let (doc, _) = engine
        .compute_from_template(
            "doc",
            "docs/auth.md",
            fields(&[
                ("title", "Auth"),
                ("summary", "How it works"),
                ("tags", "security, guide"),
            ]),
        )
        .await
        .unwrap();
    assert!(doc.contains("\ntags:\n- security\n- guide\n"), "{doc}");

    // A value that isn't one of the field's options is refused.
    let error = engine
        .compute_from_template(
            "doc",
            "docs/bad.md",
            fields(&[
                ("title", "Auth"),
                ("summary", "How"),
                ("tags", "not-an-option"),
            ]),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not-an-option"), "{error}");
}

#[tokio::test]
async fn a_field_left_out_takes_its_default_and_dates_must_be_real() {
    let (_temp, manager) = vault(&[]).await;
    let engine = TemplateEngine::new(manager);

    let (task, _) = engine
        .compute_from_template(
            "task",
            "tasks/default.md",
            fields(&[("title", "No priority")]),
        )
        .await
        .unwrap();
    assert!(task.contains("## Priority: medium"), "{task}");

    let error = engine
        .compute_from_template(
            "research",
            "r.md",
            fields(&[("topic", "T"), ("date_researched", "2026-13-99")]),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("2026-13-99"), "{error}");
}

#[tokio::test]
async fn find_notes_from_template_returns_sorted_vault_relative_paths() {
    let (_temp, manager) = vault(&[
        ("docs/a.md", "---\ntemplate: doc\n---\n# A\n"),
        ("b.md", "---\ntemplate: doc\n---\n# B\n"),
        ("c.md", "---\ntemplate: task\n---\n# C\n"),
    ])
    .await;
    let found = TemplateEngine::new(manager)
        .find_notes_from_template("doc")
        .await
        .unwrap();
    assert_eq!(found, ["b.md", "docs/a.md"]);
}

#[tokio::test]
async fn list_templates_comes_back_in_id_order() {
    let (_temp, manager) = vault(&[]).await;
    let engine = TemplateEngine::new(manager);
    let ids: Vec<String> = engine.list_templates().into_iter().map(|t| t.id).collect();
    assert_eq!(ids, ["doc", "research", "task"]);
    let first = serde_json::to_string(&engine.list_templates()).unwrap();
    for _ in 0..5 {
        let again = serde_json::to_string(
            &TemplateEngine::new(Arc::clone(&engine.manager)).list_templates(),
        )
        .unwrap();
        assert_eq!(again, first);
    }
}
