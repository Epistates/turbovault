//! `find_similar`: what the similarity engine compares notes by, how it
//! finds the note a path names, and what it answers while notes change.

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::SimilarityEngine;
use turbovault_vault::VaultManager;

async fn vault(notes: &[(String, String)]) -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().unwrap();
    for (path, content) in notes {
        let full = temp.path().join(path);
        tokio::fs::create_dir_all(full.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(full, content).await.unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config.vaults.push(
        VaultConfig::builder("similarity", temp.path())
            .build()
            .unwrap(),
    );
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (temp, Arc::new(manager))
}

fn note(path: &str, content: &str) -> (String, String) {
    (path.to_string(), content.to_string())
}

const RUST: &str = "# Rust ownership\n\nOwnership and borrowing rules keep memory safe without a \
                    garbage collector. The borrow checker enforces them at compile time, so data \
                    races are impossible in safe code.\n";
const GARDEN: &str = "# Garden\n\nTomatoes need full sun, regular watering and a stake.\n";
const BREAD: &str = "# Bread\n\nA sourdough starter needs feeding daily and a long cold proof.\n";

fn paths(results: &[turbovault_tools::SimilarityResult]) -> Vec<&str> {
    results.iter().map(|r| r.path.as_str()).collect()
}

/// Words under three bytes used to be dropped, which lost `AI`, `ML`, `UX`
/// and `Go`, and text written without spaces was one word per clause.
#[tokio::test]
async fn short_words_and_unspaced_scripts_are_compared() {
    let (_temp, manager) = vault(&[
        note(
            "ai.md",
            "# AI strategy\n\nAI will change every product. Our AI roadmap covers ML and UX.\n",
        ),
        note("rust.md", RUST),
        note("garden.md", GARDEN),
        note("bread.md", BREAD),
        note(
            "tokyo.md",
            "# 日記\n\n今日は東京都の図書館で日本語の本を読みました。\n",
        ),
        note(
            "kyoto.md",
            "# 日記\n\n明日は京都の図書館で英語の本を読みます。\n",
        ),
    ])
    .await;
    let engine = SimilarityEngine::new(manager).await.unwrap();

    for query in ["AI", "ML", "AI ML UX"] {
        assert_eq!(
            paths(&engine.semantic_search(query, 10)),
            ["ai.md"],
            "{query}"
        );
    }
    assert_eq!(
        paths(&engine.semantic_search("borrow checker", 10)),
        ["rust.md"]
    );

    // A word inside a clause finds the notes that have it.
    let mut library = engine.semantic_search("図書館", 10);
    library.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(paths(&library), ["kyoto.md", "tokyo.md"]);
    // The note with all of a word's characters in a row ranks above one
    // that shares some of them (京都 is in 東京都).
    assert_eq!(
        paths(&engine.semantic_search("東京都", 10)),
        ["tokyo.md", "kyoto.md"]
    );
    // And two notes that share most of a sentence are alike.
    let similar = engine.find_similar_notes("tokyo.md", 10);
    assert_eq!(similar[0].path, "kyoto.md");
    assert!(similar[0].score > 0.3, "{}", similar[0].score);
}
