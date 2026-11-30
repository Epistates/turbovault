//! `index.md` generation: an index is a catalog a reader navigates by, so
//! its links have to resolve, and a refresh must not undo someone's work.

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::{GraphTools, IndexRequest, IndexStatus, OkfTools};
use turbovault_vault::VaultManager;

async fn vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let dir = TempDir::new().unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("test", dir.path()).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (dir, Arc::new(manager))
}

fn recursive() -> IndexRequest<'static> {
    let mut request = IndexRequest::default();
    request.recursive = true;
    request
}

fn statuses(report: &turbovault_tools::IndexReport) -> Vec<(&str, IndexStatus)> {
    report
        .indexes
        .iter()
        .map(|index| (index.path.as_str(), index.status))
        .collect()
}

/// Every link an index writes resolves: a name with a space is escaped, and
/// a subfolder is linked by its own index rather than as a folder, which
/// Obsidian can't follow.
#[tokio::test]
async fn a_generated_index_has_no_broken_links() {
    let (dir, manager) = vault(&[
        (
            "entities/Brightwater Energy.md",
            "---\ntype: entity\ndescription: A storage developer.\n---\n",
        ),
        (
            "entities/Marrow Point (pilot).md",
            "---\ntype: entity\n---\n",
        ),
        (
            "concepts/Frequency regulation.md",
            "---\ntype: concept\n---\n",
        ),
    ])
    .await;

    let report = OkfTools::new(manager.clone())
        .refresh_indexes(&recursive())
        .await
        .unwrap();
    assert_eq!(
        statuses(&report),
        [
            ("concepts/index.md", IndexStatus::Written),
            ("entities/index.md", IndexStatus::Written),
            ("index.md", IndexStatus::Written),
        ]
    );

    let entities = std::fs::read_to_string(dir.path().join("entities/index.md")).unwrap();
    assert!(
        entities
            .contains("* [Brightwater Energy](Brightwater%20Energy.md) - A storage developer.\n"),
        "{entities}"
    );
    assert!(
        entities.contains("* [Marrow Point (pilot)](Marrow%20Point%20%28pilot%29.md)\n"),
        "{entities}"
    );
    let root = std::fs::read_to_string(dir.path().join("index.md")).unwrap();
    assert!(
        root.starts_with("---\nokf_version: \"0.3\"\n---\n# "),
        "{root}"
    );
    assert!(root.contains("* [entities](entities/index.md)\n"), "{root}");

    manager.reconcile_now().await;
    let broken = GraphTools::new(manager.clone())
        .get_broken_links()
        .await
        .unwrap();
    assert!(broken.is_empty(), "{broken:?}");

    // A second run has nothing to do.
    let again = OkfTools::new(manager)
        .refresh_indexes(&recursive())
        .await
        .unwrap();
    assert!(
        again
            .indexes
            .iter()
            .all(|index| index.status == IndexStatus::Unchanged),
        "{:?}",
        statuses(&again)
    );
}

/// A catalog someone curated is not overwritten by a routine refresh.
#[tokio::test]
async fn an_index_someone_wrote_is_left_alone_unless_asked() {
    let curated = "---\ntitle: My wiki\nlicense: CC-BY-4.0\n---\n# Home\n\nStart with [[Alpha]]. The rest is in progress.\n";
    let (dir, manager) = vault(&[
        ("index.md", curated),
        ("Alpha.md", "---\ntype: note\n---\n"),
        ("Beta.md", "---\ntype: note\n---\n"),
    ])
    .await;
    let tools = OkfTools::new(manager.clone());

    let mut dry = IndexRequest::default();
    dry.dry_run = true;
    let preview = tools.refresh_indexes(&dry).await.unwrap();
    assert_eq!(statuses(&preview), [("index.md", IndexStatus::HandWritten)]);

    let kept = tools
        .refresh_indexes(&IndexRequest::default())
        .await
        .unwrap();
    assert_eq!(statuses(&kept), [("index.md", IndexStatus::HandWritten)]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("index.md")).unwrap(),
        curated
    );

    // Asked to, it replaces the body and keeps the root's frontmatter.
    let mut replace = IndexRequest::default();
    replace.replace_hand_written = true;
    let replaced = tools.refresh_indexes(&replace).await.unwrap();
    assert_eq!(statuses(&replaced), [("index.md", IndexStatus::Written)]);
    let written = std::fs::read_to_string(dir.path().join("index.md")).unwrap();
    assert!(
        written.starts_with("---\ntitle: My wiki\nlicense: CC-BY-4.0\n---\n# "),
        "{written}"
    );
    assert!(written.contains("* [Beta](Beta.md)"), "{written}");

    // From then on it is the tool's own, and a refresh keeps it current.
    std::fs::write(dir.path().join("Gamma.md"), "---\ntype: note\n---\n").unwrap();
    manager.reconcile_now().await;
    let refreshed = tools
        .refresh_indexes(&IndexRequest::default())
        .await
        .unwrap();
    assert_eq!(statuses(&refreshed), [("index.md", IndexStatus::Written)]);
}

/// An index an earlier version wrote carries no marker; its shape says it
/// is generated, so upgrading doesn't strand it.
#[tokio::test]
async fn an_index_from_an_earlier_version_is_still_refreshed() {
    let (_dir, manager) = vault(&[
        (
            "notes/index.md",
            "# notes\n\n## Notes\n\n* [Old](Old.md) - Was here.\n",
        ),
        (
            "notes/Old.md",
            "---\ntype: note\ndescription: Was here.\n---\n",
        ),
        ("notes/New.md", "---\ntype: note\n---\n"),
    ])
    .await;
    let mut request = IndexRequest::default();
    request.directory = Some("notes");
    let report = OkfTools::new(manager)
        .refresh_indexes(&request)
        .await
        .unwrap();
    assert_eq!(
        statuses(&report),
        [("notes/index.md", IndexStatus::Written)]
    );
}

/// A folder of sources is not a folder of pages: it gets no index, and the
/// root's index doesn't list it.
#[tokio::test]
async fn an_immutable_folder_is_not_indexed() {
    let (dir, manager) = vault(&[
        (".turbovault.yaml", "immutable: raw\n"),
        ("raw/source.md", "A source.\n"),
        ("wiki/Page.md", "---\ntype: page\n---\n"),
    ])
    .await;
    let report = OkfTools::new(manager)
        .refresh_indexes(&recursive())
        .await
        .unwrap();
    assert_eq!(
        statuses(&report),
        [
            ("index.md", IndexStatus::Written),
            ("wiki/index.md", IndexStatus::Written),
        ]
    );
    assert!(!dir.path().join("raw/index.md").exists());
    let root = std::fs::read_to_string(dir.path().join("index.md")).unwrap();
    assert!(!root.contains("raw"), "{root}");
}

#[tokio::test]
async fn a_folder_that_is_not_there_is_an_error() {
    let (_dir, manager) = vault(&[("A.md", "---\ntype: note\n---\n")]).await;
    let mut request = IndexRequest::default();
    request.directory = Some("nope");
    let error = OkfTools::new(manager)
        .refresh_indexes(&request)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("nope"), "{error}");
}
