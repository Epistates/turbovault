//! What search can find, through the real vault manager. Search indexes a
//! note's plain text, so a word the rendering drops, glues to its neighbour
//! or repeats is a note that search misses or ranks wrongly.

use std::sync::Arc;

use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::SearchEngine;
use turbovault_vault::VaultManager;

async fn vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let dir = TempDir::new().unwrap();
    for (path, content) in files {
        let full = dir.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config.vaults = vec![VaultConfig::builder("v", dir.path()).build().unwrap()];
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (dir, manager)
}

/// The paths of the notes a search for `query` finds.
async fn hits(manager: &Arc<VaultManager>, query: &str) -> Vec<String> {
    let engine = SearchEngine::new(manager.clone()).await.unwrap();
    engine
        .search(query)
        .await
        .unwrap()
        .into_iter()
        .map(|hit| hit.path)
        .collect()
}

/// An outline is how many notes are written. An item with a sub-list used
/// to be indexed as its text run straight into the sub-list's, `Buy
/// milkfrom the store`, so a phrase that ended the item was not found.
#[tokio::test]
async fn search_finds_a_phrase_that_ends_a_list_item_with_a_sub_list() {
    let (_dir, manager) = vault(&[
        ("Groceries.md", "- Buy milk\n  - from the store\n"),
        ("Control.md", "- Buy bread\n- from the bakery\n"),
    ])
    .await;
    assert_eq!(hits(&manager, "\"buy bread\"").await, ["Control.md"]);
    assert_eq!(hits(&manager, "\"buy milk\"").await, ["Groceries.md"]);
}

/// The preview an agent is shown is the note's first line. It used to be
/// `Buy milkfrom the store`: the item and its sub-item run together.
#[tokio::test]
async fn a_search_preview_shows_a_list_item_as_written() {
    let (_dir, manager) = vault(&[("Groceries.md", "- Buy milk\n  - from the store\n")]).await;
    let engine = SearchEngine::new(manager.clone()).await.unwrap();
    let hit = engine.search("store").await.unwrap().remove(0);
    assert_eq!(hit.preview, "Buy milk");
}

/// Text in a block-level HTML element is text of the note.
#[tokio::test]
async fn search_finds_text_in_an_html_block() {
    let (_dir, manager) = vault(&[(
        "Roadmap.md",
        "<div align=\"center\">Quarterly zeppelin</div>\n\nBody.\n",
    )])
    .await;
    assert_eq!(hits(&manager, "zeppelin").await, ["Roadmap.md"]);
}

/// A `<details>` tag in a code block is code, and the code is indexed. It
/// used to be lifted out of the block, which left a placeholder behind.
#[tokio::test]
async fn search_finds_a_details_tag_documented_in_code() {
    let (_dir, manager) = vault(&[(
        "Html.md",
        "Collapse with:\n\n```html\n<details><summary>More</summary>zeppelin</details>\n```\n",
    )])
    .await;
    assert_eq!(hits(&manager, "zeppelin").await, ["Html.md"]);
}

/// A table cell is found by the text it shows, not by its link's target.
#[tokio::test]
async fn search_finds_a_table_cell_by_its_alias() {
    let (_dir, manager) = vault(&[(
        "Areas.md",
        "| Area | Link |\n|---|---|\n| MCP | [[turbomcp\\|Zeppelin]] |\n",
    )])
    .await;
    assert_eq!(hits(&manager, "zeppelin").await, ["Areas.md"]);
    let engine = SearchEngine::new(manager.clone()).await.unwrap();
    let hit = engine.search("zeppelin").await.unwrap().remove(0);
    assert!(
        !hit.preview.contains("wikilink:") && !hit.preview.contains('['),
        "preview was {:?}",
        hit.preview
    );
}
