//! Vault lifecycle management tools
//!
//! Manages vault creation, registration, and switching via MultiVaultManager.
//! Provides MCP tools for users to create new vaults or register existing ones.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use turbovault_core::VaultRootPolicy;
use turbovault_core::config::{VaultGitConfig, WriteBackend};
use turbovault_core::prelude::*;
use turbovault_git::VaultRepo;

/// turbovault-74p: the direct-over-git footgun signal.
///
/// Returns the warning text when `config` puts the `Direct` backend over a
/// path that IS a usable git repository — every write then lands straight on
/// the filesystem and never commits, so the working tree silently drifts from
/// HEAD. Returns `None` otherwise.
///
/// A pure function returning the message rather than an in-place `tracing::warn!`
/// on purpose: every registration site stays a one-liner, and the predicate is
/// testable without a global logger fixture. It only *warns* — the
/// registration still succeeds and nothing about the write path changes.
pub fn direct_over_git_repo_warning(config: &VaultConfig) -> Option<String> {
    if config.write_backend != WriteBackend::Direct || !VaultRepo::is_git_repo(&config.path) {
        return None;
    }
    Some(format!(
        "Vault '{}' at {} is a Git repository but is registered with write_backend=direct: \
         its writes will not be committed and the working tree will drift from HEAD. \
         Register it with write_backend=git to write through the Git substrate.",
        config.name,
        config.path.display()
    ))
}

/// Vault lifecycle operations
pub struct VaultLifecycleTools {
    /// Multi-vault manager for registration/switching
    multi_manager: Arc<MultiVaultManager>,
    /// Which directories `create_vault` and `add_vault_from_path` accept.
    root_policy: VaultRootPolicy,
}

impl VaultLifecycleTools {
    /// Create new lifecycle tools. Registration may point anywhere except
    /// the directories [`VaultRootPolicy`] always refuses; see
    /// [`Self::with_root_policy`] to restrict it further.
    pub fn new(multi_manager: Arc<MultiVaultManager>) -> Self {
        Self {
            multi_manager,
            root_policy: VaultRootPolicy::anywhere(),
        }
    }

    /// Check every path `create_vault` and `add_vault_from_path` are given
    /// against `policy`.
    #[must_use]
    pub fn with_root_policy(mut self, policy: VaultRootPolicy) -> Self {
        self.root_policy = policy;
        self
    }

    /// Create a new vault at the specified path
    ///
    /// # Arguments
    /// - `name`: Unique vault identifier (no spaces)
    /// - `path`: Directory to create vault in (supports tilde expansion)
    /// - `template`: Optional template name ("default", "research", "team")
    /// - `write_backend`: Which write path serves the vault. `Direct` is the
    ///   pre-turbovault-kdq behaviour and stays the default for callers that
    ///   don't choose.
    /// - `backend_opts`: Settings for the selected backend. Only `Git` has any,
    ///   so `None` = the substrate defaults; `Some` with `Direct` is an error.
    ///
    /// # Returns
    /// VaultInfo with the created vault details (includes fully resolved path)
    ///
    /// # Errors
    /// - Invalid name (empty, spaces)
    /// - Path I/O errors
    /// - Vault already registered
    /// - `backend_opts` supplied for a backend that has none
    pub async fn create_vault(
        &self,
        name: &str,
        path: &Path,
        template: Option<&str>,
        write_backend: WriteBackend,
        backend_opts: Option<VaultGitConfig>,
    ) -> Result<VaultInfo> {
        // Everything that can refuse the request is checked before anything
        // is created, so a refused one leaves no half-made vault directory.
        let expanded_path = self
            .check_registration(
                name,
                path,
                true,
                template,
                write_backend,
                backend_opts.as_ref(),
            )
            .await?;

        // The folder is new, or an empty one made for the purpose. A folder
        // that already holds files is someone's, and starter files written
        // into it would replace theirs.
        if !expanded_path.exists() {
            tokio::fs::create_dir_all(&expanded_path)
                .await
                .map_err(|e| Error::io_at(&expanded_path, e))?;
        }

        if !expanded_path.is_dir() {
            return Err(Error::invalid_path(format!(
                "Path is not a directory: {}",
                expanded_path.display()
            )));
        }

        // Register the directory as it now resolves, the way an existing
        // vault's path is registered.
        let expanded_path = expanded_path
            .canonicalize()
            .map_err(|e| Error::invalid_path(format!("Failed to resolve path: {}", e)))?;
        let config = Self::build_config(name, &expanded_path, write_backend, backend_opts)?;

        let mut entries = tokio::fs::read_dir(&expanded_path)
            .await
            .map_err(|e| Error::io_at(&expanded_path, e))?;
        if entries
            .next_entry()
            .await
            .map_err(|e| Error::io_at(&expanded_path, e))?
            .is_some()
        {
            return Err(Error::validation_error(format!(
                "{} already exists and isn't empty. `create` makes a new vault; to use an existing folder as a vault, register it without `create`.",
                path.display()
            )));
        }

        let layout = StarterLayout::for_template(template, &expanded_path)?;
        let root = expanded_path.clone();
        let needs_git = write_backend == WriteBackend::Git;
        let initial_branch = config.git.as_ref().and_then(|g| g.branch.clone());
        tokio::task::spawn_blocking(move || -> Result<()> {
            layout.write_into(&root)?;
            if needs_git && VaultRepo::open(&root).is_err() {
                VaultRepo::init(&root, initial_branch.as_deref()).map_err(|e| {
                    Error::config_error(format!(
                        "Failed to initialize git repository at {}: {e}",
                        root.display()
                    ))
                })?;
            }
            Ok(())
        })
        .await
        .map_err(|e| Error::Other(format!("vault creation task failed: {e}")))??;

        // Register with multi-vault manager
        self.multi_manager.add_separate_vault(config).await?;

        // Return vault info
        self.get_vault_info(name).await
    }

    /// Add an existing vault (path must exist and be a directory)
    ///
    /// # Arguments
    /// - `name`: Unique vault identifier
    /// - `path`: Existing vault directory path (supports tilde expansion)
    /// - `write_backend`: Which write path serves the vault (`Direct` unless
    ///   the caller chooses git — turbovault-kdq).
    /// - `backend_opts`: Settings for the selected backend. Only `Git` has any;
    ///   `Some` with `Direct` is an error.
    ///
    /// # Returns
    /// VaultInfo with the registered vault details
    pub async fn add_vault_from_path(
        &self,
        name: &str,
        path: &Path,
        write_backend: WriteBackend,
        backend_opts: Option<VaultGitConfig>,
    ) -> Result<VaultInfo> {
        let expanded_path = self
            .check_registration(
                name,
                path,
                false,
                None,
                write_backend,
                backend_opts.as_ref(),
            )
            .await?;

        // Create vault config
        let config = Self::build_config(name, &expanded_path, write_backend, backend_opts)?;

        // Register with multi-vault manager
        self.multi_manager.add_separate_vault(config).await?;

        // Return vault info
        self.get_vault_info(name).await
    }

    /// Check everything [`Self::create_vault`] (`create`) or
    /// [`Self::add_vault_from_path`] would refuse, without registering or
    /// creating anything, and return the folder the vault would be at. A
    /// caller that asks the user before registering checks first, so a
    /// request that would be refused is never put to the user.
    ///
    /// Refused: a name that is empty, has spaces or is longer than 64
    /// characters, or is already registered; an unknown `template`; a path
    /// the root policy refuses (checked before the folder is looked at, so a
    /// refused path's existence isn't revealed); a folder that isn't a
    /// directory, or, without `create`, doesn't exist or isn't a Git
    /// repository when `write_backend` is Git; and `backend_opts` for a
    /// backend that has none.
    pub async fn check_registration(
        &self,
        name: &str,
        path: &Path,
        create: bool,
        template: Option<&str>,
        write_backend: WriteBackend,
        backend_opts: Option<&VaultGitConfig>,
    ) -> Result<PathBuf> {
        if name.is_empty() {
            return Err(Error::validation_error(
                "Vault name cannot be empty".to_string(),
            ));
        }
        if name.contains(' ') {
            return Err(Error::validation_error(
                "Vault name cannot contain spaces".to_string(),
            ));
        }
        if name.len() > 64 {
            return Err(Error::validation_error(
                "Vault name too long (max 64 chars)".to_string(),
            ));
        }
        if self.multi_manager.vault_exists(name).await {
            return Err(Error::validation_error(format!(
                "Vault '{}' already registered",
                name
            )));
        }
        if let Some(template) = template
            && !matches!(template, "default" | "research" | "team")
        {
            return Err(Error::validation_error(format!(
                "Unknown template: {} (supported: default, research, team)",
                template
            )));
        }

        // Expand tilde and convert to absolute path, then check it against
        // the root policy first, so a refused path's existence isn't revealed
        // either.
        let expanded_path = self.root_policy.check(&Self::expand_path(path)?)?;
        // A folder that is, holds or lies inside a registered vault would be
        // a second way into its notes, without its settings.
        self.multi_manager.ensure_separate(&expanded_path).await?;

        if expanded_path.exists() && !expanded_path.is_dir() {
            return Err(Error::invalid_path(format!(
                "Path is not a directory: {}",
                expanded_path.display()
            )));
        }
        // Registration is intentionally distinct from creation: a typoed path
        // must not silently become a new empty vault.
        if !create && !expanded_path.exists() {
            return Err(Error::invalid_path(format!(
                "Vault path does not exist: {}. To make a new vault there, call add_vault \
                 again with create: true",
                expanded_path.display()
            )));
        }

        Self::ensure_not_inside_a_ruled_vault(&expanded_path)?;

        // The mirror of `direct_over_git_repo_warning`: asking for the git
        // backend over a directory that is not a repository. Registration would
        // succeed and then every write would fail, far enough from this call
        // that the two are hard to connect. Not checked when creating, as the
        // directory may not exist yet.
        if !create
            && write_backend == WriteBackend::Git
            && let Err(error) = VaultRepo::open(&expanded_path)
        {
            return Err(Error::config_error(format!(
                "Vault '{name}' requested write_backend=git, but {} is not a git repository: {error}. \
                 Run `git init` there, or register it with write_backend=direct.",
                expanded_path.display()
            )));
        }

        Self::check_backend_selection(write_backend, backend_opts)?;
        Ok(expanded_path)
    }

    /// Refuse a folder inside a vault that has rules of its own
    /// (`.turbovault.yaml`). Its files would otherwise be notes of a vault
    /// with no rules, a way round them.
    fn ensure_not_inside_a_ruled_vault(path: &Path) -> Result<()> {
        let Some(outer) = path.ancestors().skip(1).find(|ancestor| {
            ancestor
                .join(turbovault_vault::VAULT_POLICY_FILE)
                .symlink_metadata()
                .is_ok()
        }) else {
            return Ok(());
        };
        Err(Error::validation_error(format!(
            "{} is inside {}, a vault with rules of its own ({}), so it can't be registered as a vault by itself. Register {} instead",
            path.display(),
            outer.display(),
            turbovault_vault::VAULT_POLICY_FILE,
            outer.display()
        )))
    }

    /// turbovault-kdq: the single place a runtime-registered vault's config is
    /// assembled, so `create_vault`, `add_vault_from_path` and the `--vault`
    /// CLI shorthand can never drift on how the backend selection reaches the
    /// builder — or on what they do when the selection is contradictory.
    ///
    /// `backend_opts` are the *selected* backend's settings. This does not
    /// touch [`VaultConfig`]'s own shape: the options still land in its `git`
    /// field, and the YAML config format is unchanged. The generic name is a
    /// wire-level one, because `write_backend` picks the backend and its
    /// companion argument should not be named after one of the choices.
    pub fn build_config(
        name: &str,
        path: &Path,
        write_backend: WriteBackend,
        backend_opts: Option<VaultGitConfig>,
    ) -> Result<VaultConfig> {
        Self::check_backend_selection(write_backend, backend_opts.as_ref())?;
        let mut builder = VaultConfig::builder(name, path).write_backend(write_backend);
        if let Some(backend_opts) = backend_opts {
            builder = builder.git(backend_opts);
        }
        let config = builder.build()?;
        // turbovault-74p: this is the funnel both registration entry points
        // pass through, so the footgun check belongs here rather than in each.
        if let Some(warning) = direct_over_git_repo_warning(&config) {
            tracing::warn!("{warning}");
        }
        Ok(config)
    }

    /// Refuse backend options for a backend that has none. The direct
    /// backend has no options. Accepting the pair and dropping them would
    /// hand back a vault without the settings the caller asked for, with no
    /// signal at all, so refuse, and name both values so the caller can see
    /// which of the two to change.
    fn check_backend_selection(
        write_backend: WriteBackend,
        backend_opts: Option<&VaultGitConfig>,
    ) -> Result<()> {
        if write_backend == WriteBackend::Direct && backend_opts.is_some() {
            return Err(Error::validation_error(
                "backend_opts was supplied with write_backend=direct, which has no backend \
                 options: pass write_backend=git to use them, or omit backend_opts"
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// List all registered vaults
    pub async fn list_vaults(&self) -> Result<Vec<VaultInfo>> {
        self.multi_manager.list_vaults().await
    }

    /// Get configuration for a specific vault
    pub async fn get_vault_config(&self, name: &str) -> Result<VaultConfig> {
        self.multi_manager.get_vault_config(name).await
    }

    /// Get the currently active vault
    pub async fn get_active_vault(&self) -> Result<String> {
        Ok(self.multi_manager.get_active_vault().await)
    }

    /// Set the active vault (all subsequent operations use this vault)
    pub async fn set_active_vault(&self, name: &str) -> Result<()> {
        self.multi_manager.set_active_vault(name).await
    }

    /// Remove a vault from registration (cannot remove active vault)
    pub async fn remove_vault(&self, name: &str) -> Result<()> {
        self.multi_manager.remove_vault(name).await
    }

    /// Validate that a vault directory is properly formatted
    ///
    /// Checks for:
    /// - .obsidian directory exists
    /// - Has readable permissions
    /// - Contains expected structure
    pub async fn validate_vault(&self, name: &str) -> Result<serde_json::Value> {
        let vault_info = self
            .multi_manager
            .list_vaults()
            .await?
            .into_iter()
            .find(|v| v.name == name)
            .ok_or_else(|| Error::not_found(format!("Vault '{}' not found", name)))?;

        let mut issues = Vec::new();
        let mut is_valid = true;

        // Check .obsidian directory
        let obsidian_dir = vault_info.path.join(".obsidian");
        if !obsidian_dir.exists() {
            issues.push("Missing .obsidian directory".to_string());
            is_valid = false;
        }

        // Check readable
        match tokio::fs::metadata(&vault_info.path).await {
            Ok(meta) => {
                if !meta.is_dir() {
                    issues.push("Vault path is not a directory".to_string());
                    is_valid = false;
                }
            }
            Err(e) => {
                issues.push(format!("Cannot access vault: {}", e));
                is_valid = false;
            }
        }

        Ok(serde_json::json!({
            "vault": name,
            "path": vault_info.path.display().to_string(),
            "is_valid": is_valid,
            "issues": issues,
        }))
    }

    // Private helpers

    /// Expand a leading `~` in path, then canonicalize to absolute path.
    ///
    /// The path comes from a tool caller, so `$VAR` is deliberately left as
    /// written: expanding it would read the server's environment into a
    /// directory name or an error message the caller sees. The operator's own
    /// paths (`--vault`, the config file) still get full expansion.
    fn expand_path(path: &Path) -> Result<PathBuf> {
        let path_str = path
            .to_str()
            .ok_or_else(|| Error::invalid_path("Path contains invalid UTF-8".to_string()))?;

        let expanded = shellexpand::tilde(path_str);

        let expanded_path = PathBuf::from(expanded.as_ref());

        // Convert to absolute path (canonicalize if exists, otherwise resolve relative to cwd)
        if expanded_path.exists() {
            // Canonicalize to absolute path
            expanded_path
                .canonicalize()
                .map_err(|e| Error::invalid_path(format!("Failed to resolve path: {}", e)))
        } else {
            // Path doesn't exist yet - make it absolute relative to current directory
            if expanded_path.is_absolute() {
                Ok(expanded_path)
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(&expanded_path))
                    .map_err(|e| {
                        Error::invalid_path(format!("Failed to get current directory: {}", e))
                    })
            }
        }
    }

    async fn get_vault_info(&self, name: &str) -> Result<VaultInfo> {
        let vaults = self.multi_manager.list_vaults().await?;
        vaults
            .into_iter()
            .find(|v| v.name == name)
            .ok_or_else(|| Error::not_found(format!("Vault '{}' not found", name)))
    }
}

/// The folders and files a new vault starts with.
struct StarterLayout {
    folders: &'static [&'static str],
    readme: Option<String>,
}

impl StarterLayout {
    fn for_template(template: Option<&str>, root: &Path) -> Result<Self> {
        let default = || {
            // One line, whatever the folder is called.
            let vault_name: String = root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Vault")
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            Self {
                folders: &["Areas", "Projects", "Resources", "Archive"],
                readme: Some(format!(
                    "# {vault_name}\n\nWelcome to your Obsidian vault!\n\n## Structure\n\n- **Areas**: Spaces of activities and responsibilities\n- **Projects**: Short-term efforts\n- **Resources**: Reference material\n- **Archive**: Completed or inactive items\n"
                )),
            }
        };
        match template {
            None | Some("default") => Ok(default()),
            Some("research") => Ok(Self {
                folders: &["Literature", "Theory", "Findings", "Hypotheses"],
                readme: None,
            }),
            Some("team") => Ok(Self {
                folders: &["Team", "Projects", "Decisions", "Documentation"],
                readme: None,
            }),
            Some(other) => Err(Error::validation_error(format!(
                "Unknown template: {other} (supported: default, research, team)"
            ))),
        }
    }

    /// Lay the vault out in `root`, an empty folder. Each folder and file is
    /// created new, so nothing that appeared there meanwhile (a symlink
    /// above all) is written through or replaced.
    ///
    /// This blocks.
    fn write_into(&self, root: &Path) -> Result<()> {
        use std::io::Write;

        // `.obsidian` marks the folder as an Obsidian vault.
        for folder in [".obsidian"].iter().chain(self.folders) {
            std::fs::create_dir(root.join(folder)).map_err(|e| Error::io_at(*folder, e))?;
        }
        if let Some(readme) = &self.readme {
            let mut file = turbovault_core::safe_fs::no_follow(
                std::fs::OpenOptions::new().write(true).create_new(true),
            )
            .open(root.join("README.md"))
            .map_err(|e| Error::io_at("README.md", e))?;
            file.write_all(readme.as_bytes())
                .map_err(|e| Error::io_at("README.md", e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_path_resolves_tilde_without_touching_the_home_directory() {
        let expanded = VaultLifecycleTools::expand_path(Path::new(
            "~/turbovault-path-expansion-test/does-not-need-to-exist",
        ))
        .expect("tilde expansion");

        assert!(expanded.is_absolute());
        assert!(!expanded.to_string_lossy().contains('~'));
        assert!(!expanded.exists(), "test must not create anything in home");
    }

    /// A tool caller chooses this path, so expanding `$VAR` in it would read
    /// the server's environment and echo it back in an error or a directory
    /// name. Only `~` is expanded; a variable stays as written.
    #[test]
    fn expand_path_leaves_environment_variables_alone() {
        let expanded =
            VaultLifecycleTools::expand_path(Path::new("/turbovault-no-such-dir/$HOME/${PATH}"))
                .expect("expansion");

        // On Windows a path without a drive is not absolute, so it is
        // resolved against the current directory; the variables still stay
        // as written.
        assert!(
            expanded.ends_with(Path::new("turbovault-no-such-dir/$HOME/${PATH}")),
            "environment variables must not be expanded in tool input: {}",
            expanded.display()
        );
    }

    #[tokio::test]
    async fn add_vault_error_does_not_reveal_the_environment() {
        let tools = VaultLifecycleTools::new(Arc::new(
            MultiVaultManager::new(ServerConfig::default()).unwrap(),
        ));
        let error = tools
            .add_vault_from_path(
                "probe",
                Path::new("/turbovault-no-such-dir/$HOME"),
                WriteBackend::Direct,
                None,
            )
            .await
            .expect_err("the path does not exist");

        let home = std::env::var("HOME").unwrap_or_default();
        assert!(
            home.is_empty() || !error.to_string().contains(&home),
            "error echoed $HOME's value: {error}"
        );
    }

    /// The registered path is the directory create_vault made, not a second
    /// expansion of it by the config builder.
    #[tokio::test]
    async fn create_vault_registers_the_path_it_created() {
        let temp = tempfile::TempDir::new().unwrap();
        let tools = VaultLifecycleTools::new(Arc::new(
            MultiVaultManager::new(ServerConfig::default()).unwrap(),
        ));
        let requested = temp.path().join("$HOME");
        let info = tools
            .create_vault("probe", &requested, None, WriteBackend::Direct, None)
            .await
            .unwrap();

        assert!(requested.is_dir());
        assert_eq!(info.path, requested.canonicalize().unwrap());

        // And an existing one registers as itself too.
        tools.remove_vault("probe").await.unwrap();
        let info = tools
            .add_vault_from_path("again", &requested, WriteBackend::Direct, None)
            .await
            .unwrap();
        assert_eq!(info.path, requested.canonicalize().unwrap());
    }

    /// `add_vault("~")` then `read_note(".ssh/id_rsa")` was the whole attack.
    #[tokio::test]
    async fn the_home_directory_cannot_be_registered() {
        let manager = Arc::new(MultiVaultManager::new(ServerConfig::default()).unwrap());
        let tools = VaultLifecycleTools::new(manager.clone());
        for path in ["~", "~/.ssh"] {
            let error = tools
                .add_vault_from_path("home", Path::new(path), WriteBackend::Direct, None)
                .await
                .expect_err("home is never a vault");
            assert!(
                error.to_string().contains("cannot be registered"),
                "{error}"
            );
        }
        let error = tools
            .create_vault(
                "dot",
                Path::new("~/.turbovault-test-never-created"),
                None,
                WriteBackend::Direct,
                None,
            )
            .await
            .expect_err("a hidden directory in home is never a vault");
        assert!(error.to_string().contains("hidden directory"), "{error}");
        assert!(manager.list_vaults().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn registration_stays_inside_the_allowed_roots() {
        let allowed = tempfile::TempDir::new().unwrap();
        let other = tempfile::TempDir::new().unwrap();
        let tools = VaultLifecycleTools::new(Arc::new(
            MultiVaultManager::new(ServerConfig::default()).unwrap(),
        ))
        .with_root_policy(VaultRootPolicy::within([allowed.path()]).unwrap());

        tools
            .create_vault(
                "inside",
                &allowed.path().join("Vault"),
                None,
                WriteBackend::Direct,
                None,
            )
            .await
            .unwrap();
        let error = tools
            .add_vault_from_path("outside", other.path(), WriteBackend::Direct, None)
            .await
            .expect_err("outside the roots");
        assert!(error.to_string().contains("allowed_vault_roots"), "{error}");
        let error = tools
            .create_vault(
                "outside",
                &other.path().join("New"),
                None,
                WriteBackend::Direct,
                None,
            )
            .await
            .expect_err("outside the roots");
        assert!(error.to_string().contains("allowed_vault_roots"), "{error}");
        assert!(
            !other.path().join("New").exists(),
            "a refused create_vault must not create the directory"
        );
    }
}
