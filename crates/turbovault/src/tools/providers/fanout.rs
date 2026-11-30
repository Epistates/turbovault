//! Git worktree fanout lifecycle tools.

use std::ops::Deref;

use super::super::*;

#[derive(Clone)]
pub(super) struct FanoutProvider(CoreToolHandler);

impl FanoutProvider {
    pub(super) fn new(core: CoreToolHandler) -> Self {
        Self(core)
    }

    /// A path for a fanout's scratch worktree: `worktree` inside a new
    /// directory only this user can enter, under the project's cache
    /// directory (the system temp directory without one). The worktree is a
    /// full copy of the vault, so its directory is created fresh, with an
    /// unguessable name, and fails rather than reuse anything already there.
    async fn scratch_path(&self) -> McpResult<PathBuf> {
        let parent = match self.persistent_cache.read().await.as_ref() {
            Some(cache) => cache.project_cache_dir().join("fanout"),
            None => std::env::temp_dir(),
        };
        tokio::task::spawn_blocking(move || create_private_scratch_dir(&parent))
            .await
            .map_err(|error| McpError::internal(error.to_string()))?
            .map(|dir| dir.join("worktree"))
            .map_err(|error| {
                McpError::internal(format!("cannot create a fanout scratch directory: {error}"))
            })
    }

    /// Remove the directory [`Self::scratch_path`] made for `worktree`,
    /// once the worktree inside it is gone.
    fn remove_scratch_dir(worktree: &Path) {
        if let Some(dir) = worktree.parent().filter(|dir| {
            dir.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("turbovault-fanout-"))
        }) {
            let _ = std::fs::remove_dir_all(worktree);
            if let Err(error) = std::fs::remove_dir(dir) {
                tracing::warn!(
                    "fanout scratch directory {} was not removed: {error}",
                    dir.display()
                );
            }
        }
    }

    fn parse_strategy(value: Option<&str>) -> McpResult<Option<GitMergeStrategy>> {
        match value {
            None => Ok(None),
            Some("merge-commit") | Some("merge_commit") => Ok(Some(GitMergeStrategy::MergeCommit)),
            Some("fast-forward") | Some("fast_forward") => Ok(Some(GitMergeStrategy::FastForward)),
            Some(other) => Err(McpError::invalid_params(format!(
                "invalid merge_strategy '{other}': use 'merge-commit' or 'fast-forward'"
            ))),
        }
    }

    fn configured_strategy(value: ConfigMergeStrategy) -> GitMergeStrategy {
        match value {
            ConfigMergeStrategy::MergeCommit => GitMergeStrategy::MergeCommit,
            ConfigMergeStrategy::FastForward => GitMergeStrategy::FastForward,
        }
    }

    async fn active_record(&self) -> Option<(String, ActiveFanoutRecord)> {
        let active = self.get_active_vault_name().await.ok()?;
        let fanouts = self.active_fanouts.read().await;
        if let Some(record) = fanouts.get(&active) {
            return Some((active, record.clone()));
        }
        fanouts.iter().find_map(|(base, record)| {
            (record.fanout_vault_name == active).then(|| (base.clone(), record.clone()))
        })
    }
}

impl Deref for FanoutProvider {
    type Target = CoreToolHandler;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Response payload for `fanout` (action `begin`).
#[derive(serde::Serialize, schemars::JsonSchema)]
struct FanoutBegun {
    fanout_id: String,
    base_vault: String,
    /// The vault to make active to work in the fanout.
    fanout_vault: String,
    worktree_path: PathBuf,
}

/// Response payload for `commit_fanout`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct FanoutCommitted {
    fanout_id: String,
    /// `null` when the fanout's work fast-forwarded.
    merge_commit: Option<String>,
    tip_before: String,
    tip_after: String,
}

/// Response payload for `abandon_fanout`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct FanoutAbandoned {
    /// Whether there was a fanout to abandon.
    was_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fanout_id: Option<String>,
}

/// Response payload for `list_orphan_fanouts`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct OrphanFanouts {
    count: usize,
    orphans: Vec<OrphanFanoutEntry>,
}

/// What `fanout` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FanoutAction {
    Begin,
    Commit,
    Abandon,
}

/// What `fanout` returns, by action.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[allow(dead_code)]
enum FanoutOutcome {
    Begun(FanoutBegun),
    Committed(FanoutCommitted),
    Abandoned(FanoutAbandoned),
}

#[turbomcp::server(name = "obsidian-vault", version = env!("CARGO_PKG_VERSION"))]
impl FanoutProvider {
    #[tool(
        description = "Work in a private Git worktree of the vault, then merge it back or throw it away. `begin`: open the worktree, registered as its own vault, so a long piece of work can be written there without touching the vault; switch to it with set_active_vault or name it in `vault`. `commit`: merge the fanout's work back into its base vault, then remove the worktree and unregister it; if the merge can't land (a conflict, a base vault with uncommitted changes in the way, or `fast-forward` after the base moved), the fanout stays open with its work, to retry or abandon. `abandon`: remove the worktree and everything written there, leaving the base vault unchanged; does nothing if no fanout is active. `commit` and `abandon` work from the base vault or the fanout itself. Git-backed vaults only; for a few files at once, batch_execute is simpler.",
        title = "Fanout",
        tags = ["write", "git"],
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        output_schema = StandardResponse<FanoutOutcome>,
    )]
    async fn fanout(
        &self,
        #[description("`begin`, `commit` or `abandon`.")] action: FanoutAction,
        #[description(
            "`merge-commit` records a merge commit; `fast-forward` moves the base branch to the fanout's tip and fails if the base moved meanwhile. Used by `commit` (checked by `begin`). Default the vault's git.merge_strategy, else `merge-commit`."
        )]
        merge_strategy: Option<String>,
        #[description(
            "With `commit`: message for the merge commit. A message naming the fanout is used when omitted."
        )]
        commit_message: Option<String>,
    ) -> McpResult<serde_json::Value> {
        match action {
            FanoutAction::Begin => self.fanout_begin(merge_strategy).await,
            FanoutAction::Commit => self.fanout_commit(merge_strategy, commit_message).await,
            FanoutAction::Abandon => self.fanout_abandon().await,
        }
    }

    #[tool(
        description = "List fanout worktrees left behind by a server session that ended before committing or abandoning them. Their work is kept on the `wip/<id>` branch each one names; a person can merge it with `git merge`, or remove it with `git worktree remove` and `git branch -D`.",
        title = "List Orphan Fanouts",
        tags = ["read", "git"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<OrphanFanouts>,
    )]
    async fn list_orphan_fanouts(
        &self,
        #[description("Only this vault's orphans, by name. Omit to check every Git-backed vault.")]
        vault: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let orphans = self
            .scan_orphan_fanouts(vault.as_deref())
            .await
            .map_err(|error| McpError::internal(error.to_string()))?;
        StandardResponse::new(
            self.get_active_vault_name().await.unwrap_or_default(),
            "list_orphan_fanouts",
            OrphanFanouts {
                count: orphans.len(),
                orphans,
            },
        )
        .to_json()
    }
}

impl FanoutProvider {
    async fn fanout_begin(&self, merge_strategy: Option<String>) -> McpResult<serde_json::Value> {
        let base_vault = self.get_active_vault_name().await?;
        let base_config = self.call_vault_config().await?;
        if base_config.write_backend != WriteBackend::Git {
            return Err(McpError::unavailable(
                "fanouts require write_backend=git; this vault writes files directly".to_string(),
            ));
        }
        Self::parse_strategy(merge_strategy.as_deref())?;
        {
            let fanouts = self.active_fanouts.read().await;
            if fanouts.contains_key(&base_vault)
                || fanouts
                    .values()
                    .any(|record| record.fanout_vault_name == base_vault)
            {
                return Err(McpError::invalid_params(
                    "the active vault already participates in a fanout".to_string(),
                ));
            }
        }

        let fanout_id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        let scratch_path = self.scratch_path().await?;
        let locks = self.get_or_init_git_locks(&base_vault).await;
        let repo_path = base_config.path.clone();
        let scratch_for_task = scratch_path.clone();
        let id_for_task = fanout_id.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let repo = VaultRepo::open_with_locks(&repo_path, locks)
                .map_err(|error| McpError::internal(error.to_string()))?;
            repo.open_fanout_worktree(&id_for_task, &scratch_for_task)
                .map_err(|error| McpError::internal(error.to_string()))
        })
        .await
        .map_err(|error| McpError::internal(error.to_string()))?;
        let info = match opened {
            Ok(info) => info,
            Err(error) => {
                Self::remove_scratch_dir(&scratch_path);
                return Err(error);
            }
        };

        let fanout_vault = format!("{base_vault}-fanout-{fanout_id}");
        let mut builder =
            VaultConfig::builder(&fanout_vault, &scratch_path).write_backend(WriteBackend::Git);
        // The fanout's commits are authored as the base vault's are. Its
        // branch is its own `wip/<id>`, whatever the base vault's git.branch.
        if let Some(author) = base_config.git.as_ref().and_then(|git| git.author.clone()) {
            builder =
                builder.git(turbovault_core::config::VaultGitConfig::default().with_author(author));
        }
        let mut config = builder.build().map_err(to_mcp_error)?;
        // The fanout is a checkout of the base vault, so it is held to the
        // base vault's settings: what it may do, what it may not reach, and
        // how large a file may be.
        config.allowed_operations = base_config.allowed_operations.clone();
        config.excluded_paths = base_config.excluded_paths.clone();
        config.allowed_extensions = base_config.allowed_extensions.clone();
        config.max_file_size = base_config.max_file_size;
        self.multi_vault_mgr
            .add_vault(config)
            .await
            .map_err(|error| McpError::internal(error.to_string()))?;
        self.active_fanouts.write().await.insert(
            base_vault.clone(),
            ActiveFanoutRecord {
                fanout_id: fanout_id.clone(),
                info,
                fanout_vault_name: fanout_vault.clone(),
            },
        );

        StandardResponse::new(
            &base_vault,
            "fanout",
            FanoutBegun {
                fanout_id,
                base_vault: base_vault.clone(),
                fanout_vault,
                worktree_path: scratch_path,
            },
        )
        .with_next_steps(&["set_active_vault", "fanout", "fanout"])
        .to_json()
    }

    /// Refuse to merge a fanout whose changes the base vault's own rules
    /// wouldn't let a write make: a file changed, moved or deleted under an
    /// immutable folder, the conventions note, or a protected path. The
    /// fanout works in a vault of its own, so its writes were checked
    /// against that vault's rules, not necessarily the base vault's; the
    /// merge is where they reach the base vault.
    async fn check_fanout_under_rules(
        &self,
        base_vault: &str,
        repo_path: &Path,
        locks: &Arc<CommitLocks>,
        info: &FanoutInfo,
    ) -> McpResult<()> {
        let manager = self.activate_vault_manager(base_vault).await?;
        let (repo_path, locks, info) = (repo_path.to_path_buf(), Arc::clone(locks), info.clone());
        let changes = tokio::task::spawn_blocking(move || {
            VaultRepo::open_with_locks(&repo_path, locks)?.fanout_changes(&info)
        })
        .await
        .map_err(|error| McpError::internal(error.to_string()))?
        .map_err(|error| McpError::internal(error.to_string()))?;
        let mut plan = turbovault_core::ChangePlan::new("fanout merge");
        for (path, change) in changes {
            plan = match change {
                turbovault_tools::GitPathChange::Added => plan.create(path, Vec::new()),
                turbovault_tools::GitPathChange::Modified => plan.upsert(path, Vec::new()),
                turbovault_tools::GitPathChange::Deleted => plan.remove(path),
            };
        }
        // The fanout stays open, so the change can be undone in it.
        manager.check_under_rules(&plan).map_err(to_mcp_error)
    }

    async fn fanout_commit(
        &self,
        merge_strategy: Option<String>,
        commit_message: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let (base_vault, record) = self.active_record().await.ok_or_else(|| {
            McpError::invalid_params(
                "no active fanout; call fanout with action `begin` first".to_string(),
            )
        })?;
        let base_config = self
            .multi_vault_mgr
            .get_vault_config(&base_vault)
            .await
            .map_err(|error| McpError::internal(error.to_string()))?;
        let strategy = Self::parse_strategy(merge_strategy.as_deref())?.unwrap_or_else(|| {
            base_config
                .git
                .as_ref()
                .map(|git| Self::configured_strategy(git.merge_strategy))
                .unwrap_or(GitMergeStrategy::MergeCommit)
        });
        let locks = self.get_or_init_git_locks(&base_vault).await;
        let path = base_config.path.clone();
        let info = record.info.clone();
        self.check_fanout_under_rules(&base_vault, &path, &locks, &info)
            .await?;
        let worktree = info.worktree_path.clone();
        let author = base_config.git.as_ref().and_then(|git| git.author.clone());
        let result = tokio::task::spawn_blocking(move || {
            let mut repo = VaultRepo::open_with_locks(&path, locks)
                .map_err(|error| McpError::internal(error.to_string()))?;
            if let Some(author) = author {
                repo = repo.with_author(author.name, author.email);
            }
            repo.merge_fanout_back(&info, strategy, commit_message.as_deref())
                .map_err(|error| McpError::internal(error.to_string()))
        })
        .await
        .map_err(|error| McpError::internal(error.to_string()))??;
        // The merge landed and merge_fanout_back removed the worktree; its
        // private directory goes with it. A merge that didn't land returned
        // above and keeps the fanout open.
        Self::remove_scratch_dir(&worktree);

        let _ = self
            .multi_vault_mgr
            .remove_vault(&record.fanout_vault_name)
            .await;
        self.active_fanouts.write().await.remove(&base_vault);
        StandardResponse::new(
            base_vault,
            "fanout",
            FanoutCommitted {
                fanout_id: record.fanout_id,
                merge_commit: result.merge_commit.map(|oid| oid.to_string()),
                tip_before: result.tip_before.to_string(),
                tip_after: result.tip_after.to_string(),
            },
        )
        .with_next_step("vault_health")
        .to_json()
    }

    async fn fanout_abandon(&self) -> McpResult<serde_json::Value> {
        let Some((base_vault, record)) = self.active_record().await else {
            return StandardResponse::new(
                self.get_active_vault_name().await.unwrap_or_default(),
                "fanout",
                FanoutAbandoned {
                    was_active: false,
                    fanout_id: None,
                },
            )
            .to_json();
        };
        let config = self
            .multi_vault_mgr
            .get_vault_config(&base_vault)
            .await
            .map_err(|error| McpError::internal(error.to_string()))?;
        let locks = self.get_or_init_git_locks(&base_vault).await;
        let path = config.path.clone();
        let info = record.info.clone();
        let worktree = info.worktree_path.clone();
        tokio::task::spawn_blocking(move || {
            let repo = VaultRepo::open_with_locks(&path, locks)
                .map_err(|error| McpError::internal(error.to_string()))?;
            repo.abandon_fanout_by_info(&info)
                .map_err(|error| McpError::internal(error.to_string()))
        })
        .await
        .map_err(|error| McpError::internal(error.to_string()))??;
        Self::remove_scratch_dir(&worktree);
        let _ = self
            .multi_vault_mgr
            .remove_vault(&record.fanout_vault_name)
            .await;
        self.active_fanouts.write().await.remove(&base_vault);
        StandardResponse::new(
            base_vault,
            "fanout",
            FanoutAbandoned {
                was_active: true,
                fanout_id: Some(record.fanout_id),
            },
        )
        .to_json()
    }
}

/// Create a new directory under `parent` that only this user can enter, with
/// a random name, failing if anything already has that name.
fn create_private_scratch_dir(parent: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(parent)?;
    let dir = parent.join(format!(
        "turbovault-fanout-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    Ok(dir)
}
