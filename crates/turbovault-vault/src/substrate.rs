//! `WriteSubstrate` — the dispatch point behind `VaultManager` (write-
//! substrate-layering M3a, `turbovault-qae.4.1`).
//!
//! `VaultManager`'s mutators translate their `expected_hash` parameter into a
//! [`Precondition`], fold it into a one-change [`ChangePlan`], and hand it to
//! `self.substrate.apply(&plan)`. This module is where that plan actually
//! lands.
//!
//! **M3a scope:** only the [`DirectSubstrate`] arm sits on a production path
//! (VaultManager's mutators route through it). [`GitSubstrate`] is built and
//! unit-tested here but stays DORMANT — the server's `WriteTools::Git` /
//! `GitFileTools` still own the live git write path until M4 deletes them.
//! Temporary duplication of `GitFileTools::apply_txn`'s commit logic here is
//! deliberate (design §6.5 / migration §M3a).

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use tokio::sync::Mutex;

use turbovault_audit::{AuditEntry, AuditLog, OperationType, SnapshotStore};
use turbovault_core::{
    Change, ChangePlan, Error, Precondition, Result,
    atomic_write::write_guarded_under,
    create_dir_all_under,
    safe_fs::{self, VaultFiles},
};
use turbovault_git::{CommitHook, CommitLocks, VaultRepo};

/// Outcome of applying one [`ChangePlan`] to a substrate (design §6.3) — the
/// substrate-level analogue of `BatchResult`.
///
/// NOT `Clone`: [`Self::error`] carries a typed [`Error`], which is not
/// clonable (it wraps `io::Error`). Clone the individual fields instead.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct ApplyOutcome {
    /// `(vault-relative path, present-after-apply)` for every path that
    /// actually landed — feeds the manager's link-graph + file-cache update
    /// (R7). On a partial direct apply this is the prefix of the plan that
    /// ran before [`Self::failed_at`], NOT the whole plan.
    pub changed: Vec<(String, bool)>,
    /// git: the commit oid as hex. direct: `None`.
    pub commit: Option<String>,
    /// ID of the Git commit or the direct transaction.
    pub transaction_id: String,
    /// Whether the direct audit chain accepted all applied entries (None for Git).
    pub audit_durable: Option<bool>,
    /// Whether undo data was retained at the end of this apply.
    pub undo_available: bool,
    /// The write landed but checkout or audit finalization needs attention. Never replay.
    pub recovery_pending: bool,
    /// `true` when the plan was applied all-or-nothing: git always (one
    /// commit), direct only for a single-change plan. A multi-change direct
    /// plan is best-effort — sequential, no rollback — so it reports `false`
    /// whether or not it happened to run to completion.
    pub atomic: bool,
    /// The index into `plan.changes` of the change that stopped a
    /// best-effort direct apply; `None` when every change landed. Never
    /// `Some` on git, which aborts the whole plan instead.
    pub failed_at: Option<usize>,
    /// The typed error that stopped the apply loop — carried out alongside
    /// the accounting for what DID land, rather than discarded by a `?`.
    /// `Some` exactly when [`Self::failed_at`] is `Some`; see
    /// [`Self::into_result`] for the all-or-nothing callers that re-raise it.
    pub error: Option<Error>,
}

tokio::task_local! {
    static RECEIPTS: std::cell::RefCell<Vec<serde_json::Value>>;
}

/// Capture the effects of all manager writes in one request, including
/// helpers that ordinarily return only a path or a content hash.
pub async fn with_write_receipts<F: std::future::Future>(
    call: F,
) -> (F::Output, Vec<serde_json::Value>) {
    RECEIPTS
        .scope(Default::default(), async move {
            let response = call.await;
            (response, RECEIPTS.with(|r| r.take()))
        })
        .await
}

impl ApplyOutcome {
    pub(crate) fn capture(&self) {
        let _ = RECEIPTS.try_with(|receipts| {
            receipts.borrow_mut().push(serde_json::json!({
                "transaction_id": self.transaction_id,
                "commit": self.commit,
                "audit_durable": self.audit_durable,
                "undo_available": self.undo_available,
                "recovery_pending": self.recovery_pending,
                "partial": self.error.is_some() && !self.changed.is_empty(),
                "changed_paths": self.changed.len()
            }));
        });
    }

    /// Re-raise a best-effort apply's error, for callers that want
    /// all-or-nothing `Result` semantics (every single-op mutator, and the
    /// link-aware tool-layer writes). Callers run their post-apply index
    /// sync over [`Self::changed`] FIRST, so whatever landed is still
    /// indexed before the error surfaces.
    pub fn into_result(self) -> Result<Self> {
        match self.error {
            Some(e) => Err(e),
            None => Ok(self),
        }
    }
}

/// Dispatches a [`ChangePlan`] to whichever backend a vault is configured
/// for (design §6.3's `WriteSubstrate` enum).
pub enum WriteSubstrate {
    /// Writes files directly: temp file and atomic rename.
    Direct(DirectSubstrate),
    /// Commits each plan to Git, then writes it out.
    Git(GitSubstrate),
}

impl WriteSubstrate {
    /// Apply `plan` with the configured backend.
    pub async fn apply(&self, plan: &ChangePlan) -> Result<ApplyOutcome> {
        match self {
            WriteSubstrate::Direct(direct) => Box::pin(direct.apply(plan)).await,
            WriteSubstrate::Git(git) => git.apply(plan).await,
        }
    }

    /// The version token THIS substrate would compute for `bytes` if they
    /// were a path's current content — Direct: NFC-normalized sha256 hex (or
    /// raw sha256 for non-UTF-8); Git: git blob oid hex. For a caller that
    /// already has content in hand and wants to mint its own
    /// `Precondition::ExpectBlob` (e.g. a batch fold hashing a backlink
    /// source it just read), asking the manager's own substrate for the
    /// token — rather than assuming one hash convention — keeps the token
    /// valid whichever backend eventually applies the plan.
    pub fn hash_bytes(&self, bytes: &[u8]) -> Result<String> {
        match self {
            WriteSubstrate::Direct(_) => Ok(hash_bytes(bytes)),
            WriteSubstrate::Git(_) => VaultRepo::blob_oid_of(bytes)
                .map(|oid| oid.to_string())
                .map_err(git_err_to_core),
        }
    }
}

/// Derive `ApplyOutcome.changed` from a plan's changes alone (design §6.3):
/// `Upsert`/`Remove` map straight through; `Rename` reports both endpoints
/// (`from` absent, `to` present) — matching the git substrate's materialize
/// call. Shared by both substrates so "which paths does this plan touch, and
/// are they present afterwards" has one definition.
fn changes_to_outcome(changes: &[Change]) -> Vec<(String, bool)> {
    let mut out = Vec::with_capacity(changes.len());
    for change in changes {
        match change {
            Change::Upsert { path, .. } => out.push((path.clone(), true)),
            Change::Remove { path } => out.push((path.clone(), false)),
            Change::Rename { from, to } => {
                out.push((from.clone(), false));
                out.push((to.clone(), true));
            }
        }
    }
    out
}

/// Refuse a plan that changes one path twice, as the Git substrate does.
///
/// Two changes to one path have no single meaning, and applied in order
/// they are destructive: a move planned as "write the destination, then
/// remove the source" deleted the note when both were the same file. Both
/// ends of a rename count, so a rename onto itself is refused too.
fn ensure_one_change_per_path(plan: &ChangePlan) -> Result<()> {
    let mut exact = std::collections::HashSet::new();
    let mut folded_writes = std::collections::HashSet::new();
    let mut folded_removes = std::collections::HashSet::new();
    for change in &plan.changes {
        match change {
            Change::Upsert { path, .. } => {
                let key = turbovault_core::fold_file_name(path);
                if !exact.insert(path.as_str()) || !folded_writes.insert(key) {
                    return Err(Error::validation_error(format!(
                        "duplicate change for path {path} in one plan"
                    )));
                }
            }
            Change::Remove { path } => {
                let key = turbovault_core::fold_file_name(path);
                if !exact.insert(path.as_str()) || !folded_removes.insert(key) {
                    return Err(Error::validation_error(format!(
                        "duplicate change for path {path} in one plan"
                    )));
                }
            }
            Change::Rename { from, to } => {
                let from_key = turbovault_core::fold_file_name(from);
                let to_key = turbovault_core::fold_file_name(to);
                if !exact.insert(from.as_str())
                    || !exact.insert(to.as_str())
                    || !folded_removes.insert(from_key)
                    || !folded_writes.insert(to_key)
                {
                    let path = if from == to { to } else { from };
                    return Err(Error::validation_error(format!(
                        "duplicate change for path {path} in one plan"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// A file's bytes, or `None` when it does not exist.
///
/// Any other failure is an error, not an absence. Reading "could not read" as
/// "was not there" recorded an overwrite as a create and dropped the
/// pre-image a rollback needs.
///
/// A symlink there is read through where `files` allows it, so undo data
/// holds the note's text as a read of it shows it. The write that follows
/// replaces the link rather than its target (see `write_atomic`).
async fn read_if_present(
    files: &VaultFiles,
    rel: &str,
    path: &std::path::Path,
    limit: u64,
) -> Result<Option<Vec<u8>>> {
    let (files, path) = (files.clone(), path.to_owned());
    match tokio::task::spawn_blocking(move || files.read(&path, limit))
        .await
        .map_err(|_| Error::other("preimage read interrupted"))?
    {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // A refused link or file is said with the note's name, as a read of
        // it is. Any other failure keeps the plain I/O error it always was.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => Err(Error::io_at(rel, e)),
        Err(e) => Err(Error::io(e)),
    }
}

/// sha256 hex of `bytes` — NFC-normalized (via [`compute_hash`]) when the
/// bytes are valid UTF-8 text (matching every text CAS token in the
/// codebase), raw sha256 otherwise (matching `move_file`'s pre-M3a fallback
/// for non-UTF-8 attachments).
fn hash_bytes(bytes: &[u8]) -> String {
    turbovault_core::compute_hash_bytes(bytes)
}

// ---------------------------------------------------------------------------
// DirectSubstrate
// ---------------------------------------------------------------------------

/// The non-git write path (design §6.4) — the pre-M3a `VaultManager` mutator
/// bodies (`write_file`/`delete_file`/`move_file`), extracted behind the
/// substrate boundary.
///
/// Does fs-write + precondition + audit ONLY (deliverable decision 3 of the
/// M3a DoD): it returns the changed paths and the manager updates the link
/// graph + file cache after `apply` returns (R7).
pub struct DirectSubstrate {
    pub(crate) require_audit: bool,
    limit: u64,
    vault_path: PathBuf,
    /// How a file is read for its undo data and its recheck: a note that is
    /// a symlink reads through only where [`VaultFiles`] allows.
    files: VaultFiles,
    /// R6: serializes the check-preconditions -> apply window in-process,
    /// closing the TOCTOU window the pre-M3a per-op mutators left open
    /// between their hash check and their write. Other processes writing the
    /// same vault are kept out by the file lock `apply` also takes.
    ///
    /// ponytail: substrate-wide, not per-path — every Direct-backend write
    /// serializes behind this one mutex for the duration of its fs I/O,
    /// even across unrelated files. Upgrade to a per-path lock table if
    /// write concurrency on a large vault ever proves observably slow.
    write_lock: Mutex<()>,
    audit_log: Option<Arc<AuditLog>>,
    snapshot_store: Option<Arc<SnapshotStore>>,
}

impl DirectSubstrate {
    /// A direct substrate writing into `vault_path`.
    pub fn new(vault_path: PathBuf) -> Self {
        Self {
            files: VaultFiles::new(vault_path.clone(), [] as [&str; 0]),
            vault_path,
            limit: 10 * 1024 * 1024,
            require_audit: false,
            write_lock: Mutex::new(()),
            audit_log: None,
            snapshot_store: None,
        }
    }

    /// Read files as `files` does, which knows the vault's protected names.
    pub(crate) fn with_files(mut self, files: VaultFiles) -> Self {
        self.files = files;
        self
    }

    pub(crate) fn with_limit(mut self, limit: u64) -> Self {
        self.limit = limit;
        self
    }

    /// Wired by `VaultManager::set_audit_log` — the Direct arm owns the
    /// audit/snapshot recording responsibility (deliverable decision 3).
    pub fn set_audit_log(&mut self, audit_log: Arc<AuditLog>, snapshot_store: Arc<SnapshotStore>) {
        self.audit_log = Some(audit_log);
        self.snapshot_store = Some(snapshot_store);
    }

    fn full_path(&self, rel: &str) -> PathBuf {
        self.vault_path.join(rel)
    }

    /// Take the vault's cross-process write lock, an advisory lock on
    /// `.turbovault/write.lock`, waiting for any other holder.
    ///
    /// Every write starts here, so this is also where a vault whose folder is
    /// gone is refused. `.turbovault` is created one level deep, never
    /// together with the folder above it: a vault on a drive that was
    /// unplugged must stay missing, not come back as a new, empty folder that
    /// the next freshness pass would take for the vault.
    async fn lock_vault(&self) -> Result<std::fs::File> {
        let state_dir = self.vault_path.join(".turbovault");
        let locked = tokio::task::spawn_blocking(move || {
            match std::fs::create_dir(&state_dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            safe_fs::require_real_dir(&state_dir)?;
            let file =
                safe_fs::owner_only(safe_fs::no_follow(std::fs::OpenOptions::new().create(true)))
                    .truncate(false)
                    .write(true)
                    .open(state_dir.join("write.lock"))?;
            file.lock()?;
            Ok(file)
        })
        .await
        .map_err(|e| Error::other(format!("vault lock task failed: {e}")))?;
        locked.map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => self.vault_folder_missing(),
            _ => Error::io(e),
        })
    }

    /// The error for a write to a vault whose root folder isn't there.
    fn vault_folder_missing(&self) -> Error {
        Error::config_error(format!(
            "the vault folder is missing: {}. Nothing was written. If the vault is on a \
             removable or network drive, reconnect it and try again",
            self.vault_path.display()
        ))
    }

    /// Apply `plan`: its preconditions are all checked before anything is
    /// written, then its changes land in order. A failure partway leaves the
    /// earlier changes in place and says which change failed. A plan that
    /// changes one path twice is refused before anything is checked.
    pub async fn apply(&self, plan: &ChangePlan) -> Result<ApplyOutcome> {
        ensure_one_change_per_path(plan)?;
        if self.require_audit && self.audit_log.is_none() {
            return Err(Error::other(
                "Direct writes are disabled until audit storage is available. Repair the vault audit directory and reopen the vault.",
            ));
        }
        let _guard = self.write_lock.lock().await;
        // The in-process lock orders this process's writes; the file lock
        // orders them against other processes writing the same vault (one
        // per Claude Desktop conversation), as the git backend's does.
        // Released when the handle drops at the end of the apply.
        let _vault_lock = self.lock_vault().await?;
        let intent = self.vault_path.join(".turbovault/audit/pending-audit.json");
        match tokio::fs::symlink_metadata(&intent).await {
            Ok(_) => {
                return Err(Error::other(
                    "Previous write requires audit reconciliation. Inspect .turbovault/audit/pending-audit.json before writing again.",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io(e)),
        }

        // Every precondition is checked against current on-disk bytes before
        // any change is applied — a stale read aborts the whole plan with
        // nothing written (mirrors the git substrate's reconsideration
        // domino, design §6.1/§6.2).
        for (path, precondition) in &plan.preconditions {
            // Anything other than "absent" (e.g. EACCES) is a real I/O
            // failure, not a precondition mismatch.
            let before =
                read_if_present(&self.files, path, &self.full_path(path), self.limit).await?;
            Self::check_precondition(path, precondition, before.as_deref())?;
        }

        // Past the gate the apply is BEST-EFFORT (design R4): the changes run
        // in order, the first failure stops the loop, and nothing already
        // written is rolled back. A single-change plan is still all-or-
        // nothing by construction — one change either lands or does not.
        let atomic = plan.changes.len() <= 1;

        // The plan's metadata rides down to every audit entry it produces: one
        // plan is one logical mutation, so its entries share one origin. A
        // partially-applied plan still stamps the entries that landed, which
        // is what lets a consumer attribute the prefix it can see.
        // The same goes for its transaction id: the one the plan names, or a
        // fresh one, so every entry of one write, batch or rollback can be
        // found and undone together.
        let recorded = Recorded {
            metadata: plan.metadata.as_ref(),
            transaction_id: plan
                .transaction_id()
                .map_or_else(ChangePlan::new_transaction_id, str::to_string),
        };

        let mut outcome = ApplyOutcome {
            atomic,
            transaction_id: recorded.transaction_id.clone(),
            audit_durable: Some(self.audit_log.is_some()),
            ..Default::default()
        };
        let mut snapshots = Vec::new();
        for (idx, change) in plan.changes.iter().enumerate() {
            let applied = if outcome.recovery_pending {
                Err(Error::other(
                    "Stopped after a landed write with unfinished audit. Reconcile before continuing.",
                ))
            } else {
                Box::pin(self.apply_change(change, plan, &recorded, &intent)).await
            };
            match applied {
                Ok(entries) => {
                    if let Some(log) = &self.audit_log {
                        for entry in &entries {
                            if let Some(id) = &entry.before_snapshot_id {
                                snapshots.push(id.clone());
                            }
                            if log.record(entry).await.is_err() {
                                outcome.audit_durable = Some(false);
                                outcome.recovery_pending = true;
                                break;
                            }
                        }
                        if !outcome.recovery_pending
                            && tokio::fs::remove_file(&intent).await.is_err()
                        {
                            outcome.recovery_pending = true;
                        }
                        if outcome.recovery_pending {
                            tracing::error!("Write applied. Pending audit requires reconciliation");
                        }
                    }
                }
                Err(e) => {
                    outcome.failed_at = Some(idx);
                    outcome.error = Some(e);
                    break;
                }
            }
        }
        let count = outcome.failed_at.unwrap_or(plan.changes.len());
        outcome.changed = changes_to_outcome(&plan.changes[..count]);
        outcome.undo_available = count > 0
            && outcome.audit_durable == Some(true)
            && self
                .snapshot_store
                .as_ref()
                .is_some_and(|store| snapshots.iter().all(|id| store.exists(id)));
        Ok(outcome)
    }

    /// Enforced working-tree CAS: `apply` reads the current on-disk bytes and
    /// passes them as `before` (under the R6 write lock); a mismatch here aborts
    /// the plan with `ConcurrencyError`. A behavior-preserving translation of
    /// the pre-M3a per-mutator `expected_hash` checks
    /// (write_file/delete_file/move_file, manager.rs ~L184/L406/L472) onto the
    /// four [`Precondition`] variants. `apply` holds both the in-process and
    /// the cross-process write lock around it (R6).
    fn check_precondition(
        path: &str,
        precondition: &Precondition,
        before: Option<&[u8]>,
    ) -> Result<()> {
        match precondition {
            Precondition::Blind => Ok(()),
            Precondition::ExpectAbsent => match before {
                None => Ok(()),
                Some(_) => Err(Error::concurrency_error(format!(
                    "File already exists at '{path}'; expected it to be absent."
                ))),
            },
            // The path is not there, which is a not-found rather than a
            // changed-underneath refusal (the missing-target rule, see
            // docs/write-safety-suite/README.md).
            Precondition::ExpectExists => match before {
                Some(_) => Ok(()),
                None => Err(Error::file_not_found(path)),
            },
            Precondition::ExpectBlob(expected) => match before {
                Some(bytes) => {
                    let actual = hash_bytes(bytes);
                    if &actual == expected {
                        Ok(())
                    } else {
                        Err(Error::concurrency_error(format!(
                            "File modified since last read: '{path}'. Expected hash: {expected}, actual: {actual}. Re-read the file and retry."
                        )))
                    }
                }
                None => Err(Error::concurrency_error(format!(
                    "File does not exist at '{path}', but expected_hash '{expected}' was provided. The file may have been deleted."
                ))),
            },
        }
    }

    async fn current(&self, path: &str, plan: &ChangePlan) -> Result<Option<Vec<u8>>> {
        let bytes = read_if_present(&self.files, path, &self.full_path(path), self.limit).await?;
        for (rel, expected) in &plan.preconditions {
            if rel == path {
                Self::check_precondition(path, expected, bytes.as_deref())?;
            }
        }
        Ok(bytes)
    }

    /// Prepare undo data and a durable description before publishing each
    /// change. Leave the intent in place on interruption or append failure.
    async fn apply_change(
        &self,
        change: &Change,
        plan: &ChangePlan,
        recorded: &Recorded<'_>,
        intent: &std::path::Path,
    ) -> Result<Vec<AuditEntry>> {
        let (path, to) = match change {
            Change::Upsert { path, .. } | Change::Remove { path } => (path, None),
            Change::Rename { from, to } => (from, Some(to)),
        };
        let source = self.full_path(path);
        let before = self.current(path, plan).await?;
        let (operation, after) = match change {
            Change::Upsert { content, .. } => (
                if before.is_some() {
                    OperationType::Update
                } else {
                    OperationType::Create
                },
                Some(content.as_slice()),
            ),
            Change::Remove { .. } => (OperationType::Delete, None),
            Change::Rename { .. } => (OperationType::Move, before.as_deref()),
        };
        if before.is_none() && !matches!(change, Change::Upsert { .. }) {
            return Err(Error::file_not_found(path));
        }
        let mut entries = Vec::new();
        let destination = if let Some(to) = to {
            let target = self.full_path(to);
            let case_only = same_file(&source, &target);
            let replaced = self.current(to, plan).await?;
            if !case_only
                && let Some(bytes) = &replaced
                && self.audit_log.is_some()
            {
                let marked = mark_replaced_by_move(recorded.metadata);
                let companion = Recorded {
                    metadata: marked.as_ref(),
                    transaction_id: recorded.transaction_id.clone(),
                };
                entries.push(
                    self.prepare_entry(
                        to,
                        OperationType::Update,
                        Some(bytes),
                        after,
                        None,
                        &companion,
                    )
                    .await?,
                );
            }
            Some((target, replaced))
        } else {
            None
        };
        let root = self.vault_path.clone();
        if self.audit_log.is_some() {
            entries.push(
                self.prepare_entry(
                    path,
                    operation,
                    before.as_deref(),
                    after,
                    to.map(String::as_str),
                    recorded,
                )
                .await?,
            );
            let data = serde_json::to_vec(&entries).map_err(|e| Error::other(e.to_string()))?;
            let (base, pending) = (root.join(".turbovault/audit"), intent.to_owned());
            tokio::task::spawn_blocking(move || {
                safe_fs::require_real_dir(&base)?;
                write_guarded_under(&base, &pending, &data, true, || Ok(()))
            })
            .await
            .map_err(|_| Error::other("Audit preparation interrupted"))?
            .map_err(Error::io)?;
        }
        let limit = self.limit;
        let files = self.files.clone();
        let content = if let Change::Upsert { content, .. } = change {
            Some(content.clone())
        } else {
            None
        };
        let publish = tokio::task::spawn_blocking(move || {
            let recheck = || unchanged(&files, &source, before.as_deref(), limit);
            if let Some(bytes) = content {
                // Nothing is there to replace, but a symlink to nothing may be:
                // a create refuses any name that is taken, and that link is
                // one the write is entitled to replace, as it replaces a link
                // to a note.
                let create = before.is_none() && std::fs::symlink_metadata(&source).is_err();
                return write_guarded_under(&root, &source, &bytes, create, recheck);
            }
            if let Some((target, replaced)) = destination {
                let target_parent = target.parent().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "destination has no parent directory",
                    )
                })?;
                create_dir_all_under(&root, target_parent)?;
                recheck()?;
                if replaced.is_none() && std::fs::symlink_metadata(&target).is_err() {
                    rename_new(&source, &target)
                } else {
                    unchanged(&files, &target, replaced.as_deref(), limit)?;
                    std::fs::rename(source, target)
                }
            } else {
                recheck()?;
                std::fs::remove_file(source)
            }
        })
        .await
        .map_err(|_| {
            Error::other("Write interrupted. Check the file and pending audit before retrying")
        })?;
        if let Err(e) = publish {
            if !entries.is_empty() {
                let _ = tokio::fs::remove_file(intent).await;
            }
            return Err(publish_error(change, path, e));
        }
        Ok(entries)
    }

    async fn prepare_entry(
        &self,
        rel_path: &str,
        operation: OperationType,
        before: Option<&[u8]>,
        after: Option<&[u8]>,
        new_path: Option<&str>,
        recorded: &Recorded<'_>,
    ) -> Result<AuditEntry> {
        let snapshot_store = self
            .snapshot_store
            .as_ref()
            .ok_or_else(|| Error::other("Missing snapshot store"))?;
        let metadata = recorded.metadata;

        // A rollback applied through the write path is recorded as the
        // rollback it is, with the content it replaced as its before-state,
        // so it can be rolled back in turn.
        let is_rollback = metadata.is_some_and(|m| {
            m.get("rolled_back_operation").is_some() || m.get("rolled_back_transaction").is_some()
        });
        let operation = if is_rollback {
            OperationType::Rollback
        } else {
            operation
        };
        let mut entry = AuditEntry::new(operation, rel_path)
            .with_transaction_id(recorded.transaction_id.clone());
        if let Some(new_path) = new_path {
            entry = entry.with_new_path(new_path);
        }
        // Verbatim: the caller's metadata is not interpreted here, only
        // carried. A rollback's also says whether its path was absent before
        // and after it, which is what undoing it in turn needs.
        if let Some(metadata) = metadata {
            let mut metadata = metadata.clone();
            if is_rollback && let Some(object) = metadata.as_object_mut() {
                object.insert("before_absent".into(), before.is_none().into());
                object.insert("after_absent".into(), after.is_none().into());
            }
            entry = entry.with_metadata(metadata);
        }

        entry.context = turbovault_audit::AuditContext::current();
        if let Some(before) = before {
            entry = entry.with_before(
                hash_bytes(before),
                snapshot_store.store_bytes(before).await?,
            );
        }
        if let Some(after) = after {
            entry = entry.with_after(hash_bytes(after), snapshot_store.store_bytes(after).await?);
        }
        if let Some(id) = &entry.before_snapshot_id
            && !snapshot_store.exists(id)
        {
            return Err(Error::other(
                "Snapshot retention removed the preimage. Adjust retention before writing.",
            ));
        }
        Ok(entry)
    }
}

fn unchanged(
    files: &VaultFiles,
    path: &std::path::Path,
    before: Option<&[u8]>,
    limit: u64,
) -> std::io::Result<()> {
    match (files.read(path, limit), before) {
        (Ok(now), Some(old)) if now == old => Ok(()),
        (Err(e), None) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        (Err(e), _) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Err(std::io::ErrorKind::AlreadyExists.into()),
    }
}

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn rename_new(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn rename_new(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |path: &std::path::Path| -> std::io::Result<Vec<u16>> {
        let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        units.push(0);
        Ok(units)
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both buffers are NUL-terminated UTF-16 strings alive for the
    // synchronous call. Zero flags prohibit replacement and cross-device copy.
    if unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), 0)
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(
    windows,
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android"
)))]
fn rename_new(_: &std::path::Path, _: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Exclusive rename unavailable on this platform",
    ))
}

/// `metadata` marked as the record of a note a move replaced
/// (`replaced_by_move`), which undoing the move restores.
fn mark_replaced_by_move(metadata: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    let mut marked = metadata.cloned().unwrap_or_else(|| serde_json::json!({}));
    if let Some(object) = marked.as_object_mut() {
        object.insert("replaced_by_move".into(), true.into());
    }
    Some(marked)
}

/// Whether `a` and `b` name one file: a rename that only changes the case of
/// a name, on a filesystem that ignores case. Uses `symlink_metadata` so a
/// symlink pointing to the target is never treated as the target itself.
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        #[cfg(unix)]
        (Ok(a), Ok(b)) => {
            use std::os::unix::fs::MetadataExt;
            (a.dev(), a.ino()) == (b.dev(), b.ino())
        }
        #[cfg(not(unix))]
        (Ok(ma), Ok(mb)) => {
            !ma.file_type().is_symlink()
                && !mb.file_type().is_symlink()
                && std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok()
        }
        _ => false,
    }
}

/// What every audit entry of one plan is recorded with.
struct Recorded<'a> {
    /// The plan's metadata, carried verbatim.
    metadata: Option<&'a serde_json::Value>,
    /// The plan's transaction id.
    transaction_id: String,
}

// ---------------------------------------------------------------------------
// GitSubstrate — dormant in M3a (design §6.5)
// ---------------------------------------------------------------------------

/// turbovault-a0l (PERF-1): a per-vault cached substrate handle. `VaultRepo`
/// wraps a `git2::Repository`, which is `Send + !Sync`, so it lives behind a
/// `std::sync::Mutex`. Duplicated from the tools-layer `GitFileTools`
/// (deliberate temporary duplication — M4 deletes `GitFileTools`).
pub type CachedRepo = Arc<std::sync::Mutex<VaultRepo>>;

/// Callback invoked **before** returning a `ConcurrencyError` from
/// [`GitSubstrate::apply`] (GWS.14b). Duplicated from the tools-layer
/// `GitFileTools::CasCollisionFlush`.
pub type CasCollisionFlush = Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// The git write path (design §6.5) — `GitFileTools::apply_txn` +
/// `run_txn` (`git_file_tools.rs:1132`/`:1205`), relocated. **Dormant in
/// M3a**: nothing on the production path constructs or calls this yet — the
/// server's `GitFileTools` is still the live git write surface until M4.
/// Built + unit-tested here so M4's migration is a rewire, not a rewrite.
pub struct GitSubstrate {
    vault_path: PathBuf,
    commit_locks: Arc<CommitLocks>,
    commit_hook: Option<CommitHook>,
    flush_on_collision: Option<CasCollisionFlush>,
    include_ignored: bool,
    cached_repo: Option<CachedRepo>,
}

impl GitSubstrate {
    /// `include_ignored` mirrors `VaultGitConfig::include_ignored`
    /// (turbovault-lri) — `false` refuses a plan touching a gitignored path.
    pub fn new(vault_path: PathBuf, include_ignored: bool) -> Self {
        Self {
            vault_path,
            commit_locks: Arc::new(CommitLocks::new()),
            commit_hook: None,
            flush_on_collision: None,
            include_ignored,
            cached_repo: None,
        }
    }

    /// write-substrate-layering M4c (bite 3a, turbovault-qae.5.3): the
    /// reindex-wired constructor `VaultManager::new` uses on a git vault.
    /// Binds the commit hook (enqueues each commit onto the manager's
    /// `ReindexQueue`), a pre-opened cached repo (closes M4b gap #3 —
    /// per-call open), and the CAS-collision flush (drains the queue before a
    /// `ConcurrencyError` surfaces, GWS.14b). `commit_locks` is the registry
    /// baked into `cached_repo`; it is kept in the field for the
    /// never-taken per-call-open branch so both agree.
    pub fn with_reindex(
        vault_path: PathBuf,
        include_ignored: bool,
        commit_locks: Arc<CommitLocks>,
        commit_hook: CommitHook,
        cached_repo: CachedRepo,
        flush_on_collision: CasCollisionFlush,
    ) -> Self {
        Self {
            vault_path,
            commit_locks,
            commit_hook: Some(commit_hook),
            flush_on_collision: Some(flush_on_collision),
            include_ignored,
            cached_repo: Some(cached_repo),
        }
    }

    /// Apply `plan` as one commit: all of it lands or none of it does.
    pub async fn apply(&self, plan: &ChangePlan) -> Result<ApplyOutcome> {
        let mut plan_owned = plan.clone();
        // A plan that names its transaction says so in a trailer, so
        // `audit_log` and `rollback_note` can find its commit by that id.
        if let Some(id) = plan.transaction_id() {
            plan_owned.message = format!("{}\n\nTurboVault-Transaction: {id}", plan.message);
        }
        let include_ignored = self.include_ignored;
        // `VaultRepo` is `Send` but `!Sync`; the substrate work is blocking
        // libgit2, so it moves to the blocking pool (mirrors `apply_txn`).
        let result = match &self.cached_repo {
            Some(cached) => {
                let cached = Arc::clone(cached);
                tokio::task::spawn_blocking(move || {
                    let repo = cached
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    run_plan(&repo, &plan_owned, include_ignored)
                })
                .await
                .map_err(|e| Error::other(format!("git changeset task failed: {}", e)))?
            }
            None => {
                let vault_path = self.vault_path.clone();
                let locks = Arc::clone(&self.commit_locks);
                let hook = self.commit_hook.clone();
                tokio::task::spawn_blocking(move || {
                    let repo = match hook {
                        Some(h) => VaultRepo::open_with_locks_and_hook(&vault_path, locks, h),
                        None => VaultRepo::open_with_locks(&vault_path, locks),
                    }
                    .map_err(git_err_to_core)?;
                    run_plan(&repo, &plan_owned, include_ignored)
                })
                .await
                .map_err(|e| Error::other(format!("git changeset task failed: {}", e)))?
            }
        };

        // GWS.14b: on the reconsideration-domino abort, drain the reindex
        // queue BEFORE returning the error so a re-read sees coherent
        // derived state.
        if let Err(ref e) = result
            && matches!(e, Error::ConcurrencyError { .. })
            && let Some(flush) = &self.flush_on_collision
            && let Err(flush_err) = flush().await
        {
            tracing::warn!(
                "GWS.14b CAS-collision flush failed (returning original error): {}",
                flush_err
            );
        }

        let (changeset, recovery_pending) = result?;
        // turbovault-4nc: an identity-tree write commits nothing — nothing
        // changed for the manager's graph/cache to sync either.
        let changed = if changeset.no_op {
            Vec::new()
        } else {
            changes_to_outcome(&plan.changes)
        };
        Ok(ApplyOutcome {
            changed,
            transaction_id: plan
                .transaction_id()
                .map(str::to_owned)
                .unwrap_or_else(|| changeset.commit.to_string()),
            audit_durable: None,
            undo_available: !changeset.no_op,
            commit: Some(changeset.commit.to_string()),
            recovery_pending,
            // One commit, all-or-nothing: git never leaves a partial, so it
            // never reports one either.
            atomic: true,
            failed_at: None,
            error: None,
        })
    }
}

/// Run one plan against an already-open `repo`: the turbovault-lri gitignore
/// gate (when `include_ignored == false`), then `commit_changeset`. Ports
/// `git_file_tools::run_txn` verbatim.
fn run_plan(
    repo: &VaultRepo,
    plan: &ChangePlan,
    include_ignored: bool,
) -> Result<(turbovault_git::ChangesetResult, bool)> {
    if !include_ignored {
        for changed in plan.touched_paths() {
            if repo.is_path_ignored(&changed).map_err(git_err_to_core)? {
                return Err(Error::config_error(format!(
                    "'{changed}' is matched by .gitignore, and this vault sets \
                     git.include_ignored: false, so it isn't written. Set include_ignored to \
                     true, or change .gitignore"
                )));
            }
        }
    }
    match repo.commit_changeset(plan) {
        Ok(done) => Ok((done, false)),
        Err(turbovault_git::Error::Committed { commit, .. }) => {
            tracing::warn!(%commit, "Git commit durable, working tree recovery pending");
            Ok((
                turbovault_git::ChangesetResult {
                    commit,
                    paths: plan.touched_paths(),
                    no_op: false,
                },
                true,
            ))
        }
        Err(e) => Err(git_err_to_core(e)),
    }
}

/// Translate a substrate error into the core error space. An error the
/// caller can act on keeps its kind: "changed underneath us" as
/// `ConcurrencyError`, a path that is not there as `FileNotFound`, a vault
/// set up in a way the write can't go ahead in (the configured branch isn't
/// checked out) as `ConfigError`, and a write the vault can't take (a path
/// inside a submodule) as `ValidationError`. Everything else becomes an
/// `Other` describing the substrate failure.
fn git_err_to_core(e: turbovault_git::Error) -> Error {
    match e {
        turbovault_git::Error::Core(
            error @ (turbovault_core::Error::ConcurrencyError { .. }
            | turbovault_core::Error::FileNotFound { .. }
            | turbovault_core::Error::ConfigError { .. }
            | turbovault_core::Error::ValidationError { .. }),
        ) => error,
        other => Error::other(format!("git substrate error: {}", other)),
    }
}

/// The error for a change that failed to publish. A delete whose file is
/// gone is a missing file. A write or move keeps the plain I/O error, as
/// 4.2 did and as a folder that can't be made reports it: there a not-found
/// means a folder on the way couldn't be used (a file in place of a folder,
/// which Windows reports as a missing path and Unix as not a directory),
/// not that the note is missing.
fn publish_error(change: &Change, path: &str, e: std::io::Error) -> Error {
    match (change, e.kind()) {
        (_, std::io::ErrorKind::AlreadyExists) => Error::concurrency_error(format!(
            "File changed during write at '{path}'. Read again."
        )),
        (Change::Remove { .. }, _) => Error::io_at(path, e),
        _ => Error::io(e),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_write_blocked_on_the_way_is_an_io_error_on_every_platform() {
        let windows_style = || std::io::Error::from(std::io::ErrorKind::NotFound);
        let write = Change::Upsert {
            path: "blocker.md/child.md".into(),
            content: b"x".to_vec(),
        };
        let error = super::publish_error(&write, "blocker.md/child.md", windows_style());
        assert!(
            matches!(error, Error::Io(_)) && error.to_string().starts_with("I/O error:"),
            "{error}"
        );
        let delete = Change::Remove {
            path: "gone.md".into(),
        };
        let error = super::publish_error(&delete, "gone.md", windows_style());
        assert!(matches!(error, Error::FileNotFound { .. }), "{error}");
    }
    use super::*;
    use crate::edit::compute_hash;
    use tempfile::TempDir;

    fn direct(tmp: &TempDir) -> DirectSubstrate {
        DirectSubstrate::new(tmp.path().to_path_buf())
    }

    #[test]
    fn git_not_found_and_concurrency_keep_their_kind_through_the_core_mapping() {
        let not_found = turbovault_git::Error::Core(Error::file_not_found("ghost.md"));
        assert!(matches!(
            git_err_to_core(not_found),
            Error::FileNotFound { .. }
        ));
        let stale = turbovault_git::Error::Core(Error::concurrency_error("stale"));
        assert!(matches!(
            git_err_to_core(stale),
            Error::ConcurrencyError { .. }
        ));
    }

    // -------- DirectSubstrate::apply — Upsert/Remove/Rename --------

    #[tokio::test]
    async fn failed_snapshot_keeps_original_and_failed_append_stops_next_change() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("saved.md");
        std::fs::write(&path, "original").unwrap();
        let log = Arc::new(AuditLog::new(tmp.path()).await.unwrap());
        let mut sub = direct(&tmp);
        let store = SnapshotStore::new(tmp.path().join("missing"));
        sub.set_audit_log(log.clone(), Arc::new(store));
        let plan = ChangePlan::new("save")
            .upsert("saved.md", "replacement")
            .create("next.md", "next");
        let refused = sub.apply(&plan).await.unwrap();
        assert_eq!(refused.failed_at, Some(0));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        let store = SnapshotStore::new(log.snapshot_dir().to_owned());
        sub.set_audit_log(log, Arc::new(store));
        let dir = tmp.path().join(".turbovault/audit");
        let file = dir.join("operations.jsonl");
        if file.exists() {
            std::fs::rename(&file, dir.join("original-log")).unwrap();
        }
        std::fs::create_dir(file).unwrap();
        let partial = sub.apply(&plan).await.unwrap();
        assert_eq!(partial.failed_at, Some(1));
        assert_eq!(partial.audit_durable, Some(false));
        assert!(!partial.undo_available);
        assert!(partial.recovery_pending);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replacement");
        assert!(!tmp.path().join("next.md").exists());
        let intent: Vec<AuditEntry> =
            serde_json::from_slice(&std::fs::read(dir.join("pending-audit.json")).unwrap())
                .unwrap();
        assert_eq!(
            intent[0].transaction_id.as_deref(),
            Some(partial.transaction_id.as_str())
        );
        assert!(sub.apply(&plan).await.is_err());
    }

    #[test]
    fn editor_save_at_publication_is_preserved() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("saved.md");
        for create in [true, false] {
            let result = write_guarded_under(tmp.path(), &path, b"ours", create, || {
                std::fs::write(&path, b"external")?;
                if create {
                    Ok(())
                } else {
                    unchanged(
                        &VaultFiles::new(tmp.path(), [] as [&str; 0]),
                        &path,
                        Some(b"previous"),
                        100,
                    )
                }
            });
            assert_eq!(
                result.unwrap_err().kind(),
                std::io::ErrorKind::AlreadyExists
            );
            assert_eq!(std::fs::read(&path).unwrap(), b"external");
        }
    }

    #[tokio::test]
    async fn upsert_creates_file_and_reports_present() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        let plan = ChangePlan::new("create").create("a.md", "alpha");

        let outcome = sub.apply(&plan).await.unwrap();

        assert_eq!(outcome.changed, vec![("a.md".to_string(), true)]);
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("a.md"))
                .await
                .unwrap(),
            "alpha"
        );
    }

    /// A plan that writes a path and then removes it deleted the note a
    /// move had just written onto itself. It is refused with nothing applied,
    /// and so is a rename onto itself.
    #[tokio::test]
    async fn a_plan_that_changes_one_path_twice_is_refused() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("a.md", "alpha"))
            .await
            .unwrap();

        let write_then_remove = ChangePlan::new("move")
            .upsert("a.md", "alpha")
            .remove("a.md");
        let onto_itself = ChangePlan::new("rename").with_change(Change::Rename {
            from: "a.md".into(),
            to: "a.md".into(),
        });
        for plan in [write_then_remove, onto_itself] {
            let error = sub.apply(&plan).await.unwrap_err();
            assert!(matches!(error, Error::ValidationError { .. }), "{error}");
            assert!(error.to_string().contains("a.md"), "{error}");
        }
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("a.md"))
                .await
                .unwrap(),
            "alpha"
        );
    }

    #[tokio::test]
    async fn remove_deletes_file_and_reports_absent() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("a.md", "alpha"))
            .await
            .unwrap();
        let hash = compute_hash("alpha");

        let outcome = sub
            .apply(&ChangePlan::new("delete").delete("a.md", hash))
            .await
            .unwrap();

        assert_eq!(outcome.changed, vec![("a.md".to_string(), false)]);
        assert!(!tmp.path().join("a.md").exists());
    }

    #[tokio::test]
    async fn rename_moves_content_and_reports_both_endpoints() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("old.md", "body"))
            .await
            .unwrap();
        let hash = compute_hash("body");
        let plan = ChangePlan::new("move")
            .with_change(Change::Rename {
                from: "old.md".into(),
                to: "new.md".into(),
            })
            .with_precondition("old.md", Precondition::ExpectBlob(hash));

        let outcome = sub.apply(&plan).await.unwrap();

        assert_eq!(
            outcome.changed,
            vec![("old.md".to_string(), false), ("new.md".to_string(), true)]
        );
        assert!(!tmp.path().join("old.md").exists());
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("new.md"))
                .await
                .unwrap(),
            "body"
        );
    }

    // -------- ChangePlan::metadata -> AuditEntry::metadata --------

    /// A substrate with audit + snapshot recording wired, as `VaultManager::set_audit_log`
    /// does. The plain `direct()` helper above leaves both `None`, which makes `record_audit`
    /// a no-op — so these tests need their own.
    async fn direct_with_audit(tmp: &TempDir) -> (DirectSubstrate, Arc<AuditLog>) {
        let audit = Arc::new(AuditLog::new(tmp.path()).await.unwrap());
        let snapshots = Arc::new(SnapshotStore::new(audit.snapshot_dir().to_path_buf()));
        let mut sub = DirectSubstrate::new(tmp.path().to_path_buf());
        sub.set_audit_log(Arc::clone(&audit), snapshots);
        (sub, audit)
    }

    async fn entries(audit: &AuditLog) -> Vec<turbovault_audit::AuditEntry> {
        audit
            .query(&turbovault_audit::AuditFilter::new().with_limit(32))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn plan_metadata_lands_on_the_audit_entry() {
        let tmp = TempDir::new().unwrap();
        let (sub, audit) = direct_with_audit(&tmp).await;
        let meta = serde_json::json!({ "source": "daily-review-agent", "correlation_id": "r-1" });

        sub.apply(
            &ChangePlan::new("write")
                .create("notes/n.md", "body")
                .with_metadata(meta.clone()),
        )
        .await
        .unwrap();

        let recorded = entries(&audit).await;
        let entry = recorded
            .iter()
            .find(|e| e.path == "notes/n.md")
            .expect("an audit entry for the written path");
        assert_eq!(entry.metadata, meta);
        // The rest of the entry is unchanged — metadata rides alongside, it does not replace.
        assert_eq!(entry.operation, OperationType::Create);
        assert_eq!(
            entry.after_hash.as_deref(),
            Some(compute_hash("body").as_str())
        );
    }

    /// A note that is a symlink is replaced as the link it is, and undo keeps
    /// the text the note showed, which is the text of the file it led to.
    #[cfg(unix)]
    #[tokio::test]
    async fn replacing_a_symlinked_note_records_its_text_and_spares_its_target() {
        let tmp = TempDir::new().unwrap();
        let (sub, audit) = direct_with_audit(&tmp).await;
        std::fs::write(tmp.path().join("real.md"), "the text").unwrap();
        std::os::unix::fs::symlink("real.md", tmp.path().join("alias.md")).unwrap();

        sub.apply(&ChangePlan::new("write").upsert("alias.md", "replacement"))
            .await
            .unwrap()
            .into_result()
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(tmp.path().join("real.md")).unwrap(),
            "the text"
        );
        let alias = tmp.path().join("alias.md");
        assert!(!std::fs::symlink_metadata(&alias).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&alias).unwrap(), "replacement");
        let recorded = entries(&audit).await;
        let entry = recorded.iter().find(|e| e.path == "alias.md").unwrap();
        assert_eq!(entry.operation, OperationType::Update);
        assert_eq!(
            entry.before_hash.as_deref(),
            Some(compute_hash("the text").as_str())
        );
    }

    /// The vault's own folder is the limit of what a link may be read for:
    /// the recorded preimage is never a file from elsewhere on the machine.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_out_of_the_vault_is_not_read_for_undo_data() {
        let tmp = TempDir::new().unwrap();
        let vault = tmp.path().join("vault");
        let outside = tmp.path().join("outside.md");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(&outside, "secret").unwrap();
        std::os::unix::fs::symlink(&outside, vault.join("leak.md")).unwrap();
        let sub = DirectSubstrate::new(vault.clone());

        let outcome = sub
            .apply(&ChangePlan::new("write").upsert("leak.md", "x"))
            .await
            .unwrap();
        let error = outcome.error.expect("the write is refused").to_string();
        assert!(
            error.contains("leak.md") && error.contains("outside the vault"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "secret");
    }

    #[tokio::test]
    async fn a_plan_without_metadata_records_none() {
        let tmp = TempDir::new().unwrap();
        let (sub, audit) = direct_with_audit(&tmp).await;

        sub.apply(&ChangePlan::new("write").create("notes/n.md", "body"))
            .await
            .unwrap();

        let recorded = entries(&audit).await;
        let entry = recorded.iter().find(|e| e.path == "notes/n.md").unwrap();
        assert_eq!(
            entry.metadata,
            serde_json::json!({}),
            "absent plan metadata must leave the entry's default untouched"
        );
    }

    #[tokio::test]
    async fn plan_metadata_reaches_remove_and_rename_entries_too() {
        let tmp = TempDir::new().unwrap();
        let (sub, audit) = direct_with_audit(&tmp).await;
        let meta = serde_json::json!({ "source": "organizer" });

        sub.apply(&ChangePlan::new("seed").create("a.md", "body"))
            .await
            .unwrap();
        let hash = compute_hash("body");

        sub.apply(
            &ChangePlan::new("move")
                .rename("a.md", "b.md", hash.clone())
                .with_metadata(meta.clone()),
        )
        .await
        .unwrap();
        sub.apply(
            &ChangePlan::new("delete")
                .delete("b.md", hash)
                .with_metadata(meta.clone()),
        )
        .await
        .unwrap();

        let recorded = entries(&audit).await;
        for op in [OperationType::Move, OperationType::Delete] {
            let entry = recorded
                .iter()
                .find(|e| e.operation == op)
                .unwrap_or_else(|| panic!("an audit entry for {op:?}"));
            assert_eq!(
                entry.metadata, meta,
                "{op:?} entry lost the plan's metadata"
            );
        }
    }

    #[tokio::test]
    async fn every_entry_of_a_multi_change_plan_carries_the_metadata() {
        // One plan is one logical mutation: all of its entries share the origin.
        let tmp = TempDir::new().unwrap();
        let (sub, audit) = direct_with_audit(&tmp).await;
        let meta = serde_json::json!({ "source": "batch-importer" });

        sub.apply(
            &ChangePlan::new("import")
                .create("x.md", "one")
                .create("y.md", "two")
                .with_metadata(meta.clone()),
        )
        .await
        .unwrap();

        let recorded = entries(&audit).await;
        for path in ["x.md", "y.md"] {
            let entry = recorded.iter().find(|e| e.path == path).unwrap();
            assert_eq!(entry.metadata, meta);
        }
    }

    // -------- DirectSubstrate::apply — every Precondition variant --------

    #[tokio::test]
    async fn expect_blob_matching_hash_succeeds() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("a.md", "v1"))
            .await
            .unwrap();
        let hash = compute_hash("v1");

        let outcome = sub
            .apply(&ChangePlan::new("update").update("a.md", "v2", hash))
            .await
            .unwrap();
        assert_eq!(outcome.changed, vec![("a.md".to_string(), true)]);
    }

    #[tokio::test]
    async fn expect_blob_stale_hash_aborts_nothing_applied() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("a.md", "v1"))
            .await
            .unwrap();

        let err = sub
            .apply(&ChangePlan::new("update").update("a.md", "v2", "deadbeef"))
            .await
            .unwrap_err();

        assert!(matches!(err, Error::ConcurrencyError { .. }));
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("a.md"))
                .await
                .unwrap(),
            "v1",
            "stale precondition must not apply the change"
        );
    }

    #[tokio::test]
    async fn expect_blob_against_absent_file_errors() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);

        let err = sub
            .apply(&ChangePlan::new("update").update("missing.md", "v2", "deadbeef"))
            .await
            .unwrap_err();

        assert!(matches!(err, Error::ConcurrencyError { .. }));
    }

    #[tokio::test]
    async fn expect_absent_on_existing_path_errors() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("a.md", "v1"))
            .await
            .unwrap();

        let err = sub
            .apply(&ChangePlan::new("create").create("a.md", "v2"))
            .await
            .unwrap_err();

        assert!(matches!(err, Error::ConcurrencyError { .. }));
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("a.md"))
                .await
                .unwrap(),
            "v1"
        );
    }

    #[tokio::test]
    async fn expect_absent_on_missing_path_succeeds() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);

        let outcome = sub
            .apply(&ChangePlan::new("create").create("a.md", "v1"))
            .await
            .unwrap();
        assert_eq!(outcome.changed, vec![("a.md".to_string(), true)]);
    }

    #[tokio::test]
    async fn expect_exists_on_missing_path_is_not_found() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        let plan = ChangePlan::new("del")
            .remove("ghost.md")
            .with_precondition("ghost.md", Precondition::ExpectExists);

        // A path that is not there is a not-found, not a changed-underneath
        // refusal: the answer a caller can act on differs.
        let err = sub.apply(&plan).await.unwrap_err();
        assert!(matches!(err, Error::FileNotFound { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn expect_exists_on_present_path_succeeds() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("a.md", "v1"))
            .await
            .unwrap();
        let plan = ChangePlan::new("del")
            .remove("a.md")
            .with_precondition("a.md", Precondition::ExpectExists);

        let outcome = sub.apply(&plan).await.unwrap();
        assert_eq!(outcome.changed, vec![("a.md".to_string(), false)]);
    }

    #[tokio::test]
    async fn blind_write_ignores_current_state() {
        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("a.md", "v1"))
            .await
            .unwrap();
        let plan = ChangePlan::new("blind")
            .upsert("a.md", "v2")
            .with_precondition("a.md", Precondition::Blind);

        let outcome = sub.apply(&plan).await.unwrap();
        assert_eq!(outcome.changed, vec![("a.md".to_string(), true)]);
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("a.md"))
                .await
                .unwrap(),
            "v2"
        );
    }

    // -------- R6: the write lock serializes check -> apply --------

    /// Two concurrent `create` plans racing on the SAME absent path: without
    /// the write lock, both could observe "absent" before either writes
    /// (classic TOCTOU) and both would succeed, silently corrupting the
    /// no-clobber guarantee. With the lock serializing check-then-write,
    /// exactly one must win and the other must see `ExpectAbsent` fail.
    #[tokio::test]
    async fn write_lock_serializes_concurrent_creates_on_the_same_path() {
        let tmp = TempDir::new().unwrap();
        let sub = Arc::new(direct(&tmp));

        let a = {
            let sub = Arc::clone(&sub);
            tokio::spawn(async move {
                sub.apply(&ChangePlan::new("a").create("race.md", "from-a"))
                    .await
            })
        };
        let b = {
            let sub = Arc::clone(&sub);
            tokio::spawn(async move {
                sub.apply(&ChangePlan::new("b").create("race.md", "from-b"))
                    .await
            })
        };

        let (a, b) = tokio::join!(a, b);
        let (a, b) = (a.unwrap(), b.unwrap());

        assert_ne!(
            a.is_ok(),
            b.is_ok(),
            "exactly one racing create must win, got a={a:?} b={b:?}"
        );
        let winner_content = tokio::fs::read_to_string(tmp.path().join("race.md"))
            .await
            .unwrap();
        assert!(winner_content == "from-a" || winner_content == "from-b");
    }

    /// Another process writing the same vault holds the vault's write lock;
    /// a write waits for it rather than checking its preconditions against
    /// a vault that process is halfway through changing.
    #[tokio::test]
    async fn a_write_waits_for_another_process_holding_the_vault_lock() {
        let tmp = TempDir::new().unwrap();
        let sub = Arc::new(direct(&tmp));
        std::fs::create_dir_all(tmp.path().join(".turbovault")).unwrap();
        let other_process =
            std::fs::File::create(tmp.path().join(".turbovault/write.lock")).unwrap();
        other_process.lock().unwrap();

        let write = {
            let sub = Arc::clone(&sub);
            tokio::spawn(async move {
                sub.apply(&ChangePlan::new("w").create("waited.md", "x"))
                    .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            !write.is_finished(),
            "the write went ahead under another lock holder"
        );
        assert!(!tmp.path().join("waited.md").exists());

        other_process.unlock().unwrap();
        write.await.unwrap().unwrap();
        assert!(tmp.path().join("waited.md").exists());
    }

    /// A real I/O failure on the precondition read (not "absent") must
    /// surface as `Error::Io`, not get masked as a `ConcurrencyError`
    /// claiming the file doesn't exist — regression for the `.ok()` bug
    /// that collapsed every read failure into "absent".
    #[cfg(unix)]
    #[tokio::test]
    async fn precondition_read_permission_denied_surfaces_as_io_error() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let sub = direct(&tmp);
        sub.apply(&ChangePlan::new("seed").create("locked.md", "secret"))
            .await
            .unwrap();
        let path = tmp.path().join("locked.md");
        let mut perms = tokio::fs::metadata(&path).await.unwrap().permissions();
        perms.set_mode(0o000);
        tokio::fs::set_permissions(&path, perms).await.unwrap();

        let plan = ChangePlan::new("del")
            .remove("locked.md")
            .with_precondition("locked.md", Precondition::ExpectExists);
        let err = sub.apply(&plan).await.unwrap_err();

        // Restore permissions so TempDir can clean up.
        let mut perms = tokio::fs::metadata(&path).await.unwrap().permissions();
        perms.set_mode(0o644);
        let _ = tokio::fs::set_permissions(&path, perms).await;

        assert!(
            matches!(err, Error::Io(_)),
            "expected Error::Io from an unreadable-but-present file, got {err:?}"
        );
    }

    // -------- GitSubstrate::apply — create + stale-precondition abort --------

    fn init_repo(dir: &std::path::Path) {
        let mut opts = git2::RepositoryInitOptions::new();
        opts.initial_head("main").unwrap();
        git2::Repository::init_opts(dir, &opts).unwrap();
    }

    #[tokio::test]
    async fn git_substrate_create_lands_one_commit() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        let sub = GitSubstrate::new(tmp.path().to_path_buf(), true);

        let outcome = sub
            .apply(&ChangePlan::new("create a").create("a.md", "alpha"))
            .await
            .unwrap();

        assert!(outcome.commit.is_some());
        assert_eq!(outcome.changed, vec![("a.md".to_string(), true)]);
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("a.md"))
                .await
                .unwrap(),
            "alpha"
        );
    }

    #[tokio::test]
    async fn git_substrate_stale_precondition_aborts_nothing_applied() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        let sub = GitSubstrate::new(tmp.path().to_path_buf(), true);
        sub.apply(&ChangePlan::new("seed").create("a.md", "v1"))
            .await
            .unwrap();

        let stale = VaultRepo::blob_oid_of(b"stale").unwrap();
        let err = sub
            .apply(&ChangePlan::new("update").update("a.md", "v2", stale.to_string()))
            .await
            .unwrap_err();

        assert!(matches!(err, Error::ConcurrencyError { .. }));
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("a.md"))
                .await
                .unwrap(),
            "v1",
            "stale precondition must not apply the change"
        );
    }

    /// turbovault-qae.5.2 gap #1: two `GitSubstrate`s over the SAME
    /// worktree, each with its OWN private `CommitLocks` registry
    /// (`GitSubstrate::new` never shares one — this mirrors the manager's
    /// `GitSubstrate` racing the server's independently-registried
    /// `GitFileTools` on a git-backend vault), must still serialize their
    /// commit critical sections rather than corrupt the worktree or drop a
    /// commit. The actual cross-registry safety net is `VaultRepo::
    /// with_commit_lock`'s cross-process `flock` on `.git/turbovault-
    /// write.lock` (repo.rs), keyed by the physical `.git` path rather than
    /// `Arc` identity — NOT a ref-CAS retry (there is no retry loop for two
    /// non-conflicting creates).
    #[tokio::test]
    async fn independent_commit_locks_registries_still_serialize_on_one_worktree() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        let a = Arc::new(GitSubstrate::new(tmp.path().to_path_buf(), true));
        let b = Arc::new(GitSubstrate::new(tmp.path().to_path_buf(), true));
        let plan_a = ChangePlan::new("from a").create("a.md", "alpha");
        let plan_b = ChangePlan::new("from b").create("b.md", "beta");

        let (ra, rb) = tokio::join!(a.apply(&plan_a), b.apply(&plan_b));

        ra.expect("substrate a's independently-registried commit must land");
        rb.expect("substrate b's independently-registried commit must land");

        let repo = git2::Repository::open(tmp.path()).unwrap();
        let mut walk = repo.revwalk().unwrap();
        walk.push_head().unwrap();
        assert_eq!(
            walk.count(),
            2,
            "both substrates' commits must land as two commits on one \
             history, not race into a lost update"
        );
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("a.md"))
                .await
                .unwrap(),
            "alpha"
        );
        assert_eq!(
            tokio::fs::read_to_string(tmp.path().join("b.md"))
                .await
                .unwrap(),
            "beta"
        );
    }

    // -------- GWS.14b CAS-collision flush (turbovault-qae.6.2) --------
    // Ported onto GitSubstrate from the three deleted GitFileTools tests
    // (bite D removed them with no survivor; the M4 deleted-surface coverage
    // audit flagged this as the one risky PORTED-ONLY gap). The flush logic
    // lives in `GitSubstrate::apply` — fire `flush_on_collision` only on a
    // `ConcurrencyError`, before returning it; a flush error is warn-logged and
    // dropped so it can't mask the original error.

    /// Build a `GitSubstrate` with a caller-supplied CAS-collision `flush`,
    /// mirroring `VaultManager::new`'s git arm: its own `CommitLocks` + a cached
    /// repo bound to a no-op commit hook.
    fn git_sub_with_flush(tmp: &TempDir, flush: CasCollisionFlush) -> GitSubstrate {
        let locks = Arc::new(CommitLocks::new());
        let hook: CommitHook = Arc::new(|_p, _c| {});
        let repo =
            VaultRepo::open_with_locks_and_hook(tmp.path(), Arc::clone(&locks), Arc::clone(&hook))
                .unwrap();
        let cached: CachedRepo = Arc::new(std::sync::Mutex::new(repo));
        GitSubstrate::with_reindex(tmp.path().to_path_buf(), true, locks, hook, cached, flush)
    }

    #[tokio::test]
    async fn cas_collision_flush_fires_before_concurrency_error_returns() {
        // A sentinel flush flips an AtomicBool; observing it set after the
        // error surfaces proves the flush ran BEFORE the ConcurrencyError
        // reached the caller (so a re-read sees coherent derived state).
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        let flushed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flushed_clone = Arc::clone(&flushed);
        let flush: CasCollisionFlush = Arc::new(move || {
            let f = Arc::clone(&flushed_clone);
            Box::pin(async move {
                f.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
        });
        let sub = git_sub_with_flush(&tmp, flush);

        sub.apply(&ChangePlan::new("seed").create("a.md", "v1"))
            .await
            .unwrap();
        let stale = VaultRepo::blob_oid_of(b"WAS_NEVER_HERE").unwrap();
        let err = sub
            .apply(&ChangePlan::new("update").update("a.md", "v2", stale.to_string()))
            .await
            .unwrap_err();

        assert!(
            matches!(err, Error::ConcurrencyError { .. }),
            "got: {err:?}"
        );
        assert!(
            flushed.load(std::sync::atomic::Ordering::SeqCst),
            "flush must fire before the ConcurrencyError surfaces to the caller"
        );
    }

    #[tokio::test]
    async fn cas_collision_flush_skipped_on_successful_write() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        let flush_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let flush_calls_clone = Arc::clone(&flush_calls);
        let flush: CasCollisionFlush = Arc::new(move || {
            let c = Arc::clone(&flush_calls_clone);
            Box::pin(async move {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
        });
        let sub = git_sub_with_flush(&tmp, flush);

        sub.apply(&ChangePlan::new("a").create("a.md", "alpha"))
            .await
            .unwrap();
        sub.apply(&ChangePlan::new("b").create("b.md", "beta"))
            .await
            .unwrap();

        assert_eq!(
            flush_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "flush only fires on ConcurrencyError, never on successful writes"
        );
    }

    #[tokio::test]
    async fn cas_collision_flush_error_does_not_mask_original_concurrency_error() {
        // Even when the flush callback itself errors, the caller still sees the
        // original ConcurrencyError — flush failures are warn-logged + dropped.
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        let flush: CasCollisionFlush =
            Arc::new(|| Box::pin(async { Err(Error::config_error("simulated flush failure")) }));
        let sub = git_sub_with_flush(&tmp, flush);

        sub.apply(&ChangePlan::new("seed").create("a.md", "v1"))
            .await
            .unwrap();
        let stale = VaultRepo::blob_oid_of(b"WAS_NEVER_HERE").unwrap();
        let err = sub
            .apply(&ChangePlan::new("update").update("a.md", "v2", stale.to_string()))
            .await
            .unwrap_err();

        assert!(
            matches!(err, Error::ConcurrencyError { .. }),
            "caller must see the original ConcurrencyError, not the flush's error: {err:?}"
        );
    }
}
