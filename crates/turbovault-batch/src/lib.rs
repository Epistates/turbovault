//! # Batch Operation Types
//!
//! Serde/schema types + intra-batch validation for a batch of vault file
//! operations. write-substrate-layering M4e (design §6.9): this crate
//! SHRANK to types + validation only — it no longer executes anything.
//! [`BatchOperation`]s are translated into one `turbovault_core::ChangePlan`
//! and applied through `VaultManager::apply_changes` (see
//! `turbovault_tools::BatchTools`, the crate that owns that translation +
//! the manager-routed execution).
//!
//! ## Core Types
//!
//! ### BatchOperation
//!
//! Individual operations describable in a batch:
//! - [`BatchOperation::CreateNote`] - Create a new note
//! - [`BatchOperation::WriteNote`] - Write or overwrite a note
//! - [`BatchOperation::DeleteNote`] - Delete a note
//! - [`BatchOperation::MoveNote`] - Move or rename a note
//! - [`BatchOperation::UpdateLinks`] - Update link references
//! - [`BatchOperation::EditNote`] / [`BatchOperation::UpdateFrontmatter`] /
//!   [`BatchOperation::ManageTags`] / [`BatchOperation::CreateFromTemplate`] -
//!   the link-aware / metadata / template ops (translated via the domain
//!   tools' `compute_*` helpers, per design §5.4)
//!
//! ### BatchReport and BatchResult
//!
//! [`BatchReport`] is what the `batch_execute` tool returns: whether the
//! batch landed, which operation stopped it, whether it stopped partway, and
//! one compact [`OperationReport`] per operation (type, path,
//! [`OperationStatus`] and the note's new hash, never its content).
//!
//! [`BatchResult`], the older shape, describes an execution outcome:
//! - Overall success/failure status
//! - Count of executed operations
//! - First failure point (if any)
//! - List of changes made
//! - List of errors encountered
//! - Individual operation records
//! - Unique transaction ID
//! - Execution duration
//!
//! ## Conflict Detection
//!
//! [`BatchOperation::conflicts_with`] flags operations whose affected files
//! overlap:
//! - Write + Delete on same file = conflict
//! - Move + Write on same file = conflict
//! - Multiple reads (UpdateLinks) = allowed
//!
//! Example:
//! ```
//! use turbovault_batch::BatchOperation;
//!
//! let write = BatchOperation::WriteNote {
//!     path: "file.md".to_string(),
//!     content: "content".to_string(),
//!     expected_hash: None,
//! };
//!
//! let delete = BatchOperation::DeleteNote {
//!     path: "file.md".to_string(),
//!     expected_hash: None,
//!     on_backlinks: None,
//! };
//!
//! assert!(write.conflicts_with(&delete));
//! ```

#![warn(missing_docs, unreachable_pub)]

use serde::{Deserialize, Serialize};

/// Individual batch operation to execute
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type")]
pub enum BatchOperation {
    /// Create a new note with content. A create only creates: the plan
    /// carries `expect_absent`, so a note already at the path, or one that
    /// appears before the batch applies, fails the whole batch with a
    /// `ConcurrencyError`.
    ///
    /// `force` once turned this into a blind write over whatever was there.
    /// It no longer does: replacing a note is [`BatchOperation::WriteNote`]'s,
    /// which takes the note's hash. The field is kept so existing callers
    /// still deserialize.
    #[serde(rename = "CreateNote", alias = "CreateFile")]
    #[schemars(
        description = "Create a note. Fails the batch if a note is already at the path; to replace a note, use WriteNote with expected_hash."
    )]
    CreateNote {
        /// Vault-relative path of the new note, such as `projects/Plan.md`.
        #[schemars(
            description = "Vault-relative path of the new note, such as `projects/Plan.md`."
        )]
        path: String,
        /// The note's markdown.
        #[schemars(description = "The note's markdown.")]
        content: String,
        /// No longer has any effect: a create never replaces a note.
        #[schemars(
            description = "No longer has any effect: CreateNote never replaces a note. Use WriteNote with expected_hash for that."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        force: Option<bool>,
    },

    /// Write a note's whole content, by the rule `write_note` has. With no
    /// `expected_hash` the write only creates. Replacing a note takes
    /// `expected_hash`: the note's hash (git blob OID hex on the git backend,
    /// SHA-256 on direct), which fails the whole batch if the note no longer
    /// matches it, or `blind` to replace whatever is there.
    #[serde(rename = "WriteNote", alias = "WriteFile")]
    #[schemars(
        description = "Write a note's whole content. Creates the note; replacing an existing one needs expected_hash."
    )]
    WriteNote {
        /// Vault-relative path of the note, such as `projects/Plan.md`.
        #[schemars(description = "Vault-relative path of the note, such as `projects/Plan.md`.")]
        path: String,
        /// The note's full markdown.
        #[schemars(description = "The note's full markdown.")]
        content: String,
        /// Sentinel-or-hash guard on the note: omitted or `absent` creates
        /// only, a hash replaces that exact version, `exists` replaces
        /// whatever is there as long as something is, `blind` writes
        /// regardless.
        #[schemars(
            description = "The note's `hash` from read_note. Required to replace an existing note, and the batch fails if the note changed since. `blind` replaces it without checking; omit to create a note that isn't there yet."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_hash: Option<String>,
    },

    /// Delete a note. `expected_hash` guards the delete against a
    /// concurrent modification of the target.
    ///
    /// turbovault-0g4.7: on the **git backend**, `on_backlinks` controls inbound
    /// wikilinks (parity with the standalone `delete_note`):
    /// - `"refuse"` (default) — abort the batch if the note has inbound
    ///   backlinks (prevents silently shipping broken links);
    /// - `"rewrite-stale-callout"` — atomically `~~[[strikethrough]]~~` every
    ///   linker in the same commit;
    /// - `"force"` — delete and leave inbound links dangling (the pre-0g4.7
    ///   behavior).
    ///
    /// The direct backend ignores this field and always does a bare delete (no
    /// atomic multi-file primitive).
    #[serde(rename = "DeleteNote", alias = "DeleteFile")]
    #[schemars(
        description = "Delete a note. By default the batch fails if other notes link to it; on_backlinks changes that."
    )]
    DeleteNote {
        /// Vault-relative path of the note to delete.
        #[schemars(description = "Vault-relative path of the note to delete.")]
        path: String,
        /// Optional optimistic-concurrency precondition on the deleted file.
        #[schemars(
            description = "The note's `hash` from read_note; the batch fails if the note changed since."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_hash: Option<String>,
        /// `refuse` (default) fails the batch if other notes link to it, `rewrite-stale-callout` strikes those links through, `force` leaves them broken.
        #[schemars(
            description = "`refuse` (default) fails the batch if other notes link to it, `rewrite-stale-callout` strikes those links through, `force` leaves them broken."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_backlinks: Option<String>,
    },

    /// Move/rename a note. `expected_hash` guards the SOURCE against concurrent
    /// modification; `dest_expected_hash` guards the DESTINATION. Both are
    /// sentinel-or-oid strings (`<oid> | "absent" | "exists" | "blind"`), the
    /// same shape every other batch op's `expected_hash` uses. `dest_expected_hash`
    /// omitted = `"absent"` (the default clobber guard — refuse if the dest
    /// exists), preserving the pre-qae.6.4 behavior. (turbovault-qae.6.4)
    ///
    /// turbovault-0g4.6: on the **git backend**, `update_backlinks` (default
    /// true) atomically rewrites every inbound wikilink — `[[from]]`,
    /// `[[from|alias]]`, `[[from#section]]`, `[[from#^block]]`, `![[from]]` and
    /// path-prefix forms — to the new target in the SAME commit, with per-source
    /// `expect_blob` preconditions. Set it false for a rename-only move (inbound
    /// links dangle — the pre-0g4.6 behavior). The direct backend ignores this
    /// field and is always rename-only (it has no atomic multi-file primitive).
    #[serde(rename = "MoveNote", alias = "MoveFile")]
    #[schemars(
        description = "Move or rename a note, rewriting links to it in other notes in the same batch."
    )]
    MoveNote {
        /// Vault-relative path of the note to move.
        #[schemars(description = "Vault-relative path of the note to move.")]
        from: String,
        /// Vault-relative path to move it to.
        #[schemars(description = "Vault-relative path to move it to.")]
        to: String,
        /// Optional optimistic-concurrency precondition on the source file
        /// (sentinel-or-oid string).
        #[schemars(
            description = "The note's `hash` from read_note; the batch fails if it changed since."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_hash: Option<String>,
        /// Optional optimistic-concurrency precondition on the destination
        /// (sentinel-or-oid string). Omitted = `"absent"` (clobber guard).
        #[schemars(
            description = "What must be at the destination. Default `absent`, so an existing note is never replaced; a `hash` replaces that version, `blind` anything."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dest_expected_hash: Option<String>,
        /// Rewrite links to the note in other notes. Default true; false leaves them pointing at the old path.
        #[schemars(
            description = "Rewrite links to the note in other notes. Default true; false leaves them pointing at the old path."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        update_backlinks: Option<bool>,
    },

    /// In one note, re-point the links to one target at another. Only links
    /// the parser finds are touched (wikilinks, embeds, Markdown links and
    /// reference definitions), each keeping its alias, fragment and form;
    /// the same text in prose, a heading or code is left alone.
    /// `expected_hash` guards the note against a change made since it was
    /// read.
    #[serde(rename = "UpdateLinks")]
    #[schemars(
        description = "In one note, re-point every link to one target at another. Only links change; the same text elsewhere in the note is left alone."
    )]
    UpdateLinks {
        /// Vault-relative path of the note whose links to change.
        #[schemars(description = "Vault-relative path of the note whose links to change.")]
        file: String,
        /// The link target to replace, as written in the links, such as
        /// `Old Note` or `folder/Old Note`. Case and a `.md` extension don't
        /// matter.
        #[schemars(
            description = "The link target to replace, as written in the links, such as `Old Note` or `folder/Old Note`. Case and a `.md` extension don't matter."
        )]
        old_target: String,
        /// The target to put instead, such as `New Note`.
        #[schemars(description = "The target to put instead, such as `New Note`.")]
        new_target: String,
        /// The note's `hash` from read_note; the batch fails if it changed
        /// since. Omitted, the note is held to the content the operation
        /// read, so a change saved while the batch runs is never overwritten.
        #[schemars(
            description = "The note's `hash` from read_note; the batch fails if it changed since. Omit to change the note as it is when the batch runs."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_hash: Option<String>,
    },

    /// turbovault-0g4.1: apply SEARCH/REPLACE blocks to an existing note as
    /// part of the atomic batch commit (the batch equivalent of `edit_note`).
    /// `edits` uses the same block grammar as the tool; multiple blocks edit
    /// multiple locations in the one file. `expected_hash` (git blob OID hex)
    /// carries an `expect_blob` precondition — a stale pre-image aborts the
    /// whole batch.
    #[serde(rename = "EditNote", alias = "EditFile")]
    #[schemars(
        description = "Change parts of a note with SEARCH/REPLACE blocks, as edit_note does."
    )]
    EditNote {
        /// Vault-relative path of the note to edit.
        #[schemars(description = "Vault-relative path of the note to edit.")]
        path: String,
        /// SEARCH/REPLACE blocks in edit_note's format: `<<<<<<< SEARCH`, text to find, `=======`, replacement, `>>>>>>> REPLACE`.
        #[schemars(
            description = "SEARCH/REPLACE blocks in edit_note's format: `<<<<<<< SEARCH`, text to find, `=======`, replacement, `>>>>>>> REPLACE`."
        )]
        edits: String,
        /// The note's `hash` from read_note; the batch fails if it changed
        /// since. Omitted, the note is held to the content the operation
        /// read, so a change saved while the batch runs is never overwritten.
        #[schemars(
            description = "The note's `hash` from read_note; the batch fails if it changed since. Omit to change the note as it is when the batch runs."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_hash: Option<String>,
    },

    /// turbovault-0g4.2: set/merge frontmatter keys on a note as part of the
    /// atomic batch commit (the batch equivalent of `update_frontmatter`).
    /// `merge` defaults to true (deep-merge into existing frontmatter); false
    /// replaces the frontmatter wholesale. `expected_hash` (git blob OID hex)
    /// carries an `expect_blob` precondition.
    #[serde(rename = "UpdateFrontmatter")]
    #[schemars(description = "Change a note's frontmatter, as update_frontmatter does.")]
    UpdateFrontmatter {
        /// Vault-relative path of the note.
        #[schemars(description = "Vault-relative path of the note.")]
        path: String,
        /// The keys and values to write, such as `{"status": "done"}`.
        #[schemars(
            description = "The keys and values to write, such as `{\"status\": \"done\"}`."
        )]
        frontmatter: std::collections::HashMap<String, serde_json::Value>,
        /// True (default) merges these keys into the existing frontmatter; false replaces it.
        #[schemars(
            description = "True (default) merges these keys into the existing frontmatter; false replaces it."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        merge: Option<bool>,
        /// The note's `hash` from read_note; the batch fails if it changed
        /// since. Omitted, the note is held to the content the operation
        /// read, so a change saved while the batch runs is never overwritten.
        #[schemars(
            description = "The note's `hash` from read_note; the batch fails if it changed since. Omit to change the note as it is when the batch runs."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_hash: Option<String>,
    },

    /// turbovault-0g4.3: add or remove frontmatter tags on a note as part of
    /// the atomic batch commit (the batch equivalent of `manage_tags`
    /// add/remove). `operation` is `"add"` or `"remove"`; `"list"` is
    /// read-only and not a batch op (rejected). `expected_hash` carries an
    /// `expect_blob` precondition.
    #[serde(rename = "ManageTags")]
    #[schemars(description = "Add or remove tags in a note's frontmatter `tags` list.")]
    ManageTags {
        /// Vault-relative path of the note.
        #[schemars(description = "Vault-relative path of the note.")]
        path: String,
        /// `add` or `remove`.
        #[schemars(description = "`add` or `remove`.")]
        operation: String,
        /// Tags without `#`, such as `["work", "project/alpha"]`.
        #[schemars(description = "Tags without `#`, such as `[\"work\", \"project/alpha\"]`.")]
        tags: Vec<String>,
        /// The note's `hash` from read_note; the batch fails if it changed
        /// since. Omitted, the note is held to the content the operation
        /// read, so a change saved while the batch runs is never overwritten.
        #[schemars(
            description = "The note's `hash` from read_note; the batch fails if it changed since. Omit to change the note as it is when the batch runs."
        )]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_hash: Option<String>,
    },

    /// turbovault-0g4.4: render a template and create a note as part of the
    /// atomic batch commit (the batch equivalent of `create_from_template`).
    /// `force` (default false) → strict create (`expect_absent`, aborts if the
    /// path exists); true → blind upsert.
    #[serde(rename = "CreateFromTemplate")]
    #[schemars(description = "Create a note from a template, as create_from_template does.")]
    CreateFromTemplate {
        /// The template's id, as list_templates shows it.
        #[schemars(description = "The template's id, as list_templates shows it.")]
        template_id: String,
        /// Vault-relative path for the new note.
        #[schemars(description = "Vault-relative path for the new note.")]
        path: String,
        /// The template's field values, such as `{"title": "Weekly sync"}`.
        #[schemars(
            description = "The template's field values, such as `{\"title\": \"Weekly sync\"}`."
        )]
        fields: std::collections::HashMap<String, String>,
        /// Replace a note already at the path. Default false.
        #[schemars(description = "Replace a note already at the path. Default false.")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        force: Option<bool>,
    },
}

impl BatchOperation {
    /// Get list of files affected by this operation
    pub fn affected_files(&self) -> Vec<String> {
        match self {
            Self::CreateNote { path, .. } => vec![path.clone()],
            Self::WriteNote { path, .. } => vec![path.clone()],
            Self::DeleteNote { path, .. } => vec![path.clone()],
            Self::MoveNote { from, to, .. } => vec![from.clone(), to.clone()],
            Self::UpdateLinks { file, .. } => vec![file.clone()],
            Self::EditNote { path, .. } => vec![path.clone()],
            Self::UpdateFrontmatter { path, .. } => vec![path.clone()],
            Self::ManageTags { path, .. } => vec![path.clone()],
            Self::CreateFromTemplate { path, .. } => vec![path.clone()],
        }
    }

    /// The operation's `type`, as a batch names it on the wire.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::CreateNote { .. } => "CreateNote",
            Self::WriteNote { .. } => "WriteNote",
            Self::DeleteNote { .. } => "DeleteNote",
            Self::MoveNote { .. } => "MoveNote",
            Self::UpdateLinks { .. } => "UpdateLinks",
            Self::EditNote { .. } => "EditNote",
            Self::UpdateFrontmatter { .. } => "UpdateFrontmatter",
            Self::ManageTags { .. } => "ManageTags",
            Self::CreateFromTemplate { .. } => "CreateFromTemplate",
        }
    }

    /// The note the operation is about, as it gives it: for a move, where
    /// the note goes.
    pub fn target(&self) -> &str {
        match self {
            Self::CreateNote { path, .. }
            | Self::WriteNote { path, .. }
            | Self::DeleteNote { path, .. }
            | Self::EditNote { path, .. }
            | Self::UpdateFrontmatter { path, .. }
            | Self::ManageTags { path, .. }
            | Self::CreateFromTemplate { path, .. } => path,
            Self::MoveNote { to, .. } => to,
            Self::UpdateLinks { file, .. } => file,
        }
    }

    /// Return the path and expected content hash guarded by this operation.
    pub fn precondition(&self) -> Option<(&str, &str)> {
        match self {
            Self::WriteNote {
                path,
                expected_hash: Some(hash),
                ..
            }
            | Self::DeleteNote {
                path,
                expected_hash: Some(hash),
                ..
            }
            | Self::EditNote {
                path,
                expected_hash: Some(hash),
                ..
            }
            | Self::UpdateFrontmatter {
                path,
                expected_hash: Some(hash),
                ..
            }
            | Self::ManageTags {
                path,
                expected_hash: Some(hash),
                ..
            } => Some((path, hash)),
            Self::MoveNote {
                from,
                expected_hash: Some(hash),
                ..
            } => Some((from, hash)),
            Self::UpdateLinks {
                file,
                expected_hash: Some(hash),
                ..
            } => Some((file, hash)),
            _ => None,
        }
    }

    /// Check for conflicts with another operation. Every operation in
    /// `BatchOperation` mutates its affected file(s), so any overlap
    /// (after normalizing separators and leading `./`) is a conflict.
    pub fn conflicts_with(&self, other: &BatchOperation) -> bool {
        fn norm(p: &str) -> String {
            p.replace('\\', "/")
                .trim_start_matches("./")
                .trim_start_matches('/')
                .to_string()
        }
        let self_files: Vec<String> = self
            .affected_files()
            .into_iter()
            .map(|f| norm(&f))
            .collect();
        let other_files: Vec<String> = other
            .affected_files()
            .into_iter()
            .map(|f| norm(&f))
            .collect();
        self_files.iter().any(|file| other_files.contains(file))
    }
}

/// Record of a single executed operation
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OperationRecord {
    /// Index in the batch
    pub operation_index: usize,
    /// The operation that was executed
    pub operation: String,
    /// Result of execution (success or error)
    pub success: bool,
    /// Error message if failed
    pub error: Option<String>,
    /// Files affected
    pub affected_files: Vec<String>,
}

/// Result of batch execution
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BatchResult {
    /// Whether all operations succeeded
    pub success: bool,
    /// Number of operations executed
    pub executed: usize,
    /// Total operations in batch
    pub total: usize,
    /// Index where failure occurred (if any)
    pub failed_at: Option<usize>,
    /// Changes made to files
    pub changes: Vec<String>,
    /// Errors encountered
    pub errors: Vec<String>,
    /// Execution records for each operation
    pub records: Vec<OperationRecord>,
    /// The batch's id. `audit_log` and `rollback_note` take it as
    /// `transaction_id` to show or undo the whole batch in one step.
    pub transaction_id: String,
    /// Execution duration in milliseconds
    pub duration_ms: u64,
}

/// What became of one operation in a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    /// It landed.
    Applied,
    /// It is the operation that stopped the batch.
    Failed,
    /// It didn't land: on a Git-backed vault, where a batch is all or
    /// nothing, another operation failed. An operation the batch never
    /// reached has no record.
    NotApplied,
}

/// One operation of a batch as a [`BatchReport`] tells it: what it was,
/// which note it was about and what became of it, without the content it
/// carried.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OperationReport {
    /// Its index in the batch.
    pub operation_index: usize,
    /// Its `type`, such as `WriteNote` or `MoveNote`.
    #[serde(rename = "type")]
    pub kind: String,
    /// What it does, in a line, such as `moved a.md -> b.md`.
    pub operation: String,
    /// The note it was about, vault-relative. For a move, where the note is
    /// now; for one that didn't land, the path as the operation gave it.
    pub path: String,
    /// What became of it.
    pub status: OperationStatus,
    /// Whether it landed.
    pub success: bool,
    /// The note's hash once the batch applied, to pass as `expected_hash` to
    /// a later write. Absent when the operation didn't land, deleted the
    /// note, or moved a file that isn't a note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Other notes and canvases the operation rewrote: the ones whose links
    /// followed a move, or were struck through by a delete.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links_updated: Vec<String>,
    /// Every file it changed: for a move, both its ends and every note whose
    /// links it rewrote.
    pub affected_files: Vec<String>,
    /// Why it failed, naming the path the failure is about.
    pub error: Option<String>,
}

/// What a batch did, one compact [`OperationReport`] per operation.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[non_exhaustive]
pub struct BatchReport {
    /// Commit containing the operations, when written through Git.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// A write landed but checkout or audit finalization needs recovery. Do not replay the batch.
    #[serde(default)]
    pub recovery_pending: bool,
    /// Whether every operation landed.
    pub success: bool,
    /// How many operations landed.
    pub executed: usize,
    /// How many operations the batch has.
    pub total: usize,
    /// Index of the operation that stopped the batch, if one did and it is
    /// known which.
    pub failed_at: Option<usize>,
    /// Whether the batch stopped partway with part of it applied. Only a
    /// plain-folder vault does that: it applies operations in order and
    /// rolls nothing back. A Git-backed vault's batch is all or nothing.
    pub partial: bool,
    /// What went wrong, each naming the operation and path it is about.
    pub errors: Vec<String>,
    /// The operations that ran, in order: those that landed and the one
    /// that stopped the batch. The others show in `executed`, `total` and
    /// `failed_at`.
    pub records: Vec<OperationReport>,
    /// Unique transaction ID.
    pub transaction_id: String,
    /// Execution duration in milliseconds.
    pub duration_ms: u64,
}

impl BatchReport {
    /// The report of a batch of `total` operations before any has run:
    /// nothing executed, no records, errors or commit yet.
    pub fn new(transaction_id: impl Into<String>, total: usize) -> Self {
        Self {
            commit: None,
            recovery_pending: false,
            success: false,
            executed: 0,
            total,
            failed_at: None,
            partial: false,
            errors: Vec::new(),
            records: Vec::new(),
            transaction_id: transaction_id.into(),
            duration_ms: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_operation_affected_files() {
        let op = BatchOperation::MoveNote {
            from: "a.md".to_string(),
            to: "b.md".to_string(),
            expected_hash: None,
            dest_expected_hash: None,
            update_backlinks: None,
        };
        let affected = op.affected_files();
        assert_eq!(affected.len(), 2);
        assert!(affected.contains(&"a.md".to_string()));
        assert!(affected.contains(&"b.md".to_string()));
    }

    #[test]
    fn test_conflict_detection() {
        let op1 = BatchOperation::WriteNote {
            path: "file.md".to_string(),
            content: "content".to_string(),
            expected_hash: None,
        };
        let op2 = BatchOperation::DeleteNote {
            path: "file.md".to_string(),
            expected_hash: None,
            on_backlinks: None,
        };

        assert!(op1.conflicts_with(&op2));
        assert!(op2.conflicts_with(&op1));
    }

    #[test]
    fn test_no_conflict_different_files() {
        let op1 = BatchOperation::WriteNote {
            path: "file1.md".to_string(),
            content: "content".to_string(),
            expected_hash: None,
        };
        let op2 = BatchOperation::WriteNote {
            path: "file2.md".to_string(),
            content: "content".to_string(),
            expected_hash: None,
        };

        assert!(!op1.conflicts_with(&op2));
    }
}
