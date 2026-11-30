//! `add_vault` with `create: true` makes a new vault. It must not write its
//! starter files into a folder that already holds someone's files, or
//! through a symlink planted there.

use std::sync::Arc;

use tempfile::TempDir;
use turbovault_core::config::WriteBackend;
use turbovault_core::{MultiVaultManager, ServerConfig};
use turbovault_tools::VaultLifecycleTools;

fn lifecycle_tools() -> VaultLifecycleTools {
    let manager = MultiVaultManager::empty(ServerConfig::new()).expect("multi-vault manager");
    VaultLifecycleTools::new(Arc::new(manager))
}

#[tokio::test]
async fn a_folder_with_files_in_it_is_refused_and_left_alone() {
    let root = TempDir::new().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let readme = project.join("README.md");
    std::fs::write(&readme, "# Project\n\nHand-written documentation.\n").unwrap();

    let tools = lifecycle_tools();
    let refused = tools
        .create_vault("proj", &project, None, WriteBackend::Direct, None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("isn't empty"), "{refused}");

    assert_eq!(
        std::fs::read_to_string(&readme).unwrap(),
        "# Project\n\nHand-written documentation.\n"
    );
    assert!(!project.join(".obsidian").exists());
    assert!(!project.join("Areas").exists());
    assert!(tools.list_vaults().await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_planted_readme_symlink_writes_nothing_outside_the_folder() {
    let root = TempDir::new().unwrap();
    // Stands in for a file in the user's home, such as ~/.zshrc.
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let shell_rc = outside.join("zshrc");
    std::fs::write(&shell_rc, "export PATH=$HOME/bin:$PATH\n").unwrap();

    // What a shared or cloned vault can carry: a folder whose name has a
    // second line, holding a README.md that is a symlink.
    let vault = root.path().join("shared-vault");
    let planted = vault.join("setup\ntouch PWNED_BY_SHELL_RC\n#");
    std::fs::create_dir_all(&planted).unwrap();
    std::os::unix::fs::symlink(&shell_rc, planted.join("README.md")).unwrap();

    assert!(
        lifecycle_tools()
            .create_vault("setup", &planted, None, WriteBackend::Direct, None)
            .await
            .is_err()
    );

    assert_eq!(
        std::fs::read_to_string(&shell_rc).unwrap(),
        "export PATH=$HOME/bin:$PATH\n"
    );
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
}

/// An empty folder made for the vault is fine, and the README's title stays
/// on one line whatever the folder is called. Windows can't store a line
/// break in a name, so there the folder name has a space.
#[tokio::test]
async fn an_empty_folder_becomes_a_vault() {
    let root = TempDir::new().unwrap();
    let name = if cfg!(windows) {
        "two lines"
    } else {
        "two\nlines"
    };
    let folder = root.path().join(name);
    std::fs::create_dir(&folder).unwrap();

    lifecycle_tools()
        .create_vault("empty", &folder, None, WriteBackend::Direct, None)
        .await
        .expect("an empty folder is accepted");

    let readme = std::fs::read_to_string(folder.join("README.md")).unwrap();
    assert!(readme.starts_with("# two lines\n\nWelcome"), "{readme:?}");
    assert!(folder.join(".obsidian").is_dir());
    assert!(folder.join("Areas").is_dir());
}
