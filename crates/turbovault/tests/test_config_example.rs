//! `config.example.yaml` is what users copy, so it must load the way a real
//! config does: every vault, the tool visibility section and the security
//! section, with no key the loaders refuse.

use turbovault::security::SecuritySettings;
use turbovault::tool_visibility::TurboVaultConfigFile;

const EXAMPLE: &str = include_str!("../../../config.example.yaml");

#[test]
fn the_example_config_loads() {
    let config = TurboVaultConfigFile::from_yaml_str(EXAMPLE).expect("vaults and tool_visibility");
    assert_eq!(config.vaults.len(), 1);
    let vault = &config.vaults[0];
    assert_eq!(vault.name, "personal");
    vault
        .validate_operations()
        .expect("allowed_operations names real operations");

    let security = SecuritySettings::from_yaml_str(EXAMPLE).expect("security section");
    assert_eq!(security.allowed_vault_roots.len(), 1);
}

/// The example starts the server as written, once the folders it names
/// exist: the Git-backed vault and the vault root.
#[test]
fn the_example_config_starts_the_server() {
    let vault = tempfile::TempDir::new().unwrap();
    let roots = tempfile::TempDir::new().unwrap();
    let cache = tempfile::TempDir::new().unwrap();
    git2::Repository::init(vault.path()).unwrap();
    assert!(EXAMPLE.contains("~/Documents/ObsidianVault") && EXAMPLE.contains("~/Vaults"));
    let config = EXAMPLE
        .replace(
            "~/Documents/ObsidianVault",
            &vault.path().display().to_string(),
        )
        .replace("~/Vaults", &roots.path().display().to_string());
    let config_path = cache.path().join("config.yaml");
    std::fs::write(&config_path, config).unwrap();

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_turbovault"))
        .arg("--config")
        .arg(&config_path)
        .env("XDG_CACHE_HOME", cache.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run the binary");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
