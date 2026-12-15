//! Audit trail tools for querying operation history and managing rollbacks

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use turbovault_audit::{AuditEntry, AuditFilter, AuditLog, AuditStats};
use turbovault_audit::{
    DEFAULT_READ_LIMIT, RollbackEngine, RollbackPreview, RollbackResult, SnapshotStore, UndoStep,
    is_replaced_by_move,
};
use turbovault_core::prelude::*;
use turbovault_core::{Change, ChangePlan};
use turbovault_vault::VaultManager;

/// What [`AuditTools::rollback_transaction`] did.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct TransactionRollbackResult {
    /// The transaction undone.
    pub transaction_id: String,
    /// The audit entries it undid, oldest first.
    pub operations: Vec<String>,
    /// The notes it changed.
    pub paths: Vec<String>,
    /// What it did, in words.
    pub action_taken: String,
    /// The transaction the undo itself was recorded as, which
    /// `rollback_note` takes to undo it in turn; `null` when nothing needed
    /// changing.
    pub rollback_transaction_id: Option<String>,
}

/// `change` with every one of `steps` added, each held to what it found on
/// disk. A plan changes each path once, so a move back from a path another
/// step restores (a move that replaced a note, undone) writes the moved
/// bytes to where they came from rather than renaming them away.
fn with_steps<'a>(
    mut change: ChangePlan,
    steps: impl IntoIterator<Item = &'a UndoStep> + Clone,
    manager: &VaultManager,
) -> Result<ChangePlan> {
    let restored: std::collections::HashSet<&str> = steps
        .clone()
        .into_iter()
        .filter_map(|step| match step {
            UndoStep::Restore { path, .. } => Some(path.as_str()),
            _ => None,
        })
        .collect();
    for step in steps {
        change = with_step(change, step, manager, &restored)?;
    }
    Ok(change)
}

/// `change` with `step` added, held to what the step found on disk.
/// `restored` are the paths other steps of the same plan write.
fn with_step(
    change: ChangePlan,
    step: &UndoStep,
    manager: &VaultManager,
    restored: &std::collections::HashSet<&str>,
) -> Result<ChangePlan> {
    let hold = |change: ChangePlan, path: &str, bytes: Option<&[u8]>| -> Result<ChangePlan> {
        Ok(match bytes {
            Some(bytes) => change.expect_blob(path.to_string(), manager.hash_bytes(bytes)?),
            None => change.expect_absent(path.to_string()),
        })
    };
    match step {
        UndoStep::Restore {
            path,
            content,
            current,
            ..
        } => hold(
            change.upsert(path.clone(), content.clone()),
            path,
            current.as_deref(),
        ),
        UndoStep::Remove { path, current } => {
            hold(change.remove(path.clone()), path, Some(current))
        }
        UndoStep::MoveBack {
            from,
            to,
            moved,
            at_destination,
        } => {
            let change = if restored.contains(from.as_str()) {
                change.upsert(to.clone(), moved.clone())
            } else {
                change.with_change(Change::Rename {
                    from: from.clone(),
                    to: to.clone(),
                })
            };
            let change = hold(change, from, Some(moved))?;
            hold(change, to, at_destination.as_deref())
        }
        _ => Err(Error::other("an undo step this version can't apply")),
    }
}

/// The notes `step` changes.
fn step_paths(step: &UndoStep) -> Vec<String> {
    match step {
        UndoStep::Restore { path, .. } | UndoStep::Remove { path, .. } => vec![path.clone()],
        UndoStep::MoveBack { from, to, .. } => vec![from.clone(), to.clone()],
        _ => Vec::new(),
    }
}

/// Audit tools for querying and managing the operation audit trail
pub struct AuditTools {
    audit_log: Arc<AuditLog>,
    snapshot_store: Arc<SnapshotStore>,
    read_limit: u64,
}

impl AuditTools {
    /// Audit tools over a vault's audit log and the snapshots its entries refer to.
    pub fn new(audit_log: Arc<AuditLog>, snapshot_store: Arc<SnapshotStore>) -> Self {
        Self {
            audit_log,
            snapshot_store,
            read_limit: DEFAULT_READ_LIMIT,
        }
    }

    /// The most bytes a note may have for [`Self::rollback_preview`] and
    /// [`Self::rollback_execute`] to read it ([`DEFAULT_READ_LIMIT`] unless
    /// set). The rollbacks that go through a manager use its own budget.
    pub fn with_read_limit(mut self, limit: u64) -> Self {
        self.read_limit = limit;
        self
    }

    /// Query audit log with filters
    pub async fn query_log(&self, filter: &AuditFilter) -> Result<Vec<AuditEntry>> {
        self.audit_log.query(filter).await
    }

    /// Get audit statistics
    pub async fn stats(&self) -> Result<AuditStats> {
        self.audit_log.stats().await
    }

    /// Preview a rollback (dry run)
    pub async fn rollback_preview(
        &self,
        operation_id: &str,
        vault_path: &std::path::Path,
    ) -> Result<RollbackPreview> {
        let engine = RollbackEngine::new(self.audit_log.clone(), self.snapshot_store.clone())
            .with_read_limit(self.read_limit);
        engine.preview(operation_id, vault_path).await
    }

    /// Execute a rollback
    pub async fn rollback_execute(
        &self,
        operation_id: &str,
        vault_path: &std::path::Path,
    ) -> Result<RollbackResult> {
        let engine = RollbackEngine::new(self.audit_log.clone(), self.snapshot_store.clone())
            .with_read_limit(self.read_limit);
        engine.execute(operation_id, vault_path).await
    }

    /// Roll back `operation_id` through `manager`'s write path, like any
    /// other write: the vault's write lock, its protected-path policy, and a
    /// precondition that each file still holds what the plan was checked
    /// against, so a change racing the rollback is refused rather than lost.
    /// Unless `force` is set, a file changed since the operation is refused.
    /// A move is undone by moving the note back.
    ///
    /// The write path records it as a ROLLBACK entry carrying
    /// `rolled_back_operation` and the content it replaced, so it can be
    /// rolled back in turn; its id is the result's `audit_entry_id`.
    pub async fn rollback(
        &self,
        manager: &VaultManager,
        operation_id: &str,
        force: bool,
    ) -> Result<RollbackResult> {
        let engine = RollbackEngine::new(self.audit_log.clone(), self.snapshot_store.clone())
            .with_read_limit(manager.read_budget());
        let plan = engine
            .plan_undo(operation_id, manager.vault_path(), force)
            .await?;
        let path = plan.entry.path.clone();
        let result = |audit_entry_id: String| RollbackResult {
            operation_id: operation_id.to_string(),
            path: path.clone(),
            success: true,
            action_taken: plan.action(),
            audit_entry_id,
        };
        if plan.steps.is_empty() {
            return Ok(result(String::new()));
        }

        let metadata = serde_json::json!({
            "rolled_back_operation": operation_id,
            "rolled_back_type": plan.entry.operation.to_string(),
        });
        let change = ChangePlan::new(format!("Roll back {} of {}", plan.entry.operation, path))
            .with_metadata(metadata);
        let change = with_steps(change, &plan.steps, manager)?;
        manager.apply_changes(&change).await?.into_result()?;

        let recorded = self
            .audit_log
            .query(&AuditFilter::new().with_limit(20))
            .await?
            .into_iter()
            .find(|entry| {
                entry.metadata.get("rolled_back_operation")
                    == Some(&serde_json::Value::String(operation_id.to_string()))
            })
            .map(|entry| entry.id)
            .unwrap_or_default();
        Ok(result(recorded))
    }

    /// The entries of the transaction `transaction_id` (one write, batch or
    /// rollback) that `filter` keeps, newest first, up to its limit.
    pub async fn transaction_entries(
        &self,
        transaction_id: &str,
        filter: &AuditFilter,
    ) -> Result<Vec<AuditEntry>> {
        let mut entries = self.audit_log.transaction(transaction_id).await?;
        entries.reverse();
        Ok(entries
            .into_iter()
            .filter(|entry| {
                filter
                    .path
                    .as_deref()
                    .is_none_or(|path| entry.path.contains(path))
                    && filter
                        .operation
                        .as_ref()
                        .is_none_or(|operation| &entry.operation == operation)
            })
            .take(filter.limit)
            .collect())
    }

    /// Undo every operation of the transaction `transaction_id` (a batch, or
    /// every change one write made) as one plan, newest first, through
    /// `manager`'s write path. Each is checked as [`Self::rollback`] checks
    /// one: unless `force` is set, a note changed since refuses the whole
    /// undo, and nothing is written. The ROLLBACK entries it records share a
    /// transaction of their own, so the undo can be undone the same way.
    pub async fn rollback_transaction(
        &self,
        manager: &VaultManager,
        transaction_id: &str,
        force: bool,
    ) -> Result<TransactionRollbackResult> {
        let entries = self.audit_log.transaction(transaction_id).await?;
        if entries.is_empty() {
            return Err(Error::not_found(format!(
                "no audit entries for transaction {transaction_id}. Use audit_log to find one"
            )));
        }
        let engine = RollbackEngine::new(self.audit_log.clone(), self.snapshot_store.clone())
            .with_read_limit(manager.read_budget());
        let undone: Vec<String> = entries.iter().map(|entry| entry.id.clone()).collect();
        let rollback_id = ChangePlan::new_transaction_id();
        let mut change = ChangePlan::new(format!("Roll back transaction {transaction_id}"))
            .with_metadata(serde_json::json!({
                "rolled_back_transaction": transaction_id,
                "rolled_back_operations": undone,
            }))
            .with_transaction_id(rollback_id.clone());
        let mut paths = Vec::new();
        let mut steps = Vec::new();
        // A note a move replaced is put back by undoing the move itself.
        for entry in entries
            .into_iter()
            .rev()
            .filter(|e| !is_replaced_by_move(e))
        {
            let plan = engine
                .plan_entry(entry, manager.vault_path(), force)
                .await?;
            for step in plan.steps {
                paths.extend(step_paths(&step));
                steps.push(step);
            }
        }
        change = with_steps(change, &steps, manager)?;
        paths.dedup();
        if !change.changes.is_empty() {
            manager.apply_changes(&change).await?.into_result()?;
        }
        Ok(TransactionRollbackResult {
            action_taken: format!(
                "Rolled back {} operation{} of transaction {transaction_id}",
                undone.len(),
                if undone.len() == 1 { "" } else { "s" }
            ),
            transaction_id: transaction_id.to_string(),
            operations: undone,
            paths,
            rollback_transaction_id: (!change.changes.is_empty()).then_some(rollback_id),
        })
    }

    /// Get the snapshot store (for diff_note_version integration)
    pub fn snapshot_store(&self) -> &SnapshotStore {
        &self.snapshot_store
    }

    /// Get the audit log (for direct access)
    pub fn audit_log(&self) -> &AuditLog {
        &self.audit_log
    }
}
