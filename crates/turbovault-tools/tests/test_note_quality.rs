//! `note_quality` reads tags where Obsidian keeps them and counts words in
//! scripts written without spaces.

use std::sync::Arc;

use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::QualityTools;
use turbovault_vault::VaultManager;

async fn vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let dir = TempDir::new().unwrap();
    for (path, content) in files {
        std::fs::write(dir.path().join(path), content).unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("quality", dir.path()).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (dir, manager)
}

#[tokio::test]
async fn frontmatter_tags_count_and_cjk_text_counts_by_character() {
    let cjk =
        "知识管理是一个系统化的过程，它帮助个人和组织有效地获取、组织、存储和分享知识。".repeat(60);
    let (_dir, manager) = vault(&[
        (
            "tagged.md",
            "---\ntags: [project, active]\n---\n# Tagged\n\nSome text #project and #Extra.\n",
        ),
        ("cjk.md", &format!("# 知识管理\n\n{cjk}\n")),
    ])
    .await;
    let tools = QualityTools::new(manager);

    let tagged = tools.evaluate_note("tagged.md").await.unwrap();
    assert_eq!(tagged.structure.tag_count, 3);
    assert!(tagged.completeness.has_tags);
    assert!(
        !tagged
            .recommendations
            .iter()
            .any(|advice| advice == "Add tags for discoverability"),
        "{:?}",
        tagged.recommendations
    );

    let cjk = tools.evaluate_note("cjk.md").await.unwrap();
    assert!(
        cjk.completeness.word_count > 2_000,
        "{}",
        cjk.completeness.word_count
    );
    assert!(
        !cjk.recommendations
            .iter()
            .any(|advice| advice.starts_with("Note is very short")),
        "{:?}",
        cjk.recommendations
    );
}
