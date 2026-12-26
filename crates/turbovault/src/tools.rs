//! MCP tool implementations for Obsidian vault

use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;
use turbomcp::prelude::*;
use turbovault_audit::{AuditFilter, AuditLog, OperationType, SnapshotStore};
use turbovault_core::ServerConfig;
use turbovault_core::config::{GitMergeStrategy as ConfigMergeStrategy, VaultConfig, WriteBackend};
use turbovault_core::error::{Error, ErrorCategory};
use turbovault_core::events::{VaultChange, VaultEventSink, WriteAttribution};
use turbovault_core::prelude::MultiVaultManager;
use turbovault_tools::{
    AnalysisTools, AuditTools, BatchOperation, BatchTools, CommitLocks, DiffTools, DuplicateTools,
    ExportTools, FanoutInfo, FileTools, GitHistoryTools, GitMergeStrategy, GraphTools,
    GroundingTools, MetadataTools, OkfTools, QualityTools, RelationshipTools, SearchEngine,
    SearchQuery, SearchTools, SimilarityEngine, SliceResult, SliceSpec, TemplateEngine,
    VaultLifecycleTools, VaultRepo, VaultRootPolicy, ViewerTools, WriteMode, obsidian_uri,
    slice_content,
};
use turbovault_vault::{ChangeListener, CommitOrigin, VaultManager};

mod core_prompts;
mod engine_slots;
mod note_resources;
mod providers;
pub use providers::ObsidianMcpServer;

use engine_slots::EngineSlots;

#[cfg(feature = "plugin-api")]
mod plugin_host;
#[cfg(feature = "plugin-api")]
mod plugin_storage;

#[cfg(feature = "sql")]
use turbovault_tools::FrontmatterSqlEngine;

/// What a tool returns: its JSON response, as pretty-printed text for the model
/// to read and, when it is an object, as `structuredContent` for a client that
/// checks it against the tool's output schema.
pub struct ToolOutput(pub serde_json::Value);

impl turbomcp::IntoCallToolResult for ToolOutput {
    fn into_call_tool_result(self) -> McpResult<neutral::CallToolResult> {
        let text =
            serde_json::to_string_pretty(&self.0).map_err(|e| McpError::internal(e.to_string()))?;
        let mut result = neutral::CallToolResult::text(text);
        if self.0.is_object() {
            result.structured_content = Some(self.0);
        }
        Ok(result)
    }
}

/// A frontmatter key-value filter for advanced search
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct FrontmatterFilter {
    /// Frontmatter key to match (e.g. "type", "status", "project")
    pub key: String,
    /// Value to match against (substring match)
    pub value: String,
}

/// Turn a domain error into the error a tool returns.
///
/// The MCP error kind follows [`Error::category`], so a client can tell a
/// missing note from bad input from a fault in the server (TurboMCP carries
/// the kind in the result's `_meta`, and `data` below with it). The message
/// says what to do next where there is something to do, since a model reads
/// it to decide its next call. Paths in it are made vault-relative, and a
/// missing note gets suggestions, where the result leaves the server (see
/// `ObsidianMcpServer::call_tool`): only that knows which vault is meant.
fn to_mcp_error(e: Error) -> McpError {
    tracing::warn!("MCP error: {:?}", e);
    let category = e.category();
    let text = e.to_string();
    let message = match error_hint(&e) {
        Some(hint) => format!("{}. {hint}", text.trim_end_matches('.')),
        None => text,
    };
    let mut data = serde_json::json!({ "category": category_name(category) });
    if let Some(path) = e.path() {
        data["path"] = serde_json::json!(turbovault_core::path_to_slash(path));
    }
    let error = if matches!(e, Error::Timeout { .. }) {
        McpError::timeout(message)
    } else {
        match category {
            ErrorCategory::NotFound => not_found(
                e.path()
                    .map(turbovault_core::path_to_slash)
                    .unwrap_or_default(),
                message,
            ),
            // A stale `expected_hash` is a request to retry with different
            // arguments, which is what invalid params tells a client.
            ErrorCategory::InvalidInput | ErrorCategory::Conflict => {
                McpError::invalid_params(message)
            }
            ErrorCategory::PermissionDenied => McpError::permission_denied(message),
            ErrorCategory::Unavailable => unavailable(message),
            _ => McpError::internal(message),
        }
    };
    error.with_data(data)
}

/// `error` as a failed tool result reading just its message, with its kind
/// and data in `_meta` as turbomcp puts them.
pub(crate) fn error_result(error: &McpError) -> neutral::CallToolResult {
    let mut result = neutral::CallToolResult::from_error(error);
    result.content = vec![neutral::Content::text(error.message())];
    result
}

/// What turbomcp writes ahead of a tool error's message for the error kind
/// named `kind` (`invalid params: ` for `invalid_params`), for the kinds a
/// TurboVault tool returns.
fn error_text_prefix(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "internal" => "internal error: ",
        "invalid_params" => "invalid params: ",
        "resource_not_found" => "resource not found: ",
        "permission_denied" => "permission denied: ",
        "timeout" => "timeout: ",
        "transport" => "transport error: ",
        "unavailable" => "unavailable: ",
        _ => return None,
    })
}

/// A not-found error about `what` (a path, a vault, an id), saying so in
/// `message`. TurboMCP's resource-not-found kind carries `what` as its `uri`.
pub(crate) fn not_found(what: impl Into<String>, message: impl Into<String>) -> McpError {
    McpError::resource_not_found(what).with_message(message)
}

/// An error for a call that can't run now: no vault is active, or something
/// it needs is busy or still starting. The caller has to change something
/// (choose a vault, wait) before trying again.
pub(crate) fn unavailable(message: impl Into<String>) -> McpError {
    McpError::unavailable(message)
}

/// The user declined a confirmation, or it couldn't be had: permission to go
/// ahead was not given.
pub(crate) fn declined(message: impl Into<String>) -> McpError {
    McpError::permission_denied(message)
}

/// A prompt name no one here serves, answered as TurboMCP's own dispatcher
/// answers an unknown prompt.
pub(crate) fn unknown_prompt(name: &str) -> McpError {
    McpError::invalid_params(format!("unknown prompt: {name}"))
}

/// The snake_case name an [`ErrorCategory`] goes by in error `data`.
fn category_name(category: ErrorCategory) -> &'static str {
    match category {
        ErrorCategory::NotFound => "not_found",
        ErrorCategory::InvalidInput => "invalid_input",
        ErrorCategory::PermissionDenied => "permission_denied",
        ErrorCategory::Conflict => "conflict",
        ErrorCategory::Unavailable => "unavailable",
        _ => "internal",
    }
}

/// What a caller can do about `error`, for the ones where that is known.
fn error_hint(error: &Error) -> Option<String> {
    // Only the allowed_operations refusal needs this. A vault's own rules
    // (immutable folders, its conventions note) say what to do instead.
    if let Error::OperationNotAllowed { reason } = error
        && reason.contains("allowed_operations")
    {
        return Some(
            "The vault's allowed_operations setting permits only the operations listed. The \
             server's operator can change it; until then, use another vault for this change"
                .to_string(),
        );
    }
    let hint = match error {
        Error::FileNotFound { .. } => {
            "Paths are relative to the vault root and include the extension, such as \
             `projects/Plan.md`. Use search to find a note by name"
        }
        Error::PathTraversalAttempt { .. } => {
            "Use a path relative to the vault root, with no leading `/` and no `..` that leaves \
             the vault"
        }
        Error::ProtectedPath { component, .. } => {
            return Some(format!(
                "`{component}` holds {}, so the note tools never read or write it",
                protected_contents(component)
            ));
        }
        Error::FileTooLarge { .. } => {
            "The server's max_file_size setting caps what the note tools read and write"
        }
        Error::ConcurrencyError { reason } => conflict_hint(reason)?,
        _ => return None,
    };
    Some(hint.to_string())
}

/// The next step for a conflict, which depends on what it was. A reason that
/// already says what to do with `expected_hash` gets nothing more.
fn conflict_hint(reason: &str) -> Option<&'static str> {
    if reason.contains("expected_hash") {
        None
    } else if reason.contains("already exists") {
        Some(
            "To replace it, read it first and pass its hash as expected_hash; otherwise choose \
             another path",
        )
    } else if reason.contains("differs from HEAD") || reason.contains("staged changes") {
        Some(
            "Nothing was written. Retry once the vault's Git working tree matches its last \
             commit",
        )
    } else {
        Some(
            "The note changed since you read it. Read it again for its current hash, then retry \
             with that hash as expected_hash",
        )
    }
}

/// `text` with the Rust type names serde puts in a malformed argument's
/// error written the way the tool's schema says them, such as "expected
/// usize" as "expected a whole number".
fn plain_type_names(text: &str) -> String {
    const WHOLE: [&str; 10] = [
        "usize", "u64", "u32", "u16", "u8", "isize", "i64", "i32", "i16", "i8",
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("expected ") {
        let (before, after) = rest.split_at(at + "expected ".len());
        out.push_str(before);
        let word_end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let word = &after[..word_end];
        let (replacement, consumed) = if WHOLE.contains(&word) {
            ("a whole number", word_end)
        } else if word == "f64" || word == "f32" {
            ("a number", word_end)
        } else if word == "struct" || word == "enum" {
            // `struct Name` or `enum Name`: the Rust type's name says nothing
            // to a caller.
            let name = &after[word_end..];
            let name_len = name
                .strip_prefix(' ')
                .map(|name| {
                    1 + name
                        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .unwrap_or(name.len())
                })
                .unwrap_or(0);
            (
                if word == "struct" {
                    "an object"
                } else {
                    "one of the documented values"
                },
                word_end + name_len,
            )
        } else {
            ("", 0)
        };
        out.push_str(replacement);
        rest = &after[consumed..];
    }
    out.push_str(rest);
    out
}

/// `text` with every path under one of `roots` written relative to it.
fn relativize_paths(text: &str, roots: &[PathBuf]) -> String {
    let mut text = text.to_string();
    for root in roots {
        let root = root.to_string_lossy();
        let root = root.trim_end_matches(['/', '\\']);
        if root.is_empty() {
            continue;
        }
        for separator in ['/', '\\'] {
            text = text.replace(&format!("{root}{separator}"), "");
        }
    }
    text
}

/// The `limit` paths among `candidates` whose file names are closest to the
/// one `missing` names, closest first. A same-named note in another folder
/// ranks first; nothing that is not at least a near match is offered.
fn closest_paths(missing: &str, candidates: &[String], limit: usize) -> Vec<String> {
    fn stem(path: &str) -> String {
        let name = path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(path)
            .to_lowercase();
        name.strip_suffix(".md").map(str::to_string).unwrap_or(name)
    }
    let wanted = stem(missing);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(f64, &String)> = candidates
        .iter()
        .filter_map(|candidate| {
            let score = strsim::normalized_levenshtein(&wanted, &stem(candidate));
            (score >= 0.6).then_some((score, candidate))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, path)| path.clone())
        .collect()
}

/// What a protected directory holds, for [`error_hint`].
fn protected_contents(component: &str) -> &'static str {
    match component.to_ascii_lowercase().as_str() {
        ".obsidian" => "Obsidian's settings and plugin code",
        ".git" => "the vault's Git repository",
        ".turbovault" => "TurboVault's audit trail and state",
        _ => "files this vault's excluded_paths keep out of reach",
    }
}

/// Most results a search-style tool returns in one call.
const MAX_SEARCH_RESULTS: usize = 100;
/// Most items a vault-wide report returns in one call.
const MAX_REPORT_ITEMS: usize = 500;
/// Most audit entries `audit_log` returns in one call.
const MAX_AUDIT_ENTRIES: usize = 1000;

/// A result-count argument as the tool uses it: `default` when absent, and
/// otherwise at most `max`. A huge value can overflow arithmetic or ask for
/// an allocation that aborts the whole process, so no count reaches the
/// engines unclamped. Zero still means no results; a tool whose engine
/// can't take zero answers it without asking.
fn clamp_count(requested: Option<usize>, default: usize, max: usize) -> usize {
    requested.unwrap_or(default).min(max)
}

/// How much a tool that offers `response_format` puts in its result.
/// `detailed` is everything, and the default, so a caller that doesn't ask
/// gets what it always has; `concise` leaves out the parts the tool names in
/// its parameter description, for an agent that only needs the gist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ResponseFormat {
    Concise,
    #[default]
    Detailed,
}

impl ResponseFormat {
    fn is_concise(format: Option<Self>) -> bool {
        format.unwrap_or_default() == Self::Concise
    }
}

/// How many items a list-returning tool gives back when the caller doesn't
/// say: enough for an overview, and never megabytes by accident.
const DEFAULT_PAGE_SIZE: usize = 50;
/// Furthest a ranked list (search results, suggestions) can be paged into.
const MAX_RANKED_OFFSET: usize = 1000;

/// Where one page of a list sits in the whole, reported under
/// `meta.pagination`. Every list-returning tool takes the same two inputs:
/// `limit` (how many to return, capped per tool) and `offset` (how many to
/// skip, default 0). `next_offset` is the `offset` that returns the next
/// page. It is absent on the last one, and where a ranked list goes on past
/// the furthest it can be paged ([`MAX_RANKED_OFFSET`]): `truncated` is true
/// there, and a warning says so. `total` is absent where counting every
/// match would cost what the tool exists to avoid, such as ranking a note
/// against every other.
#[derive(serde::Serialize, schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq)]
struct Page {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total: Option<usize>,
    offset: usize,
    limit: usize,
    returned: usize,
    truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
}

/// The `offset` and `limit` a tool asked for, resolved: `limit` defaults to
/// `default` and is capped at `max`, as [`clamp_count`] does.
#[derive(Debug, Clone, Copy)]
struct PageRequest {
    offset: usize,
    limit: usize,
    /// Whether the source is ranked, and so can't be paged past
    /// [`MAX_RANKED_OFFSET`].
    ranked: bool,
}

impl PageRequest {
    fn new(offset: Option<usize>, limit: Option<usize>, default: usize, max: usize) -> Self {
        Self {
            offset: offset.unwrap_or(0),
            limit: clamp_count(limit, default, max),
            ranked: false,
        }
    }

    /// A request against a ranked source, which has to produce every item
    /// up to the end of the page. The offset can be at most
    /// [`MAX_RANKED_OFFSET`], so no request can make it rank without bound,
    /// and one past that is refused.
    ///
    /// It used to be lowered to the maximum without a word, so offset 1050
    /// returned the page for 1000 and a `next_offset` of 1050: a caller
    /// following it got the same page for ever.
    fn ranked(
        offset: Option<usize>,
        limit: Option<usize>,
        default: usize,
        max: usize,
    ) -> McpResult<Self> {
        let request = Self::new(offset, limit, default, max);
        if request.offset > MAX_RANKED_OFFSET {
            return Err(McpError::invalid_params(format!(
                "offset {} is past the furthest this list can be paged, {MAX_RANKED_OFFSET}. \
                 Narrow the request so what you are looking for comes nearer the top",
                request.offset
            )));
        }
        Ok(Self {
            ranked: true,
            ..request
        })
    }

    /// How many leading items a ranked source must produce to fill this
    /// page and tell whether another follows.
    fn fetch(&self) -> usize {
        self.offset.saturating_add(self.limit).saturating_add(1)
    }

    /// This page of `items`, the whole list.
    fn slice<T>(&self, items: Vec<T>) -> (Vec<T>, Page) {
        let total = items.len();
        self.take(items, Some(total))
    }

    /// This page of `items`, the first [`Self::fetch`] items of a list whose
    /// full length is unknown.
    fn slice_ranked<T>(&self, items: Vec<T>) -> (Vec<T>, Page) {
        self.take(items, None)
    }

    /// This page of `items`, the first [`Self::fetch`] items of a list of
    /// `total` items.
    fn slice_leading<T>(&self, items: Vec<T>, total: usize) -> (Vec<T>, Page) {
        self.take(items, Some(total))
    }

    /// The page a source cut to this request itself: `returned` items from
    /// `offset` on, of the `total` there are.
    fn page_of(&self, returned: usize, total: usize) -> Page {
        self.page(
            returned,
            Some(total),
            self.offset.saturating_add(returned) < total,
        )
    }

    /// Cut the array under `key` in `data` to this page. `ranked` says the
    /// array holds only the first [`Self::fetch`] items of a longer list.
    fn slice_field(&self, data: &mut serde_json::Value, key: &str, ranked: bool) -> Page {
        let items = match data.get_mut(key).map(serde_json::Value::take) {
            Some(serde_json::Value::Array(items)) => items,
            _ => Vec::new(),
        };
        let (items, page) = if ranked {
            self.slice_ranked(items)
        } else {
            self.slice(items)
        };
        data[key] = serde_json::Value::Array(items);
        page
    }

    fn take<T>(&self, items: Vec<T>, total: Option<usize>) -> (Vec<T>, Page) {
        let mut rest = items.into_iter().skip(self.offset);
        let page: Vec<T> = rest.by_ref().take(self.limit).collect();
        let more = rest.next().is_some();
        let info = self.page(page.len(), total, more);
        (page, info)
    }

    /// Where a page of `returned` items sits, given whether `more` follow.
    fn page(&self, returned: usize, total: Option<usize>, more: bool) -> Page {
        let next = self.offset.saturating_add(self.limit);
        // Past the furthest a ranked list can be paged there is no next
        // page to offer: the offset would only be refused.
        let reachable = !self.ranked || next <= MAX_RANKED_OFFSET;
        Page {
            total,
            offset: self.offset,
            limit: self.limit,
            returned,
            truncated: more,
            next_offset: (more && reachable).then_some(next),
        }
    }
}

/// Render the OKF orientation block for `get_vault_context`: a compact signal
/// telling the agent whether this vault is an OKF bundle, where the
/// progressive-disclosure entry point is, and what its type vocabulary looks
/// like. `None` (reported as `null`) when the vault is not an OKF bundle.
fn okf_context_block(bundle: &turbovault_core::okf::BundleInfo) -> Option<OkfContext> {
    if !bundle.is_okf_bundle {
        return None;
    }
    Some(OkfContext {
        is_okf_bundle: true,
        concept_docs: bundle.concept_docs,
        concept_ratio: (bundle.concept_ratio * 100.0).round() / 100.0,
        entry_point: bundle.has_root_index.then_some("index.md"),
        has_root_log: bundle.has_root_log,
        top_types: bundle
            .top_types
            .iter()
            .take(8)
            .map(|(type_, count)| OkfTypeCount {
                type_: type_.clone(),
                count: *count,
            })
            .collect(),
        guidance: if bundle.has_root_index {
            "This vault is an OKF bundle. Read index.md first and follow its links (progressive disclosure, OKF §6) instead of blind search."
        } else {
            "This vault is an OKF bundle but has no root index.md. Run generate_index to create progressive-disclosure entry points (OKF §6)."
        },
        tools: &["okf_validate", "generate_index", "append_log_entry"],
    })
}

/// How to work with a vault that is an OKF bundle, as `get_vault_context`
/// reports it under `okf`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct OkfContext {
    is_okf_bundle: bool,
    concept_docs: usize,
    concept_ratio: f64,
    entry_point: Option<&'static str>,
    has_root_log: bool,
    top_types: Vec<OkfTypeCount>,
    guidance: &'static str,
    tools: &'static [&'static str],
}

/// One OKF concept `type` and how many notes carry it.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct OkfTypeCount {
    #[serde(rename = "type")]
    type_: String,
    count: usize,
}

/// turbovault-0bh: auto-derive a commit subject from a batch's op tally.
/// Used as the fallback when the caller doesn't supply `commit_message`.
/// Example: `batch: 5 creates, 2 updates, 1 delete`.
fn derive_batch_message(operations: &[turbovault_tools::BatchOperation]) -> String {
    use turbovault_tools::BatchOperation;
    let mut creates = 0u32;
    let mut updates = 0u32;
    let mut deletes = 0u32;
    let mut moves = 0u32;
    let mut link_updates = 0u32;
    let mut edits = 0u32;
    let mut fm_updates = 0u32;
    let mut tag_updates = 0u32;
    let mut template_creates = 0u32;
    for op in operations {
        match op {
            BatchOperation::CreateNote { .. } => creates += 1,
            BatchOperation::WriteNote { .. } => updates += 1,
            BatchOperation::DeleteNote { .. } => deletes += 1,
            BatchOperation::MoveNote { .. } => moves += 1,
            BatchOperation::UpdateLinks { .. } => link_updates += 1,
            BatchOperation::EditNote { .. } => edits += 1,
            BatchOperation::UpdateFrontmatter { .. } => fm_updates += 1,
            BatchOperation::ManageTags { .. } => tag_updates += 1,
            BatchOperation::CreateFromTemplate { .. } => template_creates += 1,
        }
    }
    let pluralize = |n: u32, word: &str| -> String {
        if n == 1 {
            format!("1 {}", word)
        } else {
            format!("{} {}s", n, word)
        }
    };
    let mut parts = Vec::new();
    if creates > 0 {
        parts.push(pluralize(creates, "create"));
    }
    if updates > 0 {
        parts.push(pluralize(updates, "update"));
    }
    if deletes > 0 {
        parts.push(pluralize(deletes, "delete"));
    }
    if moves > 0 {
        parts.push(pluralize(moves, "move"));
    }
    if link_updates > 0 {
        parts.push(pluralize(link_updates, "link update"));
    }
    if edits > 0 {
        parts.push(pluralize(edits, "edit"));
    }
    if fm_updates > 0 {
        parts.push(pluralize(fm_updates, "frontmatter update"));
    }
    if tag_updates > 0 {
        parts.push(pluralize(tag_updates, "tag update"));
    }
    if template_creates > 0 {
        parts.push(pluralize(template_creates, "template create"));
    }
    if parts.is_empty() {
        // Should be unreachable — empty batches are rejected upstream.
        "batch_execute (0 ops)".to_string()
    } else {
        format!("batch: {}", parts.join(", "))
    }
}

/// Map one batch operation to the change it makes, for the vault event feed.
///
/// Derived from the typed operation rather than the result record because a
/// record only reports an operation name and the paths it touched — enough to
/// say "something happened here", not enough to distinguish a creation from a
/// deletion.
fn batch_operation_change(operation: &turbovault_tools::BatchOperation) -> VaultChange {
    use turbovault_tools::BatchOperation;
    match operation {
        BatchOperation::CreateNote { path, .. }
        | BatchOperation::CreateFromTemplate { path, .. } => {
            VaultChange::Created { path: path.clone() }
        }
        BatchOperation::DeleteNote { path, .. } => VaultChange::Deleted { path: path.clone() },
        BatchOperation::MoveNote { from, to, .. } => VaultChange::Renamed {
            from: from.clone(),
            to: to.clone(),
        },
        // An upsert whose prior state the batch does not report back; treat it
        // as a modification, which tells a consumer to re-read either way.
        BatchOperation::WriteNote { path, .. }
        | BatchOperation::EditNote { path, .. }
        | BatchOperation::UpdateFrontmatter { path, .. }
        | BatchOperation::ManageTags { path, .. } => VaultChange::Modified { path: path.clone() },
        BatchOperation::UpdateLinks { file, .. } => VaultChange::Modified { path: file.clone() },
    }
}

/// Standardized response envelope for all tools (LLMX improvement)
/// Generic, non-cumbersome, forward-looking design
///
/// Each tool advertises `StandardResponse<Payload>` as its outputSchema, so
/// the schema of `data` is the schema of the payload type it returns.
#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema, Debug, Clone)]
pub struct StandardResponse<T: serde::Serialize> {
    /// Which vault this operation was performed on
    pub vault: String,
    /// Operation name for context (e.g., "read_note", "search")
    pub operation: String,
    /// Was the operation successful?
    pub success: bool,
    /// The actual result data (any type)
    pub data: T,
    /// Count of items in result (if applicable)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// How long the operation took in milliseconds
    pub took_ms: u64,
    /// Non-fatal warnings or notes (e.g., "Note had duplicate links")
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Suggested next operations based on result (e.g., ["write_note", "search"])
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
    /// Flexible metadata object for forward-looking extensibility
    /// Can include: version, timestamp, correlation_id, suggestions, deprecation notices, etc.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub meta: serde_json::Map<String, serde_json::Value>,
}

/// The payload of a tool whose whole answer is that it did the thing, such
/// as `{"status": "removed"}`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct StatusPayload {
    status: &'static str,
}

/// What `remove_vault` returns.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct RemovedVaultPayload {
    status: &'static str,
    /// The active vault after the removal, which changes when the removed
    /// vault was active. Absent when no vault is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_vault: Option<String>,
}

/// The outputSchema of a tool that returns one page of a list: the
/// [`StandardResponse`] envelope with `meta.pagination` spelled out, which
/// such a tool always sets. Only its schema is used; the field list mirrors
/// `StandardResponse`, and the output schema test checks every paged tool's
/// real result against it.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
pub(crate) struct Paged<T: serde::Serialize> {
    vault: String,
    operation: String,
    success: bool,
    data: T,
    /// The number of items in this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
    took_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    next_steps: Vec<String>,
    meta: PagedMeta,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct PagedMeta {
    pagination: Page,
    /// Anything else the tool reports about the call.
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

impl<T: serde::Serialize> StandardResponse<T> {
    /// Create a new standard response (accepts `Into<String>` for flexibility)
    pub fn new(vault: impl Into<String>, operation: impl Into<String>, data: T) -> Self {
        Self {
            vault: vault.into(),
            operation: operation.into(),
            success: true,
            data,
            count: None,
            took_ms: 0,
            warnings: vec![],
            next_steps: vec![],
            meta: serde_json::Map::new(),
        }
    }

    /// Set item count
    pub fn with_count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }

    /// Set operation time
    pub fn with_duration(mut self, ms: u64) -> Self {
        self.took_ms = ms;
        self
    }

    /// Add a warning
    pub fn with_warning(mut self, warning: impl Into<String>) -> Self {
        self.warnings.push(warning.into());
        self
    }

    /// Warn when the vault scan behind this answer did not finish. A reader
    /// that answers from the index passes the freshness gate first, and a
    /// scan that fails there is otherwise only logged, so the answer could
    /// be missing notes it could not see without saying so.
    pub(crate) fn with_observation_warning(self, manager: &VaultManager) -> Self {
        match manager.observation_problem() {
            Some(problem) => self.with_warning(format!(
                "This answer may be incomplete: the last scan of the vault did not finish ({}). \
                 Notes changed outside TurboVault may be missing until a scan completes",
                problem.trim_end_matches('.')
            )),
            None => self,
        }
    }

    /// Add suggested next step
    pub fn with_next_step(mut self, step: impl Into<String>) -> Self {
        self.next_steps.push(step.into());
        self
    }

    /// Add metadata value (forward-looking extensibility)
    pub fn with_meta(mut self, key: impl Into<String>, value: serde_json::Value) -> Self {
        self.meta.insert(key.into(), value);
        self
    }

    /// Set success flag
    pub fn with_success(mut self, success: bool) -> Self {
        self.success = success;
        self
    }

    /// Record which page of a longer list `data` is: `count` becomes the
    /// number returned, `meta.pagination` says where it sits in the whole,
    /// and a cut list gets a warning naming the offset to continue from, or
    /// saying that it can't be paged any further.
    fn with_page(mut self, page: Page) -> Self {
        self.count = Some(page.returned);
        let of = page
            .total
            .map_or_else(String::new, |total| format!(" of {total}"));
        if let Some(next) = page.next_offset {
            self.warnings.push(format!(
                "Showing {}{of}. Call again with offset {next} for more",
                page.returned
            ));
        } else if page.truncated {
            self.warnings.push(format!(
                "Showing {}{of}. The list goes on, but it can't be paged past offset \
                 {MAX_RANKED_OFFSET}: narrow the request to see the rest",
                page.returned
            ));
        }
        self.meta
            .insert("pagination".to_string(), serde_json::json!(page));
        self
    }

    /// Shorthand for serializing to JSON with consistent error handling
    pub fn to_json(self) -> McpResult<serde_json::Value> {
        serde_json::to_value(self).map_err(|e| McpError::internal(e.to_string()))
    }

    /// The response as a tool's result: see [`ToolOutput`].
    pub fn to_output(self) -> McpResult<ToolOutput> {
        self.to_json().map(ToolOutput)
    }

    /// Add multiple next steps at once (reduces boilerplate)
    pub fn with_next_steps(mut self, steps: &[&str]) -> Self {
        for step in steps {
            self.next_steps.push(step.to_string());
        }
        self
    }

    /// Add common next step pattern for read operations
    pub fn with_read_next_steps(self) -> Self {
        self.with_next_steps(&["write_note", "get_links"])
    }

    /// Add common next step pattern for write operations
    pub fn with_write_next_steps(self) -> Self {
        self.with_next_steps(&["read_note", "query_metadata"])
    }

    /// Add common next step pattern for search operations
    pub fn with_search_next_steps(self) -> Self {
        self.with_next_steps(&["search", "find_similar"])
    }

    /// Add common next step pattern for analysis operations
    pub fn with_analysis_next_steps(self) -> Self {
        self.with_next_steps(&["vault_health", "graph_report"])
    }
}

/// A long tool call's progress through its stages, reported to a client
/// that sent a progress token, and the points where a client's cancellation
/// is honoured.
///
/// Cancellation is checked only at the start of a stage that has not changed
/// anything yet, so a cancelled call either did nothing or finished; a stage
/// that writes is announced with [`Stages::report`], which never stops.
pub(super) struct Stages<'a> {
    ctx: &'a CallToolContext,
    total: f64,
    done: f64,
}

impl<'a> Stages<'a> {
    /// A call of `total` stages.
    pub(super) fn new(ctx: &'a CallToolContext, total: usize) -> Self {
        Self {
            ctx,
            total: total as f64,
            done: 0.0,
        }
    }

    /// Begin the next stage, or stop if the client cancelled the call.
    pub(super) async fn next(&mut self, message: &str) -> McpResult<()> {
        if self.ctx.base.cancellation.is_cancelled() {
            return Err(unavailable(
                "The client cancelled the call before it changed anything",
            ));
        }
        self.report(message).await;
        Ok(())
    }

    /// Begin the next stage without stopping for a cancellation, for a stage
    /// that follows a change already made.
    pub(super) async fn report(&mut self, message: &str) {
        // Progress is optional; a client that didn't ask for it gets none.
        self.ctx
            .progress
            .report(self.done, Some(self.total), Some(message))
            .await;
        self.done += 1.0;
    }

    /// Every stage is done.
    pub(super) async fn finish(self) {
        self.ctx
            .progress
            .report(self.total, Some(self.total), Some("Done"))
            .await;
    }
}

/// The most notes a confirmation prompt names. A call that would replace or
/// remove more is refused when the user would be asked
/// ([`CoreToolHandler::confirm_paths`]).
pub(crate) const MAX_CONFIRMED_PATHS: usize = 50;

/// Shared implementation handler used by the focused provider facade.
#[derive(Clone)]
pub(super) struct CoreToolHandler {
    multi_vault_mgr: Arc<MultiVaultManager>,
    /// What this server holds for each vault in use, keyed by vault name:
    /// its manager, audit state and Git lock registry. One entry per vault,
    /// so removing a vault drops all of it at once (see [`Self::evict_vault`]).
    runtimes: Arc<RwLock<HashMap<String, VaultRuntime>>>,
    /// Cache for persisting vault state across server restarts (project-aware)
    persistent_cache: Arc<RwLock<Option<turbovault_core::cache::VaultCache>>>,
    /// Similarity engines per vault (keyed by vault name, lazy-initialized).
    /// Kept apart from [`VaultRuntime`]: the vault's change listener holds
    /// these slots, and it must never hold the manager, or the two would
    /// keep each other alive.
    similarity_engines: Arc<EngineSlots<SimilarityEngine>>,
    /// Search engines per vault, apart from [`VaultRuntime`] for the same
    /// reason as `similarity_engines`.
    search_engines: Arc<EngineSlots<SearchEngine>>,
    /// GWS.13 active fanouts, keyed by **base vault name**
    /// (the original vault, NOT the auto-registered fanout vault). At most
    /// one active fanout per base vault: `fanout` (action `begin`) errors loudly
    /// on a second concurrent attempt.
    active_fanouts: Arc<RwLock<HashMap<String, ActiveFanoutRecord>>>,
    /// Where observed vault changes are reported.
    ///
    /// Installed once during server assembly (before any provider clones this
    /// handler) and shared by every clone, so the write paths do not need to
    /// know whether a consumer exists. `None` until installed, and no sink at
    /// all when the server is built without the plugin boundary.
    event_sink: Arc<std::sync::OnceLock<Arc<dyn VaultEventSink>>>,
    /// Which directories `add_vault` may register. Set
    /// once at startup from `--allowed-vault-roots` and the transport, and
    /// shared by every clone.
    vault_root_policy: Arc<std::sync::RwLock<VaultRootPolicy>>,
    /// Notes published as MCP resources, and the sessions subscribed to them
    /// or listing them. Fed by every vault's change listener.
    resource_hub: Arc<note_resources::ResourceHub>,
    /// A task checking subscribed vaults for outside edits is running.
    subscription_sweep: Arc<std::sync::atomic::AtomicBool>,
    /// Ask the user before a destructive call, when the client can ask.
    confirm_destructive: Arc<std::sync::atomic::AtomicBool>,
    /// The vaults the operator configured with `--vault` or the config
    /// file. They are registered from the configuration on every start, so
    /// they are never saved to the registry, which keeps only the vaults
    /// added at runtime.
    configured_vaults: Arc<std::sync::RwLock<std::collections::HashSet<String>>>,
    /// Notes are listed and served as resources. Off when the client may not
    /// call read_note, since a resource read is the same read.
    serve_note_resources: Arc<std::sync::atomic::AtomicBool>,
}

tokio::task_local! {
    /// The vault a tool call works on, for the length of that call: the one
    /// it named in its `vault` argument, or the vault that was active when
    /// it began. Every vault-scoped tool resolves its vault through
    /// `get_active_vault_name`, which answers with this when it's set.
    static REQUESTED_VAULT: String;
}

/// Run `call` against `vault_name`, whatever the active vault is or becomes
/// meanwhile. The server's active vault is untouched, so concurrent calls
/// naming different vaults don't disturb each other or anyone relying on the
/// active one.
pub(super) async fn in_requested_vault<F: std::future::Future>(
    vault_name: String,
    call: F,
) -> F::Output {
    REQUESTED_VAULT.scope(vault_name, call).await
}

/// What the server holds for one vault. Each part is filled when first
/// needed: the Git lock registry can be wanted before the vault's manager
/// is built (cleaning up an orphaned fanout), and the audit state attaches
/// while the manager is built.
#[derive(Default, Clone)]
struct VaultRuntime {
    manager: Option<Arc<VaultManager>>,
    audit_log: Option<Arc<AuditLog>>,
    snapshot_store: Option<Arc<SnapshotStore>>,
    /// The Git substrate's commit locks. `VaultRepo` itself is `!Sync`
    /// (libgit2 raw pointers), so the lock registry, which is `Send + Sync`,
    /// is what's kept, and a fresh `VaultRepo` opens per call through
    /// `open_with_locks(...)`. Every in-process caller serializes on one
    /// commit-section mutex per worktree at trivial open cost.
    git_locks: Option<Arc<CommitLocks>>,
}

/// One row of `ObsidianMcpServer.active_fanouts`.
#[derive(Debug, Clone)]
struct ActiveFanoutRecord {
    fanout_id: String,
    info: FanoutInfo,
    /// Auto-registered transient vault name (e.g. `<base>-fanout-<fanout_id>`)
    /// that subagents `set_active_vault` to during the fanout.
    fanout_vault_name: String,
}

/// Shared setup for the `write_note` operation, which is implemented at two
/// provider boundaries — the MCP handler and the plugin `VaultHost`. Bundling
/// active-vault selection + commit-message resolution here keeps both from
/// re-deriving it.
pub(super) struct CompleteNoteWrite {
    pub(super) vault_name: String,
    pub(super) manager: Arc<VaultManager>,
    pub(super) message: String,
}

impl CoreToolHandler {
    /// Create a new server instance (vault-agnostic - no vault required at startup)
    pub(crate) fn new() -> Result<Self> {
        Self::with_config(ServerConfig::default())
    }

    /// Like [`Self::new`], with `config` as the base every vault manager is
    /// built from (a profile's [`turbovault_core::ConfigProfile::create_config`]).
    /// Its `vaults` are ignored; vaults are registered at runtime.
    pub(crate) fn with_config(mut config: ServerConfig) -> Result<Self> {
        config.vaults.clear();
        let mgr = MultiVaultManager::empty(config)?;
        Ok(Self {
            multi_vault_mgr: Arc::new(mgr),
            runtimes: Arc::new(RwLock::new(HashMap::new())),
            persistent_cache: Arc::new(RwLock::new(None)),
            similarity_engines: Arc::default(),
            search_engines: Arc::default(),
            active_fanouts: Arc::new(RwLock::new(HashMap::new())),
            event_sink: Arc::new(std::sync::OnceLock::new()),
            vault_root_policy: Arc::new(std::sync::RwLock::new(VaultRootPolicy::anywhere())),
            resource_hub: Arc::default(),
            subscription_sweep: Arc::default(),
            confirm_destructive: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            configured_vaults: Arc::default(),
            serve_note_resources: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        })
    }

    /// Restrict which directories `add_vault` accept.
    pub(crate) fn set_vault_root_policy(&self, policy: VaultRootPolicy) {
        *self
            .vault_root_policy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = policy;
    }

    /// The policy `add_vault` check paths against.
    pub(crate) fn vault_root_policy(&self) -> VaultRootPolicy {
        self.vault_root_policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether notes are listed and served as resources. Turn it off when
    /// tool visibility keeps clients from calling read_note.
    pub(crate) fn set_serve_note_resources(&self, enabled: bool) {
        self.serve_note_resources
            .store(enabled, std::sync::atomic::Ordering::Release);
    }

    /// Whether notes are listed and served as resources.
    pub(crate) fn serves_note_resources(&self) -> bool {
        self.serve_note_resources
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether destructive calls ask the user first, through the client's
    /// elicitation support. On by default; a client that can't ask is never
    /// asked either way.
    pub(crate) fn set_confirm_destructive(&self, enabled: bool) {
        self.confirm_destructive
            .store(enabled, std::sync::atomic::Ordering::Release);
    }

    /// Ask the user to confirm `action` before a destructive call goes
    /// ahead, when the client supports form elicitation. A client that
    /// doesn't, or a server with confirmation turned off, goes ahead as the
    /// call's own flags say, exactly as before. A user who declines, or an
    /// answer that can't be had, stops the call with nothing changed.
    pub(super) async fn confirm_destructive(
        &self,
        ctx: &CallToolContext,
        action: String,
    ) -> McpResult<()> {
        if !self.asks_to_confirm(ctx).await {
            return Ok(());
        }
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "confirm": {
                    "type": "boolean",
                    "title": "Go ahead",
                    "description": "Check to go ahead.",
                    "default": false,
                }
            },
            "required": ["confirm"],
        });
        // The key names this question across re-runs of the call: on
        // 2026-07-28 the handler runs again from the top once the answer
        // arrives, possibly on another replica, and finds it by this key.
        let key = format!("confirm-{}", &turbovault_core::compute_hash(&action)[..16]);
        let answer = match ctx
            .client
            .elicit(&key, neutral::ElicitParams::new(action, schema))
            .await
        {
            Ok(answer) => answer,
            // The client is being asked: TurboMCP answers for the call and
            // runs it again with the reply.
            Err(error) if error.is_input_required() => return Err(error),
            Err(error) => {
                return Err(declined(format!(
                    "Couldn't confirm with the user ({}), so nothing was changed",
                    error.message()
                )));
            }
        };
        let confirmed = answer.action == neutral::ElicitAction::Accept
            && answer
                .content
                .get("confirm")
                .and_then(serde_json::Value::as_bool)
                == Some(true);
        if confirmed {
            Ok(())
        } else {
            Err(declined(
                "The user declined, so nothing was changed. Ask them before trying again",
            ))
        }
    }

    /// Check a move's destination before anything is asked or written. A
    /// taken destination is refused unless the caller allowed replacing
    /// what is there (`dest_expected_hash` other than `absent`), and then the
    /// user is asked to confirm. A rename by case, where the destination is
    /// the source's own file under another spelling, is neither.
    pub(super) async fn confirm_move_replacing(
        &self,
        ctx: &CallToolContext,
        manager: &VaultManager,
        vault_name: &str,
        from: &str,
        to: &str,
        dest_expected_hash: Option<&str>,
    ) -> McpResult<()> {
        let taken = manager
            .resolve_path(std::path::Path::new(to))
            .is_ok_and(|resolved| resolved.exists());
        let same_file = || {
            let stored = |path: &str| {
                manager
                    .resolve_path(std::path::Path::new(path))
                    .map(|resolved| manager.file_key(&manager.relative_path(&resolved)))
            };
            matches!((stored(from), stored(to)), (Ok(a), Ok(b)) if a == b)
        };
        if !taken || same_file() {
            return Ok(());
        }
        let what = if turbovault_core::is_note(std::path::Path::new(to)) {
            "note"
        } else {
            "file"
        };
        if !dest_expected_hash.is_some_and(|token| token != "absent") {
            return Err(to_mcp_error(Error::concurrency_error(format!(
                "A {what} is already at '{to}', so nothing was moved. To replace it, pass \
                 dest_expected_hash: its hash from read_note, or \"blind\" to replace it without \
                 checking"
            ))));
        }
        self.confirm_destructive(
            ctx,
            format!(
                "Move `{from}` to `{to}` in the vault `{vault_name}`, replacing the {what} already at `{to}`?"
            ),
        )
        .await
    }

    /// Whether [`Self::confirm_destructive`] would ask the user: confirmation
    /// is on and the client supports form elicitation.
    pub(super) async fn asks_to_confirm(&self, ctx: &CallToolContext) -> bool {
        self.confirm_destructive
            .load(std::sync::atomic::Ordering::Acquire)
            && ctx.client.can_elicit()
    }

    /// Ask the user to confirm a call that replaces or removes the notes at
    /// `paths`, naming every one: `action` turns the named list into the
    /// question. A prompt can't usefully name more than
    /// [`MAX_CONFIRMED_PATHS`], and naming only some let the one that
    /// mattered hide past the cut, so a call over that many is refused when
    /// the user would be asked, with a request to split it.
    pub(super) async fn confirm_paths(
        &self,
        ctx: &CallToolContext,
        paths: &[String],
        action: impl FnOnce(String) -> String,
    ) -> McpResult<()> {
        if paths.is_empty() {
            return Ok(());
        }
        if paths.len() > MAX_CONFIRMED_PATHS && self.asks_to_confirm(ctx).await {
            return Err(McpError::invalid_params(format!(
                "This call would replace or remove {} notes, more than the {MAX_CONFIRMED_PATHS} \
                 a user can be asked to check at once; split it into smaller calls",
                paths.len()
            )));
        }
        let named = paths
            .iter()
            .map(|path| format!("`{path}`"))
            .collect::<Vec<_>>()
            .join(", ");
        self.confirm_destructive(ctx, action(named)).await
    }

    /// Lifecycle tools that check paths against this server's root policy.
    pub(super) fn lifecycle_tools(&self) -> VaultLifecycleTools {
        VaultLifecycleTools::new(self.multi_vault_mgr.clone())
            .with_root_policy(self.vault_root_policy())
    }

    /// Install the sink that observed vault changes are reported to.
    ///
    /// Call before any provider clones this handler. Subsequent calls are
    /// ignored — a server has one change feed for its whole lifetime.
    #[cfg(feature = "plugin-api")]
    pub(super) fn set_event_sink(&self, sink: Arc<dyn VaultEventSink>) {
        let _ = self.event_sink.set(sink);
    }

    /// Initialize the persistent cache (should be called after server creation)
    pub(crate) async fn init_cache(&self) -> Result<()> {
        let cache = turbovault_core::cache::VaultCache::init().await?;
        let mut cache_lock = self.persistent_cache.write().await;
        *cache_lock = Some(cache);
        Ok(())
    }

    /// The vaults saved in the registry, and the vault it remembers as
    /// active (empty if none), read through the same registry handle that
    /// later saves go through. `None` when there is no registry.
    pub(crate) async fn load_saved_vaults(&self) -> Option<Result<(Vec<VaultConfig>, String)>> {
        let cache = self.persistent_cache.read().await;
        let cache = cache.as_ref()?;
        tracing::info!(
            "Vault registry for project {} at {}",
            cache.project_id(),
            cache.project_cache_dir().display()
        );
        Some(
            async {
                let vaults = cache.load_vaults().await?;
                let active = cache.load_metadata().await?.active_vault;
                Ok((vaults, active))
            }
            .await,
        )
    }

    /// Record which vaults came from `--vault` and the config file, so they
    /// are never saved to the registry.
    pub(crate) fn set_configured_vaults(&self, names: impl IntoIterator<Item = String>) {
        *self
            .configured_vaults
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = names.into_iter().collect();
    }

    /// Whether `name` is a vault from `--vault` or the config file.
    fn is_configured_vault(&self, name: &str) -> bool {
        self.configured_vaults
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(name)
    }

    /// Get the multi-vault manager
    pub(crate) fn multi_vault(&self) -> Arc<MultiVaultManager> {
        self.multi_vault_mgr.clone()
    }

    /// turbovault-z5c: lift the `add_vault` MCP tool's auto-init logic
    /// to a public method so the CLI `--init` flag can actually
    /// initialize registered vaults at startup. Walks every registered
    /// vault, constructs its VaultManager (scans files + builds link
    /// graph), and caches it. Errors on the first failure.
    pub(crate) async fn initialize_registered_vaults(&self) -> Result<()> {
        let vaults = self
            .multi_vault_mgr
            .list_vaults()
            .await
            .map_err(|e| Error::config_error(format!("list_vaults: {}", e)))?;
        for vault_info in vaults {
            let name = vault_info.name.clone();
            // Skip if already cached (idempotent for sequential calls).
            if self.cached_manager(&name).await.is_some() {
                continue;
            }
            self.activate_vault_manager(&name)
                .await
                .map_err(|e| Error::config_error(e.to_string()))?;
            tracing::info!("Initialized vault '{}' (--init)", name);
        }
        Ok(())
    }

    /// Save the vaults added at runtime, and the active vault, to the
    /// registry. A vault from `--vault` or the config file is not saved:
    /// the configuration registers it on every start. A fanout's transient
    /// vault is not saved either: it is gone once the fanout ends, and a
    /// restored one would point at a scratch worktree that no longer exists.
    /// While one is active, its base vault is saved as the active vault
    /// instead.
    async fn persist_vault_state(&self) -> Result<()> {
        if let Some(cache) = self.persistent_cache.read().await.as_ref() {
            let fanouts = self.active_fanouts.read().await;
            let base_of = |name: &str| {
                fanouts
                    .iter()
                    .find(|(_, record)| record.fanout_vault_name == name)
                    .map(|(base, _)| base.clone())
            };
            let vault_configs: Vec<_> = self
                .multi_vault_mgr
                .list_vaults()
                .await?
                .into_iter()
                .filter(|vault| {
                    base_of(&vault.name).is_none() && !self.is_configured_vault(&vault.name)
                })
                .map(|vault| vault.config)
                .collect();
            let active_vault = self.multi_vault_mgr.get_active_vault().await;
            let active_vault = base_of(&active_vault).unwrap_or(active_vault);

            cache.save_vaults(&vault_configs, &active_vault).await?;
            tracing::debug!("Vault state persisted to cache");
        }
        Ok(())
    }

    /// Drop a removed vault from the cache. Saving the remaining vaults
    /// would not do it, since a save keeps vaults it doesn't list.
    async fn forget_vault_state(&self, name: &str) -> Result<()> {
        if let Some(cache) = self.persistent_cache.read().await.as_ref() {
            let active_vault = self.multi_vault_mgr.get_active_vault().await;
            cache.remove_vault(name, &active_vault).await?;
        }
        Ok(())
    }

    /// turbovault-84k: scan every git-backend vault (or just `vault_filter`
    /// if specified) for `wip-*` worktrees that aren't backed by an entry
    /// in `active_fanouts`. Pure read; never mutates. Used by the startup
    /// warning and the `list_orphan_fanouts` MCP tool.
    pub(crate) async fn scan_orphan_fanouts(
        &self,
        vault_filter: Option<&str>,
    ) -> Result<Vec<OrphanFanoutEntry>> {
        let vaults = self.multi_vault_mgr.list_vaults().await?;
        let active_worktree_names: std::collections::HashSet<String> = {
            let guard = self.active_fanouts.read().await;
            guard
                .values()
                .map(|r| r.info.worktree_name.clone())
                .collect()
        };
        let mut out = Vec::new();
        for entry in vaults {
            let cfg = entry.config.clone();
            if let Some(filter) = vault_filter
                && cfg.name != filter
            {
                continue;
            }
            if !matches!(cfg.write_backend, WriteBackend::Git) {
                continue;
            }
            let locks = self.get_or_init_git_locks(&cfg.name).await;
            let cfg_name = cfg.name.clone();
            let path = cfg.path.clone();
            let active_clone = active_worktree_names.clone();
            let found: Result<Vec<OrphanFanoutEntry>> =
                tokio::task::spawn_blocking(move || -> Result<Vec<OrphanFanoutEntry>> {
                    let repo = VaultRepo::open_with_locks(&path, locks)
                        .map_err(|e| anyhow::anyhow!("open vault {}: {}", cfg_name, e))?;
                    Ok(repo
                        .list_orphan_fanouts()
                        .map_err(|e| anyhow::anyhow!("list_orphan_fanouts({}): {}", cfg_name, e))?
                        .into_iter()
                        .filter(|o| !active_clone.contains(&o.worktree_name))
                        .map(|o| OrphanFanoutEntry {
                            vault_name: cfg_name.clone(),
                            worktree_name: o.worktree_name,
                            wip_branch: o.wip_branch,
                            worktree_path: o.worktree_path,
                        })
                        .collect())
                })
                .await
                .map_err(|e| anyhow::anyhow!("scan_orphan_fanouts task: {}", e))?;
            out.extend(found?);
        }
        Ok(out)
    }

    /// Let go of every fanout this process opened, at shutdown. The fanouts
    /// themselves are kept: a session ends when its client closes stdin, so
    /// abandoning them here deleted the work of every fanout open at the end
    /// of a conversation. Each one's worktree and `wip/<id>` branch stay on
    /// disk, `list_orphan_fanouts` lists them in the next session, and the
    /// transient vaults that named them are unregistered.
    pub(crate) async fn shutdown_fanouts_best_effort(&self) {
        let records: Vec<(String, ActiveFanoutRecord)> =
            self.active_fanouts.write().await.drain().collect();
        for (base_vault, record) in records {
            tracing::info!(
                "shutdown: keeping fanout fanout_id={} of vault {} (branch {}, worktree {})",
                record.fanout_id,
                base_vault,
                record.info.wip_branch,
                record.info.worktree_path.display()
            );
            if let Err(e) = self
                .multi_vault_mgr
                .remove_vault(&record.fanout_vault_name)
                .await
            {
                tracing::warn!(
                    "shutdown: failed to deregister fanout vault {}: {}",
                    record.fanout_vault_name,
                    e
                );
            }
        }
    }

    /// turbovault-84k: startup hook — scan + log a warning per orphan
    /// detected. Operator decides whether to clean up (manual `git
    /// worktree remove` / `git branch -D`, or call `list_orphan_fanouts`
    /// MCP tool for inspection).
    pub(crate) async fn log_orphan_fanouts_warnings(&self) {
        match self.scan_orphan_fanouts(None).await {
            Ok(orphans) if orphans.is_empty() => {}
            Ok(orphans) => {
                tracing::warn!(
                    "Startup: detected {} orphan fanout worktree(s). Inspect via list_orphan_fanouts MCP tool; clean up with `git worktree remove <name>` + `git branch -D wip/<id>`.",
                    orphans.len()
                );
                for o in &orphans {
                    tracing::warn!(
                        "  orphan: vault={} worktree={} branch={} path={}",
                        o.vault_name,
                        o.worktree_name,
                        o.wip_branch,
                        o.worktree_path.display()
                    );
                }
            }
            Err(e) => tracing::warn!("Startup orphan fanout scan failed: {}", e),
        }
    }
}

/// turbovault-84k: one fanout artifact found by [`ObsidianMcpServer::
/// scan_orphan_fanouts`]. Wraps the substrate's `OrphanFanout` with the
/// owning vault's name (which the substrate alone can't know).
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct OrphanFanoutEntry {
    /// The vault the fanout belongs to.
    pub vault_name: String,
    /// The worktree's name in the repository.
    pub worktree_name: String,
    /// The branch the fanout commits to.
    pub wip_branch: String,
    /// Where the worktree is checked out.
    pub worktree_path: PathBuf,
}

impl Default for CoreToolHandler {
    fn default() -> Self {
        Self::new().expect("Failed to create default CoreToolHandler")
    }
}

impl CoreToolHandler {
    /// Attach audit state to a newly constructed vault manager, and return it
    /// for the vault's runtime. It is recorded there only when the manager
    /// is published, so a manager that never is leaves nothing behind.
    async fn initialize_audit_for_manager(
        &self,
        vault_name: &str,
        manager: &mut VaultManager,
    ) -> Option<(Arc<AuditLog>, Arc<SnapshotStore>)> {
        let vault_path = manager.vault_path().clone();
        manager.require_direct_audit();
        match AuditLog::new(&vault_path).await {
            Ok(audit_log) => {
                // Kept under the cache root, out of the vault's reach, so a
                // log cut short or replaced in the vault is reported.
                let audit_log = match turbovault_audit::default_anchor_path(&vault_path) {
                    Some(anchor) => audit_log.with_anchor(anchor),
                    None => audit_log,
                };
                let audit_log = Arc::new(audit_log);
                let retention = self
                    .multi_vault_mgr
                    .server_config()
                    .snapshot_retention
                    .clone();
                let snapshot_store = Arc::new(
                    SnapshotStore::new(audit_log.snapshot_dir().to_path_buf())
                        .with_retention(retention)
                        .with_read_limit(manager.read_budget()),
                );
                manager.set_audit_log(audit_log.clone(), snapshot_store.clone());
                // Apply the retention limits when the vault opens, so a
                // process that never writes a snapshot still prunes.
                // In the background, so a large first pass doesn't hold up
                // the vault opening.
                let pruning = Arc::clone(&snapshot_store);
                let vault = vault_name.to_string();
                tokio::spawn(async move {
                    match pruning.prune().await {
                        Ok(0) => {}
                        Ok(pruned) => tracing::info!(
                            "Pruned {pruned} snapshots of vault '{vault}' past its snapshot_retention"
                        ),
                        Err(error) => tracing::warn!("Snapshot retention pass failed: {error}"),
                    }
                });
                Some((audit_log, snapshot_store))
            }
            Err(error) => {
                tracing::warn!(
                    "Failed to initialize audit log for {}: {} (direct writes disabled)",
                    vault_name,
                    error
                );
                None
            }
        }
    }

    /// Get a vault manager for the currently active vault (cached)
    async fn get_active_vault_manager(&self) -> McpResult<Arc<VaultManager>> {
        let vault_name = self.get_active_vault_name().await?;

        if let Some(manager) = self.cached_manager(&vault_name).await {
            return Ok(manager);
        }

        // Not in cache - build, wire and publish it
        self.activate_vault_manager(&vault_name).await
    }

    /// The manager built for `vault_name`, if one has been.
    pub(super) async fn cached_manager(&self, vault_name: &str) -> Option<Arc<VaultManager>> {
        self.runtimes
            .read()
            .await
            .get(vault_name)
            .and_then(|runtime| runtime.manager.clone())
    }

    /// Drop everything held for `vault_name`: its manager, audit state, Git
    /// locks, search and similarity engines, and published note resources.
    async fn evict_vault(&self, vault_name: &str) {
        self.runtimes.write().await.remove(vault_name);
        self.search_engines.remove(vault_name);
        self.similarity_engines.remove(vault_name);
        self.resource_hub.forget(vault_name);
    }

    /// `error` with every path under a registered vault written relative to
    /// it, in its message and its `data.path`, as [`Self::polish_error_result`]
    /// does for a tool result. For errors that leave the server some other
    /// way, such as `resources/read`.
    pub(super) async fn relativize_error(&self, error: McpError) -> McpError {
        let roots = self.vault_roots().await;
        let message = relativize_paths(error.message(), &roots);
        let data = error.data().cloned().map(|mut data| {
            if let Some(path) = data.get("path").and_then(serde_json::Value::as_str) {
                data["path"] = serde_json::json!(relativize_paths(path, &roots));
            }
            data
        });
        let error = error.with_message(message);
        match data {
            Some(data) => error.with_data(data),
            None => error,
        }
    }

    /// Finish a failed tool result for the model that reads it. A path under
    /// a registered vault is written relative to it, so no absolute server
    /// path leaves the server, and a note that was not found gets up to
    /// three close matches from the call's vault. Other results pass through.
    async fn polish_error_result(
        &self,
        mut result: neutral::CallToolResult,
    ) -> neutral::CallToolResult {
        if !result.is_error {
            return result;
        }
        let roots = self.vault_roots().await;
        let prefix = result
            .meta
            .get(turbomcp::meta::keys::ERROR_KIND)
            .and_then(serde_json::Value::as_str)
            .and_then(error_text_prefix);
        for (index, content) in result.content.iter_mut().enumerate() {
            if let neutral::Content::Text { text, .. } = content {
                // The model reads the message as TurboVault wrote it,
                // without the kind turbomcp puts ahead of it: the kind is in
                // `_meta` already.
                let message = match prefix {
                    Some(prefix) if index == 0 => text.strip_prefix(prefix).unwrap_or(text),
                    _ => text.as_str(),
                };
                *text = plain_type_names(&relativize_paths(message, &roots));
            }
        }

        let Some(data) = result.meta.get_mut(turbomcp::meta::keys::ERROR_DATA) else {
            return result;
        };
        // A not-found error names what was missing as its `uri` too.
        if let Some(uri) = data.get("uri").and_then(serde_json::Value::as_str) {
            data["uri"] = serde_json::json!(relativize_paths(uri, &roots));
        }
        let Some(path) = data
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(|path| relativize_paths(path, &roots))
        else {
            return result;
        };
        data["path"] = serde_json::json!(path);
        if data["category"] != "not_found" {
            return result;
        }
        let suggestions = self.closest_note_paths(&path).await;
        if suggestions.is_empty() {
            return result;
        }
        data["suggestions"] = serde_json::json!(suggestions);
        if let Some(neutral::Content::Text { text, .. }) = result.content.first_mut() {
            *text = format!("{text}. Did you mean: {}?", suggestions.join(", "));
        }
        result
    }

    /// Write a successful result's text block as compact JSON. TurboMCP
    /// renders a JSON result twice, as `structuredContent` and as a
    /// pretty-printed text copy for clients that read only the text; the
    /// indentation is a third or more of that copy's tokens and tells a
    /// model nothing. `structuredContent` is left exactly as it was.
    fn compact_json_text(mut result: neutral::CallToolResult) -> neutral::CallToolResult {
        if result.is_error {
            return result;
        }
        let Some(structured) = result.structured_content.as_ref() else {
            return result;
        };
        if let [neutral::Content::Text { text, .. }] = result.content.as_mut_slice()
            && let Ok(compact) = serde_json::to_string(structured)
        {
            *text = compact;
        }
        result
    }

    /// Every registered vault's root, as configured and as it resolves.
    async fn vault_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        for vault in self.multi_vault_mgr.list_vaults().await.unwrap_or_default() {
            if let Ok(real) = vault.path.canonicalize()
                && real != vault.path
            {
                roots.push(real);
            }
            roots.push(vault.path);
        }
        roots
    }

    /// Up to three notes in the call's vault whose names are closest to
    /// `missing`, for a not-found error.
    async fn closest_note_paths(&self, missing: &str) -> Vec<String> {
        let Ok(manager) = self.get_active_vault_manager().await else {
            return Vec::new();
        };
        let Ok(files) = manager.scan_vault().await else {
            return Vec::new();
        };
        let candidates: Vec<String> = files
            .iter()
            .map(|file| manager.relative_path(file))
            .collect();
        closest_paths(missing, &candidates, 3)
    }

    /// turbovault-qae.5.5: THE activation path — the ONE place that builds a
    /// `VaultManager` and publishes it into `vault_managers`.
    ///
    /// Build → audit → initialize → wire → publish is a single operation, so a
    /// caller cannot publish an unwired manager: it never gets its hands on a
    /// manager that is not already wired and cached. That is the structural
    /// form of the bite-3a (turbovault-qae.5.3) fix, which was previously a
    /// three-step dance open-coded at every insert site — a git-backend manager
    /// cached before its reindex machinery was wired makes
    /// `get_active_vault_manager` cache-hit the unwired manager forever, and
    /// search staleness never closes. Every new call site gets the wiring for
    /// free; there is no site left that could forget it.
    async fn activate_vault_manager(&self, vault_name: &str) -> McpResult<Arc<VaultManager>> {
        let registered = self
            .multi_vault_mgr
            .get_vault_config(vault_name)
            .await
            .map_err(to_mcp_error)?;

        let mut server_config = self.multi_vault_mgr.server_config().clone();
        let mut vault_config = registered.clone();
        vault_config.is_default = true; // Mark as default so VaultManager::new() can find it
        server_config.vaults = vec![vault_config];

        let mut manager = VaultManager::new(server_config).map_err(|e| {
            McpError::internal(format!(
                "Failed to create vault manager for '{vault_name}': {e}"
            ))
        })?;

        // Audit state attaches through `&mut` — it has to land between `new()`
        // and the `Arc`, which is exactly what used to force each call site
        // into its own multi-step publish. Owning the whole sequence here is
        // what resolves it.
        let audit = self
            .initialize_audit_for_manager(vault_name, &mut manager)
            .await;

        // Initialize vault (scan files and build link graph) on first access
        manager.initialize().await.map_err(|e| {
            McpError::internal(format!("Failed to initialize vault '{vault_name}': {e}"))
        })?;

        let manager = Arc::new(manager);

        // M4c (bite 3a, turbovault-qae.5.3): wire the manager-owned reindex
        // tasks + change-listener (git vaults; no-op on Direct) BEFORE
        // publishing to the cache, so no concurrent first-access caller can
        // cache-hit and observe an unwired manager. If we lose the
        // double-check race below, our wired manager is dropped and its `Drop`
        // aborts the tasks it started.
        // Renamed from `wire_manager_reindex`: with the freshness gate this
        // wires the change-listener that feeds search, similarity and the
        // plugin feed, not only the git reindex drainer.
        self.wire_manager_indexes(vault_name, &manager).await;

        // Publish — double-check to handle concurrent initialization races
        let mut runtimes = self.runtimes.write().await;
        // The vault may have been removed while it was being opened, and
        // perhaps registered again at another folder. A manager published for
        // the registration that's gone would serve the old folder under the
        // name for as long as the server runs. `remove_vault` unregisters
        // before it evicts, so checking under the runtimes lock is enough: a
        // removal either shows here or evicts what is published.
        if self
            .multi_vault_mgr
            .get_vault_config(vault_name)
            .await
            .ok()
            .as_ref()
            != Some(&registered)
        {
            if runtimes
                .get(vault_name)
                .is_none_or(|runtime| runtime.manager.is_none())
            {
                self.resource_hub.forget(vault_name);
            }
            return Err(unavailable(format!(
                "The vault '{vault_name}' was removed or registered again while it was being \
                 opened. Call list_vaults to see the vaults there are now"
            )));
        }
        let runtime = runtimes.entry(vault_name.to_string()).or_default();
        // Another task may have activated between our read-check and here; first writer wins
        if let Some(existing) = &runtime.manager {
            return Ok(existing.clone());
        }
        runtime.manager = Some(manager.clone());
        if let Some((audit_log, snapshot_store)) = audit {
            runtime.audit_log = Some(audit_log);
            runtime.snapshot_store = Some(snapshot_store);
        }

        Ok(manager)
    }

    /// Wiring for a freshly-built manager: register the R7 change-listener that
    /// feeds THIS server's tantivy + similarity engines and the plugin change
    /// feed, and on a git vault start the manager's own reindex tasks (drainer +
    /// HEAD-ref listener).
    ///
    /// The listener is registered on **every** backend. It used to be git-only,
    /// on the reasoning that only a commit could change the vault behind our
    /// back, and that was never true: an Obsidian save does not commit, and a
    /// Direct vault has no commits at all. The manager's freshness sweep reports
    /// through this same listener, so registering it everywhere is what lets an
    /// external edit reach the search index and the plugin feed regardless of
    /// which backend the vault is on. write-substrate-layering M4e deleted the
    /// server's own duplicate reindex machinery (the old `GitFileTools` path),
    /// so this is the ONLY such wiring.
    async fn wire_manager_indexes(&self, vault_name: &str, manager: &Arc<VaultManager>) {
        // Register the R7 change-listener BEFORE starting the drainer, so a
        // drain pass can't fire into an unset listener. The listener captures
        // ONLY the search + similarity engine maps — NOT a whole `self` clone,
        // which would hold `vault_managers` → the `Arc<VaultManager>` → this
        // listener: a reference cycle that defeats the manager's `Drop`-based
        // task teardown (the manager would never drop absent an explicit
        // `remove_vault`, undoing the `Weak<Self>` care the tasks take), and
        // which would also let this listener re-enter the freshness gate that
        // awaits it. Those two maps never hold the manager, so neither is
        // possible; search / similarity stay ABOVE the vault layer — the
        // manager only invokes this callback (R2 dependency inversion).
        let search_engines = Arc::clone(&self.search_engines);
        let similarity_engines = Arc::clone(&self.similarity_engines);
        // Publish the vault's notes as resources before the listener can
        // report a change to them. The hub holds no manager either.
        let resource_hub = Arc::clone(&self.resource_hub);
        resource_hub.seed(
            vault_name,
            manager
                .cached_notes()
                .await
                .iter()
                .map(|note| manager.relative_path(&note.path)),
        );
        // The sink holds only the hook bus, never a manager, so capturing it
        // does not reintroduce the reference cycle the maps above avoid.
        #[cfg(feature = "plugin-api")]
        let event_sink = Arc::clone(&self.event_sink);
        let name = vault_name.to_string();
        let listener: ChangeListener =
            Arc::new(move |changed: Vec<(String, bool, CommitOrigin)>| {
                // Announce the changes this process did not make. A local write was
                // already reported at the write site, with the attribution only
                // that site knows; reporting it again here would double-report
                // every mutation TurboVault performs.
                #[cfg(feature = "plugin-api")]
                if let Some(sink) = event_sink.get() {
                    for (path, present, origin) in &changed {
                        if !matches!(origin, CommitOrigin::External) {
                            continue;
                        }
                        // Neither a commit diff nor a freshness sweep says
                        // whether a path existed before, only whether it is
                        // there now, so an external creation arrives as
                        // `Modified`. Consumers that maintain derived state
                        // treat the two identically.
                        let change = if *present {
                            VaultChange::Modified { path: path.clone() }
                        } else {
                            VaultChange::Deleted { path: path.clone() }
                        };
                        sink.publish(&name, change, None, WriteAttribution::default());
                    }
                }
                let changed: Vec<(String, bool)> = changed
                    .into_iter()
                    .map(|(path, present, _)| (path, present))
                    .collect();
                // Every change, this process's or another editor's, is news
                // to a subscriber.
                resource_hub.apply(&name, &changed);
                let search_engines = Arc::clone(&search_engines);
                let similarity_engines = Arc::clone(&similarity_engines);
                let name = name.clone();
                // Handed back rather than spawned: the manager awaits this
                // before its freshness gate returns, so a caller that gated on
                // the link graph cannot then read a search index that is still
                // catching up. Spawning here would leave exactly that gap.
                Box::pin(async move {
                    if changed.is_empty() {
                        return;
                    }
                    // A build in progress keeps the report and applies it
                    // when it publishes, so nothing reported mid-build is lost.
                    if let Some(engine) = search_engines.report(&name, &changed)
                        && let Err(e) = engine.apply_changes(changed.clone()).await
                    {
                        tracing::warn!(
                            "change-listener: search apply failed for '{name}', evicting: {e}"
                        );
                        search_engines.remove(&name);
                    }
                    // The similarity engine takes the same report: only the
                    // changed notes are re-tokenized, never the vault.
                    if let Some(engine) = similarity_engines.report(&name, &changed)
                        && let Err(e) = engine.apply_changes(changed).await
                    {
                        tracing::warn!(
                            "change-listener: similarity apply failed for '{name}', evicting: {e}"
                        );
                        similarity_engines.remove(&name);
                    }
                })
            });
        manager.set_change_listener(listener);

        let is_git = self
            .multi_vault_mgr
            .get_vault_config(vault_name)
            .await
            .map(|c| matches!(c.write_backend, WriteBackend::Git))
            .unwrap_or(false);
        if is_git {
            // Start the background drainer + HEAD-ref listener only after the
            // change-listener is registered. No-op on a Direct vault, which has
            // no queue to drain.
            manager.ensure_reindex_started();
        }
    }

    /// Get audit tools for the active vault
    async fn get_audit_tools(&self) -> McpResult<AuditTools> {
        let vault_name = self.get_active_vault_name().await?;
        // Ensure vault manager exists (triggers audit log creation)
        let manager = self.get_active_vault_manager().await?;

        let runtimes = self.runtimes.read().await;
        let runtime = runtimes.get(&vault_name);
        let audit_log = runtime
            .and_then(|runtime| runtime.audit_log.clone())
            .ok_or_else(|| {
                McpError::internal("Audit log not available for this vault".to_string())
            })?;
        let snapshot_store = runtime
            .and_then(|runtime| runtime.snapshot_store.clone())
            .ok_or_else(|| McpError::internal("Snapshot store not available".to_string()))?;

        Ok(AuditTools::new(audit_log, snapshot_store).with_read_limit(manager.read_budget()))
    }

    /// Get or build search engine for a given vault (cached, lazy-initialized)
    async fn get_search_engine(
        &self,
        vault_name: &str,
        manager: &Arc<VaultManager>,
    ) -> McpResult<Arc<SearchEngine>> {
        // Gate before the cache check, not after, and before the cold build
        // too. Both branches have to reflect the same observation of the vault:
        // a cold build reads disk and is fresh by construction, so skipping the
        // gate there would leave the index ahead of the link graph instead of
        // behind it. Incoherent either way. The manager's change-listener
        // applies whatever moved to the engine below before this returns.
        manager.ensure_fresh().await;

        // One build per vault however many callers arrive at once; the build
        // opens the vault's persisted index and re-indexes what changed since
        // it was written, or indexes the entire vault when there is none.
        let (engine, missed) = self
            .search_engines
            .get_or_build(vault_name, || SearchEngine::for_vault(manager.clone()))
            .await
            .map_err(|e| McpError::internal(format!("Failed to build search engine: {}", e)))?;
        // Notes that changed after the build read them.
        if let Err(e) = engine.apply_changes(missed).await {
            tracing::warn!("search engine for '{vault_name}' missed changes, evicting: {e}");
            self.search_engines.remove(vault_name);
        }
        Ok(engine)
    }

    /// Get or build similarity engine for the active vault
    async fn get_similarity_engine(&self) -> McpResult<Arc<SimilarityEngine>> {
        let vault_name = self.get_active_vault_name().await?;
        let manager = self.get_active_vault_manager().await?;
        // Gated for the same reason as the search engine: an external edit
        // invalidates this cache entry, and only the sweep can notice.
        manager.ensure_fresh().await;

        let (engine, missed) = self
            .similarity_engines
            .get_or_build(&vault_name, || SimilarityEngine::new(manager))
            .await
            .map_err(|e| McpError::internal(format!("Failed to build similarity engine: {}", e)))?;
        // Notes that changed after the build read them.
        if let Err(e) = engine.apply_changes(missed).await {
            tracing::warn!("similarity engine for '{vault_name}' missed changes, evicting: {e}");
            self.similarity_engines.remove(&vault_name);
        }
        Ok(engine)
    }

    /// Look up a registered vault's configuration by name.
    ///
    /// Unlike the active-vault helpers, this answers for a vault the caller
    /// names — which is what any operation scoped to a specific vault needs.
    #[cfg(feature = "plugin-api")]
    async fn vault_config_by_name(&self, vault_name: &str) -> McpResult<VaultConfig> {
        self.multi_vault_mgr
            .get_vault_config(vault_name)
            .await
            .map_err(|e| {
                not_found(
                    vault_name,
                    format!("no vault named {vault_name:?}: {e}. Use list_vaults to see the names"),
                )
            })
    }

    /// `vault_name` if it names a registered vault; otherwise an invalid
    /// params error listing the names there are.
    pub(super) async fn registered_vault(&self, vault_name: &str) -> McpResult<String> {
        if self
            .multi_vault_mgr
            .get_vault_config(vault_name)
            .await
            .is_ok()
        {
            return Ok(vault_name.to_string());
        }
        Err(McpError::invalid_params(format!(
            "no vault named {vault_name:?}. Registered vaults: {}",
            self.registered_vault_names().await
        )))
    }

    /// The registered vaults' names in order, comma-separated, or `none`,
    /// for an error about a vault name that isn't one of them.
    pub(super) async fn registered_vault_names(&self) -> String {
        let mut names: Vec<String> = self
            .multi_vault_mgr
            .list_vaults()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|vault| vault.name)
            .collect();
        names.sort();
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    }

    /// The vault this call works on: the one it named in its `vault`
    /// argument (see [`in_requested_vault`]), or else the active vault.
    async fn get_active_vault_name(&self) -> McpResult<String> {
        if let Ok(vault_name) = REQUESTED_VAULT.try_with(String::clone) {
            return Ok(vault_name);
        }
        let vault_name = self.multi_vault_mgr.get_active_vault().await;
        if vault_name.is_empty() {
            return Err(unavailable(
                "No active vault. Call list_vaults and then set_active_vault, or add_vault to \
                 register one"
                    .to_string(),
            ));
        }
        Ok(vault_name)
    }

    /// The configuration of the vault this call works on: the one it named
    /// in its `vault` argument, or else the active vault. Every decision
    /// that depends on a vault's settings (its write backend, whether it
    /// requires a commit message) reads them here, so a call naming a vault
    /// is never decided by another vault's settings.
    pub(super) async fn call_vault_config(&self) -> McpResult<VaultConfig> {
        let vault_name = self.get_active_vault_name().await?;
        self.multi_vault_mgr
            .get_vault_config(&vault_name)
            .await
            .map_err(to_mcp_error)
    }

    /// Whether the call's vault is on the Git backend with
    /// `git.require_commit_message` set. The direct backend makes no
    /// commits, so it never requires a message.
    async fn active_vault_requires_commit_message(&self) -> bool {
        self.call_vault_config()
            .await
            .map(|c| {
                matches!(c.write_backend, WriteBackend::Git)
                    && c.git
                        .as_ref()
                        .map(|g| g.require_commit_message)
                        .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    /// turbovault-qae.5.2: check-only half of the commit-message gate —
    /// trims/filters the caller-supplied message (whitespace-only counts as
    /// missing) and, when none remains, refuses if the active vault requires
    /// one. Returns `Ok(None)` when no message was given and none is
    /// required, leaving the fallback to the caller. Single-write tools go
    /// through `resolve_commit_message` below; multi-write tools (e.g.
    /// `generate_index`, which can't collapse several auto-derived subjects
    /// into one fallback) call this directly.
    async fn require_commit_message(
        &self,
        commit_message: Option<String>,
    ) -> McpResult<Option<String>> {
        let provided = commit_message
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        match provided {
            Some(m) => Ok(Some(m)),
            None if self.active_vault_requires_commit_message().await => {
                Err(McpError::invalid_params(
                    "this vault requires an explicit commit message (git.require_commit_message = true); pass a non-empty `commit_message` for this operation".to_string(),
                ))
            }
            None => Ok(None),
        }
    }

    /// turbovault-5nn: resolve a mutation's commit subject. A caller-supplied
    /// message (trimmed; whitespace-only counts as missing) always wins. When
    /// none is given, the active vault's `git.require_commit_message` decides:
    /// `true` → refuse loudly so nothing is auto-derived; `false` → use
    /// `fallback` (the historical auto-derived subject).
    async fn resolve_commit_message(
        &self,
        commit_message: Option<String>,
        fallback: impl FnOnce() -> String,
    ) -> McpResult<String> {
        Ok(self
            .require_commit_message(commit_message)
            .await?
            .unwrap_or_else(fallback))
    }

    /// Resolve the shared state for a `write_note` (vault name, manager, commit
    /// message). Paired with [`Self::finish_complete_note_write`].
    async fn prepare_complete_note_write(
        &self,
        path: &str,
        commit_message: Option<String>,
        fallback_operation: &str,
    ) -> McpResult<CompleteNoteWrite> {
        // Resolve the manager first and take the vault name from it, so the
        // whole write sees ONE active-vault snapshot even if `set_active_vault`
        // races on another connection.
        let manager = self.get_active_vault_manager().await?;
        let vault_name = manager.vault_name().to_string();
        let message = self
            .resolve_commit_message(commit_message, || format!("{fallback_operation} {path}"))
            .await?;
        Ok(CompleteNoteWrite {
            vault_name,
            manager,
            message,
        })
    }

    /// Everything a completed mutation owes the rest of the server: report the
    /// change, with the attribution only the write site knows.
    ///
    /// Every write tool ends here. Derived state is not kept here: every write
    /// goes through `VaultManager`, whose change-listener (wired for every
    /// backend in `wire_manager_indexes`) has already applied the change to the
    /// search index and the similarity engine before the write returns. This
    /// used to evict both caches again as well, which threw away the search
    /// index the listener had just updated and made the next search rebuild it
    /// from every note in the vault.
    ///
    /// `vault_name` is the vault that was WRITTEN, which is not necessarily the
    /// active vault by the time this runs — `set_active_vault` may land between
    /// the mutation and the report.
    async fn after_write(
        &self,
        vault_name: &str,
        changes: impl IntoIterator<Item = VaultChange>,
        attribution: WriteAttribution,
    ) {
        let Some(sink) = self.event_sink.get() else {
            // No consumer configured; skip building envelopes nobody reads.
            return;
        };
        for change in changes {
            sink.publish(vault_name, change, None, attribution.clone());
        }
    }

    /// [`Self::after_write`] for a mutation that touched exactly one path.
    async fn after_write_one(
        &self,
        vault_name: &str,
        change: VaultChange,
        attribution: WriteAttribution,
    ) {
        self.after_write(vault_name, [change], attribution).await;
    }

    /// Whether `path` currently exists in `manager`'s vault.
    ///
    /// Used to report a write as a creation or a modification. A failed stat
    /// is reported as "exists" so an unreadable path degrades to the more
    /// conservative `Modified`.
    async fn path_exists(manager: &Arc<VaultManager>, path: &str) -> bool {
        match manager.resolve_path(Path::new(path)) {
            Ok(resolved) => tokio::fs::try_exists(&resolved).await.unwrap_or(true),
            Err(_) => true,
        }
    }

    /// Helper to get both vault name and manager (eliminates 31 repeated preambles)
    /// This is the most common pattern across all tools
    async fn get_vault_pair(&self) -> McpResult<(String, Arc<VaultManager>)> {
        let vault_name = self.get_active_vault_name().await?;
        let manager = self.get_active_vault_manager().await?;
        Ok((vault_name, manager))
    }
    // ==================== Test support (turbovault-6fo.18) ====================
    //
    // Public wrappers that expose internals the e2e tests need to drive
    // the substrate as a real MCP handler would. These mirror the
    // private helpers; suffixed `_test` to discourage production use.

    /// Test-only: expose the active vault's `VaultManager` so e2e tests
    /// can read the link graph after a substrate write.
    pub(crate) async fn get_active_vault_manager_test(&self) -> McpResult<Arc<VaultManager>> {
        self.get_active_vault_manager().await
    }

    /// Run the active vault's freshness gate, if there is one.
    ///
    /// Best effort on purpose. A request with no active vault, or one whose
    /// vault cannot be opened, is about to fail on its own terms with a better
    /// message than anything this could produce, and refusing to reconcile is
    /// not a reason to refuse the request.
    #[cfg(feature = "plugin-api")]
    pub(crate) async fn ensure_active_vault_fresh(&self) {
        if let Ok(manager) = self.get_active_vault_manager().await {
            manager.ensure_fresh().await;
        }
    }

    /// turbovault-5nn test-only: resolve a commit subject through the same
    /// require_commit_message gate the mutation tools use (eager `fallback`).
    pub(crate) async fn resolve_commit_message_test(
        &self,
        commit_message: Option<String>,
        fallback: String,
    ) -> McpResult<String> {
        self.resolve_commit_message(commit_message, || fallback)
            .await
    }

    /// Test-only: check whether a `CommitLocks` registry is cached for
    /// `vault_name`. Used by turbovault-1ne cleanup tests.
    pub(crate) async fn has_git_locks_test(&self, vault_name: &str) -> bool {
        self.runtimes
            .read()
            .await
            .get(vault_name)
            .is_some_and(|runtime| runtime.git_locks.is_some())
    }

    /// Test-only: whether anything is still held for `vault_name`: a
    /// manager, audit state, Git locks or an engine.
    pub(crate) async fn holds_vault_state_test(&self, vault_name: &str) -> bool {
        self.runtimes.read().await.contains_key(vault_name)
            || self.search_engines.ready(vault_name).is_some()
            || self.similarity_engines.ready(vault_name).is_some()
    }

    /// Test-only: invoke the `remove_vault` MCP tool from integration
    /// tests. Used by turbovault-1ne tests.
    pub(crate) async fn remove_vault_test(&self, name: &str) -> McpResult<serde_json::Value> {
        self.remove_vault_with_cleanup(name).await
    }

    async fn remove_vault_with_cleanup(&self, name: &str) -> McpResult<serde_json::Value> {
        {
            let fanouts = self.active_fanouts.read().await;
            if let Some(record) = fanouts.get(name) {
                return Err(McpError::invalid_params(format!(
                    "vault {name} has an active fanout (fanout_id={}); call fanout with action `abandon` first",
                    record.fanout_id
                )));
            }
            if let Some(record) = fanouts
                .values()
                .find(|record| record.fanout_vault_name == name)
            {
                return Err(McpError::invalid_params(format!(
                    "vault {name} is a fanout worktree (fanout_id={}); call fanout with action `abandon` from the base vault first",
                    record.fanout_id
                )));
            }
        }

        let was_active = self.multi_vault_mgr.get_active_vault().await == name;
        VaultLifecycleTools::new(self.multi_vault_mgr.clone())
            .remove_vault(name)
            .await
            .map_err(to_mcp_error)?;
        let active_vault =
            Some(self.multi_vault_mgr.get_active_vault().await).filter(|active| !active.is_empty());
        self.evict_vault(name).await;
        // Added again later, under this name, it is a runtime vault.
        self.configured_vaults
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(name);

        if let Err(error) = self.forget_vault_state(name).await {
            tracing::warn!("Failed to persist vault state after removal: {error}");
        }
        let mut response = StandardResponse::new(
            name,
            "remove_vault",
            RemovedVaultPayload {
                status: "removed",
                active_vault: active_vault.clone(),
            },
        )
        .with_next_step("list_vaults");
        if was_active {
            response = response.with_warning(match &active_vault {
                Some(active) => format!(
                    "'{name}' was the active vault, so '{active}' is active now. Call \
                     set_active_vault to choose another"
                ),
                None => format!(
                    "'{name}' was the active vault and no vault is left, so none is active. Call \
                     add_vault to register one"
                ),
            });
        }
        response.to_json()
    }

    /// Test-only: expose the lazy `CommitLocks` initializer for tests
    /// that need to drive substrate operations against the same lock
    /// registry the server uses. Used by turbovault-1ne tests.
    pub(crate) async fn get_or_init_git_locks_test(&self, vault_name: &str) -> Arc<CommitLocks> {
        self.get_or_init_git_locks(vault_name).await
    }

    /// Test-only: install an `active_fanouts` entry so tests can
    /// observe the remove_vault refusal without driving the full
    /// `fanout` (action `begin`) MCP wire path. Used by turbovault-1ne.
    pub(crate) async fn register_active_fanout_test(
        &self,
        base_vault: &str,
        fanout_id: &str,
        info: FanoutInfo,
        fanout_vault_name: &str,
    ) {
        let rec = ActiveFanoutRecord {
            fanout_id: fanout_id.to_string(),
            info,
            fanout_vault_name: fanout_vault_name.to_string(),
        };
        self.active_fanouts
            .write()
            .await
            .insert(base_vault.to_string(), rec);
    }

    /// Test-only: clear the `active_fanouts` entry for `base_vault`.
    /// Used by turbovault-1ne cleanup.
    pub(crate) async fn clear_active_fanout_test(&self, base_vault: &str) {
        self.active_fanouts.write().await.remove(base_vault);
    }

    /// Compute a content-version token in the call's vault's backend-native
    /// format. Returned by `read_note`'s `hash` field and accepted by
    /// `write_note`/`edit_note`/`delete_note`/`move_note`'s `expected_hash`
    /// param. The token a read RETURNS must be the token CAS ACCEPTS — that
    /// is the contract this helper closes for the git backend.
    ///
    /// - **Direct backend:** 64-char SHA-256 of the working-tree bytes (the
    ///   token `turbovault_vault::compute_hash` has always produced).
    /// - **Git backend:** 40-char hex git blob OID, matching `expect_blob`'s
    ///   tree-side precondition exactly.
    ///
    /// turbovault-6sj / TV-011 (pre-this-fix, `read_note` always returned the
    /// SHA-256, so a round-trip on the git backend failed with
    /// `expected_hash must be a 40-char git blob oid hex`).
    async fn hash_for_active_backend(&self, content: &str) -> McpResult<String> {
        Self::hash_for_backend(self.active_backend().await?, content)
    }

    /// The call's vault's write backend.
    ///
    /// Split out from [`Self::hash_for_active_backend`] so a caller hashing
    /// many notes resolves the backend once instead of re-reading the vault
    /// config per note.
    async fn active_backend(&self) -> McpResult<WriteBackend> {
        Ok(self.call_vault_config().await?.write_backend)
    }

    /// Compute a content-version token in `backend`'s native format.
    fn hash_for_backend(backend: WriteBackend, content: &str) -> McpResult<String> {
        match backend {
            WriteBackend::Direct => Ok(turbovault_vault::compute_hash(content)),
            WriteBackend::Git => VaultRepo::blob_oid_of(content.as_bytes())
                .map(|oid| oid.to_string())
                .map_err(|e| McpError::internal(format!("blob_oid_of failed: {}", e))),
            other => Err(McpError::internal(format!(
                "no content hash for the {} write backend",
                other.name()
            ))),
        }
    }

    async fn get_or_init_git_locks(&self, vault_name: &str) -> Arc<CommitLocks> {
        if let Some(locks) = self
            .runtimes
            .read()
            .await
            .get(vault_name)
            .and_then(|runtime| runtime.git_locks.clone())
        {
            return locks;
        }
        // Checked again under the write lock: two first callers must share
        // one registry, or they'd each serialize only with themselves.
        let mut runtimes = self.runtimes.write().await;
        let runtime = runtimes.entry(vault_name.to_string()).or_default();
        runtime
            .git_locks
            .get_or_insert_with(|| Arc::new(CommitLocks::new()))
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_and_text(error: Error) -> (String, String, serde_json::Value) {
        let result = error_result(&to_mcp_error(error));
        let meta = result.meta.clone();
        (
            meta["io.turbomcp/errorKind"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            result.text_content().unwrap_or_default(),
            meta["io.turbomcp/errorData"].clone(),
        )
    }

    /// The prefixes stripped from error text are the ones turbomcp writes,
    /// so a change there shows up here rather than in what a model reads.
    #[test]
    fn error_text_prefixes_match_turbomcp() {
        let message = "the message";
        for error in [
            McpError::internal(message),
            McpError::invalid_params(message),
            McpError::resource_not_found("x").with_message(message),
            McpError::permission_denied(message),
            McpError::timeout(message),
            McpError::transport(message),
            McpError::unavailable(message),
        ] {
            let prefix = error_text_prefix(error.kind().name())
                .unwrap_or_else(|| panic!("no prefix for {}", error.kind().name()));
            assert_eq!(error.to_string(), format!("{prefix}{message}"));
        }
    }

    #[test]
    fn a_refused_operation_names_allowed_operations() {
        let (kind, text, data) = kind_and_text(Error::operation_not_allowed(
            "vault 'notes' does not allow write (allowed_operations: read)",
        ));
        assert_eq!(kind, "permission_denied");
        assert_eq!(data["category"], "permission_denied");
        assert!(
            text.starts_with("vault 'notes' does not allow write"),
            "{text}"
        );
        assert!(text.contains("allowed_operations setting"), "{text}");
        assert!(!text.contains("Wrapped error"), "{text}");
    }

    /// A vault's own rules refuse with their own next step, and aren't told
    /// to use another vault.
    #[test]
    fn a_rule_of_the_vault_gets_no_allowed_operations_hint() {
        let (kind, text, _) = kind_and_text(Error::operation_not_allowed(
            "raw/a.md can't be changed: it is under `raw`, which this vault keeps immutable \
             (.turbovault.yaml). Write what you need in a note outside `raw` and link to this one",
        ));
        assert_eq!(kind, "permission_denied");
        assert!(!text.contains("allowed_operations"), "{text}");
        assert!(!text.contains("another vault"), "{text}");
    }

    #[test]
    fn a_stale_hash_is_a_conflict_with_a_retry_hint() {
        let (kind, text, data) =
            kind_and_text(Error::concurrency_error("hash mismatch on notes/a.md"));
        assert_eq!(kind, "invalid_params");
        assert_eq!(data["category"], "conflict");
        assert!(text.contains("Read it again"), "{text}");
    }

    /// Each kind of conflict gets its own next step.
    #[test]
    fn a_conflict_hint_fits_the_conflict() {
        let (_, exists, _) = kind_and_text(Error::concurrency_error(
            "File already exists at 'a.md'; expected it to be absent.",
        ));
        assert!(exists.contains("choose another path"), "{exists}");
        assert!(!exists.contains("changed since you read it"), "{exists}");
        assert!(!exists.contains(".."), "{exists}");

        let (_, dirty, _) = kind_and_text(Error::concurrency_error(
            "working-tree path 'a.md' differs from HEAD; commit, restore, or move the local \
             change before retrying",
        ));
        assert!(dirty.contains("Nothing was written"), "{dirty}");
        assert!(!dirty.contains("expected_hash"), "{dirty}");

        let (_, named, _) = kind_and_text(Error::concurrency_error(
            "'a.md' exists. Pass expected_hash to replace it",
        ));
        assert!(
            named.ends_with("Pass expected_hash to replace it"),
            "{named}"
        );
    }

    #[test]
    fn rust_type_names_are_written_plainly() {
        assert_eq!(
            plain_type_names(
                "Invalid parameter 'limit': invalid type: string \"ten\", expected usize"
            ),
            "Invalid parameter 'limit': invalid type: string \"ten\", expected a whole number"
        );
        assert_eq!(
            plain_type_names("invalid type: string \"x\", expected struct Canvas at line 1"),
            "invalid type: string \"x\", expected an object at line 1"
        );
        assert_eq!(
            plain_type_names("expected f64, expected a string, expected u8"),
            "expected a number, expected a string, expected a whole number"
        );
    }

    #[test]
    fn a_fault_in_the_server_stays_internal() {
        let (kind, _, data) = kind_and_text(Error::other(
            "commit abc landed, but writing it to the working tree failed",
        ));
        assert_eq!(kind, "internal");
        assert_eq!(data["category"], "internal");
    }

    #[test]
    fn closest_paths_prefers_the_same_name_in_another_folder() {
        let candidates = [
            "projects/Plan.md".to_string(),
            "Plans.md".to_string(),
            "Plant care.md".to_string(),
            "Unrelated.md".to_string(),
        ];
        assert_eq!(
            closest_paths("Plan.md", &candidates, 3),
            ["projects/Plan.md", "Plans.md"]
        );
        assert!(closest_paths("zzz.md", &candidates, 3).is_empty());
    }

    #[test]
    fn relativize_paths_strips_every_vault_root() {
        let roots = [
            PathBuf::from("/srv/vault"),
            PathBuf::from(r"C:\Vaults\Work"),
        ];
        assert_eq!(
            relativize_paths(
                r"File not found: /srv/vault/notes/a.md and C:\Vaults\Work\b.md",
                &roots
            ),
            r"File not found: notes/a.md and b.md"
        );
    }
}
