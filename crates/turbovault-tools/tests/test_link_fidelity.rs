//! The links the graph counts, end to end: what a note's links mean for the
//! broken-link report, for backlinks and for a move. Each case is a link
//! the parser used to invent or to miss.

use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::{BatchTools, GraphTools};
use turbovault_vault::VaultManager;

async fn vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let temp_dir = TempDir::new().unwrap();
    let root = temp_dir.path();
    for (path, content) in files {
        let full = root.join(path);
        if let Some(parent) = full.parent() {
            tokio::fs::create_dir_all(parent).await.unwrap();
        }
        tokio::fs::write(full, content).await.unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("test", root).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (temp_dir, Arc::new(manager))
}

/// The vault-relative paths of the notes that link to `path`.
async fn backlinks(manager: &VaultManager, path: &str) -> Vec<String> {
    let root = manager.vault_path().to_path_buf();
    let mut found: Vec<String> = manager
        .get_backlinks(Path::new(path))
        .await
        .unwrap()
        .into_iter()
        .map(|source| {
            source
                .strip_prefix(&root)
                .unwrap_or(&source)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    found.sort();
    found
}

/// The targets, as written, of every broken link in the vault.
async fn broken_targets(manager: &Arc<VaultManager>) -> Vec<String> {
    let mut found: Vec<String> = GraphTools::new(manager.clone())
        .get_broken_links()
        .await
        .unwrap()
        .into_iter()
        .map(|broken| broken.target)
        .collect();
    found.sort();
    found
}

async fn read(dir: &TempDir, path: &str) -> String {
    tokio::fs::read_to_string(dir.path().join(path))
        .await
        .unwrap()
}

/// A Markdown-style embed of a note is a link to it: the note has the
/// backlink, and a move re-points the embed.
#[tokio::test]
async fn a_markdown_style_embed_is_a_backlink_and_follows_a_move() {
    let (dir, manager) = vault(&[
        ("Other.md", "# Other\n"),
        ("index.md", "![Other](Other.md)\n"),
    ])
    .await;
    assert_eq!(backlinks(&manager, "Other.md").await, ["index.md"]);
    assert_eq!(broken_targets(&manager).await, Vec::<String>::new());

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("Other.md", "Renamed.md", None, None, "move")
        .await
        .unwrap();
    assert_eq!(read(&dir, "index.md").await, "![Other](Renamed.md)\n");
    assert_eq!(backlinks(&manager, "Renamed.md").await, ["index.md"]);
}

/// A Markdown-style embed of a note or a file that isn't there is a broken
/// link, as `![[Missing]]` is. An image at a URL is not a link to the vault.
#[tokio::test]
async fn a_markdown_style_embed_of_a_missing_note_is_broken() {
    let (_dir, manager) = vault(&[(
        "index.md",
        "![gone](Missing.md) ![chart](missing.png) ![web](https://example.com/a.png)\n",
    )])
    .await;
    assert_eq!(
        broken_targets(&manager).await,
        ["Missing.md", "missing.png"]
    );
}

/// A footnote whose text is one word is not a link, so it is not a broken
/// one. A wikilink in a footnote still is a link.
#[tokio::test]
async fn a_footnote_is_not_a_broken_link() {
    let (_dir, manager) = vault(&[
        ("Source.md", "# Source\n"),
        (
            "index.md",
            "A claim.[^1] Another.[^2]\n\n[^1]: Ibid.\n[^2]: [[Source]]\n",
        ),
    ])
    .await;
    assert_eq!(broken_targets(&manager).await, Vec::<String>::new());
    assert_eq!(backlinks(&manager, "Source.md").await, ["index.md"]);
}

/// `[[Smith]](2020)` is a link to `Smith`. It was read as a link to a note
/// called `2020`, so it was reported broken and a move left it behind.
#[tokio::test]
async fn a_wikilink_followed_by_a_parenthesis_follows_a_move() {
    let (dir, manager) = vault(&[
        ("Smith.md", "# Smith\n"),
        ("index.md", "As [[Smith]](2020) said.\n"),
    ])
    .await;
    assert_eq!(broken_targets(&manager).await, Vec::<String>::new());
    assert_eq!(backlinks(&manager, "Smith.md").await, ["index.md"]);

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("Smith.md", "Jones.md", None, None, "move")
        .await
        .unwrap();
    assert_eq!(read(&dir, "index.md").await, "As [[Jones]](2020) said.\n");
}

/// An email autolink is an address, not a note that is missing.
#[tokio::test]
async fn an_email_address_is_not_a_broken_link() {
    let (_dir, manager) = vault(&[("index.md", "Write to <someone@example.com>.\n")]).await;
    assert_eq!(broken_targets(&manager).await, Vec::<String>::new());
}

/// A link in a front matter comment is not a link, so it is neither broken
/// nor a backlink.
#[tokio::test]
async fn a_link_in_a_front_matter_comment_is_not_counted() {
    let (_dir, manager) = vault(&[
        ("Real.md", "# Real\n"),
        ("Old.md", "# Old\n"),
        (
            "index.md",
            "---\n# was [[Old]], then [[Gone]]\nup: \"[[Real]]\"\n---\nBody\n",
        ),
    ])
    .await;
    assert_eq!(broken_targets(&manager).await, Vec::<String>::new());
    assert_eq!(backlinks(&manager, "Old.md").await, Vec::<String>::new());
    assert_eq!(backlinks(&manager, "Real.md").await, ["index.md"]);
}
