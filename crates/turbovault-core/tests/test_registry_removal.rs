//! A vault removed in one conversation stays removed when another
//! conversation in the same project, started before the removal, saves the
//! vaults it holds.

use tempfile::TempDir;
use turbovault_core::cache::VaultCache;
use turbovault_core::config::VaultConfig;

fn vault(name: &str, root: &std::path::Path) -> VaultConfig {
    VaultConfig::builder(name, root.join(name)).build().unwrap()
}

// The cache root is only settable through the environment from outside the
// crate. This file holds one test, and the variable is set before anything
// else runs, so nothing reads the environment concurrently.
#[allow(unsafe_code)]
fn isolate_cache(root: &std::path::Path) {
    unsafe { std::env::set_var("XDG_CACHE_HOME", root) };
}

#[test]
fn a_removed_vault_stays_removed() {
    let temp = TempDir::new().unwrap();
    isolate_cache(&temp.path().join("cache-home"));
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    for name in ["work", "old"] {
        std::fs::create_dir_all(temp.path().join(name)).unwrap();
    }

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            // Conversation A registers two vaults.
            let a = VaultCache::init_with_project(&project).await.unwrap();
            assert!(
                a.cache_dir().starts_with(temp.path()),
                "the test must not touch the real cache: {}",
                a.cache_dir().display()
            );
            let both = [vault("work", temp.path()), vault("old", temp.path())];
            a.save_vaults(&both, "work").await.unwrap();

            // Conversation B starts in the same project and restores both.
            let b = VaultCache::init_with_project(&project).await.unwrap();
            let held_by_b = b.load_vaults().await.unwrap();
            assert_eq!(held_by_b.len(), 2);

            // A: remove_vault("old").
            a.remove_vault("old", "work").await.unwrap();
            let names = |vaults: Vec<VaultConfig>| {
                let mut names: Vec<String> = vaults.into_iter().map(|v| v.name).collect();
                names.sort();
                names
            };

            // B: set_active_vault("work"), which saves everything B holds.
            b.save_vaults(&held_by_b, "work").await.unwrap();

            // Conversation C starts later.
            let c = VaultCache::init_with_project(&project).await.unwrap();
            let restored = names(c.load_vaults().await.unwrap());
            assert_eq!(
                restored,
                ["work"],
                "`old` was removed and must not be registered again"
            );
        });
}
