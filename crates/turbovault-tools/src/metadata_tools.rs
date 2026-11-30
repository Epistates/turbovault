//! Metadata query tools for finding and extracting file metadata

use crate::file_tools::split_frontmatter;
use crate::frontmatter_edit::NoteFrontmatter;
use crate::read_modify_write::{Change, read_modify_write};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use turbovault_core::Precondition;
use turbovault_core::prelude::*;
use turbovault_core::property_tags;
use turbovault_parser::parse_tags;
use turbovault_vault::VaultManager;

/// Metadata query filter
#[derive(Debug, Clone)]
pub enum QueryFilter {
    /// The property equals the value.
    Equals(String, Value),
    /// The property is a number greater than this.
    GreaterThan(String, f64),
    /// The property is a number less than this.
    LessThan(String, f64),
    /// The property's text contains this.
    Contains(String, String),
    /// Every filter holds.
    And(Vec<QueryFilter>),
    /// Any filter holds.
    Or(Vec<QueryFilter>),
}

impl QueryFilter {
    /// Check if metadata matches this filter
    fn matches(&self, metadata: &HashMap<String, Value>) -> bool {
        match self {
            QueryFilter::Equals(key, expected) => metadata.get(key) == Some(expected),
            QueryFilter::GreaterThan(key, threshold) => {
                if let Some(Value::Number(num)) = metadata.get(key)
                    && let Some(n) = num.as_f64()
                {
                    return n > *threshold;
                }
                false
            }
            QueryFilter::LessThan(key, threshold) => {
                if let Some(Value::Number(num)) = metadata.get(key)
                    && let Some(n) = num.as_f64()
                {
                    return n < *threshold;
                }
                false
            }
            QueryFilter::Contains(key, substring) => metadata
                .get(key)
                .and_then(|v| v.as_str())
                .map(|s| s.contains(substring))
                .unwrap_or(false),
            QueryFilter::And(filters) => filters.iter().all(|f| f.matches(metadata)),
            QueryFilter::Or(filters) => filters.iter().any(|f| f.matches(metadata)),
        }
    }
}

/// Parse simple query patterns
/// Examples:
/// - 'status: "draft"' → Equals("status", String("draft"))
/// - 'priority > 3' → GreaterThan("priority", 3.0)
/// - 'priority < 5' → LessThan("priority", 5.0)
/// - 'tags: contains("important")' → Contains("tags", "important")
fn parse_query(pattern: &str) -> Result<QueryFilter> {
    let pattern = pattern.trim();

    // Try: key: "value" (equals string)
    if let Some(colon_pos) = pattern.find(':') {
        let key = pattern[..colon_pos].trim();
        let rest = pattern[colon_pos + 1..].trim();

        // Check for string literal. Strip the quotes one after the other: a
        // lone `"` both starts and ends with one, and slicing both off at once
        // panicked on it.
        if let Some(value) = strip_quotes(rest) {
            return Ok(QueryFilter::Equals(
                key.to_string(),
                Value::String(value.to_string()),
            ));
        }

        // Check for contains()
        if let Some(inner) = rest
            .strip_prefix("contains(")
            .and_then(|r| r.strip_suffix(')'))
            && let Some(substring) = strip_quotes(inner)
        {
            return Ok(QueryFilter::Contains(
                key.to_string(),
                substring.to_string(),
            ));
        }
    }

    // Try: key > number
    if let Some(gt_pos) = pattern.find(" > ") {
        let key = pattern[..gt_pos].trim();
        let rest = pattern[gt_pos + 3..].trim();
        if let Ok(num) = rest.parse::<f64>() {
            return Ok(QueryFilter::GreaterThan(key.to_string(), num));
        }
    }

    // Try: key < number
    if let Some(lt_pos) = pattern.find(" < ") {
        let key = pattern[..lt_pos].trim();
        let rest = pattern[lt_pos + 3..].trim();
        if let Ok(num) = rest.parse::<f64>() {
            return Ok(QueryFilter::LessThan(key.to_string(), num));
        }
    }

    Err(Error::validation_error(format!(
        "Unable to parse query pattern: {}. Use `key: \"value\"`, `key: contains(\"text\")`, `key > 3` or `key < 3`",
        pattern
    )))
}

/// The text between a pair of double quotes, if `s` is exactly one quoted
/// string.
fn strip_quotes(s: &str) -> Option<&str> {
    s.strip_prefix('"')?.strip_suffix('"')
}

/// Metadata tools for querying and extracting file metadata
pub struct MetadataTools {
    /// The vault whose frontmatter is queried.
    pub manager: Arc<VaultManager>,
}

impl MetadataTools {
    /// Create new metadata tools
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Query files by metadata pattern
    pub async fn query_metadata(&self, pattern: &str) -> Result<Value> {
        let filter = parse_query(pattern)?;
        let vault_files = self.manager.notes_validated().await;
        let mut matches = Vec::new();

        for vault_file in vault_files {
            if !turbovault_core::is_note(&vault_file.path) {
                continue;
            }
            if let Some(frontmatter) = &vault_file.frontmatter
                && filter.matches(&frontmatter.data)
            {
                let display_path = self.manager.relative_path(&vault_file.path);

                matches.push(json!({
                    "path": display_path,
                    "metadata": frontmatter.data
                }));
            }
        }
        // The cache has no order of its own; sorting by path makes the
        // result, and any page of it, the same on every call.
        matches.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));

        Ok(json!({
            "query": pattern,
            "matched": matches.len(),
            "files": matches
        }))
    }

    /// Update frontmatter of a note without touching content
    ///
    /// # Arguments
    /// * `path` - Relative path to note in vault
    /// * `frontmatter` - JSON object with frontmatter keys to set
    /// * `merge` - If true, deep-merge into existing frontmatter. If false, replace entirely.
    /// * `precondition` - A caller's `ExpectBlob` is checked as it is. One
    ///   that doesn't name the note's content (`ExpectExists`, `Blind`) is
    ///   tightened to the text this call read, and the update is worked out
    ///   again if another change lands first, so parallel updates of one
    ///   note all land.
    pub async fn update_frontmatter(
        &self,
        path: &str,
        frontmatter: serde_json::Map<String, Value>,
        merge: bool,
        precondition: Precondition,
        message: &str,
    ) -> Result<Value> {
        read_modify_write(
            &self.manager,
            &PathBuf::from(path),
            &precondition,
            message,
            |existing| {
                let content = existing.ok_or_else(|| Error::file_not_found(path))?;
                let (updated, report) =
                    updated_frontmatter(path, content, frontmatter.clone(), merge)?;
                let report = self.with_hash(report, updated.as_deref().unwrap_or(content))?;
                Ok(match updated {
                    Some(content) => Change::Write { content, report },
                    None => Change::Unchanged(report),
                })
            },
        )
        .await
    }

    /// turbovault-gje: pure compute variant of [`Self::update_frontmatter`]
    /// — does the read + deep merge + reconstruct work and returns the
    /// new content + summary JSON, but does NOT write. Lets the MCP
    /// layer route the write through `WriteTools` (substrate-aware)
    /// instead of the `VaultManager`-direct path that bypassed the git
    /// backend's commit machinery.
    pub async fn compute_update_frontmatter(
        &self,
        path: &str,
        frontmatter: serde_json::Map<String, Value>,
        merge: bool,
    ) -> Result<(String, Value)> {
        let file_path = PathBuf::from(path);
        let content = self.manager.read_file(&file_path).await?;
        let (updated, info) = updated_frontmatter(path, &content, frontmatter, merge)?;
        let content = updated.unwrap_or(content);
        let info = self.with_hash(info, &content)?;
        Ok((content, info))
    }

    /// Manage tags on a note (add, remove, list)
    ///
    /// - "list": Returns both frontmatter tags AND inline #tags from content
    /// - "add": Adds tags to frontmatter tags array (creates if missing)
    /// - "remove": Removes tags from frontmatter tags array
    ///
    /// `precondition` is handled as [`Self::update_frontmatter`] handles it,
    /// so parallel tag changes to one note all land.
    pub async fn manage_tags(
        &self,
        path: &str,
        operation: &str,
        tags: Option<&[String]>,
        precondition: Precondition,
        message: &str,
    ) -> Result<Value> {
        read_modify_write(
            &self.manager,
            &PathBuf::from(path),
            &precondition,
            message,
            |existing| {
                let content = existing.ok_or_else(|| Error::file_not_found(path))?;
                let (updated, report) = managed_tags(path, content, operation, tags)?;
                let report =
                    self.with_tags_hash(report, operation, updated.as_deref().unwrap_or(content))?;
                Ok(match updated {
                    Some(content) => Change::Write { content, report },
                    None => Change::Unchanged(report),
                })
            },
        )
        .await
    }

    /// turbovault-gje: pure compute variant of [`Self::manage_tags`].
    /// Returns `(Some(new_content), info)` for add/remove (write needed)
    /// and `(None, info)` for `list` (read-only). Lets the MCP layer
    /// route writes through `WriteTools` instead of `VaultManager`.
    pub async fn compute_manage_tags(
        &self,
        path: &str,
        operation: &str,
        tags: Option<&[String]>,
    ) -> Result<(Option<String>, Value)> {
        let file_path = PathBuf::from(path);
        let content = self.manager.read_file(&file_path).await?;
        let (updated, info) = managed_tags(path, &content, operation, tags)?;
        let info = self.with_tags_hash(info, operation, updated.as_deref().unwrap_or(&content))?;
        Ok((updated, info))
    }

    /// [`Self::with_hash`] for a tag operation. Listing is a read of the
    /// tags, not a change to the note, and its result is the tags alone.
    fn with_tags_hash(&self, report: Value, operation: &str, content: &str) -> Result<Value> {
        if operation == "list" {
            Ok(report)
        } else {
            self.with_hash(report, content)
        }
    }

    /// `report` with `hash`: the version token of the note once it holds
    /// `content`, in the form this vault's backend uses. It is what a read
    /// of the note then reports, so the caller's next change can pass it as
    /// `expected_hash` without reading the note again.
    fn with_hash(&self, mut report: Value, content: &str) -> Result<Value> {
        report["hash"] = json!(self.manager.hash_bytes(content.as_bytes())?);
        Ok(report)
    }

    /// Get metadata value from a file by key (supports dot notation for nested keys)
    pub async fn get_metadata_value(&self, file: &str, key: &str) -> Result<Value> {
        // Resolve file path
        let file_path = PathBuf::from(file);

        // Parse file
        let vault_file = self.manager.parse_file(&file_path).await?;

        // Extract frontmatter
        let frontmatter = vault_file
            .frontmatter
            .ok_or_else(|| Error::not_found("No frontmatter in file".to_string()))?;

        // Handle nested keys: "a.b.c" → drill down
        let mut current: &Value = &Value::Object(serde_json::Map::from_iter(
            frontmatter.data.iter().map(|(k, v)| (k.clone(), v.clone())),
        ));

        for part in key.split('.') {
            current = current
                .get(part)
                .ok_or_else(|| Error::not_found(format!("Key not found: {}", key)))?;
        }

        Ok(json!({
            "file": file,
            "key": key,
            "value": current
        }))
    }
}

/// What `update_frontmatter` does to the note `content`: its new text, or
/// `None` when the note already holds what was asked for, and the summary to
/// report. Pure: reads and writes nothing.
///
/// With `merge`, `frontmatter` is applied as a JSON Merge Patch
/// ([`merge_patch`]). Without it, `frontmatter` is the whole of the note's
/// frontmatter afterwards. Either way the block is edited in place: only the
/// keys whose value changes are rewritten.
fn updated_frontmatter(
    path: &str,
    content: &str,
    frontmatter: serde_json::Map<String, Value>,
    merge: bool,
) -> Result<(Option<String>, Value)> {
    let existing = NoteFrontmatter::read(path, content)?;
    let target = if merge {
        let mut merged = existing.data().clone();
        merge_patch(&mut merged, frontmatter);
        merged
    } else {
        frontmatter
    };

    let edit = existing.rewritten(&target);
    let changed = edit.changed();
    let info = json!({
        "path": path,
        "status": if changed { "updated" } else { "unchanged" },
        "merge": merge,
        "keys_set": edit.keys_set,
        "keys_removed": edit.keys_removed,
    });
    Ok((changed.then_some(edit.content), info))
}

/// Apply `patch` to `target` as a JSON Merge Patch (RFC 7386): a `null`
/// removes its key, an object is merged into the object already there, and
/// any other value replaces what was there. A list is replaced whole.
fn merge_patch(target: &mut serde_json::Map<String, Value>, patch: serde_json::Map<String, Value>) {
    for (key, value) in patch {
        match value {
            Value::Null => {
                // `shift_remove` keeps the other keys in the order written.
                target.shift_remove(&key);
            }
            Value::Object(patch) => {
                let existing = target
                    .entry(key)
                    .or_insert_with(|| Value::Object(serde_json::Map::new()));
                if !existing.is_object() {
                    *existing = Value::Object(serde_json::Map::new());
                }
                if let Value::Object(existing) = existing {
                    merge_patch(existing, patch);
                }
            }
            value => {
                target.insert(key, value);
            }
        }
    }
}

/// What `manage_tags` does to the note `content`: its new text, or `None`
/// when the operation changes nothing (always, for `list`), and the summary
/// to report. Pure: reads and writes nothing.
fn managed_tags(
    path: &str,
    content: &str,
    operation: &str,
    tags: Option<&[String]>,
) -> Result<(Option<String>, Value)> {
    match operation {
        "list" => {
            // Get frontmatter tags
            let (yaml_str, body) = split_frontmatter(content);
            let fm_tags: Vec<String> = if let Some(yaml) = &yaml_str {
                let fm: serde_json::Map<String, Value> =
                    turbovault_parser::parse_frontmatter_yaml(yaml).map_err(|e| {
                        Error::parse_error(format!("Failed to parse frontmatter YAML: {}", e))
                    })?;
                property_tags(fm.get("tags"))
            } else {
                vec![]
            };

            // Get inline tags from content
            let parsed_tags = parse_tags(&body);
            let inline_tags: Vec<String> = parsed_tags.into_iter().map(|t| t.name).collect();

            // Deduplicate, preserving order
            let mut seen = HashSet::new();
            let mut all_tags = Vec::new();
            for tag in fm_tags.iter().chain(inline_tags.iter()) {
                let normalized = tag.strip_prefix('#').unwrap_or(tag).to_string();
                if seen.insert(normalized.clone()) {
                    all_tags.push(normalized);
                }
            }

            Ok((
                None,
                json!({
                    "path": path,
                    "frontmatter_tags": fm_tags,
                    "inline_tags": inline_tags,
                    "all_tags": all_tags
                }),
            ))
        }
        "add" => {
            let tags_to_add = tags
                .ok_or_else(|| {
                    Error::validation_error("Tags array required for 'add' operation".to_string())
                })?
                .iter()
                .map(|tag| tag_to_add(tag))
                .collect::<Result<Vec<_>>>()?;

            let frontmatter = NoteFrontmatter::read(path, content)?;
            let existing_tags = tags_to_rewrite(frontmatter.data().get("tags"));
            let mut tags = existing_tags.clone();
            for tag in tags_to_add {
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
            // Every tag is there already. The note is left alone, the way it
            // is written included.
            if tags.len() == existing_tags.len() {
                return Ok((None, tags_report(path, "add", &tags, "unchanged")));
            }

            let edit = frontmatter.rewritten(&with_tags(frontmatter.data(), &tags));
            Ok((
                Some(edit.content),
                tags_report(path, "add", &tags, "updated"),
            ))
        }
        "remove" => {
            let tags_to_remove: HashSet<&str> = tags
                .ok_or_else(|| {
                    Error::validation_error(
                        "Tags array required for 'remove' operation".to_string(),
                    )
                })?
                .iter()
                .map(|tag| tag.strip_prefix('#').unwrap_or(tag))
                .collect();

            let frontmatter = NoteFrontmatter::read(path, content)?;
            if frontmatter.data().is_empty() {
                return Ok((None, tags_report(path, "remove", &[], "no_frontmatter")));
            }

            let existing_tags = tags_to_rewrite(frontmatter.data().get("tags"));
            let remaining: Vec<String> = existing_tags
                .iter()
                .filter(|tag| !tags_to_remove.contains(tag.as_str()))
                .cloned()
                .collect();
            // The note has none of these tags, so there is nothing to take
            // out, and no empty `tags` list to add.
            if remaining.len() == existing_tags.len() {
                return Ok((None, tags_report(path, "remove", &remaining, "unchanged")));
            }

            let edit = frontmatter.rewritten(&with_tags(frontmatter.data(), &remaining));
            Ok((
                Some(edit.content),
                tags_report(path, "remove", &remaining, "updated"),
            ))
        }
        other => Err(Error::validation_error(format!(
            "Invalid tag operation '{}'. Must be 'add', 'remove', or 'list'",
            other
        ))),
    }
}

/// What `manage_tags` reports for an add or a remove: the frontmatter tags
/// the note has afterwards, and whether the call changed them.
fn tags_report(path: &str, operation: &str, tags: &[String], status: &str) -> Value {
    json!({
        "path": path,
        "operation": operation,
        "tags": tags,
        "status": status,
    })
}

/// `data` with its `tags` property set to the list `tags`.
fn with_tags(
    data: &serde_json::Map<String, Value>,
    tags: &[String],
) -> serde_json::Map<String, Value> {
    let mut target = data.clone();
    target.insert("tags".to_string(), json!(tags));
    target
}

/// A tag as `manage_tags` adds it: without the `#` it may be written with.
///
/// Text that can't be a tag is refused. Obsidian reads a tag up to the first
/// space and never reads digits alone as one (`#1984` is a number), so adding
/// either would put something in the list that isn't a tag anywhere else.
fn tag_to_add(written: &str) -> Result<String> {
    let tag = written.strip_prefix('#').unwrap_or(written);
    let problem = if tag.is_empty() {
        "it is empty"
    } else if tag.chars().any(char::is_whitespace) {
        "a tag has no spaces. Use `-`, `_` or `/` in their place (`project/alpha`), and pass \
         each tag as its own item"
    } else if tag.chars().all(|c| c.is_ascii_digit()) {
        "a tag needs at least one character that isn't a digit, such as `y1984`"
    } else {
        return Ok(tag.to_string());
    };
    Err(Error::validation_error(format!(
        "{written:?} can't be a tag: {problem}"
    )))
}

/// The tags a rewrite of the `tags` property starts from.
///
/// A list reads as Obsidian reads it ([`property_tags`]). A string is the
/// format Obsidian 1.9 stopped reading (`tags: work, personal` or
/// `tags: work personal`); Obsidian ignores it, but a rewrite that did too
/// would drop the tags it holds. They are split out instead, so the rewrite
/// writes them back as the list Obsidian expects, as its format converter
/// does. A tag cannot contain a space, so commas and whitespace both split.
fn tags_to_rewrite(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(legacy)) => legacy
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(|tag| tag.strip_prefix('#').unwrap_or(tag))
            .filter(|tag| !tag.is_empty())
            .map(str::to_string)
            .collect(),
        value => property_tags(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lone `"` both starts and ends with a quote, so stripping one from
    /// each end sliced `[1..0]` and panicked on the client's own input.
    #[test]
    fn an_unterminated_quote_is_a_parse_error_not_a_panic() {
        for pattern in [r#"status:""#, r#"status: ""#, r#"tags: contains(")"#] {
            assert!(
                parse_query(pattern).is_err(),
                "{pattern:?} should not parse"
            );
        }
    }

    #[test]
    fn an_empty_quoted_value_still_parses() {
        let filter = parse_query(r#"status: """#).unwrap();
        assert!(matches!(filter, QueryFilter::Equals(_, Value::String(ref s)) if s.is_empty()));
        let filter = parse_query(r#"tags: contains("")"#).unwrap();
        assert!(matches!(filter, QueryFilter::Contains(_, ref s) if s.is_empty()));
    }

    #[test]
    fn test_parse_query_equals_string() {
        let filter = parse_query(r#"status: "draft""#).unwrap();
        assert!(matches!(filter, QueryFilter::Equals(_, _)));
    }

    #[test]
    fn test_parse_query_greater_than() {
        let filter = parse_query("priority > 3").unwrap();
        assert!(matches!(filter, QueryFilter::GreaterThan(_, _)));
    }

    #[test]
    fn test_parse_query_less_than() {
        let filter = parse_query("priority < 5").unwrap();
        assert!(matches!(filter, QueryFilter::LessThan(_, _)));
    }

    #[test]
    fn test_parse_query_contains() {
        let filter = parse_query(r#"tags: contains("important")"#).unwrap();
        assert!(matches!(filter, QueryFilter::Contains(_, _)));
    }

    #[test]
    fn test_filter_matches_equals() {
        let mut metadata = HashMap::new();
        metadata.insert("status".to_string(), Value::String("draft".to_string()));

        let filter = QueryFilter::Equals("status".to_string(), Value::String("draft".to_string()));
        assert!(filter.matches(&metadata));

        let filter_no_match =
            QueryFilter::Equals("status".to_string(), Value::String("active".to_string()));
        assert!(!filter_no_match.matches(&metadata));
    }

    #[test]
    fn test_filter_matches_greater_than() {
        let mut metadata = HashMap::new();
        metadata.insert(
            "priority".to_string(),
            Value::Number(serde_json::Number::from(5)),
        );

        let filter = QueryFilter::GreaterThan("priority".to_string(), 3.0);
        assert!(filter.matches(&metadata));

        let filter_no_match = QueryFilter::GreaterThan("priority".to_string(), 5.0);
        assert!(!filter_no_match.matches(&metadata));
    }

    #[test]
    fn test_filter_matches_contains() {
        let mut metadata = HashMap::new();
        metadata.insert(
            "tags".to_string(),
            Value::String("important task".to_string()),
        );

        let filter = QueryFilter::Contains("tags".to_string(), "important".to_string());
        assert!(filter.matches(&metadata));

        let filter_no_match = QueryFilter::Contains("tags".to_string(), "urgent".to_string());
        assert!(!filter_no_match.matches(&metadata));
    }

    #[test]
    fn test_filter_matches_and() {
        let mut metadata = HashMap::new();
        metadata.insert("status".to_string(), Value::String("draft".to_string()));
        metadata.insert(
            "priority".to_string(),
            Value::Number(serde_json::Number::from(5)),
        );

        let filter = QueryFilter::And(vec![
            QueryFilter::Equals("status".to_string(), Value::String("draft".to_string())),
            QueryFilter::GreaterThan("priority".to_string(), 3.0),
        ]);
        assert!(filter.matches(&metadata));

        let filter_no_match = QueryFilter::And(vec![
            QueryFilter::Equals("status".to_string(), Value::String("draft".to_string())),
            QueryFilter::GreaterThan("priority".to_string(), 5.0),
        ]);
        assert!(!filter_no_match.matches(&metadata));
    }

    #[test]
    fn test_extract_tags_strips_hash_prefix() {
        let val = serde_json::json!(["#work", "personal", "#urgent"]);
        let tags = tags_to_rewrite(Some(&val));
        assert_eq!(tags, vec!["work", "personal", "urgent"]);
    }

    #[test]
    fn test_extract_tags_from_comma_string() {
        let val = serde_json::json!("#work, personal, #urgent");
        let tags = tags_to_rewrite(Some(&val));
        assert_eq!(tags, vec!["work", "personal", "urgent"]);
    }

    // ==================== tags_to_rewrite edge cases ====================

    #[test]
    fn test_tags_to_rewrite_none() {
        let tags = tags_to_rewrite(None);
        assert!(tags.is_empty());
    }

    #[test]
    fn test_tags_to_rewrite_null() {
        let val = Value::Null;
        let tags = tags_to_rewrite(Some(&val));
        assert!(tags.is_empty());
    }

    #[test]
    fn test_tags_to_rewrite_number() {
        let val = serde_json::json!(42);
        let tags = tags_to_rewrite(Some(&val));
        assert!(tags.is_empty());
    }

    #[test]
    fn test_tags_to_rewrite_empty_array() {
        let val = serde_json::json!([]);
        let tags = tags_to_rewrite(Some(&val));
        assert!(tags.is_empty());
    }

    #[test]
    fn test_tags_to_rewrite_array_with_non_string_elements() {
        let val = serde_json::json!([1, null, "valid", true]);
        let tags = tags_to_rewrite(Some(&val));
        assert_eq!(tags, vec!["valid"]);
    }

    #[test]
    fn test_tags_to_rewrite_comma_string_empty_segments() {
        let val = serde_json::json!(" , ,,");
        let tags = tags_to_rewrite(Some(&val));
        assert!(tags.is_empty());
    }

    #[test]
    fn test_tags_to_rewrite_comma_string_whitespace() {
        let val = serde_json::json!(" work , personal ");
        let tags = tags_to_rewrite(Some(&val));
        assert_eq!(tags, vec!["work", "personal"]);
    }

    #[test]
    fn test_tags_to_rewrite_space_separated_string() {
        let val = serde_json::json!("work #personal  urgent");
        let tags = tags_to_rewrite(Some(&val));
        assert_eq!(tags, vec!["work", "personal", "urgent"]);
    }

    // ==================== parse_query edge cases ====================

    #[test]
    fn test_parse_query_contains_missing_quotes() {
        // contains(important) without quotes should fail
        let result = parse_query(r#"tags: contains(important)"#);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_query_key_with_colon_in_value() {
        let filter = parse_query(r#"url: "http://example.com""#).unwrap();
        assert!(matches!(filter, QueryFilter::Equals(_, _)));
        if let QueryFilter::Equals(key, Value::String(val)) = filter {
            assert_eq!(key, "url");
            assert_eq!(val, "http://example.com");
        } else {
            panic!("Expected Equals filter");
        }
    }

    #[test]
    fn test_parse_query_leading_trailing_whitespace() {
        let filter = parse_query(r#"  status: "draft"  "#).unwrap();
        assert!(matches!(filter, QueryFilter::Equals(_, _)));
    }

    // ==================== QueryFilter::matches edge cases ====================

    #[test]
    fn test_filter_matches_greater_than_missing_key() {
        let metadata = HashMap::new();
        let filter = QueryFilter::GreaterThan("missing".to_string(), 3.0);
        assert!(!filter.matches(&metadata));
    }

    #[test]
    fn test_filter_matches_greater_than_non_numeric() {
        let mut metadata = HashMap::new();
        metadata.insert("priority".to_string(), Value::String("high".to_string()));
        let filter = QueryFilter::GreaterThan("priority".to_string(), 3.0);
        assert!(!filter.matches(&metadata));
    }

    #[test]
    fn test_filter_matches_less_than_boundary() {
        let mut metadata = HashMap::new();
        metadata.insert(
            "priority".to_string(),
            Value::Number(serde_json::Number::from(5)),
        );
        // Exactly equal should NOT match LessThan
        let filter = QueryFilter::LessThan("priority".to_string(), 5.0);
        assert!(!filter.matches(&metadata));
    }

    #[test]
    fn test_filter_matches_contains_non_string_value() {
        let mut metadata = HashMap::new();
        metadata.insert("tags".to_string(), serde_json::json!(["a", "b"]));
        let filter = QueryFilter::Contains("tags".to_string(), "a".to_string());
        assert!(!filter.matches(&metadata)); // Array is not a string
    }

    #[test]
    fn test_filter_matches_and_empty() {
        let metadata = HashMap::new();
        let filter = QueryFilter::And(vec![]);
        assert!(filter.matches(&metadata)); // all() on empty is true
    }

    #[test]
    fn test_filter_matches_or_empty() {
        let metadata = HashMap::new();
        let filter = QueryFilter::Or(vec![]);
        assert!(!filter.matches(&metadata)); // any() on empty is false
    }

    #[test]
    fn test_filter_matches_or() {
        let mut metadata = HashMap::new();
        metadata.insert("status".to_string(), Value::String("draft".to_string()));

        let filter = QueryFilter::Or(vec![
            QueryFilter::Equals("status".to_string(), Value::String("active".to_string())),
            QueryFilter::Equals("status".to_string(), Value::String("draft".to_string())),
        ]);
        assert!(filter.matches(&metadata));

        let filter_no_match = QueryFilter::Or(vec![
            QueryFilter::Equals("status".to_string(), Value::String("archived".to_string())),
            QueryFilter::Equals("status".to_string(), Value::String("active".to_string())),
        ]);
        assert!(!filter_no_match.matches(&metadata));
    }

    // ── query_metadata integration ───────────────────────────────────────────

    fn make_manager(vault_dir: &std::path::Path) -> std::sync::Arc<turbovault_vault::VaultManager> {
        use turbovault_core::{ServerConfig, VaultConfig};
        let mut config = ServerConfig::new();
        config
            .vaults
            .push(VaultConfig::builder("test", vault_dir).build().unwrap());
        std::sync::Arc::new(turbovault_vault::VaultManager::new(config).unwrap())
    }

    #[tokio::test]
    async fn test_query_metadata_returns_matching_files() {
        let temp_dir = tempfile::TempDir::new().unwrap();

        std::fs::write(
            temp_dir.path().join("match.md"),
            "---\nstatus: \"active\"\n---\n# Match",
        )
        .unwrap();
        std::fs::write(
            temp_dir.path().join("no_match.md"),
            "---\nstatus: \"draft\"\n---\n# No match",
        )
        .unwrap();

        let manager = make_manager(temp_dir.path());
        manager.initialize().await.unwrap();
        let tools = MetadataTools::new(manager);

        let result = tools.query_metadata(r#"status: "active""#).await.unwrap();
        assert_eq!(result["matched"], 1);
        assert_eq!(result["files"][0]["metadata"]["status"], "active");
    }

    #[tokio::test]
    async fn test_query_metadata_returns_empty_on_no_match() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            temp_dir.path().join("note.md"),
            "---\nstatus: \"draft\"\n---\n# Note",
        )
        .unwrap();

        let manager = make_manager(temp_dir.path());
        manager.initialize().await.unwrap();
        let tools = MetadataTools::new(manager);

        let result = tools
            .query_metadata(r#"status: "published""#)
            .await
            .unwrap();
        assert_eq!(result["matched"], 0);
    }

    #[tokio::test]
    async fn test_query_metadata_reflects_external_modification() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let path = temp_dir.path().join("note.md");
        std::fs::write(&path, "---\nstatus: \"draft\"\n---\n# Note").unwrap();

        let manager = make_manager(temp_dir.path());
        manager.initialize().await.unwrap();
        let tools = MetadataTools::new(manager);

        // Initially matches "draft", not "published".
        let before = tools.query_metadata(r#"status: "draft""#).await.unwrap();
        assert_eq!(before["matched"], 1);

        // External write — sleep to ensure mtime advances.
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        std::fs::write(&path, "---\nstatus: \"published\"\n---\n# Note").unwrap();

        // Reconciled explicitly rather than by querying twice: the freshness
        // gate is debounced, so back-to-back calls deliberately share one pass.
        // This asserts what the query answers once a pass has run, which is the
        // part this test is about.
        tools.manager.reconcile_now().await;

        // After external modification, cache is invalidated and query reflects new state.
        let after_draft = tools.query_metadata(r#"status: "draft""#).await.unwrap();
        let after_published = tools
            .query_metadata(r#"status: "published""#)
            .await
            .unwrap();
        assert_eq!(after_draft["matched"], 0);
        assert_eq!(after_published["matched"], 1);
    }
}
