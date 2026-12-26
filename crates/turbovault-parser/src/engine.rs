//! Unified parsing engine - single source of truth for OFM parsing.
//!
//! This module provides a consolidated parsing engine that:
//! - Uses pulldown-cmark for what Markdown's structure decides (headings,
//!   links, list items and so tasks, block quotes and so callouts, code blocks)
//! - Tracks code block/inline code ranges to exclude from OFM regex parsing
//! - Uses regex only for Obsidian's inline syntax (wikilinks, embeds, tags)
//! - Builds LineIndex once and reuses for all position calculations
//!
//! All public parsing APIs delegate to this engine internally.

use pulldown_cmark::{Event, HeadingLevel, LinkType as CmLinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;
use std::borrow::Cow;
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;
use turbovault_core::{
    Callout, CalloutType, Frontmatter, Heading, LineIndex, Link, LinkType, SourcePosition,
    Tag as OFMTag, TaskBuilder, TaskItem,
};

use crate::ParseOptions;
use crate::blocks::slugify;
use crate::dialect::{DialectFeatures, MarkdownDialect};
use crate::frontmatter::{
    BYTE_ORDER_MARK, FrontmatterBlock, FrontmatterFormat, frontmatter_block, lone_cr_to_lf,
    property_exclusions,
};
use crate::parsers::link_utils::{
    classify_url, classify_wikilink, link_destination_end, markdown_link_target, split_wikilink,
};

// ============================================================================
// Compiled regex patterns (LazyLock for Rust 1.80+ SOTA)
// Only for Obsidian-specific syntax not handled by pulldown-cmark
// ============================================================================

/// Wikilink: `[[target]]` or `[[target|display]]`.
///
/// A link sits on one line and holds no bracket, so a `[[` that is never
/// closed is text and does not swallow what follows it: in
/// `[[ and then [[Real]]` the link is `Real`.
static WIKILINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[([^\[\]\n]+)\]\]").unwrap());

/// Embed: `![[target]]` or `![[target|display]]`, under the rule for
/// [`WIKILINK`].
static EMBED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!\[\[([^\[\]\n]+)\]\]").unwrap());

/// A wikilink or embed at the very start of the text.
static OPENS_WITH_WIKILINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^!?\[\[[^\[\]\n]+\]\]").unwrap());

/// Tag: `#tag` or `#parent/child`, at the start of the text or after
/// whitespace, `[` or `(`, so not inside a word or a URL.
///
/// The name follows Obsidian's tag format (its help, Tags): letters and
/// numbers of any script, `_`, `-`, `/` for nesting, and emoji and other
/// symbols. ASCII punctuation and symbols end a tag, those three aside.
/// A combining mark continues a name, so a decomposed `é` stays whole, and
/// so does the joiner inside an emoji sequence. Neither can start one, and
/// nor can `-` or `/`.
static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|[\s\[(])#",
        r"([\p{L}\p{N}_[\p{S}--[\x00-\x7F]]]",
        r"[\p{L}\p{N}\p{M}_\-/\u{200D}[\p{S}--[\x00-\x7F]]]*)",
    ))
    .unwrap()
});

// ============================================================================
// Fast pre-filters (skip regex if pattern not present)
// ============================================================================

#[inline]
fn has_wikilink(content: &str) -> bool {
    content.contains("[[")
}

#[inline]
fn has_tag(content: &str) -> bool {
    content.contains('#')
}

#[inline]
fn has_callout(content: &str) -> bool {
    content.contains("[!")
}

// ============================================================================
// Excluded ranges (code blocks, inline code, etc.)
// ============================================================================

/// Byte ranges to exclude from OFM regex parsing.
/// These are regions where markdown syntax should not be interpreted
/// (code blocks, inline code, HTML blocks, etc.)
#[derive(Debug, Default, Clone)]
struct ExcludedRanges {
    ranges: Vec<Range<usize>>,
}

impl ExcludedRanges {
    /// Check if a byte offset falls within any excluded range.
    #[inline]
    fn contains(&self, offset: usize) -> bool {
        // Optimized: Binary search for O(log N) lookup
        if self.ranges.is_empty() {
            return false;
        }

        // Find the first range that starts AFTER the offset.
        // The candidate range that might contain 'offset' is the one immediately preceding that.
        let idx = self.ranges.partition_point(|r| r.start <= offset);

        if idx == 0 {
            // All ranges start after offset, so none contain it
            return false;
        }

        // Check the range before the partition point
        // partition_point returns the index of the first element where the predicate is false
        // Predicate: r.start <= offset.
        // False means: r.start > offset.
        // So ranges[idx-1].start <= offset.
        let candidate = &self.ranges[idx - 1];
        offset < candidate.end
    }

    /// Add a range to exclude.
    fn add(&mut self, range: Range<usize>) {
        self.ranges.push(range);
    }

    /// Sort and merge overlapping ranges for efficient lookup.
    fn optimize(&mut self) {
        if self.ranges.is_empty() {
            return;
        }
        self.ranges.sort_by_key(|r| r.start);

        let mut merged = Vec::with_capacity(self.ranges.len());
        let mut current = self.ranges[0].clone();

        for range in self.ranges.iter().skip(1) {
            if range.start <= current.end {
                // Overlapping or adjacent, merge
                current.end = current.end.max(range.end);
            } else {
                merged.push(current);
                current = range.clone();
            }
        }
        merged.push(current);
        self.ranges = merged;
    }
}

// ============================================================================
// Parse result structure
// ============================================================================

/// Intermediate parse result used by the engine.
#[derive(Debug, Clone, Default)]
pub(crate) struct ParseResult {
    pub frontmatter: Option<Frontmatter>,
    pub property_error: bool,
    pub fields: Vec<crate::InlineField>,
    /// First omitted image label when nested alt text exhausts its budget.
    pub omitted_label: Option<SourcePosition>,
    pub blocks: Vec<turbovault_core::Block>,
    /// Where the body starts: past a byte order mark and the front matter
    /// block. Zero when the document has neither.
    pub body_start: usize,
    pub headings: Vec<Heading>,
    pub wikilinks: Vec<Link>,
    pub embeds: Vec<Link>,
    pub markdown_links: Vec<Link>,
    pub tags: Vec<OFMTag>,
    pub tasks: Vec<TaskItem>,
    pub callouts: Vec<Callout>,
    pub math: Vec<crate::report::MathExpression>,
    pub highlights: Vec<crate::report::Highlight>,
    pub footnotes: Vec<crate::report::Footnote>,
    pub footnote_refs: Vec<crate::report::FootnoteRef>,
    pub citations: Vec<crate::report::PandocCitation>,
    pub unclosed_comment: Option<SourcePosition>,
}

impl ParseResult {
    /// Get all links combined.
    #[allow(dead_code)]
    pub(crate) fn all_links(&self) -> impl Iterator<Item = &Link> {
        self.wikilinks
            .iter()
            .chain(self.embeds.iter())
            .chain(self.markdown_links.iter())
    }
}

// ============================================================================
// Reference definitions
// ============================================================================

/// A reference definition, `[label]: destination "title"`, which the
/// reference links `[text][label]`, `[label][]` and `[label]` take their
/// destination from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceDefinition {
    /// The label, as written.
    pub label: String,
    /// The note or URL the destination names, decoded the way a
    /// [`Link::target`] is, so a reference link's target equals it.
    pub target: String,
    /// Byte range of the destination as written, angle brackets included.
    pub destination: Range<usize>,
}

/// The reference definitions in `content` that reference links can use, in
/// document order: the first for each label (CommonMark ignores a later one
/// with the same label), and none inside code or frontmatter.
pub(crate) fn reference_definitions(content: &str) -> Vec<ReferenceDefinition> {
    let content = &*lone_cr_to_lf(content);
    let body_start = Document::of(content).body_start;
    let content = crate::visibility::visible_source(content, body_start);
    let parser = Parser::new_ext(&content[body_start..], markdown_options());
    let mut definitions: Vec<ReferenceDefinition> = parser
        .reference_definitions()
        .iter()
        .filter_map(|(label, definition)| {
            let start = destination_start(&content, body_start + definition.span.start)?;
            let end = link_destination_end(&content, start)?;
            Some(ReferenceDefinition {
                label: label.to_string(),
                target: markdown_link_target(&definition.dest),
                destination: start..end,
            })
        })
        .collect();
    definitions.sort_by_key(|definition| definition.destination.start);
    definitions
}

/// Reference uses keyed by opening byte, with the exact destination span of
/// their definition. Use the Markdown parser's label normalization, so two
/// different labels with the same destination remain independent.
pub fn reference_destinations(content: &str) -> std::collections::HashMap<usize, Range<usize>> {
    let source = lone_cr_to_lf(content);
    let base = Document::of(&source).body_start;
    let source = crate::visibility::visible_source(&source, base);
    let mut events = Parser::new_ext(&source[base..], markdown_options()).into_offset_iter();
    let mut destinations = std::collections::HashMap::new();
    let mut definitions = std::collections::HashMap::new();
    while let Some((event, range)) = events.next() {
        if let Event::Start(Tag::Link { link_type, id, .. } | Tag::Image { link_type, id, .. }) =
            event
            && is_reference(link_type)
            && let Some(definition) = events.reference_definitions().get(&id)
        {
            let span = definitions
                .entry(base + definition.span.start)
                .or_insert_with_key(|&offset| {
                    let start = destination_start(&source, offset)?;
                    Some(start..link_destination_end(&source, start)?)
                });
            if let Some(span) = span {
                destinations.insert(base + range.start, span.clone());
            }
        }
    }
    destinations
}

/// Where the destination of the definition whose `[` is at `start` begins:
/// past `[label]:` and the spaces, line break and quote markers before it.
fn destination_start(content: &str, start: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut i = start + 1;
    loop {
        match *bytes.get(i)? {
            b'\\' => i += 1,
            b']' => break,
            _ => {}
        }
        i += 1;
    }
    if bytes.get(i + 1) != Some(&b':') {
        return None;
    }
    i += 2;
    while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r' | b'\n' | b'>')) {
        i += 1;
    }
    Some(i)
}

/// A link that takes its destination from a reference definition.
fn is_reference(link_type: CmLinkType) -> bool {
    matches!(
        link_type,
        CmLinkType::Reference
            | CmLinkType::ReferenceUnknown
            | CmLinkType::Collapsed
            | CmLinkType::CollapsedUnknown
            | CmLinkType::Shortcut
            | CmLinkType::ShortcutUnknown
    )
}

/// The CommonMark extensions the engine reads a document's body with.
///
/// Footnotes are on because Obsidian has them. Without them a definition
/// whose text is one word, `[^1]: Ibid.`, is a CommonMark reference
/// definition, and every `[^1]` in the note is a link to that word.
///
/// Front matter and heading attributes are read here rather than by
/// pulldown-cmark, whose versions of both take too much: a metadata block
/// anywhere in the document, so two rules around a line of text mid-note
/// became the note's frontmatter, and any trailing `{...}` on a heading, so
/// `## GET /users/{id}` lost its `{id}`.
fn markdown_options() -> Options {
    Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_MATH
}

/// How a document divides into front matter and body.
struct Document {
    /// The front matter block, when the document opens with one.
    frontmatter: Option<FrontmatterBlock>,
    /// Where the Markdown starts: past a byte order mark and the front
    /// matter block, at the line ending that follows its closing fence.
    body_start: usize,
}

impl Document {
    fn of(content: &str) -> Self {
        Self::of_with_features(content, DialectFeatures::obsidian())
    }

    fn of_with_features(content: &str, features: DialectFeatures) -> Self {
        let any_fm =
            features.frontmatter_yaml || features.frontmatter_toml || features.frontmatter_json;
        let frontmatter = if any_fm {
            frontmatter_block(content).filter(|b| match b.format {
                FrontmatterFormat::Yaml => features.frontmatter_yaml,
                FrontmatterFormat::Toml => features.frontmatter_toml,
                FrontmatterFormat::Json => features.frontmatter_json,
            })
        } else {
            None
        };
        let body_start = match &frontmatter {
            Some(block) => block.range.end,
            None if content.starts_with(BYTE_ORDER_MARK) => BYTE_ORDER_MARK.len_utf8(),
            None => 0,
        };
        Self {
            frontmatter,
            body_start,
        }
    }
}

/// The attribute block that ends a heading, `## Title {#id .class}`.
pub(crate) struct HeadingAttributes {
    /// Where the heading's text ends, as an offset into the heading's source:
    /// before the block, and before a closing `##` in front of it.
    pub(crate) text_end: usize,
    /// The `#id` the block gives the heading, if it gives one.
    pub(crate) id: Option<String>,
}

impl HeadingAttributes {
    /// The attribute block at the end of the heading whose source is `source`
    /// (an ATX line, or a setext heading's lines and underline), if it has
    /// one.
    ///
    /// A block is found where pulldown-cmark finds it: a trailing `{...}` with
    /// no brace, angle bracket, backslash or line break inside. It counts
    /// only when it holds what Pandoc reads as attributes (`#id`, `.class`,
    /// `key=value` and `-`) and its `{` is not escaped, so `{id}`,
    /// `{"a": 1}` and `\{#id}` stay part of the heading's text.
    pub(crate) fn of(source: &str) -> Option<Self> {
        let opening = source.trim_start_matches(' ');
        let hashes = opening.bytes().take_while(|&byte| byte == b'#').count();
        let is_atx = (1..=6).contains(&hashes)
            && opening[hashes..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
        // A setext heading ends with its underline; its text is the lines
        // before that.
        let lines = if is_atx {
            source
        } else {
            let underlined = source.trim_end_matches(['\n', '\r']);
            &source[..underlined.rfind('\n')?]
        };
        let text = lines.trim_end_matches([' ', '\t', '\n', '\r']);

        let close = text.strip_suffix('}')?.len();
        let open = text[..close].rfind(['{', '}', '<', '>', '\\', '\n', '\r'])?;
        if !text[open..].starts_with('{') {
            return None;
        }
        let escapes = text[..open]
            .bytes()
            .rev()
            .take_while(|&byte| byte == b'\\')
            .count();
        if escapes % 2 == 1 {
            return None;
        }
        let id = attribute_block_id(&text[open + 1..close])?;

        // `## Title ## {#id}`: the closing hashes are not text either.
        let mut text_end = open;
        if is_atx {
            let before = text[..open].trim_end_matches([' ', '\t']);
            let unclosed = before.trim_end_matches('#');
            if unclosed.len() < before.len() && unclosed.ends_with([' ', '\t']) {
                text_end = unclosed.len();
            }
        }
        Some(Self { text_end, id })
    }
}

/// The id a heading attribute block sets (the last `#id` in it), or `None`
/// when `inside` is not an attribute block: it is empty, or holds a token
/// that is not `#id`, `.class`, `key=value` or `-`.
fn attribute_block_id(inside: &str) -> Option<Option<String>> {
    fn is_name(name: &str) -> bool {
        name.chars().any(char::is_alphanumeric)
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
    }

    let mut id = None;
    let mut tokens = 0;
    let mut rest = inside.trim_start();
    while !rest.is_empty() {
        // A token runs to the next space, except that a quoted value,
        // `key="two words"`, runs to its closing quote.
        let mut end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if let Some(equals) = rest[..end].find('=')
            && let Some(quote) = rest[equals + 1..]
                .chars()
                .next()
                .filter(|c| matches!(c, '"' | '\''))
        {
            let value = equals + 2;
            end = value + rest[value..].find(quote)? + 1;
            if !rest[end..].chars().next().is_none_or(char::is_whitespace) {
                return None;
            }
        }
        let token = &rest[..end];
        rest = rest[end..].trim_start();
        tokens += 1;

        if token == "-" {
            continue;
        }
        if let Some(name) = token.strip_prefix('#') {
            if !is_name(name) {
                return None;
            }
            id = Some(name.to_string());
        } else if let Some(name) = token.strip_prefix('.') {
            if !is_name(name) {
                return None;
            }
        } else {
            let (key, value) = token.split_once('=')?;
            if !is_name(key) || value.is_empty() {
                return None;
            }
        }
    }
    (tokens > 0).then_some(id)
}

// ============================================================================
// Core parsing engine
// ============================================================================

/// Unified parsing engine that handles all OFM element extraction.
///
/// Uses a two-phase approach:
/// 1. pulldown-cmark pass: Extract CommonMark elements, tasks and callouts,
///    and the code block ranges
/// 2. Regex pass: Extract wikilinks, embeds and tags, skipping excluded ranges
pub(crate) struct ParseEngine<'a> {
    original: &'a str,
    /// The document, with a lone `\r` read as the line ending it is. The
    /// swap keeps every byte where it was, so offsets index the caller's
    /// text too.
    content: Cow<'a, str>,
    pub(crate) index: LineIndex,
    pub(crate) collect_fields: bool,
    pub(crate) collect_extras: bool,
    dialect: MarkdownDialect,
    source_file: Option<&'a Path>,
    /// The line the last task was found on, as `(line, start, length)`: where
    /// its text starts past the indentation, and how long it is. Tasks can
    /// nest on one line (`- [ ] - [ ] …`), and measuring the line again for
    /// each made a line of them cost its length times its tasks.
    task_line: std::cell::Cell<Option<(usize, usize, usize)>>,
}

impl<'a> ParseEngine<'a> {
    /// Create a new parse engine for the given content using the default
    /// [`MarkdownDialect::Obsidian`] dialect.
    pub(crate) fn new(content: &'a str) -> Self {
        Self::with_dialect(content, MarkdownDialect::Obsidian)
    }

    /// Create a new parse engine configured for `dialect`.
    pub(crate) fn with_dialect(content: &'a str, dialect: MarkdownDialect) -> Self {
        let original = content;
        let features = dialect.features();
        let mut content = lone_cr_to_lf(content);
        if features.comments && content.contains("%%") {
            let body = Document::of_with_features(&content, features).body_start;
            if let Cow::Owned(masked) = crate::visibility::visible_source(&content, body) {
                content = Cow::Owned(masked);
            }
        }
        Self {
            original,
            index: LineIndex::new(&content),
            collect_fields: false,
            collect_extras: false,
            dialect,
            content,
            source_file: None,
            task_line: std::cell::Cell::new(None),
        }
    }

    /// Create engine with source file context and explicit dialect.
    pub(crate) fn with_source_file_and_dialect(
        content: &'a str,
        source_file: &'a Path,
        dialect: MarkdownDialect,
    ) -> Self {
        Self {
            source_file: Some(source_file),
            ..Self::with_dialect(content, dialect)
        }
    }

    /// Parse content with the given options.
    pub(crate) fn parse(&self, options: &ParseOptions) -> ParseResult {
        let mut result = ParseResult::default();
        let features = self.dialect.features();

        // The front matter block, if the document opens with one, and where
        // the Markdown after it starts.
        let document = Document::of_with_features(&self.content, features);
        let body_start = document.body_start;
        result.body_start = body_start;

        // Phase 1: pulldown-cmark pass over the body
        // - Extract headings, markdown links, tasks
        // - Build excluded ranges (code blocks, inline code)
        let excluded = if options.parse_tasks
            || options.parse_callouts
            || options.parse_tags
            || options.parse_headings
            || options.parse_wikilinks
            || options.parse_markdown_links
            || self.collect_extras
        {
            self.pulldown_pass(body_start, options, features, &mut result)
        } else {
            ExcludedRanges::default()
        };

        if let Some(block) = &document.frontmatter {
            if options.parse_frontmatter {
                result.frontmatter = self.parse_frontmatter(block);
                result.property_error = result.frontmatter.is_none()
                    && self.content[block.content.clone()].lines().any(|line| {
                        let line = line.trim();
                        !line.is_empty() && !line.starts_with('#')
                    });
            }

            // Phase 1.5: Extract wikilinks and embeds from frontmatter values.
            // Obsidian vaults commonly store wikilinks in frontmatter fields like
            // Area: "[[Hub]]" and Links: ["[[Doc A]]", "[[Doc B]]"].
            // These are invisible to the body-only regex pass, so we scan them here.
            let frontmatter_text = &self.content[..block.range.end];
            if (options.parse_wikilinks || options.parse_markdown_links)
                && frontmatter_text.contains('[')
                && block.content.len() <= crate::MAX_FRONTMATTER_BYTES
            {
                let mut comments = ExcludedRanges {
                    ranges: property_exclusions(frontmatter_text, block.format),
                };
                comments.optimize();
                if options.parse_wikilinks && features.wikilinks {
                    self.parse_frontmatter_wikilinks(frontmatter_text, &comments, &mut result);
                }
                self.parse_frontmatter_markdown_links(
                    frontmatter_text,
                    &comments,
                    options,
                    features,
                    &mut result,
                );
            }
        }

        // Phase 2: OFM-specific regex pass (respecting excluded ranges)
        let body = &self.content[body_start..];

        if options.parse_wikilinks && (features.wikilinks || features.embeds) {
            if features.wikilinks {
                self.parse_wikilinks(body, body_start, &excluded, &mut result);
            }
            if features.embeds {
                self.parse_embeds(body, body_start, &excluded, &mut result);
            }
            // Markdown-style/HTML embeds were found by the pass above, the
            // `![[...]]` ones just now. They are reported as written.
            result.embeds.sort_by_key(|embed| embed.position.offset);
        }

        if self.collect_fields && features.dataview_fields && body.contains("::") {
            result.fields =
                crate::report::inline_fields(body, body_start, |at| excluded.contains(at));
        }
        if options.parse_tags && features.tags {
            self.parse_tags(body, body_start, &excluded, &mut result);
        }
        if self.collect_extras {
            if features.footnotes && body.contains("[^") {
                self.parse_unresolved_footnote_refs(body, body_start, &excluded, &mut result);
                result.footnote_refs.sort_by_key(|r| r.position.offset);
            }
            if features.highlight && body.contains("==") {
                self.parse_highlights(body, body_start, &excluded, &mut result);
            }
            if features.citations && body.contains("[@") {
                self.parse_pandoc_citations(body, body_start, &excluded, &mut result);
            }
            if features.comments && self.original[body_start..].contains("%%") {
                let spans = crate::visibility::comment_ranges(&self.original[body_start..]);
                let mut open_pos = None;
                for (i, _) in self.original[body_start..].match_indices("%%") {
                    if crate::visibility::escaped(&self.original[body_start..], i) {
                        continue;
                    }
                    let in_span = spans.iter().any(|r| r.contains(&i));
                    if !in_span && !excluded.contains(body_start + i) {
                        open_pos = Some(SourcePosition::from_offset_indexed(
                            &self.index,
                            body_start + i,
                            2,
                        ));
                    }
                }
                result.unclosed_comment = open_pos;
            }
        }

        result
    }

    /// The properties in the front matter `block`, or `None` when it doesn't
    /// parse as a mapping.
    fn parse_frontmatter(&self, block: &FrontmatterBlock) -> Option<Frontmatter> {
        let text = &self.content[block.content.clone()];
        let data = match block.format {
            FrontmatterFormat::Yaml => match crate::parse_frontmatter_yaml(text) {
                Ok(serde_json::Value::Object(map)) => map,
                _ => return None,
            },
            FrontmatterFormat::Toml => crate::frontmatter::parse_frontmatter_toml(text).ok()?,
            FrontmatterFormat::Json => crate::frontmatter::parse_frontmatter_json(text).ok()?,
        };
        Some(Frontmatter {
            data: data.into_iter().collect(),
            position: SourcePosition::start(),
        })
    }

    /// Phase 1: pulldown-cmark pass over the body, which starts at
    /// `body_start`, for CommonMark elements and excluded ranges.
    fn pulldown_pass(
        &self,
        body_start: usize,
        options: &ParseOptions,
        features: DialectFeatures,
        result: &mut ParseResult,
    ) -> ExcludedRanges {
        let mut excluded = ExcludedRanges::default();

        // pulldown-cmark reports offsets into the body it was given; every
        // range below indexes the whole document.
        let parser = Parser::new_ext(&self.content[body_start..], features.engine_options())
            .into_offset_iter()
            .map(|(event, range)| (event, range.start + body_start..range.end + body_start));

        // State tracking
        let mut in_code_block = false;
        let mut code_block_start: usize = 0;
        // The heading being read: its level, the id its attribute block gives
        // it, and where its text ends (the attribute block is not text).
        let mut current_heading: Option<(HeadingLevel, Option<String>, usize)> = None;
        let mut heading_text = String::new();
        let mut heading_start: usize = 0;

        // One entry per open list item, innermost last: the task the item
        // is, when it opens with a checkbox. A stack, because an item can
        // hold a list of its own, and each item is its own task.
        let mut open_items: Vec<Option<OpenTask>> = Vec::new();
        let mut tasks: Vec<(usize, TaskItem)> = Vec::new();

        let mut current_link: Option<(String, CmLinkType)> = None;
        let mut link_text = String::new();
        let mut link_start: usize = 0;
        let mut markdown_link_range_start: Option<usize> = None;
        // Track skipped link starts (inside image alt, wikilinks, checkboxes, HTML)
        // so matching `End(TagEnd::Link)` never closes an outer link early.
        let mut skipped_links: usize = 0;
        // The Markdown images being read, innermost last: an image's alt
        // text can hold another image. `None` stands for one that is not
        // read as an image, so every end still closes its own start.
        let mut open_images: Vec<Option<OpenImage>> = Vec::new();
        // Nested images share their alt text. Append each event once and
        // materialize only the labels actually returned to the caller.
        let mut alt_text = String::new();
        let mut label_budget = self.content.len().saturating_mul(8).max(256 * 1024);

        let find_callouts = features.callouts_obsidian
            && options.parse_callouts
            && has_callout(&self.content[body_start..]);
        // How many quotes are open, and the one that opened with the last
        // event. A callout is a quote whose first line is `[!type]`, so it
        // shows in the event after the quote opens: its first paragraph.
        let mut quote_depth = 0usize;
        let mut opened_quote: Option<Range<usize>> = None;

        let mut html = Vec::<(String, usize)>::new();
        let mut checkbox_end = 0;
        let mut full_body_bytes = 0usize;
        let find_blocks = features.block_ids
            && options.parse_headings
            && self.content[body_start..].contains('^');
        let mut sections: Vec<(Range<usize>, &str)> = Vec::new();
        let source_path = self
            .source_file
            .map(|p| p.to_path_buf())
            .unwrap_or_default();
        for (event, range) in parser {
            // A task's text is its item's first block. What the item holds
            // after that, a sub-list or a second paragraph, is not part of
            // it.
            if let Some(Some(task)) = open_items.last_mut()
                && matches!(
                    event,
                    Event::End(TagEnd::Paragraph | TagEnd::Heading(_))
                        | Event::Start(
                            Tag::List(_)
                                | Tag::BlockQuote(_)
                                | Tag::CodeBlock(_)
                                | Tag::HtmlBlock
                                | Tag::Table(_)
                        )
                        | Event::Rule
                )
            {
                task.reading = false;
            }

            // Retain outer block bounds only for documents containing IDs.
            if find_blocks
                && sections
                    .last()
                    .is_none_or(|(prev, _)| prev.end <= range.start)
            {
                let kind = match event {
                    Event::Start(Tag::List(_)) => Some("list"),
                    Event::Start(Tag::BlockQuote(_)) => Some("quote"),
                    Event::Start(Tag::Table(_)) => Some("table"),
                    Event::Start(Tag::Heading { .. }) => Some("heading"),
                    Event::Start(Tag::Paragraph) => Some("paragraph"),
                    _ => None,
                };
                if let Some(kind) = kind {
                    sections.push((range.clone(), kind));
                }
            }
            let quote_just_opened = opened_quote.take();

            match event {
                Event::InlineHtml(tag) => {
                    excluded.add(range.clone());
                    if features.html_img && options.parse_wikilinks {
                        for img in crate::html_img::find_html_imgs(&tag) {
                            if classify_url(&img.src) != LinkType::ExternalLink {
                                let abs_start = range.start + img.range.start;
                                result.embeds.push(Link {
                                    type_: LinkType::Embed,
                                    source_file: source_path.clone(),
                                    target: markdown_link_target(&img.src),
                                    display_text: (!img.alt.trim().is_empty())
                                        .then(|| img.alt.trim().to_string()),
                                    position: SourcePosition::from_offset_indexed(
                                        &self.index,
                                        abs_start,
                                        img.range.len(),
                                    ),
                                    resolved_target: None,
                                    is_valid: true,
                                });
                            }
                        }
                    }
                    if let Some((closing, name)) = crate::visibility::html_element(&tag) {
                        if !closing {
                            html.push((name, range.start));
                        } else if html.last().is_some_and(|(open, _)| *open == name)
                            && let Some((_, start)) = html.pop()
                        {
                            excluded.add(start..range.end);
                        }
                    }
                }
                Event::End(TagEnd::Paragraph | TagEnd::TableCell | TagEnd::Item) => {
                    html.clear();
                    if options.parse_tasks
                        && matches!(event, Event::End(TagEnd::Item))
                        && let Some(Some(task)) = open_items.pop()
                        && (!task.text.trim().is_empty()
                            || self.content[task.text_start..]
                                .trim_start_matches([' ', '\t'])
                                .chars()
                                .next()
                                .is_none_or(|c| matches!(c, '\n' | '\r')))
                    {
                        tasks.push((range.start, task.build()));
                    }
                }
                Event::InlineMath(value) => {
                    if self.collect_extras {
                        result.math.push(crate::report::MathExpression {
                            value: value.to_string(),
                            display: false,
                            position: SourcePosition::from_offset_indexed(
                                &self.index,
                                range.start,
                                range.len(),
                            ),
                        });
                    }
                    excluded.add(range);
                }
                Event::DisplayMath(value) => {
                    if self.collect_extras {
                        result.math.push(crate::report::MathExpression {
                            value: value.to_string(),
                            display: true,
                            position: SourcePosition::from_offset_indexed(
                                &self.index,
                                range.start,
                                range.len(),
                            ),
                        });
                    }
                    excluded.add(range);
                }
                Event::Start(Tag::FootnoteDefinition(label)) => {
                    if self.collect_extras {
                        result.footnotes.push(crate::report::Footnote {
                            label: label.to_string(),
                            position: SourcePosition::from_offset_indexed(
                                &self.index,
                                range.start,
                                range.len(),
                            ),
                        });
                    }
                }
                Event::FootnoteReference(label) => {
                    if self.collect_extras {
                        result.footnote_refs.push(crate::report::FootnoteRef {
                            label: label.to_string(),
                            position: SourcePosition::from_offset_indexed(
                                &self.index,
                                range.start,
                                range.len(),
                            ),
                        });
                    }
                }
                // === Callouts ===
                Event::Start(Tag::BlockQuote(_)) => {
                    quote_depth += 1;
                    if find_callouts {
                        opened_quote = Some(range.clone());
                    }
                }
                Event::End(TagEnd::BlockQuote(_)) => {
                    quote_depth = quote_depth.saturating_sub(1);
                }
                Event::Start(Tag::Paragraph) => {
                    if let Some(quote) = quote_just_opened
                        && let Some(mut callout) = self.callout_at(&quote, range.start, quote_depth)
                    {
                        if options.full_callouts {
                            let budget = self.content.len().saturating_mul(8).max(256 * 1024);
                            if full_body_bytes.saturating_add(callout.body_position.length)
                                <= budget
                            {
                                callout.content =
                                    render_callout(&self.content, &callout).unwrap_or_default();
                                full_body_bytes += callout.content.len();
                            } else {
                                callout.body_omitted = true;
                            }
                        }
                        result.callouts.push(callout);
                    }
                }

                // === Code blocks (fenced and indented) ===
                Event::Start(Tag::CodeBlock(_)) => {
                    in_code_block = true;
                    code_block_start = range.start;
                }
                Event::End(TagEnd::CodeBlock) => {
                    in_code_block = false;
                    excluded.add(code_block_start..range.end);
                }

                // === Inline code ===
                // Code is text of whatever holds it: a heading, a task, a
                // link's label.
                Event::Code(text) => {
                    if open_images.is_empty() && in_heading_text(&current_heading, &range) {
                        heading_text.push_str(&text);
                    }
                    if let Some(task) = task_reading(&mut open_items, &range) {
                        task.text.push_str(&text);
                        task.literal_end = task.text.len();
                    }
                    if current_link.is_some() {
                        link_text.push_str(&text);
                    }
                    if !open_images.is_empty() {
                        alt_text.push_str(&text);
                    }
                    excluded.add(range.clone());
                }

                // === HTML blocks ===
                Event::Html(html_chunk) => {
                    if features.html_img && options.parse_wikilinks {
                        for img in crate::html_img::find_html_imgs(&html_chunk) {
                            if classify_url(&img.src) != LinkType::ExternalLink {
                                let abs_start = range.start + img.range.start;
                                result.embeds.push(Link {
                                    type_: LinkType::Embed,
                                    source_file: source_path.clone(),
                                    target: markdown_link_target(&img.src),
                                    display_text: (!img.alt.trim().is_empty())
                                        .then(|| img.alt.trim().to_string()),
                                    position: SourcePosition::from_offset_indexed(
                                        &self.index,
                                        abs_start,
                                        img.range.len(),
                                    ),
                                    resolved_target: None,
                                    is_valid: true,
                                });
                            }
                        }
                    }
                    excluded.add(range.clone());
                }

                // === Headings ===
                Event::Start(Tag::Heading { level, .. }) if options.parse_headings => {
                    let attributes = if features.heading_attributes {
                        HeadingAttributes::of(&self.content[range.clone()])
                    } else {
                        None
                    };
                    let text_end = attributes
                        .as_ref()
                        .map_or(range.end, |attributes| range.start + attributes.text_end);
                    current_heading =
                        Some((level, attributes.and_then(|found| found.id), text_end));
                    heading_text.clear();
                    heading_start = range.start;
                }
                Event::End(TagEnd::Heading(_)) => {
                    if let Some((level, id, _)) = current_heading.take() {
                        let level_num = match level {
                            HeadingLevel::H1 => 1,
                            HeadingLevel::H2 => 2,
                            HeadingLevel::H3 => 3,
                            HeadingLevel::H4 => 4,
                            HeadingLevel::H5 => 5,
                            HeadingLevel::H6 => 6,
                        };

                        if heading_text.contains("[[") {
                            heading_text = WIKILINK
                                .replace_all(&heading_text, |caps: &regex::Captures| {
                                    let (target, alias) = split_wikilink(&caps[1]);
                                    alias.unwrap_or(target)
                                })
                                .into_owned();
                        }
                        // Generate anchor if not provided. A heading with no text,
                        // such as one that is only an image, has none, the same
                        // as the block parser reports for it.
                        let anchor = id.or_else(|| {
                            let slug = slugify(&heading_text);
                            (!slug.is_empty()).then_some(slug)
                        });

                        result.headings.push(Heading {
                            text: heading_text.trim().to_string(),
                            level: level_num,
                            position: SourcePosition::from_offset_indexed(
                                &self.index,
                                heading_start,
                                range.end - heading_start,
                            ),
                            anchor,
                        });
                    }
                }

                // === Text ===
                // One piece of text can belong to a heading, a task and a
                // link at once, as in `- [ ] read [the docs](docs.md)`, so
                // each of them takes it. Routing it to the first one that
                // wanted it left such a link with an empty label.
                Event::Text(text) => {
                    // A heading's text is what it renders as, the label the
                    // block parser gives it too: an image's alt is not part
                    // of it, so `# Title ![a](a.png)` is `Title`, not
                    // `Title a` with an anchor of `title-a` (#78, which 2.2.0
                    // fixed in the block parser only).
                    if let Some((_, _, text_end)) = current_heading
                        && open_images.is_empty()
                    {
                        if range.end <= text_end {
                            heading_text.push_str(&text);
                        } else if range.start < text_end {
                            // The text runs into the attribute block. Plain
                            // text is its source byte for byte, so it cuts
                            // where the block starts.
                            let kept = text_end - range.start;
                            if text.len() == range.len() && text.is_char_boundary(kept) {
                                heading_text.push_str(&text[..kept]);
                            }
                        }
                    }
                    if let Some(task) = task_reading(&mut open_items, &range) {
                        task.text.push_str(&text);
                        if markdown_link_range_start.is_some() || !open_images.is_empty() {
                            task.literal_end = task.text.len();
                        }
                    }
                    if current_link.is_some() {
                        link_text.push_str(&text);
                    }
                    if !open_images.is_empty() {
                        alt_text.push_str(&text);
                    }
                }
                // A line break inside a heading, a task or a label separates
                // two words. A setext heading can span lines, and so can a
                // wrapped task.
                Event::SoftBreak | Event::HardBreak => {
                    if in_heading_text(&current_heading, &range) {
                        heading_text.push(' ');
                    }
                    if let Some(task) = task_reading(&mut open_items, &range) {
                        task.text.push(' ');
                    }
                    if current_link.is_some() {
                        link_text.push(' ');
                    }
                    if !open_images.is_empty() {
                        alt_text.push(' ');
                    }
                }

                // === Tasks ===
                // The checkbox is read from the item's source, the one way
                // for every status. pulldown-cmark reports a marker only for
                // `[ ]` and `[x]`; Obsidian takes any character.
                Event::Start(Tag::Item) => {
                    checkbox_end =
                        checkbox(&self.content[range.start..]).map_or(0, |(_, n)| range.start + n);
                    if options.parse_tasks {
                        open_items.push(self.task_at(range.start));
                    }
                }
                // === Markdown Links ===
                // CommonMark 0.31.2 examples 520/575: a link inside an image's
                // alt text is part of the alt text, not a standalone link.
                Event::Start(Tag::Link { .. }) if !open_images.is_empty() => {
                    skipped_links += 1;
                }
                // `[[Note]]` is a wikilink, but when the note also defines
                // `[note]: ...`, CommonMark reads the inner `[Note]` as a
                // shortcut reference to it. That is the wikilink's own text,
                // not a second link.
                Event::Start(Tag::Link { link_type, .. })
                    if features.wikilinks
                        && is_reference(link_type)
                        && self.content[..range.start].ends_with('[')
                        && self.content[range.end..].starts_with(']') =>
                {
                    skipped_links += 1;
                }
                // `[[Smith]](2020)` is the wikilink `Smith` and then a
                // parenthesis, as Obsidian reads it. CommonMark reads a link
                // to `2020` whose text is `[Smith]`, which hid the wikilink
                // and reported a note called `2020`.
                Event::Start(Tag::Link { .. })
                    if features.wikilinks
                        && OPENS_WITH_WIKILINK.is_match(&self.content[range.clone()]) =>
                {
                    skipped_links += 1;
                }
                // `- [a] text` is a task even when the note defines
                // `[a]: ...`, which has CommonMark read the checkbox as a
                // shortcut reference.
                Event::Start(Tag::Link { .. }) if range.end <= checkbox_end || !html.is_empty() => {
                    skipped_links += 1;
                }
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    ..
                }) if !in_code_block => {
                    markdown_link_range_start = Some(range.start);
                    if options.parse_markdown_links {
                        current_link = Some((dest_url.to_string(), link_type));
                        link_text.clear();
                        link_start = range.start;
                    }
                }
                Event::End(TagEnd::Link) if skipped_links > 0 => {
                    skipped_links -= 1;
                }
                Event::End(TagEnd::Link) => {
                    let end = match current_link {
                        Some((_, written_as)) => self.link_end(written_as, range.end),
                        None => range.end,
                    };
                    if let Some(start) = markdown_link_range_start.take() {
                        excluded.add(start..end);
                    }
                    if let Some((url, written_as)) = current_link.take() {
                        // An email autolink, `<someone@example.com>`, has no
                        // scheme to mark it external, but it is an address,
                        // not a file in the vault.
                        let (link_type, target) = if written_as == CmLinkType::Email {
                            (LinkType::ExternalLink, url)
                        } else {
                            (classify_url(&url), markdown_link_target(&url))
                        };

                        result.markdown_links.push(Link {
                            type_: link_type,
                            source_file: self
                                .source_file
                                .map(|p| p.to_path_buf())
                                .unwrap_or_default(),
                            target,
                            display_text: Some(link_text.trim().to_string()),
                            position: SourcePosition::from_offset_indexed(
                                &self.index,
                                link_start,
                                end - link_start,
                            ),
                            resolved_target: None,
                            is_valid: true,
                        });
                    }
                    link_text.clear();
                }

                // === Markdown images ===
                // `![[photo.png]](caption)` is an embed and then a
                // parenthesis, as a wikilink before one is a wikilink.
                Event::Start(Tag::Image { .. })
                    if !html.is_empty()
                        || OPENS_WITH_WIKILINK.is_match(&self.content[range.clone()]) =>
                {
                    open_images.push(None);
                }
                Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    ..
                }) => {
                    open_images.push(Some(OpenImage {
                        start: range.start,
                        written_as: link_type,
                        destination: dest_url.to_string(),
                        alt_start: alt_text.len(),
                    }));
                }
                Event::End(TagEnd::Image) => {
                    if let Some(Some(image)) = open_images.pop() {
                        let end = self.link_end(image.written_as, range.end);
                        // Alt text and destinations should not leak OFM tags.
                        excluded.add(image.start..end);

                        // `![Other](Other.md)` embeds a file of the vault, as
                        // `![[Other]]` does, so it is a link to that file: a
                        // backlink for it, and a span a move rewrites. An
                        // image at a URL is not a link to anything here.
                        if options.parse_wikilinks
                            && !image.destination.is_empty()
                            && classify_url(&image.destination) != LinkType::ExternalLink
                        {
                            let position = SourcePosition::from_offset_indexed(
                                &self.index,
                                image.start,
                                end - image.start,
                            );
                            let display_text = bounded_label(
                                &alt_text[image.alt_start..],
                                position,
                                &mut label_budget,
                                result,
                            );
                            result.embeds.push(Link {
                                type_: LinkType::Embed,
                                source_file: self
                                    .source_file
                                    .map(|p| p.to_path_buf())
                                    .unwrap_or_default(),
                                target: markdown_link_target(&image.destination),
                                display_text,
                                position,
                                resolved_target: None,
                                is_valid: true,
                            });
                        }
                    }
                }

                _ => {}
            }
        }

        // An item closes after the items nested in it, so tasks were
        // collected innermost first. They are reported as written.
        tasks.sort_by_key(|(item_start, _)| *item_start);
        result.tasks.extend(tasks.into_iter().map(|(_, task)| task));

        excluded.optimize();
        if find_blocks {
            self.collect_blocks(body_start, &sections, &excluded, result);
        }
        excluded
    }

    fn collect_blocks(
        &self,
        base: usize,
        sections: &[(Range<usize>, &str)],
        excluded: &ExcludedRanges,
        result: &mut ParseResult,
    ) {
        static ID: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?m)(?:^|[ \t])\^([A-Za-z0-9-]+)[ \t]*\r?$").unwrap());
        let mut floor = base;
        for captures in ID.captures_iter(&self.content[base..]) {
            let id = captures.get(1).unwrap();
            let marker = base + id.start() - 1;
            if excluded.contains(marker) {
                continue;
            }
            let i = sections.partition_point(|(span, _)| span.start <= marker);
            let Some((span, kind)) = i.checked_sub(1).and_then(|i| sections.get(i)) else {
                continue;
            };
            if marker >= span.end {
                continue;
            }
            let mut start = span.start.max(floor);
            let mut end = marker;
            let mut kind = *kind;
            if self.content[start..marker].trim().is_empty() && i >= 2 {
                let (previous, k) = &sections[i - 2];
                if previous.end >= floor && self.content[previous.end..marker].trim().is_empty() {
                    start = previous.start.max(floor);
                    end = previous.end;
                    kind = k;
                }
            } else if kind == "list" {
                let (line, _) = self.index.line_col(marker);
                start = start.max(self.index.line_start(line).unwrap_or(start));
                kind = "list_item";
            }
            let text = self.content[start..end].trim_end();
            result.blocks.push(turbovault_core::Block {
                content: text.to_owned(),
                block_id: Some(id.as_str().to_string()),
                position: SourcePosition::from_offset_indexed(&self.index, start, text.len()),
                type_: kind.into(),
            });
            floor = base + id.end();
        }
    }

    /// Where a link or image that pulldown-cmark ends at `end` ends in the
    /// source. A collapsed reference, `[Note][]`, is reported without its
    /// empty label; the link is all of it.
    fn link_end(&self, written_as: CmLinkType, end: usize) -> usize {
        if written_as == CmLinkType::Collapsed && self.content[end..].starts_with("[]") {
            end + 2
        } else {
            end
        }
    }

    /// The callout the quote at `quote` is, when the paragraph it opens
    /// with, at `text_start`, starts with `[!type]`. `depth` is how many
    /// quotes the callout sits in, itself included.
    ///
    /// This is Obsidian's rule: "add `[!info]` to the first line of a
    /// blockquote". Reading it off the quote, rather than off any line that
    /// looks like one, is what makes a marker on a later line the quote's
    /// text, a marker in a code block code, and a callout inside a callout
    /// a callout.
    fn callout_at(&self, quote: &Range<usize>, text_start: usize, depth: usize) -> Option<Callout> {
        // The first line, not the first paragraph: a quote that opens with
        // an empty `>` line has its text further down.
        if self.content[quote.start..text_start].contains('\n') {
            return None;
        }
        let header_end = line_end_without_line_ending(&self.content, text_start);
        let header = CalloutHeader::of(&self.content[text_start..header_end])?;

        // The callout's first line, from the start of the line when the
        // quote opens it, which it does unless the callout is inside another
        // quote or a list item.
        let (line, _) = self.index.line_col(quote.start);
        let line_start = self.index.line_start(line).unwrap_or(quote.start);
        let start = if self.content[line_start..quote.start].trim().is_empty() {
            line_start
        } else {
            quote.start
        };

        let mut callout = Callout::new(
            parse_callout_type(header.type_),
            header.type_,
            SourcePosition::from_offset_indexed(&self.index, start, header_end - start),
        );
        callout.title = (!header.title.is_empty()).then(|| header.title.to_string());
        callout.body_position = SourcePosition::from_offset_indexed(
            &self.index,
            header_end,
            quote.end.saturating_sub(header_end),
        );
        callout.quote_depth = depth;
        callout.is_foldable = header.foldable;
        callout.initially_expanded = header.expanded;
        callout.metadata = header.metadata.map(str::to_owned);
        Some(callout)
    }

    /// The task the list item at `item_start` is, when it opens with a
    /// checkbox.
    fn task_at(&self, item_start: usize) -> Option<OpenTask> {
        let (status, checkbox_len) = checkbox(&self.content[item_start..])?;
        let (line, _) = self.index.line_col(item_start);
        let (start, length) = match self.task_line.get() {
            Some((cached, start, length)) if cached == line => (start, length),
            _ => {
                let (start, length) = task_line_span(&self.content, &self.index, line);
                self.task_line.set(Some((line, start, length)));
                (start, length)
            }
        };
        Some(OpenTask {
            status,
            text_start: item_start + checkbox_len,
            position: SourcePosition::from_offset_indexed(&self.index, start, length),
            text: String::new(),
            literal_end: 0,
            reading: true,
        })
    }

    /// Parse wikilinks, respecting excluded ranges.
    fn parse_wikilinks(
        &self,
        body: &str,
        body_offset: usize,
        excluded: &ExcludedRanges,
        result: &mut ParseResult,
    ) {
        if !has_wikilink(body) {
            return;
        }

        let source = self
            .source_file
            .map(|p| p.to_path_buf())
            .unwrap_or_default();

        for caps in WIKILINK.captures_iter(body) {
            let full_match = caps.get(0).unwrap();
            let local_start = full_match.start();
            let global_start = body_offset + local_start;

            // Skip if in excluded range (code block, inline code, etc.)
            // Masked comments can hide brackets and create a link that
            // does not exist in the source. Never expose it to the writer.
            if excluded.contains(global_start)
                || crate::visibility::escaped(body, local_start)
                || (matches!(self.content, Cow::Owned(_))
                    && self
                        .original
                        .get(global_start..global_start + full_match.len())
                        != Some(full_match.as_str()))
            {
                continue;
            }

            // Skip if preceded by ! (it's an embed)
            if local_start > 0 && body.as_bytes().get(local_start - 1) == Some(&b'!') {
                continue;
            }

            let raw_target = caps.get(1).unwrap().as_str();
            let (target, display_text) = split_wikilink(raw_target);
            let link_type = classify_wikilink(&target);

            result.wikilinks.push(Link {
                type_: link_type,
                source_file: source.clone(),
                target,
                display_text,
                position: SourcePosition::from_offset_indexed(
                    &self.index,
                    global_start,
                    full_match.len(),
                ),
                resolved_target: None,
                is_valid: true,
            });
        }
    }

    /// Parse embeds, respecting excluded ranges.
    fn parse_embeds(
        &self,
        body: &str,
        body_offset: usize,
        excluded: &ExcludedRanges,
        result: &mut ParseResult,
    ) {
        if !has_wikilink(body) {
            return;
        }

        let source = self
            .source_file
            .map(|p| p.to_path_buf())
            .unwrap_or_default();

        for caps in EMBED.captures_iter(body) {
            let full_match = caps.get(0).unwrap();
            let local_start = full_match.start();
            let global_start = body_offset + local_start;

            // Skip if in excluded range
            // Masked comments can hide brackets and create a link that
            // does not exist in the source. Never expose it to the writer.
            if excluded.contains(global_start)
                || crate::visibility::escaped(body, local_start)
                || (matches!(self.content, Cow::Owned(_))
                    && self
                        .original
                        .get(global_start..global_start + full_match.len())
                        != Some(full_match.as_str()))
            {
                continue;
            }

            let raw_target = caps.get(1).unwrap().as_str();
            let (target, display_text) = split_wikilink(raw_target);

            result.embeds.push(Link {
                type_: LinkType::Embed,
                source_file: source.clone(),
                target,
                display_text,
                position: SourcePosition::from_offset_indexed(
                    &self.index,
                    global_start,
                    full_match.len(),
                ),
                resolved_target: None,
                is_valid: true,
            });
        }
    }

    /// Extract wikilinks and embeds from YAML frontmatter string values.
    ///
    /// Obsidian vaults commonly store wikilinks in frontmatter fields:
    /// ```yaml
    /// Area: "[[My Project Hub]]"
    /// Links:
    ///   - "[[Doc A]]"
    ///   - "[[Doc B]]"
    /// ```
    ///
    /// The body parser skips frontmatter entirely, so these links would be
    /// invisible to the link graph without this dedicated extraction pass.
    ///
    /// A value is scanned whether or not it is quoted. Obsidian asks for
    /// quotes, but people write `up: [[Note]]` too and mean the same link.
    /// A comment is not a value, so a link in one is not a link.
    fn parse_frontmatter_wikilinks(
        &self,
        frontmatter_text: &str,
        comments: &ExcludedRanges,
        result: &mut ParseResult,
    ) {
        if !has_wikilink(frontmatter_text) {
            return;
        }

        let source = self
            .source_file
            .map(|p| p.to_path_buf())
            .unwrap_or_default();

        // Extract wikilinks: [[target]] or [[target|display]]
        for caps in WIKILINK.captures_iter(frontmatter_text) {
            let full_match = caps.get(0).unwrap();
            let global_start = full_match.start();

            // Skip if preceded by ! (it's an embed, handled below)
            if global_start > 0 && frontmatter_text.as_bytes().get(global_start - 1) == Some(&b'!')
            {
                continue;
            }
            if comments.contains(global_start) {
                continue;
            }

            let raw_target = caps.get(1).unwrap().as_str();
            // Unquoted, `coords: [[10, 20]]` is YAML for a list of two
            // numbers, and nobody names a note `10, 20`.
            let quoted = frontmatter_text[..global_start].ends_with(['"', '\'']);
            if !quoted && is_number_list(raw_target) {
                continue;
            }
            let (target, display_text) = split_wikilink(raw_target);
            let target = property_target(frontmatter_text, global_start, target);
            let link_type = classify_wikilink(&target);

            result.wikilinks.push(Link {
                type_: link_type,
                source_file: source.clone(),
                target,
                display_text,
                position: SourcePosition::from_offset_indexed(
                    &self.index,
                    global_start,
                    full_match.len(),
                ),
                resolved_target: None,
                is_valid: true,
            });
        }

        // Extract embeds: ![[target]]
        for caps in EMBED.captures_iter(frontmatter_text) {
            let full_match = caps.get(0).unwrap();
            let global_start = full_match.start();
            if comments.contains(global_start) {
                continue;
            }

            let raw_target = caps.get(1).unwrap().as_str();
            let (target, display_text) = split_wikilink(raw_target);
            let target = property_target(frontmatter_text, global_start, target);

            result.embeds.push(Link {
                type_: LinkType::Embed,
                source_file: source.clone(),
                target,
                display_text,
                position: SourcePosition::from_offset_indexed(
                    &self.index,
                    global_start,
                    full_match.len(),
                ),
                resolved_target: None,
                is_valid: true,
            });
        }
    }

    /// Extract Markdown links from YAML frontmatter string values.
    ///
    /// Since Obsidian 1.11 a text or list property can hold a Markdown link,
    /// `source: "[Paper](papers/paper.md)"`, and Obsidian treats it as a link
    /// like any in the body. Each line is parsed on its own, without its
    /// indentation: YAML nests with indentation that CommonMark would read
    /// as a code block, and a property value never spans a link across lines.
    fn parse_frontmatter_markdown_links(
        &self,
        frontmatter_text: &str,
        comments: &ExcludedRanges,
        options: &ParseOptions,
        features: DialectFeatures,
        result: &mut ParseResult,
    ) {
        let source = self
            .source_file
            .map(|p| p.to_path_buf())
            .unwrap_or_default();

        let mut links = Vec::new();
        let mut line_start = 0;
        let mut label_budget = frontmatter_text.len().saturating_mul(8).max(256 * 1024);
        for line in frontmatter_text.split_inclusive('\n') {
            let value = line.trim_start();
            let value_start = line_start + (line.len() - value.len());
            line_start += line.len();
            if !value.contains("](") {
                continue;
            }

            let mut current = Vec::new();
            let mut text = String::new();
            for (event, range) in Parser::new(value).into_offset_iter() {
                match event {
                    Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                        let active = !comments.contains(value_start + range.start)
                            && !(features.wikilinks
                                && OPENS_WITH_WIKILINK.is_match(&value[range.clone()]));
                        current.push(active.then(|| {
                            (
                                dest_url.to_string(),
                                range.start,
                                value[range.start..].starts_with('!'),
                                text.len(),
                            )
                        }));
                    }
                    Event::Text(t) | Event::Code(t) if !current.is_empty() => text.push_str(&t),
                    Event::End(TagEnd::Link | TagEnd::Image) => {
                        if let Some(Some((url, start, image, label_start))) = current.pop() {
                            let position = SourcePosition::from_offset_indexed(
                                &self.index,
                                value_start + start,
                                range.end - start,
                            );
                            let display_text = if image {
                                bounded_label(
                                    &text[label_start..],
                                    position,
                                    &mut label_budget,
                                    result,
                                )
                            } else {
                                Some(text[label_start..].trim().to_string())
                            };
                            let link = Link {
                                type_: if image {
                                    LinkType::Embed
                                } else {
                                    classify_url(&url)
                                },
                                source_file: source.clone(),
                                target: markdown_link_target(&url),
                                display_text,
                                position,
                                resolved_target: None,
                                is_valid: true,
                            };
                            if image {
                                if options.parse_wikilinks
                                    && !url.is_empty()
                                    && classify_url(&url) != LinkType::ExternalLink
                                {
                                    result.embeds.push(link);
                                }
                            } else if options.parse_markdown_links {
                                links.push(link);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // Frontmatter comes first in the note, so its links do too.
        result.markdown_links.splice(0..0, links);
    }

    /// Parse tags, respecting excluded ranges.
    fn parse_tags(
        &self,
        body: &str,
        body_offset: usize,
        excluded: &ExcludedRanges,
        result: &mut ParseResult,
    ) {
        if !has_tag(body) {
            return;
        }

        let mut excluded = excluded.clone();
        add_wikilink_exclusions(body, body_offset, &mut excluded);
        excluded.optimize();

        for caps in TAG.captures_iter(body) {
            // The actual tag starts at the # character
            let tag_name = caps.get(1).unwrap();
            let local_start = tag_name.start() - 1; // -1 for the # prefix
            let global_start = body_offset + local_start;

            // Skip if in excluded range
            if excluded.contains(global_start) {
                continue;
            }

            let name = tag_name.as_str();

            // "Tags must contain at least one non-numerical character":
            // `#1984` is a number with a hash in front, as an issue
            // reference is, and `#y1984` is a tag.
            if name.chars().all(char::is_numeric) {
                continue;
            }

            result.tags.push(OFMTag {
                name: name.to_string(),
                position: SourcePosition::from_offset_indexed(
                    &self.index,
                    global_start,
                    name.len() + 1, // +1 for #
                ),
                is_nested: name.contains('/'),
            });
        }
    }

    /// Scan for `[^label]` footnote references that pulldown-cmark omitted
    /// because no matching `[^label]:` definition exists in the document.
    fn parse_unresolved_footnote_refs(
        &self,
        body: &str,
        body_offset: usize,
        excluded: &ExcludedRanges,
        result: &mut ParseResult,
    ) {
        static FN_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\^([^\]\s]+)\]").unwrap());
        let seen: std::collections::HashSet<usize> = result
            .footnote_refs
            .iter()
            .map(|r| r.position.offset)
            .collect();
        for caps in FN_REF.captures_iter(body) {
            let full = caps.get(0).unwrap();
            let abs = body_offset + full.start();
            if seen.contains(&abs)
                || excluded.contains(abs)
                || crate::visibility::escaped(body, full.start())
                || body[full.end()..].starts_with(':')
            {
                continue;
            }
            result.footnote_refs.push(crate::report::FootnoteRef {
                label: caps.get(1).unwrap().as_str().to_string(),
                position: SourcePosition::from_offset_indexed(&self.index, abs, full.len()),
            });
        }
    }

    /// Extract paired `==highlight==` spans outside excluded regions.
    fn parse_highlights(
        &self,
        body: &str,
        body_offset: usize,
        excluded: &ExcludedRanges,
        result: &mut ParseResult,
    ) {
        static HIGHLIGHT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"==([^=\n]+)==").unwrap());
        for caps in HIGHLIGHT.captures_iter(body) {
            let full = caps.get(0).unwrap();
            let abs = body_offset + full.start();
            if excluded.contains(abs) || crate::visibility::escaped(body, full.start()) {
                continue;
            }
            result.highlights.push(crate::report::Highlight {
                value: caps.get(1).unwrap().as_str().to_string(),
                position: SourcePosition::from_offset_indexed(&self.index, abs, full.len()),
            });
        }
    }

    /// Extract Pandoc citation groups (`[@key]`, `[@a; @b]`) outside excluded regions.
    fn parse_pandoc_citations(
        &self,
        body: &str,
        body_offset: usize,
        excluded: &ExcludedRanges,
        result: &mut ParseResult,
    ) {
        static CITATION: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\[([^\[\]\n]*@[^\s\[\];,]+[^\[\]\n]*)\]").unwrap());
        static CITE_KEY: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"@([A-Za-z0-9_][A-Za-z0-9_:.#$%&\-+?<>~/]*)").unwrap());
        for caps in CITATION.captures_iter(body) {
            let full = caps.get(0).unwrap();
            let abs = body_offset + full.start();
            if excluded.contains(abs) || crate::visibility::escaped(body, full.start()) {
                continue;
            }
            let inner = caps.get(1).unwrap().as_str();
            let keys: Vec<String> = CITE_KEY
                .captures_iter(inner)
                .map(|c| c[1].to_string())
                .collect();
            if !keys.is_empty() {
                result.citations.push(crate::report::PandocCitation {
                    keys,
                    raw: full.as_str().to_string(),
                    position: SourcePosition::from_offset_indexed(&self.index, abs, full.len()),
                });
            }
        }
    }
}

// ============================================================================
// Helper functions
// ============================================================================

/// Exclude Obsidian link spans from tag parsing.
///
/// Same-document anchors such as `[[#Heading]]` and embedded anchors such as
/// `![[#Preview]]` contain `#`, but they are links, not tags.
fn add_wikilink_exclusions(body: &str, body_offset: usize, excluded: &mut ExcludedRanges) {
    if !has_wikilink(body) {
        return;
    }

    for mat in WIKILINK.find_iter(body) {
        excluded.add(body_offset + mat.start()..body_offset + mat.end());
    }

    for mat in EMBED.find_iter(body) {
        excluded.add(body_offset + mat.start()..body_offset + mat.end());
    }
}

/// The first line of a callout: `[!type]`, a fold marker, a title.
pub(crate) struct CalloutHeader<'a> {
    /// The type identifier, as written.
    pub(crate) type_: &'a str,
    /// Whether a `+` or `-` follows the type.
    pub(crate) foldable: bool,
    pub(crate) expanded: Option<bool>,
    pub(crate) metadata: Option<&'a str>,
    /// The text after that, without the space around it. Empty when the
    /// callout has no title.
    pub(crate) title: &'a str,
}

impl<'a> CalloutHeader<'a> {
    /// The header `line` is, if it opens with `[!type]`.
    ///
    /// A type identifier is whatever the brackets hold, so a custom type
    /// such as `[!custom-question-type]` is one. What follows a `|` in it is
    /// metadata for a theme (`[!note|right]`), not part of the type. A
    /// bracket is not: `[![badge](b.svg)](x)` is a linked image.
    pub(crate) fn of(line: &'a str) -> Option<Self> {
        let inside = line.strip_prefix("[!")?;
        let close = inside.find(']')?;
        let (identifier, rest) = (&inside[..close], &inside[close + 1..]);
        let type_ = identifier.split('|').next().unwrap_or_default().trim();
        if type_.is_empty() || identifier.contains('[') {
            return None;
        }
        let expanded = rest
            .strip_prefix('+')
            .map(|_| true)
            .or_else(|| rest.strip_prefix('-').map(|_| false));
        let (foldable, rest) = match rest.strip_prefix(['+', '-']) {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        Some(Self {
            type_,
            foldable,
            expanded,
            metadata: identifier.split_once('|').map(|(_, data)| data),
            title: rest.trim(),
        })
    }
}

fn render_callout(source: &str, callout: &Callout) -> Option<String> {
    let pos = callout.body_position;
    let text = source.get(pos.offset..pos.offset.checked_add(pos.length)?)?;
    let mut lines: Vec<_> = text
        .lines()
        .skip(1)
        .map(|line| without_quote_markers(line, callout.quote_depth))
        .collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    Some(lines.join("\n"))
}

/// Render one callout on demand against the same source as its header.
/// This also works for a body omitted by the bulk expansion budget.
pub fn callout_body(source: &str, callout: &Callout) -> Option<String> {
    let source = lone_cr_to_lf(source);
    let visible = crate::visibility::visible_source(&source, Document::of(&source).body_start);
    render_callout(&visible, callout)
}

/// `line` without the `>` markers of the `depth` quotes it sits in, and the
/// one space after each. A line that continues a quote without a marker
/// (CommonMark's lazy continuation) is returned as it is.
fn without_quote_markers(line: &str, depth: usize) -> &str {
    let mut rest = line;
    for _ in 0..depth {
        let Some(quoted) = rest.trim_start_matches([' ', '\t']).strip_prefix('>') else {
            break;
        };
        rest = quoted.strip_prefix(' ').unwrap_or(quoted);
    }
    rest
}

/// A Markdown image being read: `![alt](destination)`.
struct OpenImage {
    /// Where the image starts, at its `!`.
    start: usize,
    /// The form it is written in: inline, or one of the reference forms.
    written_as: CmLinkType,
    /// Its destination, as written.
    destination: String,
    /// Start in the shared alt text buffer.
    alt_start: usize,
}

fn bounded_label(
    text: &str,
    position: SourcePosition,
    budget: &mut usize,
    result: &mut ParseResult,
) -> Option<String> {
    if text.len() > *budget {
        result.omitted_label.get_or_insert(position);
        return None;
    }
    *budget -= text.len();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A task whose list item is still open.
struct OpenTask {
    /// The character in the checkbox.
    status: char,
    /// Where the checkbox ends. Inline events before this are the checkbox
    /// itself, which pulldown-cmark reports as text unless it is `[ ]` or
    /// `[x]`.
    text_start: usize,
    /// The task's line.
    position: SourcePosition,
    /// The task's text so far.
    text: String,
    literal_end: usize,
    /// Whether the item's first block, which is the task's text, is still
    /// being read.
    reading: bool,
}

impl OpenTask {
    fn build(self) -> TaskItem {
        let (literal, suffix) = self.text.split_at(self.literal_end);
        let mut task = TaskBuilder {
            content: suffix.trim().to_owned(),
            is_completed: crate::models::TaskStatus::from_marker(self.status).is_completed(),
            status: Some(self.status),
            position: self.position,
        }
        .build();
        if !literal.is_empty() {
            let keep = suffix.len() - suffix.trim_start().len() + task.content.len();
            task.content = self.text[..self.literal_end + keep].trim().to_string();
        }
        task
    }
}

/// The task an inline at `range` is text of: the innermost open item's,
/// while its first block is being read.
fn task_reading<'a>(
    open_items: &'a mut [Option<OpenTask>],
    range: &Range<usize>,
) -> Option<&'a mut OpenTask> {
    open_items
        .last_mut()?
        .as_mut()
        .filter(|task| task.reading && range.start >= task.text_start)
}

/// The checkbox a list item opens with, given the item's source from its
/// marker on: the character between the brackets, and the length of the
/// item up to the end of the checkbox.
///
/// A checkbox follows the list marker (a bullet, or a number and its `.` or
/// `)`), holds exactly one character, and is followed by whitespace or the
/// end of the line, as GFM asks of `[ ]` and `[x]`. Obsidian takes any
/// character as the status: `- [/] started`, `1. [?] unsure`.
fn checkbox(item: &str) -> Option<(char, usize)> {
    let after_marker = item.strip_prefix(['-', '*', '+']).or_else(|| {
        let after_number = item.trim_start_matches(|c: char| c.is_ascii_digit());
        (after_number.len() < item.len())
            .then(|| after_number.strip_prefix(['.', ')']))
            .flatten()
    })?;
    let mut inside = after_marker
        .trim_start_matches([' ', '\t'])
        .strip_prefix('[')?
        .chars();
    let status = inside.next().filter(|c| !matches!(c, '\n' | '\r'))?;
    let after = inside.as_str().strip_prefix(']')?;
    after
        .chars()
        .next()
        .is_none_or(char::is_whitespace)
        .then_some((status, item.len() - after.len()))
}

fn property_target(source: &str, start: usize, target: String) -> String {
    if !target.contains(['\\', '\'']) {
        return target;
    }
    let prefix = source[..start].trim_end_matches('!');
    if prefix.ends_with('\'')
        && source
            .trim_start_matches(BYTE_ORDER_MARK)
            .starts_with("---")
    {
        target.replace("''", "'")
    } else if prefix.ends_with('"') {
        target.replace("\\\"", "\"").replace("\\\\", "\\")
    } else {
        target
    }
}

/// Whether `inner` is two or more numbers with commas between them, the
/// inside of a YAML list such as `[10, 20]`.
fn is_number_list(inner: &str) -> bool {
    inner.contains(',')
        && inner
            .split(',')
            .all(|part| part.trim().parse::<f64>().is_ok())
}

/// Whether an inline at `range` is part of the text of the heading being
/// read, rather than of the attribute block that ends it.
fn in_heading_text(
    heading: &Option<(HeadingLevel, Option<String>, usize)>,
    range: &Range<usize>,
) -> bool {
    heading
        .as_ref()
        .is_some_and(|(_, _, text_end)| range.start < *text_end)
}

/// Where the text of document line `line` starts past its indentation, and
/// how long it is from there to its line ending.
fn task_line_span(content: &str, index: &LineIndex, line: usize) -> (usize, usize) {
    let line_start = index.line_start(line).unwrap_or(0);
    let line_end = line_end_without_line_ending(content, line_start);
    let start = line_start + leading_ascii_whitespace_len(&content[line_start..line_end]);
    (start, line_end - start)
}

fn line_end_without_line_ending(content: &str, line_start: usize) -> usize {
    let rest = content.get(line_start..).unwrap_or_default();
    let mut line_end = rest
        .find('\n')
        .map(|idx| line_start + idx)
        .unwrap_or(content.len());

    if line_end > line_start && content.as_bytes().get(line_end - 1) == Some(&b'\r') {
        line_end -= 1;
    }

    line_end
}

fn leading_ascii_whitespace_len(s: &str) -> usize {
    s.as_bytes()
        .iter()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count()
}

/// The callout type a type identifier names, by Obsidian's list of
/// supported types and their aliases (its help, Callouts). The identifier
/// is case-insensitive, and "any unsupported type defaults to the `note`
/// type", which is where a custom type lands.
///
/// Obsidian lists `important` as an alias of `tip`. It keeps its own
/// variant here, as GitHub's `[!IMPORTANT]` alert is a type of its own.
pub(crate) fn parse_callout_type(type_str: &str) -> CalloutType {
    match type_str.to_lowercase().as_str() {
        "note" => CalloutType::Note,
        "abstract" | "summary" | "tldr" => CalloutType::Abstract,
        "tip" | "hint" => CalloutType::Tip,
        "info" => CalloutType::Info,
        "todo" => CalloutType::Todo,
        "important" => CalloutType::Important,
        "success" | "check" | "done" => CalloutType::Success,
        "question" | "help" | "faq" => CalloutType::Question,
        "warning" | "caution" | "attention" => CalloutType::Warning,
        "failure" | "fail" | "missing" => CalloutType::Failure,
        "danger" | "error" => CalloutType::Danger,
        "bug" => CalloutType::Bug,
        "example" => CalloutType::Example,
        "quote" | "cite" => CalloutType::Quote,
        _ => CalloutType::Note,
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// The heading list is what an outline prints and what its anchors are
    /// cut from, so it has to agree with the block parser's heading text:
    /// an image contributes nothing, a link its label (#78).
    #[test]
    fn a_heading_list_entry_is_its_text_without_image_alt() {
        let headings = crate::parse_headings(
            "# Title ![a](a.png)\n\n## See [docs](u) here\n\n## ![logo](l.png)\n\nSetext\nhead\n===\n",
        );
        let shown: Vec<_> = headings
            .iter()
            .map(|h| (h.text.as_str(), h.anchor.as_deref()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Title", Some("title")),
                ("See docs here", Some("see-docs-here")),
                ("", None),
                ("Setext head", Some("setext-head")),
            ]
        );
    }

    fn headings(content: &str) -> Vec<(String, Option<String>)> {
        crate::parse_headings(content)
            .into_iter()
            .map(|heading| (heading.text, heading.anchor))
            .collect()
    }

    fn heading(text: &str, anchor: &str) -> (String, Option<String>) {
        (text.to_string(), Some(anchor.to_string()))
    }

    /// Only the start of a note is front matter. Two rules around a line of
    /// text further down are a rule and a setext heading, as CommonMark and
    /// Obsidian read them. They used to become the note's frontmatter, which
    /// dropped every tag above them and cut the note's content off there.
    #[test]
    fn rules_in_the_middle_of_a_note_are_not_front_matter() {
        let content = "# Title\n\nIntro #first [[A]] and `[[code]]`.\n\n---\nStatus: done\n---\n\nRest #second [[B]]\n";
        let result = ParseEngine::new(content).parse(&ParseOptions::all());

        assert!(result.frontmatter.is_none());
        assert_eq!(result.body_start, 0);
        let tags: Vec<_> = result.tags.iter().map(|tag| tag.name.as_str()).collect();
        assert_eq!(tags, ["first", "second"]);
        let links: Vec<_> = result.wikilinks.iter().map(|l| l.target.as_str()).collect();
        assert_eq!(links, ["A", "B"]);
        assert_eq!(
            headings(content),
            [
                heading("Title", "title"),
                heading("Status: done", "status-done")
            ]
        );
    }

    #[test]
    fn a_heading_keeps_a_brace_block_that_is_not_attributes() {
        assert_eq!(
            headings("## GET /users/{id}\n"),
            [heading("GET /users/{id}", "get-usersid")]
        );
        assert_eq!(
            headings("## JSON {\"a\": 1}\n"),
            [heading("JSON {\"a\": 1}", "json-a-1")]
        );
        assert_eq!(
            headings("## Title {word}\n"),
            [heading("Title {word}", "title-word")]
        );
        assert_eq!(headings("## Title {}\n"), [heading("Title {}", "title")]);
        assert_eq!(
            headings("## Format {:>8}\n"),
            [heading("Format {:>8}", "format-8")]
        );
        assert_eq!(headings("## {{name}}\n"), [heading("{{name}}", "name")]);
        // The author escaped the brace: it is text, and the backslash is not.
        assert_eq!(
            headings("## Title \\{#id}\n"),
            [heading("Title {#id}", "title-id")]
        );
    }

    #[test]
    fn a_heading_attribute_block_gives_the_id_and_is_not_text() {
        assert_eq!(
            headings("## Title {#custom .cls}\n"),
            [heading("Title", "custom")]
        );
        assert_eq!(
            headings("## Title {.cls key=value -}\n"),
            [heading("Title", "title")]
        );
        assert_eq!(
            headings("## Title {#a key=\"two words\"}\n"),
            [heading("Title", "a")]
        );
        // Closing hashes before the block go with it.
        assert_eq!(headings("## Title ## {#id}\n"), [heading("Title", "id")]);
        assert_eq!(headings("## C# {#csharp}\n"), [heading("C#", "csharp")]);
        // Inline markup before the block is still read as markup.
        assert_eq!(
            headings("## `code` and *em* {#_id_}\n"),
            [heading("code and em", "_id_")]
        );
        assert_eq!(headings("## {#only}\n"), [heading("", "only")]);
        assert_eq!(headings("> ## Quoted {#q}\n"), [heading("Quoted", "q")]);
        // Setext headings carry the block on their last line of text.
        assert_eq!(headings("Setext {#s1}\n=====\n"), [heading("Setext", "s1")]);
        assert_eq!(
            headings("Two\nlines {.x #s2}\n-----\n"),
            [heading("Two lines", "s2")]
        );
    }

    /// CommonMark counts a lone `\r` as a line ending; a file saved with
    /// classic Mac line endings has no other kind.
    #[test]
    fn a_lone_carriage_return_ends_a_line() {
        let content = "# One\r## Two\r### Three\r";
        let found = crate::parse_headings(content);
        let shown: Vec<_> = found
            .iter()
            .map(|h| (h.text.as_str(), h.position.line, h.position.offset))
            .collect();
        assert_eq!(shown, [("One", 1, 0), ("Two", 2, 6), ("Three", 3, 13)]);
        assert_eq!(&content[13..13 + found[2].position.length], "### Three\r");
    }

    /// A byte order mark is not text: it hides neither the first heading nor
    /// the frontmatter, and offsets still index the note as given.
    #[test]
    fn a_byte_order_mark_hides_nothing() {
        let content = "\u{feff}# Title\n\n## Next\n";
        let found = crate::parse_headings(content);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].position.offset, 3);
        assert_eq!(&content[3..3 + found[0].position.length], "# Title\n");

        let content = "\u{feff}---\ntitle: Plan\n---\n#tag at the start\n";
        let result = ParseEngine::new(content).parse(&ParseOptions::all());
        assert_eq!(result.frontmatter.unwrap().data["title"], "Plan");
        assert_eq!(result.tags[0].name, "tag");

        let result = ParseEngine::new("\u{feff}#tag first\n").parse(&ParseOptions::all());
        assert_eq!(result.tags[0].name, "tag");
        assert_eq!(result.body_start, 3);
    }

    /// Hugo and Zola write front matter as TOML between `+++` lines. A `#`
    /// comment in it is not a heading, and its values are the properties.
    #[test]
    fn toml_front_matter_is_front_matter() {
        let content =
            "+++\n# a comment\ntitle = \"Post\"\nrelated = \"[[Other]]\"\n+++\n\n# Real\n";
        let result = ParseEngine::new(content).parse(&ParseOptions::all());
        assert_eq!(result.frontmatter.unwrap().data["title"], "Post");
        assert_eq!(result.headings.len(), 1);
        assert_eq!(result.headings[0].text, "Real");
        assert_eq!(result.wikilinks[0].target, "Other");
    }

    #[test]
    fn reference_definitions_are_found_after_front_matter() {
        let content = "\u{feff}---\na: 1\n---\nSee [the paper][p].\n\n[p]: papers/My%20Paper.md\n";
        let definitions = reference_definitions(content);
        assert_eq!(definitions.len(), 1);
        assert_eq!(
            &content[definitions[0].destination.clone()],
            "papers/My%20Paper.md"
        );
    }

    #[test]
    fn test_engine_wikilinks() {
        let content = "See [[Note]] and [[Other|display]]";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 2);
        assert_eq!(result.wikilinks[0].target, "Note");
        assert_eq!(result.wikilinks[1].target, "Other");
        assert_eq!(
            result.wikilinks[1].display_text,
            Some("display".to_string())
        );
    }

    #[test]
    fn test_engine_table_escaped_pipe() {
        // Inside a table Obsidian escapes the alias pipe as `\|`; the
        // backslash is part of neither the target nor the display text.
        let content = "| Area | Links |\n|---|---|\n| MCP | [[turbomcp\\|TurboMCP]], [[dagent]] |\n| Art | ![[diagram.png\\|300]] |\n";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        let wikilinks: Vec<_> = result
            .wikilinks
            .iter()
            .map(|link| (link.target.as_str(), link.display_text.as_deref()))
            .collect();
        assert_eq!(
            wikilinks,
            [("turbomcp", Some("TurboMCP")), ("dagent", None)]
        );
        assert_eq!(result.embeds.len(), 1);
        assert_eq!(result.embeds[0].target, "diagram.png");
        assert_eq!(result.embeds[0].display_text.as_deref(), Some("300"));
    }

    #[test]
    fn test_engine_embeds_not_wikilinks() {
        let content = "[[Link]] and ![[Embed]]";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.embeds.len(), 1);
        assert_eq!(result.wikilinks[0].target, "Link");
        assert_eq!(result.embeds[0].target, "Embed");
    }

    #[test]
    fn test_engine_markdown_links() {
        let content = "[text](url) and ![image](img.png)";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        // pulldown-cmark handles this - images are Tag::Image, not Tag::Link
        assert_eq!(result.markdown_links.len(), 1);
        assert_eq!(result.markdown_links[0].target, "url");
    }

    #[test]
    fn test_engine_tags() {
        let content = "Has #tag and #nested/tag";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.tags.len(), 2);
        assert!(!result.tags[0].is_nested);
        assert!(result.tags[1].is_nested);
    }

    #[test]
    fn test_engine_headings_via_pulldown() {
        let content = "# Heading 1\n\n## Heading 2\n\n### Heading 3";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.headings.len(), 3);
        assert_eq!(result.headings[0].level, 1);
        assert_eq!(result.headings[0].text, "Heading 1");
        assert_eq!(result.headings[1].level, 2);
        assert_eq!(result.headings[2].level, 3);
    }

    // Regression test for PR #15: inline code inside a heading must appear in
    // the extracted heading text rather than being dropped.
    #[test]
    fn test_engine_heading_with_inline_code() {
        let content = "# Use `foo()` carefully\n\nBody.";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.headings.len(), 1);
        assert_eq!(result.headings[0].text, "Use foo() carefully");
    }

    #[test]
    fn test_engine_tasks_via_pulldown() {
        let content = "- [ ] Todo task\n- [x] Done task";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.tasks.len(), 2);
        assert!(!result.tasks[0].is_completed);
        assert_eq!(result.tasks[0].content, "Todo task");
        assert!(result.tasks[1].is_completed);
        assert_eq!(result.tasks[1].content, "Done task");
    }

    #[test]
    fn test_engine_frontmatter() {
        let content = "---\ntitle: Test\nauthor: Alice\n---\n\n# Content";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert!(result.frontmatter.is_some());
        let fm = result.frontmatter.unwrap();
        assert_eq!(fm.data.get("title").and_then(|v| v.as_str()), Some("Test"));
        assert_eq!(
            fm.data.get("author").and_then(|v| v.as_str()),
            Some("Alice")
        );
    }

    #[test]
    fn test_engine_callout_simple() {
        let content = "> [!NOTE] This is a note\n> Content here";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.callouts.len(), 1);
        assert_eq!(result.callouts[0].type_, CalloutType::Note);
        assert_eq!(result.callouts[0].title, Some("This is a note".to_string()));
    }

    #[test]
    fn test_engine_callout_full() {
        let content = "> [!WARNING] Title\n> Line 1\n> Line 2";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all().with_full_callouts());

        assert_eq!(result.callouts.len(), 1);
        assert_eq!(result.callouts[0].content, "Line 1\nLine 2");
    }

    #[test]
    fn test_full_callout_crlf_offsets_next_callout() {
        let content = "> [!NOTE] First\r\n> Line 1\r\n\r\n> [!WARNING] Second\r\n> Line 2";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all().with_full_callouts());

        assert_eq!(result.callouts.len(), 2);
        assert_eq!(result.callouts[0].content, "Line 1");
        assert_eq!(result.callouts[1].title, Some("Second".to_string()));
        assert_eq!(result.callouts[1].content, "Line 2");
        assert_eq!(result.callouts[1].position.line, 4);
        assert_eq!(result.callouts[1].position.column, 1);
    }

    // =========================================================================
    // CODE BLOCK EXCLUSION TESTS - The main reason for pulldown-cmark
    // =========================================================================

    #[test]
    fn test_code_block_excludes_wikilinks() {
        let content = r#"
Normal [[Valid Link]] here.

```rust
// Code block
let link = "[[Fake Link Inside Code]]";
```

Also [[Another Valid]]
"#;
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        // Should only find the 2 valid links, NOT the one inside the code block
        assert_eq!(result.wikilinks.len(), 2);
        assert_eq!(result.wikilinks[0].target, "Valid Link");
        assert_eq!(result.wikilinks[1].target, "Another Valid");
    }

    #[test]
    fn test_code_block_excludes_embeds() {
        let content = r#"
![[Valid Embed]]

```
![[Fake Embed In Code]]
```
"#;
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.embeds.len(), 1);
        assert_eq!(result.embeds[0].target, "Valid Embed");
    }

    #[test]
    fn test_code_block_excludes_tags() {
        let content = r##"
Real #tag here.

```python
# This is a comment, not a tag
x = "#notag"
```

Another #valid-tag
"##;
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.tags.len(), 2);
        assert_eq!(result.tags[0].name, "tag");
        assert_eq!(result.tags[1].name, "valid-tag");
    }

    #[test]
    fn test_inline_code_excludes_patterns() {
        let content = "See [[Valid]] and `[[Not A Link]]` inline";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "Valid");
    }

    #[test]
    fn test_indented_code_block_excludes() {
        let content = r#"
Normal [[Link]]

    // Indented code block
    [[Not A Link]]

Back to normal [[Valid]]
"#;
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        // Indented code blocks are also excluded
        assert_eq!(result.wikilinks.len(), 2);
    }

    #[test]
    fn test_multiple_code_blocks() {
        let content = r#"
[[Link1]]

```
[[Fake1]]
```

[[Link2]]

```python
[[Fake2]]
```

[[Link3]]
"#;
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 3);
        assert_eq!(result.wikilinks[0].target, "Link1");
        assert_eq!(result.wikilinks[1].target, "Link2");
        assert_eq!(result.wikilinks[2].target, "Link3");
    }

    #[test]
    fn test_position_tracking() {
        let content = "Line 1\n[[Link]] on line 2";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks[0].position.line, 2);
        assert_eq!(result.wikilinks[0].position.column, 1);
        assert_eq!(result.wikilinks[0].position.offset, 7);
    }

    #[test]
    fn test_selective_parsing() {
        let content = "# Heading\n[[Link]] #tag";
        let engine = ParseEngine::new(content);

        let opts = ParseOptions {
            parse_wikilinks: true,
            parse_headings: false,
            parse_tags: false,
            ..ParseOptions::none()
        };
        let result = engine.parse(&opts);

        assert_eq!(result.wikilinks.len(), 1);
        assert!(result.headings.is_empty());
        assert!(result.tags.is_empty());
    }

    #[test]
    fn test_fast_path_empty() {
        let content = "Plain text without any OFM elements";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert!(result.wikilinks.is_empty());
        assert!(result.embeds.is_empty());
        assert!(result.markdown_links.is_empty());
        assert!(result.tags.is_empty());
        assert!(result.headings.is_empty());
        assert!(result.tasks.is_empty());
        assert!(result.callouts.is_empty());
    }

    #[test]
    fn test_excluded_ranges_optimization() {
        let mut excluded = ExcludedRanges::default();
        excluded.add(0..10);
        excluded.add(5..15); // Overlapping
        excluded.add(20..30);
        excluded.add(25..35); // Overlapping

        excluded.optimize();

        // Should merge to [0..15, 20..35]
        assert_eq!(excluded.ranges.len(), 2);
        assert_eq!(excluded.ranges[0], 0..15);
        assert_eq!(excluded.ranges[1], 20..35);
    }

    // ============================================================================
    // Link type classification tests
    // ============================================================================

    #[test]
    fn test_wikilink_block_ref() {
        let content = "See [[Note#^blockid]] for reference";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "Note#^blockid");
        assert_eq!(result.wikilinks[0].type_, LinkType::BlockRef);
    }

    #[test]
    fn test_wikilink_heading_ref() {
        let content = "See [[Note#Heading]] for details";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "Note#Heading");
        assert_eq!(result.wikilinks[0].type_, LinkType::HeadingRef);
    }

    #[test]
    fn test_wikilink_same_doc_anchor() {
        let content = "See [[#Heading]] in this document";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "#Heading");
        assert_eq!(result.wikilinks[0].type_, LinkType::Anchor);
    }

    #[test]
    fn test_wikilink_same_doc_block_ref() {
        let content = "See [[#^blockid]] in this document";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "#^blockid");
        assert_eq!(result.wikilinks[0].type_, LinkType::BlockRef);
    }

    #[test]
    fn test_markdown_link_anchor() {
        let content = "Jump to [section](#installation)";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.markdown_links.len(), 1);
        assert_eq!(result.markdown_links[0].target, "#installation");
        assert_eq!(result.markdown_links[0].type_, LinkType::Anchor);
    }

    #[test]
    fn test_markdown_link_heading_ref() {
        let content = "See [API](docs/api.md#methods) reference";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.markdown_links.len(), 1);
        assert_eq!(result.markdown_links[0].target, "docs/api.md#methods");
        assert_eq!(result.markdown_links[0].type_, LinkType::HeadingRef);
    }

    #[test]
    fn test_markdown_link_block_ref() {
        let content = "See [block](note.md#^abc123) reference";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.markdown_links.len(), 1);
        assert_eq!(result.markdown_links[0].target, "note.md#^abc123");
        assert_eq!(result.markdown_links[0].type_, LinkType::BlockRef);
    }

    #[test]
    fn test_markdown_link_external() {
        let content = "Visit [site](https://example.com)";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.markdown_links.len(), 1);
        assert_eq!(result.markdown_links[0].type_, LinkType::ExternalLink);
    }

    #[test]
    fn test_markdown_link_relative() {
        let content = "See [docs](./docs/api.md) for more";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.markdown_links.len(), 1);
        assert_eq!(result.markdown_links[0].type_, LinkType::MarkdownLink);
    }

    #[test]
    fn test_heading_anchor_generation() {
        // Note: pulldown-cmark separates inline code, so `code` becomes separate event
        // The heading text captured is "BIG heading" + "code" + " ~+-!@#"
        let content = "# BIG heading?! with Special @chars";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.headings.len(), 1);
        // Should be lowercased, special chars removed, spaces to hyphens
        assert_eq!(
            result.headings[0].anchor,
            Some("big-heading-with-special-chars".to_string())
        );
    }

    #[test]
    fn test_heading_anchor_consecutive_spaces() {
        let content = "# Multiple   Spaces   Here";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.headings.len(), 1);
        // Consecutive spaces should collapse to single hyphen
        assert_eq!(
            result.headings[0].anchor,
            Some("multiple-spaces-here".to_string())
        );
    }

    // =========================================================================
    // FRONTMATTER WIKILINK EXTRACTION TESTS
    // =========================================================================

    #[test]
    fn test_frontmatter_wikilink_single() {
        let content = "---\nArea: \"[[My Hub]]\"\n---\n\n# Content";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "My Hub");
    }

    #[test]
    fn test_frontmatter_wikilink_list() {
        let content =
            "---\nLinks:\n  - \"[[Doc A]]\"\n  - \"[[Doc B]]\"\n  - \"[[Doc C]]\"\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 3);
        assert_eq!(result.wikilinks[0].target, "Doc A");
        assert_eq!(result.wikilinks[1].target, "Doc B");
        assert_eq!(result.wikilinks[2].target, "Doc C");
    }

    #[test]
    fn test_frontmatter_wikilink_with_display_text() {
        let content = "---\nArea: \"[[Hub|My Display Text]]\"\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "Hub");
        assert_eq!(
            result.wikilinks[0].display_text,
            Some("My Display Text".to_string())
        );
    }

    #[test]
    fn test_frontmatter_wikilink_with_heading_ref() {
        let content = "---\nLinks:\n  - \"[[Note#Section]]\"\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "Note#Section");
        assert_eq!(result.wikilinks[0].type_, LinkType::HeadingRef);
    }

    #[test]
    fn test_frontmatter_embed() {
        let content = "---\nBanner: \"![[image.png]]\"\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.embeds.len(), 1);
        assert_eq!(result.embeds[0].target, "image.png");
        assert_eq!(result.embeds[0].type_, LinkType::Embed);
        // The embed should NOT also appear as a wikilink
        assert!(result.wikilinks.is_empty());
    }

    #[test]
    fn test_frontmatter_and_body_wikilinks_combined() {
        let content = "---\nArea: \"[[Hub]]\"\n---\n\nSee [[Body Link]] here";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 2);
        assert_eq!(result.wikilinks[0].target, "Hub");
        assert_eq!(result.wikilinks[1].target, "Body Link");
    }

    #[test]
    fn test_frontmatter_wikilinks_not_extracted_when_disabled() {
        let content = "---\nArea: \"[[Hub]]\"\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let opts = ParseOptions {
            parse_wikilinks: false,
            ..ParseOptions::none()
        };
        let result = engine.parse(&opts);

        assert!(result.wikilinks.is_empty());
    }

    #[test]
    fn test_frontmatter_markdown_links() {
        let content = "---\nsource: \"[Paper](papers/paper.md)\"\nrelated:\n    - \"[Spaced](<My Note.md>)\"\n    - \"[Site](https://example.com)\"\ncover: \"![Cover](cover.png)\"\n---\n\nBody [Later](later.md)";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        let links: Vec<_> = result
            .markdown_links
            .iter()
            .map(|link| {
                (
                    link.type_,
                    link.target.as_str(),
                    link.display_text.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            links,
            [
                (LinkType::MarkdownLink, "papers/paper.md", Some("Paper")),
                (LinkType::MarkdownLink, "My Note.md", Some("Spaced")),
                (LinkType::ExternalLink, "https://example.com", Some("Site")),
                (LinkType::MarkdownLink, "later.md", Some("Later")),
            ]
        );
        // Spans land on the link itself, so a rewrite can splice them.
        let span = |link: &Link| &content[link.position.offset..][..link.position.length];
        assert_eq!(span(&result.markdown_links[0]), "[Paper](papers/paper.md)");
        assert_eq!(span(&result.markdown_links[1]), "[Spaced](<My Note.md>)");
    }

    #[test]
    fn test_reference_links() {
        let content = "See [Full][paper], [paper][], [Paper] and [Spaced][s].\n\n> [quoted]\n\n[[Paper]] and ![[Paper]] are wikilinks.\n\n[PAPER]: papers/paper.md \"Title\"\n[s]:\n  <My Note.md>\n> [quoted]: Quoted%20Note.md\n[unused]: unused.md\n";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        let span = |link: &Link| &content[link.position.offset..][..link.position.length];
        let links: Vec<_> = result
            .markdown_links
            .iter()
            .map(|link| (span(link), link.target.as_str()))
            .collect();
        assert_eq!(
            links,
            [
                ("[Full][paper]", "papers/paper.md"),
                ("[paper][]", "papers/paper.md"),
                ("[Paper]", "papers/paper.md"),
                ("[Spaced][s]", "My Note.md"),
                ("[quoted]", "Quoted Note.md"),
            ]
        );
        // `[[Paper]]` stays one wikilink although `[paper]` is defined.
        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.embeds.len(), 1);

        // Each definition with the destination as written, ready to splice.
        let definitions = reference_definitions(content);
        let found: Vec<_> = definitions
            .iter()
            .map(|d| {
                (
                    d.label.as_str(),
                    d.target.as_str(),
                    &content[d.destination.clone()],
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("PAPER", "papers/paper.md", "papers/paper.md"),
                ("s", "My Note.md", "<My Note.md>"),
                ("quoted", "Quoted Note.md", "Quoted%20Note.md"),
                ("unused", "unused.md", "unused.md"),
            ]
        );
    }

    #[test]
    fn test_reference_definitions_skip_code_and_duplicates() {
        let content = "```\n[a]: code.md\n```\n\n[b]: first.md\n[B]: second.md\n";
        let targets: Vec<_> = reference_definitions(content)
            .into_iter()
            .map(|d| d.target)
            .collect();
        assert_eq!(targets, ["first.md"]);
    }

    #[test]
    fn test_frontmatter_markdown_links_not_extracted_when_disabled() {
        let content = "---\nsource: \"[Paper](paper.md)\"\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let opts = ParseOptions {
            parse_markdown_links: false,
            ..ParseOptions::all()
        };
        let result = engine.parse(&opts);

        assert!(result.markdown_links.is_empty());
    }

    #[test]
    fn test_frontmatter_wikilink_unicode() {
        let content = "---\nArea: \"[[My Project Hub]]\"\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "My Project Hub");
    }

    #[test]
    fn test_frontmatter_no_wikilinks() {
        let content = "---\ntitle: Just a string\ntags:\n  - rust\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert!(result.wikilinks.is_empty());
    }

    #[test]
    fn test_frontmatter_multiple_fields_with_wikilinks() {
        let content = "---\nArea: \"[[Hub]]\"\nLayer: \"[[Security Layer]]\"\nLinks:\n  - \"[[Doc A]]\"\n---\n\nBody";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 3);
        let targets: Vec<&str> = result.wikilinks.iter().map(|l| l.target.as_str()).collect();
        assert!(targets.contains(&"Hub"));
        assert!(targets.contains(&"Security Layer"));
        assert!(targets.contains(&"Doc A"));
    }

    #[test]
    fn test_no_frontmatter_no_crash() {
        let content = "No frontmatter here\n\n[[Link]]";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.wikilinks[0].target, "Link");
    }

    // =========================================================================
    // Tag regex and TaskStatus integration tests
    // =========================================================================

    /// A tag can start with a digit, but it needs one character that is
    /// not a digit: `#2024` is a number, not a tag.
    #[test]
    fn test_digit_first_tag() {
        let content = "#2024 is a year and #2024-plan is a tag";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        let names: Vec<&str> = result.tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["2024-plan"]);
    }

    #[test]
    fn test_numeric_tag_with_subtag() {
        let content = "#2024/q1";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        let names: Vec<&str> = result.tags.iter().map(|t| t.name.as_str()).collect();
        assert!(
            names.contains(&"2024/q1"),
            "expected tag '2024/q1' in {:?}",
            names
        );
    }

    #[test]
    fn test_tag_in_url_not_matched() {
        // The # in a URL fragment is preceded by a non-whitespace word character,
        // so the look-behind `(?:^|[\s\[(])` should prevent a match.
        let content = "See https://example.com#section for details";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        let names: Vec<&str> = result.tags.iter().map(|t| t.name.as_str()).collect();
        assert!(
            !names.contains(&"section"),
            "tag 'section' should NOT be extracted from a URL fragment, got {:?}",
            names
        );
    }

    #[test]
    fn test_tag_in_markdown_anchor_link_not_matched() {
        let content = "Jump to [section](#installation) and keep #real-tag";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.markdown_links.len(), 1);
        let names: Vec<&str> = result.tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["real-tag"]);
    }

    #[test]
    fn test_tag_only_parse_excludes_markdown_anchor_link() {
        let content = "Jump to [section](#installation) and keep #real-tag";
        let engine = ParseEngine::new(content);
        let opts = ParseOptions {
            parse_tags: true,
            ..ParseOptions::none()
        };
        let result = engine.parse(&opts);

        let names: Vec<&str> = result.tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["real-tag"]);
    }

    #[test]
    fn test_tag_in_same_doc_wikilink_not_matched() {
        let content = "See [[#Heading]] and ![[#Preview]] but keep #real";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.wikilinks.len(), 1);
        assert_eq!(result.embeds.len(), 1);
        let names: Vec<&str> = result.tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["real"]);
    }

    #[test]
    fn test_tag_only_parse_excludes_same_doc_wikilink() {
        let content = "See [[#Heading]] and ![[#Preview]] but keep #real";
        let engine = ParseEngine::new(content);
        let opts = ParseOptions {
            parse_tags: true,
            ..ParseOptions::none()
        };
        let result = engine.parse(&opts);

        let names: Vec<&str> = result.tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["real"]);
    }

    #[test]
    fn test_parenthesized_tag_still_matches() {
        let content = "This remains valid (#context)";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        let names: Vec<&str> = result.tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["context"]);
    }

    #[test]
    fn test_task_status_in_progress() {
        let content = "- [/] In progress task";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].content, "In progress task");
        assert!(!result.tasks[0].is_completed);
        assert_eq!(result.tasks[0].position.line, 1);
        assert_eq!(result.tasks[0].position.column, 1);
    }

    #[test]
    fn test_task_status_cancelled() {
        let content = "- [-] Cancelled task";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].content, "Cancelled task");
        assert!(!result.tasks[0].is_completed);
        assert_eq!(result.tasks[0].position.line, 1);
        assert_eq!(result.tasks[0].position.column, 1);
    }

    #[test]
    fn test_task_status_keeps_the_checkbox_character() {
        let content = "- [ ] todo\n- [x] done\n- [X] also done\n- [/] doing\n- [-] dropped";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        let statuses: Vec<(char, &str)> = result
            .tasks
            .iter()
            .map(|task| (task.status, task.content.as_str()))
            .collect();
        assert_eq!(
            statuses,
            [
                (' ', "todo"),
                ('x', "done"),
                ('X', "also done"),
                ('/', "doing"),
                ('-', "dropped"),
            ]
        );
    }

    #[test]
    fn test_extended_tasks_exclude_code_blocks() {
        let content = "```md\n- [/] Not a task\n```\n\n- [-] Real task";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].content, "Real task");
        assert_eq!(result.tasks[0].position.line, 5);
    }

    #[test]
    fn test_task_priority_parsing() {
        use turbovault_core::TaskPriority;

        let content = "\
# Some header

Some text here.
- [ ] A lowest priority task ⏬
- [ ] A low priority task 🔽
- [ ] A task with double priority ⏬ 🔺
- [ ] A normal priority task
- [ ] A medium priority task 🔼
- [ ] A high priority task ⏫
- [ ] A highest priority task 🔺
";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.tasks.len(), 7,);

        assert_eq!(
            result.tasks[0].priority,
            TaskPriority::Lowest,
            "Should parse ⏬ as lowest priority marker"
        );
        assert_eq!(result.tasks[0].content, "A lowest priority task");

        assert_eq!(
            result.tasks[1].priority,
            TaskPriority::Low,
            "Should parse 🔽 as low priority marker"
        );
        assert_eq!(result.tasks[1].content, "A low priority task");

        assert_eq!(
            result.tasks[2].priority,
            TaskPriority::Normal,
            "Should parse double marker as normal priority"
        );
        assert_eq!(result.tasks[2].content, "A task with double priority ⏬ 🔺");

        assert_eq!(
            result.tasks[3].priority,
            TaskPriority::Normal,
            "Should parse no marker as normal priority"
        );

        assert_eq!(
            result.tasks[4].priority,
            TaskPriority::Medium,
            "Should parse 🔼 marker as medium priority"
        );

        assert_eq!(
            result.tasks[5].priority,
            TaskPriority::High,
            "Should parse ⏫ marker as high priority"
        );

        assert_eq!(
            result.tasks[6].priority,
            TaskPriority::Highest,
            "Should parse 🔺 marker as highest priority"
        );
    }

    #[test]
    fn test_task_metadata_parsing() {
        let content = "- [ ] Review PR [due:: 2026-05-01], [project:: [[Team Work]]], [id:: pr-123], [dependsOn:: abc123,def456] 🔁 every weekday #review ^pr-123";
        let engine = ParseEngine::new(content);
        let result = engine.parse(&ParseOptions::all());

        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].content, "Review PR");
        assert_eq!(
            result.tasks[0]
                .due_date
                .map(|date| date.to_string())
                .as_deref(),
            Some("2026-05-01")
        );
        assert_eq!(result.tasks[0].recurrence.as_deref(), Some("every weekday"));
        assert_eq!(result.tasks[0].id.as_deref(), Some("pr-123"));
        assert_eq!(
            result.tasks[0].depends_on,
            vec!["abc123".to_string(), "def456".to_string()]
        );
        assert_eq!(result.tasks[0].tags, vec!["review".to_string()]);
        assert_eq!(result.tasks[0].block_ref.as_deref(), Some("pr-123"));
        assert_eq!(
            result.tasks[0].metadata.get("project").map(String::as_str),
            Some("[[Team Work]]")
        );
    }
}
