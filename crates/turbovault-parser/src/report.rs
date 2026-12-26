//! Source-oriented views shared by diagnostics, editors and automatic edits.
use crate::parsers::link_utils::link_destination_end;
use crate::{LineIndex, ParseOptions, ParsedContent, frontmatter_block, reference_destinations};
use std::{collections::HashMap, ops::Range};
use turbovault_core::{Block, Link, LinkType, SourcePosition};

/// The editable bytes of one occurrence. A reference use points at the
/// definition that supplied its URL. Two uses can share a path span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    /// Path only, excluding delimiters, display text, titles and fragments.
    pub path: Range<usize>,
    /// A wiki link or wiki embed.
    pub wiki: bool,
    /// Whether the Markdown spelling uses angle brackets.
    pub angled: bool,
    /// The path lives in a reference definition.
    pub reference: bool,
}

/// Resolve parser positions into editable path spans, looking up Markdown
/// definitions at most once per document.
pub struct DestinationMap<'a> {
    source: &'a str,
    refs: Option<HashMap<usize, Range<usize>>>,
}

impl<'a> DestinationMap<'a> {
    /// Bind to the exact original source, including any frontmatter.
    pub fn new(source: &'a str) -> Self {
        Self { source, refs: None }
    }

    /// Locate a link from this source. Returns None for non-file links
    /// and unrecognized spellings. Verify the source revision before editing.
    pub fn locate(&mut self, link: &Link) -> Option<Destination> {
        if matches!(link.type_, LinkType::ExternalLink | LinkType::Anchor)
            || link.target.starts_with('#')
        {
            return None;
        }
        let start = link.position.offset;
        let span = self
            .source
            .get(start..start.checked_add(link.position.length)?)?;
        let bare = span.strip_prefix('!').unwrap_or(span);
        if let Some(inner) = bare.strip_prefix("[[").and_then(|s| s.strip_suffix("]]")) {
            let at = start + span.len() - bare.len() + 2;
            return Some(Destination {
                path: at..at + path_end(inner),
                wiki: true,
                angled: false,
                reference: false,
            });
        }
        if span.starts_with('<')
            && let Some(img) = crate::html_img::parse_img_tag(span, 0)
        {
            let raw = self
                .source
                .get(start + img.src_range.start..start + img.src_range.end)?;
            let end = start + img.src_range.start + raw.find('#').unwrap_or(raw.len());
            return Some(Destination {
                path: start + img.src_range.start..end,
                wiki: false,
                angled: false,
                reference: false,
            });
        }
        let (dest, reference) = if let Some((a, b)) = markdown_destination(span) {
            (start + a..start + b, false)
        } else {
            (
                self.refs
                    .get_or_insert_with(|| reference_destinations(self.source))
                    .get(&start)?
                    .clone(),
                true,
            )
        };
        let raw = self.source.get(dest.clone())?;
        let inner = raw.strip_prefix('<').and_then(|s| s.strip_suffix('>'));
        let angled = inner.is_some();
        let at = dest.start + usize::from(angled);
        let raw = inner.unwrap_or(raw);
        let end = at + raw.find('#').unwrap_or(raw.len());
        Some(Destination {
            path: at..end,
            wiki: false,
            angled,
            reference,
        })
    }
}

/// Byte range of the destination in a Markdown link span, angle brackets
/// included: the `x.md` of `[text](x.md "title")`, or of the embed
/// `![alt](x.md)`. `None` for a span with no inline destination, such as a
/// reference link `[text][ref]`.
fn markdown_destination(span: &str) -> Option<(usize, usize)> {
    // An embed is a link with a `!` in front.
    let embed = usize::from(span.starts_with('!'));
    let bytes = span.as_bytes();
    if bytes.get(embed) != Some(&b'[') {
        return None;
    }
    // The link text's closing bracket, past any nested or escaped ones.
    let mut depth = 0usize;
    let mut i = embed;
    let text_end = loop {
        match bytes.get(i)? {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    break i;
                }
            }
            _ => {}
        }
        i += 1;
    };
    if bytes.get(text_end + 1) != Some(&b'(') {
        return None;
    }

    let mut start = text_end + 2;
    while matches!(bytes.get(start), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        start += 1;
    }
    Some((start, link_destination_end(span, start)?))
}

/// Where the path ends inside a link's brackets: at a heading or block anchor
/// (`#`), or at the display text (`|`, escaped `\|` inside a table).
fn path_end(inner: &str) -> usize {
    let end = inner.find(['#', '|']).unwrap_or(inner.len());
    if inner[..end].ends_with('\\') {
        end - 1
    } else {
        end
    }
}

/// A heading and the section it introduces, including child sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Index into the heading array.
    pub heading: usize,
    /// Parent section, if any.
    pub parent: Option<usize>,
    /// Whole source interval through the final child.
    pub range: Range<usize>,
}

/// A source-local problem. No user text is included in the code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Stable machine-readable identifier.
    pub code: &'static str,
    /// Position in the full document.
    pub position: SourcePosition,
}

/// Parsed display directives. The link retains the original target and label.
#[derive(Debug)]
pub struct EmbedView<'a> {
    /// Source occurrence.
    pub link: &'a Link,
    /// Width in pixels, when supplied.
    pub width: Option<u32>,
    /// Height in pixels, when supplied.
    pub height: Option<u32>,
    /// Positive PDF page number.
    pub page: Option<u32>,
}

/// A TeX math expression (`$...$` or `$$...$$`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MathExpression {
    /// Raw expression text without enclosing delimiters.
    pub value: String,
    /// True for display math (`$$...$$`).
    pub display: bool,
    /// Position in the full document.
    pub position: SourcePosition,
}

/// A highlighted span (`==text==`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Highlight {
    /// Text inside the `==` markers.
    pub value: String,
    /// Position in the full document.
    pub position: SourcePosition,
}

/// A footnote definition (`[^label]: ...`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Footnote {
    /// Footnote label without `[^` and `]`.
    pub label: String,
    /// Position in the full document.
    pub position: SourcePosition,
}

/// A footnote reference (`[^label]`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FootnoteRef {
    /// Footnote label without `[^` and `]`.
    pub label: String,
    /// Position in the full document.
    pub position: SourcePosition,
}

/// A Pandoc citation group (`[@key]`, `[@a; @b]`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PandocCitation {
    /// Citation keys without leading `@`.
    pub keys: Vec<String>,
    /// Raw citation text as written.
    pub raw: String,
    /// Position in the full document.
    pub position: SourcePosition,
}

/// An opt-in report bound to immutable source bytes. Legacy projections
/// continue to avoid the hashing and indexing cost of this view.
pub struct ParseReport<'a> {
    source: &'a str,
    index: LineIndex,
    block_ids: HashMap<String, Vec<usize>>,
    /// Digest of the exact input.
    pub revision: String,
    /// Start of body after the closing fence and its newline.
    pub body_start: usize,
    /// Dataview-style inline properties, including duplicate names.
    pub fields: Vec<InlineField>,
    /// The standard metadata view.
    pub parsed: ParsedContent,
    /// In source order, preserving repeated IDs.
    pub blocks: Vec<Block>,
    /// In heading order with parent indices.
    pub sections: Vec<Section>,
    /// Paired comment ranges in the original source.
    pub comments: Vec<Range<usize>>,
    /// TeX math expressions in source order.
    pub math: Vec<MathExpression>,
    /// Highlighted spans (`==...==`) in source order.
    pub highlights: Vec<Highlight>,
    /// Footnote definitions (`[^label]: ...`) in source order.
    pub footnotes: Vec<Footnote>,
    /// Footnote references (`[^label]`) in source order.
    pub footnote_refs: Vec<FootnoteRef>,
    /// Pandoc citation groups (`[@key]`) in source order (when enabled by dialect).
    pub citations: Vec<PandocCitation>,
    /// Invalid properties, duplicate identifiers, footnote/comment issues.
    pub diagnostics: Vec<Diagnostic>,
}

impl<'a> ParseReport<'a> {
    /// Version of the report contract, independent of the source revision.
    pub const VERSION: u32 = 2;

    /// Parse and materialize editor indexes using the default Obsidian dialect.
    ///
    /// ```
    /// use turbovault_parser::{ParseReport, DestinationMap};
    /// let source = "# Plan\nSee [[Roadmap|next]] ^step\n";
    /// let report = ParseReport::parse(source);
    /// let link = report.links()[0];
    /// let dest = DestinationMap::new(source).locate(link).unwrap();
    /// assert_eq!(&source[dest.path], "Roadmap");
    /// assert_eq!(report.blocks_named("step").count(), 1);
    /// assert_eq!(report.utf16_position(link.position.offset), Some((1, 4)));
    /// ```
    pub fn parse(source: &'a str) -> Self {
        Self::parse_with_dialect(source, crate::MarkdownDialect::Obsidian)
    }

    /// Parse and materialize editor indexes for a specific [`crate::MarkdownDialect`].
    pub fn parse_with_dialect(source: &'a str, dialect: crate::MarkdownDialect) -> Self {
        let mut engine = crate::engine::ParseEngine::with_dialect(source, dialect);
        engine.collect_fields = true;
        engine.collect_extras = true;
        let result = engine.parse(&ParseOptions::all());
        let index = engine.index;
        let features = dialect.features();
        let mut diagnostics = Vec::new();
        let mut body_start = result.body_start;
        if (features.frontmatter_yaml || features.frontmatter_toml || features.frontmatter_json)
            && let Some(block) = frontmatter_block(source)
        {
            body_start = block.body_start;
            if result.property_error {
                diagnostics.push(Diagnostic {
                    code: "invalid_properties",
                    position: SourcePosition::from_offset_indexed(
                        &index,
                        block.content.start,
                        block.content.len(),
                    ),
                });
            }
        }
        if let Some(position) = result.omitted_label {
            diagnostics.push(Diagnostic {
                code: "image_label_budget",
                position,
            });
        }
        if let Some(position) = result.unclosed_comment {
            diagnostics.push(Diagnostic {
                code: "unclosed_comment",
                position,
            });
        }
        if features.footnotes {
            let defined: std::collections::HashSet<&str> =
                result.footnotes.iter().map(|f| f.label.as_str()).collect();
            let referenced: std::collections::HashSet<&str> = result
                .footnote_refs
                .iter()
                .map(|r| r.label.as_str())
                .collect();
            for r in &result.footnote_refs {
                if !defined.contains(r.label.as_str()) {
                    diagnostics.push(Diagnostic {
                        code: "unresolved_footnote_ref",
                        position: r.position,
                    });
                }
            }
            for f in &result.footnotes {
                if !referenced.contains(f.label.as_str()) {
                    diagnostics.push(Diagnostic {
                        code: "unused_footnote_def",
                        position: f.position,
                    });
                }
            }
        }
        let comments = if features.comments {
            crate::comment_ranges(&source[body_start..])
                .into_iter()
                .map(|r| body_start + r.start..body_start + r.end)
                .collect()
        } else {
            Vec::new()
        };
        let mut sections = Vec::<Section>::new();
        let mut stack = Vec::<usize>::new();
        for (i, h) in result.headings.iter().enumerate() {
            while stack
                .last()
                .is_some_and(|&j| result.headings[j].level >= h.level)
            {
                if let Some(j) = stack.pop() {
                    sections[j].range.end = h.position.offset;
                }
            }
            sections.push(Section {
                heading: i,
                parent: stack.last().copied(),
                range: h.position.offset..source.len(),
            });
            stack.push(i);
        }
        let mut block_ids = HashMap::<String, Vec<usize>>::new();
        for (i, block) in result.blocks.iter().enumerate() {
            if let Some(id) = &block.block_id {
                let occurrences = block_ids.entry(id.clone()).or_default();
                if !occurrences.is_empty() {
                    diagnostics.push(Diagnostic {
                        code: "duplicate_block_id",
                        position: block.position,
                    });
                }
                occurrences.push(i);
            }
        }
        let blocks = result.blocks;
        let parsed = ParsedContent {
            frontmatter: result.frontmatter,
            headings: result.headings,
            wikilinks: result.wikilinks,
            embeds: result.embeds,
            markdown_links: result.markdown_links,
            tags: result.tags,
            tasks: result.tasks,
            callouts: result.callouts,
        };
        Self {
            source,
            revision: turbovault_core::compute_hash(source),
            fields: result.fields,
            body_start,
            parsed,
            blocks,
            block_ids,
            sections,
            comments,
            math: result.math,
            highlights: result.highlights,
            footnotes: result.footnotes,
            footnote_refs: result.footnote_refs,
            citations: result.citations,
            diagnostics,
            index,
        }
    }

    /// Every occurrence of an ID without its leading caret, in source order.
    /// Resolve only unique matches when following a reference.
    pub fn blocks_named(&self, id: &str) -> impl Iterator<Item = &Block> {
        self.block_ids
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|&i| self.blocks.get(i))
    }

    /// Innermost section containing a byte offset.
    pub fn section_at(&self, byte: usize) -> Option<&Section> {
        let i = self
            .sections
            .partition_point(|s| s.range.start <= byte)
            .checked_sub(1)?;
        self.sections.get(i).filter(|s| s.range.contains(&byte))
    }

    /// Get the unchanged source of a section.
    pub fn section_text(&self, i: usize) -> Option<&'a str> {
        self.source.get(self.sections.get(i)?.range.clone())
    }

    /// Editor coordinates, both zero-based. Reject offsets inside UTF-8 code points.
    pub fn utf16_position(&self, byte: usize) -> Option<(usize, usize)> {
        if !self.source.is_char_boundary(byte) {
            return None;
        }
        let (line, _) = self.index.line_col(byte);
        let chars = self
            .source
            .get(self.index.line_start(line)?..byte)?
            .encode_utf16()
            .count();
        Some((line - 1, chars))
    }

    /// Resolve a zero-based editor position. Reject surrogate interiors
    /// and positions past the line's content.
    pub fn byte_offset(&self, line: usize, column: usize) -> Option<usize> {
        let start = self.index.line_start(line.checked_add(1)?)?;
        editor_offset(self.source, start, column)
    }

    /// All occurrences, including embeds, in source order.
    pub fn links(&self) -> Vec<&Link> {
        let mut links: Vec<_> = self.parsed.all_links().collect();
        links.sort_unstable_by_key(|l| l.position.offset);
        links
    }

    /// Interpret image dimensions and PDF page directives without discarding
    /// unknown properties or labels.
    pub fn embeds(&self) -> impl Iterator<Item = EmbedView<'_>> {
        fn positive(text: &str) -> Option<u32> {
            text.parse().ok().filter(|&x| x > 0)
        }
        self.parsed.embeds.iter().map(|link| {
            let (file, fragment) = link.target.split_once('#').unwrap_or((&link.target, ""));
            let ext = file
                .rsplit('.')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let page = if ext == "pdf" {
                fragment
                    .split('&')
                    .find_map(|p| positive(p.strip_prefix("page=")?))
            } else {
                None
            };
            let mut view = EmbedView {
                link,
                width: None,
                height: None,
                page,
            };
            if matches!(
                ext.as_str(),
                "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "avif"
            ) && let Some(label) = link.display_text.as_deref()
            {
                match label.rsplit('|').next().unwrap_or_default().split_once('x') {
                    Some((w, h)) if positive(w).is_some() && positive(h).is_some() => {
                        view.width = positive(w);
                        view.height = positive(h);
                    }
                    None => view.width = positive(label),
                    _ => {}
                }
            }
            view
        })
    }
}

/// A single-line Dataview field. Text is preserved without type coercion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineField {
    /// Property name as written, without surrounding whitespace.
    pub name: String,
    /// Reader-visible value with formatting retained.
    pub value: String,
    /// Full source span, including brackets when present.
    pub range: Range<usize>,
    /// True for the parenthesized form.
    pub hidden_key: bool,
}

pub(crate) fn inline_fields(
    body: &str,
    base: usize,
    excluded: impl Fn(usize) -> bool,
) -> Vec<InlineField> {
    let mut fields = Vec::new();
    let mut line_start = base;
    for raw in body.split_inclusive('\n') {
        let start = line_start;
        line_start += raw.len();
        if !raw.contains("::") {
            continue;
        }
        let line = raw.trim_end_matches(['\r', '\n']);
        let mut add = |a: usize, b: usize, open: Option<char>| {
            let margin = usize::from(open.is_some());
            let inner = &line[a + margin..b - margin];
            let Some((key, value)) = inner.split_once("::") else {
                return false;
            };
            let name = key.trim();
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' ' | '/' | '.'))
                || excluded(start + a)
                || excluded(start + a + margin + key.len())
                || crate::visibility::escaped(line, a)
            {
                return false;
            }
            fields.push(InlineField {
                name: name.into(),
                value: value.trim().into(),
                range: start + a..start + b,
                hidden_key: open == Some('('),
            });
            true
        };
        let a = line.len() - line.trim_start().len();
        if add(a, line.len(), None) {
            continue;
        }
        let mut stack = Vec::new();
        for (i, c) in line.char_indices() {
            if !matches!(c, '[' | '(' | ']' | ')')
                || excluded(start + i)
                || crate::visibility::escaped(line, i)
            {
                continue;
            }
            if matches!(c, '[' | '(') {
                stack.push((i, c));
            } else if let Some((a, open)) = stack.pop()
                && stack.is_empty()
                && matches!((open, c), ('[', ']') | ('(', ')'))
            {
                add(a, i + 1, Some(open));
            }
        }
    }
    fields
}

fn editor_offset(source: &str, start: usize, column: usize) -> Option<usize> {
    let mut units = 0;
    for (offset, c) in source[start..].char_indices() {
        if units == column {
            return Some(start + offset);
        }
        if matches!(c, '\n' | '\r') {
            return None;
        }
        units += c.len_utf16();
        if units > column {
            return None;
        }
    }
    (units == column).then_some(source.len())
}

/// Mutable editor text with incremental line indexing. Repeated keystrokes
/// require no Markdown parse until the caller requests a report.
pub struct EditorDocument {
    source: String,
    starts: Vec<usize>,
    version: u64,
}

fn new_lines(s: &str) -> impl Iterator<Item = usize> + '_ {
    s.bytes().enumerate().filter_map(|(i, b)| {
        (b == b'\n' || (b == b'\r' && s.as_bytes().get(i + 1) != Some(&b'\n'))).then_some(i + 1)
    })
}

impl EditorDocument {
    /// Start a buffer at version zero.
    pub fn new(source: String) -> Self {
        let starts = std::iter::once(0).chain(new_lines(&source)).collect();
        Self {
            source,
            starts,
            version: 0,
        }
    }
    /// Current contents, including original newline spellings.
    pub fn source(&self) -> &str {
        &self.source
    }
    /// Monotonic edit version for this buffer.
    pub fn version(&self) -> u64 {
        self.version
    }
    /// Resolve zero-based line and UTF-16 column.
    pub fn byte_offset(&self, line: usize, column: usize) -> Option<usize> {
        editor_offset(&self.source, *self.starts.get(line)?, column)
    }
    /// Replace a half-open range of editor positions. Stale versions,
    /// reversed ranges and invalid coordinates leave the buffer unchanged.
    pub fn replace(
        &mut self,
        version: u64,
        span: Range<(usize, usize)>,
        text: &str,
    ) -> Option<u64> {
        if version != self.version || span.start > span.end {
            return None;
        }
        let next = version.checked_add(1)?;
        let a = self.byte_offset(span.start.0, span.start.1)?;
        let b = self.byte_offset(span.end.0, span.end.1)?;
        // Include one previous line to handle CR + inserted LF. Include
        // the end line's terminator so a new CRLF is counted only once.
        let first = span.start.0.saturating_sub(1);
        let after = (span.end.0 + 1).min(self.starts.len());
        let lo = self.starts[first];
        let stop = self.starts.get(after).copied().unwrap_or(self.source.len());
        self.source.replace_range(a..b, text);
        let hi = stop - (b - a) + text.len();
        let suffix = (after + 1).min(self.starts.len());
        for offset in &mut self.starts[suffix..] {
            *offset = *offset - (b - a) + text.len();
        }
        self.starts.splice(
            first + 1..suffix,
            new_lines(&self.source[lo..hi]).map(|i| lo + i),
        );
        self.version = next;
        Some(next)
    }
    /// Parse the snapshot on demand. Full syntax evaluation handles distant
    /// effects of fences, comments, reference definitions and properties.
    pub fn report(&self) -> ParseReport<'_> {
        ParseReport::parse(&self.source)
    }
}
