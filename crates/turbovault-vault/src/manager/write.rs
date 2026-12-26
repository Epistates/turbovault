//! The write path: every change goes through `apply_through_substrate`,
//! where `allowed_operations` and the vault's own rules (`policy`) are
//! enforced, to the vault's write substrate.

use super::*;

impl VaultManager {
    /// Apply `plan` through the substrate, then run the one post-apply sync and
    /// notification every mutator shares (design R7).
    ///
    /// The plan's paths stay claimed across the apply and the sync so a
    /// concurrent freshness sweep cannot catch this write half-applied and
    /// republish it as somebody else's ([`WriteClaim`]).
    pub(super) async fn apply_through_substrate(
        &self,
        plan: &ChangePlan,
        moves: &[(String, String)],
    ) -> Result<ApplyOutcome> {
        ensure_plain_relative_paths(plan)?;
        self.check_allowed_operations(plan, moves)?;
        // A multi-file plan can arrive from batch, restore or a link rewrite.
        // Check the final bytes, including generated content, before any apply.
        let limit = self.config.max_file_size;
        let budget = plan_budget(limit);
        let mut total = 0u64;
        for change in &plan.changes {
            if let Change::Upsert { path, content } = change {
                let len = content.len() as u64;
                if len > limit {
                    return Err(Error::file_too_large(
                        self.vault_path.join(path),
                        len,
                        limit,
                    ));
                }
                total = total.saturating_add(len);
                if total > budget {
                    return Err(Error::validation_error(format!(
                        "Write plan exceeds {budget} bytes. Split it into smaller batches."
                    )));
                }
            }
        }
        // A file the plan replaces, removes or moves is read for its undo
        // data. That read is bounded by the plan budget rather than the
        // per-file limit, so an attachment over `max_file_size` can still be
        // moved, deleted or replaced by something smaller.
        for path in plan.touched_paths() {
            let resolved = self.vault_path.join(path);
            if let Ok(metadata) = tokio::fs::metadata(&resolved).await
                && metadata.len() > budget
            {
                return Err(Error::file_too_large(resolved, metadata.len(), budget));
            }
        }
        let held = self.plan_under_policy(plan)?;
        let plan = held.as_ref().unwrap_or(plan);
        let outcome = {
            let _claim = WriteClaim::new(&self.write_claims, plan.touched_paths());
            let outcome = self.substrate.apply(plan).await?;
            outcome.capture();
            self.sync_index(&outcome.changed).await;
            outcome
        };
        self.fire_change_listener(with_origin(outcome.changed.clone(), CommitOrigin::Local))
            .await;
        Ok(outcome)
    }

    /// Refuse a plan the vault's `allowed_operations` doesn't allow, before
    /// any of it lands. Every mutation passes through here.
    ///
    /// An upsert needs `write`, a remove `delete` and a rename `move`. A move
    /// can also be built as a copy plus a remove, which is how a link-aware
    /// move is: a remove whose bytes the plan writes under another path is
    /// one, and both halves need `move` rather than `write` and `delete`. The
    /// bytes are matched through the precondition every such move carries
    /// for its source. A move that rewrites the note's own links writes
    /// other bytes than it removes, so the caller names it in `moves`
    /// ([`Self::apply_changes_with_moves`]).
    pub(super) fn check_allowed_operations(
        &self,
        plan: &ChangePlan,
        moves: &[(String, String)],
    ) -> Result<()> {
        let vault = self.config.default_vault()?;
        if vault.allowed_operations.is_none() || vault.permits("all") {
            return Ok(());
        }

        // A named move counts only if the plan holds both of its halves.
        let changes_path = |wanted: &str, removes: bool| {
            plan.changes.iter().any(|change| match change {
                Change::Upsert { path, .. } => !removes && path == wanted,
                Change::Remove { path } => removes && path == wanted,
                Change::Rename { .. } => false,
            })
        };
        let moves: Vec<&(String, String)> = moves
            .iter()
            .filter(|(from, to)| changes_path(from, true) && changes_path(to, false))
            .collect();

        // The bytes each removed path is held to, and the bytes each upsert
        // Match each Remove with at most one Upsert carrying the same content
        // token (1-to-1 pairing), so a `move`-only policy cannot permit pure
        // deletes or arbitrary multi-overwrites.
        let removed_token = |path: &str| {
            plan.preconditions
                .iter()
                .find_map(|(guarded, precondition)| match precondition {
                    Precondition::ExpectBlob(token) if guarded == path => Some(token.as_str()),
                    _ => None,
                })
        };
        let mut remove_counts: HashMap<&str, usize> = HashMap::new();
        for change in &plan.changes {
            if let Change::Remove { path } = change
                && let Some(token) = removed_token(path)
            {
                *remove_counts.entry(token).or_insert(0) += 1;
            }
        }
        let mut upsert_counts: HashMap<String, usize> = HashMap::new();
        if !remove_counts.is_empty() {
            for change in &plan.changes {
                if let Change::Upsert { content, .. } = change {
                    *upsert_counts.entry(self.hash_bytes(content)?).or_insert(0) += 1;
                }
            }
        }
        let mut paired_budget: HashMap<String, usize> = HashMap::new();
        for (token, r_count) in &remove_counts {
            let u_count = upsert_counts.get(*token).copied().unwrap_or(0);
            let pairs = (*r_count).min(u_count);
            if pairs > 0 {
                paired_budget.insert((*token).to_string(), pairs);
            }
        }
        let mut paired_removes = paired_budget.clone();
        let mut paired_upserts = paired_budget;

        let mut needed = std::collections::BTreeSet::new();
        for change in &plan.changes {
            needed.insert(match change {
                Change::Upsert { path, .. } if moves.iter().any(|(_, to)| to == path) => "move",
                Change::Remove { path } if moves.iter().any(|(from, _)| from == path) => "move",
                Change::Upsert { content, .. } => {
                    let token = self.hash_bytes(content)?;
                    if let Some(left) = paired_upserts.get_mut(&token)
                        && *left > 0
                    {
                        *left -= 1;
                        "move"
                    } else {
                        "write"
                    }
                }
                Change::Remove { path } => {
                    if let Some(token) = removed_token(path)
                        && let Some(left) = paired_removes.get_mut(token)
                        && *left > 0
                    {
                        *left -= 1;
                        "move"
                    } else {
                        "delete"
                    }
                }
                Change::Rename { .. } => "move",
            });
        }

        let refused: Vec<&str> = needed
            .into_iter()
            .filter(|operation| !vault.permits(operation))
            .collect();
        if refused.is_empty() {
            return Ok(());
        }
        let mut allowed: Vec<&str> = vault
            .allowed_operations
            .iter()
            .flatten()
            .map(String::as_str)
            .collect();
        allowed.sort_unstable();
        Err(Error::operation_not_allowed(format!(
            "vault '{}' does not allow {} (allowed_operations: {})",
            vault.name,
            refused.join(" or "),
            allowed.join(", ")
        )))
    }

    /// Read file from cache or disk
    ///
    /// Cache entries are validated against the file's modification time on disk.
    /// If the file was modified externally (git sync, direct writes, other processes),
    /// the stale cache entry is bypassed and fresh content is read from disk.
    ///
    /// NOTE: Always reads raw file content from disk (including frontmatter).
    /// The file cache stores parsed VaultFile with frontmatter stripped from content,
    /// so it cannot be used here — callers expect the complete raw file.
    #[instrument(skip_all, name = "vault_read_file")]
    pub async fn read_file(&self, path: &Path) -> Result<String> {
        let vault_path = self.resolve_path(path)?;
        self.ensure_size_within_limit(&vault_path).await?;

        // Always read from disk to return raw content including frontmatter.
        // The VaultFile cache stores parsed content with frontmatter stripped,
        // which would silently lose frontmatter for callers.
        // A folder or a file that isn't text is a request for something
        // that isn't a note, so it's bad input, said plainly, rather than an
        // I/O failure inside the server.
        let relative = self.relative_path(&vault_path);
        if tokio::fs::metadata(&vault_path)
            .await
            .is_ok_and(|metadata| metadata.is_dir())
        {
            return Err(Error::validation_error(format!(
                "'{relative}' is a folder, not a note. Give the path of a file inside it"
            )));
        }
        let bytes = read_bounded(&self.files, &vault_path, self.config.max_file_size)
            .await
            .map_err(|e| Error::io_at(&relative, e))?;
        String::from_utf8(bytes).map_err(|_| {
            Error::validation_error(format!(
                "'{relative}' isn't UTF-8 text, so it can't be read as a note"
            ))
        })
    }

    /// The version token this vault's active substrate would compute for
    /// `bytes` if they were a path's current content (design §6.3's
    /// `WriteSubstrate::hash_bytes`). For a caller that already has content
    /// in hand and wants to build its own `Precondition::ExpectBlob` (e.g. a
    /// batch fold hashing a backlink source it just read) — asking the
    /// manager rather than hardcoding one backend's hash convention keeps
    /// the token valid for whichever substrate this vault is configured for.
    pub fn hash_bytes(&self, bytes: &[u8]) -> Result<String> {
        self.substrate.hash_bytes(bytes)
    }

    /// Whether this vault writes through Git (`write_backend: git`), where
    /// every write is a commit and the history is the undo log.
    pub fn is_git_backed(&self) -> bool {
        matches!(self.substrate, WriteSubstrate::Git(_))
    }

    /// Refuse to read a file larger than `max_file_size`.
    ///
    /// The limit is a documented safety property, but it used to be applied
    /// only while scanning directories — so a file the scan skipped could still
    /// be pulled into memory in full by an explicit read. A missing file is not
    /// this check's business; the read itself reports that.
    pub(super) async fn ensure_size_within_limit(&self, resolved: &Path) -> Result<()> {
        let Ok(metadata) = tokio::fs::metadata(resolved).await else {
            return Ok(());
        };
        let size = metadata.len();
        if size > self.config.max_file_size {
            return Err(Error::file_too_large(
                resolved,
                size,
                self.config.max_file_size,
            ));
        }
        Ok(())
    }

    /// Write file to disk atomically, guarded by an explicit [`Precondition`].
    ///
    /// write-substrate-layering M3b: the old hash-option-plus-implicit-
    /// message signature is gone — callers now build the [`Precondition`]
    /// themselves (`Precondition::for_replace` for the historical "no hash =
    /// blind overwrite-or-create" default) and supply the plan's `message`.
    /// This method builds the one-change [`ChangePlan`]
    /// and delegates to `self.substrate`; the fs-write + precondition +
    /// audit work itself lives in `DirectSubstrate::apply`. This method only
    /// does path resolution and the post-apply link-graph/cache sync (R7).
    #[instrument(skip_all, name = "vault_write_file")]
    pub async fn write_file(
        &self,
        path: &Path,
        content: &str,
        precondition: Precondition,
        message: &str,
    ) -> Result<()> {
        let vault_path = self.resolve_path(path)?;
        let rel_path = self.relative_path(&vault_path);
        let size = content.len() as u64;
        if size > self.config.max_file_size {
            return Err(Error::file_too_large(
                &vault_path,
                size,
                self.config.max_file_size,
            ));
        }

        let plan = ChangePlan::new(message)
            .upsert(rel_path.clone(), content.as_bytes())
            .with_precondition(rel_path, precondition);

        self.apply_one(&plan).await
    }

    /// The single-op mutators' shared tail: apply through the substrate, then
    /// re-raise a best-effort apply's error so they keep their all-or-nothing
    /// `Result` contract. Their plans hold ONE change, so "what landed" is
    /// all-or-nothing anyway — the re-raise is what stops a failed single
    /// write from being reported as a success now that
    /// `DirectSubstrate::apply` returns `Ok` for a stopped apply loop.
    ///
    /// Claiming the paths, indexing, and firing the change-listener all live
    /// in [`Self::apply_through_substrate`], which every mutation shares.
    pub(super) async fn apply_one(&self, plan: &ChangePlan) -> Result<()> {
        let outcome = self.apply_through_substrate(plan, &[]).await?;
        outcome.into_result().map(|_| ())
    }

    /// Apply an arbitrary multi-change [`ChangePlan`] — the R3 multi-change
    /// entry point the four single-op mutators above are thin builders over.
    /// Every path the plan names, preconditions included, is resolved through
    /// the same traversal guard (`resolve_path`) the single-op mutators run
    /// before ever building a plan, and the plan is applied with each path in
    /// its resolved form, so this entry point can't become a chokepoint
    /// bypass for callers (batch, rollback, …) that build their own plans.
    /// Delegates to the substrate and runs the same post-apply link-
    /// graph/cache sync (R7) as the single-op mutators.
    ///
    /// A best-effort direct apply that stopped mid-plan (M5 S2) comes back as
    /// `Ok(outcome)` with `atomic: false`, `failed_at: Some(i)` and
    /// `error: Some(_)` — the sync above still runs over the prefix that
    /// landed, so a partially-applied plan is never invisible to the link
    /// graph, file cache and search index. Callers that want all-or-nothing
    /// `Result` semantics re-raise with [`ApplyOutcome::into_result`]; the
    /// batch reports the partial per-operation instead. A whole-plan abort
    /// (a stale precondition, or any git failure) is still a hard `Err` with
    /// nothing written.
    pub async fn apply_changes(&self, plan: &ChangePlan) -> Result<ApplyOutcome> {
        self.apply_changes_with_moves(plan, &[]).await
    }

    /// [`Self::apply_changes`] for a plan that moves notes by writing each
    /// at its new path and removing it from its old one. A move that
    /// rewrites the note's own links has to be written that way, since the
    /// bytes change on the way. `moves` names each such pair as
    /// `(from, to)`, and where the plan holds both halves of one, they need
    /// the `move` operation, as a rename does, rather than `write` and
    /// `delete`. It changes nothing else about how the plan is applied.
    #[instrument(skip_all, name = "vault_apply_changes")]
    pub async fn apply_changes_with_moves(
        &self,
        plan: &ChangePlan,
        moves: &[(String, String)],
    ) -> Result<ApplyOutcome> {
        let resolve = |path: &String| -> Result<String> {
            Ok(self.relative_path(&self.resolve_path(Path::new(path))?))
        };
        let mut resolved_moves = Vec::with_capacity(moves.len());
        for (from, to) in moves {
            resolved_moves.push((resolve(from)?, resolve(to)?));
        }
        match self.resolved_plan(plan)? {
            Some(resolved) => {
                self.apply_through_substrate(&resolved, &resolved_moves)
                    .await
            }
            None => self.apply_through_substrate(plan, &resolved_moves).await,
        }
    }

    /// `plan` with every path as `resolve_path` resolved it, or `None` when
    /// every path already is.
    ///
    /// Checking a path is not enough: the substrates write it joined to the
    /// root as written. `resolve_path` reads `..` lexically, but the OS reads
    /// it after following any symlink before it, so `linked/../x.md`, with
    /// `linked` a symlink to a folder outside the vault, passes the check as
    /// `x.md` and lands next to that folder. Writing the resolved path means
    /// the path that was checked is the one written.
    fn resolved_plan(&self, plan: &ChangePlan) -> Result<Option<ChangePlan>> {
        let resolve = |path: &str| -> Result<String> {
            Ok(self.relative_path(&self.resolve_path(Path::new(path))?))
        };

        let mut unresolved = false;
        for change in &plan.changes {
            unresolved |= match change {
                Change::Upsert { path, .. } | Change::Remove { path } => resolve(path)? != *path,
                Change::Rename { from, to } => {
                    let source = self.resolve_path(Path::new(from.as_str()))?;
                    self.relative_path(&source) != *from || self.rename_target(&source, to)? != *to
                }
            };
        }
        for (path, _) in &plan.preconditions {
            unresolved |= resolve(path)? != *path;
        }
        if !unresolved {
            return Ok(None);
        }

        let mut resolved = plan.clone();
        for change in &mut resolved.changes {
            match change {
                Change::Upsert { path, .. } | Change::Remove { path } => *path = resolve(path)?,
                Change::Rename { from, to } => {
                    let source = self.resolve_path(Path::new(from.as_str()))?;
                    *to = self.rename_target(&source, to)?;
                    *from = self.relative_path(&source);
                }
            }
        }
        for (path, _) in &mut resolved.preconditions {
            *path = resolve(path)?;
        }
        Ok(Some(resolved))
    }

    /// The destination of a rename from `source`, vault-relative, keeping
    /// the new spelling of a rename by case ([`Self::resolve_move_target`]).
    fn rename_target(&self, source: &Path, to: &str) -> Result<String> {
        let target = self.resolve_move_target(source, Path::new(to))?;
        Ok(self.relative_path(&target.path))
    }

    /// Edit file using SEARCH/REPLACE blocks (LLM-optimized)
    ///
    /// This method applies edits using the aider-inspired format that reduces
    /// LLM laziness by 3X. SEARCH text has to be in the note, give or take
    /// whitespace and indentation. Text that is only similar is never edited:
    /// the edit fails and the error shows the closest passage.
    ///
    /// # Arguments
    /// * `path` - Relative path to file in vault
    /// * `edits` - String containing SEARCH/REPLACE blocks
    /// * `precondition` - Guard checked against the pre-image the edit was
    ///   calculated from; only [`Precondition::ExpectBlob`] is meaningfully
    ///   checked here (a stale-hash rejection) — the M1 `for_in_place`
    ///   translation never produces the other variants for this call site
    /// * `dry_run` - If true, preview changes without applying
    /// * `message` - Commit/audit message for the write this edit produces
    ///
    /// # Returns
    /// EditResult with the old and new hash, the applied blocks count and a
    /// unified diff of the change, on a dry run and on a real edit alike
    #[instrument(skip_all, name = "vault_edit_file")]
    pub async fn edit_file(
        &self,
        path: &Path,
        edits: &str,
        precondition: Precondition,
        dry_run: bool,
        message: &str,
    ) -> Result<crate::edit::EditResult> {
        use crate::edit::EditEngine;

        let vault_path = self.resolve_path(path)?;

        // Read current content. No lock is held from here to the write: the
        // write is held to this exact pre-image (below), so an edit landing
        // in between is refused rather than overwritten, and matching the
        // blocks doesn't stall every other reader and writer of the cache.
        let current_content = self.read_file(path).await?;

        // Preserve the exact pre-image that the edit was calculated from. The
        // write below revalidates this hash.
        // Mint the token via the active SUBSTRATE's convention (git blob-oid on
        // git, NFC-sha256 on direct) — the same token `edit`'s `expected`
        // precondition carries and the token the substrate re-checks at apply
        // time; using a hardcoded sha256 here would hand the git substrate an
        // unparseable ExpectBlob (write-substrate-layering M4d).
        let validated_hash = self.hash_bytes(current_content.as_bytes())?;

        if matches!(precondition, Precondition::ExpectAbsent) {
            return Err(Error::ConcurrencyError {
                reason: format!(
                    "Expected {} to be absent, but the file already exists.",
                    path.display()
                ),
            });
        }
        if let Precondition::ExpectBlob(expected) = &precondition
            && &validated_hash != expected
        {
            return Err(Error::ConcurrencyError {
                reason: format!(
                    "File modified since read. Expected hash: {}, actual: {}. Re-read the file and try again.",
                    expected, validated_hash
                ),
            });
        }

        // Parse and apply edits. Matching, and looking for the closest
        // passage when a block misses, is CPU work bounded per block but not
        // in the number of blocks, so it runs on the blocking pool.
        let edits = edits.to_string();
        let (mut edit_result, new_content) = tokio::task::spawn_blocking(move || {
            let engine = EditEngine::new();
            let blocks = engine.parse_blocks(&edits)?;
            engine.apply_edits(&current_content, &blocks, dry_run)
        })
        .await
        .map_err(|e| Error::other(format!("edit task failed: {e}")))??;

        // Report substrate-native version tokens (git blob-oid on git, NFC-
        // sha256 on direct) so the caller can round-trip `new_hash` as a
        // subsequent `expected_hash` on either backend — `apply_edits` computes
        // sha256 unconditionally, which is wrong for git (matches the pre-M4d
        // GitFileTools blob-oid contract).
        edit_result.old_hash = validated_hash.clone();
        edit_result.new_hash = self.hash_bytes(new_content.as_bytes())?;

        if new_content.len() as u64 > self.config.max_file_size {
            return Err(Error::file_too_large(
                &vault_path,
                new_content.len() as u64,
                self.config.max_file_size,
            ));
        }
        // If dry run, return preview without writing
        if dry_run {
            return Ok(edit_result);
        }

        // Re-check at write time so an intervening in-process or external
        // change is rejected instead of silently overwritten.
        self.write_file(
            &vault_path,
            &new_content,
            Precondition::ExpectBlob(validated_hash),
            message,
        )
        .await?;

        Ok(edit_result)
    }

    /// Refuse with [`Error::FileNotFound`] when `path` is not in the vault.
    ///
    /// The missing-target rule (`docs/write-safety-suite/README.md`): an op that
    /// acts on an existing note answers not-found when the note is missing,
    /// before any precondition is consulted and whichever one the caller
    /// attached, `Blind` included. Left to a substrate's precondition gate, a
    /// guard would report the same absence as a changed-underneath refusal, or
    /// `Blind` would not look at all. A note that vanishes after this check is
    /// still caught by the gate.
    pub async fn ensure_exists(&self, path: &Path) -> Result<()> {
        let vault_path = self.resolve_path(path)?;
        tokio::fs::symlink_metadata(&vault_path)
            .await
            .map(|_| ())
            .map_err(|e| Error::io_at(self.relative_path(&vault_path), e))
    }

    /// Delete file from vault with audit trail, graph cleanup, and an
    /// explicit [`Precondition`] guard.
    ///
    /// write-substrate-layering M3b: the old hash-option signature is gone —
    /// callers translate via [`Precondition::for_in_place`] themselves (a
    /// bare delete with no hash
    /// requires the path to exist, matching the pre-M3a "attempt the remove
    /// and let it fail" behavior — both now surface as a loud error rather
    /// than an `Io` error specifically, an accepted refinement — see
    /// `DirectSubstrate::check_precondition`).
    #[instrument(skip_all, name = "vault_delete_file")]
    pub async fn delete_file(
        &self,
        path: &Path,
        precondition: Precondition,
        message: &str,
    ) -> Result<()> {
        let vault_path = self.resolve_path(path)?;
        let rel_path = self.relative_path(&vault_path);

        // A delete of a note that isn't there is not found, `Blind` included.
        self.ensure_exists(path).await?;

        let plan = ChangePlan::new(message)
            .remove(rel_path.clone())
            .with_precondition(rel_path, precondition);

        self.apply_one(&plan).await
    }

    /// Move file within vault with audit trail, graph update, and dual
    /// [`Precondition`] guards (design §6.3: one for the source, one for the
    /// destination).
    ///
    /// write-substrate-layering M3b: the old hash-option signature is gone —
    /// callers translate `from`'s guard via
    /// [`Precondition::for_in_place`] themselves; a caller preserving the
    /// pre-M3a behavior of clobbering an existing destination passes
    /// `dest_precondition = Precondition::Blind` (a real destination guard is
    /// `ChangePlan::rename`'s semantic-builder territory, not used here).
    #[instrument(skip_all, name = "vault_move_file")]
    pub async fn move_file(
        &self,
        from: &Path,
        to: &Path,
        src_precondition: Precondition,
        dest_precondition: Precondition,
        message: &str,
    ) -> Result<()> {
        let from_path = self.resolve_path(from)?;
        let rel_from = self.relative_path(&from_path);

        // A move has nothing to do without its source.
        self.ensure_exists(from).await?;

        let target = self.resolve_move_target(&from_path, to)?;
        let rel_to = self.relative_path(&target.path);

        let mut plan = ChangePlan::new(message)
            .with_change(Change::Rename {
                from: rel_from.clone(),
                to: rel_to.clone(),
            })
            .with_precondition(rel_from, src_precondition);
        // A rename by case lands on the source's own file, so there is
        // nothing else at the destination for a guard to protect.
        if !target.same_file {
            plan = plan.with_precondition(rel_to, dest_precondition);
        }

        self.apply_one(&plan).await
    }

    /// Copy a file within the vault, guarded by `dest_precondition` on the
    /// destination ([`Precondition::ExpectAbsent`] is the no-clobber guard).
    ///
    /// The copy is an ordinary one-change plan through the substrate, so it
    /// gets what every other write gets: the precondition, an audit entry on
    /// Direct, a commit on Git, and the destination indexed. The source is read
    /// as bytes, so an attachment copies as well as a note, and is held to the
    /// same `max_file_size` as any read.
    #[instrument(skip_all, name = "vault_copy_file")]
    pub async fn copy_file(
        &self,
        from: &Path,
        to: &Path,
        dest_precondition: Precondition,
        message: &str,
    ) -> Result<()> {
        let from_path = self.resolve_path(from)?;
        let to_path = self.resolve_path(to)?;
        self.ensure_size_within_limit(&from_path).await?;
        let content = read_bounded(&self.files, &from_path, self.config.max_file_size)
            .await
            .map_err(|e| Error::io_at(self.relative_path(&from_path), e))?;
        let rel_to = self.relative_path(&to_path);

        let plan = ChangePlan::new(message)
            .upsert(rel_to.clone(), content)
            .with_precondition(rel_to, dest_precondition);

        self.apply_one(&plan).await
    }
}

/// Refuse a plan naming any path but a plain vault-relative one: no root, no
/// drive, no `.` or `..`. The substrates join each path to the vault root, so
/// only a plain one is sure to land where it was checked. Every mutator
/// resolves its paths before building a plan; this is the backstop for one
/// that doesn't.
fn ensure_plain_relative_paths(plan: &ChangePlan) -> Result<()> {
    let touched = plan.touched_paths();
    let named = touched
        .iter()
        .chain(plan.preconditions.iter().map(|(path, _)| path));
    for path in named {
        let plain = !path.is_empty()
            && Path::new(path)
                .components()
                .all(|component| matches!(component, std::path::Component::Normal(_)));
        if !plain {
            return Err(Error::invalid_path(format!(
                "{path} is not a plain vault-relative path"
            )));
        }
    }
    Ok(())
}

/// The most bytes one plan may write, and the most a change may read back for
/// undo data: 128 MiB, or the per-file limit when that is larger.
pub(super) fn plan_budget(max_file_size: u64) -> u64 {
    max_file_size.max(128 * 1024 * 1024)
}
