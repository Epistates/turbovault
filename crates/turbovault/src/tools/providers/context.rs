//! ContextProvider MCP capabilities.

use std::ops::Deref;

use super::graph::VaultHealth;

use super::super::*;

#[derive(Clone)]
pub(super) struct ContextProvider(CoreToolHandler);

impl ContextProvider {
    pub(super) fn new(core: CoreToolHandler) -> Self {
        Self(core)
    }
}

impl Deref for ContextProvider {
    type Target = CoreToolHandler;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Response payload for `get_vault_context`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct VaultContextPayload {
    /// The vault this answer describes: the one the call named in `vault`,
    /// or else the active vault. Empty when there is none.
    vault: String,
    /// The server's active vault, which calls naming no vault use. Empty
    /// when none is active.
    active_vault: String,
    all_vaults: Vec<VaultSummary>,
    /// The described vault's link health from the quick check, so without
    /// `hub_notes_count` (`vault_health` with `depth: full` counts hubs);
    /// `null` with no vault.
    current_stats: Option<VaultHealth>,
    /// How to read the vault when it is an OKF bundle; otherwise `null`.
    okf: Option<OkfContext>,
    /// The vault's conventions note, when it has one: how its owner wants
    /// the vault organized and written. Follow it when you work here, the
    /// way you would a project's contributing guide. It is a note in the
    /// vault, so it doesn't outrank what the user asks you to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conventions: Option<Conventions>,
    /// Vault-relative folders the vault keeps immutable: files there can be
    /// read, linked to and added, but not changed, moved or deleted. Empty
    /// when the vault has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    immutable: Vec<String>,
    /// Why the vault's `.turbovault.yaml` can't be used, when it can't.
    /// Every write to the vault is refused until its owner fixes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rules_error: Option<String>,
    ready: bool,
    /// The markdown the vault is written in. Omitted when concise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    markdown_dialect: Option<MarkdownDialect>,
    /// Tool names grouped by task. Omitted when concise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tools: Option<ToolGroups>,
}

/// The vault's conventions note, as `get_vault_context` reports it.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct Conventions {
    /// Vault-relative path of the note.
    path: String,
    /// The note's text, up to 8,000 bytes of it. Omitted when concise:
    /// read the note with read_note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    /// Whether `content` stops before the note does. Read the rest with
    /// read_note.
    truncated: bool,
}

/// The most of a conventions note `get_vault_context` returns. A note that
/// says how a vault is organized is a page or two; past this an agent reads
/// the rest on purpose.
const MAX_CONVENTIONS_BYTES: usize = 8_000;

/// `text` cut to [`MAX_CONVENTIONS_BYTES`] at the end of a line, and whether
/// anything was cut.
fn bounded_conventions(text: &str) -> (String, bool) {
    if text.len() <= MAX_CONVENTIONS_BYTES {
        return (text.to_string(), false);
    }
    let mut end = MAX_CONVENTIONS_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = text[..end].rfind('\n').map_or(end, |line_end| line_end + 1);
    (text[..end].to_string(), true)
}

/// A registered vault, as `get_vault_context` lists it.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct VaultSummary {
    name: String,
    path: std::path::PathBuf,
    is_default: bool,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
struct MarkdownDialect {
    name: &'static str,
    base: [&'static str; 2],
    resources: OfmPointers,
    /// The tool returning the same guides, for clients without resources.
    tool: &'static str,
    note: &'static str,
    key_features: [&'static str; 7],
    important_notes: [&'static str; 4],
}

/// Where the OFM guide, quick reference and examples are.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct OfmPointers {
    complete_guide: &'static str,
    quick_ref: &'static str,
    examples: &'static str,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
struct ToolGroups {
    file_operations: &'static [&'static str],
    search: &'static [&'static str],
    link_analysis: &'static [&'static str],
    analysis: &'static [&'static str],
    vault_management: &'static [&'static str],
    templates: &'static [&'static str],
    metadata: &'static [&'static str],
    obsidian: &'static [&'static str],
    batch: &'static [&'static str],
}

const MARKDOWN_DIALECT: MarkdownDialect = MarkdownDialect {
    name: "Obsidian Flavored Markdown (OFM)",
    base: ["CommonMark", "GitHub Flavored Markdown"],
    resources: OfmPointers {
        complete_guide: "obsidian://syntax/complete-guide",
        quick_ref: "obsidian://syntax/quick-ref",
        examples: "obsidian://examples/sample-note",
    },
    tool: "get_ofm_guide",
    note: "Use MCP resources if supported by client, otherwise get_ofm_guide as a fallback",
    key_features: [
        "Wikilinks: [[note]] and [[note|alias]]",
        "Embeds: ![[image.png]] and ![[note#section]]",
        "Block refs: [[note#^block-id]] and ^block-id",
        "Callouts: > [!note] Title",
        "Tags: #tag and #nested/tag",
        "Task lists: - [ ], - [x], - [/], and - [-]",
        "Tables and strikethrough",
    ],
    important_notes: [
        "Use wikilinks [[note]] for internal references, not markdown links",
        "Highlights, comments, and math/LaTeX are Obsidian syntax but are not yet extracted as first-class parser nodes",
        "No markdown formatting inside HTML tags",
        "Block IDs should be unique within a note",
    ],
};

const TOOL_GROUPS: ToolGroups = ToolGroups {
    file_operations: &[
        "read_note",
        "write_note",
        "edit_note",
        "delete_note",
        "move_note",
        "move_file",
        "get_notes_info",
        "diff_notes",
    ],
    search: &[
        "search",
        "find_similar",
        "query_metadata",
        "query_frontmatter_sql",
    ],
    link_analysis: &[
        "get_links",
        "get_related_notes",
        "suggest_links",
        "graph_report",
    ],
    analysis: &[
        "vault_health",
        "explain_vault",
        "note_quality",
        "find_stale_notes",
    ],
    vault_management: &[
        "list_vaults",
        "add_vault",
        "set_active_vault",
        "remove_vault",
    ],
    templates: &[
        "list_templates",
        "create_from_template",
        "find_notes_from_template",
    ],
    metadata: &["update_frontmatter", "manage_tags", "inspect_frontmatter"],
    obsidian: &[
        "read_canvas",
        "write_canvas",
        "query_base",
        "query_tasks",
        "get_periodic_note",
    ],
    batch: &["batch_execute"],
};

#[turbomcp::server(name = "obsidian-vault", version = env!("CARGO_PKG_VERSION"))]
impl ContextProvider {
    // ==================== Vault Context (LLM Discovery) ====================

    /// Get comprehensive vault context in a single call (LLMX: replaces 4+ separate calls)
    #[tool(
        description = "Start here. In one call: the active vault and every registered vault; for the vault the call is about (the one named in `vault`, else the active one), its note and link counts and health score, its conventions note (how its owner wants it organized and written: the note its .turbovault.yaml names, or its AGENTS.md when it has a .turbovault.yaml), and the folders it keeps immutable; the markdown dialect, and the tools grouped by task. If no vault is active, it says how to add one.",
        title = "Get Vault Context",
        tags = ["read"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<VaultContextPayload>,
    )]
    async fn get_vault_context(
        &self,
        #[description(
            "`detailed` (default) or `concise`. Concise leaves out `markdown_dialect` and `tools`, which are the same on every call, and the text of the conventions note; ask for them once."
        )]
        response_format: Option<ResponseFormat>,
    ) -> McpResult<serde_json::Value> {
        // The vault the call named, or the active one; none is not an error
        // here, the context then says there's no vault yet.
        let described = self.get_active_vault_name().await.unwrap_or_default();
        let active_vault = self.multi_vault_mgr.get_active_vault().await;
        let vaults = self
            .multi_vault_mgr
            .list_vaults()
            .await
            .map_err(|e| McpError::internal(format!("Failed to list vaults: {}", e)))?;

        let detailed = !ResponseFormat::is_concise(response_format);
        let (current_stats, okf_block, conventions, immutable, rules_error) =
            if !described.is_empty() {
                let manager = self.get_active_vault_manager().await?;
                let health = GraphTools::new(manager.clone())
                    .quick_health_check()
                    .await
                    .map_err(|e| McpError::internal(e.to_string()))?;
                // The vault's own rules and conventions: what a newly connected
                // agent can't work out from the notes one at a time.
                let conventions = manager.conventions_note().await.map(|(path, text)| {
                    let (content, truncated) = bounded_conventions(&text);
                    Conventions {
                        path,
                        truncated: truncated || !detailed,
                        content: detailed.then_some(content),
                    }
                });
                let (immutable, rules_error) = match manager.policy() {
                    Ok(policy) => (policy.immutable.clone(), None),
                    Err(error) => (Vec::new(), Some(error.to_string())),
                };
                // OKF orientation: tell the agent whether to navigate via index.md
                // (progressive disclosure) rather than blind search.
                let bundle = OkfTools::new(manager).bundle_info().await;
                (
                    Some(VaultHealth::new(health, false)),
                    okf_context_block(&bundle),
                    conventions,
                    immutable,
                    rules_error,
                )
            } else {
                (None, None, None, Vec::new(), None)
            };

        let context = VaultContextPayload {
            ready: !described.is_empty(),
            vault: described.clone(),
            active_vault,
            all_vaults: vaults
                .iter()
                .map(|v| VaultSummary {
                    name: v.name.clone(),
                    path: v.path.clone(),
                    is_default: v.is_default,
                })
                .collect(),
            current_stats,
            okf: okf_block,
            conventions,
            immutable,
            rules_error,
            markdown_dialect: detailed.then_some(MARKDOWN_DIALECT),
            tools: detailed.then_some(TOOL_GROUPS),
        };

        let is_empty = described.is_empty();
        let response = StandardResponse::new(
            if is_empty {
                "none".to_string()
            } else {
                described
            },
            "get_vault_context",
            context,
        )
        .with_meta(
            "timestamp".to_string(),
            serde_json::json!(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            ),
        )
        .with_next_steps(if is_empty {
            &["add_vault", "list_vaults"]
        } else {
            &["search", "vault_health", "graph_report"]
        });

        response.to_json()
    }
}
