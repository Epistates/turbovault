//! Unit tests for MetadataTools

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, Precondition, VaultConfig};
use turbovault_tools::MetadataTools;
use turbovault_vault::VaultManager;

async fn setup_test_vault_with_metadata() -> (TempDir, Arc<VaultManager>) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let vault_path = temp_dir.path();

    // Create notes with various metadata
    tokio::fs::write(
        vault_path.join("note1.md"),
        r#"---
title: "First Note"
author: "Alice"
status: "draft"
priority: 5
tags: ["project", "urgent"]
---
# Note 1
Content here"#,
    )
    .await
    .unwrap();

    tokio::fs::write(
        vault_path.join("note2.md"),
        r#"---
title: "Second Note"
author: "Bob"
status: "published"
priority: 3
tags: ["reference"]
---
# Note 2
More content"#,
    )
    .await
    .unwrap();

    tokio::fs::write(
        vault_path.join("note3.md"),
        r#"---
title: "Third Note"
status: "archived"
nested:
  field: "value"
  count: 42
---
# Note 3
Text"#,
    )
    .await
    .unwrap();

    tokio::fs::write(
        vault_path.join("no_metadata.md"),
        "# No Metadata\nJust content",
    )
    .await
    .unwrap();

    let mut config = ConfigProfile::Development.create_config();
    let vault_config = VaultConfig::builder("test", vault_path).build().unwrap();
    config.vaults.push(vault_config);

    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();

    (temp_dir, Arc::new(manager))
}

#[tokio::test]
async fn test_get_metadata_value_string() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.get_metadata_value("note1.md", "title").await;
    assert!(result.is_ok());
    let response = result.unwrap();
    let value = response.get("value").unwrap();
    assert!(value.as_str().unwrap().contains("First Note"));
}

#[tokio::test]
async fn test_get_metadata_value_number() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.get_metadata_value("note1.md", "priority").await;
    assert!(result.is_ok());
    let response = result.unwrap();
    let value = response.get("value").unwrap();
    assert_eq!(value.as_i64().unwrap(), 5);
}

#[tokio::test]
async fn test_get_metadata_value_array() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.get_metadata_value("note1.md", "tags").await;
    assert!(result.is_ok());
    let response = result.unwrap();
    let value = response.get("value").unwrap();
    assert!(value.is_array());
    let tags = value.as_array().unwrap();
    assert!(tags.len() >= 2);
}

#[tokio::test]
async fn test_get_metadata_value_nested() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.get_metadata_value("note3.md", "nested.field").await;
    assert!(result.is_ok());
    let response = result.unwrap();
    let value = response.get("value").unwrap();
    assert_eq!(value.as_str().unwrap(), "value");
}

#[tokio::test]
async fn test_get_metadata_value_nested_number() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.get_metadata_value("note3.md", "nested.count").await;
    assert!(result.is_ok());
    let response = result.unwrap();
    let value = response.get("value").unwrap();
    assert_eq!(value.as_i64().unwrap(), 42);
}

#[tokio::test]
async fn test_get_metadata_value_missing_key() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.get_metadata_value("note1.md", "nonexistent").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_metadata_value_no_metadata() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.get_metadata_value("no_metadata.md", "title").await;
    assert!(result.is_err());
}

/// Regression test for #12: query_metadata must return >0 matches on a vault
/// with matching .md files. Prior to the fix, `Path::ends_with(".md")` used
/// Rust's path-component matching (always false for extensions), causing
/// query_metadata to silently skip every file and return 0 matches.
#[tokio::test]
async fn test_query_metadata_equality() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    // note1.md has status: "draft" — must appear in results
    let result = tools.query_metadata(r#"status: "draft""#).await.unwrap();
    let matched = result.get("matched").unwrap().as_u64().unwrap();
    assert!(
        matched > 0,
        "query_metadata returned 0 matches — .md files may be skipped (see #12)"
    );

    let files = result.get("files").unwrap().as_array().unwrap();
    let paths: Vec<&str> = files
        .iter()
        .filter_map(|f| f.get("path").and_then(|p| p.as_str()))
        .collect();
    assert!(
        paths.iter().any(|p| p.contains("note1")),
        "note1.md (status: draft) not found in results: {:?}",
        paths
    );
}

#[tokio::test]
async fn test_query_metadata_comparison() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.query_metadata("priority > 3").await;
    assert!(result.is_ok());
    // Query executes successfully (matches depend on frontmatter parsing)
    let _response = result.unwrap();
}

#[tokio::test]
async fn test_query_metadata_contains() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.query_metadata(r#"tags: contains("urgent")"#).await;
    assert!(result.is_ok());
    // Query executes successfully (matches depend on frontmatter parsing)
    let _response = result.unwrap();
}

#[tokio::test]
async fn test_query_metadata_no_matches() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.query_metadata(r#"status: "nonexistent""#).await;
    assert!(result.is_ok());
    let response = result.unwrap();
    let matched = response.get("matched").unwrap().as_u64().unwrap();
    assert_eq!(matched, 0);
}

#[tokio::test]
async fn test_query_metadata_invalid_syntax() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.query_metadata("invalid syntax !!!").await;
    // Should handle invalid syntax gracefully (returns error for invalid pattern)
    assert!(result.is_err());
}

#[tokio::test]
async fn test_async_error_nonexistent_file() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    let result = tools.get_metadata_value("nonexistent.md", "title").await;
    assert!(result.is_err());
}

// ==================== update_frontmatter Tests ====================

#[tokio::test]
async fn test_update_frontmatter_merge_into_existing() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    // note1.md has: title, author, status, priority, tags
    let mut new_fm = serde_json::Map::new();
    new_fm.insert("category".to_string(), serde_json::json!("work"));
    new_fm.insert("priority".to_string(), serde_json::json!(10)); // override existing

    let result = tools
        .update_frontmatter(
            "note1.md",
            new_fm,
            true,
            Precondition::for_in_place(None),
            "fm",
        )
        .await;
    assert!(result.is_ok(), "update_frontmatter failed: {:?}", result);

    // Verify merge: new key added, existing key updated, other keys preserved
    let value = tools.get_metadata_value("note1.md", "category").await;
    assert!(value.is_ok(), "category not found: {:?}", value);
    assert_eq!(value.unwrap()["value"], "work");

    let value = tools.get_metadata_value("note1.md", "priority").await;
    assert!(value.is_ok(), "priority not found: {:?}", value);
    assert_eq!(value.unwrap()["value"], 10);

    // Original key preserved
    let value = tools.get_metadata_value("note1.md", "author").await;
    assert!(value.is_ok(), "author not found: {:?}", value);
}

#[tokio::test]
async fn test_update_frontmatter_replace_wipes_existing() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let mut new_fm = serde_json::Map::new();
    new_fm.insert("only_key".to_string(), serde_json::json!("value"));

    let result = tools
        .update_frontmatter(
            "note1.md",
            new_fm,
            false,
            Precondition::for_in_place(None),
            "fm",
        ) // merge=false → replace
        .await;
    assert!(result.is_ok());

    // Original keys should be gone
    let value = tools.get_metadata_value("note1.md", "author").await;
    assert!(value.is_err(), "author should be gone after replace");

    // New key should exist
    let value = tools.get_metadata_value("note1.md", "only_key").await;
    assert!(value.is_ok());
}

#[tokio::test]
async fn test_update_frontmatter_into_no_frontmatter_file() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let mut new_fm = serde_json::Map::new();
    new_fm.insert("title".to_string(), serde_json::json!("Added"));

    let result = tools
        .update_frontmatter(
            "no_metadata.md",
            new_fm,
            true,
            Precondition::for_in_place(None),
            "fm",
        )
        .await;
    assert!(result.is_ok());

    // Should now have frontmatter
    let value = tools.get_metadata_value("no_metadata.md", "title").await;
    assert!(value.is_ok());
    assert_eq!(value.unwrap()["value"], "Added");
}

#[tokio::test]
async fn test_update_frontmatter_deep_merge_nested() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    // note3.md has: nested: { field: "value", count: 42 }
    let mut new_fm = serde_json::Map::new();
    new_fm.insert(
        "nested".to_string(),
        serde_json::json!({"extra": "new", "count": 99}),
    );

    let result = tools
        .update_frontmatter(
            "note3.md",
            new_fm,
            true,
            Precondition::for_in_place(None),
            "fm",
        )
        .await;
    assert!(result.is_ok());

    // Deep merge: "field" preserved, "count" updated, "extra" added
    let value = tools.get_metadata_value("note3.md", "nested.field").await;
    assert!(value.is_ok());
    assert_eq!(value.unwrap()["value"], "value");

    let value = tools.get_metadata_value("note3.md", "nested.count").await;
    assert!(value.is_ok());
    assert_eq!(value.unwrap()["value"], 99);

    let value = tools.get_metadata_value("note3.md", "nested.extra").await;
    assert!(value.is_ok());
    assert_eq!(value.unwrap()["value"], "new");
}

#[tokio::test]
async fn test_update_frontmatter_preserves_body() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());
    let file_tools = turbovault_tools::FileTools::new(manager.clone());

    let mut new_fm = serde_json::Map::new();
    new_fm.insert("new_key".to_string(), serde_json::json!("new_value"));

    tools
        .update_frontmatter(
            "note1.md",
            new_fm,
            true,
            Precondition::for_in_place(None),
            "fm",
        )
        .await
        .unwrap();

    let content = file_tools.read_file("note1.md").await.unwrap();
    assert!(content.contains("# Note 1"), "body heading missing");
    assert!(content.contains("Content here"), "body content missing");
}

// ==================== manage_tags Tests ====================

#[tokio::test]
async fn test_manage_tags_list_frontmatter_and_inline() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    // Write a file with both frontmatter tags and inline tags
    tokio::fs::write(
        temp_dir.path().join("tagged.md"),
        "---\ntags: [\"work\", \"important\"]\n---\n# Tagged\nThis is #urgent and #work related",
    )
    .await
    .unwrap();

    let result = tools
        .manage_tags(
            "tagged.md",
            "list",
            None,
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();

    let fm_tags = resp["frontmatter_tags"].as_array().unwrap();
    assert!(fm_tags.iter().any(|t| t == "work"));
    assert!(fm_tags.iter().any(|t| t == "important"));

    let inline_tags = resp["inline_tags"].as_array().unwrap();
    assert!(inline_tags.iter().any(|t| t == "urgent"));

    // all_tags should deduplicate "work"
    let all_tags = resp["all_tags"].as_array().unwrap();
    let work_count = all_tags.iter().filter(|t| *t == "work").count();
    assert_eq!(
        work_count, 1,
        "work tag should appear only once after dedup"
    );
}

#[tokio::test]
async fn test_manage_tags_list_no_frontmatter() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    tokio::fs::write(
        temp_dir.path().join("inline_only.md"),
        "# Note\nHas #inline and #tags only",
    )
    .await
    .unwrap();

    let result = tools
        .manage_tags(
            "inline_only.md",
            "list",
            None,
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();
    let fm_tags = resp["frontmatter_tags"].as_array().unwrap();
    assert!(fm_tags.is_empty());
    let inline_tags = resp["inline_tags"].as_array().unwrap();
    assert!(!inline_tags.is_empty());
}

/// A `tags` string is the format Obsidian 1.9 stopped reading. Listing
/// reports no frontmatter tags, as Obsidian sees none; adding one keeps the
/// string's tags and writes them all back as a list.
#[tokio::test]
async fn test_manage_tags_pre_1_9_string_tags() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());
    let path = temp_dir.path().join("legacy.md");
    tokio::fs::write(&path, "---\ntags: work, personal\n---\n# Legacy\n")
        .await
        .unwrap();

    let listed = tools
        .manage_tags(
            "legacy.md",
            "list",
            None,
            Precondition::for_in_place(None),
            "tags",
        )
        .await
        .unwrap();
    assert_eq!(listed["frontmatter_tags"], serde_json::json!([]));

    let added = tools
        .manage_tags(
            "legacy.md",
            "add",
            Some(&["urgent".to_string()]),
            Precondition::for_in_place(None),
            "tags",
        )
        .await
        .unwrap();
    assert_eq!(
        added["tags"],
        serde_json::json!(["work", "personal", "urgent"])
    );

    let relisted = tools
        .manage_tags(
            "legacy.md",
            "list",
            None,
            Precondition::for_in_place(None),
            "tags",
        )
        .await
        .unwrap();
    assert_eq!(
        relisted["frontmatter_tags"],
        serde_json::json!(["work", "personal", "urgent"])
    );
}

#[tokio::test]
async fn test_manage_tags_add_to_existing() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    // note1.md has tags: ["project", "urgent"]
    let tags = vec!["newone".to_string()];
    let result = tools
        .manage_tags(
            "note1.md",
            "add",
            Some(&tags),
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();
    let tags_arr = resp["tags"].as_array().unwrap();
    assert!(tags_arr.iter().any(|t| t == "project"));
    assert!(tags_arr.iter().any(|t| t == "urgent"));
    assert!(tags_arr.iter().any(|t| t == "newone"));
}

#[tokio::test]
async fn test_manage_tags_add_deduplicates() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    // note1.md has tags: ["project", "urgent"]
    let tags = vec!["project".to_string()]; // already exists
    let result = tools
        .manage_tags(
            "note1.md",
            "add",
            Some(&tags),
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();
    let tags_arr = resp["tags"].as_array().unwrap();
    let project_count = tags_arr.iter().filter(|t| *t == "project").count();
    assert_eq!(project_count, 1);
}

#[tokio::test]
async fn test_manage_tags_add_strips_hash() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let tags = vec!["#newtag".to_string()];
    let result = tools
        .manage_tags(
            "note1.md",
            "add",
            Some(&tags),
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();
    let tags_arr = resp["tags"].as_array().unwrap();
    // Should be stored without #
    assert!(tags_arr.iter().any(|t| t == "newtag"));
    assert!(!tags_arr.iter().any(|t| t == "#newtag"));
}

#[tokio::test]
async fn test_manage_tags_add_creates_tags_key() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    // note3.md has frontmatter but no tags key
    let tags = vec!["added".to_string()];
    let result = tools
        .manage_tags(
            "note3.md",
            "add",
            Some(&tags),
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();
    let tags_arr = resp["tags"].as_array().unwrap();
    assert!(tags_arr.iter().any(|t| t == "added"));
}

#[tokio::test]
async fn test_manage_tags_remove_existing() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    // note1.md has tags: ["project", "urgent"]
    let tags = vec!["urgent".to_string()];
    let result = tools
        .manage_tags(
            "note1.md",
            "remove",
            Some(&tags),
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();
    let remaining = resp["tags"].as_array().unwrap();
    assert!(remaining.iter().any(|t| t == "project"));
    assert!(!remaining.iter().any(|t| t == "urgent"));
}

#[tokio::test]
async fn test_manage_tags_remove_strips_hash() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let tags = vec!["#urgent".to_string()]; // with hash
    let result = tools
        .manage_tags(
            "note1.md",
            "remove",
            Some(&tags),
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();
    let remaining = resp["tags"].as_array().unwrap();
    assert!(!remaining.iter().any(|t| t == "urgent"));
}

#[tokio::test]
async fn test_manage_tags_remove_nonexistent_tag() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let tags = vec!["nonexistent".to_string()];
    let result = tools
        .manage_tags(
            "note1.md",
            "remove",
            Some(&tags),
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    // All original tags should remain
    let resp = result.unwrap();
    let remaining = resp["tags"].as_array().unwrap();
    assert!(remaining.iter().any(|t| t == "project"));
    assert!(remaining.iter().any(|t| t == "urgent"));
}

#[tokio::test]
async fn test_manage_tags_remove_no_frontmatter() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let tags = vec!["anything".to_string()];
    let result = tools
        .manage_tags(
            "no_metadata.md",
            "remove",
            Some(&tags),
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["status"], "no_frontmatter");
}

#[tokio::test]
async fn test_manage_tags_invalid_operation() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let result = tools
        .manage_tags(
            "note1.md",
            "toggle",
            None,
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_manage_tags_add_without_tags_arg() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let result = tools
        .manage_tags(
            "note1.md",
            "add",
            None,
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_manage_tags_remove_without_tags_arg() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager.clone());

    let result = tools
        .manage_tags(
            "note1.md",
            "remove",
            None,
            Precondition::for_in_place(None),
            "tags",
        )
        .await;
    assert!(result.is_err());
}

// ==================== extract_tags_from_value / parse_query edge cases ====================

#[tokio::test]
async fn test_get_metadata_value_partial_dot_key_missing() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    // note3.md has nested.field but not nested.missing
    let result = tools.get_metadata_value("note3.md", "nested.missing").await;
    assert!(result.is_err());
}

// ── cache-coherence regression tests ────────────────────────────────────────
//
// These tests verify that query_metadata reflects in-process mutations
// (write_file, move_file) without requiring a full re-initialize().
//
// On main the implementation rescans the vault on every call, so both tests
// pass trivially.  On the perf/mtime-validated-metadata-cache branch the cache
// is only populated during initialize() and on explicit cache-insertion after
// mutation.  If write_file() or move_file() forgets to reinsert the updated
// entry the tests below will fail, which is exactly the regression the
// maintainer flagged.

/// After write_file(), query_metadata must return the newly written note
/// without a second initialize() call.
#[tokio::test]
async fn test_query_metadata_visible_after_write_without_reinitialize() {
    use turbovault_core::{Precondition, ServerConfig, VaultConfig};
    use turbovault_vault::VaultManager;

    let temp_dir = TempDir::new().unwrap();
    let vault_path = temp_dir.path();

    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("test", vault_path).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());

    // Initialize on an empty vault so the cache exists but is empty.
    manager.initialize().await.unwrap();

    // Write a note with frontmatter via the manager (simulates an MCP write).
    manager
        .write_file(
            std::path::Path::new("fresh.md"),
            "---\nstatus: \"active\"\n---\n# Fresh note",
            Precondition::Blind,
            "test",
        )
        .await
        .unwrap();

    let tools = MetadataTools::new(manager);

    // Must find the file without calling initialize() again.
    let result = tools.query_metadata(r#"status: "active""#).await.unwrap();

    assert_eq!(
        result["matched"], 1,
        "query_metadata returned 0 matches after write_file — \
         cache was not updated on write (regression: see maintainer feedback)"
    );
}

/// After move_file(), query_metadata must find the note at its new path
/// without a second initialize() call.
#[tokio::test]
async fn test_query_metadata_visible_at_new_path_after_move_without_reinitialize() {
    use turbovault_core::{Precondition, ServerConfig, VaultConfig};
    use turbovault_vault::VaultManager;

    let temp_dir = TempDir::new().unwrap();
    let vault_path = temp_dir.path();

    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("test", vault_path).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());

    // Seed one note and initialize so the cache is warm.
    tokio::fs::write(
        vault_path.join("source.md"),
        "---\nstatus: \"active\"\n---\n# Source",
    )
    .await
    .unwrap();
    manager.initialize().await.unwrap();

    // Move the note to a new path (simulates an MCP move/rename).
    manager
        .move_file(
            std::path::Path::new("source.md"),
            std::path::Path::new("dest.md"),
            Precondition::ExpectExists,
            Precondition::Blind,
            "test",
        )
        .await
        .unwrap();

    let tools = MetadataTools::new(manager);

    // Must still find exactly one match — at the new path — without re-init.
    let result = tools.query_metadata(r#"status: "active""#).await.unwrap();

    assert_eq!(
        result["matched"], 1,
        "query_metadata returned 0 matches after move_file — \
         cache was not updated for the new path (regression: see maintainer feedback)"
    );
}

/// After delete_file(), a previously-matching note must not appear in
/// query_metadata results without requiring a full reinitialize().
#[tokio::test]
async fn test_query_metadata_not_visible_after_delete() {
    use turbovault_core::{Precondition, ServerConfig, VaultConfig};
    use turbovault_vault::VaultManager;

    let temp_dir = TempDir::new().unwrap();
    let vault_path = temp_dir.path();

    tokio::fs::write(
        vault_path.join("victim.md"),
        "---\nstatus: \"delme\"\n---\n# Victim",
    )
    .await
    .unwrap();

    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("test", vault_path).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();

    let tools = MetadataTools::new(manager.clone());

    // Confirm visible before deletion.
    let before = tools.query_metadata(r#"status: "delme""#).await.unwrap();
    assert_eq!(before["matched"], 1, "note must be visible before deletion");

    manager
        .delete_file(
            std::path::Path::new("victim.md"),
            Precondition::ExpectExists,
            "test",
        )
        .await
        .unwrap();

    let after = tools.query_metadata(r#"status: "delme""#).await.unwrap();
    assert_eq!(
        after["matched"], 0,
        "deleted note must not appear in query_metadata results"
    );
}

/// After write_file() overwrites an existing note's frontmatter, query_metadata
/// must reflect the new values and stop matching the old ones — no reinitialize().
#[tokio::test]
async fn test_query_metadata_reflects_overwrite_without_reinitialize() {
    use turbovault_core::{Precondition, ServerConfig, VaultConfig};
    use turbovault_vault::VaultManager;

    let temp_dir = TempDir::new().unwrap();
    let vault_path = temp_dir.path();

    tokio::fs::write(
        vault_path.join("note.md"),
        "---\nstatus: \"draft\"\n---\n# Note",
    )
    .await
    .unwrap();

    let mut config = ServerConfig::new();
    config
        .vaults
        .push(VaultConfig::builder("test", vault_path).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();

    manager
        .write_file(
            std::path::Path::new("note.md"),
            "---\nstatus: \"published\"\n---\n# Note",
            Precondition::Blind,
            "test",
        )
        .await
        .unwrap();

    let tools = MetadataTools::new(manager);

    let draft_results = tools.query_metadata(r#"status: "draft""#).await.unwrap();
    let published_results = tools
        .query_metadata(r#"status: "published""#)
        .await
        .unwrap();

    assert_eq!(
        draft_results["matched"], 0,
        "old frontmatter value must not appear after overwrite"
    );
    assert_eq!(
        published_results["matched"], 1,
        "new frontmatter value must appear after overwrite without reinitialize"
    );
}

#[tokio::test]
async fn test_concurrent_metadata_reads() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;

    let handles: Vec<_> = (0..10)
        .map(|i| {
            let tools = MetadataTools::new(manager.clone());
            tokio::spawn(async move {
                let file = match i % 3 {
                    0 => "note1.md",
                    1 => "note2.md",
                    _ => "note3.md",
                };
                tools.get_metadata_value(file, "title").await
            })
        })
        .collect();

    for handle in handles {
        let result = handle.await.expect("Task panicked");
        assert!(result.is_ok());
    }
}

/// `update_frontmatter` and `manage_tags` act on an existing note, so under
/// any guard, `Blind` included, a note that isn't there is not found.
#[tokio::test]
async fn test_frontmatter_and_tag_edits_of_a_missing_note_are_not_found_under_any_guard() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    for guard in [
        Precondition::Blind,
        Precondition::ExpectExists,
        Precondition::ExpectBlob("0".repeat(40)),
    ] {
        let err = tools
            .update_frontmatter(
                "ghost.md",
                serde_json::Map::new(),
                true,
                guard.clone(),
                "test",
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, turbovault_core::Error::FileNotFound { .. }),
            "update_frontmatter under {guard:?}: {err:?}"
        );

        let tags = ["t".to_string()];
        let err = tools
            .manage_tags("ghost.md", "add", Some(&tags), guard.clone(), "test")
            .await
            .unwrap_err();
        assert!(
            matches!(err, turbovault_core::Error::FileNotFound { .. }),
            "manage_tags under {guard:?}: {err:?}"
        );
    }
}

// ==================== Front matter the reader and the writers agree on ====================

/// A byte order mark comes before the frontmatter. The reader sees the
/// block behind it, so a write has to edit that block rather than add a
/// second one above the mark.
#[tokio::test]
async fn test_update_frontmatter_edits_the_block_behind_a_byte_order_mark() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    tokio::fs::write(
        temp_dir.path().join("bom.md"),
        "\u{feff}---\ntitle: Old\n---\n# Body\n",
    )
    .await
    .unwrap();
    let tools = MetadataTools::new(manager.clone());

    let mut patch = serde_json::Map::new();
    patch.insert("status".to_string(), serde_json::json!("done"));
    tools
        .update_frontmatter("bom.md", patch, true, Precondition::Blind, "test")
        .await
        .unwrap();

    let written = tokio::fs::read_to_string(temp_dir.path().join("bom.md"))
        .await
        .unwrap();
    // One block, edited where it stands, with the mark still first.
    assert_eq!(
        written,
        "\u{feff}---\ntitle: Old\nstatus: done\n---\n# Body\n"
    );
    let frontmatter = manager
        .parse_file(std::path::Path::new("bom.md"))
        .await
        .unwrap()
        .frontmatter
        .unwrap();
    assert_eq!(frontmatter.data["title"], "Old");
    assert_eq!(frontmatter.data["status"], "done");
}

/// TOML front matter is read, not rewritten: adding YAML above it would
/// turn the TOML block into body text.
#[tokio::test]
async fn test_frontmatter_writes_refuse_toml_front_matter() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let original = "+++\ntitle = \"Post\"\ntags = [\"hugo\"]\n+++\n# Body\n";
    tokio::fs::write(temp_dir.path().join("post.md"), original)
        .await
        .unwrap();
    let tools = MetadataTools::new(manager.clone());

    let parsed = manager
        .parse_file(std::path::Path::new("post.md"))
        .await
        .unwrap();
    assert_eq!(parsed.frontmatter.unwrap().data["title"], "Post");

    let mut patch = serde_json::Map::new();
    patch.insert("status".to_string(), serde_json::json!("done"));
    let err = tools
        .update_frontmatter("post.md", patch, true, Precondition::Blind, "test")
        .await
        .unwrap_err();
    assert!(
        matches!(err, turbovault_core::Error::ValidationError { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("TOML"), "{err}");

    let tags = ["t".to_string()];
    for operation in ["add", "remove"] {
        let err = tools
            .manage_tags(
                "post.md",
                operation,
                Some(&tags),
                Precondition::Blind,
                "test",
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("TOML"), "{operation}: {err}");
    }

    let after = tokio::fs::read_to_string(temp_dir.path().join("post.md"))
        .await
        .unwrap();
    assert_eq!(after, original);
}

// ==================== Parallel changes to one note ====================

/// Each call sets its own key. Every call used to merge into the same text
/// and write the whole block, so the last write kept one key of six.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_parallel_frontmatter_updates_of_one_note_all_land() {
    const CALLS: usize = 12;
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    std::fs::write(temp_dir.path().join("n.md"), "---\ntitle: N\n---\nBody\n").unwrap();
    let tools = Arc::new(MetadataTools::new(manager.clone()));

    let handles: Vec<_> = (0..CALLS)
        .map(|i| {
            let tools = Arc::clone(&tools);
            tokio::spawn(async move {
                let mut keys = serde_json::Map::new();
                keys.insert(format!("key{i}"), serde_json::json!(i));
                tools
                    .update_frontmatter(
                        "n.md",
                        keys,
                        true,
                        Precondition::ExpectExists,
                        "update_frontmatter n.md",
                    )
                    .await
            })
        })
        .collect();
    for handle in handles {
        handle.await.unwrap().expect("every update lands");
    }

    let frontmatter = manager
        .parse_file(std::path::Path::new("n.md"))
        .await
        .unwrap()
        .frontmatter
        .unwrap();
    assert_eq!(frontmatter.data["title"], "N");
    for i in 0..CALLS {
        assert_eq!(frontmatter.data[&format!("key{i}")], i, "key{i}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_parallel_tag_adds_to_one_note_all_land() {
    const CALLS: usize = 12;
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    std::fs::write(
        temp_dir.path().join("n.md"),
        "---\ntags: [seed]\n---\nBody\n",
    )
    .unwrap();
    let tools = Arc::new(MetadataTools::new(manager));

    let handles: Vec<_> = (0..CALLS)
        .map(|i| {
            let tools = Arc::clone(&tools);
            tokio::spawn(async move {
                tools
                    .manage_tags(
                        "n.md",
                        "add",
                        Some(&[format!("tag{i}")]),
                        Precondition::ExpectExists,
                        "manage_tags add n.md",
                    )
                    .await
            })
        })
        .collect();
    for handle in handles {
        handle.await.unwrap().expect("every tag add lands");
    }

    let (_, listed) = tools
        .compute_manage_tags("n.md", "list", None)
        .await
        .unwrap();
    let tags: Vec<&str> = listed["frontmatter_tags"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tag| tag.as_str())
        .collect();
    assert_eq!(tags.len(), CALLS + 1, "{tags:?}");
    assert!(tags.contains(&"seed"));
    for i in 0..CALLS {
        assert!(
            tags.contains(&format!("tag{i}").as_str()),
            "tag{i}: {tags:?}"
        );
    }
}

/// A caller that passes the hash from its read is told when the note has
/// changed since, and the note is left as the other writer made it.
#[tokio::test]
async fn test_frontmatter_and_tag_edits_with_a_stale_hash_are_refused() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let path = temp_dir.path().join("n.md");
    std::fs::write(&path, "---\nstatus: draft\n---\nBody\n").unwrap();
    let read_hash = manager
        .hash_bytes(b"---\nstatus: draft\n---\nBody\n")
        .unwrap();
    let since = "---\nstatus: draft\n---\nBody\n\nA paragraph typed in Obsidian.\n";
    std::fs::write(&path, since).unwrap();
    let tools = MetadataTools::new(manager);

    let mut keys = serde_json::Map::new();
    keys.insert("status".into(), serde_json::json!("done"));
    let error = tools
        .update_frontmatter(
            "n.md",
            keys,
            true,
            Precondition::ExpectBlob(read_hash.clone()),
            "update_frontmatter n.md",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, turbovault_core::Error::ConcurrencyError { .. }),
        "got {error:?}"
    );

    let error = tools
        .manage_tags(
            "n.md",
            "add",
            Some(&["work".to_string()]),
            Precondition::ExpectBlob(read_hash),
            "manage_tags add n.md",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, turbovault_core::Error::ConcurrencyError { .. }),
        "got {error:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), since);
}

// ==================== Frontmatter is edited in place ====================

/// A note whose frontmatter holds what a trip through a YAML serializer
/// changes: comments, numbers written a particular way, an empty value, a
/// folded string, lists in two styles.
const WRITTEN_BY_HAND: &str = "\
---
# reviewed quarterly
title: \"Release plan\"   # shown in dashboards
version: 1.10
build: 0042
weight: 007
zip: \"02134\"
phone: +15551234567
color: 0x1F
created: 2026-01-05
big: 12345678901234567890
ratio: 1e3
empty:
summary: >
  line one
  line two
aliases: [Plan, \"Q-Plan\"]
tags:
  - work
status: draft
---
# Body
";

fn patch(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    value.as_object().unwrap().clone()
}

/// Setting `status` used to write every key back through the serializer:
/// the comments went, `1.10` became `1.1`, `1e3` became `1000.0`, `empty:`
/// became `empty: null`, `007` became `'007'`, the phone number lost its
/// `+`, the flow list became a block list and `>` became `|`.
#[tokio::test]
async fn test_update_frontmatter_changes_only_the_keys_it_was_given() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let path = temp_dir.path().join("plan.md");
    std::fs::write(&path, WRITTEN_BY_HAND).unwrap();
    let tools = MetadataTools::new(manager);

    let info = tools
        .update_frontmatter(
            "plan.md",
            patch(serde_json::json!({"status": "done", "owner": "Dana"})),
            true,
            Precondition::ExpectExists,
            "update",
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        WRITTEN_BY_HAND.replace("status: draft\n", "status: done\nowner: Dana\n")
    );
    assert_eq!(info["status"], "updated");
    assert_eq!(info["keys_set"], serde_json::json!(["status", "owner"]));
    assert_eq!(info["keys_removed"], serde_json::json!([]));
}

/// In merge mode a `null` removes its key, as in a JSON Merge Patch. Only
/// that entry goes; a `null` for a key the note lacks changes nothing.
#[tokio::test]
async fn test_update_frontmatter_null_removes_a_key_in_merge_mode() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let path = temp_dir.path().join("plan.md");
    std::fs::write(&path, WRITTEN_BY_HAND).unwrap();
    let tools = MetadataTools::new(manager);

    let info = tools
        .update_frontmatter(
            "plan.md",
            patch(serde_json::json!({"summary": null, "never_there": null})),
            true,
            Precondition::ExpectExists,
            "update",
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        WRITTEN_BY_HAND.replace("summary: >\n  line one\n  line two\n", "")
    );
    assert_eq!(info["keys_set"], serde_json::json!([]));
    assert_eq!(info["keys_removed"], serde_json::json!(["summary"]));
}

/// A `null` inside a nested object removes the nested key and leaves its
/// siblings.
#[tokio::test]
async fn test_update_frontmatter_null_removes_a_nested_key() {
    let (_temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    // note3.md has `nested: {field: "value", count: 42}`.
    tools
        .update_frontmatter(
            "note3.md",
            patch(serde_json::json!({"nested": {"field": null, "added": true}})),
            true,
            Precondition::ExpectExists,
            "update",
        )
        .await
        .unwrap();

    let nested = tools
        .get_metadata_value("note3.md", "nested")
        .await
        .unwrap();
    assert_eq!(
        nested["value"],
        serde_json::json!({"count": 42, "added": true})
    );
}

/// With `merge: false` the frontmatter becomes exactly the keys given. A
/// `null` there is a value, not a removal, and a key that keeps its value
/// keeps its text.
#[tokio::test]
async fn test_update_frontmatter_replace_keeps_the_text_of_unchanged_keys() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let path = temp_dir.path().join("n.md");
    std::fs::write(
        &path,
        "---\ntitle: \"Plan\"  # the working title\nversion: 1.10\nstatus: draft\n---\nBody\n",
    )
    .unwrap();
    let tools = MetadataTools::new(manager);

    let info = tools
        .update_frontmatter(
            "n.md",
            patch(serde_json::json!({"title": "Plan", "status": "done", "reviewed": null})),
            false,
            Precondition::ExpectExists,
            "update",
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "---\ntitle: \"Plan\"  # the working title\nstatus: done\nreviewed: null\n---\nBody\n"
    );
    assert_eq!(info["keys_set"], serde_json::json!(["status", "reviewed"]));
    assert_eq!(info["keys_removed"], serde_json::json!(["version"]));
}

/// An update that asks for what the note already holds is not a write: the
/// file is not touched and the call says nothing changed.
#[tokio::test]
async fn test_update_frontmatter_that_changes_nothing_does_not_write() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let path = temp_dir.path().join("plan.md");
    std::fs::write(&path, WRITTEN_BY_HAND).unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let tools = MetadataTools::new(manager);

    for unchanged in [
        serde_json::json!({}),
        serde_json::json!({"status": "draft"}),
        // `1.10` is the number 1.1.
        serde_json::json!({"version": 1.1, "tags": ["work"]}),
    ] {
        let info = tools
            .update_frontmatter(
                "plan.md",
                patch(unchanged.clone()),
                true,
                Precondition::ExpectExists,
                "update",
            )
            .await
            .unwrap();
        assert_eq!(info["status"], "unchanged", "{unchanged}");
        assert_eq!(info["keys_set"], serde_json::json!([]), "{unchanged}");
    }

    assert_eq!(std::fs::read_to_string(&path).unwrap(), WRITTEN_BY_HAND);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        modified
    );
}

/// A note with Windows line endings keeps them in the lines that change.
#[tokio::test]
async fn test_update_frontmatter_keeps_crlf_line_endings() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let path = temp_dir.path().join("crlf.md");
    std::fs::write(
        &path,
        "---\r\ntitle: Plan\r\nstatus: draft\r\n---\r\nBody\r\n",
    )
    .unwrap();

    MetadataTools::new(manager)
        .update_frontmatter(
            "crlf.md",
            patch(serde_json::json!({"status": "done", "tags": ["a", "b"]})),
            true,
            Precondition::ExpectExists,
            "update",
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "---\r\ntitle: Plan\r\nstatus: done\r\ntags:\r\n- a\r\n- b\r\n---\r\nBody\r\n"
    );
}

/// The reader takes `--- ` (a fence with a trailing space) as a fence. The
/// writer used not to, and put a second block above the first.
#[tokio::test]
async fn test_update_frontmatter_edits_a_block_whose_fences_have_trailing_spaces() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let path = temp_dir.path().join("fence.md");
    std::fs::write(&path, "--- \ntitle: Trailing\ntags: [a]\n--- \nbody\n").unwrap();

    let info = MetadataTools::new(manager)
        .update_frontmatter(
            "fence.md",
            patch(serde_json::json!({"status": "done"})),
            true,
            Precondition::ExpectExists,
            "update",
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "--- \ntitle: Trailing\ntags: [a]\nstatus: done\n--- \nbody\n"
    );
    assert_eq!(info["keys_set"], serde_json::json!(["status"]));
}

/// Removing a tag the note doesn't have used to rewrite the whole block and
/// report `updated`; on a note with no `tags` it also added `tags: []`.
#[tokio::test]
async fn test_manage_tags_that_changes_nothing_does_not_write() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);
    let untagged = "---\ntitle: Note # the working title\nrating: 4.50\n---\nBody\n";
    let tagged = "---\nrating: 4.50\ntags: [work, home]  # sorted by hand\n---\nBody\n";
    std::fs::write(temp_dir.path().join("untagged.md"), untagged).unwrap();
    std::fs::write(temp_dir.path().join("tagged.md"), tagged).unwrap();

    for (note, text, operation, tag, tags_after) in [
        ("untagged.md", untagged, "remove", "nonexistent", vec![]),
        (
            "tagged.md",
            tagged,
            "remove",
            "nonexistent",
            vec!["work", "home"],
        ),
        ("tagged.md", tagged, "add", "work", vec!["work", "home"]),
        ("tagged.md", tagged, "add", "#home", vec!["work", "home"]),
    ] {
        let path = temp_dir.path().join(note);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        let (write, info) = tools
            .compute_manage_tags(note, operation, Some(&[tag.to_string()]))
            .await
            .unwrap();
        assert!(write.is_none(), "{operation} {tag} on {note}: {write:?}");
        assert_eq!(info["status"], "unchanged", "{operation} {tag} on {note}");
        assert_eq!(info["tags"], serde_json::json!(tags_after));

        let info = tools
            .manage_tags(
                note,
                operation,
                Some(&[tag.to_string()]),
                Precondition::ExpectExists,
                "tags",
            )
            .await
            .unwrap();
        assert_eq!(info["status"], "unchanged");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
    }
}

/// A tag change rewrites the `tags` entry and nothing else, and keeps the
/// way the list is written: on one line, or one indented item per line.
#[tokio::test]
async fn test_manage_tags_changes_only_the_tags_entry() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);

    for (name, before, operation, tag, after) in [
        (
            "flow.md",
            "---\n# keep\nrating: 4.50\ntags: [work, home]\nstatus: draft\n---\nBody\n",
            "add",
            "#urgent",
            "---\n# keep\nrating: 4.50\ntags: [work, home, urgent]\nstatus: draft\n---\nBody\n",
        ),
        (
            "block.md",
            "---\nrating: 4.50\ntags:\n  - work\n  - home\nstatus: draft\n---\nBody\n",
            "add",
            "project/alpha",
            "---\nrating: 4.50\ntags:\n  - work\n  - home\n  - project/alpha\nstatus: draft\n---\nBody\n",
        ),
        (
            "remove.md",
            "---\nrating: 4.50\ntags:\n  - work\n  - home\nstatus: draft\n---\nBody\n",
            "remove",
            "work",
            "---\nrating: 4.50\ntags:\n  - home\nstatus: draft\n---\nBody\n",
        ),
        (
            "new.md",
            "---\nrating: 4.50\n---\nBody\n",
            "add",
            "work",
            "---\nrating: 4.50\ntags:\n- work\n---\nBody\n",
        ),
        // The format Obsidian 1.9 stopped reading becomes the list it reads.
        (
            "legacy.md",
            "---\nrating: 4.50\ntags: work, home\n---\nBody\n",
            "add",
            "urgent",
            "---\nrating: 4.50\ntags:\n- work\n- home\n- urgent\n---\nBody\n",
        ),
    ] {
        let path = temp_dir.path().join(name);
        std::fs::write(&path, before).unwrap();
        let info = tools
            .manage_tags(
                name,
                operation,
                Some(&[tag.to_string()]),
                Precondition::ExpectExists,
                "tags",
            )
            .await
            .unwrap();
        assert_eq!(info["status"], "updated", "{name}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after, "{name}");
    }
}

/// Obsidian reads a tag up to the first space and never reads digits alone
/// as a tag. Adding either is refused, and names the tag at fault.
#[tokio::test]
async fn test_manage_tags_refuses_to_add_text_that_cannot_be_a_tag() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let tools = MetadataTools::new(manager);
    let before = std::fs::read_to_string(temp_dir.path().join("note1.md")).unwrap();

    for bad in ["two words", "tab\tbed", "1984", "#2024", "", "#"] {
        let error = tools
            .manage_tags(
                "note1.md",
                "add",
                Some(&["fine".to_string(), bad.to_string()]),
                Precondition::ExpectExists,
                "tags",
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, turbovault_core::Error::ValidationError { .. }),
            "{bad:?}: {error:?}"
        );
        assert!(error.to_string().contains("can't be a tag"), "{error}");
    }
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("note1.md")).unwrap(),
        before
    );

    // A tag that only looks odd is fine, and a tag that can't be one can
    // still be taken out of a list it got into.
    for good in ["y1984", "project/alpha", "in-progress", "日記"] {
        tools
            .manage_tags(
                "note1.md",
                "add",
                Some(&[good.to_string()]),
                Precondition::ExpectExists,
                "tags",
            )
            .await
            .unwrap();
    }
    std::fs::write(
        temp_dir.path().join("odd.md"),
        "---\ntags: [work, \"1984\"]\n---\n",
    )
    .unwrap();
    let info = tools
        .manage_tags(
            "odd.md",
            "remove",
            Some(&["1984".to_string()]),
            Precondition::ExpectExists,
            "tags",
        )
        .await
        .unwrap();
    assert_eq!(info["tags"], serde_json::json!(["work"]));
}

/// In a batch, a tag op that changes nothing is still an op that succeeds:
/// the note goes into the plan as it is, so the batch lands and the note's
/// text is what it was.
#[tokio::test]
async fn test_a_batch_tag_op_that_changes_nothing_succeeds_and_leaves_the_note() {
    use turbovault_tools::{BatchOperation, BatchTools};

    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let text = "---\nrating: 4.50\ntags: [work, home]  # sorted by hand\n---\nBody\n";
    for name in ["added.md", "removed.md"] {
        std::fs::write(temp_dir.path().join(name), text).unwrap();
    }

    let result = BatchTools::new(manager)
        .batch_execute(
            vec![
                BatchOperation::ManageTags {
                    path: "added.md".to_string(),
                    operation: "add".to_string(),
                    tags: vec!["work".to_string()],
                    expected_hash: None,
                },
                BatchOperation::ManageTags {
                    path: "removed.md".to_string(),
                    operation: "remove".to_string(),
                    tags: vec!["nonexistent".to_string()],
                    expected_hash: None,
                },
            ],
            "batch",
        )
        .await
        .unwrap();

    assert!(result.success, "{result:?}");
    for name in ["added.md", "removed.md"] {
        assert_eq!(
            std::fs::read_to_string(temp_dir.path().join(name)).unwrap(),
            text,
            "{name}"
        );
    }
}

/// Frontmatter and tag changes report the note's hash afterwards, whether
/// or not they wrote, so the next change can be held to it without a read.
#[tokio::test]
async fn test_frontmatter_and_tag_changes_return_the_hash_a_read_would_report() {
    let (temp_dir, manager) = setup_test_vault_with_metadata().await;
    let path = temp_dir.path().join("n.md");
    std::fs::write(&path, "---\nstatus: draft\ntags: [work]\n---\nBody\n").unwrap();
    let tools = MetadataTools::new(manager.clone());
    let hash_on_disk = || manager.hash_bytes(&std::fs::read(&path).unwrap()).unwrap();

    let updated = tools
        .update_frontmatter(
            "n.md",
            patch(serde_json::json!({"status": "done"})),
            true,
            Precondition::ExpectExists,
            "update",
        )
        .await
        .unwrap();
    assert_eq!(updated["status"], "updated");
    assert_eq!(updated["hash"], hash_on_disk());

    // Held to the hash the last change returned.
    let tagged = tools
        .manage_tags(
            "n.md",
            "add",
            Some(&["urgent".to_string()]),
            Precondition::ExpectBlob(updated["hash"].as_str().unwrap().to_string()),
            "tags",
        )
        .await
        .unwrap();
    assert_eq!(tagged["status"], "updated");
    assert_eq!(tagged["hash"], hash_on_disk());
    assert_ne!(tagged["hash"], updated["hash"]);

    // A call that changes nothing reports the hash the note has.
    let unchanged = tools
        .update_frontmatter(
            "n.md",
            patch(serde_json::json!({"status": "done"})),
            true,
            Precondition::ExpectExists,
            "update",
        )
        .await
        .unwrap();
    assert_eq!(unchanged["status"], "unchanged");
    assert_eq!(unchanged["hash"], tagged["hash"]);
    let unchanged = tools
        .manage_tags(
            "n.md",
            "remove",
            Some(&["nonexistent".to_string()]),
            Precondition::ExpectExists,
            "tags",
        )
        .await
        .unwrap();
    assert_eq!(unchanged["status"], "unchanged");
    assert_eq!(unchanged["hash"], tagged["hash"]);

    // The compute variants report the hash the note will have once their
    // content is written.
    let (content, info) = tools
        .compute_update_frontmatter(
            "n.md",
            patch(serde_json::json!({"status": "archived"})),
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        info["hash"],
        manager.hash_bytes(content.as_bytes()).unwrap()
    );
}
