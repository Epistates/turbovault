//! Template system for LLM-managed vault notes
//!
//! Enables LLMs to:
//! - Discover available templates
//! - Understand expected structure
//! - Create consistently-formatted notes
//! - Validate notes against templates

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use turbovault_core::Precondition;
use turbovault_vault::VaultManager;

/// Field types for template parameters:
///
/// - `Text`: a short line of text.
/// - `LongText`: free text that may span lines.
/// - `Date`: a date, `YYYY-MM-DD`.
/// - `Select(options)`: one of the listed options.
/// - `MultiSelect(options)`: comma-separated values, each one of the options.
/// - `Number`: a number.
/// - `Boolean`: `true`, `false`, `yes`, `no`, `1` or `0`.
// The variants are described here: a doc comment on each would change the
// enum's JSON Schema, splitting the unit variants out of their shared `enum`.
#[allow(missing_docs)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum TemplateFieldType {
    Text,
    LongText,
    Date,
    Select(Vec<String>),
    MultiSelect(Vec<String>),
    Number,
    Boolean,
}

/// Template field definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct TemplateField {
    /// The field's name, as its `{name}` placeholder spells it.
    pub name: String,
    /// What to put in it.
    pub description: String,
    /// What kind of value it takes.
    pub field_type: TemplateFieldType,
    /// Whether a note can't be created without it.
    pub required: bool,
    /// The value used when none is given.
    pub default_value: Option<String>,
    /// A sample value.
    pub example: Option<String>,
}

/// Complete template definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct TemplateDefinition {
    /// Template identifier (e.g., "feature-doc", "bug-report")
    pub id: String,
    /// Human-readable name
    pub name: String,
    /// Description of when/how to use
    pub description: String,
    /// Category (e.g., "documentation", "tasks", "research")
    pub category: String,
    /// Front matter template (YAML)
    #[serde(serialize_with = "sorted_map")]
    pub frontmatter_template: HashMap<String, String>,
    /// Fields LLM must fill in
    pub fields: Vec<TemplateField>,
    /// Content template with placeholders like {field_name}
    pub content_template: String,
    /// Example note created from this template
    pub example_output: String,
}

impl TemplateDefinition {
    /// Create builder for templates
    pub fn builder(id: impl Into<String>, name: impl Into<String>) -> TemplateBuilder {
        TemplateBuilder {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            category: "uncategorized".to_string(),
            frontmatter_template: HashMap::new(),
            fields: Vec::new(),
            content_template: String::new(),
            example_output: String::new(),
        }
    }

    /// Get all required fields
    pub fn required_fields(&self) -> Vec<&TemplateField> {
        self.fields.iter().filter(|f| f.required).collect()
    }

    /// Validate field value against type
    pub fn validate_field(&self, field_name: &str, value: &str) -> Result<(), String> {
        let field = self
            .fields
            .iter()
            .find(|f| f.name == field_name)
            .ok_or_else(|| format!("Field {} not found", field_name))?;

        #[allow(unreachable_patterns)] // Match all pattern types
        match &field.field_type {
            TemplateFieldType::Text | TemplateFieldType::LongText => {
                if value.is_empty() && field.required {
                    return Err(format!("Field {} is required", field_name));
                }
                Ok(())
            }
            TemplateFieldType::Date => {
                if chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_err() {
                    return Err(format!(
                        "Invalid date: {value}. Expected a calendar date, YYYY-MM-DD"
                    ));
                }
                Ok(())
            }
            TemplateFieldType::Select(options) => {
                if !options.contains(&value.to_string()) {
                    return Err(format!(
                        "Invalid option: {}. Expected one of: {:?}",
                        value, options
                    ));
                }
                Ok(())
            }
            TemplateFieldType::MultiSelect(options) => {
                let selected: Vec<&str> = value.split(',').map(|s| s.trim()).collect();
                for s in selected {
                    if !options.contains(&s.to_string()) {
                        return Err(format!(
                            "Invalid option: {}. Expected one of: {:?}",
                            s, options
                        ));
                    }
                }
                Ok(())
            }
            TemplateFieldType::Number => {
                let parsed = value
                    .parse::<f64>()
                    .map_err(|_| format!("Invalid number: {}", value))?;
                if !parsed.is_finite() {
                    return Err(format!("Invalid number (must be finite): {}", value));
                }
                Ok(())
            }
            TemplateFieldType::Boolean => match value.to_lowercase().as_str() {
                "true" | "false" | "yes" | "no" | "1" | "0" => Ok(()),
                _ => Err(format!("Invalid boolean: {}", value)),
            },
        }
    }
}

/// Builder for creating templates
pub struct TemplateBuilder {
    id: String,
    name: String,
    description: String,
    category: String,
    frontmatter_template: HashMap<String, String>,
    fields: Vec<TemplateField>,
    content_template: String,
    example_output: String,
}

impl TemplateBuilder {
    /// Set when and how to use the template.
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    /// Set the category; `uncategorized` if never set.
    pub fn category(mut self, cat: impl Into<String>) -> Self {
        self.category = cat.into();
        self
    }

    /// Add a frontmatter property; its value may hold `{field}` placeholders.
    pub fn add_frontmatter(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.frontmatter_template.insert(key.into(), value.into());
        self
    }

    /// Add a field the caller fills in.
    pub fn add_field(mut self, field: TemplateField) -> Self {
        self.fields.push(field);
        self
    }

    /// Set the note body, with `{field}` placeholders.
    pub fn content_template(mut self, template: impl Into<String>) -> Self {
        self.content_template = template.into();
        self
    }

    /// Set a sample of a note made from the template.
    pub fn example_output(mut self, example: impl Into<String>) -> Self {
        self.example_output = example.into();
        self
    }

    /// Finish the template.
    pub fn build(self) -> TemplateDefinition {
        TemplateDefinition {
            id: self.id,
            name: self.name,
            description: self.description,
            category: self.category,
            frontmatter_template: self.frontmatter_template,
            fields: self.fields,
            content_template: self.content_template,
            example_output: self.example_output,
        }
    }
}

/// Info about created note from template
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CreatedNoteInfo {
    /// Vault-relative path of the new note.
    pub path: String,
    /// Its `title` field value, empty if the template has none.
    pub title: String,
    /// The template it was made from.
    pub template_id: String,
    /// The first three lines of its content.
    pub content_preview: String,
}

/// Template engine for vault
pub struct TemplateEngine {
    /// The vault notes are created in.
    pub manager: Arc<VaultManager>,
    templates: HashMap<String, TemplateDefinition>,
}

impl TemplateEngine {
    /// Create new template engine
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self {
            manager,
            templates: Self::default_templates(),
        }
    }

    /// Get predefined templates for common vault patterns
    fn default_templates() -> HashMap<String, TemplateDefinition> {
        let mut templates = HashMap::new();

        // Documentation template
        let doc_template = TemplateDefinition::builder("doc", "Documentation")
            .description("Standard documentation note")
            .category("documentation")
            .add_frontmatter("type", "documentation")
            .add_frontmatter("status", "draft")
            .add_field(TemplateField {
                name: "title".to_string(),
                description: "Note title".to_string(),
                field_type: TemplateFieldType::Text,
                required: true,
                default_value: None,
                example: Some("User Authentication".to_string()),
            })
            .add_field(TemplateField {
                name: "summary".to_string(),
                description: "Brief summary".to_string(),
                field_type: TemplateFieldType::Text,
                required: true,
                default_value: None,
                example: Some("Explains how users authenticate in the system".to_string()),
            })
            .add_field(TemplateField {
                name: "tags".to_string(),
                description: "Comma-separated tags".to_string(),
                field_type: TemplateFieldType::MultiSelect(vec![
                    "architecture".to_string(),
                    "security".to_string(),
                    "guide".to_string(),
                ]),
                required: false,
                default_value: None,
                example: None,
            })
            .content_template(
                "# {title}\n\n{summary}\n\n## Overview\n\n## Details\n\n## Links\n- Related: [[]]"
                    .to_string(),
            )
            .example_output(
                "# User Authentication\n\nExplains JWT-based auth...\n\n## Overview\n...",
            )
            .build();
        templates.insert("doc".to_string(), doc_template);

        // Task template
        let task_template = TemplateDefinition::builder("task", "Task")
            .description("Action item or task")
            .category("tasks")
            .add_frontmatter("type", "task")
            .add_frontmatter("status", "todo")
            .add_field(TemplateField {
                name: "title".to_string(),
                description: "Task title".to_string(),
                field_type: TemplateFieldType::Text,
                required: true,
                default_value: None,
                example: Some("Implement user registration".to_string()),
            })
            .add_field(TemplateField {
                name: "priority".to_string(),
                description: "Priority level".to_string(),
                field_type: TemplateFieldType::Select(vec![
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                    "critical".to_string(),
                ]),
                required: true,
                default_value: Some("medium".to_string()),
                example: None,
            })
            .add_field(TemplateField {
                name: "due_date".to_string(),
                description: "Due date (YYYY-MM-DD)".to_string(),
                field_type: TemplateFieldType::Date,
                required: false,
                default_value: None,
                example: Some("2025-12-31".to_string()),
            })
            .content_template(
                "# {title}\n\n## Priority: {priority}\n\n## Description\n\n## Checklist\n- [ ] ",
            )
            .build();
        templates.insert("task".to_string(), task_template);

        // Research note template
        let research_template = TemplateDefinition::builder("research", "Research Note")
            .description("Research finding or investigation")
            .category("research")
            .add_frontmatter("type", "research")
            .add_field(TemplateField {
                name: "topic".to_string(),
                description: "Research topic".to_string(),
                field_type: TemplateFieldType::Text,
                required: true,
                default_value: None,
                example: Some("Rust async/await patterns".to_string()),
            })
            .add_field(TemplateField {
                name: "date_researched".to_string(),
                description: "Date of research (YYYY-MM-DD)".to_string(),
                field_type: TemplateFieldType::Date,
                required: true,
                default_value: None,
                example: None,
            })
            .content_template(
                "# {topic}\n\nResearched: {date_researched}\n\n## Key Findings\n\n## Sources\n\n## Related"
                    .to_string(),
            )
            .build();
        templates.insert("research".to_string(), research_template);

        templates
    }

    /// List all available templates, ordered by id.
    pub fn list_templates(&self) -> Vec<TemplateDefinition> {
        let mut templates: Vec<TemplateDefinition> = self.templates.values().cloned().collect();
        templates.sort_by(|a, b| a.id.cmp(&b.id));
        templates
    }

    /// Get template by ID
    pub fn get_template(&self, id: &str) -> Option<TemplateDefinition> {
        self.templates.get(id).cloned()
    }

    /// Register custom template
    pub fn register_template(&mut self, template: TemplateDefinition) {
        self.templates.insert(template.id.clone(), template);
    }

    /// Create note from template (LLM fills in fields)
    ///
    /// Strict create ([`Precondition::ExpectAbsent`]): both substrates refuse
    /// to clobber an existing path (write-substrate-layering M4d — the direct
    /// backend now matches git's create-by-default, not a blind overwrite).
    /// `message` is the git commit subject (ignored on direct).
    pub async fn create_from_template(
        &self,
        template_id: &str,
        file_path: &str,
        field_values: HashMap<String, String>,
        precondition: Precondition,
        message: &str,
    ) -> turbovault_core::Result<CreatedNoteInfo> {
        let (full_content, info) = self
            .compute_from_template(template_id, file_path, field_values)
            .await?;
        self.manager
            .write_file(Path::new(file_path), &full_content, precondition, message)
            .await?;
        Ok(info)
    }

    /// turbovault-gje: pure compute variant of [`Self::create_from_template`]
    /// — validates fields, renders the body + frontmatter, and returns
    /// `(full_content, CreatedNoteInfo)` without writing. Lets the MCP
    /// layer route the write through `WriteTools` (substrate-aware)
    /// instead of the `VaultManager`-direct path that bypassed the git
    /// backend's commit machinery.
    pub async fn compute_from_template(
        &self,
        template_id: &str,
        file_path: &str,
        field_values: HashMap<String, String>,
    ) -> turbovault_core::Result<(String, CreatedNoteInfo)> {
        let template = self.get_template(template_id).ok_or_else(|| {
            turbovault_core::Error::not_found(format!("Template {} not found", template_id))
        })?;

        // A field left out takes its default, and every value given is
        // checked against its field, required or not.
        let mut field_values = field_values;
        for field in &template.fields {
            if !field_values.contains_key(&field.name)
                && let Some(default) = &field.default_value
            {
                field_values.insert(field.name.clone(), default.clone());
            }
            match field_values.get(&field.name) {
                Some(value) => template
                    .validate_field(&field.name, value)
                    .map_err(turbovault_core::Error::validation_error)?,
                None if field.required => {
                    return Err(turbovault_core::Error::validation_error(format!(
                        "Missing required field: {}",
                        field.name
                    )));
                }
                None => {}
            }
        }

        // Sorted, so the same fields always write the same note.
        let mut frontmatter: std::collections::BTreeMap<String, serde_json::Value> = template
            .frontmatter_template
            .iter()
            .map(|(key, value)| (key.clone(), serde_json::Value::String(value.clone())))
            .collect();
        frontmatter.insert("template".to_string(), template_id.into());
        if let Some(title) = field_values.get("title") {
            frontmatter.insert("title".to_string(), title.clone().into());
        }
        // A field the body has no place for is kept as a property, so a
        // value given is never dropped: `due_date` on a task, `tags` on a
        // doc. A multi-select (and `tags`) is a list.
        for field in &template.fields {
            let Some(value) = field_values.get(&field.name) else {
                continue;
            };
            if field.name == "title"
                || template
                    .content_template
                    .contains(&format!("{{{}}}", field.name))
            {
                continue;
            }
            let property = if matches!(field.field_type, TemplateFieldType::MultiSelect(_))
                || field.name == "tags"
            {
                serde_json::Value::Array(
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|item| !item.is_empty())
                        .map(|item| item.trim_start_matches('#').to_string().into())
                        .collect(),
                )
            } else {
                value.clone().into()
            };
            frontmatter.insert(field.name.clone(), property);
        }

        let content = fill_placeholders(&template.content_template, &field_values);

        // Serialized, never formatted by hand: a value holding a newline or
        // `: ` is quoted as a string rather than becoming more keys.
        let frontmatter_yaml = yaml_serde::to_string(&frontmatter).map_err(|error| {
            turbovault_core::Error::other(format!("cannot write the note's frontmatter: {error}"))
        })?;
        let full_content = format!("---\n{frontmatter_yaml}---\n{content}");

        let info = CreatedNoteInfo {
            path: file_path.to_string(),
            title: field_values.get("title").cloned().unwrap_or_default(),
            template_id: template_id.to_string(),
            content_preview: content.lines().take(3).collect::<Vec<_>>().join("\n"),
        };
        Ok((full_content, info))
    }

    /// The notes created from `template_id` (their `template` property),
    /// as sorted vault-relative paths.
    pub async fn find_notes_from_template(
        &self,
        template_id: &str,
    ) -> turbovault_core::Result<Vec<String>> {
        let mut results: Vec<String> = self
            .manager
            .notes_validated()
            .await
            .into_iter()
            .filter(|note| {
                note.frontmatter
                    .as_ref()
                    .and_then(|fm| fm.data.get("template"))
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| t == template_id)
            })
            .map(|note| self.manager.relative_path(&note.path))
            .collect();
        results.sort();
        Ok(results)
    }
}

/// A string map serialized in key order, so the same template always
/// serializes the same way.
fn sorted_map<S: serde::Serializer>(
    map: &HashMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(map.iter().collect::<std::collections::BTreeMap<_, _>>())
}

/// `template` with each `{name}` that `values` has a value for replaced by
/// it, in one pass: text a value brings in is not searched for placeholders
/// again, so a value can't pull another field's value into itself.
fn fill_placeholders(template: &str, values: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after
            .find(['{', '}'])
            .filter(|&end| after.as_bytes()[end] == b'}')
            .and_then(|end| values.get(&after[..end]).map(|value| (end, value)))
        {
            Some((end, value)) => {
                out.push_str(value);
                rest = &after[end + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_template_builder() {
        let template = TemplateDefinition::builder("test", "Test Template")
            .description("A test template")
            .category("test")
            .build();

        assert_eq!(template.id, "test");
        assert_eq!(template.name, "Test Template");
        assert_eq!(template.category, "test");
    }

    #[test]
    fn test_field_validation() {
        let template = TemplateDefinition::builder("test", "Test")
            .add_field(TemplateField {
                name: "status".to_string(),
                description: "Status".to_string(),
                field_type: TemplateFieldType::Select(vec![
                    "open".to_string(),
                    "closed".to_string(),
                ]),
                required: true,
                default_value: None,
                example: None,
            })
            .build();

        assert!(template.validate_field("status", "open").is_ok());
        assert!(template.validate_field("status", "invalid").is_err());
    }

    #[test]
    fn test_date_validation() {
        let template = TemplateDefinition::builder("test", "Test")
            .add_field(TemplateField {
                name: "date".to_string(),
                description: "Date".to_string(),
                field_type: TemplateFieldType::Date,
                required: true,
                default_value: None,
                example: None,
            })
            .build();

        assert!(template.validate_field("date", "2025-12-31").is_ok());
        assert!(template.validate_field("date", "invalid").is_err());
    }

    #[test]
    fn test_default_templates() {
        // Create a test manager with proper config
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();
        let vault_path = temp_dir.path();

        let mut config = turbovault_core::ServerConfig::new();
        let vault_config = turbovault_core::VaultConfig::builder("test", vault_path)
            .build()
            .unwrap();
        config.vaults.push(vault_config);

        let manager = turbovault_vault::VaultManager::new(config).unwrap();
        let engine = TemplateEngine::new(Arc::new(manager));

        let templates = engine.list_templates();
        assert!(!templates.is_empty());
        assert!(engine.get_template("doc").is_some());
        assert!(engine.get_template("task").is_some());
        assert!(engine.get_template("research").is_some());
    }

    fn test_engine() -> (tempfile::TempDir, TemplateEngine) {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let mut config = turbovault_core::ServerConfig::new();
        config.vaults.push(
            turbovault_core::VaultConfig::builder("test", temp_dir.path())
                .build()
                .unwrap(),
        );
        let manager = turbovault_vault::VaultManager::new(config).unwrap();
        (temp_dir, TemplateEngine::new(Arc::new(manager)))
    }

    fn frontmatter_of(content: &str) -> serde_json::Map<String, serde_json::Value> {
        let yaml = content
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .map(|(yaml, _)| yaml)
            .expect("frontmatter block");
        yaml_serde::from_str(yaml).expect("frontmatter is valid YAML")
    }

    /// A field value is data. A newline or `: ` in a title must not add
    /// keys to the note's frontmatter or break its YAML.
    #[tokio::test]
    async fn field_values_cannot_inject_frontmatter() {
        let (_dir, engine) = test_engine();
        let fields = HashMap::from([
            (
                "title".to_string(),
                "Plan: phase 1\nstatus: published\ntemplate: other".to_string(),
            ),
            ("summary".to_string(), "Summary".to_string()),
        ]);
        let (content, _) = engine
            .compute_from_template("doc", "plan.md", fields)
            .await
            .unwrap();

        let frontmatter = frontmatter_of(&content);
        assert_eq!(frontmatter["status"], "draft");
        assert_eq!(frontmatter["template"], "doc");
        assert_eq!(
            frontmatter["title"],
            "Plan: phase 1\nstatus: published\ntemplate: other"
        );
    }

    /// Placeholders are filled once: a value that itself contains
    /// `{summary}` is written as is, not filled in turn.
    #[tokio::test]
    async fn placeholders_are_filled_in_one_pass() {
        let (_dir, engine) = test_engine();
        let fields = HashMap::from([
            ("title".to_string(), "About {summary}".to_string()),
            ("summary".to_string(), "Short {title}".to_string()),
        ]);
        let (content, _) = engine
            .compute_from_template("doc", "about.md", fields)
            .await
            .unwrap();

        assert!(content.contains("# About {summary}\n"), "{content}");
        assert!(content.contains("\nShort {title}\n"), "{content}");
    }
    #[test]
    fn fill_placeholders_leaves_unknown_braces() {
        let values = HashMap::from([("a".to_string(), "1".to_string())]);
        assert_eq!(
            fill_placeholders("{a} {b} {{a}} { {", &values),
            "1 {b} {1} { {"
        );
    }
}
