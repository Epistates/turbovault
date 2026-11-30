//! AnalysisProvider MCP capabilities.

use std::ops::Deref;

use turbovault_core::Precondition;
use turbovault_tools::okf_tools::LogEntryResult;
use turbovault_tools::{
    CompareResult, DiffResult, DuplicateGroup, GroundingAnalysis, IndexReport, QualityScore,
    SimilarityResult, StaleNoteRecord, UngroundedReport, VaultQualityReport, VisualizationResult,
};

use super::super::*;

#[derive(Clone)]
pub(super) struct AnalysisProvider(CoreToolHandler);

impl AnalysisProvider {
    pub(super) fn new(core: CoreToolHandler) -> Self {
        Self(core)
    }
}

impl Deref for AnalysisProvider {
    type Target = CoreToolHandler;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Response payload for `visualize`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct VisualizePayload {
    /// Where the page was written: the vault-relative path given as
    /// `output`, or by default an absolute path under TurboVault's cache
    /// folder, outside the vault.
    output: String,
    summary: VisualizationResult,
}

/// What `note_quality` returns: one note's score, or the vault's report.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
enum NoteQualityPayload {
    /// With `path`: that note's score.
    Note(QualityScore),
    /// Without `path`: every note scored and summarized.
    Vault(VaultQualityReport),
}

/// What `analyze_grounding` returns: one note's claims and citations, or a
/// page of the vault's notes that cite nothing.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
enum GroundingPayload {
    /// With `path`: that note's claims, citations and signals.
    Note(GroundingAnalysis),
    /// Without `path`: notes with claims and no citations, most claims first.
    Ungrounded(UngroundedReport),
}

/// What `compare_notes` returns: how alike the two notes' contents are, and
/// how strongly the link graph connects them.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct ComparePayload {
    #[serde(flatten)]
    content: CompareResult,
    link_strength: LinkStrength,
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
struct LinkStrength {
    /// From 0.0 (unconnected) to 1.0.
    strength: f64,
    components: LinkStrengthComponents,
    interpretation: String,
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
struct LinkStrengthComponents {
    direct_links: usize,
    backlinks: usize,
    shared_references: usize,
}

/// How serious a validation issue is, least to most.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub(crate) enum IssueSeverity {
    Info,
    Warning,
    Error,
    Critical,
}

impl IssueSeverity {
    fn parse(severity: &str) -> Self {
        match severity {
            "critical" => Self::Critical,
            "error" => Self::Error,
            "warning" => Self::Warning,
            _ => Self::Info,
        }
    }
}

/// What `validate_vault` returns: the counts for every issue found, and one
/// page of the issues at or above `min_severity`.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct ValidationPayload {
    /// No error or critical issue anywhere.
    passed: bool,
    total_issues: usize,
    info_count: usize,
    warning_count: usize,
    error_count: usize,
    critical_count: usize,
    /// How many issues each check found, by the check's name.
    by_check: std::collections::BTreeMap<String, usize>,
    issues: Vec<ValidationIssue>,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
struct ValidationIssue {
    /// `info`, `warning`, `error` or `critical`.
    severity: String,
    /// The check that found it: `frontmatter`, `content`, `links`, `stale`,
    /// `sources`, `lifecycle`, `catalog`, `orphans`, `mentions`, or `index`
    /// for a note that couldn't be indexed.
    category: String,
    message: String,
    /// Vault-relative path of the note to look at. Absent when the issue is
    /// about a note that doesn't exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suggestion: Option<String>,
    /// Vault-relative paths of the other notes involved, such as the notes
    /// that link to a missing page. At most 20; the message has the count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    related: Vec<String>,
}

/// What `okf_validate` returns: the bundle's counts, and one page of its
/// documents.
#[derive(serde::Serialize, schemars::JsonSchema)]
struct OkfValidatePayload {
    /// The OKF version the vault was checked against.
    okf_version: &'static str,
    /// Markdown documents examined.
    total: usize,
    conformant: usize,
    /// Documents whose frontmatter block doesn't parse as a mapping. A gate
    /// fails when this is above zero.
    non_conformant: usize,
    /// Documents with a `type`.
    concepts: usize,
    /// `index.md` and `log.md` files.
    reserved_files: usize,
    /// How many concepts carry each `type`.
    type_distribution: std::collections::BTreeMap<String, usize>,
    /// Vault-relative paths of the non-conformant documents.
    non_conformant_paths: Vec<String>,
    /// Per-document detail, by path: every document, or the page asked for.
    files: Vec<turbovault_tools::OkfConceptInfo>,
}

/// The checks `validate_vault` runs, in the order their issues are listed
/// within one severity: what stops a note from working first, then upkeep.
const VALIDATION_CHECKS: [&str; 9] = [
    "frontmatter",
    "content",
    "links",
    "stale",
    "sources",
    "lifecycle",
    "catalog",
    "orphans",
    "mentions",
];

/// Where `category` comes in [`VALIDATION_CHECKS`]. A note that couldn't be
/// indexed (`index`) comes before everything.
fn check_rank(category: &str) -> usize {
    VALIDATION_CHECKS
        .iter()
        .position(|check| *check == category)
        .map_or(0, |position| position + 1)
}

#[turbomcp::server(name = "obsidian-vault", version = env!("CARGO_PKG_VERSION"))]
impl AnalysisProvider {
    // ─── DIFF ────────────────────────────────────────────────────────

    #[tool(
        description = "Diff a note against another note (`right`), or against how it was before an operation in the audit trail (`operation_id`, from audit_log): a unified diff, line and word changes, and a similarity score. Give exactly one of the two. On a Git-backed vault the operation is a commit id from audit_log. compare_notes gives a similarity verdict without the diff.",
        title = "Diff Notes",
        tags = ["read"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<DiffResult>,
    )]
    async fn diff_notes(
        &self,
        #[description(
            "Vault-relative path of the note, including the extension, such as `drafts/Plan.md`."
        )]
        left: String,
        #[description(
            "Vault-relative path of the note to diff against. Give this or operation_id."
        )]
        right: Option<String>,
        #[description(
            "The `id` of an audit_log entry (on a Git vault, a commit) that changed `left`: diff its current content against how it was before that operation. An entry about another note is refused. Give this or right."
        )]
        operation_id: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let result = match (right, operation_id) {
            (Some(right), None) => DiffTools::new(manager)
                .diff_notes(&left, &right)
                .await
                .map_err(to_mcp_error)?,
            (None, Some(operation_id)) if manager.is_git_backed() => {
                // On a Git vault the operation is a commit: diff the note as
                // it was before it against the note now.
                let before = GitHistoryTools::new(Arc::clone(&manager))
                    .content_before(&operation_id, &left)
                    .await
                    .map_err(to_mcp_error)?
                    .unwrap_or_default();
                let current_content = manager
                    .read_file(&std::path::PathBuf::from(&left))
                    .await
                    .map_err(to_mcp_error)?;
                DiffTools::diff_content(
                    &before,
                    &current_content,
                    &format!(
                        "{} (before {})",
                        left,
                        &operation_id[..8.min(operation_id.len())]
                    ),
                    &format!("{} (current)", left),
                )
            }
            (None, Some(operation_id)) => {
                let audit_tools = self.get_audit_tools().await?;
                let entry = audit_tools
                    .audit_log()
                    .get_entry(&operation_id)
                    .await
                    .map_err(to_mcp_error)?
                    .ok_or_else(|| {
                        McpError::new(
                            turbomcp_core::error::ErrorKind::ResourceNotFound,
                            format!(
                                "Audit entry not found: {operation_id}. Use audit_log to list operation ids"
                            ),
                        )
                    })?;
                // The entry must be about `left`, or the diff would set one
                // note's old version against another note.
                let wanted = left.trim_start_matches("./").replace('\\', "/");
                let names_left = std::iter::once(&entry.path)
                    .chain(entry.new_path.as_ref())
                    .any(|path| path.trim_start_matches("./") == wanted);
                if !names_left {
                    return Err(McpError::invalid_params(format!(
                        "audit entry {operation_id} is about {}, not {left}; pass left: {:?}, or find {left}'s entries with audit_log",
                        entry.path, entry.path
                    )));
                }
                let snapshot_id = entry
                    .before_snapshot_id
                    .as_ref()
                    .or(entry.after_snapshot_id.as_ref())
                    .ok_or_else(|| {
                        McpError::new(
                            turbomcp_core::error::ErrorKind::ResourceNotFound,
                            "No snapshot was kept for this operation".to_string(),
                        )
                    })?;
                let snapshot_content = audit_tools
                    .snapshot_store()
                    .retrieve(snapshot_id)
                    .await
                    .map_err(to_mcp_error)?;
                let current_content = manager
                    .read_file(&std::path::PathBuf::from(&left))
                    .await
                    .map_err(to_mcp_error)?;
                DiffTools::diff_content(
                    &snapshot_content,
                    &current_content,
                    &format!(
                        "{} (version {})",
                        left,
                        &operation_id[..8.min(operation_id.len())]
                    ),
                    &format!("{} (current)", left),
                )
            }
            _ => {
                return Err(McpError::invalid_params(
                    "give exactly one of `right` (another note) or `operation_id` (an audit_log entry)"
                        .to_string(),
                ));
            }
        };
        StandardResponse::new(&vault_name, "diff_notes", &result)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["read_note", "edit_note", "compare_notes"])
            .to_json()
    }

    // ─── QUALITY ─────────────────────────────────────────────────────

    #[tool(
        description = "Score note quality from 0 to 100 on readability, structure, completeness and staleness, with a weighted overall score and suggestions. With `path`, one note. Without it, every note: the average and distribution, per-dimension averages, the lowest- and highest-scoring notes and recommendations; slow on a large vault.",
        title = "Note Quality",
        tags = ["read", "health"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<NoteQualityPayload>,
    )]
    async fn note_quality(
        &self,
        #[description(
            "Vault-relative path of one note to score, such as `projects/Plan.md`. Omit to score the whole vault."
        )]
        path: Option<String>,
        #[description(
            "For the whole vault: how many of the lowest- and highest-scoring notes to list. Default 10, maximum 500."
        )]
        bottom_n: Option<usize>,
        ctx: &RequestContext,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = QualityTools::new(manager);
        let (payload, count) = match path {
            Some(path) => {
                let score = tools.evaluate_note(&path).await.map_err(to_mcp_error)?;
                (NoteQualityPayload::Note(score), None)
            }
            None => {
                let mut stages = Stages::new(ctx, 1);
                stages.next("Scoring every note").await?;
                let report = tools
                    .vault_quality_report(clamp_count(bottom_n, 10, MAX_REPORT_ITEMS))
                    .await
                    .map_err(to_mcp_error)?;
                stages.finish().await;
                let total = report.total_notes;
                (NoteQualityPayload::Vault(report), Some(total))
            }
        };
        let mut response = StandardResponse::new(&vault_name, "note_quality", &payload)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["find_stale_notes", "edit_note"]);
        if let Some(count) = count {
            response = response.with_count(count);
        }
        response.to_json()
    }

    #[tool(
        description = "Extract what a judge needs to check notes for hallucination, contradiction or redundancy. With `path`: that note's factual claims, its declared citations (a `# Citations` section), structural signals (Schema and Examples sections) and an `uncited` flag. Without it: the notes that make claims but cite nothing, most claims first, paged. TurboVault doesn't score grounding itself.",
        title = "Analyze Grounding",
        tags = ["read", "quality", "okf"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<GroundingPayload>,
    )]
    async fn analyze_grounding(
        &self,
        #[description(
            "Vault-relative path of one note to analyze, such as `concepts/Revenue.md`. Omit to list the vault's ungrounded notes."
        )]
        path: Option<String>,
        #[description("Without `path`: most notes to return. Default 50, maximum 500.")]
        limit: Option<usize>,
        #[description(
            "Without `path`: how many notes to skip, for the next page. Default 0, at most 1000: a larger offset is refused, and the page that reaches 1000 offers no next_offset; use `meta.pagination.next_offset` from the previous call."
        )]
        offset: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = GroundingTools::new(manager);
        match path {
            Some(path) => {
                let analysis = tools.analyze_note(&path).await.map_err(to_mcp_error)?;
                StandardResponse::new(
                    &vault_name,
                    "analyze_grounding",
                    GroundingPayload::Note(analysis),
                )
                .with_duration(start.elapsed().as_millis() as u64)
                .with_next_steps(&["analyze_grounding", "okf_validate"])
                .to_json()
            }
            None => {
                let request =
                    PageRequest::ranked(offset, limit, DEFAULT_PAGE_SIZE, MAX_REPORT_ITEMS)?;
                let mut report = tools
                    .find_ungrounded_notes(request.fetch())
                    .await
                    .map_err(to_mcp_error)?;
                let (notes, page) = request
                    .slice_leading(std::mem::take(&mut report.notes), report.ungrounded_count);
                report.notes = notes;
                let total = report.ungrounded_count;
                StandardResponse::new(
                    &vault_name,
                    "analyze_grounding",
                    GroundingPayload::Ungrounded(report),
                )
                .with_page(page)
                // `count` is every ungrounded note, not the page;
                // `meta.pagination.returned` is the page.
                .with_count(total)
                .with_duration(start.elapsed().as_millis() as u64)
                .with_next_steps(&["analyze_grounding", "read_note"])
                .to_json()
            }
        }
    }

    // ==================== Open Knowledge Format (OKF) ====================

    #[tool(
        description = "Check the vault against the Open Knowledge Format (OKF 0.3), where each note with a `type` in its frontmatter is a concept. Returns the counts (concepts, reserved index.md and log.md files, documents that aren't concepts), the vocabulary of types in use, the non-conformant documents (a frontmatter block that doesn't parse), and per-document detail: type, title, description, resource, when it last changed and how many sources it cites. `success` is false when any document doesn't conform, so it works as a gate in CI. Every document is detailed unless `limit` or `offset` asks for a page; on a large vault, ask for one. validate_vault is the tool for what needs fixing.",
        title = "Validate OKF Bundle",
        tags = ["read", "okf", "frontmatter"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<OkfValidatePayload>,
    )]
    async fn okf_validate(
        &self,
        #[description(
            "Vault-relative folder to check, such as `concepts/`. Omit to check the whole vault."
        )]
        subtree: Option<String>,
        #[description(
            "Detail only this many documents in `files`, as one page (at most 500). Default: every document."
        )]
        limit: Option<usize>,
        #[description(
            "With paging, how many documents to skip; use `meta.pagination.next_offset` from the previous call. Giving it alone pages at 50."
        )]
        offset: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = OkfTools::new(manager);
        let result = tools
            .validate(subtree.as_deref())
            .await
            .map_err(to_mcp_error)?;

        let total = result.total;
        let conformant = result.non_conformant == 0;
        // Paging is asked for. Without it the result is whole, as it always
        // was.
        let paged = limit.is_some() || offset.is_some();
        let (files, page) = if paged {
            let request = PageRequest::new(offset, limit, DEFAULT_PAGE_SIZE, MAX_REPORT_ITEMS);
            let (files, page) = request.slice(result.files);
            (files, Some(page))
        } else {
            (result.files, None)
        };
        let non_conformant_paths = result.non_conformant_paths;
        let response = StandardResponse::new(
            &vault_name,
            "okf_validate",
            OkfValidatePayload {
                okf_version: turbovault_core::okf::OKF_VERSION,
                total,
                conformant: result.conformant,
                non_conformant: result.non_conformant,
                concepts: result.concepts,
                reserved_files: result.reserved_files,
                type_distribution: result.type_distribution,
                non_conformant_paths,
                files,
            },
        )
        .with_count(total)
        .with_success(conformant)
        .with_duration(start.elapsed().as_millis() as u64)
        .with_next_steps(&["validate_vault", "read_note"]);
        match page {
            Some(page) => response.with_page(page).to_json(),
            None => response.to_json(),
        }
    }

    #[tool(
        description = "Write or refresh index.md files: each indexed folder gets an index.md listing its notes, each as a link with its frontmatter `description`, and its subfolders, so a reader can navigate one level at a time. It replaces an index it wrote before and leaves alone one that someone wrote by hand (reported as `hand_written`) unless `replace` is true, and then asks the user to confirm first when the client supports it. Folders the vault keeps immutable are not indexed, and the root index keeps its frontmatter. On a Git-backed vault a refresh is one commit.",
        title = "Generate OKF Index",
        tags = ["write", "okf"],
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<IndexReport>,
    )]
    async fn generate_index(
        &self,
        #[description(
            "Vault-relative folder to index, such as `concepts/`. Omit for the vault root."
        )]
        directory: Option<String>,
        #[description("Also index every folder below it. Default false.")] recursive: Option<bool>,
        #[description(
            "Report what would become of each index (`would_write`, `unchanged` or `hand_written`) without writing any. Default false."
        )]
        dry_run: Option<bool>,
        #[description(
            "Also replace an index.md that someone wrote by hand. Default false: such an index is left as it is."
        )]
        replace: Option<bool>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the indexes written."
        )]
        commit_message: Option<String>,
        ctx: &RequestContext,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let dry_run = dry_run.unwrap_or(false);
        let (vault_name, manager) = self.get_vault_pair().await?;
        // A dry run writes nothing, so the commit-message rule doesn't
        // apply to it.
        let commit_message = if dry_run {
            commit_message
        } else {
            self.require_commit_message(commit_message).await?
        };
        let tools = OkfTools::new(manager);
        let mut request = turbovault_tools::IndexRequest::default();
        request.directory = directory.as_deref();
        request.recursive = recursive.unwrap_or(false);
        request.dry_run = dry_run;
        request.replace_hand_written = replace.unwrap_or(false);
        request.commit_message = commit_message.as_deref();
        // Replacing an index someone wrote by hand loses their page: a dry
        // run without `replace` names each one, and the user is asked.
        if request.replace_hand_written && !dry_run {
            let mut preview = request;
            preview.dry_run = true;
            preview.replace_hand_written = false;
            let hand_written: Vec<String> = tools
                .refresh_indexes(&preview)
                .await
                .map_err(to_mcp_error)?
                .indexes
                .into_iter()
                .filter(|index| index.status == turbovault_tools::IndexStatus::HandWritten)
                .map(|index| index.path)
                .collect();
            self.confirm_paths(ctx, &hand_written, |named| {
                format!(
                    "Replace these hand-written index files in the vault `{vault_name}` with generated indexes: {named}? What they hold now will be lost."
                )
            })
            .await?;
        }
        let result = tools
            .refresh_indexes(&request)
            .await
            .map_err(to_mcp_error)?;

        let written = result
            .indexes
            .iter()
            .filter(|index| index.status == turbovault_tools::IndexStatus::Written)
            .map(|index| VaultChange::Modified {
                path: index.path.clone(),
            })
            .collect::<Vec<_>>();
        if !written.is_empty() {
            self.after_write(
                &vault_name,
                written,
                WriteAttribution::host("generate_index"),
            )
            .await;
        }

        let count = result.indexes.len();
        StandardResponse::new(&vault_name, "generate_index", &result)
            .with_count(count)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["okf_validate", "explain_vault"])
            .to_json()
    }

    #[tool(
        description = "Add an entry to a folder's OKF log.md history (OKF spec section 7), under a `## YYYY-MM-DD` heading with the newest date first: a new date becomes the top section, an existing date gains another bullet. Creates log.md if there isn't one.",
        title = "Append OKF Log Entry",
        tags = ["write", "okf"],
        read_only = false,
        destructive = false,
        idempotent = false,
        open_world = false,
        output_schema = StandardResponse<LogEntryResult>,
    )]
    async fn append_log_entry(
        &self,
        #[description("The entry's text, one line of prose.")] text: String,
        #[description(
            "Vault-relative folder whose log.md to append to, such as `concepts/`. Omit for the vault root."
        )]
        directory: Option<String>,
        #[description(
            "The entry's leading bold word, such as `Update`, `Creation` or `Deprecation`. Default `Update`."
        )]
        kind: Option<String>,
        #[description("The entry's date as `YYYY-MM-DD`. Default today, in local time.")]
        date: Option<String>,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the log path."
        )]
        commit_message: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let message = self
            .resolve_commit_message(commit_message, || {
                format!(
                    "append_log_entry {}",
                    turbovault_tools::log_rel_for(directory.as_deref())
                )
            })
            .await?;
        let tools = OkfTools::new(manager);
        let result = tools
            .append_log_entry(
                directory.as_deref(),
                kind.as_deref(),
                &text,
                date.as_deref(),
                Some(&message),
            )
            .await
            .map_err(to_mcp_error)?;

        StandardResponse::new(&vault_name, "append_log_entry", &result)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["okf_validate", "generate_index"])
            .to_json()
    }

    #[tool(
        description = "Write the vault's link graph as one self-contained HTML page: an interactive graph of every note, a panel showing each note's rendered text and backlinks, and filtering and search. It opens in any browser with no server; the graph and markdown libraries load from a CDN. By default the page goes under TurboVault's cache folder, outside the vault; give `output` to put it in the vault instead.",
        title = "Visualize Vault",
        tags = ["write", "export", "okf"],
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<VisualizePayload>,
    )]
    async fn visualize(
        &self,
        #[description(
            "Vault-relative path to write the HTML to, such as `viz.html`. Omit to write it under TurboVault's cache folder instead. A file already there is replaced only if it is a page visualize wrote."
        )]
        output: Option<String>,
        #[description("Title shown in the page. Default the vault folder's name.")] name: Option<
            String,
        >,
        #[description(
            "Commit message on a Git-backed vault. Required there when the vault sets git.require_commit_message; otherwise derived from the output path."
        )]
        commit_message: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = ViewerTools::new(manager.clone());
        let (html, mut summary) = tools
            .generate(name.as_deref())
            .await
            .map_err(to_mcp_error)?;

        let output = match output {
            Some(out_rel) => {
                // A page visualize wrote is replaced, held to the version
                // read here. Anything else there is somebody's file.
                let target = std::path::Path::new(&out_rel);
                let exists = manager.resolve_path(target).map_err(to_mcp_error)?.exists();
                let precondition = if exists {
                    let existing = manager.read_file(target).await.map_err(to_mcp_error)?;
                    if !ViewerTools::is_visualization(&existing) {
                        return Err(McpError::invalid_params(format!(
                            "`{out_rel}` exists and isn't a page visualize wrote, so it was \
                             left alone; give another output, or omit it to write the page \
                             outside the vault"
                        )));
                    }
                    Precondition::ExpectBlob(
                        manager
                            .hash_bytes(existing.as_bytes())
                            .map_err(to_mcp_error)?,
                    )
                } else {
                    Precondition::ExpectAbsent
                };
                let message = self
                    .resolve_commit_message(commit_message, || format!("visualize {out_rel}"))
                    .await?;
                manager
                    .write_file(target, &html, precondition, &message)
                    .await
                    .map_err(to_mcp_error)?;
                out_rel
            }
            None => {
                // Derived from the vault, so kept beside its search index
                // rather than in it.
                let root =
                    turbovault_core::cache::VaultCache::cache_root().map_err(to_mcp_error)?;
                let key = turbovault_core::compute_hash(&manager.vault_path().to_string_lossy());
                let page = root.join("visualize").join(&key[..16]).join("viz.html");
                let bytes = html.clone().into_bytes();
                let written = page.clone();
                tokio::task::spawn_blocking(move || {
                    turbovault_core::write_atomic(&written, &bytes)
                })
                .await
                .map_err(|e| McpError::internal(format!("visualize failed: {e}")))?
                .map_err(|e| {
                    McpError::internal(format!("couldn't write {}: {e}", page.display()))
                })?;
                page.to_string_lossy().into_owned()
            }
        };

        // Refresh the displayed byte count from the written content.
        summary.html_bytes = html.len();

        StandardResponse::new(
            &vault_name,
            "visualize",
            VisualizePayload {
                output,
                summary: summary.clone(),
            },
        )
        .with_count(summary.nodes)
        .with_duration(start.elapsed().as_millis() as u64)
        .with_next_step("explain_vault")
        .to_json()
    }

    #[tool(
        description = "List notes not modified for a number of days, least recently modified first: each note's path, last modified time and age in days. Use it to find notes due for review; note_quality scores a note. Each note also carries its quality score fields (overall_score, readability, structure, completeness, staleness, recommendations), which are deprecated and go in 5.0; pass compact: true to leave them out.",
        title = "Find Stale Notes",
        tags = ["read", "health"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = Paged<Vec<StaleNoteRecord>>,
    )]
    async fn find_stale_notes(
        &self,
        #[description(
            "Only notes not modified for at least this many days count as stale. Default 90."
        )]
        threshold_days: Option<u64>,
        #[description("Most notes to return. Default 20, maximum 500.")] limit: Option<usize>,
        #[description(
            "How many of the stalest notes to skip, for the next page. Default 0, at most 1000: a larger offset is refused, and the page that reaches 1000 offers no next_offset."
        )]
        offset: Option<usize>,
        #[description(
            "Return only each note's path, last modified time and ages, without the deprecated quality score fields. Default false."
        )]
        compact: Option<bool>,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let tools = QualityTools::new(manager);
        let request = PageRequest::ranked(offset, limit, 20, MAX_REPORT_ITEMS)?;
        let result = tools
            .stale_note_records(
                threshold_days.unwrap_or(90),
                request.fetch(),
                compact.unwrap_or(false),
            )
            .await
            .map_err(to_mcp_error)?;
        let (result, page) = request.slice_ranked(result);
        StandardResponse::new(&vault_name, "find_stale_notes", &result)
            .with_page(page)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["note_quality", "read_note", "edit_note"])
            .to_json()
    }

    // ─── SIMILARITY ──────────────────────────────────────────────────

    #[tool(
        description = "Find the notes that share the most distinctive words with a topic (`query`) or with a given note (`path`), ranked by TF-IDF cosine similarity, each with the words it shares. It compares words as written, so it finds the same vocabulary, not the same meaning: a synonym or another form of a word doesn't count. Give exactly one of `query` and `path`. Use search to find notes by keyword, phrase, tag or property, and find_duplicates to scan the vault for near copies.",
        title = "Find Similar",
        tags = ["read", "search", "semantic"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = Paged<Vec<SimilarityResult>>,
    )]
    async fn find_similar(
        &self,
        #[description(
            "The words to look for, such as `quarterly revenue forecast`: notes are ranked by how much of their wording these words make up. Give this or path."
        )]
        query: Option<String>,
        #[description(
            "Vault-relative path of a note to find look-alikes of, such as `projects/Plan.md`. Give this or query."
        )]
        path: Option<String>,
        #[description("Most notes to return. Default 10, maximum 100.")] limit: Option<usize>,
        #[description(
            "How many top results to skip, for the next page. Default 0, at most 1000: a larger offset is refused, and the page that reaches 1000 offers no next_offset; use `meta.pagination.next_offset` from the previous call."
        )]
        offset: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let request = PageRequest::ranked(offset, limit, 10, MAX_SEARCH_RESULTS)?;
        let vault_name = self.get_active_vault_name().await?;
        let engine = self.get_similarity_engine().await?;
        let results = match (query, path) {
            (Some(query), None) => engine.semantic_search(&query, request.fetch()),
            (None, Some(path)) => engine
                .similar_to(&path, request.fetch())
                .map_err(to_mcp_error)?,
            _ => {
                return Err(McpError::invalid_params(
                    "give exactly one of `query` (a topic) or `path` (a note)".to_string(),
                ));
            }
        };
        let (results, page) = request.slice_ranked(results);
        StandardResponse::new(&vault_name, "find_similar", &results)
            .with_page(page)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["read_note", "compare_notes", "search"])
            .to_json()
    }

    #[tool(
        description = "Scan the whole vault for pairs of notes with nearly the same text: every pair whose TF-IDF cosine similarity is at least `threshold`, each with that score, most alike first. A note with no text of its own, such as one holding only properties, is in no pair. Slow on a large vault; compare_notes checks one pair.",
        title = "Find Duplicates",
        tags = ["read", "search", "semantic"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<Vec<DuplicateGroup>>,
    )]
    async fn find_duplicates(
        &self,
        #[description(
            "Lowest similarity, from 0.0 to 1.0, for a pair to count as duplicates. Default 0.8."
        )]
        threshold: Option<f64>,
        #[description(
            "Most pairs to return, the most alike first. Default 20, maximum 500. The list isn't paged; raise the limit, or the threshold, to see what a shorter list left out."
        )]
        limit: Option<usize>,
        ctx: &RequestContext,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let threshold = threshold.unwrap_or(0.8);
        if !(0.0..=1.0).contains(&threshold) {
            return Err(McpError::invalid_params(format!(
                "threshold is {threshold}; it must be from 0.0 to 1.0"
            )));
        }
        let mut stages = Stages::new(ctx, 2);
        let (vault_name, manager) = self.get_vault_pair().await?;
        stages.next("Building the similarity index").await?;
        let engine = self.get_similarity_engine().await?;
        stages.next("Comparing notes").await?;
        let result = DuplicateTools::new(manager).find_duplicates_with(
            &engine,
            threshold,
            clamp_count(limit, 20, MAX_REPORT_ITEMS),
        );
        stages.finish().await;
        let count = result.len();
        StandardResponse::new(&vault_name, "find_duplicates", &result)
            .with_count(count)
            .with_duration(start.elapsed().as_millis() as u64)
            .with_next_steps(&["compare_notes", "diff_notes", "read_note"])
            .to_json()
    }

    #[tool(
        description = "Compare two notes: how alike their content is (a TF-IDF similarity score from 0.0, no word in common, to 1.0, the terms they share, a short diff summary and a recommendation such as merging them) and how strongly the link graph connects them (`link_strength`, 0.0 to 1.0, from links in each direction and notes linking to both). diff_notes gives the full line-by-line diff.",
        title = "Compare Notes",
        tags = ["read", "semantic"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = StandardResponse<ComparePayload>,
    )]
    async fn compare_notes(
        &self,
        #[description(
            "Vault-relative path of the first note, including the extension, such as `drafts/Plan.md`."
        )]
        left: String,
        #[description("Vault-relative path of the second note, including the extension.")]
        right: String,
    ) -> McpResult<serde_json::Value> {
        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;
        let engine = self.get_similarity_engine().await?;
        let content = DuplicateTools::new(manager.clone())
            .compare_notes_with(&engine, &left, &right)
            .await
            .map_err(to_mcp_error)?;
        let strength = RelationshipTools::new(manager)
            .get_link_strength(&left, &right)
            .await
            .map_err(to_mcp_error)?;
        let link_strength: LinkStrength = serde_json::from_value(strength)
            .map_err(|error| McpError::internal(error.to_string()))?;
        StandardResponse::new(
            &vault_name,
            "compare_notes",
            ComparePayload {
                content,
                link_strength,
            },
        )
        .with_duration(start.elapsed().as_millis() as u64)
        .with_next_steps(&["diff_notes", "read_note", "find_duplicates"])
        .to_json()
    }

    // ─── VALIDATION ──────────────────────────────────────────────────

    #[tool(
        description = "Find what in the vault is broken or needs upkeep, most serious first, in one call. It checks frontmatter (a block that can't be read, or `tags`, `aliases` and `cssclasses` written the way Obsidian 1.9 dropped), links (to notes, headings or blocks that don't exist; each missing page is listed once with the notes that want it), pages past their `stale_after` or older than a source they cite, sources that are missing or that no page cites yet, links to deprecated pages and pages changed since they were verified, notes missing from their folder's index.md, notes nothing links to, and notes named in plain text without a link. Each issue has its severity, note, line where there is one, a suggested fix and the other notes involved. With `path`, one note. A note that couldn't be indexed (not UTF-8, or one the Markdown parser fails on) is always listed.",
        title = "Validate Vault",
        tags = ["read", "health"],
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        output_schema = Paged<ValidationPayload>,
    )]
    async fn validate_vault(
        &self,
        #[description(
            "Vault-relative path of one note to check, such as `projects/Plan.md`. Omit to check the whole vault."
        )]
        path: Option<String>,
        #[description(
            "Which checks to run: any of `frontmatter`, `content`, `links`, `stale`, `sources`, `lifecycle`, `catalog`, `orphans` and `mentions`. Default: all of them."
        )]
        checks: Option<Vec<String>>,
        #[description(
            "Only list issues at least this serious: `info` (default, everything), `warning`, `error` or `critical`. The counts always cover every issue."
        )]
        min_severity: Option<IssueSeverity>,
        #[description("Most issues to return. Default 50, maximum 500.")] limit: Option<usize>,
        #[description(
            "How many issues to skip, for the next page. Default 0; use `meta.pagination.next_offset` from the previous call."
        )]
        offset: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        use turbovault_core::Severity;
        use turbovault_tools::{LintCheck, LintTools};

        let start = std::time::Instant::now();
        let (vault_name, manager) = self.get_vault_pair().await?;

        let checks: Vec<&str> = match &checks {
            None => VALIDATION_CHECKS.to_vec(),
            Some(named) => named
                .iter()
                .map(|name| {
                    let name = name.trim();
                    VALIDATION_CHECKS
                        .iter()
                        .copied()
                        .find(|check| check.eq_ignore_ascii_case(name))
                        .ok_or_else(|| {
                            McpError::invalid_params(format!(
                                "unknown check `{name}`; use any of {}",
                                VALIDATION_CHECKS.join(", ")
                            ))
                        })
                })
                .collect::<McpResult<_>>()?,
        };
        let wanted = |category: &str| checks.contains(&category);

        // What stops a note from working: one pass of the note validators.
        // The rules run together, so a check that wasn't asked for is
        // dropped from what they found.
        let mut issues: Vec<ValidationIssue> = Vec::new();
        if wanted("frontmatter") || wanted("content") || wanted("links") {
            let tools = turbovault_tools::ValidationTools::new(manager.clone());
            let report = match &path {
                Some(path) => tools.validate_note(path).await,
                None => tools.validate_vault().await,
            }
            .map_err(to_mcp_error)?;
            issues.extend(report.issues.into_iter().filter_map(|issue| {
                // The note validators call their link rules `link`; the vault
                // has one name for everything about links.
                let category = match issue.category.as_str() {
                    "link" => "links".to_string(),
                    _ => issue.category,
                };
                (category == "index" || wanted(&category)).then_some(ValidationIssue {
                    severity: issue.severity,
                    category,
                    message: issue.message,
                    path: issue.path,
                    line: issue.line,
                    suggestion: issue.suggestion,
                    related: Vec::new(),
                })
            }));
            issues.sort_by(|a, b| {
                a.path
                    .cmp(&b.path)
                    .then_with(|| a.line.cmp(&b.line))
                    .then_with(|| a.message.cmp(&b.message))
            });
        }

        // What needs upkeep: the lint, which lists each check's issues in
        // the order they are worth reading in.
        let lint: Vec<LintCheck> = checks
            .iter()
            .filter_map(|check| LintCheck::parse(check))
            .collect();
        let found = LintTools::new(manager)
            .lint(&lint, path.as_deref())
            .await
            .map_err(to_mcp_error)?;
        issues.extend(found.into_iter().map(|issue| {
            ValidationIssue {
                severity: match issue.severity {
                    Severity::Critical => "critical",
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                    _ => "info",
                }
                .to_string(),
                category: issue.check.name().to_string(),
                message: issue.message,
                path: issue.path,
                line: issue.line,
                suggestion: issue.suggestion,
                related: issue.related,
            }
        }));

        let count = |severity: IssueSeverity| {
            issues
                .iter()
                .filter(|issue| IssueSeverity::parse(&issue.severity) == severity)
                .count()
        };
        let (info_count, warning_count, error_count, critical_count) = (
            count(IssueSeverity::Info),
            count(IssueSeverity::Warning),
            count(IssueSeverity::Error),
            count(IssueSeverity::Critical),
        );
        let total_issues = issues.len();
        let mut by_check = std::collections::BTreeMap::new();
        for issue in &issues {
            *by_check.entry(issue.category.clone()).or_insert(0) += 1;
        }

        // Most serious first, then check by check. The sort is stable, so
        // each check's own order holds and every page is the same on every
        // call.
        let min_severity = min_severity.unwrap_or(IssueSeverity::Info);
        issues.retain(|issue| IssueSeverity::parse(&issue.severity) >= min_severity);
        issues.sort_by(|a, b| {
            IssueSeverity::parse(&b.severity)
                .cmp(&IssueSeverity::parse(&a.severity))
                .then_with(|| check_rank(&a.category).cmp(&check_rank(&b.category)))
        });
        let request = PageRequest::new(offset, limit, DEFAULT_PAGE_SIZE, MAX_REPORT_ITEMS);
        let (issues, page) = request.slice(issues);

        let passed = error_count == 0 && critical_count == 0;
        let mut response = StandardResponse::new(
            &vault_name,
            "validate_vault",
            ValidationPayload {
                passed,
                total_issues,
                info_count,
                warning_count,
                error_count,
                critical_count,
                by_check,
                issues,
            },
        )
        .with_page(page)
        .with_duration(start.elapsed().as_millis() as u64);
        if total_issues > 0 {
            response = response.with_next_steps(&["read_note", "edit_note", "update_frontmatter"]);
        }
        response.to_json()
    }
}
