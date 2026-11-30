//! Unit tests for FileTools

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, Precondition, VaultConfig};
use turbovault_tools::FileTools;
use turbovault_vault::VaultManager;

async fn setup_test_vault() -> (TempDir, Arc<VaultManager>) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let vault_path = temp_dir.path();

    let mut config = ConfigProfile::Development.create_config();
    let vault_config = VaultConfig::builder("test", vault_path)
        .build()
        .expect("Failed to create vault config");
    config.vaults.push(vault_config);

    let manager = VaultManager::new(config).expect("Failed to create vault manager");
    manager
        .initialize()
        .await
        .expect("Failed to initialize vault");

    (temp_dir, Arc::new(manager))
}

#[tokio::test]
async fn test_read_file_success() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create a test file
    let content = "# Test Note\nHello World";
    tokio::fs::write(temp_dir.path().join("test.md"), content)
        .await
        .expect("Failed to write test file");

    // Read it back
    let result = tools.read_file("test.md").await;
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), content);
}

#[tokio::test]
async fn test_read_file_not_found() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    let result = tools.read_file("nonexistent.md").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_write_file_success() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    let content = "# New Note\nContent here";
    let result = tools.write_file("new.md", content).await;
    assert!(result.is_ok());

    // Verify it was written
    let read_result = tools.read_file("new.md").await;
    assert!(read_result.is_ok());
    assert_eq!(read_result.unwrap(), content);
}

#[tokio::test]
async fn test_write_file_creates_directories() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    let content = "# Nested Note";
    let result = tools.write_file("folder/subfolder/note.md", content).await;
    assert!(result.is_ok());

    // Verify it was created
    let read_result = tools.read_file("folder/subfolder/note.md").await;
    assert!(read_result.is_ok());
}

#[tokio::test]
async fn test_delete_file_success() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create a file
    tokio::fs::write(temp_dir.path().join("delete.md"), "content")
        .await
        .expect("Failed to create file");

    let result = tools
        .delete_file(
            "delete.md",
            Precondition::for_in_place(None),
            "delete delete.md",
        )
        .await;
    assert!(result.is_ok());

    // Verify it was deleted
    let read_result = tools.read_file("delete.md").await;
    assert!(read_result.is_err());
}

#[tokio::test]
async fn test_delete_file_not_found() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    let result = tools
        .delete_file(
            "nonexistent.md",
            Precondition::for_in_place(None),
            "delete nonexistent.md",
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_move_file_success() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create source file
    let content = "# Moving Note";
    tokio::fs::write(temp_dir.path().join("source.md"), content)
        .await
        .expect("Failed to create source file");

    let result = tools
        .move_file(
            "source.md",
            "destination.md",
            Precondition::for_in_place(None),
            Precondition::Blind,
            "move source.md -> destination.md",
        )
        .await;
    assert!(result.is_ok());

    // Verify source is gone
    let source_result = tools.read_file("source.md").await;
    assert!(source_result.is_err());

    // Verify destination exists
    let dest_result = tools.read_file("destination.md").await;
    assert!(dest_result.is_ok());
    assert_eq!(dest_result.unwrap(), content);
}

#[tokio::test]
async fn test_move_file_does_not_rewrite_incoming_wikilinks() {
    let (temp_dir, manager) = setup_test_vault().await;
    tokio::fs::write(temp_dir.path().join("target.md"), "# Target")
        .await
        .unwrap();
    tokio::fs::write(
        temp_dir.path().join("source.md"),
        "Links to [[target]] and must remain explicit.",
    )
    .await
    .unwrap();
    manager.initialize().await.unwrap();

    let tools = FileTools::new(manager);
    tools
        .move_file(
            "target.md",
            "archive/target.md",
            Precondition::for_in_place(None),
            Precondition::Blind,
            "move target.md -> archive/target.md",
        )
        .await
        .unwrap();

    let source = tokio::fs::read_to_string(temp_dir.path().join("source.md"))
        .await
        .unwrap();
    assert!(source.contains("[[target]]"));
    assert!(!source.contains("[[archive/target]]"));
}

#[tokio::test]
async fn test_move_file_with_directory_creation() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create source file
    tokio::fs::write(temp_dir.path().join("source.md"), "content")
        .await
        .expect("Failed to create source file");

    let result = tools
        .move_file(
            "source.md",
            "new/folder/dest.md",
            Precondition::for_in_place(None),
            Precondition::Blind,
            "move source.md -> new/folder/dest.md",
        )
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_copy_file_success() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create source file
    let content = "# Copy Test";
    tokio::fs::write(temp_dir.path().join("original.md"), content)
        .await
        .expect("Failed to create source file");

    let result = tools.copy_file("original.md", "copy.md").await;
    assert!(result.is_ok());

    // Verify both exist
    let original_result = tools.read_file("original.md").await;
    assert!(original_result.is_ok());

    let copy_result = tools.read_file("copy.md").await;
    assert!(copy_result.is_ok());
    assert_eq!(original_result.unwrap(), copy_result.unwrap());
}

#[tokio::test]
async fn test_edit_file_success() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create initial file
    let initial_content = "# Title\nOriginal content\nMore text";
    tokio::fs::write(temp_dir.path().join("edit.md"), initial_content)
        .await
        .expect("Failed to create file");

    // Edit with SEARCH/REPLACE block
    let edits = r#"
<<<<<<< SEARCH
Original content
=======
Updated content
>>>>>>> REPLACE
"#;

    let result = tools
        .edit_file(
            "edit.md",
            edits,
            Precondition::for_in_place(None),
            false,
            "edit",
        )
        .await;
    assert!(result.is_ok());

    // Verify the edit was applied
    let new_content = tools.read_file("edit.md").await.unwrap();
    assert!(new_content.contains("Updated content"));
    assert!(!new_content.contains("Original content"));
}

#[tokio::test]
async fn test_edit_file_dry_run() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create initial file
    let initial_content = "# Title\nOriginal content";
    tokio::fs::write(temp_dir.path().join("dryrun.md"), initial_content)
        .await
        .expect("Failed to create file");

    let edits = r#"
<<<<<<< SEARCH
Original content
=======
Changed content
>>>>>>> REPLACE
"#;

    let result = tools
        .edit_file(
            "dryrun.md",
            edits,
            Precondition::for_in_place(None),
            true,
            "edit",
        )
        .await;
    assert!(result.is_ok());

    // Verify file was NOT changed (dry run)
    let content = tools.read_file("dryrun.md").await.unwrap();
    assert_eq!(content, initial_content);
}

#[tokio::test]
async fn test_edit_file_with_hash_validation() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create initial file
    let initial_content = "# Title\nContent";
    tokio::fs::write(temp_dir.path().join("hash.md"), initial_content)
        .await
        .expect("Failed to create file");

    // Get hash using the vault's compute_hash function
    let expected_hash = turbovault_vault::compute_hash(initial_content);

    let edits = r#"
<<<<<<< SEARCH
Content
=======
New Content
>>>>>>> REPLACE
"#;

    // Should succeed with correct hash
    let result = tools
        .edit_file(
            "hash.md",
            edits,
            Precondition::for_in_place(Some(&expected_hash)),
            false,
            "edit",
        )
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_edit_file_with_wrong_hash() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create initial file
    tokio::fs::write(temp_dir.path().join("wronghash.md"), "Content")
        .await
        .expect("Failed to create file");

    let edits = r#"
<<<<<<< SEARCH
Content
=======
New Content
>>>>>>> REPLACE
"#;

    // Should fail with wrong hash
    let wrong_hash = "0000000000000000000000000000000000000000000000000000000000000000";
    let result = tools
        .edit_file(
            "wronghash.md",
            edits,
            Precondition::for_in_place(Some(wrong_hash)),
            false,
            "edit",
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_path_traversal_prevention_read() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    let result = tools.read_file("../../etc/passwd").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_path_traversal_prevention_write() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    let result = tools.write_file("../../tmp/evil.md", "content").await;
    assert!(result.is_err());
}

// ==================== Path Traversal Tests ====================

#[tokio::test]
async fn test_delete_file_path_traversal_rejected() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);
    let result = tools
        .delete_file(
            "../../etc/passwd",
            Precondition::for_in_place(None),
            "delete traversal",
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_move_file_destination_path_traversal() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);
    tokio::fs::write(temp_dir.path().join("source.md"), "content")
        .await
        .unwrap();
    let result = tools
        .move_file(
            "source.md",
            "../../tmp/evil.md",
            Precondition::for_in_place(None),
            Precondition::Blind,
            "move traversal",
        )
        .await;
    assert!(result.is_err());
    // Source should still exist (move should have been rejected before any IO)
    assert!(temp_dir.path().join("source.md").exists());
}

#[tokio::test]
async fn test_move_file_source_not_found() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);
    let result = tools
        .move_file(
            "nonexistent.md",
            "dest.md",
            Precondition::for_in_place(None),
            Precondition::Blind,
            "move nonexistent.md -> dest.md",
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_copy_file_destination_path_traversal() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);
    tokio::fs::write(temp_dir.path().join("source.md"), "content")
        .await
        .unwrap();
    let result = tools.copy_file("source.md", "../../tmp/evil.md").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_copy_file_source_not_found() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);
    let result = tools.copy_file("nonexistent.md", "dest.md").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_copy_file_creates_nested_dirs() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);
    tokio::fs::write(temp_dir.path().join("source.md"), "content")
        .await
        .unwrap();
    let result = tools
        .copy_file("source.md", "deep/nested/dir/copy.md")
        .await;
    assert!(result.is_ok());
    let read = tools.read_file("deep/nested/dir/copy.md").await;
    assert!(read.is_ok());
    assert_eq!(read.unwrap(), "content");
}

/// #88: `copy_file` used `tokio::fs::copy` and skipped the manager. It now
/// refuses to clobber, like `move_note`'s default destination guard.
#[tokio::test]
async fn test_copy_file_refuses_to_overwrite() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);
    tokio::fs::write(temp_dir.path().join("source.md"), "new")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("dest.md"), "keep me")
        .await
        .unwrap();

    assert!(tools.copy_file("source.md", "dest.md").await.is_err());
    assert_eq!(tools.read_file("dest.md").await.unwrap(), "keep me");
}

/// The copy is a write like any other, so the link graph learns about it
/// without waiting for a freshness pass.
#[tokio::test]
async fn test_copy_file_indexes_the_copy() {
    let (temp_dir, manager) = setup_test_vault().await;
    tokio::fs::write(temp_dir.path().join("target.md"), "# Target")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("source.md"), "see [[target]]")
        .await
        .unwrap();
    manager.initialize().await.unwrap();
    let tools = FileTools::new(manager.clone());

    tools.copy_file("source.md", "copy.md").await.unwrap();

    let graph = manager.link_graph_flushed().await;
    let backlinks = graph
        .read()
        .await
        .backlinks(&temp_dir.path().join("target.md"))
        .unwrap();
    assert!(
        backlinks
            .iter()
            .any(|(p, _)| p == &temp_dir.path().join("copy.md")),
        "{backlinks:?}"
    );
}

// ==================== get_notes_info Tests ====================

#[tokio::test]
async fn test_get_notes_info_all_exist() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    tokio::fs::write(temp_dir.path().join("a.md"), "---\ntitle: A\n---\n# A")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("b.md"), "# B no frontmatter")
        .await
        .unwrap();

    let paths = vec!["a.md".to_string(), "b.md".to_string()];
    let results = tools.get_notes_info(&paths).await.unwrap();
    assert_eq!(results.len(), 2);

    assert!(results[0].exists);
    assert!(results[0].size_bytes.unwrap() > 0);
    assert!(results[0].modified_at.is_some());
    assert_eq!(results[0].has_frontmatter, Some(true));

    assert!(results[1].exists);
    assert_eq!(results[1].has_frontmatter, Some(false));
}

#[tokio::test]
async fn test_get_notes_info_mixed_exist_and_missing() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    tokio::fs::write(temp_dir.path().join("exists.md"), "content")
        .await
        .unwrap();

    let paths = vec!["exists.md".to_string(), "missing.md".to_string()];
    let results = tools.get_notes_info(&paths).await.unwrap();

    assert!(results[0].exists);
    assert!(!results[1].exists);
    assert!(results[1].size_bytes.is_none());
    assert!(results[1].modified_at.is_none());
    assert!(results[1].has_frontmatter.is_none());
}

#[tokio::test]
async fn test_get_notes_info_path_traversal_returns_not_found() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    let paths = vec!["../../etc/passwd".to_string()];
    let results = tools.get_notes_info(&paths).await.unwrap();
    assert_eq!(results.len(), 1);
    assert!(!results[0].exists);
}

#[tokio::test]
async fn test_get_notes_info_empty_input() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    let results = tools.get_notes_info(&[]).await.unwrap();
    assert!(results.is_empty());
}

#[tokio::test]
async fn test_get_notes_info_tiny_file_no_frontmatter() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // 2-byte file, too small for frontmatter marker
    tokio::fs::write(temp_dir.path().join("tiny.md"), "ab")
        .await
        .unwrap();

    let paths = vec!["tiny.md".to_string()];
    let results = tools.get_notes_info(&paths).await.unwrap();
    assert!(results[0].exists);
    assert_eq!(results[0].has_frontmatter, Some(false));
    assert_eq!(results[0].size_bytes, Some(2));
}

#[tokio::test]
async fn test_get_notes_info_crlf_frontmatter() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    tokio::fs::write(
        temp_dir.path().join("crlf.md"),
        "---\r\ntitle: Test\r\n---\r\n# Body",
    )
    .await
    .unwrap();

    let paths = vec!["crlf.md".to_string()];
    let results = tools.get_notes_info(&paths).await.unwrap();
    assert_eq!(results[0].has_frontmatter, Some(true));
}

// ==================== write_file_with_mode Tests ====================

#[tokio::test]
async fn test_write_mode_append_empty_file() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Create empty file first
    tools.write_file("empty.md", "").await.unwrap();
    tools
        .write_file_with_mode(
            "empty.md",
            "appended content",
            turbovault_tools::WriteMode::Append,
            Precondition::for_replace(None, true),
            "write",
        )
        .await
        .unwrap();

    let result = tools.read_file("empty.md").await.unwrap();
    assert_eq!(result, "appended content");
}

#[tokio::test]
async fn test_write_mode_append_nonempty_file() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    tools.write_file("existing.md", "line1").await.unwrap();
    tools
        .write_file_with_mode(
            "existing.md",
            "line2",
            turbovault_tools::WriteMode::Append,
            Precondition::for_replace(None, true),
            "write",
        )
        .await
        .unwrap();

    let result = tools.read_file("existing.md").await.unwrap();
    assert_eq!(result, "line1\nline2");
}

#[tokio::test]
async fn test_write_mode_prepend_with_frontmatter() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    tools
        .write_file("fm.md", "---\ntitle: Test\n---\n# Body\nContent")
        .await
        .unwrap();
    tools
        .write_file_with_mode(
            "fm.md",
            "INSERTED",
            turbovault_tools::WriteMode::Prepend,
            Precondition::for_replace(None, true),
            "write",
        )
        .await
        .unwrap();

    let result = tools.read_file("fm.md").await.unwrap();
    // Frontmatter should come first, then INSERTED, then body
    assert!(result.starts_with("---\n"));
    let fm_end = result.find("---\n").unwrap(); // opening
    let second_dashes = result[fm_end + 4..].find("---\n").unwrap() + fm_end + 4;
    let after_fm = &result[second_dashes + 4..];
    assert!(after_fm.starts_with("INSERTED"));
    assert!(after_fm.contains("# Body"));
}

#[tokio::test]
async fn test_write_mode_prepend_without_frontmatter() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    tools
        .write_file("nofm.md", "# Body\nContent")
        .await
        .unwrap();
    tools
        .write_file_with_mode(
            "nofm.md",
            "INSERTED",
            turbovault_tools::WriteMode::Prepend,
            Precondition::for_replace(None, true),
            "write",
        )
        .await
        .unwrap();

    let result = tools.read_file("nofm.md").await.unwrap();
    assert!(result.starts_with("INSERTED\n"));
    assert!(result.contains("# Body"));
}

#[tokio::test]
async fn test_write_mode_prepend_empty_file() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    tools.write_file("empty.md", "").await.unwrap();
    tools
        .write_file_with_mode(
            "empty.md",
            "new content",
            turbovault_tools::WriteMode::Prepend,
            Precondition::for_replace(None, true),
            "write",
        )
        .await
        .unwrap();

    let result = tools.read_file("empty.md").await.unwrap();
    assert_eq!(result, "new content");
}

#[tokio::test]
async fn test_write_mode_prepend_malformed_frontmatter() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    // Opens with --- but never closes
    tools
        .write_file("malformed.md", "---\ntitle: Test\nno closing\n# Body")
        .await
        .unwrap();
    tools
        .write_file_with_mode(
            "malformed.md",
            "INSERTED",
            turbovault_tools::WriteMode::Prepend,
            Precondition::for_replace(None, true),
            "write",
        )
        .await
        .unwrap();

    let result = tools.read_file("malformed.md").await.unwrap();
    // Should prepend before everything since frontmatter is malformed
    assert!(result.starts_with("INSERTED\n"));
}

#[tokio::test]
async fn test_concurrent_writes() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager.clone());

    // Spawn multiple concurrent writes
    let handles: Vec<_> = (0..10)
        .map(|i| {
            let tools_clone = FileTools::new(manager.clone());
            tokio::spawn(async move {
                let path = format!("concurrent_{}.md", i);
                let content = format!("Content {}", i);
                tools_clone.write_file(&path, &content).await
            })
        })
        .collect();

    // Wait for all writes
    for handle in handles {
        let result = handle.await.expect("Task panicked");
        assert!(result.is_ok());
    }

    // Verify all files exist
    for i in 0..10 {
        let path = format!("concurrent_{}.md", i);
        let result = tools.read_file(&path).await;
        assert!(result.is_ok());
    }
}

/// Appending and prepending are in-place, so their default guard is
/// `ExpectExists`; on a note that isn't there that is a not-found, the same
/// answer every in-place write gives.
#[tokio::test]
async fn test_append_and_prepend_to_a_missing_note_are_not_found() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    for mode in [
        turbovault_tools::WriteMode::Append,
        turbovault_tools::WriteMode::Prepend,
    ] {
        let err = tools
            .write_file_with_mode("ghost.md", "text", mode, Precondition::ExpectExists, "test")
            .await
            .unwrap_err();

        assert!(
            matches!(err, turbovault_core::Error::FileNotFound { .. }),
            "got {err:?}"
        );
        assert!(!temp_dir.path().join("ghost.md").exists());
    }
}

/// Prepending goes after the front matter the reader sees: behind a byte
/// order mark, and after a TOML block as well as a YAML one.
#[tokio::test]
async fn test_write_mode_prepend_goes_after_any_front_matter() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);

    for (name, existing, expected) in [
        (
            "bom-fm.md",
            "\u{feff}---\ntitle: T\n---\n# Body\n",
            "\u{feff}---\ntitle: T\n---\nNEW\n# Body\n",
        ),
        (
            "toml.md",
            "+++\ntitle = \"T\"\n+++\n# Body\n",
            "+++\ntitle = \"T\"\n+++\nNEW\n# Body\n",
        ),
        // Without a block the mark would end up mid-file, so it goes.
        ("bom.md", "\u{feff}# Body\n", "NEW\n# Body\n"),
        // Rules further down are not front matter.
        (
            "rules.md",
            "# Body\n\n---\nkey: value\n---\n",
            "NEW\n# Body\n\n---\nkey: value\n---\n",
        ),
    ] {
        tokio::fs::write(temp_dir.path().join(name), existing)
            .await
            .unwrap();
        tools
            .write_file_with_mode(
                name,
                "NEW",
                turbovault_tools::WriteMode::Prepend,
                Precondition::for_replace(None, true),
                "write",
            )
            .await
            .unwrap();
        assert_eq!(tools.read_file(name).await.unwrap(), expected, "{name}");
    }
}

/// A vault like [`setup_test_vault`], with `max_file_size` set.
async fn setup_test_vault_with_max_file_size(limit: u64) -> (TempDir, Arc<VaultManager>) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let mut config = ConfigProfile::Development.create_config();
    config.max_file_size = limit;
    config.vaults.push(
        VaultConfig::builder("test", temp_dir.path())
            .build()
            .expect("Failed to create vault config"),
    );
    let manager = VaultManager::new(config).expect("Failed to create vault manager");
    manager
        .initialize()
        .await
        .expect("Failed to initialize vault");
    (temp_dir, Arc::new(manager))
}

/// A note saved as Windows-1252 by another editor (`é` is the single byte
/// 0xE9) can't be read as text. Adding to it used to treat the failed read as
/// an empty note and write the new text alone over it.
#[tokio::test]
async fn test_append_and_prepend_to_a_non_utf8_note_fail_and_leave_it_alone() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager);
    let original: &[u8] = b"# Caf\xe9 notes\n\nThree years of meeting notes.\n";
    let path = temp_dir.path().join("cafe.md");
    std::fs::write(&path, original).unwrap();

    for mode in [
        turbovault_tools::WriteMode::Append,
        turbovault_tools::WriteMode::Prepend,
    ] {
        for precondition in [Precondition::ExpectExists, Precondition::Blind] {
            let result = tools
                .write_file_with_mode("cafe.md", "- one more line", mode, precondition, "write")
                .await;
            assert!(result.is_err(), "{mode:?} reported {result:?}");
            assert_eq!(std::fs::read(&path).unwrap(), original, "{mode:?}");
        }
    }
}

/// The same for a note that grew past `max_file_size`: the read is refused,
/// and the refusal is the answer, not an empty note.
#[tokio::test]
async fn test_append_to_a_note_over_the_size_limit_fails_and_leaves_it_alone() {
    let (temp_dir, manager) = setup_test_vault_with_max_file_size(1024).await;
    let tools = FileTools::new(manager);
    let original = format!("# Log\n\n{}\n", "entry\n".repeat(400));
    assert!(original.len() > 1024);
    let path = temp_dir.path().join("log.md");
    std::fs::write(&path, &original).unwrap();

    let error = tools
        .write_file_with_mode(
            "log.md",
            "- newest entry",
            turbovault_tools::WriteMode::Append,
            Precondition::ExpectExists,
            "write",
        )
        .await
        .unwrap_err();

    assert!(
        matches!(error, turbovault_core::Error::FileTooLarge { .. }),
        "got {error:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

/// An agent that issues several `write_note` appends to one note in one turn
/// used to get `written` for each and find one entry in the note: every call
/// built on the same text, and each write replaced the one before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_parallel_appends_to_one_note_all_land() {
    const CALLS: usize = 12;
    for precondition in [Precondition::ExpectExists, Precondition::Blind] {
        let (temp_dir, manager) = setup_test_vault().await;
        std::fs::write(temp_dir.path().join("log.md"), "# Log\n").unwrap();
        let tools = FileTools::new(manager);

        let handles: Vec<_> = (0..CALLS)
            .map(|i| {
                let tools = tools.clone();
                let precondition = precondition.clone();
                tokio::spawn(async move {
                    tools
                        .write_file_with_mode(
                            "log.md",
                            &format!("- entry {i}"),
                            turbovault_tools::WriteMode::Append,
                            precondition,
                            "write_note log.md",
                        )
                        .await
                })
            })
            .collect();
        for handle in handles {
            handle.await.unwrap().expect("every append lands");
        }

        let after = std::fs::read_to_string(temp_dir.path().join("log.md")).unwrap();
        assert!(after.starts_with("# Log\n"), "{after:?}");
        for i in 0..CALLS {
            assert_eq!(
                after.matches(&format!("- entry {i}\n")).count()
                    + usize::from(after.ends_with(&format!("- entry {i}"))),
                1,
                "entry {i} under {precondition:?}: {after:?}"
            );
        }
    }
}

/// A caller that passes the hash from its read asked for the note as it was
/// then. An append on a note that has moved on is refused, not retried.
#[tokio::test]
async fn test_append_with_a_stale_hash_is_refused() {
    let (temp_dir, manager) = setup_test_vault().await;
    let path = temp_dir.path().join("log.md");
    std::fs::write(&path, "# Log\n").unwrap();
    let read_hash = manager.hash_bytes(b"# Log\n").unwrap();
    std::fs::write(&path, "# Log\n- written since\n").unwrap();

    let error = FileTools::new(manager)
        .write_file_with_mode(
            "log.md",
            "- entry",
            turbovault_tools::WriteMode::Append,
            Precondition::ExpectBlob(read_hash),
            "write_note log.md",
        )
        .await
        .unwrap_err();

    assert!(
        matches!(error, turbovault_core::Error::ConcurrencyError { .. }),
        "got {error:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Log\n- written since\n"
    );
}

/// A write says what version of the note it left, so the next change can be
/// held to it without reading the note again.
#[tokio::test]
async fn test_write_note_returns_the_hash_a_read_would_report() {
    use turbovault_tools::WriteMode;

    let (temp_dir, manager) = setup_test_vault().await;
    let tools = FileTools::new(manager.clone());
    let path = temp_dir.path().join("n.md");

    for (mode, content, precondition) in [
        (
            WriteMode::Overwrite,
            "---\ntitle: N\n---\nBody\n",
            Precondition::ExpectAbsent,
        ),
        (WriteMode::Append, "- appended", Precondition::ExpectExists),
        (
            WriteMode::Prepend,
            "> prepended",
            Precondition::ExpectExists,
        ),
        (WriteMode::Overwrite, "Replaced\n", Precondition::Blind),
    ] {
        let written = tools
            .write_note("n.md", content, mode, precondition, "write")
            .await
            .unwrap();
        let on_disk = std::fs::read(&path).unwrap();
        assert_eq!(
            written.hash,
            manager.hash_bytes(&on_disk).unwrap(),
            "{mode:?}"
        );
        assert_eq!(written.hash, tools.note_hash("n.md").await.unwrap());

        // The hash is good for the next write, and only for the next one.
        tools
            .write_note(
                "n.md",
                "\n",
                WriteMode::Append,
                Precondition::ExpectBlob(written.hash.clone()),
                "write",
            )
            .await
            .unwrap();
        let stale = tools
            .write_note(
                "n.md",
                "\n",
                WriteMode::Append,
                Precondition::ExpectBlob(written.hash),
                "write",
            )
            .await;
        assert!(
            matches!(stale, Err(turbovault_core::Error::ConcurrencyError { .. })),
            "{stale:?}"
        );
    }
}
