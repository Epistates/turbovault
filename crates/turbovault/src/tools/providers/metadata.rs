//! MetadataProvider MCP capabilities.

use std::collections::BTreeMap;
use std::ops::Deref;

use turbovault_tools::NoteInfo;

use super::super::*;
use super::files::MovedPayload;

// The metadata tools build their results as JSON in `MetadataTools`; these
// types are the schemas those results are advertised with, and the output
// schema test holds the two together.

/// What `query_metadata` returns.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct MetadataQueryResult {
    query: String,
    /// How many notes matched, across every page.
    matched: usize,
    /// This page of the matches.
    files: Vec<MetadataMatch>,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct MetadataMatch {
    path: String,
    metadata: serde_json::Map<String, serde_json::Value>,
}

/// What `update_frontmatter` returns.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct FrontmatterUpdate {
    path: String,
    /// `updated`, or `unchanged` when the note already held every value
    /// asked for and nothing was written.
    status: String,
    merge: bool,
    /// The top-level keys that were added or given a new value. Keys whose
    /// value was already the one asked for are not listed.
    keys_set: Vec<String>,
    /// The top-level keys that were removed.
    keys_removed: Vec<String>,
    /// The note's `hash` now, as read_note would report it. The next change
    /// to the note can pass it as `expected_hash` without another read.
    hash: String,
}

/// What `manage_tags` returns: the frontmatter tags the note has afterwards.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct TagsChanged {
    path: String,
    operation: String,
    tags: Vec<String>,
    /// `updated`; `unchanged` when every tag to add was there already or no
    /// tag to remove was, and nothing was written; or `no_frontmatter` for a
    /// remove from a note without any.
    status: String,
    /// The note's `hash` now, as read_note would report it. The next change
    /// to the note can pass it as `expected_hash` without another read.
    hash: String,
}

/// One note as `get_notes_info` reports it.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct NoteDetails {
    #[serde(flatten)]
    info: NoteInfo,
    /// The frontmatter values asked for with `frontmatter_keys`, each `null`
    /// when the note has no such key. Absent unless asked for, and for a note
    /// that doesn't exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frontmatter: Option<BTreeMap<String, serde_json::Value>>,
    /// The note's tags, when asked for with `include_tags`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tags: Option<NoteTags>,
    /// The note's `hash`, as read_note would report it, when asked for with
    /// `include_hash`. Absent for a file that can't be read as a note: one
    /// that isn't text, or is over the size limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
struct NoteTags {
    /// The frontmatter `tags` list.
    frontmatter_tags: Vec<String>,
    /// `#tags` written in the body.
    inline_tags: Vec<String>,
    all_tags: Vec<String>,
}

#[derive(Clone)]
pub(super) struct MetadataProvider(CoreToolHandler);

/// The answer to a frontmatter or tag change that turned out to change
/// nothing, worked out without a commit message on a vault that requires
/// one. The caller's `expected_hash` still holds: a stale one is a conflict,
/// as it is when a message is given. `absent` can only be answered by the
/// write itself, so it still needs the message.
fn answered_without_a_commit(
    unchanged: serde_json::Value,
    precondition: &turbovault_core::Precondition,
    message_required: McpError,
) -> McpResult<serde_json::Value> {
    use turbovault_core::Precondition;
    match precondition {
        Precondition::ExpectBlob(expected) => {
            let actual = unchanged["hash"].as_str().unwrap_or_default();
            if expected != actual {
                return Err(to_mcp_error(turbovault_core::Error::concurrency_error(
                    format!(
                        "File modified since read. Expected hash: {expected}, actual: {actual}. \
                         Re-read the file and try again."
                    ),
                )));
            }
            Ok(unchanged)
        }
        Precondition::ExpectAbsent => Err(message_required),
        Precondition::ExpectExists | Precondition::Blind => Ok(unchanged),
    }
}

impl MetadataProvider {
    pub(super) fn new(core: CoreToolHandler) -> Self {
        Self(core)
    }
}

impl Deref for MetadataProvider {
    type Target = CoreToolHandler;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[turbomcp::server(name = "obsidian-vault", version = env!("CARGO_PKG_VERSION"))]
impl MetadataProvider {
    // ==================== Metadata Operations ====================

    /// Query files by metadata pattern
    #[tool(
        description = "Find notes whose frontmatter matches one simple condition, with each match's frontmatter. For several conditions, joins or sorting use query_frontmatter_sql; to find notes by keyword, tag or a field's text, use search.",
        title = "Query Metadata",
        tags("read", "frontmatter"),
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = Paged<MetadataQueryResult>,
    )]
    async fn query_metadata(
        &self,
        #[description(
            "One condition: `status: \"draft\"` or `priority: 5` (equals; numbers, true/false and ISO dates may be bare), `tags: contains(\"work\")` (a list element, or text inside a text value), `priority > 3` or `due < 2026-12-01` (numbers or dates). Joining conditions with and/or is an error; use query_frontmatter_sql for that."
        )]
        pattern: String,
        #[description("Most notes to return. Default 50, maximum 500.")] limit: Option<usize>,
        #[description(
            "How many matches to skip, for the next page. Default 0; use `meta.pagination.next_offset` from the previous call."
        )]
        offset: Option<usize>,
    ) -> McpResult<ToolOutput> {
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = MetadataTools::new(manager);
        let results = tools.query_metadata(&pattern).await.map_err(to_mcp_error)?;

        let mut result_data =
            serde_json::to_value(&results).map_err(|e| McpError::internal(e.to_string()))?;
        let request = PageRequest::new(offset, limit, DEFAULT_PAGE_SIZE, MAX_REPORT_ITEMS);
        let page = request.slice_field(&mut result_data, "files", false);

        let response = StandardResponse::new(vault_name, "query_metadata", result_data)
            .with_page(page)
            .with_meta("pattern", serde_json::json!(pattern));

        response.to_output()
    }

    /// Update frontmatter of a note without touching content
    #[tool(
        description = "Change a note's YAML frontmatter and leave its body untouched. By default the given keys are merged into the existing frontmatter, and a key set to null is removed; set merge to false to replace the frontmatter entirely. Only the keys that change are rewritten: every other key keeps its text, comments and formatting. For tags, manage_tags adds or removes single tags.",
        title = "Update Frontmatter",
        tags("write", "frontmatter"),
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<FrontmatterUpdate>,
    )]
    async fn update_frontmatter(
        &self,
        #[description(
            "Vault-relative path of the note, including the extension, such as `projects/Plan.md`."
        )]
        path: String,
        #[description(
            "The frontmatter keys and values to write, such as `{\"status\": \"done\", \"tags\": [\"work\"]}`. When merging, a key set to null is removed from the note (`{\"draft\": null}`), a nested object is merged into the one already there, and a list replaces the old list. With merge false, null is written as an empty value."
        )]
        frontmatter: serde_json::Map<String, serde_json::Value>,
        #[description(
            "True (default) to merge these keys into the existing frontmatter, leaving every other key as it is written; false to make the frontmatter exactly these keys, removing the rest."
        )]
        merge: Option<bool>,
        #[description(
            "The note's `hash` from your last read_note of it or write to it; the change is refused if the note changed since. Omit to change whatever is there now."
        )]
        expected_hash: Option<String>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the path."
        )]
        commit_message: Option<String>,
    ) -> McpResult<ToolOutput> {
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = MetadataTools::new(manager);
        let merge = merge.unwrap_or(true);
        // Sentinel-or-oid `expected_hash` (qae.6.4); omitted → the in-place
        // default `ExpectExists`.
        let precondition = turbovault_core::Precondition::for_in_place(expected_hash.as_deref());
        let message = self
            .resolve_commit_message(commit_message, || format!("update_frontmatter {path}"))
            .await;
        let result = match message {
            Ok(message) => tools
                .update_frontmatter(&path, frontmatter, merge, precondition, &message)
                .await
                .map_err(to_mcp_error)?,
            // The vault requires a commit message and none was given. That
            // only matters when there is something to commit: an update the
            // note already satisfies is answered without one.
            Err(message_required) => {
                let (_, unchanged) = tools
                    .compute_update_frontmatter(&path, frontmatter, merge)
                    .await
                    .map_err(to_mcp_error)?;
                if unchanged["status"] != "unchanged" {
                    return Err(message_required);
                }
                answered_without_a_commit(unchanged, &precondition, message_required)?
            }
        };

        if result["status"] == "updated" {
            self.after_write_one(
                &vault_name,
                VaultChange::Modified { path: path.clone() },
                WriteAttribution::host("update_frontmatter"),
            )
            .await;
        }
        StandardResponse::new(vault_name, "update_frontmatter", result)
            .with_next_steps(&["read_note", "query_metadata"])
            .to_output()
    }

    /// Add or remove tags on a note
    #[tool(
        description = "Add or remove tags in a note's frontmatter `tags` list, creating the list if needed. Only the `tags` entry is rewritten; the rest of the frontmatter and inline #tags in the body are left alone. Adding a tag the note has, or removing one it lacks, writes nothing and answers `unchanged`. To see a note's tags, use get_notes_info with include_tags.",
        title = "Manage Tags",
        tags("write", "frontmatter"),
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<TagsChanged>,
    )]
    async fn manage_tags(
        &self,
        #[description(
            "Vault-relative path of the note, including the extension, such as `projects/Plan.md`."
        )]
        path: String,
        #[description("`add` or `remove`.")] operation: String,
        #[description(
            "Tags to add or remove, one per item, such as `[\"work\", \"project/alpha\"]`. A leading `#` is accepted and dropped. A tag to add can't contain spaces or be digits only (`1984`): use `-`, `_` or `/` inside a tag."
        )]
        tags: Vec<String>,
        #[description(
            "The note's `hash` from your last read_note of it or write to it; the change is refused if the note changed since. Omit to change whatever is there now."
        )]
        expected_hash: Option<String>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived."
        )]
        commit_message: Option<String>,
    ) -> McpResult<ToolOutput> {
        if operation != "add" && operation != "remove" {
            return Err(McpError::invalid_params(format!(
                "operation must be `add` or `remove`, not {operation:?}. To list a note's tags, use get_notes_info with include_tags"
            )));
        }
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = MetadataTools::new(manager);

        // Sentinel-or-oid `expected_hash` (qae.6.4); omitted → the in-place
        // default `ExpectExists`.
        let precondition = turbovault_core::Precondition::for_in_place(expected_hash.as_deref());
        let message = self
            .resolve_commit_message(commit_message, || format!("manage_tags {operation} {path}"))
            .await;
        let result = match message {
            Ok(message) => tools
                .manage_tags(&path, &operation, Some(&tags), precondition, &message)
                .await
                .map_err(to_mcp_error)?,
            // The vault requires a commit message and none was given. That
            // only matters when there is something to commit: a call that
            // changes nothing, such as a remove from a note without
            // frontmatter, is answered without one.
            Err(message_required) => {
                let (pending, unchanged) = tools
                    .compute_manage_tags(&path, &operation, Some(&tags))
                    .await
                    .map_err(to_mcp_error)?;
                if pending.is_some() {
                    return Err(message_required);
                }
                answered_without_a_commit(unchanged, &precondition, message_required)?
            }
        };

        if result["status"] == "updated" {
            self.after_write_one(
                &vault_name,
                VaultChange::Modified { path: path.clone() },
                WriteAttribution::host("manage_tags"),
            )
            .await;
        }
        StandardResponse::new(vault_name, "manage_tags", result)
            .with_next_steps(&["update_frontmatter", "get_notes_info"])
            .to_output()
    }

    /// Lightweight facts about several notes, without reading their content.
    #[tool(
        description = "Check several notes at once without reading them: whether each exists, its size, when it was modified and whether it has frontmatter. Optionally also chosen frontmatter values (`frontmatter_keys`), the note's tags (`include_tags`) and its `hash` for a write's expected_hash (`include_hash`). Use read_note for a note's full content and frontmatter.",
        title = "Get Notes Info",
        tags("read"),
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<Vec<NoteDetails>>,
    )]
    async fn get_notes_info(
        &self,
        #[description(
            "Vault-relative paths of the notes, including extensions, such as `[\"projects/Plan.md\", \"Inbox.md\"]`."
        )]
        paths: Vec<String>,
        #[description(
            "Frontmatter keys to read from each note, such as `[\"status\", \"author.name\"]` (dots for nested keys). Omit for none."
        )]
        frontmatter_keys: Option<Vec<String>>,
        #[description(
            "Also list each note's tags: its frontmatter tags and inline #tags. Default false."
        )]
        include_tags: Option<bool>,
        #[description(
            "Also return each note's `hash`, the value read_note reports and the write tools take as expected_hash. Use it to change several notes safely without reading each one. Default false."
        )]
        include_hash: Option<bool>,
    ) -> McpResult<ToolOutput> {
        if paths.len() > MAX_REPORT_ITEMS {
            return Err(McpError::invalid_params(format!(
                "get_notes_info accepts at most {MAX_REPORT_ITEMS} paths per call (got {})",
                paths.len()
            )));
        }
        let (vault_name, manager) = self.get_vault_pair().await?;
        let files = FileTools::new(manager.clone());
        let infos = files.get_notes_info(&paths).await.map_err(to_mcp_error)?;
        let metadata = MetadataTools::new(manager);
        let keys = frontmatter_keys.unwrap_or_default();
        let include_tags = include_tags.unwrap_or(false);
        let include_hash = include_hash.unwrap_or(false);

        let mut results = Vec::with_capacity(infos.len());
        for info in infos {
            let (frontmatter, tags) = if info.exists {
                let frontmatter = if keys.is_empty() {
                    None
                } else {
                    let mut values = BTreeMap::new();
                    for key in &keys {
                        // A key the note doesn't have is `null`, so one
                        // missing key doesn't fail a lookup across notes.
                        let value = match metadata.get_metadata_value(&info.path, key).await {
                            Ok(value) => value
                                .get("value")
                                .cloned()
                                .unwrap_or(serde_json::Value::Null),
                            Err(error) if error.category() == ErrorCategory::NotFound => {
                                serde_json::Value::Null
                            }
                            Err(error) => return Err(to_mcp_error(error)),
                        };
                        values.insert(key.clone(), value);
                    }
                    Some(values)
                };
                let tags = if include_tags {
                    let (_, listed) = metadata
                        .compute_manage_tags(&info.path, "list", None)
                        .await
                        .map_err(to_mcp_error)?;
                    Some(
                        serde_json::from_value::<NoteTags>(listed)
                            .map_err(|error| McpError::internal(error.to_string()))?,
                    )
                } else {
                    None
                };
                (frontmatter, tags)
            } else {
                (None, None)
            };
            // A file that can't be read as a note has no hash a write could
            // be held to, so it is listed without one.
            let hash = if include_hash && info.exists {
                files.note_hash(&info.path).await.ok()
            } else {
                None
            };
            results.push(NoteDetails {
                info,
                frontmatter,
                tags,
                hash,
            });
        }

        let count = results.len();
        StandardResponse::new(vault_name, "get_notes_info", results)
            .with_count(count)
            .with_next_step("read_note")
            .to_output()
    }

    /// Move any file within vault (binary-safe, confirmation-protected)
    #[tool(
        description = "Move or rename any file in the vault, such as an image, a PDF or a canvas, byte for byte. Links and embeds that point at it, in notes and in canvases, are rewritten to follow it unless update_backlinks is false. A file already at the destination is never replaced unless dest_expected_hash says so, and then a client that supports elicitation asks the user to confirm. To move a note, use move_note.",
        title = "Move File",
        tags("write"),
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<MovedPayload>,
    )]
    // Each argument is one of the tool's MCP parameters; the macro reads the
    // input schema from this signature, and passes the request as `ctx`.
    #[allow(clippy::too_many_arguments)]
    async fn move_file(
        &self,
        #[description(
            "Vault-relative path of the file to move, including the extension, such as `attachments/photo.png`."
        )]
        from: String,
        #[description("Vault-relative path to move it to, including the extension.")] to: String,
        #[description("The same path as `from`, repeated to confirm the move.")]
        confirm_from: String,
        #[description("The same path as `to`, repeated to confirm the move.")] confirm_to: String,
        #[description(
            "The file's hash from your last read; the move is refused if it changed since. Omit to move whatever is there now."
        )]
        expected_hash: Option<String>,
        #[description(
            "What must be at the destination. Default `absent`, so an existing file is never replaced; a file's hash allows replacing that exact version, and `blind` replaces anything."
        )]
        dest_expected_hash: Option<String>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the paths."
        )]
        commit_message: Option<String>,
        #[description(
            "Rewrite the links and embeds that point at the file, in notes and canvases, so they follow it. Default true; false leaves them pointing at the old path."
        )]
        update_backlinks: Option<bool>,
        ctx: &CallToolContext,
    ) -> McpResult<ToolOutput> {
        // Safety: confirmations must match
        if from != confirm_from {
            return Err(McpError::invalid_params(format!(
                "Confirmation failed: confirm_from '{}' does not match from '{}'. Both must be identical.",
                confirm_from, from
            )));
        }
        if to != confirm_to {
            return Err(McpError::invalid_params(format!(
                "Confirmation failed: confirm_to '{}' does not match to '{}'. Both must be identical.",
                confirm_to, to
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
            .resolve_commit_message(commit_message, || format!("move_file {from} -> {to}"))
            .await?;
        let updated_sources = if update_backlinks.unwrap_or(true) {
            let updated = BatchTools::new(manager)
                .move_file_with_link_updates(
                    &from,
                    &to,
                    expected_hash.as_deref(),
                    dest_expected_hash.as_deref(),
                    &message,
                )
                .await
                .map_err(to_mcp_error)?;
            Some(updated)
        } else {
            FileTools::new(manager)
                .move_file(
                    &from,
                    &to,
                    turbovault_core::Precondition::for_in_place(expected_hash.as_deref()),
                    turbovault_core::Precondition::from_wire(
                        dest_expected_hash.as_deref(),
                        turbovault_core::Precondition::ExpectAbsent,
                    ),
                    &message,
                )
                .await
                .map_err(to_mcp_error)?;
            None
        };

        let changes =
            std::iter::once(VaultChange::Renamed {
                from: from.clone(),
                to: to.clone(),
            })
            .chain(updated_sources.iter().flatten().map(|source| {
                VaultChange::Modified {
                    path: source.clone(),
                }
            }));
        self.after_write(&vault_name, changes, WriteAttribution::host("move_file"))
            .await;
        let links_left = updated_sources.is_none();
        let response = StandardResponse::new(
            vault_name,
            "move_file",
            MovedPayload {
                from,
                to,
                status: "moved",
                link_sources_updated: updated_sources,
            },
        );
        if links_left {
            response
                .with_warning(
                    "Links pointing to the old path were not updated and may now be broken.",
                )
                .to_output()
        } else {
            response.to_output()
        }
    }
}
