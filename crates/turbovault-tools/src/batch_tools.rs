//! Batch operation tools for coordinated multi-file operations

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use turbovault_batch::{
    BatchOperation, BatchReport, BatchResult, OperationRecord, OperationReport, OperationStatus,
};
use turbovault_core::prelude::*;
use turbovault_core::{Change, ChangePlan, Precondition};
use turbovault_vault::{EditEngine, VaultManager};

/// Batch operation tools
#[derive(Clone)]
pub struct BatchTools {
    /// The vault batches run against.
    pub manager: Arc<VaultManager>,
}

impl BatchTools {
    /// Create new batch tools
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Read a file from the vault (mirrors `GitFileTools::read_file`).
    async fn read_file(&self, path: &str) -> Result<String> {
        self.manager.read_file(&PathBuf::from(path)).await
    }

    /// Run a batch and report it as [`BatchResult`]. [`Self::batch_execute_report`]
    /// runs it; this keeps the older report shape for library callers, with
    /// each record naming its operation in a line, such as
    /// `moved a.md -> b.md`, rather than with the content it carried.
    pub async fn batch_execute(
        &self,
        operations: Vec<BatchOperation>,
        message: &str,
    ) -> Result<BatchResult> {
        let report = self.run_batch(&operations, message).await?.report;
        let records = report
            .records
            .iter()
            .map(|record| OperationRecord {
                operation_index: record.operation_index,
                operation: record.operation.clone(),
                success: record.status == OperationStatus::Applied,
                error: record.error.clone(),
                affected_files: record.affected_files.clone(),
            })
            .collect();
        Ok(BatchResult {
            success: report.success,
            executed: report.executed,
            total: report.total,
            failed_at: report.failed_at,
            changes: report.changes,
            errors: report.errors,
            records,
            transaction_id: report.transaction_id,
            duration_ms: report.duration_ms,
        })
    }

    /// Run a batch: fold every operation into one [`ChangePlan`] with
    /// [`Self::plan`] and apply it through [`VaultManager::apply_changes`],
    /// so the same batch runs on both substrates. `message` becomes the Git
    /// commit subject (ignored on direct).
    ///
    /// The freshness gate is passed first, so a move or a delete finds the
    /// links to its note as they are now. A batch that fails (a stale
    /// precondition, two operations on one path, an unreadable link source)
    /// is reported with `success: false`, not as an `Err`, and the report
    /// says which operation stopped it and why, naming the path.
    ///
    /// On Git the plan lands as one commit or not at all. On direct only
    /// the precondition gate is all or nothing: the changes then apply in
    /// order with no rollback, so a failure partway leaves the earlier
    /// operations on disk. That is reported as such (`partial`), with each
    /// operation that landed marked applied.
    pub async fn batch_execute_report(
        &self,
        operations: &[BatchOperation],
        message: &str,
    ) -> Result<BatchReport> {
        Ok(self.run_batch(operations, message).await?.report)
    }

    /// The batch behind both reports: see [`Self::batch_execute_report`].
    async fn run_batch(&self, operations: &[BatchOperation], message: &str) -> Result<RanBatch> {
        let started = Instant::now();
        let mut ran = RanBatch::new(operations);
        if operations.is_empty() {
            ran.report.errors.push("Batch cannot be empty".to_string());
            return Ok(ran.finished(started));
        }

        let guarded = operations.iter().any(link_sensitive);
        let revision = if guarded {
            self.manager.verify_links().await?
        } else {
            self.manager.ensure_fresh_now().await;
            self.manager.index_generation()
        };
        let Planned {
            mut plan,
            spans,
            moves,
        } = match self.plan_with_op_spans(operations).await {
            Ok(planned) => planned,
            Err(failed) => {
                ran.fail(operations, Some(failed.index), &failed.error);
                return Ok(ran.finished(started));
            }
        };
        if guarded && self.manager.verify_links().await? != revision {
            return Err(Error::concurrency_error(
                "Vault changed during batch planning. Review links and retry.".to_string(),
            ));
        }
        plan.message = message.to_string();
        // Its entries carry the batch's id, which audit_log and rollback_note
        // take to show or undo the whole batch.
        let plan = plan.with_transaction_id(ran.report.transaction_id.clone());
        let outcome = match self.manager.apply_changes_with_moves(&plan, &moves).await {
            Ok(outcome) => outcome,
            Err(error) => {
                // Nothing landed. The operation the failure is about is the
                // one whose path it names.
                let index = operation_named_in(&error, &plan, &spans);
                ran.fail(operations, index, &error);
                return Ok(ran.finished(started));
            }
        };

        ran.report.commit = outcome.commit.clone();
        ran.report.recovery_pending = outcome.recovery_pending;
        // A direct apply that stopped partway comes back as `Ok` carrying
        // its error and the change that stopped it. The operations before
        // that one landed; the change index is turned into an operation one
        // (`>`, not `contains`, so an operation of no changes can't claim it).
        let landed = match &outcome.error {
            Some(_) => {
                let stopped_at = outcome.failed_at.unwrap_or(plan.changes.len());
                spans
                    .iter()
                    .position(|span| span.end > stopped_at)
                    .unwrap_or(operations.len() - 1)
            }
            None => operations.len(),
        };
        for index in 0..landed {
            let span = &plan.changes[spans[index].clone()];
            let record = &mut ran.report.records[index];
            record.status = OperationStatus::Applied;
            record.success = true;
            let primary = primary_path(&operations[index], span);
            if let Some(path) = &primary {
                record.path = path.clone();
                record.hash = self.hash_after(span, path).await;
            }
            record.links_updated = changed_paths(span)
                .into_iter()
                .filter(|path| {
                    Some(path) != primary.as_ref()
                        && !removed_by_move(&operations[index], span, path)
                })
                .collect();
            record.affected_files = changed_paths(span);
        }
        ran.report.executed = landed;
        if let Some(error) = outcome.error {
            let stopped_at = outcome.failed_at.unwrap_or(plan.changes.len());
            ran.fail(operations, Some(landed), &error);
            // A multi-change operation (a move and its link rewrites) can
            // stop partway through its own changes.
            ran.report.records[landed].affected_files =
                changed_paths(&plan.changes[spans[landed].start..stopped_at]);
            ran.report.partial = !outcome.changed.is_empty();
        } else {
            ran.report.success = true;
        }
        Ok(ran.finished(started))
    }

    /// The hash of the note at `path` once `span`, an operation's changes,
    /// has applied: of the content it wrote there, or for a note it renamed
    /// there, of the note as it now is. `None` for a file that isn't a note.
    async fn hash_after(&self, span: &[Change], path: &str) -> Option<String> {
        let written = span.iter().find_map(|change| match change {
            Change::Upsert {
                path: written,
                content,
            } if written == path => Some(content),
            _ => None,
        });
        match written {
            Some(content) => self.manager.hash_bytes(content).ok(),
            None if turbovault_core::is_note(Path::new(path)) => {
                let content = self.read_file(path).await.ok()?;
                self.manager.hash_bytes(content.as_bytes()).ok()
            }
            None => None,
        }
    }

    // -------- write-substrate-layering M4a: the ChangePlan translation --------
    //
    // Ports `GitFileTools::translate_op` + its per-op `fold_*` helpers
    // (git_file_tools.rs) as a backend-agnostic, git2-free builder. It
    // RETURNS a plan; it never writes (`manager.apply_changes` is bite 3's
    // wiring). Version tokens are carried as opaque `String`s (§6.1/R5) —
    // this layer never parses or validates hex format; only the substrate
    // that eventually applies the plan does that.

    /// Translate a batch of [`BatchOperation`]s into ONE [`ChangePlan`],
    /// reusing the same `compute_*` helpers `MetadataTools`/`TemplateEngine`
    /// use in their own single-op mutators — `EditNote`/`UpdateFrontmatter`/
    /// `ManageTags`/`CreateFromTemplate` run on both backends (write-
    /// substrate-layering deleted the old git-only refusal, decision 1).
    /// Pure builder — does not write. Rejects an intra-batch path collision
    /// (turbovault-0g4.5): a path may be mutated by at most one operation
    /// per batch.
    pub async fn plan(&self, operations: &[BatchOperation]) -> Result<ChangePlan> {
        self.plan_with_op_spans(operations)
            .await
            .map(|planned| planned.plan)
            .map_err(|failed| failed.error)
    }

    /// [`Self::plan`] plus, per operation, the half-open range of
    /// `plan.changes` that operation contributed. The batch report needs that
    /// mapping in both directions: change index -> operation index (the
    /// substrate's `failed_at` counts CHANGES; the wire reports OPERATIONS)
    /// and operation index -> paths (so `records[].affected_files` names what
    /// the plan actually touches, including the link-rewrite upserts a
    /// `MoveNote`/`DeleteNote` discovers from the link graph and never
    /// declares itself — TV-016).
    async fn plan_with_op_spans(
        &self,
        operations: &[BatchOperation],
    ) -> std::result::Result<Planned, PlanFailure> {
        let mut plan = ChangePlan::new(format!("batch_execute ({} ops)", operations.len()));
        let mut seen_paths: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut op_spans = Vec::with_capacity(operations.len());
        let mut moves = Vec::new();

        for (idx, op) in operations.iter().enumerate() {
            let before_changes = plan.changes.len();
            let failed = |error| PlanFailure { index: idx, error };
            plan = self
                .translate_op(plan, op, &mut moves)
                .await
                .map_err(failed)?;
            op_spans.push(before_changes..plan.changes.len());
            // Every operation is planned from the notes as they are before
            // the batch, so two that change one file would each overwrite
            // the other's work. `translate_op` plans each path as the vault
            // stores it, and the key folds what the filesystem folds, so one
            // file is one key however the operations spelled it. An
            // operation's own paths may share a key: a rename by case is one
            // file under two names.
            let mut own = Vec::new();
            for path in plan.changes[before_changes..]
                .iter()
                .flat_map(Change::touched_paths)
            {
                let key = self.manager.file_key(path);
                if seen_paths.contains(&key) {
                    return Err(failed(Error::validation_error(format!(
                        "intra-batch path collision: operation {idx} writes '{path}', which an earlier operation in this batch already writes. A path may be changed by at most one operation per batch, so split the conflicting writes across separate batches."
                    ))));
                }
                own.push(key);
            }
            seen_paths.extend(own);
        }

        // A new linker and its target never collide by write path. Verify
        // the combined plan before either backend can publish any of it.
        if operations.len() > 1 && operations.iter().any(link_sensitive) {
            self.validate_final_links(operations, &plan, &op_spans)
                .await?;
        }
        Ok(Planned {
            plan,
            spans: op_spans,
            moves,
        })
    }

    /// Atomic move + inbound-wikilink rewrite, as a plan. Ports
    /// `GitFileTools::move_file_with_link_updates` minus the apply — the
    /// rename plus every backlinking source's rewrite, all in one
    /// [`ChangePlan`], each source guarded by its own `expect_blob`.
    pub async fn plan_move_with_links(
        &self,
        from: &str,
        to: &str,
        expected_hash: Option<&str>,
        message: &str,
    ) -> Result<ChangePlan> {
        let plan = ChangePlan::new(message.to_string());
        // `None` dest precondition = expect_absent (this builder's existing
        // clobber-guard behavior; qae.6.4 adds the dest axis at the batch op only).
        let request = MoveRequest {
            from,
            to,
            expected_hash,
            dest_expected_hash: None,
        };
        let (plan, _link_sources_updated) = self
            .fold_move_with_links(plan, &request, &mut Vec::new())
            .await?;
        Ok(plan)
    }

    /// Delete + inbound-wikilink stale-wrap, as a plan. Ports
    /// `GitFileTools::delete_file_with_link_rewrite_to_stale` minus the
    /// apply — the remove plus each linker's `~~[[old]]~~` rewrite, all in
    /// one [`ChangePlan`].
    pub async fn plan_delete_with_stale_links(
        &self,
        path: &str,
        expected_hash: Option<&str>,
        message: &str,
    ) -> Result<ChangePlan> {
        let plan = ChangePlan::new(message.to_string());
        let (plan, _link_sources_updated) = self
            .fold_delete_with_stale_links(plan, path, expected_hash)
            .await?;
        Ok(plan)
    }

    // -------- write-substrate-layering M4d: manager-routed link-aware writes --

    /// Move a file and rewrite every link to it in the same plan, through
    /// the manager (both substrates). The file may be a note or any other
    /// file, such as an image, a PDF or a canvas: links and embeds to it, in
    /// notes and in canvases, follow it either way, and a file that isn't a
    /// note is renamed byte for byte. Passes the freshness gate first so the
    /// links are found in the notes as they are now. Returns the
    /// vault-relative paths of the notes and canvases whose links were
    /// rewritten. `message` is the Git commit subject (ignored on direct).
    pub async fn move_file_with_link_updates(
        &self,
        from: &str,
        to: &str,
        expected_hash: Option<&str>,
        dest_expected_hash: Option<&str>,
        message: &str,
    ) -> Result<Vec<String>> {
        let generation = self.manager.verify_links().await?;
        let mut moves = Vec::new();
        let request = MoveRequest {
            from,
            to,
            expected_hash,
            dest_expected_hash,
        };
        let (plan, updated) = self
            .fold_move_with_links(ChangePlan::new(message.to_string()), &request, &mut moves)
            .await?;
        // A best-effort direct apply that stopped mid-plan comes back as `Ok`
        // carrying its error (M5 S2), so re-raise it rather than reporting a
        // half-rewritten move as a success.
        if self.manager.verify_links().await? != generation {
            return Err(Error::concurrency_error(
                "Vault changed during link planning. Review links and retry.".to_string(),
            ));
        }
        let outcome = self.manager.apply_changes_with_moves(&plan, &moves).await?;
        stopped_partway(outcome, &format!("move of {from} to {to}"))?;
        Ok(updated)
    }

    /// Atomic delete + inbound-wikilink stale-wrap through the manager (both
    /// substrates). Same flush-then-`apply_changes` shape as
    /// [`Self::move_file_with_link_updates`]; returns the rewritten source
    /// paths.
    pub async fn delete_file_with_link_rewrite_to_stale(
        &self,
        path: &str,
        expected_hash: Option<&str>,
        message: &str,
    ) -> Result<Vec<String>> {
        let generation = self.manager.verify_links().await?;
        let (plan, updated) = self
            .fold_delete_with_stale_links(ChangePlan::new(message.to_string()), path, expected_hash)
            .await?;
        // Same re-raise as `move_file_with_link_updates`.
        if self.manager.verify_links().await? != generation {
            return Err(Error::concurrency_error(
                "Vault changed during link planning. Review links and retry.".to_string(),
            ));
        }
        let outcome = self.manager.apply_changes(&plan).await?;
        stopped_partway(outcome, &format!("delete of {path}"))?;
        Ok(updated)
    }

    // -------- internals (ported from git_file_tools.rs) --------

    async fn validate_final_links(
        &self,
        operations: &[BatchOperation],
        plan: &ChangePlan,
        spans: &[Range<usize>],
    ) -> std::result::Result<(), PlanFailure> {
        let root = self.manager.vault_path();
        let parser = turbovault_parser::Parser::new(root.clone());
        let mut after = turbovault_graph::LinkGraph::with_root(root.clone());
        let touched: std::collections::HashSet<_> = plan.touched_paths().into_iter().collect();
        let mut removed = std::collections::HashMap::new();
        let mut links = Vec::new();
        let mut cards = Vec::new();
        for file in self.manager.cached_notes().await {
            if !touched.contains(&self.manager.relative_path(&file.path)) {
                after
                    .add_file(&file)
                    .map_err(|error| PlanFailure { index: 0, error })?;
            }
        }
        for (index, (op, span)) in operations.iter().zip(spans).enumerate() {
            let failed = |error| PlanFailure { index, error };
            if link_sensitive(op) {
                let source = match op {
                    BatchOperation::MoveNote { from, .. } => from,
                    _ => op.target(),
                };
                let source = self
                    .manager
                    .resolve_path(Path::new(source))
                    .map_err(failed)?;
                removed.insert(source, index);
            }
            for change in &plan.changes[span.clone()] {
                match change {
                    Change::Upsert { path, content }
                        if turbovault_core::is_note(Path::new(path)) =>
                    {
                        let text = std::str::from_utf8(content).map_err(|_| {
                            failed(Error::validation_error("Invalid note text".to_string()))
                        })?;
                        let file = parser.parse_file(&root.join(path), text).map_err(failed)?;
                        after.add_file(&file).map_err(failed)?;
                        links.push((index, file.path, file.links));
                    }
                    Change::Upsert { path, content } if crate::canvas_tools::is_canvas(path) => {
                        let text = std::str::from_utf8(content).map_err(|_| {
                            failed(Error::validation_error("Invalid canvas text".to_owned()))
                        })?;
                        let canvas = turbovault_parser::parse_canvas(text)
                            .map_err(|e| failed(Error::parse_error(e)))?;
                        let mut outgoing = Vec::new();
                        for reference in canvas.references() {
                            match reference {
                                turbovault_parser::CanvasReference::Background {
                                    path: target,
                                    ..
                                }
                                | turbovault_parser::CanvasReference::File {
                                    path: target, ..
                                } => cards.push((index, path, target)),
                                turbovault_parser::CanvasReference::Text { link, .. } => {
                                    outgoing.push(link)
                                }
                            }
                        }
                        links.push((index, root.join(path), outgoing));
                    }
                    Change::Rename { from, to } => {
                        if let Some(note) = self.manager.cached_note(&root.join(from)).await {
                            let mut file = (*note).clone();
                            file.path = root.join(to);
                            after.add_file(&file).map_err(failed)?;
                            links.push((index, file.path, file.links));
                        }
                    }
                    _ => {}
                }
            }
        }
        let graph = self.manager.link_graph_flushed().await;
        for (index, path, target) in cards {
            if removed.iter().any(|(old, other)| {
                *other != index
                    && crate::canvas_tools::same_vault_path(
                        &self.manager.relative_path(old),
                        &target,
                    )
            }) {
                return Err(PlanFailure {
                    index,
                    error: Error::validation_error(format!(
                        "Batch link conflict: {path} references a moved or deleted file."
                    )),
                });
            }
        }
        let before = graph.read().await;
        for (index, source, outgoing) in links {
            for link in outgoing {
                if let Some(old) = before.resolve_from(&source, &link.target)
                    && let Some(&other) = removed.get(old)
                    && other != index
                    && after.resolve_from(&source, &link.target) != Some(old)
                {
                    return Err(PlanFailure {
                        index,
                        error: Error::validation_error(format!(
                            "Batch link conflict: {} links to {} moved or deleted by operation {other}. Split the batch and review links.",
                            self.manager.relative_path(&source),
                            self.manager.relative_path(old)
                        )),
                    });
                }
            }
        }
        Ok(())
    }

    /// Fold `op` onto `plan`. A move that copies its note to the new path
    /// and removes the old one is added to `moves` (see [`Planned::moves`]).
    async fn translate_op(
        &self,
        plan: ChangePlan,
        op: &BatchOperation,
        moves: &mut Vec<(String, String)>,
    ) -> Result<ChangePlan> {
        Ok(match op {
            BatchOperation::CreateNote {
                path,
                content,
                force,
            } => {
                // `force` once made this a blind write. Replacing a note
                // takes its hash, which only `WriteNote` carries, so a
                // create is a create whatever `force` says.
                let _ = force;
                let path = self.stored_path(path)?;
                self.refuse_to_replace(
                    &path,
                    "CreateNote only creates a note. To replace this one, use WriteNote with expected_hash",
                )
                .await?;
                plan.create(path, content.as_bytes())
            }
            BatchOperation::WriteNote {
                path,
                content,
                expected_hash,
            } => {
                // The rule `write_note` has: with no `expected_hash` the
                // write only creates, and replacing a note takes its hash,
                // or `blind` said in so many words.
                let path = self.stored_path(path)?;
                let guard =
                    Precondition::from_wire(expected_hash.as_deref(), Precondition::ExpectAbsent);
                if guard == Precondition::ExpectAbsent {
                    self.refuse_to_replace(&path, "Pass expected_hash to replace it")
                        .await?;
                }
                let plan = plan.upsert(path.clone(), content.as_bytes());
                match guard {
                    // Blind is the absence of a guard.
                    Precondition::Blind => plan,
                    guard => plan.with_precondition(path, guard),
                }
            }
            BatchOperation::DeleteNote {
                path,
                expected_hash,
                on_backlinks,
            } => {
                self.fold_delete_note(
                    plan,
                    path,
                    expected_hash.as_deref(),
                    on_backlinks.as_deref(),
                )
                .await?
            }
            BatchOperation::MoveNote {
                from,
                to,
                expected_hash,
                dest_expected_hash,
                update_backlinks,
            } => {
                let request = MoveRequest {
                    from,
                    to,
                    expected_hash: expected_hash.as_deref(),
                    dest_expected_hash: dest_expected_hash.as_deref(),
                };
                self.fold_move_note(plan, &request, *update_backlinks, moves)
                    .await?
            }
            BatchOperation::UpdateLinks {
                file,
                old_target,
                new_target,
                expected_hash,
            } => {
                if old_target.trim().is_empty() || new_target.trim().is_empty() {
                    return Err(Error::validation_error(
                        "UpdateLinks: old_target and new_target must each name a link target, such as `Old Note`",
                    ));
                }
                // The new target is a note's name or path, written into
                // every kind of link, so it has to be one a link can carry.
                turbovault_core::ensure_linkable_name(Path::new(new_target.trim()))?;
                let file = &self.stored_path(file)?;
                let current = self.read_file(file).await?;
                // Only links the parser finds, whose target is the old one.
                // This was a text replace over the whole note, which also
                // rewrote prose, headings, code and longer names.
                let updated =
                    crate::wikilink_rewriter::try_retarget_links(&current, old_target, new_target)?;
                self.replace_what_was_read(plan, file, &current, updated, expected_hash.as_deref())?
            }
            BatchOperation::EditNote {
                path,
                edits,
                expected_hash,
            } => {
                self.fold_edit_note(plan, path, edits, expected_hash.as_deref())
                    .await?
            }
            BatchOperation::UpdateFrontmatter {
                path,
                frontmatter,
                merge,
                expected_hash,
            } => {
                self.fold_update_frontmatter(
                    plan,
                    path,
                    frontmatter,
                    *merge,
                    expected_hash.as_deref(),
                )
                .await?
            }
            BatchOperation::ManageTags {
                path,
                operation,
                tags,
                expected_hash,
            } => {
                self.fold_manage_tags(plan, path, operation, tags, expected_hash.as_deref())
                    .await?
            }
            BatchOperation::CreateFromTemplate {
                template_id,
                path,
                fields,
                force,
            } => {
                self.fold_create_from_template(plan, template_id, path, fields, *force)
                    .await?
            }
        })
    }

    /// DeleteNote arm (turbovault-0g4.7) — backlink-aware delete: refuse
    /// (default) / rewrite-stale-callout / force.
    async fn fold_delete_note(
        &self,
        plan: ChangePlan,
        path: &str,
        expected_hash: Option<&str>,
        on_backlinks: Option<&str>,
    ) -> Result<ChangePlan> {
        // Not found before anything else, whatever `on_backlinks` or hash.
        self.manager.ensure_exists(Path::new(path)).await?;
        let path = &self.stored_path(path)?;
        Ok(match on_backlinks.unwrap_or("refuse") {
            // Bare delete — leave inbound links dangling (pre-0g4.7 behavior).
            "force" => remove_expecting(plan, path, expected_hash),
            // Atomically strikethrough every linker in the same plan.
            "rewrite-stale-callout" => {
                self.fold_delete_with_stale_links(plan, path, expected_hash)
                    .await?
                    .0
            }
            "refuse" => {
                let backlinks = self.list_inbound_backlinks(path).await?;
                if !backlinks.is_empty() {
                    return Err(Error::validation_error(format!(
                        "DeleteNote refused: '{}' has {} inbound backlink(s) [{}]. Pass on_backlinks=\"rewrite-stale-callout\" to strikethrough every linker in the same commit, or \"force\" to delete and leave them broken.",
                        path,
                        backlinks.len(),
                        backlinks.join(", ")
                    )));
                }
                remove_expecting(plan, path, expected_hash)
            }
            other => {
                return Err(Error::validation_error(format!(
                    "DeleteNote: unknown on_backlinks mode '{}' (expected refuse|rewrite-stale-callout|force)",
                    other
                )));
            }
        })
    }

    /// MoveNote arm (turbovault-0g4.6) — default rewrites inbound wikilinks
    /// in the same plan; update_backlinks=false is rename-only.
    async fn fold_move_note(
        &self,
        plan: ChangePlan,
        request: &MoveRequest<'_>,
        update_backlinks: Option<bool>,
        moves: &mut Vec<(String, String)>,
    ) -> Result<ChangePlan> {
        if update_backlinks.unwrap_or(true) {
            Ok(self.fold_move_with_links(plan, request, moves).await?.0)
        } else {
            // Rename-only: the links to the note are left as they are. One
            // rename, as `move_note` makes without link updates: the note is
            // at one path or the other whatever happens partway, and it
            // moves as it is rather than as it was when this was planned.
            // It is still held to the content read here, like every other
            // operation in a batch. A file that isn't a note needn't be
            // text, so it is held to the caller's hash, or to being there.
            let source = self.manager.resolve_path(Path::new(request.from))?;
            if !turbovault_core::is_note(&source) {
                self.manager.ensure_exists(Path::new(request.from)).await?;
                let ends = self.move_ends(request.from, request.to)?;
                return Ok(rename_file(plan, &ends, request));
            }
            let content = self.read_file(request.from).await?;
            let ends = self.move_ends(request.from, request.to)?;
            let read = self.version_read(&ends.from, content.as_bytes(), request.expected_hash)?;
            let plan = rename_in_place(plan, &ends).expect_blob(ends.from.clone(), read);
            Ok(if ends.same_file {
                plan
            } else {
                apply_dest_precondition(plan, &ends.to, request.dest_expected_hash)
            })
        }
    }

    /// EditNote arm (turbovault-0g4.1) — SEARCH/REPLACE blocks folded into
    /// the batch plan (the same `EditEngine` path `edit_file` uses, minus
    /// the dry-run/hash reporting a batch doesn't need).
    async fn fold_edit_note(
        &self,
        plan: ChangePlan,
        path: &str,
        edits: &str,
        expected_hash: Option<&str>,
    ) -> Result<ChangePlan> {
        let path = &self.stored_path(path)?;
        let current = self.read_file(path).await?;
        let engine = EditEngine::new();
        let blocks = engine.parse_blocks(edits)?;
        let (_result, new_content) = engine.apply_edits(&current, &blocks, false)?;
        self.replace_what_was_read(plan, path, &current, new_content, expected_hash)
    }

    /// UpdateFrontmatter arm (turbovault-0g4.2) — reuse
    /// `MetadataTools::compute_update_frontmatter` (read + merge in
    /// memory), fold the resulting content into the batch plan.
    async fn fold_update_frontmatter(
        &self,
        plan: ChangePlan,
        path: &str,
        frontmatter: &std::collections::HashMap<String, serde_json::Value>,
        merge: Option<bool>,
        expected_hash: Option<&str>,
    ) -> Result<ChangePlan> {
        let path = &self.stored_path(path)?;
        // Read before the change is computed, so the note is held to a
        // version no newer than the one the change was made from.
        let current = self.read_file(path).await?;
        let mt = crate::MetadataTools::new(Arc::clone(&self.manager));
        let fm_map: serde_json::Map<String, serde_json::Value> =
            frontmatter.clone().into_iter().collect();
        let (new_content, _info) = mt
            .compute_update_frontmatter(path, fm_map, merge.unwrap_or(true))
            .await?;
        self.replace_what_was_read(plan, path, &current, new_content, expected_hash)
    }

    /// ManageTags arm (turbovault-0g4.3) — reuse
    /// `MetadataTools::compute_manage_tags`; "list" is read-only (returns
    /// None) and rejected inside a batch.
    async fn fold_manage_tags(
        &self,
        plan: ChangePlan,
        path: &str,
        operation: &str,
        tags: &[String],
        expected_hash: Option<&str>,
    ) -> Result<ChangePlan> {
        let path = &self.stored_path(path)?;
        // Read first, as in `fold_update_frontmatter`.
        let current = self.read_file(path).await?;
        let mt = crate::MetadataTools::new(Arc::clone(&self.manager));
        let (maybe, _info) = mt.compute_manage_tags(path, operation, Some(tags)).await?;
        let new_content = match maybe {
            Some(content) => content,
            // An add or remove that changes nothing (the tag is there
            // already, or was never there) folds the note in as it is, so
            // the op still succeeds and its `expected_hash` is still checked.
            None if matches!(operation, "add" | "remove") => current.clone(),
            None => {
                return Err(Error::validation_error(format!(
                    "ManageTags operation '{}' produces no write; only 'add'/'remove' are valid in a batch ('list' is read-only)",
                    operation
                )));
            }
        };
        self.replace_what_was_read(plan, path, &current, new_content, expected_hash)
    }

    /// CreateFromTemplate arm (turbovault-0g4.4) — render via
    /// `TemplateEngine::compute_from_template`, then strict-create
    /// (default, expect_absent) or force-upsert (overwrite).
    async fn fold_create_from_template(
        &self,
        plan: ChangePlan,
        template_id: &str,
        path: &str,
        fields: &std::collections::HashMap<String, String>,
        force: Option<bool>,
    ) -> Result<ChangePlan> {
        let path = &self.stored_path(path)?;
        let engine = crate::TemplateEngine::new(Arc::clone(&self.manager));
        let (content, _info) = engine
            .compute_from_template(template_id, path, fields.clone())
            .await?;
        Ok(if force.unwrap_or(false) {
            plan.upsert(path, content.into_bytes())
        } else {
            plan.create(path, content.into_bytes())
        })
    }

    /// Fold an atomic move + inbound-wikilink rewrite onto an existing
    /// plan. Resolves backlinks via the in-memory link graph, rewrites each
    /// source (OFM-aware), and chains `remove(from)` + `upsert(to)` +
    /// `expect_absent(to)` (+ optional `expect_blob(from)`) + each source's
    /// `upsert`/`expect_blob`. Returns the augmented plan and the list of
    /// rewritten source paths.
    ///
    /// Git2-free at this layer: the per-source CAS token is minted via
    /// [`VaultManager::hash_bytes`], which asks this vault's OWN configured
    /// substrate for the token format it will itself validate at apply time
    /// (sha256 for Direct, a git blob oid for Git) — this fold never
    /// hardcodes one backend's convention or parses hex itself.
    ///
    /// Resolves against the link graph, so the caller must ensure it is
    /// coherent (the MCP layer drains the reindex queue before a
    /// backlink-aware move; unit tests call `manager.initialize()`).
    async fn fold_move_with_links(
        &self,
        plan: ChangePlan,
        request: &MoveRequest<'_>,
        moves: &mut Vec<(String, String)>,
    ) -> Result<(ChangePlan, Vec<String>)> {
        use crate::wikilink_rewriter::{Moved, links_in, rewrite_links_to_moved};

        // A file that isn't a note is not in the link graph, and may not be
        // text at all.
        let source = self.manager.resolve_path(Path::new(request.from))?;
        if !turbovault_core::is_note(&source) {
            return self.fold_file_move_with_links(plan, request).await;
        }

        let content = self.read_file(request.from).await?;
        let ends = self.move_ends(request.from, request.to)?;
        let (from, to, from_full) = (ends.from.as_str(), ends.to.as_str(), &ends.from_full);
        // What names will mean once the note is at its new path: its own
        // new name, to each note that links to it, and the targets of its
        // own links, read from where it will be.
        let new_name = ends.new_name();
        let own_links = links_in(&content);
        let after = self
            .after_move(
                &ends,
                own_links
                    .iter()
                    .map(|link| link.target.as_str())
                    .chain([new_name.as_str()]),
            )
            .await?;

        let backlink_paths = {
            let lg = self.manager.link_graph_flushed().await;
            let graph = lg.read().await;
            graph
                .backlinks(from_full)
                .map_err(|e| Error::other(format!("backlink lookup: {}", e)))?
                .into_iter()
                .map(|(p, _links)| p)
                .collect::<Vec<_>>()
        };

        // Read each source, rewrite the links in it that the graph resolves to
        // `from`, and capture a content hash for the precondition. Skip sources
        // whose rewritten content equals the original (every link to `from`
        // reached it through an alias, which still resolves after the move).
        let mut link_updates: Vec<(String, String, String)> = Vec::new();
        for full_src in &backlink_paths {
            let rel_str = self.rel_backlink_path(full_src)?;
            let src_content = self.read_file(&rel_str).await?;
            let links = self
                .links_resolving_to(full_src, &src_content, from_full)
                .await;
            let moved = Moved {
                old: from,
                new: to,
                name_reaches_it: after.reaches_moved(full_src, &new_name),
            };
            let rewritten = rewrite_links_to_moved(&rel_str, &src_content, &links, &moved)?;
            if rewritten == src_content {
                continue;
            }
            let src_hash = self.manager.hash_bytes(src_content.as_bytes())?;
            link_updates.push((rel_str, rewritten, src_hash));
        }
        // Canvases are not in the link graph; their file nodes and text
        // links to `from` follow the move the same way, in the same plan.
        {
            let root = self.manager.vault_path();
            let lg = self.manager.link_graph_flushed().await;
            let graph = lg.read().await;
            let links = crate::canvas_tools::MoveLinks {
                points_here: &|canvas, target| {
                    graph.resolve_from(&root.join(canvas), target) == Some(from_full)
                },
                name_reaches_it: &|canvas| after.reaches_moved(&root.join(canvas), &new_name),
            };
            link_updates.extend(
                crate::canvas_tools::CanvasTools::new(self.manager.clone())
                    .rewrites_for_move_where(from, to, &links)
                    .await?,
            );
        }

        // The source is held to the content this move read, unless the caller
        // pinned it already: an edit that lands while the backlinks are being
        // read would otherwise be deleted with it.
        let from_token = self.version_read(from, content.as_bytes(), request.expected_hash)?;
        // A rename by case is one file under a new name. Written as a copy
        // and a remove, it would write the note and then delete it. Its own
        // links by name still reach it, since names are matched without
        // regard to case, so they keep the old spelling.
        let moved = if ends.same_file {
            None
        } else {
            Some(self.with_own_links_moved(&ends, &content, &after).await?)
        };
        // A move that changes no bytes, its own or another note's, is a
        // rename too: the note moves as it is, and the audit trail records
        // the move it is.
        let renamed =
            ends.same_file || (link_updates.is_empty() && moved.as_deref() == Some(&content));
        let mut plan = if renamed {
            let plan = rename_in_place(plan, &ends).expect_blob(from, from_token);
            if ends.same_file {
                plan
            } else {
                apply_dest_precondition(plan, to, request.dest_expected_hash)
            }
        } else {
            moves.push((from.to_string(), to.to_string()));
            let plan = plan
                .upsert(to, moved.unwrap_or_default().into_bytes())
                .expect_blob(from, from_token);
            apply_dest_precondition(plan, to, request.dest_expected_hash)
        };
        for (rel_path, rewritten, hash) in &link_updates {
            plan = plan
                .upsert(rel_path.clone(), rewritten.clone().into_bytes())
                .expect_blob(rel_path.clone(), hash.clone());
        }
        // The source goes last. A direct apply is sequential with no
        // rollback, so a failure partway leaves a copy behind rather than no
        // copy at all.
        let plan = if renamed { plan } else { plan.remove(from) };

        let updated = link_updates.into_iter().map(|(p, _, _)| p).collect();
        Ok((plan, updated))
    }

    /// Fold a delete + inbound-wikilink stale-wrap onto an existing plan.
    /// Resolves backlinks via the link graph, wraps each linker's
    /// references to `path` as `~~[[old]]~~` strikethrough, and chains
    /// `remove(path)` (+ optional `expect_blob(path)`) + each source's
    /// `upsert`/`expect_blob`. Returns the augmented plan and the list of
    /// rewritten source paths. Same [`VaultManager::hash_bytes`]-minted
    /// token + link-graph-coherence notes as [`Self::fold_move_with_links`].
    async fn fold_delete_with_stale_links(
        &self,
        plan: ChangePlan,
        path: &str,
        expected_target: Option<&str>,
    ) -> Result<(ChangePlan, Vec<String>)> {
        use crate::wikilink_rewriter::wrap_links_as_stale;

        // Not found before anything else, whatever the hash.
        self.manager.ensure_exists(Path::new(path)).await?;
        let target_full = self.manager.resolve_path(Path::new(path))?;
        let path = &self.manager.relative_path(&target_full);
        let backlink_paths = {
            let lg = self.manager.link_graph_flushed().await;
            let graph = lg.read().await;
            graph
                .backlinks(&target_full)
                .map_err(|e| Error::other(format!("backlink lookup: {}", e)))?
                .into_iter()
                .map(|(p, _links)| p)
                .collect::<Vec<_>>()
        };

        let mut link_updates: Vec<(String, String, String)> = Vec::new();
        for full_src in &backlink_paths {
            let rel_str = self.rel_backlink_path(full_src)?;
            let src_content = self.read_file(&rel_str).await?;
            let links = self
                .links_resolving_to(full_src, &src_content, &target_full)
                .await;
            let rewritten = wrap_links_as_stale(&src_content, &links);
            if rewritten == src_content {
                continue;
            }
            let src_hash = self.manager.hash_bytes(src_content.as_bytes())?;
            link_updates.push((rel_str, rewritten, src_hash));
        }

        // The note is held to the token the caller read, else to the in-place
        // default: it must be there.
        let mut plan = plan.with_precondition(path, in_place_guard(expected_target));
        for (rel_path, rewritten, hash) in &link_updates {
            plan = plan
                .upsert(rel_path.clone(), rewritten.clone().into_bytes())
                .expect_blob(rel_path.clone(), hash.clone());
        }
        // The note goes last, as in a move: a failure partway leaves it in
        // place with some links already marked, not gone with none marked.
        let plan = plan.remove(path);

        let updated = link_updates.into_iter().map(|(p, _, _)| p).collect();
        Ok((plan, updated))
    }

    /// The version of the note at `path` an operation must find when the
    /// batch applies: the content it read and worked from, `read`.
    ///
    /// A batch plans every operation first and applies the plan afterwards,
    /// so without this an edit saved in between (in Obsidian, by another
    /// tool call) would be overwritten with content computed from the older
    /// text. The caller's own `expected_hash`, when it is a hash, has to be
    /// the hash of that content too: a stale one is refused here, before
    /// there is a plan.
    fn version_read(&self, path: &str, read: &[u8], expected_hash: Option<&str>) -> Result<String> {
        let read_hash = self.manager.hash_bytes(read)?;
        match Precondition::for_in_place(expected_hash) {
            Precondition::ExpectBlob(expected) if expected != read_hash => {
                Err(Error::concurrency_error(format!(
                    "{path} changed since it was read. Expected hash: {expected}, actual: {read_hash}. Re-read the note and retry."
                )))
            }
            _ => Ok(read_hash),
        }
    }

    /// Fold "replace the note at `path` with `updated`" onto `plan`, held to
    /// `read`, the content `updated` was computed from
    /// ([`Self::version_read`]). The shared tail of every operation that
    /// changes a note in place.
    fn replace_what_was_read(
        &self,
        plan: ChangePlan,
        path: &str,
        read: &str,
        updated: String,
        expected_hash: Option<&str>,
    ) -> Result<ChangePlan> {
        let read_hash = self.version_read(path, read.as_bytes(), expected_hash)?;
        Ok(plan
            .upsert(path, updated.into_bytes())
            .expect_blob(path, read_hash))
    }

    /// Refuse, as a write that only creates does, when something is already
    /// at `path` (as the vault stores it). The substrate's own guard says the
    /// same later; here the refusal can say what to do instead (`advice`).
    async fn refuse_to_replace(&self, path: &str, advice: &str) -> Result<()> {
        let resolved = self.manager.resolve_path(Path::new(path))?;
        if tokio::fs::try_exists(&resolved).await.unwrap_or(false) {
            return Err(Error::concurrency_error(format!(
                "'{path}' exists. {advice} (its `hash` from read_note, or \"blind\" to replace it without checking)."
            )));
        }
        Ok(())
    }

    /// `path` as the vault stores it: vault-relative, with `.` and `..`
    /// worked out and each name spelled the way the filesystem has it. The
    /// link graph, the plan and the collision check all key a note by this
    /// path, so a note named another way (`Notes/Old.md` for `notes/old.md`,
    /// `x/../old.md`) is still the same note to all three.
    fn stored_path(&self, path: &str) -> Result<String> {
        let resolved = self.manager.resolve_path(Path::new(path))?;
        Ok(self.manager.relative_path(&resolved))
    }

    /// Resolve the two ends of a move. Both come back as the vault stores
    /// them, so the plan, the link graph lookup and the link rewriter all
    /// name the note the same way. A destination that is the source itself
    /// is refused, and so is a new name Obsidian can't link to.
    fn move_ends(&self, from: &str, to: &str) -> Result<MoveEnds> {
        let from_full = self.manager.resolve_path(Path::new(from))?;
        let target = self
            .manager
            .resolve_move_target(&from_full, Path::new(to))?;
        // A new name no link can carry would break every link rewritten to
        // follow the file. A file that already has such a name keeps it
        // when it only changes folder: nothing links to it that could break.
        if target.path.file_name() != from_full.file_name() {
            turbovault_core::ensure_linkable_name(&target.path)?;
        }
        Ok(MoveEnds {
            from: self.manager.relative_path(&from_full),
            to: self.manager.relative_path(&target.path),
            from_full,
            to_full: target.path,
            same_file: target.same_file,
        })
    }

    /// Fold the move of a file that isn't a note (an image, a PDF, a canvas)
    /// onto `plan`, with the rewrite of every link and embed that points at
    /// it, in notes and in canvases.
    ///
    /// The move is one rename, so the bytes never enter the plan: the file
    /// can be large and needn't be text. The link graph holds notes only,
    /// so the links to the file are found by reading the notes that mention
    /// its name. Which of several files of one name a link means is still
    /// the graph's rule to decide: a graph of the files of that name is
    /// asked, as it is and as it will be once the file has moved.
    async fn fold_file_move_with_links(
        &self,
        plan: ChangePlan,
        request: &MoveRequest<'_>,
    ) -> Result<(ChangePlan, Vec<String>)> {
        use crate::wikilink_rewriter::{Moved, links_in, rewrite_links_to_moved};

        self.manager.ensure_exists(Path::new(request.from)).await?;
        let ends = self.move_ends(request.from, request.to)?;
        let (from, to) = (ends.from.as_str(), ends.to.as_str());
        let name_of = |path: &Path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let (old_name, new_name) = (name_of(&ends.from_full), name_of(&ends.to_full));

        let namesakes = self.files_named(&[&old_name, &new_name]).await?;
        let named = |name: &str| {
            let name = name.to_lowercase();
            namesakes
                .iter()
                .filter(move |path| name_of(path).to_lowercase() == name)
        };
        let before = graph_of_files(named(&old_name).cloned())?;
        let after = graph_of_files(
            named(&new_name)
                .filter(|path| **path != ends.from_full)
                .cloned()
                .chain([ends.to_full.clone()]),
        )?;
        let root = self.manager.vault_path();
        // A link names the file by its name, extension included: `[[chart]]`
        // is a note, whatever `chart.png` is called.
        let old_key = old_name.to_lowercase();
        let points_here = |source: &Path, target: &str| {
            turbovault_core::okf::normalize_link_target(target)
                .is_some_and(|parts| parts.last() == Some(&old_key))
                && before.resolve_from(source, target) == Some(&ends.from_full)
        };
        let name_reaches_it =
            |source: &Path| after.resolve_from(source, &new_name) == Some(&ends.to_full);

        let mut link_updates: Vec<(String, String, String)> = Vec::new();
        // In path order, so the notes updated come back the same way each time.
        let mut notes = self.manager.cached_notes().await;
        notes.sort_by(|a, b| a.path.cmp(&b.path));
        for note in notes {
            if !note
                .links
                .iter()
                .any(|link| points_here(&note.path, &link.target))
            {
                continue;
            }
            let rel = self.manager.relative_path(&note.path);
            let content = self.read_file(&rel).await?;
            let links: Vec<_> = links_in(&content)
                .into_iter()
                .filter(|link| points_here(&note.path, &link.target))
                .collect();
            let moved = Moved {
                old: from,
                new: to,
                name_reaches_it: name_reaches_it(&note.path),
            };
            let rewritten = rewrite_links_to_moved(&rel, &content, &links, &moved)?;
            if rewritten != content {
                let hash = self.manager.hash_bytes(content.as_bytes())?;
                link_updates.push((rel, rewritten, hash));
            }
        }
        let links = crate::canvas_tools::MoveLinks {
            points_here: &|canvas, target| points_here(&root.join(canvas), target),
            name_reaches_it: &|canvas| name_reaches_it(&root.join(canvas)),
        };
        link_updates.extend(
            crate::canvas_tools::CanvasTools::new(self.manager.clone())
                .rewrites_for_move_where(from, to, &links)
                .await?
                .into_iter()
                // A canvas that is itself the file being moved moves as it is.
                .filter(|(canvas, _, _)| canvas != from),
        );

        let mut plan = rename_file(plan, &ends, request);
        for (path, rewritten, hash) in &link_updates {
            plan = plan
                .upsert(path.clone(), rewritten.clone().into_bytes())
                .expect_blob(path.clone(), hash.clone());
        }
        let updated = link_updates.into_iter().map(|(path, _, _)| path).collect();
        Ok((plan, updated))
    }

    /// Every file in the vault whose name is one of `names`, compared
    /// without regard to case, as absolute paths in order. Protected folders
    /// are passed over, and a symlinked folder isn't followed, as in a scan.
    async fn files_named(&self, names: &[&str]) -> Result<Vec<PathBuf>> {
        let wanted: Vec<String> = names.iter().map(|name| name.to_lowercase()).collect();
        let manager = Arc::clone(&self.manager);
        tokio::task::spawn_blocking(move || {
            let mut found = Vec::new();
            let mut folders = vec![manager.vault_path().to_path_buf()];
            while let Some(folder) = folders.pop() {
                let Ok(entries) = std::fs::read_dir(&folder) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if manager.ensure_path_is_not_protected(&path).is_err() {
                        continue;
                    }
                    let Ok(kind) = entry.file_type() else {
                        continue;
                    };
                    if kind.is_dir() {
                        folders.push(path);
                    } else if kind.is_file()
                        && entry
                            .file_name()
                            .to_str()
                            .is_some_and(|name| wanted.contains(&name.to_lowercase()))
                    {
                        found.push(path);
                    }
                }
            }
            found.sort();
            found
        })
        .await
        .map_err(|e| Error::other(format!("vault walk task failed: {e}")))
    }

    /// `content`, the note the move in `ends` carries, with its own links
    /// brought along: links to itself, links written as paths from its old
    /// folder, and links by name that would mean another note from its new
    /// place. See [`crate::wikilink_rewriter::rewrite_own_links`].
    async fn with_own_links_moved(
        &self,
        ends: &MoveEnds,
        content: &str,
        after: &AfterMove,
    ) -> Result<String> {
        use crate::wikilink_rewriter::{
            Moved, OwnLinks, folder_relative_candidates, rewrite_own_links,
        };

        // A path with folders in it is a path from the note's folder only
        // if it names a file from there, with or without the `.md` a link
        // may leave off.
        let mut from_its_folder = std::collections::HashSet::new();
        for candidate in folder_relative_candidates(content, &ends.from) {
            for path in [candidate.clone(), format!("{candidate}.md")] {
                let there = match self.manager.resolve_path(Path::new(&path)) {
                    Ok(resolved) => tokio::fs::metadata(&resolved)
                        .await
                        .is_ok_and(|metadata| metadata.is_file()),
                    Err(_) => false,
                };
                if there {
                    from_its_folder.insert(candidate.clone());
                }
            }
        }

        let lg = self.manager.link_graph_flushed().await;
        let graph = lg.read().await;
        rewrite_own_links(
            content,
            &OwnLinks {
                moved: Moved {
                    old: &ends.from,
                    new: &ends.to,
                    name_reaches_it: after.reaches_moved(&ends.to_full, &ends.new_name()),
                },
                before: &|target| {
                    graph
                        .resolve_from(&ends.from_full, target)
                        .map(|note| self.manager.relative_path(note))
                },
                after: &|target| {
                    after
                        .graph
                        .resolve_from(&ends.to_full, target)
                        .map(|note| self.manager.relative_path(note))
                },
                exists: &|path| from_its_folder.contains(path),
            },
        )
    }

    /// What link targets will resolve to once the move in `ends` has
    /// happened, for the targets in `texts`.
    ///
    /// The answer is the link graph's own: a small graph holding the moved
    /// note at its new path and every other note one of `texts` could name,
    /// by its file name or an alias. Whichever of them the graph prefers
    /// when several answer to a name is then decided by the graph's rules,
    /// not by a copy of them here. Asking the live graph would not do, since
    /// there the note is still at its old path.
    async fn after_move<'t>(
        &self,
        ends: &MoveEnds,
        texts: impl IntoIterator<Item = &'t str>,
    ) -> Result<AfterMove> {
        let mut stems = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for parts in texts
            .into_iter()
            .filter_map(turbovault_core::okf::normalize_link_target)
        {
            names.insert(parts.join("/"));
            stems.extend(parts.into_iter().next_back());
        }

        let mut graph = turbovault_graph::LinkGraph::new();
        let mut moved = false;
        for note in self.manager.cached_notes().await {
            if note.path == ends.from_full {
                let mut note = turbovault_core::VaultFile::clone(&note);
                note.path = ends.to_full.clone();
                graph.add_file(&note)?;
                moved = true;
                continue;
            }
            let stem = note.path.file_stem().and_then(|stem| stem.to_str());
            let named = stem.is_some_and(|stem| stems.contains(&stem.to_lowercase()))
                || note.frontmatter.as_ref().is_some_and(|frontmatter| {
                    frontmatter
                        .aliases()
                        .iter()
                        .any(|alias| names.contains(&alias.to_lowercase()))
                });
            if named {
                graph.add_file(&note)?;
            }
        }
        if !moved {
            // Not a note the cache holds. It still has a name at its new
            // path, and nothing else of it matters here.
            graph.add_file(&named_file(ends.to_full.clone()))?;
        }
        Ok(AfterMove {
            graph,
            to_full: ends.to_full.clone(),
        })
    }

    /// The links in `content`, the note at `source` (wikilinks, embeds and
    /// internal Markdown links), that the link graph resolves to `target`
    /// (an absolute vault path), relative ones from `source`'s folder.
    /// `content` is parsed as read, not
    /// taken from the graph's copy, so every span is a span of the text about
    /// to be rewritten even if the file changed since it was last indexed.
    async fn links_resolving_to(
        &self,
        source: &std::path::Path,
        content: &str,
        target: &std::path::Path,
    ) -> Vec<turbovault_core::Link> {
        let links = crate::wikilink_rewriter::links_in(content);
        let lg = self.manager.link_graph_flushed().await;
        let graph = lg.read().await;
        links
            .into_iter()
            .filter(|link| {
                graph
                    .resolve_from(source, &link.target)
                    .is_some_and(|p| p == target)
            })
            .collect()
    }

    /// Return the list of vault-relative source paths that have inbound
    /// wikilinks targeting `path`. Used by [`Self::fold_delete_note`]'s
    /// "refuse-if-backlinks" default — every backlink found must be counted,
    /// so a non-UTF-8 source path errors loudly here (matching
    /// [`Self::fold_move_with_links`] / [`Self::fold_delete_with_stale_links`])
    /// rather than being silently dropped, which would undercount and let
    /// the refuse-by-default safety check pass with a real backlink still
    /// present.
    async fn list_inbound_backlinks(&self, path: &str) -> Result<Vec<String>> {
        let backlink_paths = {
            let lg = self.manager.link_graph_flushed().await;
            let graph = lg.read().await;
            graph
                .backlinks(&self.manager.resolve_path(Path::new(path))?)
                .map_err(|e| Error::other(format!("backlink lookup: {}", e)))?
                .into_iter()
                .map(|(p, _)| p)
                .collect::<Vec<_>>()
        };
        let mut out = Vec::new();
        for full_src in backlink_paths {
            out.push(self.rel_backlink_path(&full_src)?);
        }
        // A canvas pointing at the note would show a missing-file card too.
        out.extend(
            crate::canvas_tools::CanvasTools::new(self.manager.clone())
                .canvases_referencing(path)
                .await?,
        );
        Ok(out)
    }

    /// Vault-relative, `/`-separated form of a backlink source path the link
    /// graph handed back (an absolute, natively-separated `PathBuf`).
    ///
    /// Errors loudly on non-UTF-8 rather than silently dropping the source.
    /// Shared by [`Self::fold_move_with_links`],
    /// [`Self::fold_delete_with_stale_links`], and
    /// [`Self::list_inbound_backlinks`], all of which fold the result into a
    /// [`ChangePlan`] path or a refuse-by-default backlink count, where an
    /// undercounted or `\`-separated path (mismatching the `/`-separated
    /// keys the rest of the write path uses) would be a correctness bug, not
    /// just a cosmetic one.
    fn rel_backlink_path(&self, full_src: &std::path::Path) -> Result<String> {
        let rel = full_src
            .strip_prefix(self.manager.vault_path())
            .unwrap_or(full_src);
        rel.to_str()
            .ok_or_else(|| Error::invalid_path(format!("non-utf8 source path: {:?}", rel)))?;
        Ok(turbovault_core::path_to_slash(rel))
    }
}

/// A move as its caller asks for it.
struct MoveRequest<'a> {
    /// Path of the file to move, as the caller wrote it.
    from: &'a str,
    /// Path to move it to, as the caller wrote it.
    to: &'a str,
    /// The source's `expected_hash`, a hash or a sentinel.
    expected_hash: Option<&'a str>,
    /// The destination's guard, decoded by [`apply_dest_precondition`].
    dest_expected_hash: Option<&'a str>,
}

/// A batch, planned: see [`BatchTools::plan_with_op_spans`].
struct Planned {
    plan: ChangePlan,
    /// Per operation, the range of `plan.changes` it contributed.
    spans: Vec<Range<usize>>,
    /// The notes the plan moves by writing each at its new path and
    /// removing it from the old one, as `(from, to)`. The manager is told,
    /// so that such a move needs the `move` operation and not `write` and
    /// `delete` ([`VaultManager::apply_changes_with_moves`]).
    moves: Vec<(String, String)>,
}

/// The two ends of a move, resolved by [`BatchTools::move_ends`].
struct MoveEnds {
    /// Vault-relative path of the source, as stored.
    from: String,
    /// Vault-relative path of the destination.
    to: String,
    /// Absolute path of the source, the key the link graph holds it under.
    from_full: PathBuf,
    /// Absolute path of the destination.
    to_full: PathBuf,
    /// The destination is the source's own file under a new spelling of its
    /// name: a rename by case on a filesystem that folds names.
    same_file: bool,
}

impl MoveEnds {
    /// The moved file's name at its new path, without its extension: what a
    /// link by name alone writes.
    fn new_name(&self) -> String {
        self.to_full
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// The vault's names once a move has happened: see
/// [`BatchTools::after_move`].
struct AfterMove {
    graph: turbovault_graph::LinkGraph,
    to_full: PathBuf,
}

impl AfterMove {
    /// Whether `target`, written in the note at `source` (an absolute
    /// path), will resolve to the moved note.
    fn reaches_moved(&self, source: &Path, target: &str) -> bool {
        self.graph.resolve_from(source, target) == Some(&self.to_full)
    }
}

/// A file as a link graph needs it to answer for its name: a path, and
/// nothing read from it.
fn named_file(path: PathBuf) -> turbovault_core::VaultFile {
    let metadata = turbovault_core::FileMetadata {
        path: path.clone(),
        size: 0,
        created_at: 0.0,
        modified_at: 0.0,
        checksum: String::new(),
        is_attachment: false,
    };
    turbovault_core::VaultFile::new(path, String::new(), metadata)
}

/// A link graph of `files` alone, to ask which of them a link target means.
fn graph_of_files(files: impl Iterator<Item = PathBuf>) -> Result<turbovault_graph::LinkGraph> {
    let mut graph = turbovault_graph::LinkGraph::new();
    for file in files {
        graph.add_file(&named_file(file))?;
    }
    Ok(graph)
}

/// Fold the move in `ends` onto `plan` as one rename, with no guard on the
/// destination: a rename by case replaces nothing, since the destination is
/// the source's own file, and any other caller adds the guard it needs.
fn rename_in_place(plan: ChangePlan, ends: &MoveEnds) -> ChangePlan {
    plan.with_change(Change::Rename {
        from: ends.from.clone(),
        to: ends.to.clone(),
    })
}

/// Fold the rename of a file that isn't a note onto `plan`: one rename, the
/// source held to the caller's hash or else to being there (it needn't be
/// text, so there is no content read to hold it to), and the destination to
/// the caller's guard.
fn rename_file(plan: ChangePlan, ends: &MoveEnds, request: &MoveRequest<'_>) -> ChangePlan {
    let plan = rename_in_place(plan, ends).with_precondition(
        ends.from.clone(),
        Precondition::for_in_place(request.expected_hash),
    );
    if ends.same_file {
        plan
    } else {
        apply_dest_precondition(plan, &ends.to, request.dest_expected_hash)
    }
}

/// Fold `remove(path)` plus its precondition into `plan` — the shared tail of
/// the bare-delete branches. A token pins the note to that version; with none,
/// the delete takes the in-place default every standalone delete takes, that
/// the note exists, so deleting a note that is not there is a not-found in a
/// batch as it is on its own.
fn remove_expecting(plan: ChangePlan, path: &str, expected_hash: Option<&str>) -> ChangePlan {
    plan.remove(path)
        .with_precondition(path, in_place_guard(expected_hash))
}

/// What a batch delete holds its note to: the version the caller read, else
/// that the note exists.
fn in_place_guard(expected_hash: Option<&str>) -> Precondition {
    Precondition::for_in_place(expected_hash)
}

/// Decode a batch move's `dest_expected_hash` sentinel-or-oid string
/// (`<oid> | "absent" | "exists" | "blind"`, turbovault-qae.6.4) into the
/// destination precondition on `to`. Omitted (`None`) defaults to `expect_absent`
/// — the clobber guard, preserving the pre-qae.6.4 behavior. A bare oid is
/// carried verbatim (the substrate that applies the plan parses it, §6.2).
fn apply_dest_precondition(
    plan: ChangePlan,
    to: &str,
    dest_expected_hash: Option<&str>,
) -> ChangePlan {
    // Decode via the ONE canonical sentinel parser. This used to re-implement the
    // `<oid> | "absent" | "exists" | "blind"` grammar inline, which meant two
    // independent readings of the same wire contract that could drift apart (a new
    // sentinel understood on one path and silently treated as an oid on the other).
    // Omitted => ExpectAbsent: the destination clobber guard is the default.
    match Precondition::from_wire(dest_expected_hash, Precondition::ExpectAbsent) {
        // Blind is the absence of a guard, so it adds no precondition entry.
        Precondition::Blind => plan,
        pc => plan.with_precondition(to, pc),
    }
}

/// The paths a run of plan changes mutates — the span-scoped counterpart of
/// [`ChangePlan::touched_paths`].
/// Re-raise the error of a best-effort direct apply that stopped partway,
/// saying what already landed, so a half-applied `operation` isn't reported
/// as a bare I/O error. When nothing landed the error is passed on as is.
fn stopped_partway(outcome: turbovault_vault::ApplyOutcome, operation: &str) -> Result<()> {
    let Some(error) = outcome.error else {
        return Ok(());
    };
    if outcome.changed.is_empty() {
        return Err(error);
    }
    let landed: Vec<String> = outcome
        .changed
        .iter()
        .map(|(path, present)| {
            if *present {
                format!("wrote {path}")
            } else {
                format!("removed {path}")
            }
        })
        .collect();
    Err(Error::other(format!(
        "{operation} stopped partway: {error}. Already applied: {}. Everything else is as it was.",
        landed.join(", ")
    )))
}

fn changed_paths(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .flat_map(Change::touched_paths)
        .map(String::from)
        .collect()
}

fn link_sensitive(op: &BatchOperation) -> bool {
    match op {
        BatchOperation::DeleteNote { on_backlinks, .. } => on_backlinks.as_deref() != Some("force"),
        BatchOperation::MoveNote {
            update_backlinks, ..
        } => update_backlinks.unwrap_or(true),
        _ => false,
    }
}

/// Why a batch couldn't be planned, and which operation it is about.
struct PlanFailure {
    index: usize,
    error: Error,
}

/// A batch as it ran: the report, and per operation every path its changes
/// touched (what [`BatchResult`]'s records list).
struct RanBatch {
    report: BatchReport,
}

impl RanBatch {
    /// A batch of `operations` before any of them has run.
    fn new(operations: &[BatchOperation]) -> Self {
        Self {
            report: BatchReport {
                commit: None,
                recovery_pending: false,
                success: false,
                executed: 0,
                total: operations.len(),
                failed_at: None,
                partial: false,
                changes: Vec::new(),
                errors: Vec::new(),
                records: operations
                    .iter()
                    .enumerate()
                    .map(|(index, operation)| OperationReport {
                        operation_index: index,
                        kind: operation.kind().to_string(),
                        operation: describe_op(operation),
                        path: operation.target().to_string(),
                        status: OperationStatus::NotApplied,
                        success: false,
                        hash: None,
                        links_updated: Vec::new(),
                        affected_files: Vec::new(),
                        error: None,
                    })
                    .collect(),
                transaction_id: uuid::Uuid::new_v4().to_string(),
                duration_ms: 0,
            },
        }
    }

    /// Record that the batch stopped on `error`, at operation `index` when
    /// it is known which. The error names the operation and its path, as
    /// well as whatever path the error itself names.
    fn fail(&mut self, operations: &[BatchOperation], index: Option<usize>, error: &Error) {
        let Some(index) = index else {
            self.report.errors.push(error.to_string());
            return;
        };
        let operation = &operations[index];
        let message = format!(
            "operation {index} ({} {}): {error}",
            operation.kind(),
            operation.target()
        );
        self.report.failed_at = Some(index);
        self.report.errors.push(message.clone());
        let record = &mut self.report.records[index];
        record.status = OperationStatus::Failed;
        record.error = Some(message);
    }

    fn finished(mut self, started: Instant) -> Self {
        // Records are the operations that ran, as in 4.1: the others show
        // in `executed`, `total` and `failed_at`.
        self.report
            .records
            .retain(|record| record.status != OperationStatus::NotApplied);
        self.report.changes = self
            .report
            .records
            .iter()
            .filter(|record| record.status == OperationStatus::Applied)
            .map(|record| record.operation.clone())
            .collect();
        self.report.duration_ms = started.elapsed().as_millis() as u64;
        self
    }
}

/// The note an operation's changes, `span`, leave it about, as the vault
/// stores it: where a move put it, the note a delete removed, the note any
/// other operation wrote. `None` when the operation changed nothing.
fn primary_path(operation: &BatchOperation, span: &[Change]) -> Option<String> {
    let path = match operation {
        // A delete removes its note last, after any link rewrites.
        BatchOperation::DeleteNote { .. } => span.iter().rev().find_map(|change| match change {
            Change::Remove { path } => Some(path),
            _ => None,
        }),
        // A move starts with the note at its new path: a rename, or a copy.
        BatchOperation::MoveNote { .. } => span.first().map(|change| match change {
            Change::Rename { to, .. } => to,
            Change::Upsert { path, .. } | Change::Remove { path } => path,
        }),
        _ => span.first().and_then(|change| match change {
            Change::Upsert { path, .. } | Change::Remove { path } => Some(path),
            Change::Rename { .. } => None,
        }),
    };
    path.cloned()
}

/// Whether `path` is the old path of the note a move, `operation` with the
/// changes `span`, copied to its new one and then removed.
fn removed_by_move(operation: &BatchOperation, span: &[Change], path: &str) -> bool {
    matches!(operation, BatchOperation::MoveNote { .. })
        && span
            .iter()
            .any(|change| matches!(change, Change::Remove { path: removed } if removed == path))
}

/// The operation a failure that landed nothing is about: the one whose
/// changes touch the path the error names. Where several paths fit, the
/// longest wins, so `notes/a.md` isn't taken for `a.md`. `None` when the
/// error names none of them.
fn operation_named_in(error: &Error, plan: &ChangePlan, spans: &[Range<usize>]) -> Option<usize> {
    let named = error.path().map(turbovault_core::path_to_slash);
    let text = error.to_string();
    let mut best: Option<(usize, usize)> = None;
    for (index, span) in spans.iter().enumerate() {
        for path in plan.changes[span.clone()]
            .iter()
            .flat_map(Change::touched_paths)
        {
            let hit = named.as_deref() == Some(path) || text.contains(path);
            if hit && best.is_none_or(|(length, _)| path.len() > length) {
                best = Some((path.len(), index));
            }
        }
    }
    best.map(|(_, index)| index)
}

/// Human-readable one-line summary of a batch op, for `BatchResult::changes`
/// (mirrors the git-path `describe_op` so the wire shape is backend-uniform).
fn describe_op(op: &BatchOperation) -> String {
    match op {
        BatchOperation::CreateNote { path, .. } => format!("created {}", path),
        BatchOperation::WriteNote { path, .. } => format!("wrote {}", path),
        BatchOperation::DeleteNote { path, .. } => format!("deleted {}", path),
        BatchOperation::MoveNote { from, to, .. } => format!("moved {} -> {}", from, to),
        BatchOperation::UpdateLinks { file, .. } => format!("updated links in {}", file),
        BatchOperation::EditNote { path, .. } => format!("edited {}", path),
        BatchOperation::UpdateFrontmatter { path, .. } => {
            format!("updated frontmatter in {}", path)
        }
        BatchOperation::ManageTags {
            path, operation, ..
        } => format!("{} tags in {}", operation, path),
        BatchOperation::CreateFromTemplate {
            template_id, path, ..
        } => format!("created {} from template {}", path, template_id),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_batch_tools_creation() {
        // Tests in integration tests file
    }
}
