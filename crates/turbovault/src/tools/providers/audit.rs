//! AuditProvider MCP capabilities.

use std::ops::Deref;

use super::super::*;

#[derive(Clone)]
pub(super) struct AuditProvider(CoreToolHandler);

impl AuditProvider {
    pub(super) fn new(core: CoreToolHandler) -> Self {
        Self(core)
    }
}

impl Deref for AuditProvider {
    type Target = CoreToolHandler;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// What `audit_log` returns: a page of entries, or the trail's statistics.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
enum AuditLogPayload {
    /// The newest matching entries first.
    Entries(Vec<turbovault_audit::AuditEntry>),
    /// With `summary: true`.
    Summary(turbovault_audit::AuditStats),
    /// On a Git-backed vault: the newest matching commits first.
    Commits(Vec<turbovault_tools::GitHistoryEntry>),
    /// On a Git-backed vault, with `summary: true`.
    History(turbovault_tools::GitHistorySummary),
}

/// What `rollback_preview` returns.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RollbackPreviewPayload {
    /// An audit trail entry's rollback.
    Entry(turbovault_audit::RollbackPreview),
    /// On a Git-backed vault: a commit's rollback.
    Commit(turbovault_tools::GitRollbackPreview),
}

/// What `rollback_note` returns.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RollbackPayload {
    /// An audit trail entry rolled back.
    Entry(turbovault_audit::RollbackResult),
    /// On a Git-backed vault: a commit rolled back.
    Commit(turbovault_tools::GitRollbackResult),
    /// A whole transaction rolled back (`transaction_id`).
    Transaction(turbovault_tools::TransactionRollbackResult),
}

/// What `rollback_note` was asked to undo.
enum RollbackTarget {
    Operation(String),
    Transaction(String),
}

impl RollbackTarget {
    fn as_str(&self) -> &str {
        match self {
            Self::Operation(id) | Self::Transaction(id) => id,
        }
    }
}

/// `operation` as an operation type.
fn parse_operation(operation: &str) -> McpResult<OperationType> {
    match operation.to_uppercase().as_str() {
        "CREATE" => Ok(OperationType::Create),
        "UPDATE" => Ok(OperationType::Update),
        "DELETE" => Ok(OperationType::Delete),
        "MOVE" => Ok(OperationType::Move),
        "ROLLBACK" => Ok(OperationType::Rollback),
        _ => Err(McpError::invalid_params(format!(
            "Unknown operation type: {}. Use CREATE, UPDATE, DELETE, MOVE, or ROLLBACK",
            operation
        ))),
    }
}

/// A rollback that would discard a later change: the refusal already says
/// to check rollback_preview and pass force, and the generic "re-read and
/// retry with expected_hash" doesn't apply to a tool that takes no hash.
fn rollback_error(error: Error) -> McpError {
    match error.category() {
        ErrorCategory::Conflict => McpError::invalid_params(error.to_string())
            .with_data(serde_json::json!({ "category": "conflict" })),
        _ => to_mcp_error(error),
    }
}

#[turbomcp::server(name = "obsidian-vault", version = env!("CARGO_PKG_VERSION"))]
impl AuditProvider {
    // ─── AUDIT TOOLS ─────────────────────────────────────────────────

    #[tool(
        description = "List the changes made to the vault, newest first, to find one to inspect or undo. On a plain-folder vault: TurboVault's operations, each with its id, type, path, time and content hashes. On a Git-backed vault: the commits on its branch, each with its id, message, author, time and the files it changed. Use an id with diff_notes (operation_id), rollback_preview or rollback_note. With `summary: true`, return statistics instead: on a plain-folder vault, operations of each type, snapshot storage used, the time span covered and whether the entries' hash chain is intact; on a Git vault, how many commits and the span they cover.",
        title = "Audit Log",
        tags = ["read", "audit"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<AuditLogPayload>,
    )]
    async fn audit_log(
        &self,
        #[description(
            "Only operations on paths containing this text, such as `projects/` or `Plan.md`."
        )]
        path: Option<String>,
        #[description(
            "Only operations of this type: `CREATE`, `UPDATE`, `DELETE`, `MOVE` or `ROLLBACK`. On a Git vault, a commit that added, modified or deleted a file, did both of the first and last, or was a rollback."
        )]
        operation: Option<String>,
        #[description(
            "Only the operations of one batch or one write: the `transaction_id` from batch_execute, or of an audit_log entry. On a Git vault, a batch's commit."
        )]
        transaction_id: Option<String>,
        #[description(
            "Return statistics instead of entries. Default false; the filters and paging don't apply to it."
        )]
        summary: Option<bool>,
        #[description("Most entries to return. Default 50, maximum 1000.")] limit: Option<usize>,
        #[description(
            "How many of the newest matching entries to skip, for the next page. Default 0; use `meta.pagination.next_offset` from the previous call."
        )]
        offset: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let operation = operation.as_deref().map(parse_operation).transpose()?;
        let request = PageRequest::new(offset, limit, DEFAULT_PAGE_SIZE, MAX_AUDIT_ENTRIES);
        let fetch = if request.limit == 0 {
            0
        } else {
            request.fetch()
        };

        if manager.is_git_backed() {
            let history = GitHistoryTools::new(manager);
            if summary == Some(true) {
                let stats = history.summary().await.map_err(to_mcp_error)?;
                return StandardResponse::new(
                    &vault_name,
                    "audit_log",
                    AuditLogPayload::History(stats),
                )
                .with_duration(start.elapsed().as_millis() as u64)
                .with_next_steps(&["audit_log", "explain_vault"])
                .to_json();
            }
            let commits = history
                .log(path, operation, transaction_id, fetch)
                .await
                .map_err(to_mcp_error)?;
            let (commits, page) = request.slice_ranked(commits);
            return StandardResponse::new(
                &vault_name,
                "audit_log",
                AuditLogPayload::Commits(commits),
            )
            .with_page(page)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["rollback_preview", "diff_notes"])
            .to_json();
        }

        let audit_tools = self.get_audit_tools().await?;
        if summary == Some(true) {
            let stats = audit_tools.stats().await.map_err(to_mcp_error)?;
            return StandardResponse::new(
                &vault_name,
                "audit_log",
                AuditLogPayload::Summary(stats),
            )
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["audit_log", "explain_vault"])
            .to_json();
        }

        let mut filter = AuditFilter::new().with_limit(fetch);
        if let Some(p) = path {
            filter = filter.with_path(p);
        }
        if let Some(op_type) = operation {
            filter = filter.with_operation(op_type);
        }
        let entries = match transaction_id {
            Some(id) => audit_tools.transaction_entries(&id, &filter).await,
            None => audit_tools.query_log(&filter).await,
        }
        .map_err(to_mcp_error)?;
        let (entries, page) = request.slice_ranked(entries);
        StandardResponse::new(&vault_name, "audit_log", AuditLogPayload::Entries(entries))
            .with_page(page)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["rollback_preview", "diff_notes"])
            .to_json()
    }

    #[tool(
        description = "Show what rollback_note would do for an operation, without doing it: the diff between each note now and the content it would be restored to, and any warnings. On a Git-backed vault the operation is a commit, and the preview covers every file it changed.",
        title = "Preview Rollback",
        tags = ["read", "audit"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<RollbackPreviewPayload>,
    )]
    async fn rollback_preview(
        &self,
        #[description(
            "The `id` of the audit_log entry to undo; on a Git vault, a commit id or a batch's `transaction_id`."
        )]
        operation_id: String,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let (payload, warnings) = if manager.is_git_backed() {
            let preview = GitHistoryTools::new(manager)
                .preview(&operation_id)
                .await
                .map_err(to_mcp_error)?;
            let warnings = preview.warnings.clone();
            (RollbackPreviewPayload::Commit(preview), warnings)
        } else {
            let audit_tools = self.get_audit_tools().await?;
            let vault_path = manager.vault_path().clone();
            let preview = audit_tools
                .rollback_preview(&operation_id, &vault_path)
                .await
                .map_err(to_mcp_error)?;
            let warnings = preview.warnings.clone();
            (RollbackPreviewPayload::Entry(preview), warnings)
        };
        let mut response = StandardResponse::new(&vault_name, "rollback_preview", &payload)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["rollback_note", "audit_log"]);
        for w in warnings {
            response = response.with_warning(w);
        }
        response.to_json()
    }

    #[tool(
        description = "Undo one operation from the audit trail: restore the note to its content before it, move a moved note back, or remove a note it created. With `transaction_id` instead, undo a whole batch, or every change one write made (a move and the links it rewrote), in one step. On a Git-backed vault the operation is a commit, undone as a new commit that puts back every file it changed. Refuses if a note changed since, since the later change would be lost; check rollback_preview, then pass force to roll back anyway. A forced rollback, and one that deletes a note the operation created, ask the user to confirm when the client supports it. A rollback is itself recorded, so it can be rolled back.",
        title = "Roll Back Note",
        tags = ["write", "audit"],
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        output_schema = StandardResponse<RollbackPayload>,
    )]
    async fn rollback_note(
        &self,
        #[description(
            "The `id` of the audit_log entry to undo; on a Git vault, a commit id. Give this or transaction_id."
        )]
        operation_id: Option<String>,
        #[description(
            "Undo every operation of one batch or one write together: the `transaction_id` from batch_execute, or of an audit_log entry. Give this or operation_id."
        )]
        transaction_id: Option<String>,
        #[description(
            "Roll back even though a note changed since that operation, discarding the later change. Default false."
        )]
        force: Option<bool>,
        ctx: &RequestContext,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let target = match (operation_id, transaction_id) {
            (Some(id), None) => RollbackTarget::Operation(id),
            (None, Some(id)) => RollbackTarget::Transaction(id),
            _ => {
                return Err(McpError::invalid_params(
                    "give exactly one of `operation_id` (an audit_log entry) or `transaction_id` (a batch or write)"
                        .to_string(),
                ));
            }
        };
        // Undoing a create deletes the note, which is asked about like any
        // delete; a forced rollback discards what changed since.
        let forced = force == Some(true);
        let deletes = match &target {
            RollbackTarget::Operation(id) if !manager.is_git_backed() => self
                .get_audit_tools()
                .await?
                .rollback_preview(id, &manager.vault_path().clone())
                .await
                .ok()
                .filter(|preview| preview.would_delete && preview.current_exists)
                .map(|preview| preview.path),
            _ => None,
        };
        let what = target.as_str();
        let action = match (&deletes, forced) {
            (Some(path), true) => Some(format!(
                "Roll back `{what}` in the vault `{vault_name}`? It created `{path}`, so the note will be deleted, along with the changes made to it since."
            )),
            (Some(path), false) => Some(format!(
                "Roll back `{what}` in the vault `{vault_name}`? It created `{path}`, so the note will be deleted."
            )),
            (None, true) => Some(format!(
                "Roll back `{what}` in the vault `{vault_name}` even though notes changed since? The later changes will be lost."
            )),
            (None, false) => None,
        };
        if let Some(action) = action {
            self.confirm_destructive(ctx, action).await?;
        }
        let force = forced;

        let (payload, paths) = if manager.is_git_backed() {
            let result = GitHistoryTools::new(Arc::clone(&manager))
                .rollback(target.as_str(), force)
                .await
                .map_err(rollback_error)?;
            let paths = result.paths.clone();
            (RollbackPayload::Commit(result), paths)
        } else {
            let audit_tools = self.get_audit_tools().await?;
            match &target {
                RollbackTarget::Operation(id) => {
                    let result = audit_tools
                        .rollback(&manager, id, force)
                        .await
                        .map_err(rollback_error)?;
                    // A move back changes the path it left as well.
                    let mut paths = vec![result.path.clone()];
                    if let Ok(Some(entry)) = audit_tools.audit_log().get_entry(id).await
                        && let Some(new_path) = entry.new_path
                    {
                        paths.push(new_path);
                    }
                    (RollbackPayload::Entry(result), paths)
                }
                RollbackTarget::Transaction(id) => {
                    let result = audit_tools
                        .rollback_transaction(&manager, id, force)
                        .await
                        .map_err(rollback_error)?;
                    let paths = result.paths.clone();
                    (RollbackPayload::Transaction(result), paths)
                }
            }
        };

        // A rollback restores prior content or removes a created note; either
        // way the paths must be re-read by anything tracking vault state.
        for path in &paths {
            self.after_write_one(
                &vault_name,
                VaultChange::Modified { path: path.clone() },
                WriteAttribution::host("rollback_note"),
            )
            .await;
            // Synchronize disk, parsed cache, and graph after either a
            // restore or a delete.
            if let Err(error) = manager
                .refresh_file_state(&std::path::PathBuf::from(path))
                .await
            {
                tracing::warn!(
                    "Failed to refresh manager state after rollback of {}: {}",
                    path,
                    error
                );
            }
        }

        StandardResponse::new(&vault_name, "rollback_note", &payload)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["read_note", "audit_log"])
            .to_json()
    }
}
