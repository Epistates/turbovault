//! Changing a note's YAML frontmatter in place.
//!
//! `update_frontmatter` and `manage_tags` used to parse the block into JSON
//! values, change them and write the whole block back through a YAML
//! serializer. Everything the trip through JSON can't carry was lost or
//! changed on keys the call never named: comments went, `version: 1.10`
//! became `1.1`, `ratio: 1e3` became `1000.0`, `empty:` became `empty: null`,
//! a phone number lost its `+`, flow lists became block lists.
//!
//! [`NoteFrontmatter::rewritten`] edits the YAML text instead. The block is
//! split into its top-level entries, and only the entries whose value changes
//! are replaced, added or removed. Every other byte of the note stays as it
//! was, line endings included.
//!
//! The entry splitter is deliberately simple, and YAML is not. So nothing is
//! taken on trust: each entry has to parse on its own to the value the whole
//! block gave its key, and the edited block has to parse to exactly the data
//! that was asked for. When either check fails, the block is written out
//! whole by the serializer, as it used to be, so the result is always correct
//! even when it can't be minimal.

use std::ops::Range;

use serde_json::{Map, Value};
use turbovault_core::{Error, Result};
use turbovault_parser::{FrontmatterBlock, FrontmatterFormat, frontmatter_block};

use crate::file_tools::{reconstruct_content, split_frontmatter};

/// A note's YAML frontmatter, read for editing.
pub(crate) struct NoteFrontmatter<'a> {
    content: &'a str,
    block: Option<FrontmatterBlock>,
    data: Map<String, Value>,
}

/// A note after [`NoteFrontmatter::rewritten`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FrontmatterEdit {
    /// The whole note. The same text as before when nothing changed.
    pub(crate) content: String,
    /// The top-level keys that were added or given a new value.
    pub(crate) keys_set: Vec<String>,
    /// The top-level keys that were removed.
    pub(crate) keys_removed: Vec<String>,
}

impl FrontmatterEdit {
    /// Whether the edit changed the note at all.
    pub(crate) fn changed(&self) -> bool {
        !(self.keys_set.is_empty() && self.keys_removed.is_empty())
    }
}

impl<'a> NoteFrontmatter<'a> {
    /// Read the frontmatter of the note `content`. `path` names the note in
    /// errors.
    ///
    /// The block is the one [`frontmatter_block`] finds, so a write edits
    /// what a read reports. A note without a block, or with an empty one, has
    /// no data. TOML front matter is refused: TurboVault reads it but writes
    /// YAML, and a YAML block above it would turn the TOML into body text.
    pub(crate) fn read(path: &str, content: &'a str) -> Result<Self> {
        let block = frontmatter_block(content);
        let data = match &block {
            Some(block) if block.format == FrontmatterFormat::Toml => {
                return Err(Error::validation_error(format!(
                    "{path} has TOML front matter (between `+++` lines), which TurboVault reads \
                     but doesn't rewrite. Change it with edit_note, or convert the block to YAML \
                     between `---` lines."
                )));
            }
            Some(block) if block.format == FrontmatterFormat::Json => {
                return Err(Error::validation_error(format!(
                    "{path} has JSON front matter (between `;;;` lines), which TurboVault reads \
                     but doesn't rewrite. Change it with edit_note, or convert the block to YAML \
                     between `---` lines."
                )));
            }
            Some(block) if has_entries(&content[block.content.clone()]) => {
                turbovault_parser::parse_frontmatter_yaml(&content[block.content.clone()]).map_err(
                    |e| {
                        Error::parse_error(format!(
                            "Failed to parse existing frontmatter YAML: {e}"
                        ))
                    },
                )?
            }
            _ => Map::new(),
        };
        Ok(Self {
            content,
            block,
            data,
        })
    }

    /// The frontmatter's data. Empty when the note has none.
    pub(crate) fn data(&self) -> &Map<String, Value> {
        &self.data
    }

    /// The note with its frontmatter holding exactly `target`.
    ///
    /// A key whose value in `target` is what the note already has is left as
    /// it is written. A key with a new value has its entry replaced, a key
    /// the note lacks is appended to the block, and a key missing from
    /// `target` has its entry removed. A note without frontmatter gets a
    /// block, and a `target` with no keys takes the block away.
    pub(crate) fn rewritten(&self, target: &Map<String, Value>) -> FrontmatterEdit {
        let keys_set: Vec<String> = target
            .iter()
            .filter(|&(key, value)| self.data.get(key) != Some(value))
            .map(|(key, _)| key.clone())
            .collect();
        let keys_removed: Vec<String> = self
            .data
            .keys()
            .filter(|key| !target.contains_key(*key))
            .cloned()
            .collect();
        let edit = |content: String| FrontmatterEdit {
            content,
            keys_set: keys_set.clone(),
            keys_removed: keys_removed.clone(),
        };
        if keys_set.is_empty() && keys_removed.is_empty() {
            return edit(self.content.to_string());
        }

        let Some(block) = &self.block else {
            return edit(self.with_new_block(target));
        };
        if target.is_empty() {
            let mut content = self.content[..block.range.start].to_string();
            content.push_str(&self.content[block.body_start..]);
            return edit(content);
        }
        if let Some(content) =
            turbovault_parser::rewrite_yaml_properties(self.content, &Value::Object(target.clone()))
        {
            return edit(content);
        }
        if let Some(content) = self.edited_in_place(block, target, &keys_set, &keys_removed) {
            return edit(content);
        }
        // The block has a shape the entry splitter doesn't understand, so it
        // is written out whole.
        let (_, body) = split_frontmatter(self.content);
        edit(reconstruct_content(Some(target), &body))
    }

    /// A note that had no block, with one holding `target` put first: after a
    /// byte order mark, which has to stay at the very start, and before
    /// everything else.
    fn with_new_block(&self, target: &Map<String, Value>) -> String {
        let eol = line_ending(self.content);
        let (mark, rest) = match self.content.strip_prefix('\u{feff}') {
            Some(rest) => ("\u{feff}", rest),
            None => ("", self.content),
        };
        let yaml = with_line_ending(yaml_serde::to_string(target).unwrap_or_default(), eol);
        format!("{mark}---{eol}{yaml}---{eol}{rest}")
    }

    /// The note with only the changed entries of `block` rewritten, or `None`
    /// when the block can't be edited that way and be sure of the result.
    fn edited_in_place(
        &self,
        block: &FrontmatterBlock,
        target: &Map<String, Value>,
        keys_set: &[String],
        keys_removed: &[String],
    ) -> Option<String> {
        let yaml = &self.content[block.content.clone()];
        let entries = split_entries(yaml, &self.data)?;
        let eol = line_ending(self.content);
        let entry = |key: &str| entries.iter().find(|entry| entry.key == key);

        // Replacements of byte ranges of the block's text, and new entries
        // for its end.
        let mut replacements: Vec<(Range<usize>, String)> = Vec::new();
        let mut appended = String::new();
        for key in keys_set {
            let value = &target[key];
            match entry(key) {
                Some(existing) => replacements.push((
                    existing.span.clone(),
                    render_entry(key, value, Some(&yaml[existing.span.clone()]), eol)?,
                )),
                None => appended.push_str(&render_entry(key, value, None, eol)?),
            }
        }
        for key in keys_removed {
            let existing = entry(key)?;
            replacements.push((
                existing.span.start..existing.end_with_blank_lines,
                String::new(),
            ));
        }
        replacements.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));

        let mut edited = yaml.to_string();
        edited.push_str(&appended);
        for (span, text) in replacements {
            edited.replace_range(span, &text);
        }

        let mut content = self.content[..block.content.start].to_string();
        content.push_str(&edited);
        content.push_str(&self.content[block.content.end..]);

        // The edited note has to read back as the data that was asked for,
        // with the same body after the block.
        let reread = frontmatter_block(&content)?;
        let holds_target = reread.format == FrontmatterFormat::Yaml
            && content[reread.body_start..] == self.content[block.body_start..]
            && turbovault_parser::parse_frontmatter_yaml::<Map<String, Value>>(
                &content[reread.content],
            )
            .is_ok_and(|data| data == *target);
        holds_target.then_some(content)
    }
}

/// One top-level `key: value` of a frontmatter block.
struct Entry {
    key: String,
    /// The entry's text within the block: its key line and the lines of its
    /// value, each with its line ending.
    span: Range<usize>,
    /// Where the blank lines straight after the entry end. Removing an entry
    /// takes them along, so no gap is left where it was.
    end_with_blank_lines: usize,
}

/// What a line of a frontmatter block is to the entry splitter.
#[derive(PartialEq)]
enum Line {
    Blank,
    /// A `#` comment in the first column.
    Comment,
    /// Part of the value above it: an indented line, or a list item written
    /// at the key's own indentation.
    Continuation,
    /// Anything else in the first column, which starts an entry.
    Key,
}

fn classify(line: &str) -> Line {
    if line.trim().is_empty() {
        Line::Blank
    } else if line.starts_with('#') {
        Line::Comment
    } else if line.starts_with([' ', '\t']) || line == "-" || line.starts_with("- ") {
        Line::Continuation
    } else {
        Line::Key
    }
}

/// Whether a block's text holds anything but blank lines and comments.
fn has_entries(yaml: &str) -> bool {
    lines(yaml).any(|(line, _)| !matches!(classify(&yaml[line]), Line::Blank | Line::Comment))
}

/// Split a block's text into its top-level entries.
///
/// An entry starts at a line with text in the first column and takes every
/// line of its value: the indented lines after it, list items written without
/// indentation, and blank or comment lines between those. Blank and comment
/// lines after the last line of a value stay outside it, so a comment above a
/// key isn't removed or replaced with the key before it.
///
/// Returns `None` unless each entry, parsed alone, is one key with the value
/// `data` has for it, and the entries account for every key of `data`. That
/// rules out everything the split can't see: an anchor used by another key, a
/// value continued in the first column, a block that isn't a plain mapping.
fn split_entries(yaml: &str, data: &Map<String, Value>) -> Option<Vec<Entry>> {
    let mut spans: Vec<(Range<usize>, usize)> = Vec::new();
    let mut after_value = true;
    for (line, next) in lines(yaml) {
        match classify(&yaml[line.clone()]) {
            Line::Key => {
                spans.push((line.start..next, next));
                after_value = true;
            }
            Line::Continuation => {
                let (span, end_with_blank_lines) = spans.last_mut()?;
                span.end = next;
                *end_with_blank_lines = next;
                after_value = true;
            }
            Line::Blank if after_value => {
                if let Some((_, end_with_blank_lines)) = spans.last_mut() {
                    *end_with_blank_lines = next;
                }
            }
            Line::Blank => {}
            Line::Comment => after_value = false,
        }
    }

    let mut entries = Vec::with_capacity(spans.len());
    for (span, end_with_blank_lines) in spans {
        let parsed: Map<String, Value> =
            turbovault_parser::parse_frontmatter_yaml(&yaml[span.clone()]).ok()?;
        let mut parsed = parsed.into_iter();
        let (key, value) = parsed.next()?;
        if parsed.next().is_some() || data.get(&key) != Some(&value) {
            return None;
        }
        if entries.iter().any(|entry: &Entry| entry.key == key) {
            return None;
        }
        entries.push(Entry {
            key,
            span,
            end_with_blank_lines,
        });
    }
    (entries.len() == data.len()).then_some(entries)
}

/// The text of one entry, `key: value`, ending in `eol`.
///
/// `existing` is the entry being replaced, if there is one. A list keeps the
/// way it was written there: a one-line `[a, b]` stays on one line, and
/// indented `- item` lines keep their indentation, so adding a tag changes
/// one line of the note and not the whole list.
fn render_entry(key: &str, value: &Value, existing: Option<&str>, eol: &str) -> Option<String> {
    let entry = |value: &Value| {
        let mut single = Map::new();
        single.insert(key.to_string(), value.clone());
        yaml_serde::to_string(&single).ok()
    };
    let block_style = entry(value)?;
    // The key as the serializer writes it, colon included.
    let key_line = entry(&Value::Null)?;
    let key_line = key_line.strip_suffix(" null\n")?;

    let text = if keeps_trailing_lines(&block_style) {
        // JSON on one line, which YAML reads as it is and which means the
        // same wherever it is put.
        format!("{key_line} {value}\n")
    } else {
        match (value, existing) {
            (Value::Array(items), Some(existing)) if !items.is_empty() => {
                list_in_the_style_of(existing, key_line, &block_style, items)
            }
            _ => None,
        }
        .unwrap_or(block_style)
    };
    Some(with_line_ending(text, eol))
}

/// Whether `yaml` holds a block scalar that keeps its trailing line breaks
/// (`|+`), which the serializer writes for text ending in blank lines. Such
/// a value takes in the blank lines after it too, so what it means depends on
/// what follows it in the block.
fn keeps_trailing_lines(yaml: &str) -> bool {
    yaml.lines().any(|line| {
        line.strip_suffix('+').is_some_and(|header| {
            header
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .ends_with(['|', '>'])
        })
    })
}

/// `items` written the way the list in `existing` is, when that isn't the
/// serializer's own style. `block_style` is the serializer's text for the
/// entry: `key_line`, then one `- item` line per item.
fn list_in_the_style_of(
    existing: &str,
    key_line: &str,
    block_style: &str,
    items: &[Value],
) -> Option<String> {
    let mut existing_lines = lines(existing).map(|(line, _)| &existing[line]);
    let existing_key_line = existing_lines.next()?;

    match existing_lines.next() {
        // `key: [a, b]` on one line.
        None => {
            let (_, written) = existing_key_line.split_once(':')?;
            if !written.trim_start().starts_with('[') {
                return None;
            }
            let items: Vec<String> = items.iter().map(flow_item).collect();
            Some(format!("{key_line} [{}]\n", items.join(", ")))
        }
        // `- item` lines, indented under the key.
        Some(first_item) => {
            let indent = &first_item[..first_item.len() - first_item.trim_start().len()];
            if indent.is_empty() || !first_item.trim_start().starts_with('-') {
                return None;
            }
            let item_lines = block_style.strip_prefix(key_line)?.strip_prefix('\n')?;
            let mut styled = format!("{key_line}\n");
            for line in item_lines.lines() {
                styled.push_str(indent);
                styled.push_str(line);
                styled.push('\n');
            }
            Some(styled)
        }
    }
}

/// One item of a `[a, b]` list. Text the serializer would write bare is
/// written bare, unless it holds a character that means something inside
/// brackets, or starts with one that does there: `[?A]` is a list holding the
/// mapping `{A: null}`, though `?A` alone is the text `?A`. Everything else
/// is written as JSON, which YAML reads as it is.
fn flow_item(item: &Value) -> String {
    if let Value::String(text) = item {
        let bare = yaml_serde::to_string(item).unwrap_or_default();
        let safe_in_brackets = !text.contains([',', '[', ']', '{', '}', '#', ':'])
            && !text.starts_with(['?', '-', '!', '&', '*', '|', '>', '\'', '"', '%', '@', '`']);
        if bare.trim_end_matches('\n') == text && safe_in_brackets {
            return text.clone();
        }
    }
    item.to_string()
}

/// Each line of `text` as the range of its text, without its line ending,
/// and the offset the next line starts at. A line ends at `\n`, `\r\n`, a
/// lone `\r` or the end of the text, as [`frontmatter_block`] reads them.
fn lines(text: &str) -> impl Iterator<Item = (Range<usize>, usize)> + '_ {
    let bytes = text.as_bytes();
    let mut start = 0;
    std::iter::from_fn(move || {
        if start >= bytes.len() {
            return None;
        }
        let end = bytes[start..]
            .iter()
            .position(|byte| matches!(byte, b'\n' | b'\r'))
            .map_or(bytes.len(), |length| start + length);
        let next = match bytes.get(end) {
            Some(b'\r') if bytes.get(end + 1) == Some(&b'\n') => end + 2,
            Some(_) => end + 1,
            None => end,
        };
        let line = (start..end, next);
        start = next;
        Some(line)
    })
}

/// The line ending a note uses: that of its first line, or `\n` for a note
/// of one line.
fn line_ending(content: &str) -> &'static str {
    match content.find(['\n', '\r']) {
        Some(at) if content[at..].starts_with("\r\n") => "\r\n",
        Some(at) if content[at..].starts_with('\r') => "\r",
        _ => "\n",
    }
}

/// `text`, which the serializer wrote with `\n`, with `eol` instead.
fn with_line_ending(text: String, eol: &str) -> String {
    if eol == "\n" {
        text
    } else {
        text.replace('\n', eol)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `note` with the keys of `changes` set in its frontmatter (`null`
    /// removes one), and the keys reported as set and removed.
    fn edit(note: &str, changes: Value) -> (String, Vec<String>, Vec<String>) {
        let frontmatter = NoteFrontmatter::read("n.md", note).unwrap();
        let mut target = frontmatter.data().clone();
        for (key, value) in changes.as_object().unwrap() {
            if value.is_null() {
                target.shift_remove(key);
            } else {
                target.insert(key.clone(), value.clone());
            }
        }
        let edit = frontmatter.rewritten(&target);
        (edit.content, edit.keys_set, edit.keys_removed)
    }

    fn set(note: &str, changes: Value) -> String {
        edit(note, changes).0
    }

    const PLAN: &str = "\
---
# reviewed quarterly
title: \"Plan\"   # shown in dashboards
version: 1.10
build: 0042
zip: \"02134\"
phone: +15551234567
color: 0x1F
created: 2026-01-05
big: 12345678901234567890
ratio: 1e3
empty:
weight: 007
summary: >
  line one
  line two
aliases: [Plan, \"Q-Plan\"]
related:
  - \"[[Roadmap]]\"
status: draft
---
# Body
";

    #[test]
    fn nested_updates_preserve_comments_and_scalar_style() {
        let note = "---\npeople: [{name: 'Ana', role: admin}] # unchanged\n---\nHello";
        assert_eq!(
            set(note, json!({"people":[{"name":"Jo","role":"admin"}]})),
            note.replace("Ana", "Jo")
        );
    }

    #[test]
    fn setting_one_key_changes_only_its_line() {
        assert_eq!(
            set(PLAN, json!({"status": "done"})),
            PLAN.replace("status: draft", "status: done")
        );
    }

    #[test]
    fn a_key_in_the_middle_is_replaced_where_it_stands() {
        assert_eq!(
            set(PLAN, json!({"created": "2026-02-01"})),
            PLAN.replace("created: 2026-01-05", "created: 2026-02-01")
        );
    }

    #[test]
    fn a_new_key_is_appended_to_the_block() {
        assert_eq!(
            set(PLAN, json!({"owner": "Dana"})),
            PLAN.replace("status: draft\n", "status: draft\nowner: Dana\n")
        );
    }

    #[test]
    fn a_removed_key_takes_its_whole_value_and_nothing_else() {
        assert_eq!(
            set(PLAN, json!({"summary": null})),
            PLAN.replace("summary: >\n  line one\n  line two\n", "")
        );
        assert_eq!(
            set(PLAN, json!({"related": null})),
            PLAN.replace("related:\n  - \"[[Roadmap]]\"\n", "")
        );
    }

    #[test]
    fn several_changes_land_together() {
        let (content, keys_set, keys_removed) = edit(
            PLAN,
            json!({"status": "done", "owner": "Dana", "empty": null, "version": 2}),
        );
        assert_eq!(
            content,
            PLAN.replace("status: draft\n", "status: done\nowner: Dana\n")
                .replace("empty:\n", "")
                .replace("version: 1.10", "version: 2")
        );
        assert_eq!(keys_set, ["version", "status", "owner"]);
        assert_eq!(keys_removed, ["empty"]);
    }

    #[test]
    fn a_value_the_note_already_has_changes_nothing() {
        // `1.10` reads as the number 1.1, so setting 1.1 is no change.
        let (content, keys_set, keys_removed) =
            edit(PLAN, json!({"status": "draft", "version": 1.1}));
        assert_eq!(content, PLAN);
        assert!(keys_set.is_empty() && keys_removed.is_empty());
    }

    #[test]
    fn removing_a_key_the_note_lacks_changes_nothing() {
        let (content, _, keys_removed) = edit(PLAN, json!({"nonexistent": null}));
        assert_eq!(content, PLAN);
        assert!(keys_removed.is_empty());
    }

    /// `?` opens a key inside brackets, so `[?A]` would be a mapping. Such
    /// an item is quoted, the list stays on one line, and the comment below
    /// it stays where it is.
    #[test]
    fn an_item_that_starts_with_an_indicator_is_quoted_in_a_one_line_list() {
        let note = "---\nk0: []\n# a comment\nk1: aa\n---\n";
        assert_eq!(
            set(note, json!({"k0": ["?A", "-b", "*c"]})),
            "---\nk0: [\"?A\", \"-b\", \"*c\"]\n# a comment\nk1: aa\n---\n"
        );
    }

    #[test]
    fn a_one_line_list_stays_on_one_line() {
        assert_eq!(
            set(
                PLAN,
                json!({"aliases": ["Plan", "Q-Plan", "Roadmap, v2", "2026"]})
            ),
            PLAN.replace(
                "aliases: [Plan, \"Q-Plan\"]",
                "aliases: [Plan, \"Q-Plan\", \"Roadmap, v2\", \"2026\"]"
            )
        );
    }

    #[test]
    fn an_indented_list_keeps_its_indentation() {
        assert_eq!(
            set(PLAN, json!({"related": ["[[Roadmap]]", "[[Budget]]"]})),
            PLAN.replace(
                "  - \"[[Roadmap]]\"\n",
                "  - '[[Roadmap]]'\n  - '[[Budget]]'\n"
            )
        );
    }

    #[test]
    fn a_list_written_without_indentation_is_one_entry() {
        let note = "---\ntags:\n- a\n- b\n\n# about status\nstatus: draft\n---\nBody\n";
        assert_eq!(
            set(note, json!({"tags": ["a", "b", "c"]})),
            "---\ntags:\n- a\n- b\n- c\n\n# about status\nstatus: draft\n---\nBody\n"
        );
        assert_eq!(
            set(note, json!({"tags": null})),
            "---\n# about status\nstatus: draft\n---\nBody\n"
        );
    }

    #[test]
    fn a_comment_above_a_key_stays_when_the_key_before_it_goes() {
        let note = "---\na: 1\n# about b\nb: 2\n---\n";
        assert_eq!(set(note, json!({"a": null})), "---\n# about b\nb: 2\n---\n");
        assert_eq!(
            set(note, json!({"a": 3})),
            "---\na: 3\n# about b\nb: 2\n---\n"
        );
    }

    #[test]
    fn crlf_line_endings_are_kept() {
        let note = "---\r\ntitle: Plan\r\ntags:\r\n  - a\r\nstatus: draft\r\n---\r\nBody\r\n";
        assert_eq!(
            set(
                note,
                json!({"status": "done", "owner": "Dana", "tags": ["a", "b"]})
            ),
            "---\r\ntitle: Plan\r\ntags:\r\n  - a\r\n  - b\r\nstatus: done\r\nowner: Dana\r\n---\r\nBody\r\n"
        );
    }

    #[test]
    fn a_byte_order_mark_stays_first() {
        assert_eq!(
            set(
                "\u{feff}---\ntitle: Plan\n---\nBody\n",
                json!({"status": "done"})
            ),
            "\u{feff}---\ntitle: Plan\nstatus: done\n---\nBody\n"
        );
        assert_eq!(
            set("\u{feff}Body\n", json!({"status": "done"})),
            "\u{feff}---\nstatus: done\n---\nBody\n"
        );
    }

    #[test]
    fn a_note_without_frontmatter_gets_a_block_in_its_own_line_endings() {
        assert_eq!(
            set("Body\n", json!({"status": "done"})),
            "---\nstatus: done\n---\nBody\n"
        );
        assert_eq!(
            set("Body\r\nmore\r\n", json!({"status": "done"})),
            "---\r\nstatus: done\r\n---\r\nBody\r\nmore\r\n"
        );
        assert_eq!(
            set("", json!({"status": "done"})),
            "---\nstatus: done\n---\n"
        );
    }

    #[test]
    fn an_empty_block_and_a_block_of_comments_take_keys() {
        assert_eq!(
            set("---\n---\nBody\n", json!({"status": "done"})),
            "---\nstatus: done\n---\nBody\n"
        );
        assert_eq!(
            set("---\n# properties\n---\nBody\n", json!({"status": "done"})),
            "---\n# properties\nstatus: done\n---\nBody\n"
        );
    }

    #[test]
    fn removing_every_key_removes_the_block() {
        assert_eq!(
            set("---\ntitle: Plan\n---\nBody\n", json!({"title": null})),
            "Body\n"
        );
    }

    #[test]
    fn a_closing_fence_of_dots_is_left_alone() {
        assert_eq!(
            set("---\ntitle: Plan\n...\nBody\n", json!({"status": "done"})),
            "---\ntitle: Plan\nstatus: done\n...\nBody\n"
        );
    }

    /// Text that ends in blank lines is written by the serializer as a block
    /// that keeps them (`|+`), and such a block would take in the blank line
    /// after it as well. It goes on one line instead, so the comment below
    /// stays and the block is still edited in place.
    #[test]
    fn text_ending_in_blank_lines_does_not_take_in_the_lines_after_it() {
        let note = "---\na: 1\n\n# about b\nb: 2\n---\n";
        let edited = set(note, json!({"a": "line\n\n"}));
        assert_eq!(edited, "---\na: \"line\\n\\n\"\n\n# about b\nb: 2\n---\n");
        let reread = NoteFrontmatter::read("n.md", &edited).unwrap();
        assert_eq!(reread.data()["a"], "line\n\n");
    }

    #[test]
    fn nested_values_and_text_that_needs_quoting_are_written_as_yaml() {
        let note = "---\ntitle: Plan\n---\n";
        let edited = set(
            note,
            json!({"author": {"name": "Dana", "team": ["a", "b"]}, "note": "yes: #1\nline two", "flag": "true"}),
        );
        let reread = NoteFrontmatter::read("n.md", &edited).unwrap();
        assert_eq!(
            reread.data()["author"],
            json!({"name": "Dana", "team": ["a", "b"]})
        );
        assert_eq!(reread.data()["note"], "yes: #1\nline two");
        assert_eq!(reread.data()["flag"], "true");
        assert!(edited.starts_with("---\ntitle: Plan\n"), "{edited}");
    }

    /// Shapes the entry splitter can't take apart. Each is still edited
    /// correctly, by writing the block out whole.
    #[test]
    fn a_block_the_splitter_cannot_take_apart_is_still_edited_correctly() {
        for note in [
            // An anchor one key defines and another uses.
            "---\nbase: &base\n  a: 1\ncopy: *base\nstatus: draft\n---\nBody\n",
            // A flow list continued in the first column.
            "---\ntags: [a,\nb]\nstatus: draft\n---\nBody\n",
            // A flow mapping as the whole block.
            "---\n{status: draft, title: Plan}\n---\nBody\n",
            // A quoted value continued in the first column.
            "---\ntitle: \"Plan\nstatus: old\"\nstatus: draft\n---\nBody\n",
        ] {
            let before = NoteFrontmatter::read("n.md", note).unwrap();
            let mut target = before.data().clone();
            target.insert("status".into(), json!("done"));
            target.insert("owner".into(), json!("Dana"));

            let edit = before.rewritten(&target);
            let after = NoteFrontmatter::read("n.md", &edit.content).unwrap();
            assert_eq!(after.data(), &target, "{note:?} became {:?}", edit.content);
            assert!(edit.content.ends_with("---\nBody\n"), "{:?}", edit.content);
            assert_eq!(edit.keys_set, ["status", "owner"]);
        }
    }

    #[test]
    fn toml_front_matter_is_refused() {
        let error = NoteFrontmatter::read("n.md", "+++\ntitle = \"T\"\n+++\nBody\n")
            .err()
            .unwrap();
        assert!(error.to_string().contains("TOML"), "{error}");
    }

    #[test]
    fn frontmatter_that_does_not_parse_is_an_error() {
        assert!(NoteFrontmatter::read("n.md", "---\ntitle: [unclosed\n---\nBody\n").is_err());
    }
}
