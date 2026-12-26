//! Content validation tools

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use turbovault_core::{
    CompositeValidator, ContentValidator, FrontmatterValidator, LinkValidator, Result, Severity,
    ValidationIssue, ValidationReport, Validator,
};
use turbovault_vault::VaultManager;

/// Validation tools context
pub struct ValidationTools {
    /// The vault whose notes are validated.
    pub manager: Arc<VaultManager>,
}

/// Simplified validation issue for JSON serialization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationIssueInfo {
    /// `info`, `warning`, `error` or `critical`.
    pub severity: String,
    /// The kind of check that raised it.
    pub category: String,
    /// What's wrong.
    pub message: String,
    /// The line it's on, when known.
    pub line: Option<usize>,
    /// How to fix it, when there's a suggestion.
    pub suggestion: Option<String>,
    /// Vault-relative path of the note the issue is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Simplified validation report for JSON serialization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReportInfo {
    /// False if any issue is an error or critical.
    pub passed: bool,
    /// Issues found.
    pub total_issues: usize,
    /// Issues of `info` severity.
    pub info_count: usize,
    /// Issues of `warning` severity.
    pub warning_count: usize,
    /// Issues of `error` severity.
    pub error_count: usize,
    /// Issues of `critical` severity.
    pub critical_count: usize,
    /// Every issue found.
    pub issues: Vec<ValidationIssueInfo>,
}

impl ValidationTools {
    /// Create new validation tools
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Validate a single note
    pub async fn validate_note(&self, path: &str) -> Result<ValidationReportInfo> {
        let file_path = PathBuf::from(path);
        let vault_file = self.manager.parse_file(&file_path).await?;

        // The validators aren't `Send`, so they are done with before the
        // one check that reads the disk.
        let mut report = CompositeValidator::default_rules().validate(&vault_file);
        if let Some(issue) = self.unreadable_frontmatter(&vault_file).await {
            report.add_issue(issue);
        }

        Ok(self.convert_report(report))
    }

    /// Validate note with custom rules
    pub async fn validate_note_with_rules(
        &self,
        path: &str,
        require_frontmatter: bool,
        required_fields: Vec<String>,
        check_links: bool,
        min_length: Option<usize>,
    ) -> Result<ValidationReportInfo> {
        let file_path = PathBuf::from(path);
        let vault_file = self.manager.parse_file(&file_path).await?;

        let mut validator = CompositeValidator::new();

        // Add frontmatter validator if required
        if require_frontmatter || !required_fields.is_empty() {
            let mut fm_validator = FrontmatterValidator::new();
            if require_frontmatter {
                fm_validator = fm_validator.require_frontmatter();
            }
            for field in required_fields {
                fm_validator = fm_validator.require_field(field);
            }
            validator = validator.add_validator(Box::new(fm_validator));
        }

        // Add link validator if requested
        if check_links {
            validator = validator.add_validator(Box::new(LinkValidator::new()));
        }

        // Add content validator if min length specified
        if let Some(min) = min_length {
            let content_validator = ContentValidator::new().min_length(min);
            validator = validator.add_validator(Box::new(content_validator));
        }

        let report = validator.validate(&vault_file);
        let mut combined = report;
        if let Some(issue) = self.unreadable_frontmatter(&vault_file).await {
            combined.add_issue(issue);
        }

        Ok(self.convert_report(combined))
    }

    /// Validate entire vault (batch validation)
    pub async fn validate_vault(&self) -> Result<ValidationReportInfo> {
        // Cache-first: parsed notes validated against disk mtime, no re-scan.
        let files = self.manager.notes_validated().await;
        let mut combined_report = self.skipped_notes_report().await;

        // The validators aren't `Send`, so they are done with before the
        // one check that reads the disk.
        {
            let validator = CompositeValidator::default_rules();
            for vault_file in &files {
                combined_report.merge(validator.validate(vault_file));
            }
        }
        for vault_file in &files {
            if let Some(issue) = self.unreadable_frontmatter(vault_file).await {
                combined_report.add_issue(issue);
            }
        }

        Ok(self.convert_report(combined_report))
    }

    /// The issue for a note whose front matter block is there and can't be
    /// read as properties, if `vault_file` is one.
    ///
    /// The parser leaves such a note with no frontmatter at all, so the
    /// frontmatter rules have nothing to look at and the note used to pass.
    /// Obsidian shows the block as invalid properties, and every tool that
    /// reads a property (search filters, queries, tags) skips the note.
    async fn unreadable_frontmatter(
        &self,
        vault_file: &turbovault_core::VaultFile,
    ) -> Option<ValidationIssue> {
        let (reason, line, suggestion) =
            unreadable_frontmatter_at(&self.manager, vault_file).await?;
        let mut issue = ValidationIssue::new(
            Severity::Error,
            "frontmatter",
            format!(
                "The frontmatter can't be read, so the note has no properties or tags: {reason}"
            ),
        )
        .with_line(line)
        .with_suggestion(suggestion);
        issue.path = Some(vault_file.path.clone());
        Some(issue)
    }

    /// Validate vault with issue limit (for large vaults)
    pub async fn validate_vault_quick(&self, max_issues: usize) -> Result<ValidationReportInfo> {
        // Cache-first: parsed notes validated against disk mtime, no re-scan.
        let files = self.manager.notes_validated().await;
        let skipped = self.skipped_notes_report().await;

        let validator = CompositeValidator::default_rules();
        let mut combined_report = ValidationReport::new();
        for issue in skipped.issues.into_iter().take(max_issues) {
            combined_report.add_issue(issue);
        }

        for vault_file in &files {
            // Stop if we've hit the max issues
            if combined_report.total_issues() >= max_issues {
                break;
            }
            if let Some(issue) = self.unreadable_frontmatter(vault_file).await {
                combined_report.add_issue(issue);
                if combined_report.total_issues() >= max_issues {
                    break;
                }
            }
            let report = validator.validate(vault_file);
            let remaining = max_issues - combined_report.total_issues();
            for issue in report.issues.into_iter().take(remaining) {
                combined_report.add_issue(issue);
            }
        }

        Ok(self.convert_report(combined_report))
    }

    /// One error for each note the vault holds but couldn't index.
    ///
    /// The validators only see notes the index holds, so without this a note
    /// that was left out of it would be the one problem a vault-wide check
    /// never mentions.
    async fn skipped_notes_report(&self) -> ValidationReport {
        let mut report = ValidationReport::new();
        for skipped in self.manager.skipped_notes().await {
            let mut issue = ValidationIssue::new(
                Severity::Error,
                "index",
                format!(
                    "This note is not indexed, so search, links and the graph leave it out: {}",
                    skipped.reason
                ),
            )
            .with_suggestion(
                "Edit the note so it reads as UTF-8 Markdown; it is indexed again as soon as it changes",
            );
            issue.path = Some(skipped.path);
            report.add_issue(issue);
        }
        report
    }

    /// Convert ValidationReport to serializable format
    fn convert_report(&self, report: ValidationReport) -> ValidationReportInfo {
        ValidationReportInfo {
            passed: report.passed,
            total_issues: report.total_issues(),
            info_count: report.summary.info_count,
            warning_count: report.summary.warning_count,
            error_count: report.summary.error_count,
            critical_count: report.summary.critical_count,
            issues: report
                .issues
                .into_iter()
                .map(|issue| ValidationIssueInfo {
                    severity: Self::severity_to_string(issue.severity),
                    category: issue.category,
                    message: issue.message,
                    line: issue.line,
                    suggestion: issue.suggestion,
                    path: issue.path.map(|path| self.manager.relative_path(&path)),
                })
                .collect(),
        }
    }

    /// Convert Severity enum to string
    fn severity_to_string(severity: Severity) -> String {
        match severity {
            Severity::Info => "info".to_string(),
            Severity::Warning => "warning".to_string(),
            Severity::Error => "error".to_string(),
            Severity::Critical => "critical".to_string(),
            other => format!("{other:?}").to_lowercase(),
        }
    }
}

/// Why a note's front matter block can't be read as properties, when the
/// note has a block and it can't. `None` for a note with readable
/// frontmatter, an empty block or none.
pub(crate) async fn unreadable_frontmatter_reason(
    manager: &VaultManager,
    vault_file: &turbovault_core::VaultFile,
) -> Option<String> {
    unreadable_frontmatter_at(manager, vault_file)
        .await
        .map(|(reason, _, _)| reason)
}

/// [`unreadable_frontmatter_reason`], with the line of the note the parser
/// stopped at and a format-appropriate hint.
async fn unreadable_frontmatter_at(
    manager: &VaultManager,
    vault_file: &turbovault_core::VaultFile,
) -> Option<(String, usize, &'static str)> {
    use turbovault_parser::FrontmatterFormat;

    // The note's content is its body. Unless more than a byte order mark
    // came before it, the note opens with no block, and there is nothing
    // to read from disk for.
    let before_body = (vault_file.metadata.size as usize).saturating_sub(vault_file.content.len());
    if vault_file.frontmatter.is_some() || before_body <= 3 {
        return None;
    }
    let relative = manager.relative_path(&vault_file.path);
    let text = manager
        .read_file(std::path::Path::new(&relative))
        .await
        .ok()?;
    let block = turbovault_parser::frontmatter_block(&text)?;
    let written = &text[block.content.clone()];
    if written.trim().is_empty() {
        return None;
    }
    // Count `\n` and lone `\r` so classic Mac line endings report accurate lines.
    let prefix = &text.as_bytes()[..block.content.start];
    let first = (0..prefix.len())
        .filter(|&i| {
            prefix[i] == b'\n' || (prefix[i] == b'\r' && prefix.get(i + 1) != Some(&b'\n'))
        })
        .count()
        + 1;
    let suggestion = match block.format {
        FrontmatterFormat::Toml => {
            "Fix the TOML between the `+++` lines; edit_note can change it in place"
        }
        FrontmatterFormat::Json => {
            "Fix the JSON object between the `;;;` lines; edit_note can change it in place"
        }
        _ => "Fix the YAML between the `---` lines; edit_note can change it in place",
    };
    let reason = match block.format {
        FrontmatterFormat::Toml => turbovault_parser::parse_frontmatter_toml(written).err(),
        FrontmatterFormat::Json => turbovault_parser::parse_frontmatter_json(written).err(),
        _ => match turbovault_parser::parse_frontmatter_yaml::<serde_json::Value>(written) {
            Ok(serde_json::Value::Object(_)) => None,
            Ok(_) => Some("it is not a list of `key: value` properties".to_string()),
            Err(reason) => Some(reason),
        },
    }?;
    // Never deserialize a second time without the frontmatter budgets.
    let line = reason
        .rsplit_once(" at line ")
        .and_then(|(_, suffix)| suffix.split_whitespace().next())
        .and_then(|line| line.parse::<usize>().ok())
        .map(|line| first.saturating_add(line.saturating_sub(1)));
    Some((reason, line.unwrap_or(first), suggestion))
}
