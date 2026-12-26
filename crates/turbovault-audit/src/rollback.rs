//! Rollback engine for restoring notes to previous states

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use turbovault_core::error::Error;
use turbovault_core::{PathValidator, Result};

use crate::log::{AuditEntry, AuditLog, OperationType};
use crate::snapshot::{DEFAULT_READ_LIMIT, SnapshotStore};

/// Preview of what a rollback would do
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RollbackPreview {
    /// The audit entry the rollback would undo.
    pub operation_id: String,
    /// Vault-relative path of the note it would change.
    pub path: String,
    /// What the entry recorded doing.
    pub operation: OperationType,
    /// Whether the note exists now.
    pub current_exists: bool,
    /// The note's content hash now, if it exists.
    pub current_hash: Option<String>,
    /// The content hash the note would have after the rollback, if known.
    pub rollback_to_hash: Option<String>,
    /// The rollback would recreate a note that's gone.
    pub would_create: bool,
    /// The rollback would delete the note (undoing a create).
    pub would_delete: bool,
    /// The rollback would replace the note's current content.
    pub would_modify: bool,
    /// Unified diff from the current content to the restored content, when
    /// the rollback would modify the note.
    pub diff_preview: Option<String>,
    /// Why the rollback can't go ahead as is, or what it would overwrite.
    pub warnings: Vec<String>,
}

/// Result of a rollback execution
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RollbackResult {
    /// The audit entry that was undone.
    pub operation_id: String,
    /// Vault-relative path of the note that changed.
    pub path: String,
    /// Whether the rollback was applied.
    pub success: bool,
    /// What the rollback did, in words.
    pub action_taken: String,
    /// The audit entry recording the rollback, which can itself be rolled
    /// back.
    pub audit_entry_id: String,
}

/// Engine for previewing and executing rollbacks
pub struct RollbackEngine {
    audit_log: Arc<AuditLog>,
    snapshot_store: Arc<SnapshotStore>,
    read_limit: u64,
}

impl RollbackEngine {
    /// An engine that reads entries from `audit_log` and content from
    /// `snapshot_store`.
    pub fn new(audit_log: Arc<AuditLog>, snapshot_store: Arc<SnapshotStore>) -> Self {
        Self {
            audit_log,
            snapshot_store,
            read_limit: DEFAULT_READ_LIMIT,
        }
    }

    /// Refuse to read a note longer than `limit` bytes ([`DEFAULT_READ_LIMIT`]
    /// unless set), with [`Error::FileTooLarge`]. A server passes its write
    /// plan budget, which is what a change reads back for undo data, so a
    /// note the vault could write is a note a rollback can check. The
    /// snapshots a rollback restores have their own limit
    /// ([`SnapshotStore::with_read_limit`]).
    pub fn with_read_limit(mut self, limit: u64) -> Self {
        self.read_limit = limit;
        self
    }

    /// Preview what a rollback would change (dry run)
    pub async fn preview(&self, operation_id: &str, vault_path: &Path) -> Result<RollbackPreview> {
        let entry = self
            .audit_log
            .get_entry(operation_id)
            .await?
            .ok_or_else(|| Error::not_found(format!("Audit entry not found: {}", operation_id)))?;

        let current = read_in_vault(vault_path, &entry.path, self.read_limit).await?;
        let current_exists = current.is_some();
        let current_hash = current.as_deref().map(turbovault_core::compute_hash_bytes);

        let mut warnings = Vec::new();

        let (would_create, would_delete, would_modify) = match entry.operation {
            OperationType::Create => {
                // Rolling back a create = deleting the file
                if !current_exists {
                    warnings.push("File no longer exists — nothing to roll back".to_string());
                }
                (false, current_exists, false)
            }
            OperationType::Update => {
                // Rolling back an update = restoring previous content
                if entry.before_snapshot_id.is_none() {
                    warnings.push(
                        "No before-snapshot stored — cannot restore previous content".to_string(),
                    );
                } else if !current_exists {
                    warnings.push("File no longer exists — rollback would recreate it".to_string());
                }
                (
                    !current_exists && entry.before_snapshot_id.is_some(),
                    false,
                    current_exists && entry.before_snapshot_id.is_some(),
                )
            }
            OperationType::Delete => {
                // Rolling back a delete = recreating the file
                if entry.before_snapshot_id.is_none() {
                    warnings.push(
                        "No before-snapshot stored — cannot restore deleted content".to_string(),
                    );
                }
                if current_exists {
                    warnings.push(
                        "File already exists at this path — rollback would overwrite".to_string(),
                    );
                }
                (
                    !current_exists && entry.before_snapshot_id.is_some(),
                    false,
                    current_exists && entry.before_snapshot_id.is_some(),
                )
            }
            OperationType::Move if entry.new_path.is_none() => {
                warnings.push(
                    "This MOVE was recorded without where the note went, so it can't be moved back"
                        .to_string(),
                );
                (false, false, false)
            }
            OperationType::Move => {
                // Moved back: the note leaves its new path and reappears at
                // the one it came from.
                let new_path = entry.new_path.as_deref().unwrap_or_default();
                let at_new = read_in_vault(vault_path, new_path, self.read_limit).await?;
                if at_new.is_none() {
                    warnings.push(format!(
                        "Nothing is at {new_path} now, where the note was moved; nothing to move back"
                    ));
                }
                if current_exists {
                    warnings.push(format!(
                        "A note is at {} again; moving back would replace it, so it needs force",
                        entry.path
                    ));
                }
                (at_new.is_some(), at_new.is_some(), false)
            }
            OperationType::Rollback => match target_state(&entry) {
                Ok(Target::Absent) => (false, current_exists, false),
                Ok(Target::Snapshot(_)) => (!current_exists, false, current_exists),
                Err(_) => {
                    warnings.push(
                        "Cannot roll back a rollback recorded without the content it replaced"
                            .to_string(),
                    );
                    (false, false, false)
                }
            },
        };
        if let Some(change) = changed_since(&entry, current.as_deref()) {
            warnings.push(format!(
                "File {change} since this operation; rolling back would discard that, \
                 so it needs force"
            ));
        }

        // Build diff preview if we're modifying
        let diff_preview = match (&entry.before_snapshot_id, &current) {
            (Some(before_id), Some(current)) if would_modify => {
                match self.snapshot_store.retrieve(before_id).await {
                    Ok(before_content) => std::str::from_utf8(current).ok().map(|current| {
                        // Use similar for a basic diff preview
                        similar::TextDiff::from_lines(current, &before_content)
                            .unified_diff()
                            .header("current", "rollback-target")
                            .context_radius(3)
                            .to_string()
                    }),
                    Err(error @ Error::FileTooLarge { .. }) => {
                        return Err(snapshot_too_large(&entry.path, error));
                    }
                    Err(_) => None,
                }
            }
            _ => None,
        };

        Ok(RollbackPreview {
            operation_id: operation_id.to_string(),
            path: entry.path,
            operation: entry.operation,
            current_exists,
            current_hash,
            rollback_to_hash: entry.before_hash,
            would_create,
            would_delete,
            would_modify,
            diff_preview,
            warnings,
        })
    }

    /// Work out what rolling back `operation_id` does, checked against the
    /// file as it is now. Unless `force` is set, a file that no longer holds
    /// what the operation left behind is refused, since rolling it back
    /// would discard whatever changed it since.
    pub async fn plan(
        &self,
        operation_id: &str,
        vault_path: &Path,
        force: bool,
    ) -> Result<RollbackPlan> {
        let entry = self
            .audit_log
            .get_entry(operation_id)
            .await?
            .ok_or_else(|| Error::not_found(format!("Audit entry not found: {}", operation_id)))?;

        let restore_snapshot_id = match target_state(&entry)? {
            Target::Absent => None,
            Target::Snapshot(id) => Some(id),
        };
        let restore = match &restore_snapshot_id {
            Some(id) => Some(
                self.snapshot_store
                    .retrieve(id)
                    .await
                    .map_err(|error| snapshot_too_large(&entry.path, error))?,
            ),
            None => None,
        };
        let current = read_in_vault(vault_path, &entry.path, self.read_limit).await?;

        if !force && let Some(change) = changed_since(&entry, current.as_deref()) {
            return Err(Error::concurrency_error(format!(
                "'{}' {change} since operation {}, so rolling it back would discard that. \
                 Check rollback_preview, then roll back with force to discard it anyway.",
                entry.path, entry.id
            )));
        }

        Ok(RollbackPlan {
            entry,
            restore,
            restore_snapshot_id,
            current,
        })
    }

    /// Work out what undoing the entry `operation_id` does, every operation
    /// type included: [`Self::plan_entry`].
    pub async fn plan_undo(
        &self,
        operation_id: &str,
        vault_path: &Path,
        force: bool,
    ) -> Result<UndoPlan> {
        let entry = self
            .audit_log
            .get_entry(operation_id)
            .await?
            .ok_or_else(|| Error::not_found(format!("Audit entry not found: {}", operation_id)))?;
        self.plan_entry(entry, vault_path, force).await
    }

    /// Work out what undoing `entry` does, checked against the vault as it
    /// is now. A create is undone by removing the note, an update or delete
    /// by putting its earlier content back, a move by moving the note back,
    /// a rollback by putting back what it replaced. Unless `force` is set, a
    /// note that no longer holds what the operation left is refused, since
    /// undoing would discard whatever changed it since; for a move, so is a
    /// note at the path it came from. The content put back is checked
    /// against its snapshot id ([`SnapshotStore::retrieve_bytes`]).
    pub async fn plan_entry(
        &self,
        entry: AuditEntry,
        vault_path: &Path,
        force: bool,
    ) -> Result<UndoPlan> {
        let current = read_in_vault(vault_path, &entry.path, self.read_limit).await?;
        if let Some(new_path) = moved_to(&entry) {
            let new_path = new_path.to_string();
            let Some(moved) = read_in_vault(vault_path, &new_path, self.read_limit).await? else {
                return Err(Error::concurrency_error(format!(
                    "'{new_path}' is gone, so the move of '{}' to it can't be undone",
                    entry.path
                )));
            };
            if !force {
                if entry
                    .after_hash
                    .as_deref()
                    .is_some_and(|after| after != turbovault_core::compute_hash_bytes(&moved))
                {
                    return Err(Error::concurrency_error(format!(
                        "'{new_path}' has changed since operation {}, so moving it back would \
                         carry that change along. Check rollback_preview, then roll back with \
                         force to move it back anyway.",
                        entry.id
                    )));
                }
                if current.is_some() {
                    return Err(Error::concurrency_error(format!(
                        "A note is at '{}' again since operation {}, so moving '{new_path}' back \
                         would replace it. Check rollback_preview, then roll back with force to \
                         replace it anyway.",
                        entry.path, entry.id
                    )));
                }
            }
            let mut steps = Vec::new();
            // The note the move replaced, if it replaced one, goes back where
            // it was once the moved note has left.
            let replaced = match self.replaced_by_move(&entry).await? {
                Some(replaced) => {
                    let snapshot_id = replaced.before_snapshot_id.ok_or_else(|| {
                        Error::Other(format!(
                            "the note the move replaced at '{new_path}' was recorded without \
                             its content, so the move can't be undone"
                        ))
                    })?;
                    Some(UndoStep::Restore {
                        path: new_path.clone(),
                        content: self
                            .snapshot_store
                            .retrieve_bytes(&snapshot_id)
                            .await
                            .map_err(|error| snapshot_too_large(&entry.path, error))?,
                        snapshot_id,
                        current: Some(moved.clone()),
                    })
                }
                None => None,
            };
            steps.push(UndoStep::MoveBack {
                from: new_path,
                to: entry.path.clone(),
                moved,
                at_destination: current,
            });
            steps.extend(replaced);
            return Ok(UndoPlan { entry, steps });
        }

        if !force && let Some(change) = changed_since(&entry, current.as_deref()) {
            return Err(Error::concurrency_error(format!(
                "'{}' {change} since operation {}, so rolling it back would discard that. \
                 Check rollback_preview, then roll back with force to discard it anyway.",
                entry.path, entry.id
            )));
        }
        let step = match target_state(&entry)? {
            Target::Absent => current.map(|current| UndoStep::Remove {
                path: entry.path.clone(),
                current,
            }),
            Target::Snapshot(snapshot_id) => Some(UndoStep::Restore {
                path: entry.path.clone(),
                content: self
                    .snapshot_store
                    .retrieve_bytes(&snapshot_id)
                    .await
                    .map_err(|error| snapshot_too_large(&entry.path, error))?,
                snapshot_id,
                current,
            }),
        };
        Ok(UndoPlan {
            entry,
            steps: step.into_iter().collect(),
        })
    }

    /// The entry recording the note a move replaced at its destination: an
    /// update of that path in the move's transaction, marked
    /// `replaced_by_move`.
    async fn replaced_by_move(&self, entry: &AuditEntry) -> Result<Option<AuditEntry>> {
        let (Some(transaction_id), Some(new_path)) = (&entry.transaction_id, moved_to(entry))
        else {
            return Ok(None);
        };
        Ok(self
            .audit_log
            .transaction(transaction_id)
            .await?
            .into_iter()
            .find(|other| other.path == new_path && is_replaced_by_move(other)))
    }

    /// Execute a rollback (restores the file to its state before the
    /// operation), refusing one that would discard a later change.
    ///
    /// This writes the file directly. A running server applies a
    /// [`RollbackPlan`] through its own write path instead, so the write
    /// takes the vault's write lock and is checked like any other.
    pub async fn execute(&self, operation_id: &str, vault_path: &Path) -> Result<RollbackResult> {
        self.execute_checked(operation_id, vault_path, false).await
    }

    /// [`Self::execute`], rolling back over a later change when `force` is set.
    pub async fn execute_checked(
        &self,
        operation_id: &str,
        vault_path: &Path,
        force: bool,
    ) -> Result<RollbackResult> {
        let plan = self.plan(operation_id, vault_path, force).await?;
        let file_path =
            PathValidator::validate_path_in_vault(vault_path, Path::new(&plan.entry.path))?;
        let rel = Path::new(&plan.entry.path);
        if rel.components().any(|c| {
            matches!(
                c,
                std::path::Component::Normal(name)
                    if matches!(
                        name.to_string_lossy().to_ascii_lowercase().as_str(),
                        ".git" | ".obsidian" | ".turbovault" | "node_modules"
                    )
            )
        }) {
            return Err(Error::validation_error(format!(
                "refusing to roll back protected path '{}'",
                plan.entry.path
            )));
        }

        match &plan.restore {
            None if plan.current.is_none() => {}
            None => tokio::fs::remove_file(&file_path)
                .await
                .map_err(|e| Error::io_at(plan.entry.path.clone(), e))?,
            Some(content) => {
                // Through the shared atomic write. This used to write through
                // `note.tmp` for `note.md`, overwriting a real note of that
                // name and then renaming it away.
                let (target, bytes) = (file_path.clone(), content.clone().into_bytes());
                tokio::task::spawn_blocking(move || turbovault_core::write_atomic(&target, &bytes))
                    .await
                    .map_err(|e| Error::Other(format!("rollback write task failed: {e}")))?
                    .map_err(Error::io)?;
            }
        }

        let audit_entry_id = self.record(&plan).await;
        Ok(RollbackResult {
            operation_id: operation_id.to_string(),
            path: plan.entry.path.clone(),
            success: true,
            action_taken: plan.action(),
            audit_entry_id,
        })
    }

    /// Record a rollback that [`Self::execute_checked`] applied, with the
    /// content it replaced as its before-state so it can be rolled back in
    /// turn. Returns the new entry's id.
    async fn record(&self, plan: &RollbackPlan) -> String {
        let mut entry = AuditEntry::new(OperationType::Rollback, &plan.entry.path).with_metadata(
            serde_json::json!({
                "rolled_back_operation": plan.entry.id,
                "rolled_back_type": plan.entry.operation.to_string(),
                "before_absent": plan.current.is_none(),
                "after_absent": plan.restore.is_none(),
            }),
        );
        if let Some(before) = plan
            .current
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
        {
            match self.snapshot_store.store(before).await {
                Ok(id) => entry = entry.with_before(SnapshotStore::compute_hash(before), id),
                Err(e) => tracing::warn!("Failed to store the content a rollback replaced: {}", e),
            }
        }
        if let (Some(content), Some(id)) = (&plan.restore, &plan.restore_snapshot_id) {
            entry = entry.with_after(SnapshotStore::compute_hash(content), id.clone());
        }

        let id = entry.id.clone();
        // Fire-and-forget audit recording
        if let Err(e) = self.audit_log.record(&entry).await {
            tracing::warn!("Failed to record rollback audit entry: {}", e);
        }
        id
    }
}

/// What rolling back one operation does, checked against the file as it was
/// when the plan was made.
#[derive(Debug, Clone)]
pub struct RollbackPlan {
    /// The operation being rolled back.
    pub entry: AuditEntry,
    /// The content to put back, or `None` to remove the file.
    pub restore: Option<String>,
    /// The snapshot `restore` comes from.
    pub restore_snapshot_id: Option<String>,
    /// The file's bytes when the plan was made, or `None` if it was absent.
    /// A writer applying the plan should refuse if the file no longer holds
    /// them.
    pub current: Option<Vec<u8>>,
}

impl RollbackPlan {
    /// A description of what applying the plan does.
    pub fn action(&self) -> String {
        let undoing = self.entry.operation.to_string().to_lowercase();
        match (&self.restore, &self.current, &self.restore_snapshot_id) {
            (None, None, _) => "File already absent, no action taken".to_string(),
            (None, Some(_), _) => format!("Deleted file (undoing {undoing})"),
            (Some(_), _, Some(id)) => {
                format!("Restored content from snapshot {id} (undoing {undoing})")
            }
            (Some(_), _, None) => format!("Restored content (undoing {undoing})"),
        }
    }
}

/// What undoing one audit entry does, checked against the vault as it was
/// when the plan was made ([`RollbackEngine::plan_entry`]). A writer applying
/// it should hold each step to the bytes it names, so a change racing the
/// undo is refused rather than lost.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UndoPlan {
    /// The operation being undone.
    pub entry: AuditEntry,
    /// What to change, in order. Empty when the vault already holds what the
    /// undo would leave.
    pub steps: Vec<UndoStep>,
}

/// One change an [`UndoPlan`] makes.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum UndoStep {
    /// Put `content`, from snapshot `snapshot_id`, at `path`, which holds
    /// `current` now (`None`: nothing).
    Restore {
        /// Vault-relative path.
        path: String,
        /// The content to put back.
        content: Vec<u8>,
        /// The snapshot it comes from.
        snapshot_id: String,
        /// What the path holds now.
        current: Option<Vec<u8>>,
    },
    /// Remove `path`, which holds `current` now.
    Remove {
        /// Vault-relative path.
        path: String,
        /// What it holds now.
        current: Vec<u8>,
    },
    /// Move the note at `from`, which holds `moved`, back to `to`, which
    /// holds `at_destination` now (normally nothing).
    MoveBack {
        /// Where the note is now.
        from: String,
        /// Where it goes back to.
        to: String,
        /// What it holds.
        moved: Vec<u8>,
        /// What the path it goes back to holds now.
        at_destination: Option<Vec<u8>>,
    },
}

impl UndoPlan {
    /// A description of what applying the plan does.
    pub fn action(&self) -> String {
        let undoing = self.entry.operation.to_string().to_lowercase();
        match self.steps.first() {
            None => "File already in that state, no action taken".to_string(),
            Some(UndoStep::Remove { .. }) => format!("Deleted file (undoing {undoing})"),
            Some(UndoStep::Restore { snapshot_id, .. }) => {
                format!("Restored content from snapshot {snapshot_id} (undoing {undoing})")
            }
            Some(UndoStep::MoveBack { from, to, .. }) => {
                format!("Moved {from} back to {to} (undoing {undoing})")
            }
        }
    }
}

/// Whether `entry` records a note a move replaced, which undoing the move
/// restores.
pub fn is_replaced_by_move(entry: &AuditEntry) -> bool {
    entry.metadata.get("replaced_by_move") == Some(&serde_json::Value::Bool(true))
}

/// The path a move entry, or a rollback that was a move, took its note to.
fn moved_to(entry: &AuditEntry) -> Option<&str> {
    match entry.operation {
        OperationType::Move | OperationType::Rollback => entry.new_path.as_deref(),
        _ => None,
    }
}

/// The bytes at the vault-relative `path`, or `None` when nothing is there.
///
/// A note over `limit` bytes is refused with [`Error::FileTooLarge`], so a
/// rollback never reads one into memory whole. A symlink inside the vault is
/// followed, as the unbounded read did: the path is resolved first, which
/// refuses one that leads outside, and the file it resolves to is read
/// without following anything further.
async fn read_in_vault(vault_path: &Path, path: &str, limit: u64) -> Result<Option<Vec<u8>>> {
    if Path::new(path).components().any(|c| {
        matches!(
            c,
            std::path::Component::Normal(name)
                if matches!(
                    name.to_string_lossy().to_ascii_lowercase().as_str(),
                    ".git" | ".obsidian" | ".turbovault" | "node_modules"
                )
        )
    }) {
        return Err(Error::validation_error(format!(
            "refusing to read protected path '{path}' during rollback"
        )));
    }
    let real_root = PathValidator::real_root(vault_path)?;
    let resolved = PathValidator::resolve_in_vault_at(vault_path, &real_root, Path::new(path))?;
    let real = real_root.join(resolved.real_relative);
    let read = tokio::task::spawn_blocking(move || {
        let read = turbovault_core::safe_fs::read_regular_file(&real, limit);
        // The read stops one byte past the limit; say how big the note is.
        let size = matches!(&read, Err(error) if error.kind() == std::io::ErrorKind::FileTooLarge)
            .then(|| std::fs::metadata(&real).map_or(limit.saturating_add(1), |meta| meta.len()));
        (read, size)
    })
    .await
    .map_err(|e| Error::Other(format!("rollback read task failed: {e}")))?;
    match read {
        (Ok(bytes), _) => Ok(Some(bytes)),
        (Err(error), _) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        (Err(error), Some(size)) if error.kind() == std::io::ErrorKind::FileTooLarge => {
            Err(Error::file_too_large(path, size, limit))
        }
        (Err(error), _) => Err(Error::io_at(path.to_string(), error)),
    }
}

/// A snapshot too large to read back, reported against the note it would
/// restore: the snapshot's own name means nothing to the caller.
fn snapshot_too_large(note: &str, error: Error) -> Error {
    match error {
        Error::FileTooLarge { size, max, .. } => Error::file_too_large(note, size, max),
        other => other,
    }
}

/// The state rolling back an entry returns its path to.
enum Target {
    Absent,
    Snapshot(String),
}

fn target_state(entry: &AuditEntry) -> Result<Target> {
    let before_absent = entry.metadata.get("before_absent") == Some(&serde_json::Value::Bool(true));
    match (&entry.operation, &entry.before_snapshot_id) {
        (OperationType::Create, _) => Ok(Target::Absent),
        (OperationType::Update | OperationType::Delete, Some(id)) => {
            Ok(Target::Snapshot(id.clone()))
        }
        (OperationType::Update | OperationType::Delete, None) => Err(Error::Other(
            "No before-snapshot — cannot restore".to_string(),
        )),
        (OperationType::Rollback, Some(id)) => Ok(Target::Snapshot(id.clone())),
        (OperationType::Rollback, None) if before_absent => Ok(Target::Absent),
        (OperationType::Rollback, None) => Err(Error::Other(
            "This ROLLBACK operation was recorded without the content it replaced, \
             so it cannot be rolled back"
                .to_string(),
        )),
        (OperationType::Move, _) => Err(Error::Other(
            "A MOVE is undone by moving the note back, which RollbackEngine::plan_undo plans"
                .to_string(),
        )),
    }
}

/// How the file differs from what `entry` left behind, if it does and the
/// entry recorded enough to tell.
fn changed_since(entry: &AuditEntry, current: Option<&[u8]>) -> Option<&'static str> {
    // A move's path is where the note came from; plan_entry checks a move
    // against both of its paths.
    if moved_to(entry).is_some() {
        return None;
    }
    let after_absent = entry.metadata.get("after_absent") == Some(&serde_json::Value::Bool(true));
    let left_absent = matches!(entry.operation, OperationType::Delete)
        || (matches!(entry.operation, OperationType::Rollback) && after_absent);
    match current {
        Some(_) if left_absent => Some("was created again"),
        None if left_absent => None,
        // Older entries may not record the content they left.
        _ if entry.after_hash.is_none() => None,
        None => Some("was deleted"),
        Some(bytes) => (entry.after_hash.as_deref()
            != Some(&turbovault_core::compute_hash_bytes(bytes)))
        .then_some("has changed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::AuditFilter;

    async fn setup_engine() -> (
        tempfile::TempDir,
        Arc<AuditLog>,
        Arc<SnapshotStore>,
        RollbackEngine,
    ) {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let audit_log = Arc::new(AuditLog::new(temp_dir.path()).await.unwrap());
        let snapshot_store = Arc::new(SnapshotStore::new(audit_log.snapshot_dir().to_path_buf()));
        let engine = RollbackEngine::new(audit_log.clone(), snapshot_store.clone());
        (temp_dir, audit_log, snapshot_store, engine)
    }

    /// Record an update of `test.md` from `old` to `new`, with `test.md`
    /// holding `on_disk` now.
    async fn recorded_update(
        temp_dir: &tempfile::TempDir,
        audit_log: &AuditLog,
        snapshot_store: &SnapshotStore,
        on_disk: &str,
    ) -> String {
        let (old, new) = ("old\n", "new\n");
        let before = snapshot_store.store(old).await.unwrap();
        let after = snapshot_store.store(new).await.unwrap();
        tokio::fs::write(temp_dir.path().join("test.md"), on_disk)
            .await
            .unwrap();
        let entry = AuditEntry::new(OperationType::Update, "test.md")
            .with_before(SnapshotStore::compute_hash(old), before)
            .with_after(SnapshotStore::compute_hash(new), after);
        audit_log.record(&entry).await.unwrap();
        entry.id
    }

    async fn read(temp_dir: &tempfile::TempDir, path: &str) -> String {
        tokio::fs::read_to_string(temp_dir.path().join(path))
            .await
            .unwrap()
    }

    /// A rollback reads the note it is about to replace, so one past the
    /// engine's read limit is refused as too large, by its vault-relative
    /// path, and left as it was.
    #[tokio::test]
    async fn rollback_refuses_a_note_over_the_read_limit() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let engine = engine.with_read_limit(16);
        let bulky = "a note longer than the limit\n";
        let id = recorded_update(&temp_dir, &audit_log, &snapshot_store, bulky).await;

        let error = engine.preview(&id, temp_dir.path()).await.unwrap_err();
        assert!(
            matches!(&error, Error::FileTooLarge { path, max: 16, .. } if path == Path::new("test.md")),
            "{error:?}"
        );
        for force in [false, true] {
            let error = engine
                .execute_checked(&id, temp_dir.path(), force)
                .await
                .unwrap_err();
            assert!(matches!(error, Error::FileTooLarge { .. }), "{error:?}");
            assert!(matches!(
                engine.plan(&id, temp_dir.path(), force).await,
                Err(Error::FileTooLarge { .. })
            ));
            assert!(matches!(
                engine.plan_undo(&id, temp_dir.path(), force).await,
                Err(Error::FileTooLarge { .. })
            ));
        }
        assert_eq!(read(&temp_dir, "test.md").await, bulky);
        let rollbacks = audit_log
            .query(&AuditFilter::default().with_operation(OperationType::Rollback))
            .await
            .unwrap();
        assert!(rollbacks.is_empty());
    }

    /// The note a move put in place is read to move it back, under the same
    /// limit.
    #[tokio::test]
    async fn undoing_a_move_refuses_a_note_over_the_read_limit() {
        let (temp_dir, audit_log, _snapshot_store, engine) = setup_engine().await;
        let engine = engine.with_read_limit(16);
        tokio::fs::write(
            temp_dir.path().join("new.md"),
            "a note longer than the limit\n",
        )
        .await
        .unwrap();
        let entry = AuditEntry::new(OperationType::Move, "old.md").with_new_path("new.md");
        audit_log.record(&entry).await.unwrap();

        let error = engine
            .preview(&entry.id, temp_dir.path())
            .await
            .unwrap_err();
        assert!(
            matches!(&error, Error::FileTooLarge { path, .. } if path == Path::new("new.md")),
            "{error:?}"
        );
        let error = engine
            .plan_undo(&entry.id, temp_dir.path(), true)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::FileTooLarge { .. }), "{error:?}");
        assert!(temp_dir.path().join("new.md").exists());
        assert!(!temp_dir.path().join("old.md").exists());
    }

    /// A snapshot past the store's read limit can't be restored, and the
    /// refusal names the note it would have replaced rather than the
    /// snapshot's hash.
    #[tokio::test]
    async fn rollback_refuses_a_snapshot_over_the_read_limit() {
        let (temp_dir, audit_log, snapshot_store, _engine) = setup_engine().await;
        let id = recorded_update(&temp_dir, &audit_log, &snapshot_store, "new\n").await;
        let small =
            Arc::new(SnapshotStore::new(audit_log.snapshot_dir().to_path_buf()).with_read_limit(3));
        let engine = RollbackEngine::new(audit_log.clone(), small);

        let error = engine.execute(&id, temp_dir.path()).await.unwrap_err();
        assert!(
            matches!(&error, Error::FileTooLarge { path, max: 3, .. } if path == Path::new("test.md")),
            "{error:?}"
        );
        assert!(matches!(
            engine.plan_undo(&id, temp_dir.path(), false).await,
            Err(Error::FileTooLarge { .. })
        ));
        assert_eq!(read(&temp_dir, "test.md").await, "new\n");
    }

    /// The limit refuses what is too large and nothing else: a note at the
    /// limit, or one reached through a link that stays inside the vault,
    /// still rolls back.
    #[tokio::test]
    async fn rollback_still_works_within_the_read_limit() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let engine = engine.with_read_limit("new\n".len() as u64);
        let id = recorded_update(&temp_dir, &audit_log, &snapshot_store, "new\n").await;

        let preview = engine.preview(&id, temp_dir.path()).await.unwrap();
        assert!(preview.would_modify);
        assert!(preview.diff_preview.is_some());
        engine.execute(&id, temp_dir.path()).await.unwrap();
        assert_eq!(read(&temp_dir, "test.md").await, "old\n");
    }

    /// A note that is a link to another inside the vault was read before the
    /// limit existed, and still is.
    #[cfg(unix)]
    #[tokio::test]
    async fn rollback_follows_a_link_that_stays_inside_the_vault() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let id = recorded_update(&temp_dir, &audit_log, &snapshot_store, "new\n").await;
        tokio::fs::rename(
            temp_dir.path().join("test.md"),
            temp_dir.path().join("real.md"),
        )
        .await
        .unwrap();
        std::os::unix::fs::symlink("real.md", temp_dir.path().join("test.md")).unwrap();

        let preview = engine.preview(&id, temp_dir.path()).await.unwrap();
        assert!(preview.current_exists);
        assert_eq!(
            preview.current_hash,
            Some(turbovault_core::compute_hash("new\n"))
        );
    }

    /// A file edited after the operation is not silently put back: the edit
    /// would be lost. Forcing it is the caller's explicit choice.
    #[tokio::test]
    async fn rollback_refuses_to_discard_a_later_edit_unless_forced() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let id = recorded_update(&temp_dir, &audit_log, &snapshot_store, "edited later\n").await;

        let error = engine.execute(&id, temp_dir.path()).await.unwrap_err();
        assert!(matches!(error, Error::ConcurrencyError { .. }), "{error}");
        assert!(error.to_string().contains("force"), "{error}");
        assert_eq!(read(&temp_dir, "test.md").await, "edited later\n");

        let preview = engine.preview(&id, temp_dir.path()).await.unwrap();
        assert!(
            preview.warnings.iter().any(|w| w.contains("changed since")),
            "{:?}",
            preview.warnings
        );

        engine
            .execute_checked(&id, temp_dir.path(), true)
            .await
            .unwrap();
        assert_eq!(read(&temp_dir, "test.md").await, "old\n");
    }

    /// A rollback records what it replaced, so it can be rolled back too.
    #[tokio::test]
    async fn a_rollback_can_be_rolled_back() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let id = recorded_update(&temp_dir, &audit_log, &snapshot_store, "new\n").await;

        let rollback = engine.execute(&id, temp_dir.path()).await.unwrap();
        assert_eq!(read(&temp_dir, "test.md").await, "old\n");
        let entry = audit_log
            .get_entry(&rollback.audit_entry_id)
            .await
            .unwrap()
            .unwrap();
        assert!(entry.before_snapshot_id.is_some());
        assert_eq!(entry.after_hash, Some(SnapshotStore::compute_hash("old\n")));

        engine
            .execute(&rollback.audit_entry_id, temp_dir.path())
            .await
            .unwrap();
        assert_eq!(read(&temp_dir, "test.md").await, "new\n");
    }

    /// Undoing a create deletes the file, so a file edited since is kept.
    #[tokio::test]
    async fn rolling_back_a_create_keeps_a_file_edited_since() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let created = snapshot_store.store("created\n").await.unwrap();
        let entry = AuditEntry::new(OperationType::Create, "made.md")
            .with_after(SnapshotStore::compute_hash("created\n"), created);
        audit_log.record(&entry).await.unwrap();
        tokio::fs::write(temp_dir.path().join("made.md"), "created, then edited\n")
            .await
            .unwrap();

        assert!(engine.execute(&entry.id, temp_dir.path()).await.is_err());
        assert_eq!(read(&temp_dir, "made.md").await, "created, then edited\n");
    }

    /// Undoing a delete recreates the file, so one made again since is kept.
    #[tokio::test]
    async fn rolling_back_a_delete_keeps_a_file_recreated_since() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let deleted = snapshot_store.store("deleted\n").await.unwrap();
        let entry = AuditEntry::new(OperationType::Delete, "gone.md")
            .with_before(SnapshotStore::compute_hash("deleted\n"), deleted);
        audit_log.record(&entry).await.unwrap();
        tokio::fs::write(temp_dir.path().join("gone.md"), "made again\n")
            .await
            .unwrap();

        assert!(engine.execute(&entry.id, temp_dir.path()).await.is_err());
        assert_eq!(read(&temp_dir, "gone.md").await, "made again\n");
    }

    #[tokio::test]
    async fn test_rollback_preview_create() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let audit_log = Arc::new(AuditLog::new(temp_dir.path()).await.unwrap());
        let snapshot_store = Arc::new(SnapshotStore::new(audit_log.snapshot_dir().to_path_buf()));

        // Record a create operation
        let entry = AuditEntry::new(OperationType::Create, "test.md");
        let id = entry.id.clone();
        audit_log.record(&entry).await.unwrap();

        // Create the file
        tokio::fs::write(temp_dir.path().join("test.md"), "content")
            .await
            .unwrap();

        let engine = RollbackEngine::new(audit_log, snapshot_store);
        let preview = engine.preview(&id, temp_dir.path()).await.unwrap();

        assert!(preview.would_delete);
        assert!(!preview.would_create);
        assert!(!preview.would_modify);
    }

    #[tokio::test]
    async fn test_rollback_execute_update() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let audit_log = Arc::new(AuditLog::new(temp_dir.path()).await.unwrap());
        let snapshot_store = Arc::new(SnapshotStore::new(audit_log.snapshot_dir().to_path_buf()));

        let file_path = temp_dir.path().join("test.md");
        let original_content = "Original content";
        let new_content = "Updated content";

        // Store original snapshot
        let before_id = snapshot_store.store(original_content).await.unwrap();

        // Write updated file
        tokio::fs::write(&file_path, new_content).await.unwrap();

        // Record update operation
        let entry = AuditEntry::new(OperationType::Update, "test.md")
            .with_before(SnapshotStore::compute_hash(original_content), before_id);
        let op_id = entry.id.clone();
        audit_log.record(&entry).await.unwrap();

        // Execute rollback
        let engine = RollbackEngine::new(audit_log, snapshot_store);
        let result = engine.execute(&op_id, temp_dir.path()).await.unwrap();

        assert!(result.success);

        // Verify file was restored
        let restored = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(restored, original_content);
    }

    #[tokio::test]
    async fn test_rollback_nonexistent_operation() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let audit_log = Arc::new(AuditLog::new(temp_dir.path()).await.unwrap());
        let snapshot_store = Arc::new(SnapshotStore::new(audit_log.snapshot_dir().to_path_buf()));

        let engine = RollbackEngine::new(audit_log, snapshot_store);
        let result = engine.preview("nonexistent", temp_dir.path()).await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn preview_describes_missing_snapshots_recreation_overwrite_and_unsupported_types() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let original = "Original content\n";
        let snapshot_id = snapshot_store.store(original).await.unwrap();
        let original_hash = SnapshotStore::compute_hash(original);

        let create = AuditEntry::new(OperationType::Create, "missing-create.md");
        let update_missing_snapshot = AuditEntry::new(OperationType::Update, "update.md");
        let update_missing_file = AuditEntry::new(OperationType::Update, "missing-update.md")
            .with_before(original_hash.clone(), snapshot_id.clone());
        let delete_existing = AuditEntry::new(OperationType::Delete, "delete.md")
            .with_before(original_hash, snapshot_id);
        let move_entry = AuditEntry::new(OperationType::Move, "move.md");
        let rollback_entry = AuditEntry::new(OperationType::Rollback, "rollback.md");

        for entry in [
            &create,
            &update_missing_snapshot,
            &update_missing_file,
            &delete_existing,
            &move_entry,
            &rollback_entry,
        ] {
            audit_log.record(entry).await.unwrap();
        }
        tokio::fs::write(temp_dir.path().join("update.md"), "Current update\n")
            .await
            .unwrap();
        tokio::fs::write(temp_dir.path().join("delete.md"), "Replacement content\n")
            .await
            .unwrap();

        let create_preview = engine.preview(&create.id, temp_dir.path()).await.unwrap();
        assert!(!create_preview.would_delete);
        assert!(create_preview.warnings[0].contains("no longer exists"));

        let missing_snapshot = engine
            .preview(&update_missing_snapshot.id, temp_dir.path())
            .await
            .unwrap();
        assert!(!missing_snapshot.would_modify);
        assert!(missing_snapshot.warnings[0].contains("No before-snapshot"));

        let recreate = engine
            .preview(&update_missing_file.id, temp_dir.path())
            .await
            .unwrap();
        assert!(recreate.would_create);
        assert!(!recreate.would_modify);
        assert!(recreate.warnings[0].contains("would recreate"));

        let overwrite = engine
            .preview(&delete_existing.id, temp_dir.path())
            .await
            .unwrap();
        assert!(overwrite.would_modify);
        assert!(!overwrite.would_create);
        assert!(overwrite.diff_preview.is_some());
        assert!(overwrite.warnings[0].contains("would overwrite"));

        let move_preview = engine
            .preview(&move_entry.id, temp_dir.path())
            .await
            .unwrap();
        assert_eq!(
            move_preview.warnings,
            vec!["This MOVE was recorded without where the note went, so it can't be moved back"]
        );
        let rollback_preview = engine
            .preview(&rollback_entry.id, temp_dir.path())
            .await
            .unwrap();
        assert_eq!(
            rollback_preview.warnings,
            vec!["Cannot roll back a rollback recorded without the content it replaced"]
        );
    }

    #[tokio::test]
    async fn execute_deletes_creates_nested_parents_and_records_each_rollback() {
        let (temp_dir, audit_log, snapshot_store, engine) = setup_engine().await;
        let created_path = temp_dir.path().join("created.md");
        tokio::fs::write(&created_path, "Created content\n")
            .await
            .unwrap();
        let create = AuditEntry::new(OperationType::Create, "created.md");
        audit_log.record(&create).await.unwrap();

        let deleted = engine.execute(&create.id, temp_dir.path()).await.unwrap();
        assert!(deleted.action_taken.contains("Deleted file"));
        assert!(!created_path.exists());
        let already_absent = engine.execute(&create.id, temp_dir.path()).await.unwrap();
        assert!(already_absent.action_taken.contains("already absent"));

        let original = "Restored nested content\n";
        let snapshot_id = snapshot_store.store(original).await.unwrap();
        let delete = AuditEntry::new(OperationType::Delete, "nested/deleted.md")
            .with_before(SnapshotStore::compute_hash(original), snapshot_id);
        audit_log.record(&delete).await.unwrap();

        let restored = engine.execute(&delete.id, temp_dir.path()).await.unwrap();
        assert!(restored.action_taken.contains("undoing delete"));
        assert_eq!(
            tokio::fs::read_to_string(temp_dir.path().join("nested/deleted.md"))
                .await
                .unwrap(),
            original
        );

        let rollbacks = audit_log
            .query(&AuditFilter::new().with_operation(OperationType::Rollback))
            .await
            .unwrap();
        assert_eq!(rollbacks.len(), 3);
        assert!(rollbacks.iter().all(|entry| {
            entry.metadata.get("rolled_back_operation").is_some()
                && entry.metadata.get("rolled_back_type").is_some()
        }));
    }

    #[tokio::test]
    async fn execute_rejects_missing_entries_snapshots_and_unsupported_operations() {
        let (temp_dir, audit_log, _snapshot_store, engine) = setup_engine().await;
        let missing_snapshot = AuditEntry::new(OperationType::Update, "update.md");
        let move_entry = AuditEntry::new(OperationType::Move, "binary.bin");
        let rollback_entry = AuditEntry::new(OperationType::Rollback, "rollback.md");
        for entry in [&missing_snapshot, &move_entry, &rollback_entry] {
            audit_log.record(entry).await.unwrap();
        }
        tokio::fs::write(temp_dir.path().join("update.md"), "Current\n")
            .await
            .unwrap();
        tokio::fs::write(temp_dir.path().join("binary.bin"), [0, 159, 255])
            .await
            .unwrap();

        let missing = engine
            .execute("missing", temp_dir.path())
            .await
            .unwrap_err();
        assert!(missing.to_string().contains("Audit entry not found"));
        let no_snapshot = engine
            .execute(&missing_snapshot.id, temp_dir.path())
            .await
            .unwrap_err();
        assert!(no_snapshot.to_string().contains("No before-snapshot"));
        let unsupported_move = engine
            .execute(&move_entry.id, temp_dir.path())
            .await
            .unwrap_err();
        assert!(
            unsupported_move
                .to_string()
                .contains("moving the note back")
        );
        let unsupported_rollback = engine
            .execute(&rollback_entry.id, temp_dir.path())
            .await
            .unwrap_err();
        assert!(
            unsupported_rollback
                .to_string()
                .contains("ROLLBACK operation was recorded without")
        );
    }

    #[tokio::test]
    async fn preview_and_execute_reject_audit_paths_outside_the_vault() {
        let root = tempfile::TempDir::new().unwrap();
        let vault_path = root.path().join("vault");
        tokio::fs::create_dir(&vault_path).await.unwrap();
        let outside_path = root.path().join("outside.md");
        tokio::fs::write(&outside_path, "Must remain\n")
            .await
            .unwrap();
        let audit_log = Arc::new(AuditLog::new(&vault_path).await.unwrap());
        let snapshot_store = Arc::new(SnapshotStore::new(audit_log.snapshot_dir().to_path_buf()));
        let malicious = AuditEntry::new(OperationType::Create, "../outside.md");
        audit_log.record(&malicious).await.unwrap();
        let engine = RollbackEngine::new(audit_log, snapshot_store);

        assert!(engine.preview(&malicious.id, &vault_path).await.is_err());
        assert!(engine.execute(&malicious.id, &vault_path).await.is_err());
        assert_eq!(
            tokio::fs::read_to_string(outside_path).await.unwrap(),
            "Must remain\n"
        );
    }
}
