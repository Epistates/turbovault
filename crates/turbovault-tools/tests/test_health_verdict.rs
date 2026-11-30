//! `vault_health` gives one score and one verdict for one vault, whatever
//! the depth asked for.

use std::sync::Arc;

use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::GraphTools;
use turbovault_vault::VaultManager;

#[tokio::test]
async fn quick_and_full_agree_on_the_score_and_the_verdict() {
    let dir = TempDir::new().unwrap();
    for n in 1..=8 {
        std::fs::write(dir.path().join(format!("L{n}.md")), format!("# L{n}\n")).unwrap();
    }
    std::fs::write(
        dir.path().join("Hub.md"),
        "[[L1]] [[L2]] [[L3]] [[L4]] [[L5]] [[L6]] [[L7]] [[L8]] [[X1]] [[X2]] [[X3]] [[X4]]",
    )
    .unwrap();
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("health", dir.path()).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    let tools = GraphTools::new(manager);

    let quick = tools.quick_health_check().await.unwrap();
    let full = tools.full_health_analysis().await.unwrap();

    assert_eq!((quick.health_score, quick.is_healthy), (82, true));
    assert_eq!((full.health_score, full.is_healthy), (82, true));
    assert_eq!(quick.dead_end_notes_count, 8);
    assert_eq!(full.dead_end_notes_count, 8);
    assert_eq!(quick.broken_links_count, 4);
    // Hubs are only counted at full depth; the tool leaves the count out of
    // a quick answer.
    assert_eq!(quick.hub_notes_count, 0);
    assert_eq!(full.hub_notes_count, 9);
}
