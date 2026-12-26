//! Metadata query tools for finding and extracting file metadata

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

/// One `query_metadata` condition: a property, how it is tested, and the
/// value it is tested against.
#[derive(Debug, Clone, PartialEq)]
struct Condition {
    key: String,
    test: Test,
}

#[derive(Debug, Clone, PartialEq)]
enum Test {
    /// `key: value`. The property's scalar text form equals the value, or
    /// both are numbers and equal.
    Equals(Operand),
    /// `key: contains("text")`. A text property contains the text, or a
    /// list property has an element equal to it.
    Contains(String),
    /// `key > value` (`Greater`) or `key < value` (`Less`), over numbers or
    /// dates.
    Compare(std::cmp::Ordering, Operand),
}

/// The right-hand side of a condition, as written.
#[derive(Debug, Clone, PartialEq)]
struct Operand {
    /// The text of the value without its quotes.
    text: String,
}

impl Operand {
    fn number(&self) -> Option<f64> {
        self.text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
    }

    fn date(&self) -> Option<chrono::NaiveDateTime> {
        crate::bases::parse_date(&self.text)
    }
}

/// The text form of a scalar property: a string as is, a number or boolean
/// as YAML writes it. Lists, maps and null have none.
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn scalar_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

impl Condition {
    fn matches(&self, metadata: &HashMap<String, Value>) -> bool {
        let Some(value) = metadata.get(&self.key) else {
            return false;
        };
        match &self.test {
            Test::Equals(operand) => {
                if let (Some(a), Some(b)) = (scalar_number(value), operand.number()) {
                    return a == b;
                }
                scalar_text(value).is_some_and(|text| text == operand.text)
            }
            Test::Contains(needle) => match value {
                Value::Array(items) => items
                    .iter()
                    .any(|item| scalar_text(item).is_some_and(|text| &text == needle)),
                other => scalar_text(other).is_some_and(|text| text.contains(needle.as_str())),
            },
            Test::Compare(wanted, operand) => {
                if let Some(threshold) = operand.number() {
                    return scalar_number(value)
                        .and_then(|n| n.partial_cmp(&threshold))
                        .is_some_and(|ordering| ordering == *wanted);
                }
                // `parse_query` admits only numbers and dates here.
                let Some(threshold) = operand.date() else {
                    return false;
                };
                value
                    .as_str()
                    .and_then(crate::bases::parse_date)
                    .is_some_and(|at| at.cmp(&threshold) == *wanted)
            }
        }
    }
}

/// How the parser points at the SQL tool when a pattern has more than one
/// condition.
const ONE_CONDITION: &str = "query_metadata takes one condition; for several conditions joined with and/or, use query_frontmatter_sql";

/// Parse one `query_metadata` condition.
///
/// - `status: "draft"` or `priority: 5`: equals. Numbers, `true`/`false` and
///   ISO dates may be written bare or quoted; other text must be quoted.
/// - `tags: contains("work")`: a text property contains the text, or a list
///   property has it as an element.
/// - `priority > 3`, `due < 2026-12-01`: numbers or dates.
///
/// Anything left after the condition is refused, so `a: "x" and b > 3`
/// is an error rather than one condition that can never match.
fn parse_query(pattern: &str) -> Result<Condition> {
    let pattern = pattern.trim();
    let invalid = |why: &str| {
        Error::validation_error(format!(
            "Unable to parse query pattern `{pattern}`: {why}. Use `key: \"value\"`, `key: 5`, `key: contains(\"text\")`, `key > 3` or `key < 2026-01-01`"
        ))
    };

    let Some(op_at) = pattern.find([':', '<', '>']) else {
        return Err(invalid("no `:`, `<` or `>`"));
    };
    let key = pattern[..op_at].trim();
    if key.is_empty() {
        return Err(invalid("no property name before the operator"));
    }
    let op = pattern.as_bytes()[op_at];
    let rest = pattern[op_at + 1..].trim_start();

    let (test, leftover) = if op == b':' {
        if let Some(inner) = rest.strip_prefix("contains(") {
            let (needle, after) = read_quoted(inner.trim_start())
                .ok_or_else(|| invalid("contains() takes a quoted text"))?;
            let after = after
                .trim_start()
                .strip_prefix(')')
                .ok_or_else(|| invalid("contains(\"...\") is missing its `)`"))?;
            (Test::Contains(needle), after)
        } else {
            let (operand, after) = read_operand(rest).map_err(|why| invalid(&why))?;
            (Test::Equals(operand), after)
        }
    } else {
        let (operand, after) = read_operand(rest).map_err(|why| invalid(&why))?;
        if operand.number().is_none() && operand.date().is_none() {
            return Err(invalid("`<` and `>` compare numbers or ISO dates"));
        }
        let ordering = if op == b'>' {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Less
        };
        (Test::Compare(ordering, operand), after)
    };

    let leftover = leftover.trim();
    if !leftover.is_empty() {
        return Err(Error::validation_error(format!(
            "Unable to parse query pattern `{pattern}`: unexpected `{leftover}` after the condition. {ONE_CONDITION}. Quote a text value that has spaces."
        )));
    }
    Ok(Condition {
        key: key.to_string(),
        test,
    })
}

/// A quoted string at the start of `s` (`\"` and `\\` escape), and the text
/// after its closing quote.
fn read_quoted(s: &str) -> Option<(String, &str)> {
    let body = s.strip_prefix('"')?;
    let mut text = String::new();
    let mut chars = body.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((text, &body[at + 1..])),
            '\\' => match chars.next() {
                Some((_, escaped @ ('"' | '\\'))) => text.push(escaped),
                Some((_, other)) => {
                    text.push('\\');
                    text.push(other);
                }
                None => return None,
            },
            other => text.push(other),
        }
    }
    None
}

/// The value after an operator: a quoted string, or one bare number,
/// boolean or ISO date. Returns the text after it.
fn read_operand(s: &str) -> std::result::Result<(Operand, &str), String> {
    if s.starts_with('"') {
        let (text, after) = read_quoted(s).ok_or("the quoted value has no closing quote")?;
        return Ok((Operand { text }, after));
    }
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    let (word, after) = s.split_at(end);
    if word.is_empty() {
        return Err("no value after the operator".to_string());
    }
    let operand = Operand {
        text: word.to_string(),
    };
    if operand.number().is_some() || word == "true" || word == "false" || operand.date().is_some() {
        Ok((operand, after))
    } else {
        Err(format!(
            "`{word}` must be quoted; only numbers, true, false and ISO dates may be written bare"
        ))
    }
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
            // Get frontmatter tags across YAML, TOML, and JSON frontmatter.
            let (fm_tags, body) = match turbovault_parser::frontmatter_block(content) {
                Some(block) => {
                    let text = &content[block.content.clone()];
                    let tags = match block.format {
                        turbovault_parser::FrontmatterFormat::Yaml => {
                            let fm: serde_json::Map<String, Value> =
                                turbovault_parser::parse_frontmatter_yaml(text).map_err(|e| {
                                    Error::parse_error(format!(
                                        "Failed to parse frontmatter YAML: {}",
                                        e
                                    ))
                                })?;
                            property_tags(fm.get("tags"))
                        }
                        turbovault_parser::FrontmatterFormat::Toml => {
                            let fm =
                                turbovault_parser::parse_frontmatter_toml(text).map_err(|e| {
                                    Error::parse_error(format!(
                                        "Failed to parse frontmatter TOML: {}",
                                        e
                                    ))
                                })?;
                            property_tags(fm.get("tags"))
                        }
                        turbovault_parser::FrontmatterFormat::Json => {
                            let fm =
                                turbovault_parser::parse_frontmatter_json(text).map_err(|e| {
                                    Error::parse_error(format!(
                                        "Failed to parse frontmatter JSON: {}",
                                        e
                                    ))
                                })?;
                            property_tags(fm.get("tags"))
                        }
                        _ => Vec::new(),
                    };
                    (tags, content[block.body_start..].to_string())
                }
                None => (vec![], content.to_string()),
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

    fn meta(value: Value) -> HashMap<String, Value> {
        value
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn holds(pattern: &str, metadata: Value) -> bool {
        parse_query(pattern).unwrap().matches(&meta(metadata))
    }

    #[test]
    fn an_empty_quoted_value_still_parses() {
        let condition = parse_query(r#"status: """#).unwrap();
        assert_eq!(
            condition.test,
            Test::Equals(Operand {
                text: String::new()
            })
        );
        let condition = parse_query(r#"tags: contains("")"#).unwrap();
        assert_eq!(condition.test, Test::Contains(String::new()));
    }

    #[test]
    fn test_parse_query_equals_string() {
        let condition = parse_query(r#"status: "draft""#).unwrap();
        assert_eq!(condition.key, "status");
        assert!(matches!(condition.test, Test::Equals(_)));
    }

    #[test]
    fn test_parse_query_greater_and_less_than() {
        let condition = parse_query("priority > 3").unwrap();
        assert!(matches!(
            condition.test,
            Test::Compare(std::cmp::Ordering::Greater, _)
        ));
        let condition = parse_query("priority < 5").unwrap();
        assert!(matches!(
            condition.test,
            Test::Compare(std::cmp::Ordering::Less, _)
        ));
        // No spaces around the operator is the same condition.
        assert_eq!(parse_query("priority<5").unwrap(), condition);
    }

    #[test]
    fn test_parse_query_contains() {
        let condition = parse_query(r#"tags: contains("important")"#).unwrap();
        assert_eq!(condition.test, Test::Contains("important".to_string()));
    }

    #[test]
    fn equality_compares_the_text_form_of_numbers_and_booleans() {
        let note = json!({"priority": 5, "published": true, "status": "draft", "rating": 4.5});
        for pattern in [
            "priority: 5",
            r#"priority: "5""#,
            "priority: 5.0",
            "published: true",
            r#"published: "true""#,
            r#"status: "draft""#,
            "rating: 4.5",
        ] {
            assert!(holds(pattern, note.clone()), "{pattern}");
        }
        for pattern in ["priority: 6", "published: false", r#"status: "done""#] {
            assert!(!holds(pattern, note.clone()), "{pattern}");
        }
    }

    #[test]
    fn equality_takes_a_bare_iso_date() {
        let note = json!({"due": "2026-11-01"});
        assert!(holds("due: 2026-11-01", note.clone()));
        assert!(holds(r#"due: "2026-11-01""#, note));
    }

    #[test]
    fn bare_text_must_be_quoted() {
        let error = parse_query("status: draft").unwrap_err().to_string();
        assert!(error.contains("must be quoted"), "{error}");
    }

    #[test]
    fn comparisons_take_numbers_and_dates() {
        let note = json!({"priority": 5, "due": "2026-11-01", "at": "2026-11-01T09:30:00"});
        assert!(holds("priority > 3", note.clone()));
        assert!(holds(r#"priority > "3""#, note.clone()));
        assert!(!holds("priority > 5", note.clone()));
        assert!(!holds("priority < 5", note.clone()));
        assert!(holds("due > 2026-10-31", note.clone()));
        assert!(holds(r#"due < "2026-11-02""#, note.clone()));
        assert!(!holds("due < 2026-11-01", note.clone()));
        assert!(holds("at > 2026-11-01", note.clone()));
        assert!(holds("at < 2026-11-01T10:00", note.clone()));
        // A number property is not a date, and a date is not a number.
        assert!(!holds("priority > 2026-01-01", note.clone()));
        assert!(!holds("due > 3", note));
        // Text can't be ordered.
        assert!(parse_query(r#"status > "draft""#).is_err());
    }

    #[test]
    fn contains_matches_a_list_element_or_a_substring_of_text() {
        assert!(holds(
            r#"tags: contains("work")"#,
            json!({"tags": ["work", "home"]})
        ));
        assert!(!holds(
            r#"tags: contains("wor")"#,
            json!({"tags": ["work"]})
        ));
        assert!(holds(
            r#"tags: contains("work")"#,
            json!({"tags": "work, home"})
        ));
        assert!(holds(r#"ids: contains("3")"#, json!({"ids": [1, 2, 3]})));
        assert!(!holds(
            r#"tags: contains("urgent")"#,
            json!({"tags": ["work"]})
        ));
    }

    #[test]
    fn a_second_condition_is_refused_and_points_at_sql() {
        for pattern in [
            r#"status: "draft" and priority > 3"#,
            r#"status: "draft" or status: "done""#,
            "priority > 3 and priority < 8",
            r#"status: "draft" AND priority: "5""#,
            r#"tags: contains("a") and x: 1"#,
        ] {
            let error = parse_query(pattern).unwrap_err().to_string();
            assert!(
                error.contains("query_frontmatter_sql"),
                "{pattern}: {error}"
            );
        }
    }

    #[test]
    fn a_missing_key_matches_nothing() {
        assert!(!holds("priority > 3", json!({})));
        assert!(!holds(r#"status: "draft""#, json!({"other": "draft"})));
    }

    #[test]
    fn a_list_or_map_is_never_equal_to_a_scalar() {
        assert!(!holds(r#"tags: "work""#, json!({"tags": ["work"]})));
        assert!(!holds(
            r#"author: "Ann""#,
            json!({"author": {"name": "Ann"}})
        ));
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
        let condition = parse_query(r#"url: "http://example.com""#).unwrap();
        assert_eq!(condition.key, "url");
        assert_eq!(
            condition.test,
            Test::Equals(Operand {
                text: "http://example.com".to_string()
            })
        );
    }

    #[test]
    fn test_parse_query_leading_trailing_whitespace() {
        let condition = parse_query(r#"  status: "draft"  "#).unwrap();
        assert!(matches!(condition.test, Test::Equals(_)));
    }

    #[test]
    fn an_escaped_quote_stays_in_the_value() {
        let condition = parse_query(r#"title: "say \"hi\"""#).unwrap();
        assert_eq!(
            condition.test,
            Test::Equals(Operand {
                text: r#"say "hi""#.to_string()
            })
        );
    }

    #[test]
    fn test_filter_matches_greater_than_non_numeric() {
        assert!(!holds("priority > 3", json!({"priority": "high"})));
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
