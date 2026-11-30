//! `query_metadata` over a real vault: lists, scalar equality, dates, and a
//! pattern with more than one condition.

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::MetadataTools;
use turbovault_vault::VaultManager;

async fn vault(notes: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().unwrap();
    for (name, content) in notes {
        let path = temp.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("query", temp.path()).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (temp, manager)
}

fn paths(result: &serde_json::Value) -> Vec<&str> {
    result["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect()
}

/// `tags: contains("work")` is the tool's own example, and an Obsidian
/// `tags` property is a list.
#[tokio::test]
async fn contains_matches_an_element_of_a_list() {
    let (_temp, manager) = vault(&[
        ("flow.md", "---\ntags: [work, home]\n---\n# Flow\n"),
        ("block.md", "---\ntags:\n  - work\n---\n# Block\n"),
        ("legacy.md", "---\ntags: work, home\n---\n# Legacy\n"),
        ("other.md", "---\ntags: [workshop]\n---\n# Other\n"),
    ])
    .await;
    let result = MetadataTools::new(manager)
        .query_metadata(r#"tags: contains("work")"#)
        .await
        .unwrap();
    assert_eq!(
        paths(&result),
        ["block.md", "flow.md", "legacy.md"],
        "{result}"
    );
}

#[tokio::test]
async fn two_conditions_are_an_error_that_names_the_sql_tool() {
    let (_temp, manager) = vault(&[("a.md", "---\nstatus: draft\npriority: 5\n---\n# A\n")]).await;
    let tools = MetadataTools::new(manager);
    for pattern in [
        r#"status: "draft" and priority > 3"#,
        r#"status: "draft" or status: "done""#,
        "priority > 3 and priority < 8",
        r#"status: "draft" AND priority: "5""#,
    ] {
        let error = tools.query_metadata(pattern).await.unwrap_err();
        assert!(
            error.to_string().contains("query_frontmatter_sql"),
            "{pattern}: {error}"
        );
    }
}

#[tokio::test]
async fn numbers_booleans_and_dates_can_be_matched_and_compared() {
    let (_temp, manager) = vault(&[
        (
            "a.md",
            "---\npriority: 5\npublished: true\ndue: 2026-11-01\n---\n# A\n",
        ),
        (
            "b.md",
            "---\npriority: 2\npublished: false\ndue: 2027-01-15\n---\n# B\n",
        ),
    ])
    .await;
    let tools = MetadataTools::new(manager);
    for (pattern, expected) in [
        ("priority: 5", vec!["a.md"]),
        (r#"priority: "5""#, vec!["a.md"]),
        ("published: true", vec!["a.md"]),
        (r#"published: "false""#, vec!["b.md"]),
        ("due: 2026-11-01", vec!["a.md"]),
        ("due < 2026-12-01", vec!["a.md"]),
        (r#"due > "2026-12-01""#, vec!["b.md"]),
        ("priority > 1", vec!["a.md", "b.md"]),
    ] {
        let result = tools.query_metadata(pattern).await.unwrap();
        assert_eq!(paths(&result), expected, "{pattern}: {result}");
    }
}
