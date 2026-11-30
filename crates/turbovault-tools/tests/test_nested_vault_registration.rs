//! A folder inside a vault that has rules of its own can't be registered
//! as a vault by itself: its files would be notes of a vault with no rules.

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{MultiVaultManager, ServerConfig, VaultRootPolicy, WriteBackend};
use turbovault_tools::VaultLifecycleTools;

#[tokio::test]
async fn a_folder_inside_a_ruled_vault_is_refused() {
    let root = TempDir::new().unwrap();
    let vault = root.path().join("kb");
    std::fs::create_dir_all(vault.join("raw/deep")).unwrap();
    std::fs::write(vault.join(".turbovault.yaml"), "immutable: raw\n").unwrap();
    let tools = VaultLifecycleTools::new(Arc::new(
        MultiVaultManager::new(ServerConfig::new()).unwrap(),
    ))
    .with_root_policy(VaultRootPolicy::anywhere());

    for inner in ["raw", "raw/deep"] {
        let error = tools
            .add_vault_from_path("inner", &vault.join(inner), WriteBackend::Direct, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("rules of its own"), "{inner}: {error}");
    }
    // The vault itself is fine.
    tools
        .add_vault_from_path("kb", &vault, WriteBackend::Direct, None)
        .await
        .unwrap();
}
