//! Configuration types for the Obsidian server.
//!
//! Follows a builder pattern for complex configuration with validation.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

/// Selects which write path serves a vault's mutations.
///
/// A **permanent per-vault** choice, not a cutover flag: `direct` and `git`
/// are two write mechanisms that coexist, one per vault. Per-vault by design —
/// the git substrate's working-tree-equals-HEAD invariant forbids mixing
/// within one vault (a direct write commits nothing, leaving the working tree
/// out of sync with the git tip), so a vault is one or the other end-to-end.
///
/// The default is `Direct`. The old variant name `legacy` is kept as a serde
/// alias so existing configs (`write_backend: legacy`) deserialize unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum WriteBackend {
    /// The non-git write path: `VaultManager` mutators write directly to the
    /// filesystem. The default. Accepts `legacy` as a serde alias.
    #[default]
    #[serde(alias = "legacy")]
    Direct,
    /// The git-native write substrate (`turbovault-git`). Requires the vault
    /// path to be a git repository.
    Git,
}

impl WriteBackend {
    /// The name config files use for this backend: `direct` or `git`.
    pub fn name(self) -> &'static str {
        match self {
            WriteBackend::Direct => "direct",
            WriteBackend::Git => "git",
        }
    }
}

/// turbovault-kdq: parse the backend out of a runtime registration parameter
/// (the `write_backend` MCP argument, the `--vault-write-backend` CLI flag).
/// Accepts exactly the serde spellings, `legacy` alias included, so a config
/// value and a wire value can never disagree.
impl std::str::FromStr for WriteBackend {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "direct" | "legacy" => Ok(Self::Direct),
            "git" => Ok(Self::Git),
            other => Err(Error::config_error(format!(
                "Unknown write_backend '{other}' (expected 'direct' or 'git')"
            ))),
        }
    }
}

/// How the git substrate merges a fan-out's wip branch back into main
/// (mirrors `turbovault_git::MergeStrategy` as a serializable config type so
/// `turbovault-core` doesn't pick up a git2/libgit2 dependency). The consumer
/// converts at the substrate boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum GitMergeStrategy {
    /// `git merge --no-ff` — preserves the wip branch's per-transaction
    /// commits with a merge commit on main. The default.
    #[default]
    MergeCommit,
    /// Advance main directly to the wip tip — errors if main advanced
    /// concurrently (caller falls back to `MergeCommit`).
    FastForward,
}

/// Commit identity for git-backed writes. Optional in the config; without
/// it commits are authored `TurboVault <turbovault@localhost>`, never as the
/// repository's `user.name`, so the agent's commits aren't taken for a
/// person's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GitAuthor {
    /// Author and committer name.
    pub name: String,
    /// Author and committer email.
    pub email: String,
}

/// Per-vault git substrate configuration. Only meaningful when
/// [`VaultConfig::write_backend`] is `Git`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct VaultGitConfig {
    /// The branch commits land on. A write is refused while another branch
    /// is checked out. `None` = whichever branch HEAD is on.
    #[serde(default)]
    pub branch: Option<String>,
    /// Commit author identity. `None` = `TurboVault <turbovault@localhost>`.
    #[serde(default)]
    pub author: Option<GitAuthor>,
    /// Default merge strategy for fan-out merge-back (`commit_transaction`).
    #[serde(default)]
    pub merge_strategy: GitMergeStrategy,
    /// turbovault-lri: when `false`, every git-backend mutation pre-checks
    /// each touched path against the worktree's `.gitignore` matcher and
    /// refuses the transaction (typed config error) if any path would be
    /// excluded. When `true` (the default), `.gitignore` is ignored and
    /// every requested path is committed — the original always-write
    /// behavior. Useful for vaults that gitignore `.obsidian/`, build
    /// artifacts, or per-user clutter and want a backstop against an MCP
    /// client accidentally committing them.
    #[serde(default = "default_include_ignored")]
    pub include_ignored: bool,
    /// turbovault-5nn: when `true`, every git-backend mutation MUST carry a
    /// caller-supplied commit message — a tool called without one (or with a
    /// blank/whitespace-only one) is refused loudly instead of falling back to
    /// the auto-derived subject (`write_note <path>`, etc.). Default `false`
    /// preserves the auto-derive behavior. Only meaningful on the git backend
    /// (the direct backend produces no commits, so a message is moot).
    #[serde(default)]
    pub require_commit_message: bool,
    /// Whether a write may commit a person's uncommitted edit to the note it
    /// writes, when the write's `expected_hash` names that edit (the hash
    /// `read_note` returned for it), so the write lands on top of it. The
    /// edit is committed on its own first, authored as the repository's
    /// `user.name` and `user.email`. `false` keeps 4.1's refusal: such a
    /// write is refused, and the person commits or discards the edit.
    #[serde(default = "default_commit_outside_edits")]
    pub commit_outside_edits: bool,
}

fn default_include_ignored() -> bool {
    true
}

fn default_commit_outside_edits() -> bool {
    true
}

// Manual `Default` so `VaultGitConfig::default().include_ignored == true`,
// matching the serde-default for that field (derive(Default) on a bool yields
// `false`, which would disagree with the missing-field deserialization).
impl Default for VaultGitConfig {
    fn default() -> Self {
        Self {
            branch: None,
            author: None,
            merge_strategy: GitMergeStrategy::default(),
            include_ignored: default_include_ignored(),
            require_commit_message: false,
            commit_outside_edits: default_commit_outside_edits(),
        }
    }
}

impl VaultGitConfig {
    /// Commit to `branch` rather than the checked-out one.
    pub fn with_branch(mut self, branch: impl Into<String>) -> Self {
        self.branch = Some(branch.into());
        self
    }

    /// Author commits as `author`.
    pub fn with_author(mut self, author: GitAuthor) -> Self {
        self.author = Some(author);
        self
    }

    /// Merge fanout branches back with `strategy`.
    pub fn with_merge_strategy(mut self, strategy: GitMergeStrategy) -> Self {
        self.merge_strategy = strategy;
        self
    }

    /// Whether gitignored paths may be written. See the field.
    pub fn with_include_ignored(mut self, include_ignored: bool) -> Self {
        self.include_ignored = include_ignored;
        self
    }

    /// Whether a write may commit a person's uncommitted edit it was based on.
    /// See the field.
    pub fn with_commit_outside_edits(mut self, allowed: bool) -> Self {
        self.commit_outside_edits = allowed;
        self
    }

    /// Whether every write must carry a commit message. See the field.
    pub fn with_require_commit_message(mut self, required: bool) -> Self {
        self.require_commit_message = required;
        self
    }
}

/// Configuration for a single vault
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct VaultConfig {
    /// Unique identifier for this vault
    pub name: String,
    /// Path to the vault directory
    pub path: PathBuf,
    /// Whether this configured vault is the one active at startup when the
    /// registry remembers no active vault that is still registered. Optional,
    /// default `false`; at most one configured vault may set it.
    #[serde(default)]
    pub is_default: bool,

    // Optional overrides of the server's settings, for this vault only (see
    // [`ServerConfig::for_vault`]).
    /// See [`ServerConfig::reconcile_external_changes`].
    #[serde(alias = "watch_for_changes")]
    pub reconcile_external_changes: Option<bool>,
    /// Replaces [`ServerConfig::max_file_size`].
    pub max_file_size: Option<u64>,
    /// Replaces [`ServerConfig::allowed_extensions`].
    pub allowed_extensions: Option<HashSet<String>>,
    /// Added to [`ServerConfig::excluded_paths`], never in place of it, so a
    /// vault can't unprotect `.obsidian` or `.git` by listing its own.
    pub excluded_paths: Option<HashSet<String>>,
    /// What TurboVault may do to this vault's notes: any of
    /// [`VAULT_OPERATIONS`]. `read` alone makes the vault read-only. Unset, or
    /// `all`, allows everything. Reading is always allowed. Written as one
    /// name (`allowed_operations: read`) or a list.
    #[serde(default, deserialize_with = "one_or_many")]
    pub allowed_operations: Option<HashSet<String>>,

    /// Write backend selection. Default `Direct` — a permanent per-vault
    /// choice (see [`WriteBackend`]).
    #[serde(default)]
    pub write_backend: WriteBackend,
    /// Git substrate settings. Only used when `write_backend == Git`.
    #[serde(default)]
    pub git: Option<VaultGitConfig>,
}

/// The names [`VaultConfig::allowed_operations`] accepts. `write` creates or
/// changes a note, `delete` removes one, `move` renames one, and `all`
/// allows everything. A move that also rewrites the links to the note needs
/// `write` for those.
pub const VAULT_OPERATIONS: [&str; 5] = ["read", "write", "delete", "move", "all"];

/// One name or a list of names, so `allowed_operations: read` reads like
/// `allowed_operations: [read]`.
fn one_or_many<'de, D>(deserializer: D) -> std::result::Result<Option<HashSet<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(HashSet<String>),
    }
    Ok(
        Option::<OneOrMany>::deserialize(deserializer)?.map(|names| match names {
            OneOrMany::One(name) => HashSet::from([name]),
            OneOrMany::Many(names) => names,
        }),
    )
}

impl VaultConfig {
    /// Create a new vault config with builder
    pub fn builder(name: impl Into<String>, path: impl Into<PathBuf>) -> VaultConfigBuilder {
        VaultConfigBuilder::new(name, path)
    }

    /// Whether [`Self::allowed_operations`] lets TurboVault do `operation`,
    /// one of [`VAULT_OPERATIONS`], to this vault's notes.
    pub fn permits(&self, operation: &str) -> bool {
        operation == "read"
            || self.allowed_operations.as_ref().is_none_or(|allowed| {
                allowed.iter().any(|name| {
                    name.eq_ignore_ascii_case("all") || name.eq_ignore_ascii_case(operation)
                })
            })
    }

    /// Refuse an `allowed_operations` name TurboVault doesn't know. A
    /// misspelling would otherwise go unnoticed, and leave a vault meant to
    /// be locked down open.
    pub fn validate_operations(&self) -> Result<()> {
        let Some(allowed) = &self.allowed_operations else {
            return Ok(());
        };
        let unknown: Vec<&str> = allowed
            .iter()
            .map(String::as_str)
            .filter(|name| {
                !VAULT_OPERATIONS
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(name))
            })
            .collect();
        if unknown.is_empty() {
            return Ok(());
        }
        Err(Error::config_error(format!(
            "vault '{}' has unknown allowed_operations: {}. Use any of {}",
            self.name,
            unknown.join(", "),
            VAULT_OPERATIONS.join(", ")
        )))
    }

    /// Validate the vault configuration: a name, known `allowed_operations`,
    /// and a folder that exists. A missing folder is refused rather than
    /// created, so a mistyped path can't quietly serve an empty vault.
    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty() {
            return Err(Error::config_error("Vault name cannot be empty"));
        }
        self.validate_operations()?;

        if !self.path.exists() {
            return Err(Error::config_error(format!(
                "the folder of vault '{}' does not exist: {}. Create the folder or correct the \
                 path; to make a new vault, call add_vault with create: true",
                self.name,
                self.path.display()
            )));
        }

        if !self.path.is_dir() {
            return Err(Error::config_error(format!(
                "Vault path is not a directory: {}",
                self.path.display()
            )));
        }

        Ok(())
    }
}

/// Builder for VaultConfig
pub struct VaultConfigBuilder {
    name: String,
    path: PathBuf,
    is_default: bool,
    reconcile_external_changes: Option<bool>,
    max_file_size: Option<u64>,
    allowed_extensions: Option<HashSet<String>>,
    excluded_paths: Option<HashSet<String>>,
    allowed_operations: Option<HashSet<String>>,
    write_backend: WriteBackend,
    git: Option<VaultGitConfig>,
}

impl VaultConfigBuilder {
    /// Create a new builder
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            is_default: false,
            reconcile_external_changes: None,
            max_file_size: None,
            allowed_extensions: None,
            excluded_paths: None,
            allowed_operations: None,
            write_backend: WriteBackend::default(),
            git: None,
        }
    }

    /// Mark as default vault
    pub fn as_default(mut self) -> Self {
        self.is_default = true;
        self
    }

    /// Set reconcile_external_changes
    pub fn reconcile_external_changes(mut self, watch: bool) -> Self {
        self.reconcile_external_changes = Some(watch);
        self
    }

    /// Select the write backend (GWS.11).
    pub fn write_backend(mut self, backend: WriteBackend) -> Self {
        self.write_backend = backend;
        self
    }

    /// Set the per-vault git substrate config (typically combined with
    /// `write_backend(WriteBackend::Git)`).
    pub fn git(mut self, git: VaultGitConfig) -> Self {
        self.git = Some(git);
        self
    }

    /// Build and validate
    pub fn build(self) -> Result<VaultConfig> {
        // Expand a leading `~` only. A runtime-registered vault's path comes
        // from a tool caller, and expanding `$VAR` here would read the
        // server's environment into it after the caller's own expansion
        // deliberately left it alone. Operator paths (`--vault`, the config
        // file) are fully expanded before they reach the builder.
        let expanded_path =
            PathBuf::from(shellexpand::tilde(&self.path.to_string_lossy()).as_ref());

        let config = VaultConfig {
            name: self.name,
            path: expanded_path,
            is_default: self.is_default,
            reconcile_external_changes: self.reconcile_external_changes,
            max_file_size: self.max_file_size,
            allowed_extensions: self.allowed_extensions,
            excluded_paths: self.excluded_paths,
            allowed_operations: self.allowed_operations,
            write_backend: self.write_backend,
            git: self.git,
        };
        config.validate()?;
        Ok(config)
    }
}

/// Global server configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ServerConfig {
    /// List of configured vaults
    pub vaults: Vec<VaultConfig>,
    /// Configuration profile name
    pub profile: String,

    // Core settings
    /// Keep derived state (link graph, note cache, search and similarity
    /// indexes, and the plugin change feed) in agreement with edits made
    /// outside this process, by comparing a `(size, mtime)` scan against what
    /// was last observed before serving any of them.
    ///
    /// On by default, and it should stay on for any vault a human or another
    /// tool also touches, which is nearly all of them. Turning it off is only
    /// sensible for a vault nothing else writes, and it trades tool answers
    /// that agree with each other for a scan that a debounce already keeps to a
    /// few percent of wall clock.
    ///
    /// Renamed from `watch_for_changes`, which described a filesystem watcher
    /// this never was (see `VaultManager::ensure_fresh` for why not). The old
    /// spelling still deserializes.
    #[serde(alias = "watch_for_changes")]
    pub reconcile_external_changes: bool,
    /// Largest file, in bytes, that's read, written or indexed. Default 10 MB.
    pub max_file_size: u64,
    /// File extensions, with the dot, that scans pick up: by default `.md`,
    /// `.txt`, `.canvas` and `.base`.
    pub allowed_extensions: HashSet<String>,
    /// Folder and file names that are never read or written, at any depth:
    /// by default `.obsidian`, `.git`, `node_modules` and `.DS_Store`.
    pub excluded_paths: HashSet<String>,
    /// Log level: `trace`, `debug`, `info`, `warn` or `error`.
    pub log_level: String,

    /// How long the audit trail keeps the note snapshots that rollback
    /// restores from. Unlimited unless set.
    #[serde(default)]
    pub snapshot_retention: SnapshotRetention,
}

/// How long the audit trail keeps note snapshots. A snapshot past either
/// limit is deleted, and an operation that needed it can no longer be rolled
/// back. Both limits are off by default, so nothing is ever deleted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SnapshotRetention {
    /// Keep at most this many snapshots, the most recently used.
    pub max_count: Option<usize>,
    /// Delete snapshots not used for this many days.
    pub max_age_days: Option<u32>,
}

impl SnapshotRetention {
    /// Whether either limit is set.
    pub fn is_limited(&self) -> bool {
        self.max_count.is_some() || self.max_age_days.is_some()
    }

    /// Keep at most `count` snapshots.
    pub fn with_max_count(mut self, count: usize) -> Self {
        self.max_count = Some(count);
        self
    }

    /// Delete snapshots not used for `days` days.
    pub fn with_max_age_days(mut self, days: u32) -> Self {
        self.max_age_days = Some(days);
        self
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            vaults: vec![],
            profile: "default".to_string(),
            reconcile_external_changes: true,
            max_file_size: 10 * 1024 * 1024, // 10MB
            allowed_extensions: [".md", ".txt", ".canvas", ".base"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            excluded_paths: [".obsidian", ".git", ".DS_Store", "node_modules"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            log_level: "INFO".to_string(),
            snapshot_retention: SnapshotRetention::default(),
        }
    }
}

impl ServerConfig {
    /// Create new configuration
    pub fn new() -> Self {
        Self::default()
    }

    /// The default configuration with `vaults` configured.
    pub fn with_vaults(vaults: Vec<VaultConfig>) -> Self {
        Self {
            vaults,
            ..Self::default()
        }
    }

    /// Validate configuration
    pub fn validate(&self) -> Result<()> {
        if self.vaults.is_empty() {
            return Err(Error::config_error("At least one vault must be configured"));
        }

        // Check unique vault names
        let names: HashSet<_> = self.vaults.iter().map(|v| &v.name).collect();
        if names.len() != self.vaults.len() {
            return Err(Error::config_error("Vault names must be unique"));
        }

        // Check unique default vaults
        let defaults: Vec<_> = self.vaults.iter().filter(|v| v.is_default).collect();
        if defaults.len() > 1 {
            return Err(Error::config_error("Only one vault can be default"));
        }

        // Validate each vault
        for vault in &self.vaults {
            vault.validate()?;
        }

        Ok(())
    }

    /// This server's settings for `vault`, with the vault's own overrides
    /// applied: `max_file_size`, `allowed_extensions` and
    /// `reconcile_external_changes` replace the server's, and
    /// `excluded_paths` adds to them.
    pub fn for_vault(&self, vault: &VaultConfig) -> ServerConfig {
        let mut config = self.clone();
        if let Some(reconcile) = vault.reconcile_external_changes {
            config.reconcile_external_changes = reconcile;
        }
        if let Some(max) = vault.max_file_size {
            config.max_file_size = max;
        }
        if let Some(extensions) = &vault.allowed_extensions {
            config.allowed_extensions = extensions.clone();
        }
        if let Some(excluded) = &vault.excluded_paths {
            config.excluded_paths.extend(excluded.iter().cloned());
        }
        config
    }

    /// Get default vault config
    pub fn default_vault(&self) -> Result<&VaultConfig> {
        self.vaults
            .iter()
            .find(|v| v.is_default)
            .or_else(|| self.vaults.first())
            .ok_or_else(|| Error::config_error("No default vault configured"))
    }

    /// Save vault configuration to file atomically (for persistence)
    pub async fn save_vaults(&self, path: &Path) -> Result<()> {
        let yaml = yaml_serde::to_string(&self.vaults)
            .map_err(|e| Error::config_error(format!("Failed to serialize vaults: {}", e)))?;
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || crate::write_atomic(&path, yaml.as_bytes()))
            .await
            .map_err(|e| Error::config_error(format!("Failed to save vaults: {e}")))?
            .map_err(|e| Error::config_error(format!("Failed to save vaults: {e}")))
    }

    /// Load vault configuration from file (bounded to 16 MiB)
    pub async fn load_vaults(path: &Path) -> Result<Vec<VaultConfig>> {
        const MAX_VAULTS_FILE_BYTES: u64 = 16 * 1024 * 1024;
        let path_owned = path.to_path_buf();
        let bytes = tokio::task::spawn_blocking(move || {
            match crate::safe_fs::read_regular_file(&path_owned, MAX_VAULTS_FILE_BYTES) {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        })
        .await
        .map_err(|e| Error::config_error(format!("Failed to load vaults: {e}")))?
        .map_err(|e| {
            Error::config_error(format!(
                "Failed to load vaults from {}: {}",
                path.display(),
                e
            ))
        })?;
        let Some(bytes) = bytes else {
            return Ok(Vec::new());
        };
        let content = String::from_utf8(bytes).map_err(|e| {
            Error::config_error(format!("Invalid vault configuration encoding: {e}"))
        })?;

        let vaults = yaml_serde::from_str(&content)
            .map_err(|e| Error::config_error(format!("Invalid vault configuration: {}", e)))?;

        Ok(vaults)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_vault_config_builder() {
        let temp = TempDir::new().unwrap();
        let vault = VaultConfig::builder("main", temp.path())
            .as_default()
            .reconcile_external_changes(true)
            .build();

        assert!(vault.is_ok());
        let v = vault.unwrap();
        assert_eq!(v.name, "main");
        assert!(v.is_default);
    }

    #[test]
    fn test_server_config_validation() {
        let mut config = ServerConfig::new();
        config.vaults.clear();
        assert!(config.validate().is_err());
    }

    fn vault_from_yaml(yaml: &str) -> VaultConfig {
        yaml_serde::from_str(yaml).unwrap()
    }

    /// A vault whose folder doesn't exist is refused, and the folder isn't
    /// created.
    #[test]
    fn a_missing_folder_is_refused_not_created() {
        let temp = TempDir::new().unwrap();
        let missing = temp.path().join("Notse");
        let error = VaultConfig::builder("notes", &missing)
            .build()
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("Notse") && error.contains("'notes'"),
            "{error}"
        );
        assert!(!missing.exists());
    }

    /// `is_default` is optional, as the documented examples write vaults.
    #[test]
    fn is_default_is_optional() {
        assert!(!vault_from_yaml("name: v\npath: /v\n").is_default);
        assert!(vault_from_yaml("name: v\npath: /v\nis_default: true\n").is_default);
    }

    /// `allowed_operations` reads as one name or a list, as the example
    /// config writes it both ways.
    #[test]
    fn allowed_operations_reads_one_name_or_a_list() {
        let one =
            vault_from_yaml("name: v\npath: /v\nis_default: true\nallowed_operations: read\n");
        assert!(one.permits("read"));
        assert!(!one.permits("write"));

        let all = vault_from_yaml("name: v\npath: /v\nis_default: true\nallowed_operations: all\n");
        assert!(all.permits("delete"));

        let list = vault_from_yaml(
            "name: v\npath: /v\nis_default: true\nallowed_operations: [read, write]\n",
        );
        assert!(list.permits("write"));
        assert!(!list.permits("delete"));

        let unset = vault_from_yaml("name: v\npath: /v\nis_default: true\n");
        assert!(unset.permits("move"));
    }

    /// A misspelled operation would otherwise be silently ignored, leaving
    /// a vault meant to be locked down open.
    #[test]
    fn allowed_operations_refuses_an_unknown_name() {
        let temp = TempDir::new().unwrap();
        let mut vault = VaultConfig::builder("v", temp.path()).build().unwrap();
        vault.allowed_operations = Some(["read".to_string(), "wirte".to_string()].into());
        let error = vault.validate().unwrap_err().to_string();
        assert!(error.contains("wirte"), "{error}");
    }

    /// A vault's own settings override the server's. Exclusions add to the
    /// server's, so a vault can't drop the protection of `.obsidian` or
    /// `.git` by listing its own.
    #[test]
    fn for_vault_applies_the_vaults_overrides() {
        let temp = TempDir::new().unwrap();
        let mut vault = VaultConfig::builder("v", temp.path()).build().unwrap();
        vault.max_file_size = Some(1024);
        vault.excluded_paths = Some(["private".to_string()].into());
        vault.allowed_extensions = Some([".md".to_string()].into());
        vault.reconcile_external_changes = Some(false);
        let server = ServerConfig::new();

        let merged = server.for_vault(&vault);

        assert_eq!(merged.max_file_size, 1024);
        assert!(merged.excluded_paths.contains("private"));
        assert!(merged.excluded_paths.contains(".obsidian"));
        assert_eq!(merged.allowed_extensions, [".md".to_string()].into());
        assert!(!merged.reconcile_external_changes);
    }

    // -------- GWS.11 write-backend + git config --------

    #[test]
    fn vault_config_defaults_to_direct_backend_and_no_git() {
        let temp = TempDir::new().unwrap();
        let v = VaultConfig::builder("main", temp.path()).build().unwrap();
        assert_eq!(v.write_backend, WriteBackend::Direct);
        assert!(v.git.is_none());
    }

    #[test]
    fn vault_config_builder_sets_git_backend() {
        let temp = TempDir::new().unwrap();
        let v = VaultConfig::builder("g", temp.path())
            .write_backend(WriteBackend::Git)
            .git(VaultGitConfig {
                branch: Some("main".to_string()),
                author: Some(GitAuthor {
                    name: "TurboVault".to_string(),
                    email: "tv@localhost".to_string(),
                }),
                merge_strategy: GitMergeStrategy::FastForward,
                include_ignored: false,
                require_commit_message: false,
                commit_outside_edits: true,
            })
            .build()
            .unwrap();
        assert_eq!(v.write_backend, WriteBackend::Git);
        let g = v.git.unwrap();
        assert_eq!(g.branch.as_deref(), Some("main"));
        assert_eq!(g.merge_strategy, GitMergeStrategy::FastForward);
        assert!(!g.include_ignored);
        assert_eq!(g.author.unwrap().email, "tv@localhost");
    }

    #[test]
    fn vault_config_yaml_roundtrip_with_git_section() {
        let temp = TempDir::new().unwrap();
        let v = VaultConfig::builder("g", temp.path())
            .write_backend(WriteBackend::Git)
            .git(VaultGitConfig::default())
            .build()
            .unwrap();
        let yaml = yaml_serde::to_string(&v).unwrap();
        let back: VaultConfig = yaml_serde::from_str(&yaml).unwrap();
        assert_eq!(back.write_backend, WriteBackend::Git);
        assert!(back.git.is_some());
        // VaultGitConfig defaults survive a roundtrip.
        let g = back.git.unwrap();
        assert_eq!(g.merge_strategy, GitMergeStrategy::MergeCommit);
        assert!(g.include_ignored, "include_ignored defaults to true");
    }

    #[test]
    fn vault_config_yaml_direct_omits_git_section() {
        let temp = TempDir::new().unwrap();
        let v = VaultConfig::builder("l", temp.path()).build().unwrap();
        let yaml = yaml_serde::to_string(&v).unwrap();
        // The roundtrip preserves the direct default + None git.
        let back: VaultConfig = yaml_serde::from_str(&yaml).unwrap();
        assert_eq!(back.write_backend, WriteBackend::Direct);
        assert!(back.git.is_none());
    }

    #[test]
    fn write_backend_serializes_lowercase() {
        let yaml = yaml_serde::to_string(&WriteBackend::Git).unwrap();
        assert!(yaml.contains("git"), "got: {yaml}");
        let yaml = yaml_serde::to_string(&WriteBackend::Direct).unwrap();
        assert!(yaml.contains("direct"), "got: {yaml}");
        // `legacy` is kept as a serde alias so pre-rename configs still load.
        let back: WriteBackend = yaml_serde::from_str("legacy\n").unwrap();
        assert_eq!(back, WriteBackend::Direct);
        let back: WriteBackend = yaml_serde::from_str("direct\n").unwrap();
        assert_eq!(back, WriteBackend::Direct);
    }

    #[test]
    fn merge_strategy_serializes_kebab_case() {
        let yaml = yaml_serde::to_string(&GitMergeStrategy::MergeCommit).unwrap();
        assert!(yaml.contains("merge-commit"), "got: {yaml}");
        let back: GitMergeStrategy = yaml_serde::from_str("fast-forward\n").unwrap();
        assert_eq!(back, GitMergeStrategy::FastForward);
    }
}
