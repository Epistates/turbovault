//! FileProvider MCP capabilities.

use std::ops::Deref;

use super::super::*;

#[derive(Clone)]
pub(super) struct FileProvider(CoreToolHandler);

impl FileProvider {
    pub(super) fn new(core: CoreToolHandler) -> Self {
        Self(core)
    }
}

impl Deref for FileProvider {
    type Target = CoreToolHandler;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Response payload for a partial `read_note`.
///
/// [`SliceResult`] is flattened in, so its `skip_serializing_if` attributes
/// still apply: a line slice carries `returned_lines` and no section fields, a
/// section slice the reverse. Note the absence of `hash` — see `read_note`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct PartialReadPayload {
    path: String,
    uri: String,
    #[serde(flatten)]
    slice: SliceResult,
}

/// Response payload for a whole `read_note`, with the `hash` a later write
/// passes back as `expected_hash`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct WholeReadPayload {
    path: String,
    content: String,
    hash: String,
    uri: String,
}

/// What `read_note` returns: the whole note, or the part asked for.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
enum ReadNotePayload {
    Whole(WholeReadPayload),
    Part(PartialReadPayload),
}

/// Response payload for `write_note`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct WrittenPayload {
    path: String,
    /// Always `written`.
    status: &'static str,
    bytes: usize,
    mode: String,
    /// The note's `hash` now, as read_note would report it. The next change
    /// to the note can pass it as `expected_hash` without another read.
    hash: String,
}

/// Response payload for `edit_note`.
///
/// [`turbovault_vault::EditResult`] is flattened in. `hash` is added here
/// rather than there because that struct is public and callers build it.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct EditedPayload {
    #[serde(flatten)]
    edit: turbovault_vault::EditResult,
    /// The note's `hash` now, as read_note would report it: `new_hash` after
    /// an edit, and still `old_hash` after a dry run, which writes nothing.
    hash: String,
}

/// Response payload for `delete_note`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct DeletedPayload {
    path: String,
    /// Always `deleted`.
    status: &'static str,
    /// Notes whose links to it were struck through.
    link_sources_updated: Vec<String>,
}

/// Response payload for `move_note` and `move_file`.
#[derive(serde::Serialize, schemars::JsonSchema)]
pub(super) struct MovedPayload {
    pub(super) from: String,
    pub(super) to: String,
    /// Always `moved`.
    pub(super) status: &'static str,
    /// Notes and canvases whose links were rewritten to follow it. Absent
    /// when the move was asked to leave links alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) link_sources_updated: Option<Vec<String>>,
}

#[turbomcp::server(name = "obsidian-vault", version = env!("CARGO_PKG_VERSION"))]
impl FileProvider {
    // ==================== File Operations ====================

    /// Read the contents of a note, optionally only part of it
    #[tool(
        description = "Read a note's markdown, whole or in part. A whole read also returns its `hash`, which write_note, edit_note and the other write tools take as expected_hash so a change made since is not overwritten. Those tools return the note's new `hash` in turn, so a note doesn't have to be read again between changes. Use at most one selector (head_lines, tail_lines, or the section ones); a partial read returns no hash.",
        title = "Read Note",
        tags = ["read"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<ReadNotePayload>,
    )]
    async fn read_note(
        &self,
        #[description(
            "Vault-relative path of the note, including the extension, such as `projects/Plan.md`."
        )]
        path: String,
        #[description("Return only the first this many lines.")] head_lines: Option<usize>,
        #[description("Return only the last this many lines.")] tail_lines: Option<usize>,
        #[description(
            "Return sections that start at headings of this level, 1 to 6. Combine with heading_equals or last_sections to narrow them."
        )]
        heading_level: Option<u8>,
        #[description(
            "Return the section under the heading with exactly this text, without its `#` markers, such as `Next steps`. Case-sensitive."
        )]
        heading_equals: Option<String>,
        #[description(
            "Return only the last this many of the selected sections, such as the latest entries of a log."
        )]
        last_sections: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = FileTools::new(manager);
        let content = tools.read_file(&path).await.map_err(to_mcp_error)?;
        let uri = obsidian_uri(&vault_name, &path);

        // `SliceSpec::first_sections` stays available to library callers; it is
        // simply not exposed as a tool parameter. `heading_equals` already
        // reaches a named section anywhere in the file, and omitting the count
        // returns every match, so the only phrasing lost is "the first N
        // sections".
        let spec = SliceSpec {
            head_lines,
            tail_lines,
            heading_level,
            heading_equals,
            last_sections,
            ..Default::default()
        };
        // Contradictory selectors are the caller's mistake, not a server fault.
        let slice =
            slice_content(&content, &spec).map_err(|e| McpError::invalid_params(e.to_string()))?;

        // A partial read deliberately returns no `hash`. That token asserts the
        // caller has seen this file's current state, which is false when only
        // part of it was returned: handing it to `write_note` would let a
        // whole-file overwrite satisfy its precondition and silently destroy
        // the unread remainder. `edit_note` needs no token, and a caller that
        // really wants to replace the file can re-read it in full.
        if let Some(slice) = slice {
            let sections_returned = slice.sections.len();
            let mut response = StandardResponse::new(
                &vault_name,
                "read_note",
                ReadNotePayload::Part(PartialReadPayload {
                    path: path.clone(),
                    uri,
                    slice,
                }),
            );
            if sections_returned > 0 {
                response = response.with_count(sections_returned);
            }
            return response
                .with_next_steps(&["edit_note", "get_links"])
                .to_json();
        }

        let hash = self.hash_for_active_backend(&content).await?;
        StandardResponse::new(
            &vault_name,
            "read_note",
            ReadNotePayload::Whole(WholeReadPayload {
                path,
                content,
                hash,
                uri,
            }),
        )
        .with_read_next_steps()
        .to_json()
    }

    /// Write or update a note with optional mode (overwrite, append, prepend)
    #[tool(
        description = "Create a note, replace one, or add text to its start or end. Replacing an existing note needs its expected_hash from read_note, so a change made since isn't lost; creating needs none. A blind replace (expected_hash `blind`) of an existing note asks the user to confirm when the client supports it. The result carries the note's new `hash` for your next change to it. For small changes inside a note, edit_note is safer. On a Git-backed vault the write is one commit.",
        title = "Write Note",
        tags = ["write"],
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        output_schema = StandardResponse<WrittenPayload>,
    )]
    async fn write_note(
        &self,
        #[description(
            "Vault-relative path of the note, including the extension, such as `projects/Plan.md`. A path with no extension is refused. Missing folders are created."
        )]
        path: String,
        #[description("The markdown to write, frontmatter included if the note has any.")]
        content: String,
        #[description(
            "`overwrite` (default) writes the whole note; `append` and `prepend` add the content at the end or start of an existing note."
        )]
        mode: Option<String>,
        #[description(
            "The note's `hash` from your last read_note of it or write to it. Required to overwrite an existing note, and the write is refused if the note changed since. `blind` overwrites without checking; `absent` insists the note doesn't exist yet. Omit it to append or prepend to whatever is there now."
        )]
        expected_hash: Option<String>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the path."
        )]
        commit_message: Option<String>,
        ctx: &RequestContext,
    ) -> McpResult<serde_json::Value> {
        let write_mode = WriteMode::from_str_opt(mode.as_deref()).map_err(to_mcp_error)?;
        // A file with no extension isn't a note: nothing indexes it, and no
        // note tool can read it back. Another extension is the caller's
        // explicit choice and is written as asked.
        if std::path::Path::new(&path).extension().is_none() {
            return Err(to_mcp_error(turbovault_core::Error::invalid_path(format!(
                "'{path}' has no extension, so it would not be a note. Add `.md`, as in '{path}.md'."
            ))));
        }
        let prepared = self
            .prepare_complete_note_write(&path, commit_message, "write_note")
            .await?;
        let vault_name = prepared.vault_name;
        let manager = prepared.manager;
        let message = prepared.message;
        let files = FileTools::new(manager.clone());
        // Captured before the write so the change feed can report a creation
        // versus a modification. `prepared.manager` has already moved.
        let existed = CoreToolHandler::path_exists(&manager, &path).await;

        // Sentinel-or-oid `expected_hash` (qae.6.4), replacing the retired
        // `force`. The default when the param is omitted is mode-dependent: a full
        // Overwrite creates-by-default (`ExpectAbsent`, the turbovault-947
        // no-clobber backstop on both substrates); append/prepend are in-place
        // (`ExpectExists`). `expected_hash="blind"` is the explicit blind overwrite.
        let default = match write_mode {
            WriteMode::Overwrite => turbovault_core::Precondition::ExpectAbsent,
            _ => turbovault_core::Precondition::ExpectExists,
        };
        let precondition =
            turbovault_core::Precondition::from_wire(expected_hash.as_deref(), default);

        // Friendly pre-check for the create-by-default no-clobber case. A
        // create-on-present is the unified "changed underneath us" refusal
        // (`ConcurrencyError`), same kind as the substrate's `ExpectAbsent`
        // backstop — surfaced here with an actionable message. The path is
        // resolved first, so the answer is never about a file outside the
        // vault or under a protected folder.
        if precondition == turbovault_core::Precondition::ExpectAbsent
            && write_mode == WriteMode::Overwrite
            && tokio::fs::try_exists(
                manager
                    .resolve_path(std::path::Path::new(&path))
                    .map_err(to_mcp_error)?,
            )
            .await
            .unwrap_or(false)
        {
            return Err(to_mcp_error(turbovault_core::Error::concurrency_error(
                format!(
                    "'{path}' exists — pass expected_hash to overwrite, or expected_hash=\"blind\" for a blind overwrite."
                ),
            )));
        }
        // A blind replace discards whatever the note holds, unseen: the
        // user is asked, as before a delete.
        if precondition == turbovault_core::Precondition::Blind
            && write_mode == WriteMode::Overwrite
            && manager
                .resolve_path(std::path::Path::new(&path))
                .is_ok_and(|resolved| resolved.is_file())
        {
            self.confirm_destructive(
                ctx,
                format!(
                    "Replace everything in the note `{path}` in the vault `{vault_name}`? What it holds now will be lost."
                ),
            )
            .await?;
        }
        let written = files
            .write_note(&path, &content, write_mode, precondition, &message)
            .await
            .map_err(to_mcp_error)?;

        self.after_write_one(
            &vault_name,
            VaultChange::written(&path, existed),
            WriteAttribution::host("write_note"),
        )
        .await;
        StandardResponse::new(
            vault_name,
            "write_note",
            WrittenPayload {
                path,
                status: "written",
                bytes: content.len(),
                mode: mode.unwrap_or_else(|| "overwrite".to_string()),
                hash: written.hash,
            },
        )
        .with_write_next_steps()
        .to_json()
    }

    /// Edit note using SEARCH/REPLACE blocks
    #[tool(
        description = "Change parts of a note with SEARCH/REPLACE blocks, leaving the rest as it is. Safer than write_note for small changes, since only the matched text changes. Each SEARCH text must be in the note exactly once, copied as it stands: differences in whitespace and indentation are accepted and reported as warnings, any other difference fails the edit. Text that is only similar is never edited; the error shows the closest passage, its line and how similar it is, so you can retry with the exact text. An empty SEARCH is refused: to add text, use write_note with mode `append` or `prepend`. The result's `diff_preview` is a unified diff of what changed, and its `hash` is the note's new hash for your next change to it.",
        title = "Edit Note",
        tags = ["write"],
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        output_schema = StandardResponse<EditedPayload>,
    )]
    async fn edit_note(
        &self,
        #[description(
            "Vault-relative path of the note, including the extension, such as `projects/Plan.md`."
        )]
        path: String,
        #[description(
            "One or more blocks of the form `<<<<<<< SEARCH`, the exact text to find, `=======`, the text to put instead, `>>>>>>> REPLACE`, each marker on its own line. Copy the SEARCH text from the note as it is now, with enough lines that it matches one place. To insert text, put the line it should follow in SEARCH, and that line followed by the new text in REPLACE. To edit text containing a `=======` line, make all three markers 8 or more characters long."
        )]
        edits: String,
        #[description(
            "The note's `hash` from your last read_note of it or write to it; the edit is refused if the note changed since. Omit to edit whatever is there now."
        )]
        expected_hash: Option<String>,
        #[description(
            "Report what the edit would change, as a unified diff in `diff_preview`, without writing it. Default false."
        )]
        dry_run: Option<bool>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message, except on a dry run; otherwise derived from the path."
        )]
        commit_message: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let (vault_name, manager) = self.get_vault_pair().await?;
        let dry_run = dry_run.unwrap_or(false);
        // A dry run commits nothing, so a vault that requires a commit
        // message doesn't require one for it.
        let message = if dry_run {
            format!("edit_note {path}")
        } else {
            self.resolve_commit_message(commit_message, || format!("edit_note {path}"))
                .await?
        };
        let result = FileTools::new(manager)
            .edit_file(
                &path,
                &edits,
                turbovault_core::Precondition::for_in_place(expected_hash.as_deref()),
                dry_run,
                &message,
            )
            .await
            .map_err(to_mcp_error)?;

        // A dry run wrote nothing, so there is no change to report and the
        // note still has the hash it had.
        let hash = if dry_run {
            result.old_hash.clone()
        } else {
            self.after_write_one(
                &vault_name,
                VaultChange::Modified { path: path.clone() },
                WriteAttribution::host("edit_note"),
            )
            .await;
            result.new_hash.clone()
        };
        StandardResponse::new(
            vault_name,
            "edit_note",
            EditedPayload { edit: result, hash },
        )
        .with_next_steps(&["read_note", "write_note"])
        .to_json()
    }

    /// Delete a note (confirmation-protected)
    #[tool(
        description = "Delete a note. When other notes or canvases link to it, it refuses unless on_backlinks is `rewrite-stale-callout` (strike those links through as part of the delete) or `force` (leave them broken), on every kind of vault. get_links shows what links to it. A client that supports elicitation asks the user to confirm first, saying how many notes link to it. A note that is not there answers not found, so if a retried delete answers not found, the note is already gone.",
        title = "Delete Note",
        tags = ["write", "delete"],
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<DeletedPayload>,
    )]
    // Each argument is one of the tool's MCP parameters; the macro reads the
    // input schema from this signature, and passes the request as `ctx`.
    #[allow(clippy::too_many_arguments)]
    async fn delete_note(
        &self,
        #[description(
            "Vault-relative path of the note, including the extension, such as `drafts/Old.md`."
        )]
        path: String,
        #[description("The same path again, to confirm the deletion.")] confirm_path: String,
        #[description(
            "The note's `hash` from your last read_note; the delete is refused if the note changed since. Omit to delete whatever is there now."
        )]
        expected_hash: Option<String>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the path."
        )]
        commit_message: Option<String>,
        #[description(
            "Delete even when other notes link to it, leaving their links broken; the same as on_backlinks `force`. Default false. on_backlinks, when given, decides instead."
        )]
        force: Option<bool>,
        #[description(
            "What to do when other notes link to it: `refuse` (the default) refuses the delete, `rewrite-stale-callout` strikes those links through as part of the delete, and `force` deletes it and leaves them broken."
        )]
        on_backlinks: Option<String>,
        ctx: &RequestContext,
    ) -> McpResult<serde_json::Value> {
        // Safety: confirm_path must match path exactly
        if path != confirm_path {
            return Err(McpError::invalid_params(format!(
                "Confirmation failed: confirm_path '{}' does not match path '{}'. Both must be identical to proceed with deletion.",
                confirm_path, path
            )));
        }

        // The same rule on both backends, and the batch's: links to the note
        // stop the delete unless the caller says what to do about them.
        let mode = match on_backlinks.as_deref() {
            Some(mode @ ("refuse" | "rewrite-stale-callout" | "force")) => mode,
            Some(other) => {
                return Err(McpError::invalid_params(format!(
                    "delete_note: unknown on_backlinks '{other}'. Use `refuse`, `rewrite-stale-callout` or `force`."
                )));
            }
            None if force == Some(true) => "force",
            None => "refuse",
        };

        let vault_name = self.get_active_vault_name().await?;
        let manager = self.get_active_vault_manager().await?;
        // Not found before anything else, so a retried delete is told the
        // note is gone rather than asked about.
        manager
            .ensure_exists(std::path::Path::new(&path))
            .await
            .map_err(to_mcp_error)?;
        let (backlinks, generation, incomplete) = match inbound_backlinks(&manager, &path).await {
            Ok((links, generation)) => (links, generation, false),
            Err(_) if mode == "force" => (Vec::new(), manager.index_generation(), true),
            Err(error) => return Err(error),
        };
        if mode == "refuse" && !backlinks.is_empty() {
            return Err(McpError::invalid_params(format!(
                "delete_note refused: '{path}' has {} inbound backlink(s): {}. Pass on_backlinks='rewrite-stale-callout' to strike them through, or force: true (the same as on_backlinks='force') to delete it and leave them broken.",
                backlinks.len(),
                backlinks
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        let mut question = delete_question(&path, &vault_name, &backlinks, mode);
        if incomplete {
            question.push_str(" The backlink check was incomplete. Links may break.");
        }
        self.confirm_destructive(ctx, question).await?;
        if mode != "force" && manager.verify_links().await.map_err(to_mcp_error)? != generation {
            return Err(McpError::invalid_params(
                "Vault changed during delete. Review backlinks again.",
            ));
        }
        let message = self
            .resolve_commit_message(commit_message, || format!("delete_note {path}"))
            .await?;
        let files = FileTools::new(manager.clone());

        let updated_sources = if backlinks.is_empty() || mode == "force" {
            files
                .delete_file(
                    &path,
                    turbovault_core::Precondition::for_in_place(expected_hash.as_deref()),
                    &message,
                )
                .await
                .map_err(to_mcp_error)?;
            Vec::new()
        } else {
            BatchTools::new(manager)
                .delete_file_with_link_rewrite_to_stale(&path, expected_hash.as_deref(), &message)
                .await
                .map_err(to_mcp_error)?
        };

        // The deletion itself plus every note whose links were rewritten to a
        // stale-link callout in the same operation.
        let changes = std::iter::once(VaultChange::Deleted { path: path.clone() }).chain(
            updated_sources.iter().map(|source| VaultChange::Modified {
                path: source.clone(),
            }),
        );
        self.after_write(&vault_name, changes, WriteAttribution::host("delete_note"))
            .await;
        // A canvas's file card can't be struck through; it shows the note as
        // missing until someone edits the canvas.
        let canvases: Vec<&String> = backlinks
            .iter()
            .filter(|source| turbovault_tools::canvas_tools::is_canvas(source))
            .collect();
        let mut response = StandardResponse::new(
            vault_name,
            "delete_note",
            DeletedPayload {
                path: path.clone(),
                status: "deleted",
                link_sources_updated: updated_sources,
            },
        )
        .with_next_step("vault_health");
        if incomplete {
            response = response.with_warning(
                "Forced deletion proceeded with an incomplete backlink check. Links may be broken.",
            );
        }
        if !canvases.is_empty() {
            response = response.with_warning(format!(
                "These canvases still point at {path} and now show it as missing: {}. Edit them with read_canvas and write_canvas.",
                canvases
                    .iter()
                    .map(|c| c.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        response.to_json()
    }

    /// Move or rename a note
    #[tool(
        description = "Move or rename a note. By default the links to it in other notes and canvases (wikilinks, embeds, Markdown links and file cards) are rewritten to follow it, on every kind of vault, and on a Git-backed vault the move and the rewrites are one commit; set update_backlinks=false for a rename-only operation. A note already at the destination is never replaced unless dest_expected_hash says so, and then a client that supports elicitation asks the user to confirm. Only notes: for attachments, canvases and other files, use move_file.",
        title = "Move Note",
        tags = ["write"],
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<MovedPayload>,
    )]
    // Each argument is one of the tool's MCP parameters; the macro reads the
    // input schema from this signature, and passes the request as `ctx`.
    #[allow(clippy::too_many_arguments)]
    async fn move_note(
        &self,
        #[description(
            "Vault-relative path of the note to move, including the extension, such as `inbox/Plan.md`."
        )]
        from: String,
        #[description(
            "Vault-relative path to move it to, including the extension, such as `projects/Plan.md`. Missing folders are created."
        )]
        to: String,
        #[description(
            "The note's `hash` from your last read_note; the move is refused if it changed since. Omit to move whatever is there now."
        )]
        expected_hash: Option<String>,
        #[description(
            "What must be at the destination. Default `absent`, so an existing note is never replaced; a note's `hash` allows replacing that exact version, and `blind` replaces anything."
        )]
        dest_expected_hash: Option<String>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the paths."
        )]
        commit_message: Option<String>,
        #[description(
            "Rewrite links to the note in other notes and canvases so they follow it. Default true; false leaves them pointing at the old path."
        )]
        update_backlinks: Option<bool>,
        ctx: &RequestContext,
    ) -> McpResult<serde_json::Value> {
        // Only a note is this tool's to move. A file of any other kind goes
        // to move_file, which renames it byte for byte.
        if !turbovault_core::is_note(std::path::Path::new(&from)) {
            return Err(to_mcp_error(turbovault_core::Error::validation_error(
                format!(
                    "'{from}' isn't a note. Use move_file to move an attachment, a canvas or any other file; it updates the links to it too."
                ),
            )));
        }
        let vault_name = self.get_active_vault_name().await?;
        let manager = self.get_active_vault_manager().await?;
        self.confirm_move_replacing(
            ctx,
            &manager,
            &vault_name,
            &from,
            &to,
            dest_expected_hash.as_deref(),
        )
        .await?;
        let message = self
            .resolve_commit_message(commit_message, || format!("move_note {from} -> {to}"))
            .await?;
        let update_backlinks = update_backlinks.unwrap_or(true);
        let updated_sources = if update_backlinks {
            // `move_file_with_link_updates` flushes the reindex queue itself so
            // the backlink resolution reads a coherent link graph.
            BatchTools::new(manager)
                .move_file_with_link_updates(
                    &from,
                    &to,
                    expected_hash.as_deref(),
                    dest_expected_hash.as_deref(),
                    &message,
                )
                .await
                .map_err(to_mcp_error)?
        } else {
            FileTools::new(manager)
                .move_file(
                    &from,
                    &to,
                    turbovault_core::Precondition::for_in_place(expected_hash.as_deref()),
                    // Sentinel-or-oid dest precondition (qae.6.4); omitted →
                    // `ExpectAbsent`, the clobber guard.
                    turbovault_core::Precondition::from_wire(
                        dest_expected_hash.as_deref(),
                        turbovault_core::Precondition::ExpectAbsent,
                    ),
                    &message,
                )
                .await
                .map_err(to_mcp_error)?;
            Vec::new()
        };

        let changes = std::iter::once(VaultChange::Renamed {
            from: from.clone(),
            to: to.clone(),
        })
        .chain(updated_sources.iter().map(|source| VaultChange::Modified {
            path: source.clone(),
        }));
        self.after_write(&vault_name, changes, WriteAttribution::host("move_note"))
            .await;
        let response = StandardResponse::new(
            vault_name,
            "move_note",
            MovedPayload {
                from,
                to,
                status: "moved",
                link_sources_updated: Some(updated_sources),
            },
        )
        .with_next_steps(&["get_links", "get_related_notes"]);
        if update_backlinks {
            response.to_json()
        } else {
            response
                .with_warning(
                    "Links pointing to the old path were not updated and may now be broken.",
                )
                .to_json()
        }
    }
}

/// What `delete_note` asks the user: which note goes, how many notes and
/// canvases link to it, and what happens to those links (`mode`, the
/// `on_backlinks` the delete runs with).
fn delete_question(path: &str, vault_name: &str, backlinks: &[String], mode: &str) -> String {
    let question = format!("Delete the note `{path}` from the vault `{vault_name}`?");
    if backlinks.is_empty() {
        return format!("{question} Nothing links to it.");
    }
    let canvases = backlinks
        .iter()
        .filter(|source| turbovault_tools::canvas_tools::is_canvas(source))
        .count();
    let notes = backlinks.len() - canvases;
    let count =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let linkers: Vec<String> = [
        (notes > 0).then(|| count(notes, "note", "notes")),
        (canvases > 0).then(|| count(canvases, "canvas", "canvases")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let verb = if backlinks.len() == 1 {
        "links"
    } else {
        "link"
    };
    let outcome = if mode == "force" {
        "those links will be left broken"
    } else {
        "the links in notes will be struck through"
    };
    format!(
        "{question} {} {verb} to it, and {outcome}.",
        linkers.join(" and ")
    )
}

/// Vault-relative source paths whose wikilinks target `path` (inbound
/// backlinks), resolved through the manager's self-flushing link graph
/// (`get_backlinks`). Backs `delete_note`'s refuse-by-default listing — the
/// M4d replacement for the old `WriteTools::list_inbound_backlinks`.
///
/// Passes the gate undebounced first: a link added in Obsidian a moment ago
/// is exactly what the refusal is there to protect.
///
/// Canvases that point at the note count too: deleting it would leave a
/// missing-file card on each.
async fn inbound_backlinks(
    manager: &Arc<VaultManager>,
    path: &str,
) -> McpResult<(Vec<String>, u64)> {
    let generation = manager.verify_links().await.map_err(to_mcp_error)?;
    let full = manager
        .get_backlinks(std::path::Path::new(path))
        .await
        .map_err(to_mcp_error)?;
    let mut sources: Vec<String> = full
        .into_iter()
        .map(|p| manager.relative_path(&p))
        .collect();
    sources.extend(
        turbovault_tools::CanvasTools::new(manager.clone())
            .canvases_referencing(path)
            .await
            .map_err(to_mcp_error)?,
    );
    Ok((sources, generation))
}
