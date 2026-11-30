//! BatchProvider MCP capabilities.

use std::ops::Deref;

use super::super::*;

#[derive(Clone)]
pub(super) struct BatchProvider(CoreToolHandler);

impl BatchProvider {
    pub(super) fn new(core: CoreToolHandler) -> Self {
        Self(core)
    }
}

impl Deref for BatchProvider {
    type Target = CoreToolHandler;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[turbomcp::server(name = "obsidian-vault", version = env!("CARGO_PKG_VERSION"))]
impl BatchProvider {
    // ==================== Batch Operations ====================

    /// Execute a validated batch of file operations.
    #[tool(
        description = "Run several note operations (create, write, edit, delete, move, frontmatter and tag changes) in one call. With write_backend=git, the batch is one atomic commit: every operation applies or none do. On a plain-folder vault they apply in order, and one that fails leaves the earlier ones applied; the result says which. Each operation's record gives its type, path, status and the note's new hash, to pass as expected_hash later. The top-level changes list is deprecated and goes in 5.0: read records instead. A batch that deletes or replaces notes asks the user to confirm first when the client supports it.",
        title = "Batch Execute",
        tags = ["write", "batch"],
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        output_schema = StandardResponse<turbovault_tools::BatchReport>,
    )]
    async fn batch_execute(
        &self,
        #[description(
            "The operations, in order. Each is an object with `type` (`CreateNote`, `WriteNote`, `EditNote`, `DeleteNote`, `MoveNote`, `UpdateLinks`, `UpdateFrontmatter`, `ManageTags` or `CreateFromTemplate`) and that operation's fields, which mirror the single-note tools."
        )]
        operations: Vec<BatchOperation>,
        #[description(
            "Commit message for the batch on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the operations."
        )]
        commit_message: Option<String>,
        ctx: &RequestContext,
    ) -> McpResult<serde_json::Value> {
        let mut stages = Stages::new(ctx, 2);
        stages.next("Checking the operations").await?;
        let vault_name = self.get_active_vault_name().await?;
        let manager = self.get_active_vault_manager().await?;

        if operations.is_empty() {
            return Err(McpError::invalid_params(
                "Batch operations list cannot be empty".to_string(),
            ));
        }

        // A batch asks before it deletes or replaces a note, as delete_note,
        // move_note and a blind write_note do on their own.
        let (paths, doing) = destructive_paths(&operations, &manager);
        self.confirm_paths(ctx, &paths, |named| {
            format!(
                "Run a batch in the vault `{vault_name}` that will {doing} these notes: {named}? \
                 What they hold now will be lost."
            )
        })
        .await?;

        let op_count = operations.len();
        let message = self
            .resolve_commit_message(commit_message, || derive_batch_message(&operations))
            .await?;
        // The change each operation makes, for the change feed: the report
        // says which landed, not whether a write created a note.
        let planned: Vec<VaultChange> = operations.iter().map(batch_operation_change).collect();
        // The last point a cancellation can stop the batch: past here it
        // applies, all of it on a Git-backed vault.
        stages.next("Applying the operations").await?;
        let result = BatchTools::new(manager)
            .batch_execute_report(&operations, &message)
            .await
            .map_err(to_mcp_error)?;
        stages.finish().await;

        // Report only what landed. A git batch is all-or-nothing, but a
        // plain-folder one stops at the first failure with earlier
        // operations already applied.
        let applied = result
            .records
            .iter()
            .filter(|record| record.status == turbovault_tools::OperationStatus::Applied)
            .filter_map(|record| planned.get(record.operation_index).cloned());
        self.after_write(
            &vault_name,
            applied,
            WriteAttribution::host("batch_execute"),
        )
        .await;
        let execution_mode = if self
            .call_vault_config()
            .await
            .map(|config| config.write_backend == WriteBackend::Git)
            .unwrap_or(false)
        {
            "atomic_git_commit"
        } else {
            "sequential_direct"
        };
        let success = result.success;
        let partial = result.partial;
        let mut response = StandardResponse::new(vault_name, "batch_execute", result)
            .with_success(success)
            .with_count(op_count)
            .with_meta("execution_mode", serde_json::json!(execution_mode))
            .with_next_step("vault_health");

        // Only when something landed: a batch refused before it wrote
        // anything left the vault as it was.
        if partial {
            response = response.with_warning(
                "The batch stopped partway: the operations marked applied landed and were not rolled back, since a plain-folder vault applies them in order. Configure write_backend=git for all-or-nothing batches.",
            );
        }

        response.to_json()
    }
}

/// The notes a batch would remove or replace, each once, in the order the
/// batch names them, and what it does to them in words: deletes, moves a
/// note onto, or writes over without checking what is there.
fn destructive_paths(
    operations: &[BatchOperation],
    manager: &VaultManager,
) -> (Vec<String>, String) {
    let exists = |path: &str| {
        manager
            .resolve_path(Path::new(path))
            .is_ok_and(|resolved| resolved.exists())
    };
    let mut paths: Vec<String> = Vec::new();
    let (mut deletes, mut moves_onto, mut writes_over) = (false, false, false);
    for operation in operations {
        let path = match operation {
            BatchOperation::DeleteNote { path, .. } => {
                deletes = true;
                path
            }
            BatchOperation::MoveNote {
                to,
                dest_expected_hash,
                ..
            } if dest_expected_hash
                .as_deref()
                .is_some_and(|token| token != "absent")
                && exists(to) =>
            {
                moves_onto = true;
                to
            }
            // Both write whatever is there: a create with `force`, and a
            // write with no hash of what the caller read, or `blind`.
            BatchOperation::CreateNote {
                path,
                force: Some(true),
                ..
            } if exists(path) => {
                writes_over = true;
                path
            }
            BatchOperation::WriteNote {
                path,
                expected_hash: None,
                ..
            } if exists(path) => {
                writes_over = true;
                path
            }
            BatchOperation::WriteNote {
                path,
                expected_hash: Some(token),
                ..
            } if token == "blind" && exists(path) => {
                writes_over = true;
                path
            }
            _ => continue,
        };
        if !paths.contains(path) {
            paths.push(path.clone());
        }
    }
    let doing: Vec<&str> = [
        (deletes, "delete"),
        (moves_onto, "move notes onto"),
        (writes_over, "write over"),
    ]
    .into_iter()
    .filter_map(|(does, words)| does.then_some(words))
    .collect();
    let doing = match doing.as_slice() {
        [] => String::new(),
        [only] => (*only).to_string(),
        [first, second] => format!("{first} or {second}"),
        [rest @ .., last] => format!("{}, or {last}", rest.join(", ")),
    };
    (paths, doing)
}
