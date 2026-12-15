//! DiscoveryProvider MCP capabilities.

use std::collections::BTreeMap;
use std::ops::Deref;

use turbovault_tools::SearchMatch;

use super::super::*;

#[derive(Clone)]
pub(super) struct DiscoveryProvider(CoreToolHandler);

impl DiscoveryProvider {
    pub(super) fn new(core: CoreToolHandler) -> Self {
        Self(core)
    }
}

impl Deref for DiscoveryProvider {
    type Target = CoreToolHandler;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// One note a search found, as the search tool returns it. Concise leaves
/// out the fields marked below; the rest are there whenever they apply.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct SearchHit {
    path: String,
    title: String,
    /// The first 200 characters of the note. Omitted when concise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
    /// Relevance from 0.0 to 1.0, highest first. 0.0 for every result when
    /// the search had no query to rank by and lists its matches in path
    /// order.
    score: f64,
    /// The passage of the note that best matches the query, as written,
    /// with `...` where it was cut inside a line. The note's opening line
    /// when no word of the query is in its text (its name or a tag matched).
    snippet: String,
    /// The line of the note the snippet starts on, counting from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    /// The heading the match is under, without its `#` markers: what
    /// read_note takes as `heading_equals`. Absent above the first heading
    /// and in the properties.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heading: Option<String>,
    /// The note's tags, from its properties and its text.
    tags: Vec<String>,
    /// Omitted when concise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outgoing_links: Option<Vec<String>>,
    backlink_count: usize,
    /// Omitted when concise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    word_count: Option<usize>,
    /// Omitted when concise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    char_count: Option<usize>,
}

impl SearchHit {
    fn new(found: SearchMatch, concise: bool) -> Self {
        let detail = !concise;
        let result = found.result;
        Self {
            path: result.path,
            title: result.title,
            preview: detail.then_some(result.preview),
            score: result.score,
            snippet: result.snippet,
            line: found.line,
            heading: found.heading,
            tags: result.tags,
            outgoing_links: detail.then_some(result.outgoing_links),
            backlink_count: result.backlink_count,
            word_count: detail.then_some(result.word_count),
            char_count: detail.then_some(result.char_count),
        }
    }
}

/// What `inspect_frontmatter` returns. Only its schema is used: the SQL
/// engine builds the value.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct FrontmatterInspection {
    file_count: usize,
    column_count: usize,
    /// Each column (frontmatter key, plus `path`) by name.
    schema: BTreeMap<String, FrontmatterColumn>,
    tables: SqlTables,
    sample_paths: Vec<String>,
    usage: String,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct FrontmatterColumn {
    /// `string`, `number`, `boolean`, `array`, `object`, `null` or `mixed`.
    #[serde(rename = "type")]
    type_: String,
    nullable: bool,
    count: usize,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct SqlTables {
    files: String,
    tags: String,
    links: String,
}

/// What `query_frontmatter_sql` returns. Only its schema is used: the SQL
/// engine builds the value.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[allow(dead_code)]
struct SqlQueryResult {
    file_count: usize,
    tag_count: usize,
    link_count: usize,
    /// The statement's result: rows for a SELECT (with `truncated` when
    /// cut), or one `{field, type}` row per column for SHOW COLUMNS.
    result: serde_json::Value,
}

#[turbomcp::server(name = "obsidian-vault", version = env!("CARGO_PKG_VERSION"))]
impl DiscoveryProvider {
    // ==================== Search (LLM Discovery) ====================

    /// Search the vault by keyword, tag, folder, frontmatter or resemblance.
    #[tool(
        description = "Find notes, best match first (BM25). `query` words are matched in each note's names (title, file name, aliases), text, tags and property values, in any letter case and whatever their endings (`plans` finds `plan`), and the note named for them ranks first. Narrow with `tags`, `paths`, `exclude_paths` and `frontmatter_filters`, or give only filters to list every note they match, in path order. With `related_to` instead, find the notes that share the most distinctive words with that note. Each result has the passage that matched (`snippet`), the `line` it starts on and the `heading` it is under; `meta.pagination.total` counts every match. A plain query that matches nothing is retried with words one typo away, and a warning names them. For conditions or aggregates over frontmatter use query_frontmatter_sql; to rank notes by shared wording, find_similar.",
        title = "Search Notes",
        tags = ["read", "search"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = Paged<Vec<SearchHit>>,
    )]
    // Each argument is one of the tool's MCP parameters; the macro reads the
    // input schema from this signature.
    #[allow(clippy::too_many_arguments)]
    async fn search(
        &self,
        #[description(
            "Words to search for. Any of them matches, and a note with more of them, or with them side by side, ranks higher. Tantivy query syntax narrows it: `\"exact phrase\"`, `+required`, `-excluded`, and `title:word`, `content:word` or `tags:word` to look in one place. Omit (or `*`) to match every note and list by the filters alone."
        )]
        query: Option<String>,
        #[description(
            "Only notes carrying all of these tags, such as `[\"project\", \"active\"]`. A tag matches in any letter case, with or without `#`, whether it is in the note's properties or its text, and matches the tags nested under it: `project` finds `project/web`."
        )]
        tags: Option<Vec<String>>,
        #[description(
            "Only notes whose frontmatter matches every filter. Each filter is `{key, value}` and matches when the property `key` holds every word of `value`, in any letter case, such as `{\"key\": \"status\", \"value\": \"draft\"}`. An empty `value` matches any note that has the property."
        )]
        frontmatter_filters: Option<Vec<FrontmatterFilter>>,
        #[description(
            "Only notes under these vault-relative folders, or at these exact paths, such as `[\"projects/\", \"people/Ada.md\"]`. With no query, this lists a folder."
        )]
        paths: Option<Vec<String>>,
        #[description(
            "Leave out notes under these vault-relative folders, or at these exact paths, such as `[\"archive/\", \"templates/\"]`."
        )]
        exclude_paths: Option<Vec<String>>,
        #[description(
            "Vault-relative path of a note: find the notes that share the most distinctive words with it, instead of searching by keyword. Not combined with the query or the filters."
        )]
        related_to: Option<String>,
        #[description("Most results to return. Default 10, maximum 100.")] limit: Option<usize>,
        #[description(
            "How many top results to skip, for the next page. Default 0, at most 1000: a larger offset is refused, and the page that reaches 1000 offers no next_offset; use `meta.pagination.next_offset` from the previous call."
        )]
        offset: Option<usize>,
        #[description(
            "`detailed` (default) or `concise`. Concise leaves out each result's `preview`, `outgoing_links`, `word_count` and `char_count`, keeping the path, title, score, snippet, line, heading, tags and backlink count."
        )]
        response_format: Option<ResponseFormat>,
    ) -> McpResult<serde_json::Value> {
        let (vault_name, manager) = self.get_vault_pair().await?;
        let engine = self.get_search_engine(&vault_name, &manager).await?;
        let request = PageRequest::ranked(offset, limit, 10, MAX_SEARCH_RESULTS)?;

        let search_query = if let Some(path) = related_to {
            let filtered = query.is_some()
                || tags.is_some()
                || frontmatter_filters.is_some()
                || paths.is_some()
                || exclude_paths.is_some();
            if filtered {
                return Err(McpError::invalid_params(
                    "related_to finds look-alikes of one note and takes no query or filters; \
                     search with those, or with related_to, in separate calls"
                        .to_string(),
                ));
            }
            SearchQuery::related_to(path)
        } else {
            let mut search_query = SearchQuery::new(query.unwrap_or_default());
            if let Some(tags) = tags {
                search_query = search_query.with_tags(tags);
            }
            for filter in frontmatter_filters.into_iter().flatten() {
                search_query = search_query.with_frontmatter(filter.key, filter.value);
            }
            if let Some(paths) = paths {
                search_query = search_query.in_paths(paths);
            }
            if let Some(excludes) = exclude_paths {
                search_query = search_query.exclude(excludes);
            }
            search_query
        };
        let found = engine
            .search_page(search_query.offset(request.offset).limit(request.limit))
            .await
            .map_err(to_mcp_error)?;

        let page = request.page_of(found.matches.len(), found.total);
        let concise = ResponseFormat::is_concise(response_format);
        let hits: Vec<SearchHit> = found
            .matches
            .into_iter()
            .map(|found| SearchHit::new(found, concise))
            .collect();
        let mut response = StandardResponse::new(vault_name, "search", hits)
            .with_page(page)
            .with_observation_warning(&manager);
        for correction in found.corrections {
            response = response.with_warning(format!(
                "No note has \"{}\". Searched for {} instead",
                correction.written,
                correction
                    .used
                    .iter()
                    .map(|word| format!("\"{word}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        response
            .with_next_steps(&["read_note", "find_similar"])
            .to_json()
    }

    // ==================== SQL Frontmatter Queries (feature = "sql") ====================

    /// Inspect frontmatter schema
    #[tool(
        description = "Describe the frontmatter across all notes as SQL columns: each key's name, type, how many notes have it, and whether it can be empty. Call it before query_frontmatter_sql to learn what columns exist.",
        title = "Inspect Frontmatter",
        tags = ["read", "frontmatter"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<FrontmatterInspection>,
    )]
    async fn inspect_frontmatter(&self) -> McpResult<serde_json::Value> {
        #[cfg(feature = "sql")]
        {
            let (vault_name, manager) = self.get_vault_pair().await?;
            let engine = FrontmatterSqlEngine::new(manager);
            let result = engine.inspect().await.map_err(to_mcp_error)?;

            let response = StandardResponse::new(vault_name, "inspect_frontmatter", result)
                .with_next_step("query_frontmatter_sql");

            response.to_json()
        }
        #[cfg(not(feature = "sql"))]
        {
            Err(McpError::unavailable(
                "SQL feature not enabled. Rebuild TurboVault with: cargo build --features sql"
                    .to_string(),
            ))
        }
    }

    /// Execute SQL query against frontmatter
    #[tool(
        description = "Run a read-only SQL SELECT against a 'files' table built from all vault note frontmatter, plus 'tags' (path, tag) and 'links' (source, target, link_type, is_valid; broken links have is_valid false). Each note becomes a row with 'path' + all frontmatter keys as columns. Supports WHERE, JOIN, GROUP BY, ORDER BY, LIMIT, subqueries, and aggregations. Each call runs one SELECT, or SHOW COLUMNS FROM a table; results stop at 1000 rows (marked truncated), a query has 10 seconds, SERIES makes at most 1000 rows, and REPEAT, LPAD and RPAD build at most 10,000 characters",
        title = "Query Frontmatter with SQL",
        tags = ["read", "frontmatter", "sql"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<SqlQueryResult>,
    )]
    async fn query_frontmatter_sql(
        &self,
        #[description(
            "One SQL SELECT, such as `SELECT path, status FROM files WHERE status = 'draft' ORDER BY path`. Quote frontmatter keys with spaces or dashes in double quotes."
        )]
        sql: String,
    ) -> McpResult<serde_json::Value> {
        #[cfg(feature = "sql")]
        {
            let (vault_name, manager) = self.get_vault_pair().await?;
            let engine = FrontmatterSqlEngine::new(manager);
            let result = engine.query(&sql).await.map_err(to_mcp_error)?;

            let response = StandardResponse::new(vault_name, "query_frontmatter_sql", result)
                .with_next_steps(&["inspect_frontmatter", "read_note"]);

            response.to_json()
        }
        #[cfg(not(feature = "sql"))]
        {
            let _ = sql;
            Err(McpError::unavailable(
                "SQL feature not enabled. Rebuild TurboVault with: cargo build --features sql"
                    .to_string(),
            ))
        }
    }
}
