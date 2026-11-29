//! Undo on a Git-backed vault, from its history.
//!
//! A Git vault keeps no audit log beside the repository: every write is a
//! commit, so the branch's history is the record of what changed. An
//! operation id is a commit id. These tools back `audit_log`,
//! `rollback_preview`, `rollback_note` and `diff_notes` on such a vault, so
//! an agent with no shell can see and undo what was done.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use turbovault_audit::OperationType;
use turbovault_core::prelude::*;
use turbovault_git::{HistoryEntry, PathChange, VaultRepo};
use turbovault_vault::VaultManager;

/// One commit on a Git vault's branch, as `audit_log` lists it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GitHistoryEntry {
    /// The commit id: the operation id `rollback_note`, `rollback_preview`
    /// and `diff_notes` take.
    pub id: String,
    /// When it was made, RFC 3339 in UTC.
    pub timestamp: String,
    /// The first line of the commit message.
    pub message: String,
    /// Who made it, as `name <email>`.
    pub author: String,
    /// The batch it was, when it was one (`transaction_id` from
    /// batch_execute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    /// The files it changed.
    pub files: Vec<GitFileChange>,
}

/// A file one commit changed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GitFileChange {
    /// Vault-relative path.
    pub path: String,
    /// `added`, `modified` or `deleted`.
    pub change: String,
}

/// The summary of a Git vault's history (`audit_log` with `summary: true`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GitHistorySummary {
    /// Commits on the branch.
    pub commits: usize,
    /// When the first one was made, if any.
    pub oldest_entry: Option<String>,
    /// When the last one was made, if any.
    pub newest_entry: Option<String>,
}

/// What rolling back one commit would do (`rollback_preview`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GitRollbackPreview {
    /// The commit it would undo.
    pub operation_id: String,
    /// That commit's message.
    pub message: String,
    /// Each file the commit changed, and what undoing it does there.
    pub files: Vec<GitRollbackFile>,
    /// Why the rollback can't go ahead as is.
    pub warnings: Vec<String>,
}

/// What rolling back a commit does to one file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GitRollbackFile {
    /// Vault-relative path.
    pub path: String,
    /// What the commit did to it: `added`, `modified` or `deleted`.
    pub change: String,
    /// What the rollback does: `restore` (put the earlier content back),
    /// `recreate` (bring a deleted note back), `delete` (remove a note the
    /// commit added), or `none` (it already holds that).
    pub action: String,
    /// A later commit changed it too; rolling back discards that change, so
    /// it needs force.
    pub changed_since: bool,
    /// Unified diff from the file now to what the rollback leaves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_preview: Option<String>,
}

/// What `rollback_note` did on a Git vault.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GitRollbackResult {
    /// The commit that was undone.
    pub operation_id: String,
    /// The new commit that undid it, which can itself be rolled back; `null`
    /// when every file already held what the rollback would put back.
    pub commit: Option<String>,
    /// The files it changed.
    pub paths: Vec<String>,
    /// What it did, in words.
    pub action_taken: String,
}

/// History-backed undo for one Git vault.
pub struct GitHistoryTools {
    manager: Arc<VaultManager>,
}

impl GitHistoryTools {
    /// Undo tools over `manager`'s vault, which must be Git-backed.
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Run `f` on the vault's repository, on the blocking pool.
    async fn with_repo<T: Send + 'static>(
        &self,
        f: impl FnOnce(&VaultRepo) -> turbovault_git::Result<T> + Send + 'static,
    ) -> Result<T> {
        let path: PathBuf = self.manager.vault_path().clone();
        tokio::task::spawn_blocking(move || {
            let repo = VaultRepo::open(&path).map_err(git_error)?;
            f(&repo).map_err(git_error)
        })
        .await
        .map_err(|e| Error::other(format!("git history task failed: {e}")))?
    }

    /// The branch's commits, newest first, up to `limit`: only those that
    /// changed a path containing `path`, changed a file in the way
    /// `operation` names, or were the batch `transaction_id`, when given.
    /// On Git, `CREATE`, `UPDATE` and `DELETE` match a commit that added,
    /// modified or deleted a file, `MOVE` one that did both of the first and
    /// last, and `ROLLBACK` one that `rollback_note` made.
    pub async fn log(
        &self,
        path: Option<String>,
        operation: Option<OperationType>,
        transaction_id: Option<String>,
        limit: usize,
    ) -> Result<Vec<GitHistoryEntry>> {
        let entries = self
            .with_repo(move |repo| {
                repo.history(limit, |entry| {
                    path.as_deref()
                        .is_none_or(|path| entry.files.iter().any(|(p, _)| p.contains(path)))
                        && operation
                            .as_ref()
                            .is_none_or(|operation| matches_operation(entry, operation))
                        && transaction_id
                            .as_deref()
                            .is_none_or(|id| transaction_of(entry).as_deref() == Some(id))
                })
            })
            .await?;
        Ok(entries.iter().map(to_wire).collect())
    }

    /// How many commits the branch has, and when the first and last were made.
    pub async fn summary(&self) -> Result<GitHistorySummary> {
        let entries = self
            .with_repo(|repo| repo.history(usize::MAX, |_| true))
            .await?;
        Ok(GitHistorySummary {
            commits: entries.len(),
            oldest_entry: entries.last().map(|e| timestamp(e.time)),
            newest_entry: entries.first().map(|e| timestamp(e.time)),
        })
    }

    /// The commit `id` names: a commit id (full or abbreviated), or the
    /// `transaction_id` of a batch.
    async fn entry(&self, id: &str) -> Result<HistoryEntry> {
        let id = id.to_string();
        self.with_repo(move |repo| match repo.resolve_operation(&id) {
            Ok(commit) => repo.history_entry(commit),
            Err(not_found) => repo
                .history(1, |entry| {
                    transaction_of(entry).as_deref() == Some(id.as_str())
                })?
                .pop()
                .ok_or(not_found),
        })
        .await
    }

    /// What rolling back the commit `id` would do, without doing it.
    pub async fn preview(&self, id: &str) -> Result<GitRollbackPreview> {
        let entry = self.entry(id).await?;
        let (files, warnings) = self
            .with_repo(move |repo| {
                let changed = repo.changed_since(&entry)?;
                let head = repo.head_oid();
                let mut files = Vec::new();
                for (path, change) in &entry.files {
                    let before = match entry.parent {
                        Some(parent) => repo.read_at(parent, path)?,
                        None => None,
                    };
                    let now = match head {
                        Some(head) => repo.read_at(head, path)?,
                        None => None,
                    };
                    let action = match (&now, &before) {
                        (now, before) if now == before => "none",
                        (Some(_), Some(_)) => "restore",
                        (None, Some(_)) => "recreate",
                        (Some(_), None) => "delete",
                        (None, None) => "none",
                    };
                    let diff_preview = (now != before).then(|| {
                        let text = |bytes: &Option<Vec<u8>>| {
                            String::from_utf8_lossy(bytes.as_deref().unwrap_or_default())
                                .into_owned()
                        };
                        let (now, before) = (text(&now), text(&before));
                        similar::TextDiff::from_lines(&now, &before)
                            .unified_diff()
                            .header("current", "rollback-target")
                            .context_radius(3)
                            .to_string()
                    });
                    files.push(GitRollbackFile {
                        path: path.clone(),
                        change: change_name(*change).to_string(),
                        action: action.to_string(),
                        changed_since: changed.contains(path),
                        diff_preview,
                    });
                }
                let warnings = if changed.is_empty() {
                    Vec::new()
                } else {
                    vec![format!(
                        "{} changed since this commit; rolling back would discard that, so it needs force",
                        changed.join(", ")
                    )]
                };
                Ok((files, warnings))
            })
            .await?;
        let entry = self.entry(id).await?;
        Ok(GitRollbackPreview {
            operation_id: entry.commit.to_string(),
            message: entry.summary().to_string(),
            files,
            warnings,
        })
    }

    /// Undo the commit `id` as a new commit: every file it changed goes back
    /// to what it held before it. Unless `force` is set, refuses when a later
    /// commit changed one of those files, since undoing would discard that.
    pub async fn rollback(&self, id: &str, force: bool) -> Result<GitRollbackResult> {
        let entry = self.entry(id).await?;
        let operation_id = entry.commit.to_string();
        let short = &operation_id[..7];
        let message = format!("Roll back {short} ({})", entry.summary());
        let for_plan = entry.clone();
        let (changed, plan) = self
            .with_repo(move |repo| {
                let changed = repo.changed_since(&for_plan)?;
                let plan = repo.build_revert_changeset(&for_plan, message)?;
                Ok((changed, plan))
            })
            .await?;
        if !force && !changed.is_empty() {
            return Err(Error::concurrency_error(format!(
                "{} changed since commit {short}, so rolling it back would discard that. \
                 Check rollback_preview, then roll back with force to discard it anyway.",
                changed.join(", ")
            )));
        }
        let Some(plan) = plan else {
            return Ok(GitRollbackResult {
                operation_id,
                commit: None,
                paths: Vec::new(),
                action_taken: "Every file already holds what the rollback would put back, \
                               no action taken"
                    .to_string(),
            });
        };
        let paths = plan.touched_paths();
        let outcome = self.manager.apply_changes(&plan).await?.into_result()?;
        Ok(GitRollbackResult {
            action_taken: format!(
                "Rolled back commit {short}, restoring {} file{}",
                paths.len(),
                if paths.len() == 1 { "" } else { "s" }
            ),
            operation_id,
            commit: outcome.commit,
            paths,
        })
    }

    /// `path`'s content before the commit `id`, for `diff_notes`; `None`
    /// when it didn't exist then. Errors when the commit didn't change it.
    pub async fn content_before(&self, id: &str, path: &str) -> Result<Option<String>> {
        let entry = self.entry(id).await?;
        if !entry.files.iter().any(|(p, _)| p == path) {
            return Err(Error::not_found(format!(
                "commit {} didn't change {path}. Use audit_log with path to find one that did",
                &entry.commit.to_string()[..7]
            )));
        }
        let (parent, path) = (entry.parent, path.to_string());
        let before = self
            .with_repo(move |repo| match parent {
                Some(parent) => repo.read_at(parent, &path),
                None => Ok(None),
            })
            .await?;
        Ok(before.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// The trailer naming the batch a commit was, when it was one.
const TRANSACTION_TRAILER: &str = "TurboVault-Transaction:";

/// The batch `entry` was, from its message's trailer.
fn transaction_of(entry: &HistoryEntry) -> Option<String> {
    entry.message.lines().rev().find_map(|line| {
        line.strip_prefix(TRANSACTION_TRAILER)
            .map(|id| id.trim().to_string())
    })
}

fn matches_operation(entry: &HistoryEntry, operation: &OperationType) -> bool {
    let has = |kind: PathChange| entry.files.iter().any(|(_, change)| *change == kind);
    match operation {
        OperationType::Create => has(PathChange::Added),
        OperationType::Update => has(PathChange::Modified),
        OperationType::Delete => has(PathChange::Deleted),
        OperationType::Move => has(PathChange::Added) && has(PathChange::Deleted),
        OperationType::Rollback => entry.summary().starts_with("Roll back "),
    }
}

fn change_name(change: PathChange) -> &'static str {
    match change {
        PathChange::Added => "added",
        PathChange::Modified => "modified",
        PathChange::Deleted => "deleted",
    }
}

fn timestamp(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .unwrap_or_default()
        .to_rfc3339()
}

fn to_wire(entry: &HistoryEntry) -> GitHistoryEntry {
    GitHistoryEntry {
        id: entry.commit.to_string(),
        timestamp: timestamp(entry.time),
        message: entry.summary().to_string(),
        author: format!("{} <{}>", entry.author_name, entry.author_email),
        transaction_id: transaction_of(entry),
        files: entry
            .files
            .iter()
            .map(|(path, change)| GitFileChange {
                path: path.clone(),
                change: change_name(*change).to_string(),
            })
            .collect(),
    }
}

/// A substrate error in the core error space: a missing commit stays a
/// not-found, everything else is reported as it is.
fn git_error(error: turbovault_git::Error) -> Error {
    match error {
        turbovault_git::Error::Core(core) => core,
        other => Error::other(format!("git history: {other}")),
    }
}
