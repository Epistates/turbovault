//! Winnow parsers for Obsidian task metadata.
//!
//! Supports the Obsidian Tasks emoji format and Dataview inline field format.
//! Metadata is parsed only when it appears in the trailing metadata section of
//! the task, matching the Tasks plugin behavior described in its task-format
//! docs.
//!
//! This module intentionally exposes two entry points:
//!
//! - [`parse_task_content`] parses the text after the checkbox marker. This is
//!   the path used by the pulldown-cmark parser, because pulldown-cmark already
//!   recognizes Markdown task list markers and reports the task body separately.
//! - [`parse_task_line`] parses a raw Markdown task line, including its checkbox.
//!   It is useful for standalone line parsing, parser tests, and future
//!   task-focused APIs that do not need to run the full Markdown parser first.
//!
//! Keeping both entry points in one module ensures every caller shares the same
//! metadata parser instead of reimplementing task metadata extraction.

use std::collections::{HashMap, HashSet};

use winnow::{
    ModalResult, Parser,
    ascii::{space0, space1},
    combinator::alt,
    error::{ContextError, ErrMode},
    token::{literal, one_of, take_while},
};

// Each field's emoji, as the Tasks plugin's `DefaultTaskSerializer` reads
// them: due has three spellings and scheduled two, and any of them may be
// followed by a variation selector (U+FE0F), which many keyboards add.
const DUE_EMOJI: &[&str] = &["📅", "📆", "🗓"];
const SCHEDULED_EMOJI: &[&str] = &["⏳", "⌛"];
const START_EMOJI: &[&str] = &["🛫"];
const DONE_EMOJI: &[&str] = &["✅"];
const CANCELLED_EMOJI: &[&str] = &["❌"];
const CREATED_EMOJI: &[&str] = &["➕"];
const RECURRENCE_EMOJI: &[&str] = &["🔁"];
const ON_COMPLETION_EMOJI: &[&str] = &["🏁"];
const ID_EMOJI: &[&str] = &["🆔"];
const DEPENDS_ON_EMOJI: &[&str] = &["⛔"];
const PRIORITY_EMOJI: &[(&str, char)] = &[
    ("🔺", '🔺'),
    ("⏫", '⏫'),
    ("🔼", '🔼'),
    ("🔽", '🔽'),
    ("⏬", '⏬'),
];
const VARIATION_SELECTOR: char = '\u{fe0f}';

/// Every field emoji, for spotting where a metadata token starts.
const FIELD_EMOJI: &[&[&str]] = &[
    DUE_EMOJI,
    SCHEDULED_EMOJI,
    START_EMOJI,
    DONE_EMOJI,
    CANCELLED_EMOJI,
    CREATED_EMOJI,
    RECURRENCE_EMOJI,
    ON_COMPLETION_EMOJI,
    ID_EMOJI,
    DEPENDS_ON_EMOJI,
];

/// Parsed content and trailing metadata for an Obsidian task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedTaskMetadata {
    /// The task text with the trailing metadata removed.
    pub description: String,
    /// Due date as written (`📅`, `📆` or `🗓`, or `[due:: ]`).
    pub due: Option<String>,
    /// Scheduled date as written (`⏳` or `⌛`, or `[scheduled:: ]`).
    pub scheduled: Option<String>,
    /// Start date as written (`🛫` or `[start:: ]`).
    pub start: Option<String>,
    /// Done date as written (`✅` or `[completion:: ]`).
    pub done: Option<String>,
    /// Cancelled date as written (`❌` or `[cancelled:: ]`).
    pub cancelled: Option<String>,
    /// Created date as written (`➕` or `[created:: ]`).
    pub created: Option<String>,
    /// The priority emoji, if there is one.
    pub priority: Option<char>,
    /// Recurrence rule text (`🔁`), such as `every weekday`.
    pub recurrence: Option<String>,
    /// On-completion action (`🏁`), such as `delete`.
    pub on_completion: Option<String>,
    /// The task's dependency id (`🆔`).
    pub id: Option<String>,
    /// Ids of the tasks this one waits on (`⛔`).
    pub depends_on: Vec<String>,
    /// Inline tags without the `#`.
    pub tags: Vec<String>,
    /// Block reference without the `^`.
    pub block_ref: Option<String>,
    /// Dataview inline fields, including custom fields.
    pub metadata: HashMap<String, String>,
}

/// A parsed Obsidian task line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// Status character inside the checkbox.
    pub status: char,
    /// Human-readable description with trailing metadata removed.
    pub description: String,
    /// Due date as written (`📅`, `📆` or `🗓`, or `[due:: ]`).
    pub due: Option<String>,
    /// Scheduled date as written (`⏳` or `⌛`, or `[scheduled:: ]`).
    pub scheduled: Option<String>,
    /// Start date as written (`🛫` or `[start:: ]`).
    pub start: Option<String>,
    /// Done date as written (`✅` or `[completion:: ]`).
    pub done: Option<String>,
    /// Cancelled date as written (`❌` or `[cancelled:: ]`).
    pub cancelled: Option<String>,
    /// Created date as written (`➕` or `[created:: ]`).
    pub created: Option<String>,
    /// The priority emoji, if there is one.
    pub priority: Option<char>,
    /// Recurrence rule text (`🔁`), such as `every weekday`.
    pub recurrence: Option<String>,
    /// On-completion action (`🏁`), such as `delete`.
    pub on_completion: Option<String>,
    /// The task's dependency id (`🆔`).
    pub id: Option<String>,
    /// Ids of the tasks this one waits on (`⛔`).
    pub depends_on: Vec<String>,
    /// Inline tags without the `#`.
    pub tags: Vec<String>,
    /// Block reference without the `^`.
    pub block_ref: Option<String>,
    /// Dataview inline fields, including custom fields.
    pub metadata: HashMap<String, String>,
}

/// Parse a complete Obsidian task line, including the checkbox marker.
///
/// This is not used by the pulldown-cmark integration path, which receives task
/// content after Markdown has already identified the checkbox. It exists as a
/// small standalone API for callers that have a raw task line and want the same
/// metadata parsing behavior as the full document parser.
///
/// # Errors
///
/// Returns `Err` when the line does not start with a task checkbox.
pub fn parse_task_line(input: &str) -> Result<Task, String> {
    let mut input = input.trim();
    let status = parse_checkbox(&mut input).map_err(|e| format!("expected checkbox: {e}"))?;
    let parsed = parse_task_content(input);

    Ok(Task {
        status,
        description: parsed.description,
        due: parsed.due,
        scheduled: parsed.scheduled,
        start: parsed.start,
        done: parsed.done,
        cancelled: parsed.cancelled,
        created: parsed.created,
        priority: parsed.priority,
        recurrence: parsed.recurrence,
        on_completion: parsed.on_completion,
        id: parsed.id,
        depends_on: parsed.depends_on,
        tags: parsed.tags,
        block_ref: parsed.block_ref,
        metadata: parsed.metadata,
    })
}

/// Parse task text after the checkbox marker.
///
/// The returned description is the original content before the trailing metadata
/// section. Metadata-like text in the middle of the description is preserved.
#[must_use]
pub fn parse_task_content(content: &str) -> ParsedTaskMetadata {
    let meta_start = find_metadata_start(content);
    let mut parsed = parse_metadata_section(content[meta_start..].trim_start());
    parsed.description = content[..meta_start].trim_end().to_string();
    parsed
}

fn parse_checkbox(input: &mut &str) -> ModalResult<char> {
    let _ = space0.parse_next(input)?;
    let _ = one_of(['-', '*', '+']).parse_next(input)?;
    let _ = space1.parse_next(input)?;
    let _ = literal("[").parse_next(input)?;
    // Any one character is a status: ` `, `x`, `/` and `-` are the Tasks
    // plugin's own, and themes and the plugin's custom statuses use others.
    let status = winnow::token::any
        .verify(|c: &char| !matches!(c, ']' | '\n' | '\r'))
        .parse_next(input)?;
    let _ = literal("]").parse_next(input)?;
    if !input.is_empty() {
        let _ = space1.parse_next(input)?;
    }
    Ok(status)
}

/// Where the task's trailing metadata starts: the first word from which
/// everything to the end is metadata, or the end when nothing is.
///
/// Each word that looks like metadata asks whether the rest is too, and
/// answering that parses to the end of the task. A task of many tags and
/// one plain word at the end parsed the rest once per tag. Where a parse
/// failed is remembered, so a later word whose parse reaches the same item
/// stops there, and each item is parsed at most twice.
fn find_metadata_start(content: &str) -> usize {
    // Items from which the rest is known not to be metadata, with whether a
    // priority had been seen on the way there.
    let mut fails: HashSet<(usize, bool)> = HashSet::new();
    let mut in_word = false;
    for (i, c) in content.char_indices() {
        if c.is_whitespace() {
            in_word = false;
        } else if !in_word {
            in_word = true;
            let rest = &content[i..];
            if starts_metadata_token(rest)
                && !previous_token_is_priority(&content[..i])
                && is_pure_metadata(content, i, &mut fails)
            {
                return i;
            }
        }
    }
    content.len()
}

fn previous_token_is_priority(prefix: &str) -> bool {
    prefix
        .split_whitespace()
        .next_back()
        .is_some_and(is_priority_emoji)
}

/// Whether `content[start..]` is nothing but metadata items. `fails` holds
/// the items from which it is known not to be, and gains the ones this call
/// finds.
fn is_pure_metadata(content: &str, start: usize, fails: &mut HashSet<(usize, bool)>) -> bool {
    let mut input = &content[start..];
    let mut seen_priority = false;
    let mut seen_item = false;
    let mut visited = Vec::new();
    let pure = loop {
        if input.is_empty() {
            break seen_item;
        }

        if consume_metadata_separator(&mut input).is_err() {
            break false;
        }

        // What follows depends only on where the next item starts and on
        // whether a priority came before it.
        let item = (content.len() - input.len(), seen_priority);
        if fails.contains(&item) {
            break false;
        }
        visited.push(item);

        match parse_one_metadata_item(&mut input) {
            Ok((item, _)) => {
                seen_item = true;
                if item.priority.is_some() {
                    if seen_priority {
                        break false;
                    }
                    seen_priority = true;
                }
            }
            Err(_) => break false,
        }
    };
    if !pure {
        fails.extend(visited);
    }
    pure
}

fn parse_metadata_section(meta_str: &str) -> ParsedTaskMetadata {
    let mut result = ParsedTaskMetadata::default();
    let mut input = meta_str;

    loop {
        if input.is_empty() {
            break;
        }

        if consume_metadata_separator(&mut input).is_err() {
            break;
        }

        match parse_one_metadata_item(&mut input) {
            Ok((item, clears_priority)) => merge_metadata(&mut result, item, clears_priority),
            Err(_) => break,
        }
    }

    result
}

fn consume_metadata_separator(input: &mut &str) -> ModalResult<()> {
    let _ = space0.parse_next(input)?;

    if input.starts_with(',') {
        let _ = literal(",").parse_next(input)?;
        let _ = space0.parse_next(input)?;
    }

    Ok(())
}

/// Returns `(parsed_item, clears_priority)` so `[priority:: normal]` or
/// `[priority:: none]` clears an earlier emoji priority.
fn parse_one_metadata_item(input: &mut &str) -> ModalResult<(ParsedTaskMetadata, bool)> {
    alt((
        parse_emoji_date_field.map(|m| (m, false)),
        parse_recurrence_field.map(|m| (m, false)),
        parse_on_completion_field.map(|m| (m, false)),
        parse_id_field.map(|m| (m, false)),
        parse_depends_on_field.map(|m| (m, false)),
        parse_dataview_field,
        parse_priority_emoji.map(|m| (m, false)),
        parse_tag_field.map(|m| (m, false)),
        parse_block_ref_field.map(|m| (m, false)),
    ))
    .parse_next(input)
}

fn parse_emoji_date_field(input: &mut &str) -> ModalResult<ParsedTaskMetadata> {
    let key = [
        (DUE_EMOJI, "due"),
        (SCHEDULED_EMOJI, "scheduled"),
        (START_EMOJI, "start"),
        (DONE_EMOJI, "done"),
        (CANCELLED_EMOJI, "cancelled"),
        (CREATED_EMOJI, "created"),
    ]
    .into_iter()
    .find_map(|(symbols, key)| symbol(input, symbols).ok().map(|()| key))
    .ok_or_else(|| ErrMode::Backtrack(ContextError::new()))?;
    let _ = space0.parse_next(input)?;
    let raw: &str = take_while(1.., |c: char| !c.is_whitespace() && c != ',').parse_next(input)?;
    if chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_err() {
        return Err(ErrMode::Backtrack(ContextError::new()));
    }

    let mut meta = ParsedTaskMetadata::default();
    set_standard_field(&mut meta, key, raw);
    Ok(meta)
}

/// One of `symbols` at the start of `input`, and the variation selector
/// that may follow it.
fn symbol(input: &mut &str, symbols: &[&str]) -> ModalResult<()> {
    let rest = symbols
        .iter()
        .find_map(|s| input.strip_prefix(s))
        .ok_or_else(|| ErrMode::Backtrack(ContextError::new()))?;
    *input = rest.strip_prefix(VARIATION_SELECTOR).unwrap_or(rest);
    Ok(())
}

fn parse_recurrence_field(input: &mut &str) -> ModalResult<ParsedTaskMetadata> {
    symbol(input, RECURRENCE_EMOJI)?;
    let _ = space0.parse_next(input)?;

    let mut words = Vec::new();
    loop {
        let trimmed = input.trim_start();
        if trimmed.is_empty() || starts_metadata_token(trimmed) {
            break;
        }
        let word: &str = take_while(1.., |c: char| !c.is_whitespace()).parse_next(input)?;
        words.push(word);
        let _ = space0.parse_next(input)?;
    }

    if words.is_empty() {
        return Err(ErrMode::Backtrack(ContextError::new()));
    }

    Ok(ParsedTaskMetadata {
        recurrence: Some(words.join(" ")),
        ..Default::default()
    })
}

fn parse_on_completion_field(input: &mut &str) -> ModalResult<ParsedTaskMetadata> {
    symbol(input, ON_COMPLETION_EMOJI)?;
    let _ = space0.parse_next(input)?;
    let value: &str = take_while(1.., |c: char| !c.is_whitespace()).parse_next(input)?;

    Ok(ParsedTaskMetadata {
        on_completion: Some(value.trim().to_ascii_lowercase()),
        ..Default::default()
    })
}

fn parse_id_field(input: &mut &str) -> ModalResult<ParsedTaskMetadata> {
    symbol(input, ID_EMOJI)?;
    let _ = space0.parse_next(input)?;
    let id = parse_task_id(input)?;

    Ok(ParsedTaskMetadata {
        id: Some(id.to_string()),
        ..Default::default()
    })
}

fn parse_depends_on_field(input: &mut &str) -> ModalResult<ParsedTaskMetadata> {
    symbol(input, DEPENDS_ON_EMOJI)?;
    let _ = space0.parse_next(input)?;
    let mut ids = Vec::new();
    let first = parse_task_id(input)?;
    ids.push(first.to_string());
    loop {
        let checkpoint = *input;
        let _ = space0.parse_next(input)?;
        if input.starts_with(',') {
            let _ = literal(",").parse_next(input)?;
            let _ = space0.parse_next(input)?;
            match parse_task_id(input) {
                Ok(id) => ids.push(id.to_string()),
                Err(_) => {
                    *input = checkpoint;
                    break;
                }
            }
        } else {
            *input = checkpoint;
            break;
        }
    }

    Ok(ParsedTaskMetadata {
        depends_on: ids,
        ..Default::default()
    })
}

fn parse_task_id<'i>(input: &mut &'i str) -> ModalResult<&'i str> {
    take_while(1.., |c: char| c.is_alphanumeric() || c == '-' || c == '_').parse_next(input)
}

fn parse_dataview_field(input: &mut &str) -> ModalResult<(ParsedTaskMetadata, bool)> {
    let closing = parse_dataview_open(input)?;
    let key: &str = take_while(1.., is_dataview_key_char).parse_next(input)?;
    let trimmed_key = key.trim();
    if trimmed_key.is_empty() {
        return Err(ErrMode::Backtrack(ContextError::new()));
    }
    let _ = literal("::").parse_next(input)?;
    let _ = space0.parse_next(input)?;
    let value = parse_balanced_inline_value(input, closing)?;
    let _ = one_of([closing]).parse_next(input)?;

    let key = trimmed_key.to_ascii_lowercase();
    let value = value.trim().to_string();
    let mut meta = ParsedTaskMetadata::default();
    let clears_priority =
        key == "priority" && matches!(value.to_ascii_lowercase().as_str(), "normal" | "none");
    set_standard_field(&mut meta, &key, &value);
    meta.metadata.insert(key, value);
    Ok((meta, clears_priority))
}

fn parse_dataview_open(input: &mut &str) -> ModalResult<char> {
    let opening = one_of(['[', '(']).parse_next(input)?;
    Ok(match opening {
        '[' => ']',
        '(' => ')',
        _ => unreachable!(),
    })
}

fn is_dataview_key_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | ' ')
}

/// The value of an inline field, up to the `closing` bracket that ends it.
///
/// Tracks nested brackets with a stack so an unmatched `(` inside `[...]`
/// cannot prevent the outer `]` from closing. Stops at the next `[key::` or
/// `(key::` so unclosed fields stay linear.
fn parse_balanced_inline_value<'i>(input: &mut &'i str, closing: char) -> ModalResult<&'i str> {
    let start = *input;
    let mut stack: Vec<char> = Vec::new();
    let mut consumed = 0usize;
    let mut found_close = false;

    for (at, c) in start.char_indices() {
        if matches!(c, '[' | '(') && opens_inline_field(&start[at..]) {
            break;
        }
        match c {
            '[' | '(' => {
                stack.push(c);
                consumed += c.len_utf8();
            }
            ']' if closing == ']' && stack.is_empty() => {
                found_close = true;
                break;
            }
            ')' if closing == ')' && stack.is_empty() => {
                found_close = true;
                break;
            }
            ']' => {
                if stack.last() == Some(&'[') {
                    stack.pop();
                }
                consumed += c.len_utf8();
            }
            ')' => {
                if stack.last() == Some(&'(') {
                    stack.pop();
                }
                consumed += c.len_utf8();
            }
            _ => consumed += c.len_utf8(),
        }
    }

    if !found_close {
        return Err(ErrMode::Backtrack(ContextError::new()));
    }

    let value = &start[..consumed];
    *input = &start[consumed..];
    Ok(value)
}

fn parse_priority_emoji(input: &mut &str) -> ModalResult<ParsedTaskMetadata> {
    let priority = PRIORITY_EMOJI
        .iter()
        .find_map(|(emoji, priority)| symbol(input, &[emoji]).ok().map(|()| *priority))
        .ok_or_else(|| ErrMode::Backtrack(ContextError::new()))?;

    Ok(ParsedTaskMetadata {
        priority: Some(priority),
        ..Default::default()
    })
}

fn parse_tag_field(input: &mut &str) -> ModalResult<ParsedTaskMetadata> {
    let _ = literal("#").parse_next(input)?;
    let name: &str = take_while(1.., |c: char| {
        c.is_alphanumeric()
            || matches!(c, '-' | '_' | '/' | '\u{200D}' | '\u{fe0f}')
            || (!c.is_ascii() && !c.is_whitespace() && !c.is_control())
    })
    .parse_next(input)?;

    if name.starts_with(['-', '/']) || name.chars().all(char::is_numeric) {
        return Err(ErrMode::Backtrack(ContextError::new()));
    }

    let mut meta = ParsedTaskMetadata::default();
    meta.tags.push(name.to_string());
    Ok(meta)
}

fn parse_block_ref_field(input: &mut &str) -> ModalResult<ParsedTaskMetadata> {
    let _ = literal("^").parse_next(input)?;
    let id: &str =
        take_while(1.., |c: char| c.is_alphanumeric() || c == '-' || c == '_').parse_next(input)?;
    // A block reference only lives at the very end of the task line.
    if !input.trim_start().is_empty() {
        return Err(ErrMode::Backtrack(ContextError::new()));
    }

    Ok(ParsedTaskMetadata {
        block_ref: Some(id.to_string()),
        ..Default::default()
    })
}

fn starts_metadata_token(s: &str) -> bool {
    FIELD_EMOJI
        .iter()
        .flat_map(|symbols| symbols.iter())
        .any(|emoji| s.starts_with(emoji))
        || is_priority_metadata_start(s)
        || s.starts_with('#')
        || s.starts_with('^')
        || opens_inline_field(s)
}

/// Whether `s` opens a Dataview inline field: `[key::` or `(key::`. Looks no
/// further than the key, so asking costs the length of the key.
fn opens_inline_field(s: &str) -> bool {
    let Some(after) = s.strip_prefix(['[', '(']) else {
        return false;
    };
    if after.starts_with(char::is_whitespace) {
        return false;
    }
    let key = after
        .find(|c: char| !is_dataview_key_char(c))
        .unwrap_or(after.len());
    !after[..key].trim().is_empty() && after[key..].starts_with("::")
}

fn is_priority_metadata_start(s: &str) -> bool {
    PRIORITY_EMOJI.iter().any(|(emoji, _)| s.starts_with(emoji))
}

/// Whether a whitespace-separated token is exactly one priority emoji.
fn is_priority_emoji(token: &str) -> bool {
    let token = token.strip_suffix(VARIATION_SELECTOR).unwrap_or(token);
    PRIORITY_EMOJI.iter().any(|(emoji, _)| token == *emoji)
}

fn set_standard_field(meta: &mut ParsedTaskMetadata, key: &str, value: &str) {
    match key {
        "due" => meta.due = Some(value.to_string()),
        "scheduled" => meta.scheduled = Some(value.to_string()),
        "start" => meta.start = Some(value.to_string()),
        "done" | "completion" => meta.done = Some(value.to_string()),
        "cancelled" | "canceled" => meta.cancelled = Some(value.to_string()),
        "created" => meta.created = Some(value.to_string()),
        "recurrence" | "repeat" => meta.recurrence = Some(value.to_string()),
        "oncompletion" => meta.on_completion = Some(value.to_ascii_lowercase()),
        "id" => meta.id = Some(value.to_string()),
        "dependson" => meta.depends_on = split_dependency_ids(value),
        "priority" => meta.priority = priority_from_dataview_value(value),
        _ => {}
    }
}

fn split_dependency_ids(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn priority_from_dataview_value(value: &str) -> Option<char> {
    match value.trim().to_ascii_lowercase().as_str() {
        "highest" => Some('🔺'),
        "high" => Some('⏫'),
        "medium" => Some('🔼'),
        "low" => Some('🔽'),
        "lowest" => Some('⏬'),
        "normal" | "none" => None,
        _ => None,
    }
}

fn merge_metadata(dst: &mut ParsedTaskMetadata, src: ParsedTaskMetadata, clears_priority: bool) {
    if src.due.is_some() {
        dst.due = src.due;
    }
    if src.scheduled.is_some() {
        dst.scheduled = src.scheduled;
    }
    if src.start.is_some() {
        dst.start = src.start;
    }
    if src.done.is_some() {
        dst.done = src.done;
    }
    if src.cancelled.is_some() {
        dst.cancelled = src.cancelled;
    }
    if src.created.is_some() {
        dst.created = src.created;
    }
    if clears_priority {
        dst.priority = None;
    } else if src.priority.is_some() {
        dst.priority = src.priority;
    }
    if src.recurrence.is_some() {
        dst.recurrence = src.recurrence;
    }
    if src.on_completion.is_some() {
        dst.on_completion = src.on_completion;
    }
    if src.id.is_some() {
        dst.id = src.id;
    }
    if !src.depends_on.is_empty() {
        dst.depends_on = src.depends_on;
    }
    if src.block_ref.is_some() {
        dst.block_ref = src.block_ref;
    }
    dst.tags.extend(src.tags);
    dst.metadata.extend(src.metadata);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_emoji_metadata() {
        let task = parse_task_line("- [ ] Buy milk 📅 2025-05-15").unwrap();
        assert_eq!(task.description, "Buy milk");
        assert_eq!(task.due.as_deref(), Some("2025-05-15"));
    }

    #[test]
    fn parses_dataview_metadata() {
        let task = parse_task_line("- [ ] Finish report [due:: 2025-06-01]").unwrap();
        assert_eq!(task.description, "Finish report");
        assert_eq!(task.due.as_deref(), Some("2025-06-01"));
        assert_eq!(
            task.metadata.get("due").map(String::as_str),
            Some("2025-06-01")
        );
    }

    #[test]
    fn parses_mixed_emoji_and_dataview() {
        let task = parse_task_line(
            "- [x] Do the thing 📅 2025-05-01 [scheduled:: 2025-05-03] 🔁 every weekday",
        )
        .unwrap();
        assert_eq!(task.description, "Do the thing");
        assert_eq!(task.due.as_deref(), Some("2025-05-01"));
        assert_eq!(task.scheduled.as_deref(), Some("2025-05-03"));
        assert_eq!(task.recurrence.as_deref(), Some("every weekday"));
        assert_eq!(task.status, 'x');
    }

    #[test]
    fn parses_comma_separated_dataview_fields() {
        let task = parse_task_line(
            "- [ ] This is a task [priority:: high], [start:: 2023-04-24], [due:: 2023-05-01]",
        )
        .unwrap();

        assert_eq!(task.description, "This is a task");
        assert_eq!(task.priority, Some('⏫'));
        assert_eq!(task.start.as_deref(), Some("2023-04-24"));
        assert_eq!(task.due.as_deref(), Some("2023-05-01"));
    }

    #[test]
    fn parses_dataview_completion_repeat_and_priority() {
        let task = parse_task_line(
            "- [ ] Ship it [completion:: 2025-07-01] [repeat:: every month] [priority:: high]",
        )
        .unwrap();
        assert_eq!(task.description, "Ship it");
        assert_eq!(task.done.as_deref(), Some("2025-07-01"));
        assert_eq!(task.recurrence.as_deref(), Some("every month"));
        assert_eq!(task.priority, Some('⏫'));
    }

    #[test]
    fn parses_dataview_on_completion_and_dependencies() {
        let task = parse_task_line(
            "- [ ] Blocked work [repeat:: every day], [onCompletion:: delete], [id:: dcf64c], [dependsOn:: abc123,def456]",
        )
        .unwrap();

        assert_eq!(task.description, "Blocked work");
        assert_eq!(task.recurrence.as_deref(), Some("every day"));
        assert_eq!(task.on_completion.as_deref(), Some("delete"));
        assert_eq!(task.id.as_deref(), Some("dcf64c"));
        assert_eq!(
            task.depends_on,
            vec!["abc123".to_string(), "def456".to_string()]
        );
    }

    #[test]
    fn parses_emoji_on_completion_and_dependencies() {
        let task =
            parse_task_line("- [ ] Blocked work 🏁 keep 🆔 dcf64c ⛔ abc123,def456").unwrap();

        assert_eq!(task.description, "Blocked work");
        assert_eq!(task.on_completion.as_deref(), Some("keep"));
        assert_eq!(task.id.as_deref(), Some("dcf64c"));
        assert_eq!(
            task.depends_on,
            vec!["abc123".to_string(), "def456".to_string()]
        );
    }

    #[test]
    fn parses_tags_and_block_ref_after_metadata() {
        let task = parse_task_line("- [ ] Task description 📅 2025-05-10 #urgent #work ^task-123")
            .unwrap();
        assert_eq!(task.description, "Task description");
        assert_eq!(task.due.as_deref(), Some("2025-05-10"));
        assert_eq!(task.tags, vec!["urgent".to_string(), "work".to_string()]);
        assert_eq!(task.block_ref.as_deref(), Some("task-123"));
    }

    #[test]
    fn ignores_false_positive_in_description() {
        let task =
            parse_task_line("- [ ] Review the [due date] section and 📅 2025-04-30").unwrap();
        assert_eq!(task.description, "Review the [due date] section and");
        assert_eq!(task.due.as_deref(), Some("2025-04-30"));
    }

    #[test]
    fn duplicate_fields_rightmost_wins() {
        let task = parse_task_line("- [ ] Task 📅 2025-05-01 📅 2025-06-15").unwrap();
        assert_eq!(task.due.as_deref(), Some("2025-06-15"));
    }

    #[test]
    fn parses_priority() {
        let task = parse_task_line("- [ ] High priority task ⏫").unwrap();
        assert_eq!(task.priority, Some('⏫'));
        assert_eq!(task.description, "High priority task");
    }

    #[test]
    fn keeps_middle_metadata_in_description() {
        let task = parse_task_line(
            "- [ ] 📅 2025-05-01 This date in middle should be ignored ⏳ 2025-05-10",
        )
        .unwrap();
        assert_eq!(
            task.description,
            "📅 2025-05-01 This date in middle should be ignored"
        );
        assert_eq!(task.scheduled.as_deref(), Some("2025-05-10"));
        assert!(task.due.is_none());
    }

    #[test]
    fn parses_dataview_value_with_wikilink() {
        let task = parse_task_line(
            "- [ ] Review PR #123 [project:: [[Team Work]]] 📅 2025-05-20 🔼 #review ^pr-123",
        )
        .unwrap();
        assert_eq!(task.description, "Review PR #123");
        assert_eq!(task.due.as_deref(), Some("2025-05-20"));
        assert_eq!(task.priority, Some('🔼'));
        assert_eq!(task.tags, vec!["review".to_string()]);
        assert_eq!(task.block_ref.as_deref(), Some("pr-123"));
        assert_eq!(
            task.metadata.get("project").map(String::as_str),
            Some("[[Team Work]]")
        );
    }

    #[test]
    fn supports_parenthesized_dataview_fields() {
        let task = parse_task_line("- [ ] Call Alex (due:: 2025-06-01)").unwrap();
        assert_eq!(task.description, "Call Alex");
        assert_eq!(task.due.as_deref(), Some("2025-06-01"));
    }

    #[test]
    fn keeps_bare_recurrence_marker_in_description() {
        let task = parse_task_line("- [ ] Decide recurrence 🔁").unwrap();
        assert_eq!(task.description, "Decide recurrence 🔁");
        assert!(task.recurrence.is_none());
    }
    #[test]
    fn reads_the_alternate_emoji_and_a_variation_selector() {
        let cases = [
            ("- [ ] a 📅\u{fe0f} 2026-10-20", "due"),
            ("- [ ] a 📆 2026-10-20", "due"),
            ("- [ ] a 🗓 2026-10-20", "due"),
            ("- [ ] a 🗓\u{fe0f} 2026-10-20", "due"),
            ("- [ ] a ⌛ 2026-10-20", "scheduled"),
            ("- [ ] a ⏳\u{fe0f} 2026-10-20", "scheduled"),
            ("- [x] a ✅\u{fe0f} 2026-10-20", "done"),
        ];
        for (line, field) in cases {
            let task = parse_task_line(line).unwrap();
            let value = match field {
                "due" => &task.due,
                "scheduled" => &task.scheduled,
                _ => &task.done,
            };
            assert_eq!(value.as_deref(), Some("2026-10-20"), "{line}");
            assert_eq!(task.description, "a", "{line}");
        }
        let task = parse_task_line("- [ ] a ⏫\u{fe0f} 📅 2026-10-21").unwrap();
        assert_eq!(task.priority, Some('⏫'));
        assert_eq!(task.due.as_deref(), Some("2026-10-21"));
        let task = parse_task_line("- [ ] a 🔁\u{fe0f} every day").unwrap();
        assert_eq!(task.recurrence.as_deref(), Some("every day"));
    }

    #[test]
    fn any_one_character_is_a_status() {
        for status in ['>', '!', '?', '*', 'i'] {
            let task = parse_task_line(&format!("- [{status}] a")).unwrap();
            assert_eq!(task.status, status);
        }
        assert!(parse_task_line("- [] a").is_err());
    }
}
