//! Block-level content parsing for markdown documents.
//!
//! This module provides full block-level parsing using pulldown-cmark,
//! producing a structured representation of markdown content including:
//! - Paragraphs, headings, code blocks
//! - Lists (ordered, unordered, task lists)
//! - Tables, blockquotes, images
//! - HTML details blocks
//!
//! The parser handles inline formatting within blocks, producing
//! `InlineElement` vectors for text content.

use pulldown_cmark::{
    Alignment as CmarkAlignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd,
};
use regex::Regex;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;
use turbovault_core::{ContentBlock, DefinitionListItem, InlineElement, ListItem, TableAlignment};

use crate::dialect::MarkdownDialect;
use crate::parsers::link_utils::split_wikilink;

// ============================================================================
// Wikilink preprocessing (converts [[x]] to [x](wikilink:x) for pulldown-cmark)
// ============================================================================

/// Regex for wikilinks: `[[target]]` or `[[target|alias]]`, on one line and
/// with no bracket inside, as the engine reads them.
static WIKILINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[([^\[\]\n]+)\]\]").unwrap());

/// Preprocess wikilinks to standard markdown links with wikilink: prefix.
/// This allows pulldown-cmark to parse them as regular links.
///
/// The target and alias are split the way the engine splits them, so the
/// escaped pipe a table needs, `[[Note\|Alias]]`, is read as the pipe it
/// is. The destination is written so that any target survives: a note
/// called `Meeting (2024)` used to come back cut at its first `)`.
fn preprocess_wikilinks(markdown: &str, options: Options) -> String {
    replace_outside_code(markdown, &WIKILINK_RE, options, |whole, caps| {
        // Leave `![[embed]]` intact for the engine/embed handler and skip
        // reference-definition-like `[[label]]:` lines (CommonMark #590).
        if whole.start() > 0 && markdown.as_bytes()[whole.start() - 1] == b'!' {
            return caps[0].to_string();
        }
        if markdown[whole.end()..].starts_with(':')
            && markdown[..whole.start()]
                .rsplit('\n')
                .next()
                .is_some_and(|prefix| prefix.trim().is_empty())
        {
            return caps[0].to_string();
        }
        let (target, alias) = split_wikilink(&caps[1]);
        let target = target.trim();
        if target.is_empty() {
            return caps[0].to_string();
        }
        let display_text = alias
            .as_deref()
            .map(str::trim)
            .filter(|alias| !alias.is_empty())
            .unwrap_or(target);
        format!(
            "[{display_text}]({})",
            link_destination(&format!("wikilink:{target}"))
        )
    })
}

/// A link destination as Markdown writes it: as it is when a bare
/// destination can hold it, otherwise in angle brackets, which can hold
/// spaces and unbalanced parentheses.
fn link_destination(destination: &str) -> String {
    let mut open_parentheses = 0usize;
    let bare = !destination.is_empty()
        && destination.chars().all(|c| match c {
            '(' => {
                open_parentheses += 1;
                true
            }
            ')' => {
                let balanced = open_parentheses > 0;
                open_parentheses = open_parentheses.saturating_sub(1);
                balanced
            }
            '<' | '>' => false,
            c => !c.is_whitespace(),
        })
        && open_parentheses == 0;
    if bare {
        return destination.to_string();
    }

    let mut bracketed = String::with_capacity(destination.len() + 2);
    bracketed.push('<');
    for c in destination.chars() {
        if matches!(c, '<' | '>' | '\\') {
            bracketed.push('\\');
        }
        bracketed.push(c);
    }
    bracketed.push('>');
    bracketed
}

/// The CommonMark extensions blocks are parsed with.
fn block_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
}

/// Replace each match of `re` in `markdown` with `replace(whole, captures)`, except
/// inside code, fenced, indented or inline, whose text is literal: a
/// `[[Note]]` there is text, not a link to rewrite.
fn replace_outside_code(
    markdown: &str,
    re: &Regex,
    options: Options,
    replace: impl Fn(regex::Match, &regex::Captures) -> String,
) -> String {
    if !re.is_match(markdown) {
        return markdown.to_string();
    }
    let code = code_ranges_with_options(markdown, options);

    let mut out = String::with_capacity(markdown.len());
    let mut copied = 0;
    for caps in re.captures_iter(markdown) {
        let Some(whole) = caps.get(0) else {
            continue;
        };
        if in_code(&code, whole.start()) || crate::visibility::escaped(markdown, whole.start()) {
            continue;
        }
        out.push_str(&markdown[copied..whole.start()]);
        out.push_str(&replace(whole, &caps));
        copied = whole.end();
    }
    out.push_str(&markdown[copied..]);
    out
}

/// The byte ranges of `markdown` that are code: fenced and indented blocks
/// and inline code. In document order and disjoint, so a binary search
/// finds the one that could hold an offset.
fn code_ranges(markdown: &str) -> Vec<Range<usize>> {
    code_ranges_with_options(markdown, block_options())
}

fn code_ranges_with_options(markdown: &str, options: Options) -> Vec<Range<usize>> {
    Parser::new_ext(markdown, options)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::CodeBlock(_)) | Event::Code(_) => Some(range),
            _ => None,
        })
        .collect()
}

/// Whether `offset` lies in one of the ranges [`code_ranges`] returned.
fn in_code(code: &[Range<usize>], offset: usize) -> bool {
    let after = code.partition_point(|range| range.start <= offset);
    after > 0 && offset < code[after - 1].end
}

/// Regex for links with spaces in URL (not valid CommonMark but common in
/// wikis). The URL may hold parentheses that pair up, as CommonMark allows
/// in any destination, so `[x](My File (1).md)` is taken whole.
static LINK_WITH_SPACES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\[([^\]]+)\]\(",
        r"((?:[^()<>\s]|\([^()<>]*\))*\s(?:[^()<>]|\([^()<>]*\))*)",
        r"\)",
    ))
    .unwrap()
});

/// Render an image back to its markdown spelling.
///
/// Used when rebuilding a blockquote's raw text, which is re-parsed rather than
/// carried through as structure, so anything not written here is lost.
///
/// A destination containing a space is wrapped in angle brackets, since bare
/// `![a](my file.png)` is not a link at all to a strict parser and would come
/// back as literal text. A title is re-quoted beside it.
fn format_image(alt: &str, src: &str, title: Option<&str>) -> String {
    let dest = if src.contains(char::is_whitespace) {
        format!("<{src}>")
    } else {
        src.to_string()
    };
    match title {
        // A title containing a double quote would terminate the title early,
        // so fall back to the destination alone rather than emit a broken one.
        Some(title) if !title.contains('"') => format!("![{alt}]({dest} \"{title}\")"),
        _ => format!("![{alt}]({dest})"),
    }
}

/// Split a link target into its destination and an optional CommonMark title.
///
/// A title is a quoted run at the end, separated from the destination by
/// whitespace: `x.png "Title"` is a destination plus a title, not a
/// destination containing a space. The returned title keeps its quotes, so a
/// caller can re-emit it verbatim.
///
/// Only `"` and `'` are recognised. CommonMark also allows a `(…)` title,
/// which [`LINK_WITH_SPACES_RE`] reads as part of the destination.
fn split_link_title(target: &str) -> (&str, Option<&str>) {
    let trimmed = target.trim_end();
    let quote = match trimmed.chars().last() {
        Some(c @ ('"' | '\'')) => c,
        _ => return (target, None),
    };
    let body = &trimmed[..trimmed.len() - quote.len_utf8()];
    let Some(open) = body.rfind(quote) else {
        return (target, None);
    };
    // Without the separating whitespace this is one destination that happens
    // to contain quotes, not a destination and a title.
    if !body[..open].ends_with(char::is_whitespace) {
        return (target, None);
    }
    let url = body[..open].trim_end();
    if url.is_empty() {
        return (target, None);
    }
    (url, Some(&trimmed[open..]))
}

/// Preprocess links with spaces to angle bracket syntax.
///
/// The title is split off first. Wrapping `x.png "Title"` whole would make the
/// title part of the destination, which is how `![a](x.png "Title")` used to
/// parse to `src: "x.png \"Title\""` with no title at all.
fn preprocess_links_with_spaces(markdown: &str, options: Options) -> String {
    replace_outside_code(markdown, &LINK_WITH_SPACES_RE, options, |_, caps| {
        let text = &caps[1];
        let (url, title) = split_link_title(&caps[2]);
        // CommonMark 508: quotes inside the URL mean the link wasn't a valid
        // spaced destination + title pair.
        if !url.contains(' ') || url.contains(['"', '\'']) {
            return caps[0].to_string();
        }
        match title {
            Some(title) => format!("[{text}](<{url}> {title})"),
            None => format!("[{text}](<{url}>)"),
        }
    })
}

/// `text`, decoded from a quote, written back as markdown that decodes to it
/// again: a backslash that would escape the next character, and an `&` that
/// would start a character reference, are escaped themselves, and so is a `>`
/// or `<` that would open a block when the text starts a line
/// (`at_block_start`).
///
/// Writing decoded text back as it was turned `&gt;` into a quote marker on
/// the quote's re-parse, `&amp;gt;` into one on the parse after that, and so
/// on, one level of recursion per marker.
fn escape_quoted_text(text: &str, at_block_start: bool) -> Cow<'_, str> {
    let opens_block = at_block_start && text.trim_start().starts_with(['>', '<']);
    if !opens_block && !text.contains(['\\', '&']) {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len() + 8);
    let mut leading = opens_block;
    for (at, c) in text.char_indices() {
        let rest = &text[at + c.len_utf8()..];
        let escape = match c {
            '\\' => rest.starts_with(|next: char| next.is_ascii_punctuation()),
            '&' => starts_character_reference(rest),
            '>' | '<' => leading,
            _ => false,
        };
        if !c.is_whitespace() {
            leading = false;
        }
        if escape {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    Cow::Owned(escaped)
}

/// Whether `rest`, the text after an `&`, completes a character reference:
/// `name;`, `#123;` or `#x1F;`.
fn starts_character_reference(rest: &str) -> bool {
    // The longest entity name is 31 characters.
    let Some(end) = rest.bytes().take(34).position(|byte| byte == b';') else {
        return false;
    };
    let body = &rest[..end];
    match body.strip_prefix('#') {
        Some(number) => match number.strip_prefix(['x', 'X']) {
            Some(hex) => {
                !hex.is_empty() && hex.len() <= 6 && hex.chars().all(|c| c.is_ascii_hexdigit())
            }
            None => {
                !number.is_empty()
                    && number.len() <= 7
                    && number.chars().all(|c| c.is_ascii_digit())
            }
        },
        None => {
            body.starts_with(|c: char| c.is_ascii_alphabetic())
                && body.chars().all(|c| c.is_ascii_alphanumeric())
        }
    }
}

// ============================================================================
// Details block extraction (HTML <details><summary>)
// ============================================================================

/// Deepest a `<details>` block nests inside another in the blocks
/// [`parse_blocks`] returns. A block nested deeper is left as the HTML it
/// is, and its text is still read.
///
/// This is a bound on cost, as [`MAX_LIST_DEPTH`] is. What a block holds is
/// parsed again as a document of its own, once per level, so without a
/// limit a note of nothing but nested blocks costs its size times its
/// depth, and recurses as deep. Nobody nests sixteen by hand.
pub const MAX_DETAILS_DEPTH: usize = 16;

/// A `<details>` block in the text: its opening tag through its closing one.
struct DetailsSpan {
    /// Where the opening tag starts.
    start: usize,
    /// The text between the tags.
    inner: Range<usize>,
    /// Where the block ends, past `</details>`.
    end: usize,
}

/// The `<details>` blocks in `markdown` that are inside no other, in order.
///
/// One pass over the tags, pairing each closing tag with the nearest
/// opening one still open, the way HTML nests. A tag inside code is code.
/// An opening tag that is never closed is left as text, and so costs
/// nothing: looking for its closing tag from every one of them is what made
/// a note of unclosed tags take time quadratic in its size.
fn details_spans(markdown: &str) -> Vec<DetailsSpan> {
    const OPENING: &str = "<details";
    const CLOSING: &str = "</details>";

    let code = code_ranges(markdown);
    // The opening tags not closed yet: where each starts, and where the
    // text after it does.
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut spans: Vec<DetailsSpan> = Vec::new();
    let mut searched = 0;
    while let Some(found) = markdown[searched..].find('<') {
        let tag = searched + found;
        searched = tag + 1;
        let rest = &markdown[tag..];

        if let Some(after) = rest.strip_prefix(OPENING) {
            // `<details>` or `<details open>`, closed before any other tag
            // opens. Stopping at the next `<` keeps the scan to one pass.
            let closes = after
                .find(['>', '<'])
                .filter(|&at| after.as_bytes()[at] == b'>');
            let named = after.starts_with(|c: char| c == '>' || c.is_whitespace());
            if let Some(closes) = closes
                && named
                && !in_code(&code, tag)
            {
                open.push((tag, tag + OPENING.len() + closes + 1));
            }
        } else if rest.starts_with(CLOSING)
            && !in_code(&code, tag)
            && let Some((start, inner_start)) = open.pop()
        {
            // The blocks that closed since this one opened are inside it.
            while spans.last().is_some_and(|span| span.start > start) {
                spans.pop();
            }
            spans.push(DetailsSpan {
                start,
                inner: inner_start..tag,
                end: tag + CLOSING.len(),
            });
        }
    }
    spans
}

struct DetailSlot {
    offset: usize,
    end: usize,
    extra_lines: usize,
    block: Option<ContentBlock>,
}

/// Each generated token has an exact source position. User text never
/// selects a slot by its spelling.
///
/// What a block holds is parsed as Markdown, in the same `context` one
/// level of `<details>` deeper.
fn extract_details_blocks(markdown: &str, context: Context) -> (Cow<'_, str>, Vec<DetailSlot>) {
    if context.details_depth >= MAX_DETAILS_DEPTH || !markdown.contains("<details") {
        return (Cow::Borrowed(markdown), Vec::new());
    }
    let spans = details_spans(markdown);
    if spans.is_empty() {
        return (Cow::Borrowed(markdown), Vec::new());
    }

    let starts = line_start_offsets(markdown);
    let mut extra_lines = 0;
    let mut details_blocks = Vec::with_capacity(spans.len());
    let mut result = String::with_capacity(markdown.len());
    let mut copied = 0;
    for span in spans {
        result.push_str(&markdown[copied..span.start]);
        let inner_start = span.inner.start;
        let details_content = &markdown[span.inner];

        let summary = extract_summary(details_content);
        let content = match details_content.find("</summary>") {
            Some(summary_end) => &details_content[summary_end + "</summary>".len()..],
            None => details_content,
        }
        .trim();
        let nested_blocks = if content.is_empty() {
            Vec::new()
        } else {
            parse_fragment(
                content,
                Context {
                    start_line: context.start_line
                        + line_index_of(
                            &starts,
                            inner_start + details_content.trim_end().len() - content.len(),
                        ),
                    outer_item_line: None,
                    details_depth: context.details_depth + 1,
                    ..context
                },
            )
        };
        let block = ContentBlock::Details {
            summary,
            content: content.to_owned(),
            blocks: nested_blocks,
        };
        let consumed_lines = markdown[span.start..span.end].matches('\n').count();
        let mut added = 0;
        if !result.is_empty() && !result.ends_with('\n') {
            result.push('\n');
            added += 1;
        }
        let offset = result.len();
        result.push_str("<!--tv-->");
        if !markdown[span.end..].starts_with(['\n', '\r']) {
            result.push('\n');
            added += 1;
        }
        for _ in added..consumed_lines {
            result.push('\n');
        }
        extra_lines += added.saturating_sub(consumed_lines);
        details_blocks.push(DetailSlot {
            offset,
            end: result.len(),
            extra_lines,
            block: Some(block),
        });
        copied = span.end;
    }
    result.push_str(&markdown[copied..]);

    (Cow::Owned(result), details_blocks)
}

/// Extract summary text from details content.
fn extract_summary(details_content: &str) -> String {
    if let Some(summary_start_pos) = details_content.find("<summary")
        && let Some(summary_tag_end) = details_content[summary_start_pos..].find('>')
        && let summary_content_start = summary_start_pos + summary_tag_end + 1
        && let Some(summary_end_pos) = details_content[summary_content_start..].find("</summary>")
    {
        let summary_end = summary_content_start + summary_end_pos;
        return details_content[summary_content_start..summary_end]
            .trim()
            .to_string();
    }
    String::new()
}

// ============================================================================
// HTML blocks
// ============================================================================

/// The paragraph an HTML block reads as: its text, with the HTML as the
/// paragraph's source. `None` for a block with nothing to read, such as a
/// comment or a lone `<br>`.
///
/// Markdown has no block for HTML, and the text inside one is still text of
/// the note. Dropping the block took `<div align="center">Roadmap</div>` out
/// of search.
fn html_paragraph(html: &str) -> Option<ContentBlock> {
    let text = html_text(html);
    (!text.is_empty()).then(|| ContentBlock::Paragraph {
        content: html.trim().to_string(),
        inline: vec![InlineElement::Text { value: text }],
    })
}

/// The text a reader sees in `html`: what is outside its tags, with a space
/// where each tag was so the words either side stay apart. A comment is not
/// text, and neither is what `<script>` and `<style>` hold. Character
/// references are left as written.
///
/// This serves search and word counts. It is one pass over the tags, not an
/// HTML parser, and makes no promise for markup a browser would repair.
fn html_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        text.push_str(&rest[..open]);
        text.push(' ');
        let tag = &rest[open..];
        rest = if let Some(comment) = tag.strip_prefix("<!--") {
            comment.split_once("-->").map_or("", |(_, after)| after)
        } else if let Some((name, after)) = tag[1..].split_once('>') {
            match ["script", "style"]
                .into_iter()
                .find(|element| opens_element(name, element))
            {
                Some(element) => after_closing_tag(after, element),
                None => after,
            }
        } else {
            // A `<` that opens no tag is text.
            text.push_str(tag);
            ""
        };
    }
    text.push_str(rest);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `tag`, the inside of `<...>`, opens the element `name`.
fn opens_element(tag: &str, name: &str) -> bool {
    tag.get(..name.len())
        .is_some_and(|found| found.eq_ignore_ascii_case(name))
        && tag[name.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || c == '/')
}

/// `html` after the first closing tag of the element `name`, or nothing
/// when the element is never closed.
fn after_closing_tag<'a>(html: &'a str, name: &str) -> &'a str {
    let mut rest = html;
    while let Some(open) = rest.find("</") {
        let tag = &rest[open + 2..];
        if opens_element(tag.split('>').next().unwrap_or(tag), name) {
            return tag.split_once('>').map_or("", |(_, after)| after);
        }
        rest = tag;
    }
    ""
}

// ============================================================================
// Parser state machine
// ============================================================================

/// What a table cell holds in the blocks a parse returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cells {
    /// The cell's Markdown, which is what [`parse_blocks`] has always
    /// returned and what a consumer that renders the table wants: inline
    /// code keeps its backticks and a link is `[text](url)`.
    Markdown,
    /// The text the cell renders as, for [`to_plain_text`]. A table has no
    /// place for a cell's inline elements, so its text has to be taken
    /// while the cell is being parsed.
    Text,
}

/// What the parse of a fragment carries from the parse around it.
#[derive(Debug, Clone, Copy)]
struct Context {
    /// Document line the fragment starts on, 1-based.
    start_line: usize,
    /// When the fragment is a blockquote inside a list item, the line the
    /// outermost such item starts on.
    outer_item_line: Option<usize>,
    /// What table cells hold.
    cells: Cells,
    /// How many `<details>` blocks the fragment is inside.
    details_depth: usize,
    /// How many quotes the fragment is inside. See [`MAX_QUOTE_DEPTH`].
    quote_depth: usize,
    /// Active Markdown dialect.
    dialect: MarkdownDialect,
}

impl Context {
    /// A whole document starting on `start_line`, parsed for its blocks.
    fn document(start_line: usize, dialect: MarkdownDialect) -> Self {
        Self {
            start_line,
            outer_item_line: None,
            cells: Cells::Markdown,
            details_depth: 0,
            quote_depth: 0,
            dialect,
        }
    }
}

/// Deepest a list nests inside another in the blocks [`parse_blocks`]
/// returns, counted separately in the document and inside each blockquote.
/// An item nested deeper contributes its text and blocks to the deepest item
/// kept rather than opening a level of its own.
///
/// This is a bound on cost, not a style rule. A quote is rebuilt as markdown,
/// and markdown says a list is nested only by indenting it, so a quote that
/// nests `> - > - …` a level per four bytes rebuilt as text quadratic in its
/// size. Every consumer that walks the tree recursively also pays for its
/// depth on the stack. Thirty-two levels is far past anything written by hand.
pub const MAX_LIST_DEPTH: usize = 32;

/// Deepest a quote's text is parsed again as blocks of its own. A quote
/// nested deeper keeps its text as one paragraph.
///
/// A quote is rebuilt as markdown and parsed again, and quotes nested in the
/// source share one buffer, so a second level only comes from a quote inside
/// a `<details>` block or a list item inside a quote. Text that decodes to
/// markup is escaped as it is rebuilt, and this bound holds whatever else
/// gets through: each level is one more parse on the stack, and a stack
/// overflow ends the process.
pub const MAX_QUOTE_DEPTH: usize = 16;

/// One list level open inside a blockquote that is still buffering.
///
/// A quote is rebuilt by re-parsing its raw text, so a list inside one has to
/// be written back out as markdown rather than flushed to `blocks`.
struct QuotedList {
    /// Next ordinal for an ordered list, `None` for a bullet list.
    next_number: Option<u64>,
    /// Column this list's markers start at, which is the content column of
    /// whichever item encloses it.
    indent: String,
}

/// One list open in the main document tree, at whatever depth.
///
/// A nested list used to have no home of its own: the parser tracked how deep
/// it was, but every item still landed in one shared top-level buffer. A
/// stack gives each open list its own items, so a list nested inside an item
/// closes into *that* item's blocks instead of merging into whichever list
/// happens to be flushed next.
struct ListFrame {
    /// Whether this specific list is ordered. A nested list's marker kind is
    /// independent of its parent's, so it cannot be read off any outer state.
    ordered: bool,
    /// Starting ordinal for an ordered list.
    start: Option<u64>,
    items: Vec<ListItem>,
}

struct FootnoteFrame {
    label: String,
    blocks: Vec<ContentBlock>,
    saved_paragraph_buffer: String,
    saved_inline_buffer: Vec<InlineElement>,
    saved_in_paragraph: bool,
}

struct DefListFrame {
    items: Vec<DefinitionListItem>,
    current_term: Option<(String, Vec<InlineElement>)>,
    current_defs: Vec<Vec<ContentBlock>>,
    in_title: bool,
    in_def: bool,
    def_blocks: Vec<ContentBlock>,
    saved_paragraph_buffer: String,
    saved_inline_buffer: Vec<InlineElement>,
    saved_in_paragraph: bool,
}

/// One list item open in the main document tree, at whatever depth.
///
/// Its own text accumulates in `state.paragraph_buffer`/`inline_buffer` while
/// it is the innermost open item, the same fields a top-level item already
/// used. `saved_paragraph_buffer` and friends hold what the enclosing item
/// (or the top-level document, if there is none) had pending there, so
/// opening a nested item doesn't overwrite a tight parent item's own
/// text-so-far, and closing the nested item hands that text back instead of
/// losing it.
struct ItemFrame {
    checked: Option<bool>,
    blocks: Vec<ContentBlock>,
    /// Real source line the item's marker starts on. Used to give a nested
    /// inline element's `line_offset` a real line number, the same source of
    /// truth `current_line` gives every other block, rather than a count of
    /// characters written into some reconstructed buffer.
    start_line: usize,
    saved_paragraph_buffer: String,
    saved_inline_buffer: Vec<InlineElement>,
    saved_in_paragraph: bool,
}

struct BlockParserState {
    /// What this parse was started with. A quote's re-parse inherits it.
    context: Context,
    /// Document line the event being processed starts on, 1-based.
    current_line: usize,
    /// Document line the event being processed ends on. For a fenced block
    /// that is the closing fence, since the event's span covers the whole
    /// block.
    current_end_line: usize,
    /// Document line the buffering blockquote started on, so the re-parse of
    /// its raw text can number its blocks from there instead of from zero.
    blockquote_start_line: usize,
    paragraph_buffer: String,
    inline_buffer: Vec<InlineElement>,
    /// Lists open in the main document tree, outermost first.
    list_stack: Vec<ListFrame>,
    /// List items open in the main document tree, outermost first.
    item_stack: Vec<ItemFrame>,
    /// Lists open past [`MAX_LIST_DEPTH`] in the main document tree, which
    /// fold into the deepest item kept instead of nesting.
    list_overflow: usize,
    code_buffer: String,
    code_language: Option<String>,
    code_start_line: usize,
    /// The lines of the HTML block being read.
    html_buffer: String,
    /// The current image's title, held here rather than borrowing
    /// `paragraph_buffer`. Parking it there overwrote whatever the paragraph
    /// had accumulated, so `- item ![a](a.png)` lost its "item " prefix.
    image_title: String,
    blockquote_buffer: String,
    /// Where `blockquote_buffer` ends in an `&` or `\` that the next text
    /// decides the meaning of. See [`BlockParserState::push_quoted_text`].
    quoted_pending_escape: Option<usize>,
    /// Whether the buffer's last line, up to `quoted_line_scanned`, holds
    /// only indentation and block markers, so text written next starts a
    /// block. Kept as the buffer grows, as `quoted_newlines` is, so a long
    /// line isn't scanned again for every piece of text written to it.
    quoted_line_open: bool,
    quoted_line_scanned: usize,
    /// How many quotes are open, the buffering one included. Only the
    /// outermost one's end flushes the buffer.
    blockquote_depth: usize,
    /// Newlines in `blockquote_buffer[..quoted_scanned]`. Finding the buffer's
    /// height then only reads what was written since the last time; reading
    /// all of it for every block made a long quote quadratic.
    quoted_newlines: usize,
    quoted_scanned: usize,
    /// Lists open inside the buffering blockquote, outermost first.
    quoted_lists: Vec<QuotedList>,
    /// Lists open past [`MAX_LIST_DEPTH`] inside the buffering blockquote,
    /// written as part of the deepest item kept instead of nesting.
    quoted_list_overflow: usize,
    /// Content column of each open item in `quoted_lists`, so a nested list
    /// indents under its parent's marker instead of a fixed two spaces.
    quoted_item_indents: Vec<String>,
    table_headers: Vec<String>,
    table_alignments: Vec<TableAlignment>,
    table_rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    heading_level: Option<usize>,
    explicit_id: Option<String>,
    heading_buffer: String,
    heading_inline: Vec<InlineElement>,
    in_paragraph: bool,
    in_code: bool,
    in_blockquote: bool,
    in_table: bool,
    in_heading: bool,
    in_strong: bool,
    in_emphasis: bool,
    in_strikethrough: bool,
    in_superscript: bool,
    in_subscript: bool,
    in_highlight: Option<String>,
    pending_caret: bool,
    inline_footnote: Option<(String, Vec<InlineElement>, usize)>,
    in_code_inline: bool,
    in_link: bool,
    link_url: String,
    link_text: String,
    image_in_link: bool,
    in_image: bool,
    saved_link_url: String,
    footnote_stack: Vec<FootnoteFrame>,
    def_list_stack: Vec<DefListFrame>,
}

impl BlockParserState {
    fn new(context: Context) -> Self {
        let start_line = context.start_line;
        Self {
            context,
            current_line: start_line,
            current_end_line: start_line,
            blockquote_start_line: start_line,
            paragraph_buffer: String::new(),
            inline_buffer: Vec::new(),
            list_stack: Vec::new(),
            item_stack: Vec::new(),
            list_overflow: 0,
            code_buffer: String::new(),
            code_language: None,
            code_start_line: 0,
            html_buffer: String::new(),
            image_title: String::new(),
            blockquote_buffer: String::new(),
            quoted_pending_escape: None,
            quoted_line_open: true,
            quoted_line_scanned: 0,
            blockquote_depth: 0,
            quoted_newlines: 0,
            quoted_scanned: 0,
            quoted_lists: Vec::new(),
            quoted_list_overflow: 0,
            quoted_item_indents: Vec::new(),
            table_headers: Vec::new(),
            table_alignments: Vec::new(),
            table_rows: Vec::new(),
            current_row: Vec::new(),
            heading_level: None,
            explicit_id: None,
            heading_buffer: String::new(),
            heading_inline: Vec::new(),
            in_paragraph: false,
            in_code: false,
            in_blockquote: false,
            in_table: false,
            in_heading: false,
            in_strong: false,
            in_emphasis: false,
            in_strikethrough: false,
            in_superscript: false,
            in_subscript: false,
            in_highlight: None,
            pending_caret: false,
            inline_footnote: None,
            in_code_inline: false,
            in_link: false,
            link_url: String::new(),
            link_text: String::new(),
            image_in_link: false,
            in_image: false,
            saved_link_url: String::new(),
            footnote_stack: Vec::new(),
            def_list_stack: Vec::new(),
        }
    }

    fn finalize(&mut self, blocks: &mut Vec<ContentBlock>) {
        self.flush_paragraph(blocks);
        self.flush_list(blocks);
        self.flush_code(blocks);
        self.flush_blockquote(blocks);
        self.flush_table(blocks);
    }

    fn flush_paragraph(&mut self, blocks: &mut Vec<ContentBlock>) {
        self.flush_open_inline_extensions();
        if self.in_paragraph && !self.paragraph_buffer.is_empty() {
            let block = ContentBlock::Paragraph {
                content: self.paragraph_buffer.clone(),
                inline: self.inline_buffer.clone(),
            };
            self.paragraph_buffer.clear();
            self.inline_buffer.clear();
            self.in_paragraph = false;
            if let Some(def) = self.def_list_stack.last_mut().filter(|d| d.in_def) {
                def.def_blocks.push(block);
            } else if let Some(fn_frame) = self.footnote_stack.last_mut() {
                fn_frame.blocks.push(block);
            } else {
                blocks.push(block);
            }
        }
    }

    /// Pops the innermost open list, if any, and attaches it to whatever
    /// encloses it: the current item's own blocks when the list was nested
    /// inside one, the top-level `blocks` otherwise.
    fn close_list(&mut self, blocks: &mut Vec<ContentBlock>) {
        let Some(frame) = self.list_stack.pop() else {
            return;
        };
        if frame.items.is_empty() {
            return;
        }
        let list_block = ContentBlock::List {
            ordered: frame.ordered,
            start: frame.start,
            items: frame.items,
        };
        self.push_to_container(blocks, list_block);
    }

    /// Attaches a finished block to whatever encloses it: the innermost open
    /// item's own blocks when there is one, an open definition or footnote, or
    /// the top-level `blocks` otherwise.
    fn push_to_container(&mut self, blocks: &mut Vec<ContentBlock>, block: ContentBlock) {
        if let Some(item) = self.item_stack.last_mut() {
            item.blocks.push(block);
        } else if let Some(def) = self.def_list_stack.last_mut().filter(|d| d.in_def) {
            def.def_blocks.push(block);
        } else if let Some(fn_frame) = self.footnote_stack.last_mut() {
            fn_frame.blocks.push(block);
        } else {
            blocks.push(block);
        }
    }

    fn flush_list(&mut self, blocks: &mut Vec<ContentBlock>) {
        while !self.list_stack.is_empty() {
            self.close_list(blocks);
        }
    }

    /// Emits the open code block, empty or not. Skipping an empty one left
    /// `in_code` set, so the text after an empty fence went into the next
    /// code block, and the paragraph between them was lost.
    fn flush_code(&mut self, blocks: &mut Vec<ContentBlock>) {
        if self.in_code {
            blocks.push(ContentBlock::Code {
                language: self.code_language.clone(),
                content: self.code_buffer.trim_end().to_string(),
                start_line: self.code_start_line,
                end_line: self.current_end_line,
            });
            self.code_buffer.clear();
            self.code_language = None;
            self.in_code = false;
        }
    }

    /// Closes the buffering blockquote into the block it re-parses to, or
    /// `None` when it collected no text.
    fn take_blockquote(&mut self) -> Option<ContentBlock> {
        if !(self.in_blockquote && !self.blockquote_buffer.is_empty()) {
            return None;
        }
        // Paragraph ends inside the quote append a blank-line separator,
        // which leaves a trailing one on the last paragraph. It carries no
        // meaning and would show up in every consumer's `content`.
        let content = self.blockquote_buffer.trim_end().to_string();
        // Numbered from the quote's own line, not from zero. The re-parse
        // rebuilds the quote line for line, so a block inside it lands on
        // the document line it was written on. Parsing the fragment cold
        // reported every quoted fence as `start_line: 0`, which put it
        // before the start of the document for any consumer filtering on
        // position.
        //
        // A quote inside a list item also hands down the line the outermost
        // item starts on, so a link inside the quote reports its
        // `line_offset` on the same scale as every other element the item
        // collects, rather than none at all.
        let nested_blocks = if self.context.quote_depth >= MAX_QUOTE_DEPTH {
            vec![ContentBlock::Paragraph {
                content: content.clone(),
                inline: vec![InlineElement::Text {
                    value: content.clone(),
                }],
            }]
        } else {
            parse_fragment(
                &content,
                Context {
                    start_line: self.blockquote_start_line,
                    outer_item_line: self.item_anchor(),
                    quote_depth: self.context.quote_depth + 1,
                    ..self.context
                },
            )
        };
        self.blockquote_buffer.clear();
        self.quoted_pending_escape = None;
        self.quoted_line_open = true;
        self.quoted_line_scanned = 0;
        self.quoted_newlines = 0;
        self.quoted_scanned = 0;
        self.in_blockquote = false;
        if self.context.dialect.features().callouts_obsidian
            && let Some(first_line) = content.lines().next()
            && let Some(header) = crate::engine::CalloutHeader::of(first_line)
        {
            let body_raw = content
                .find('\n')
                .map_or("", |idx| content[idx + 1..].trim_end());
            let body_blocks = if body_raw.is_empty() || self.context.quote_depth >= MAX_QUOTE_DEPTH
            {
                if body_raw.is_empty() {
                    Vec::new()
                } else {
                    vec![ContentBlock::Paragraph {
                        content: body_raw.to_string(),
                        inline: vec![InlineElement::Text {
                            value: body_raw.to_string(),
                        }],
                    }]
                }
            } else {
                parse_fragment(
                    body_raw,
                    Context {
                        start_line: self.blockquote_start_line + 1,
                        outer_item_line: self.item_anchor(),
                        quote_depth: self.context.quote_depth + 1,
                        ..self.context
                    },
                )
            };
            return Some(ContentBlock::Callout {
                callout_type: crate::engine::parse_callout_type(header.type_),
                identifier: header.type_.to_string(),
                title: (!header.title.is_empty()).then(|| header.title.to_string()),
                foldable: header.foldable,
                initially_expanded: header.expanded,
                metadata: header.metadata.map(str::to_string),
                content: body_raw.to_string(),
                blocks: body_blocks,
            });
        }
        Some(ContentBlock::Blockquote {
            content,
            blocks: nested_blocks,
        })
    }

    /// Writes decoded quote text to the buffer as markdown that decodes to it
    /// again (see [`escape_quoted_text`]).
    ///
    /// pulldown-cmark hands a decoded reference over as text of its own, so
    /// `&amp;gt;` arrives as `&` and then `gt;`. A trailing `&` or `\` is
    /// remembered, and escaped once the text after it shows what it starts.
    fn push_quoted_text(&mut self, text: &str) {
        if let Some(at) = self.quoted_pending_escape.take()
            && at + 1 == self.blockquote_buffer.len()
        {
            let escape = match self.blockquote_buffer.as_bytes()[at] {
                b'&' => starts_character_reference(text),
                _ => text.starts_with(|next: char| next.is_ascii_punctuation()),
            };
            if escape {
                self.blockquote_buffer.insert(at, '\\');
                // The line already holds the `&` or backslash, so it was not open.
                self.quoted_line_scanned += 1;
            }
        }
        for &byte in &self.blockquote_buffer.as_bytes()[self.quoted_line_scanned..] {
            if byte == b'\n' {
                self.quoted_line_open = true;
            } else if !(byte.is_ascii_digit() || b" \t-*+.)>".contains(&byte)) {
                self.quoted_line_open = false;
            }
        }
        self.quoted_line_scanned = self.blockquote_buffer.len();
        let escaped = escape_quoted_text(text, self.quoted_line_open);
        self.blockquote_buffer.push_str(&escaped);
        if escaped.ends_with(['&', '\\']) {
            self.quoted_pending_escape = Some(self.blockquote_buffer.len() - 1);
        }
    }

    fn flush_blockquote(&mut self, blocks: &mut Vec<ContentBlock>) {
        if let Some(quote) = self.take_blockquote() {
            blocks.push(quote);
        }
    }

    /// Document line the next character written to the quote buffer lands on.
    fn next_quoted_line(&mut self) -> usize {
        let unscanned = &self.blockquote_buffer.as_bytes()[self.quoted_scanned..];
        self.quoted_newlines += unscanned.iter().filter(|&&b| b == b'\n').count();
        self.quoted_scanned = self.blockquote_buffer.len();
        self.blockquote_start_line + self.quoted_newlines
    }

    /// Pads the quote buffer with newlines until its next write lands on
    /// `source_line`, so the re-parse numbers each block at the line it was
    /// actually written on and the separators match the source instead of
    /// being invented.
    ///
    /// A fixed `\n\n` between blocks was both: it ran a fence onto the last
    /// list item's line when the source had a blank line, and it inserted a
    /// blank line when the source had none, which pushed every block below it
    /// in the quote one line down.
    fn sync_quoted_line(&mut self, source_line: usize) {
        // A block always starts on a fresh line even where the source somehow
        // reports the same one, so the buffer can never run two together.
        if !self.blockquote_buffer.is_empty() && !self.blockquote_buffer.ends_with('\n') {
            self.blockquote_buffer.push('\n');
        }
        while self.next_quoted_line() < source_line {
            self.blockquote_buffer.push('\n');
        }
    }

    /// Column the open quoted list item's own blocks start at, empty when no
    /// item is open.
    fn quoted_item_indent(&self) -> String {
        self.quoted_item_indents.last().cloned().unwrap_or_default()
    }

    /// Opens a block in the quote buffer at `source_line`, indented to the open
    /// list item's content column.
    ///
    /// Written at column zero a block inside an item is not a continuation at
    /// all: it ends the list and comes back as the list's sibling. That is how
    /// a fence inside a quoted item landed beside the list, and with no
    /// separator at all a continuation paragraph was joined onto the item's own
    /// text, so `> - step` `>` `>   text` came back as one item reading
    /// `steptext`.
    ///
    /// The item's *first* block is the exception: it sits on the marker's own
    /// line, the marker has already been written there, and the column it
    /// starts at is the content column. Breaking the line or indenting again
    /// would split the item from its own text.
    fn open_quoted_block(&mut self, source_line: usize) {
        if !self.quoted_lists.is_empty() && source_line <= self.next_quoted_line() {
            return;
        }
        self.sync_quoted_line(source_line);
        if !self.quoted_lists.is_empty() {
            let indent = self.quoted_item_indent();
            self.blockquote_buffer.push_str(&indent);
        }
    }

    fn open_quoted_list(&mut self, start_number: Option<u64>, source_line: usize) {
        // Past the limit a list writes no markers and no indent of its own;
        // see `open_quoted_item`. Indenting every level two columns further
        // is what made `> - > - …` rebuild as text quadratic in its length.
        if self.quoted_list_overflow > 0 || self.quoted_lists.len() >= MAX_LIST_DEPTH {
            self.quoted_list_overflow += 1;
            return;
        }
        let indent = self.quoted_item_indents.last().cloned().unwrap_or_default();
        if self.quoted_lists.is_empty() {
            self.sync_quoted_line(source_line);
        } else if !self.blockquote_buffer.ends_with('\n') {
            // A nested list opens on the line below its parent's marker, and a
            // blank line here would make the enclosing list loose.
            self.blockquote_buffer.push('\n');
        }
        self.quoted_lists.push(QuotedList {
            next_number: start_number,
            indent,
        });
    }

    fn close_quoted_list(&mut self) {
        if self.quoted_list_overflow > 0 {
            self.quoted_list_overflow -= 1;
        } else {
            self.quoted_lists.pop();
        }
    }

    fn open_quoted_item(&mut self, source_line: usize) {
        if self.quoted_list_overflow > 0 {
            // An item past the limit is written as more of the deepest item
            // kept: a continuation line at its content column, or nothing at
            // all when it opens on a line that item already occupies.
            self.open_quoted_block(source_line);
            return;
        }
        if self.quoted_lists.is_empty() {
            return;
        }
        self.sync_quoted_line(source_line);
        let Some(list) = self.quoted_lists.last_mut() else {
            return;
        };
        let indent = list.indent.clone();
        let marker = match &mut list.next_number {
            Some(number) => {
                let marker = format!("{number}. ");
                *number += 1;
                marker
            }
            None => "- ".to_string(),
        };
        self.quoted_item_indents
            .push(" ".repeat(indent.len() + marker.len()));
        self.blockquote_buffer.push_str(&indent);
        self.blockquote_buffer.push_str(&marker);
    }

    fn close_quoted_item(&mut self) {
        if self.quoted_list_overflow > 0 {
            return;
        }
        self.quoted_item_indents.pop();
        if !self.blockquote_buffer.ends_with('\n') {
            self.blockquote_buffer.push('\n');
        }
    }

    /// Writes a table inside a blockquote back into the quote buffer as
    /// markdown, for the quote's re-parse to rebuild in place, the way fenced
    /// blocks and lists inside a quote are.
    ///
    /// Its text used to go straight into the buffer like any quoted text, so
    /// the cells came out empty and the quote's text read `qr12` for a table
    /// of `q`, `r`, `1`, `2`. The end event spans the table, so the current
    /// line is its first.
    fn write_quoted_table(&mut self) {
        if !self.table_headers.is_empty() {
            self.open_quoted_block(self.current_line);
            let indent = self.quoted_item_indent();
            let row = |cells: &[String]| {
                let cells: Vec<String> = cells.iter().map(|c| c.replace('|', "\\|")).collect();
                format!("| {} |\n", cells.join(" | "))
            };
            let rule: Vec<String> = self
                .table_alignments
                .iter()
                .map(|alignment| {
                    match alignment {
                        TableAlignment::Left => ":---",
                        TableAlignment::Center => ":---:",
                        TableAlignment::Right => "---:",
                        TableAlignment::None => "---",
                    }
                    .to_string()
                })
                .collect();
            let mut table = row(&self.table_headers);
            table.push_str(&indent);
            table.push_str(&format!("| {} |\n", rule.join(" | ")));
            for cells in &self.table_rows {
                table.push_str(&indent);
                table.push_str(&row(cells));
            }
            self.blockquote_buffer.push_str(&table);
        }
        self.table_headers.clear();
        self.table_alignments.clear();
        self.table_rows.clear();
        self.current_row.clear();
        self.paragraph_buffer.clear();
        self.inline_buffer.clear();
        self.in_table = false;
    }

    fn flush_table(&mut self, blocks: &mut Vec<ContentBlock>) {
        if self.in_table && !self.table_headers.is_empty() {
            // A table in a list item is one of the item's blocks. Sent to
            // the top level it landed ahead of the list it was written in.
            let table = ContentBlock::Table {
                headers: std::mem::take(&mut self.table_headers),
                alignments: std::mem::take(&mut self.table_alignments),
                rows: std::mem::take(&mut self.table_rows),
            };
            self.push_to_container(blocks, table);
            self.table_headers.clear();
            self.table_alignments.clear();
            self.table_rows.clear();
            self.current_row.clear();
            self.paragraph_buffer.clear();
            self.inline_buffer.clear();
            self.in_table = false;
        }
    }

    /// A nested inline element's line, relative to the real source line the
    /// outermost enclosing list item's own marker starts on. `None` outside a
    /// list.
    ///
    /// Anchored on the outermost item rather than the innermost one still
    /// open: a link three levels deep and a link one level deep report on the
    /// same scale, which is what lets a consumer that only sees the outer
    /// item's aggregated `inline` (see `collect_inline_elements`) tell how far
    /// into the source a given element actually is.
    fn item_line_offset(&self) -> Option<usize> {
        self.item_anchor()
            .map(|anchor| self.current_line.saturating_sub(anchor))
    }

    /// Source line of the outermost list item enclosing the current event,
    /// including one outside this parse when this is a blockquote's re-parse.
    fn item_anchor(&self) -> Option<usize> {
        self.context
            .outer_item_line
            .or_else(|| self.item_stack.first().map(|frame| frame.start_line))
    }

    /// The inline list the enclosing container collects into. A heading keeps
    /// its own, and routing a heading's image or link to the paragraph list is
    /// what hoisted them out of the heading.
    fn inline_elements(&mut self) -> &mut Vec<InlineElement> {
        if self.in_heading {
            &mut self.heading_inline
        } else {
            &mut self.inline_buffer
        }
    }

    /// Records an inline element against the enclosing container, along with
    /// the text it contributes to that container's own `content`.
    ///
    /// The two differ. A paragraph's `content` is re-serialized by its
    /// consumers, so an image contributes its source spelling. A heading's is a
    /// label: it is what an outline prints and what its anchor is cut from, so
    /// an element contributes what it renders as, which for an image is
    /// nothing. Giving a heading the source spelling put the whole
    /// `![alt](src)` in its text and `title-aapng` in its slug.
    fn push_inline(&mut self, element: InlineElement, source: &str, rendered: &str) {
        if self.in_heading {
            self.heading_inline.push(element);
            self.heading_buffer.push_str(rendered);
        } else {
            self.inline_buffer.push(element);
            self.paragraph_buffer.push_str(source);
        }
    }

    fn add_inline_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }

        let element = if self.in_code_inline {
            InlineElement::Code {
                value: text.to_string(),
            }
        } else if self.in_highlight.is_some() {
            InlineElement::Highlight {
                value: text.to_string(),
            }
        } else if self.in_superscript {
            InlineElement::Superscript {
                value: text.to_string(),
            }
        } else if self.in_subscript {
            InlineElement::Subscript {
                value: text.to_string(),
            }
        } else if self.in_strong {
            InlineElement::Strong {
                value: text.to_string(),
            }
        } else if self.in_emphasis {
            InlineElement::Emphasis {
                value: text.to_string(),
            }
        } else if self.in_strikethrough {
            InlineElement::Strikethrough {
                value: text.to_string(),
            }
        } else {
            InlineElement::Text {
                value: text.to_string(),
            }
        };

        self.inline_buffer.push(element);
        self.paragraph_buffer.push_str(text);
    }

    fn flush_open_inline_extensions(&mut self) {
        if self.pending_caret {
            self.pending_caret = false;
            self.add_inline_text("^");
        }
        if let Some((content, _, _)) = self.inline_footnote.take() {
            self.add_inline_text("^[");
            self.add_inline_text(&content);
        }
        if let Some(buf) = self.in_highlight.take() {
            self.add_inline_text("==");
            self.add_inline_text(&buf);
        }
    }

    fn push_inline_with_extensions(&mut self, text: &str) {
        let features = self.context.dialect.features();
        let mut rest = text;

        // Complete pending `^` from the previous text event.
        if self.pending_caret {
            self.pending_caret = false;
            if let Some(after) = rest.strip_prefix('[')
                && features.inline_footnotes
            {
                self.inline_footnote = Some((String::new(), Vec::new(), 0));
                rest = after;
            } else {
                self.add_inline_text("^");
            }
        }

        // Accumulate inside an open cross-event inline footnote `^[...]`.
        if let Some((mut buf, mut inline, mut depth)) = self.inline_footnote.take() {
            let mut closed_at = None;
            for (i, ch) in rest.char_indices() {
                match ch {
                    '[' => {
                        depth += 1;
                        buf.push(ch);
                    }
                    ']' if depth == 0 => {
                        closed_at = Some(i);
                        break;
                    }
                    ']' => {
                        depth -= 1;
                        buf.push(ch);
                    }
                    _ => buf.push(ch),
                }
            }
            if let Some(close) = closed_at {
                if !buf.is_empty() {
                    inline.push(InlineElement::Text { value: buf.clone() });
                }
                self.inline_buffer.push(InlineElement::InlineFootnote {
                    content: buf,
                    inline,
                });
                let remaining = &rest[close + 1..];
                if !remaining.is_empty() {
                    self.push_inline_with_extensions(remaining);
                }
            } else {
                self.inline_footnote = Some((buf, inline, depth));
            }
            return;
        }

        // Close an open cross-event `==highlight==`.
        if let Some(mut buf) = self.in_highlight.take() {
            if let Some(close) = find_exact_double_eq(rest) {
                buf.push_str(&rest[..close]);
                self.inline_buffer
                    .push(InlineElement::Highlight { value: buf.clone() });
                self.paragraph_buffer.push_str(&buf);
                let remaining = &rest[close + 2..];
                if !remaining.is_empty() {
                    self.push_inline_with_extensions(remaining);
                }
            } else {
                buf.push_str(rest);
                self.in_highlight = Some(buf);
            }
            return;
        }

        let has_mark = features.highlight && rest.contains("==");
        let has_inline_fn = features.inline_footnotes && rest.contains('^');
        let has_sub = features.subscript && rest.contains('~');
        let has_sup = features.superscript && rest.contains('^');
        let has_autolink = features.gfm_autolinks
            && (rest.contains("http://") || rest.contains("https://") || rest.contains("www."));
        if !has_mark && !has_inline_fn && !has_sub && !has_sup && !has_autolink {
            self.add_inline_text(rest);
            return;
        }

        while !rest.is_empty() {
            let candidates = [
                has_mark
                    .then(|| find_exact_double_eq(rest))
                    .flatten()
                    .map(|p| (p, 0)),
                has_inline_fn
                    .then(|| rest.find("^["))
                    .flatten()
                    .map(|p| (p, 1)),
                has_sub
                    .then(|| find_single_delim(rest, b'~'))
                    .flatten()
                    .map(|p| (p, 2)),
                has_sup
                    .then(|| find_single_delim(rest, b'^'))
                    .flatten()
                    .map(|p| (p, 3)),
                has_autolink
                    .then(|| find_autolink(rest))
                    .flatten()
                    .map(|p| (p, 4)),
            ];
            let next = candidates
                .into_iter()
                .flatten()
                .min_by_key(|&(p, k)| (p, k));
            let Some((pos, kind)) = next else {
                if features.inline_footnotes && rest.ends_with('^') && !rest.ends_with("^^") {
                    self.add_inline_text(&rest[..rest.len() - 1]);
                    self.pending_caret = true;
                } else {
                    self.add_inline_text(rest);
                }
                break;
            };
            if pos > 0 {
                self.add_inline_text(&rest[..pos]);
            }
            match kind {
                0 => {
                    let after = &rest[pos + 2..];
                    if let Some(close) = find_exact_double_eq(after)
                        && close > 0
                        && !after[..close].contains('\n')
                    {
                        let inner = &after[..close];
                        self.inline_buffer.push(InlineElement::Highlight {
                            value: inner.to_string(),
                        });
                        self.paragraph_buffer.push_str(inner);
                        rest = &after[close + 2..];
                    } else {
                        self.in_highlight = Some(after.to_string());
                        break;
                    }
                }
                1 => {
                    let after = &rest[pos + 2..];
                    if let Some(close) = balanced_bracket_end(after) {
                        let inner = &after[..close];
                        self.inline_buffer.push(InlineElement::InlineFootnote {
                            content: inner.to_string(),
                            inline: vec![InlineElement::Text {
                                value: inner.to_string(),
                            }],
                        });
                        rest = &after[close + 1..];
                    } else {
                        self.inline_footnote = Some((after.to_string(), Vec::new(), 0));
                        break;
                    }
                }
                2 | 3 => {
                    let delim = if kind == 2 { b'~' } else { b'^' };
                    let after = &rest[pos + 1..];
                    if let Some(close) = find_closing_single_delim(after, delim) {
                        let inner = &after[..close];
                        let el = if kind == 2 {
                            InlineElement::Subscript {
                                value: inner.to_string(),
                            }
                        } else {
                            InlineElement::Superscript {
                                value: inner.to_string(),
                            }
                        };
                        self.inline_buffer.push(el);
                        self.paragraph_buffer.push_str(inner);
                        rest = &after[close + 1..];
                    } else {
                        self.add_inline_text(&rest[pos..pos + 1]);
                        rest = after;
                    }
                }
                4 => {
                    let slice = &rest[pos..];
                    let end = slice
                        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>'))
                        .unwrap_or(slice.len());
                    let url_raw = &slice[..end];
                    let trimmed = url_raw.trim_end_matches(['.', ',', ':', ';', '!', '?', ')']);
                    if !trimmed.is_empty() {
                        let full_url = if trimmed.starts_with("www.") {
                            format!("http://{trimmed}")
                        } else {
                            trimmed.to_string()
                        };
                        self.inline_buffer.push(InlineElement::Link {
                            text: trimmed.to_string(),
                            url: full_url,
                            title: None,
                            line_offset: self.item_line_offset(),
                        });
                        self.paragraph_buffer.push_str(trimmed);
                        rest = &slice[trimmed.len()..];
                    } else {
                        self.add_inline_text(url_raw);
                        rest = &slice[end..];
                    }
                }
                _ => unreachable!(),
            }
        }
    }
}

/// Find an exact two-byte `==` delimiter run (not part of `===`, `====`, ...).
fn find_exact_double_eq(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'=' && bytes[i + 1] == b'=' {
            let prev_eq = i > 0 && bytes[i - 1] == b'=';
            let next_eq = bytes.get(i + 2) == Some(&b'=');
            if !prev_eq && !next_eq {
                return Some(i);
            }
            while i < bytes.len() && bytes[i] == b'=' {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    None
}

fn find_single_delim(s: &str, delim: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == delim {
            let prev_same = i > 0 && bytes[i - 1] == delim;
            let next_same = bytes.get(i + 1) == Some(&delim);
            if !prev_same && !next_same && bytes.get(i + 1).is_some_and(|&b| b != b'[') {
                return Some(i);
            }
            while i < bytes.len() && bytes[i] == delim {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    None
}

fn find_closing_single_delim(s: &str, delim: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            return None;
        }
        if b == delim {
            let next_same = bytes.get(i + 1) == Some(&delim);
            if !next_same && i > 0 {
                return Some(i);
            }
            return None;
        }
        i += 1;
    }
    None
}

fn find_autolink(s: &str) -> Option<usize> {
    let candidates = [s.find("https://"), s.find("http://"), s.find("www.")];
    let pos = candidates.into_iter().flatten().min()?;
    if pos > 0 {
        let prev = s.as_bytes()[pos - 1];
        if prev.is_ascii_alphanumeric() {
            return None;
        }
    }
    Some(pos)
}

fn balanced_bracket_end(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' if depth == 0 => return Some(i),
            ']' => depth -= 1,
            '\n' => return None,
            _ => {}
        }
    }
    None
}

// ============================================================================
// Event processing
// ============================================================================

/// A fenced block's language: the first word of its info string, as
/// CommonMark describes it. The whole string was kept, so `rust,no_run`
/// (rustdoc), `python title="x"` (Docusaurus, mdBook) and `{.python}`
/// (Pandoc) never matched a language and were not highlighted as one.
fn fence_language(info: &str) -> Option<String> {
    let word = info
        .trim()
        .trim_start_matches('{')
        .trim_start_matches('.')
        .split(|c: char| c.is_whitespace() || c == ',' || c == '}')
        .next()
        .unwrap_or("");
    (!word.is_empty()).then(|| word.to_string())
}

#[allow(clippy::too_many_lines)]
fn process_event(event: Event, state: &mut BlockParserState, blocks: &mut Vec<ContentBlock>) {
    match event {
        Event::Start(Tag::Paragraph) => {
            if state.in_blockquote {
                // Put the paragraph on the source line it came from, and at the
                // content column of whichever item encloses it.
                state.open_quoted_block(state.current_line);
            }
            state.in_paragraph = true;
        }
        Event::End(TagEnd::Paragraph) => {
            state.flush_open_inline_extensions();
            if state.in_blockquote {
                // The quote's text already went to `blockquote_buffer`, and the
                // next block syncs itself to its own source line, so there is
                // no separator to invent here.
                state.in_paragraph = false;
            } else if let Some(item) = state.item_stack.last_mut()
                && state.in_paragraph
                && !state.paragraph_buffer.is_empty()
            {
                item.blocks.push(ContentBlock::Paragraph {
                    content: state.paragraph_buffer.clone(),
                    inline: state.inline_buffer.clone(),
                });
                state.paragraph_buffer.clear();
                state.inline_buffer.clear();
                state.in_paragraph = false;
            } else {
                state.flush_paragraph(blocks);
            }
        }
        Event::Start(Tag::CodeBlock(kind)) => {
            state.in_code = true;
            state.code_start_line = state.current_line;
            state.code_language = match kind {
                CodeBlockKind::Fenced(info) => fence_language(&info),
                CodeBlockKind::Indented => None,
            };
        }
        Event::End(TagEnd::CodeBlock) => {
            if state.in_blockquote && state.in_code {
                // Emitting the code block here would push it onto the
                // top-level `blocks`, where it lands *ahead of* the blockquote
                // that is still buffering, so a fenced block inside a callout
                // rendered above the callout header. Re-fence it into the
                // buffer instead and let the nested parse rebuild it in place.
                // The end event's span covers the whole block, so its start is
                // the opening fence's own line.
                state.open_quoted_block(state.current_line);
                // Every line of the block carries the item's indent, not just
                // the opening fence: an indented fence whose body sits back at
                // column zero closes the item at its first body line.
                let indent = state.quoted_item_indent();
                match &state.code_language {
                    Some(lang) => state.blockquote_buffer.push_str(&format!("```{lang}\n")),
                    None => state.blockquote_buffer.push_str("```\n"),
                }
                let body = std::mem::take(&mut state.code_buffer);
                for line in body.trim_end().lines() {
                    state.blockquote_buffer.push_str(&indent);
                    state.blockquote_buffer.push_str(line);
                    state.blockquote_buffer.push('\n');
                }
                state.blockquote_buffer.push_str(&indent);
                state.blockquote_buffer.push_str("```\n");
                state.code_language = None;
                state.in_code = false;
            } else if let Some(item) = state.item_stack.last_mut()
                && state.in_code
            {
                item.blocks.push(ContentBlock::Code {
                    language: state.code_language.clone(),
                    content: state.code_buffer.trim_end().to_string(),
                    start_line: state.code_start_line,
                    end_line: state.current_end_line,
                });
                state.code_buffer.clear();
                state.code_language = None;
                state.in_code = false;
            } else {
                state.flush_code(blocks);
            }
        }
        Event::Start(Tag::HtmlBlock) => {
            state.html_buffer.clear();
        }
        Event::Html(html) => {
            state.html_buffer.push_str(&html);
        }
        Event::End(TagEnd::HtmlBlock) => {
            let html = std::mem::take(&mut state.html_buffer);
            if state.in_blockquote {
                // Written back for the quote's re-parse, like a fenced
                // block: on its own line and at the open item's column.
                state.open_quoted_block(state.current_line);
                let indent = state.quoted_item_indent();
                for (number, line) in html.lines().enumerate() {
                    if number > 0 {
                        state.blockquote_buffer.push_str(&indent);
                    }
                    state.blockquote_buffer.push_str(line);
                    state.blockquote_buffer.push('\n');
                }
            } else if state.context.dialect.features().html_img {
                let imgs = crate::html_img::find_html_imgs(&html);
                if !imgs.is_empty() && html_text(&html).is_empty() {
                    for img in imgs {
                        state.push_to_container(
                            blocks,
                            ContentBlock::Image {
                                alt: img.alt,
                                src: img.src,
                                title: img.title,
                                width: img.width,
                                height: img.height,
                            },
                        );
                    }
                } else if let Some(paragraph) = html_paragraph(&html) {
                    state.push_to_container(blocks, paragraph);
                }
            } else if let Some(paragraph) = html_paragraph(&html) {
                state.push_to_container(blocks, paragraph);
            }
        }
        // A list inside a blockquote is written back into the buffer as
        // markdown, the same as the fenced blocks above. Flushing it to
        // `blocks` instead put an item-less list ahead of the quote and left
        // the items' text bare in the quote's content, with no markers and no
        // line breaks, so `> - one` `> - two` came back as "onetwo".
        Event::Start(Tag::List(start_number)) if state.in_blockquote => {
            state.open_quoted_list(start_number, state.current_line);
        }
        Event::End(TagEnd::List(_)) if state.in_blockquote => {
            state.close_quoted_list();
        }
        Event::Start(Tag::Item) if state.in_blockquote => {
            state.open_quoted_item(state.current_line);
        }
        Event::End(TagEnd::Item) if state.in_blockquote => {
            state.close_quoted_item();
        }
        // A checkbox past the limit has no item of its own to mark.
        Event::TaskListMarker(_) if state.in_blockquote && state.quoted_list_overflow > 0 => {}
        Event::TaskListMarker(checked) if state.in_blockquote => {
            state
                .blockquote_buffer
                .push_str(if checked { "[x] " } else { "[ ] " });
        }
        // Past `MAX_LIST_DEPTH` a list opens no level of its own. Its items'
        // text and blocks fold into the deepest item kept, which is still
        // open around them, so nothing is lost but the nesting.
        Event::Start(Tag::List(_))
            if state.list_overflow > 0 || state.list_stack.len() >= MAX_LIST_DEPTH =>
        {
            state.list_overflow += 1;
        }
        Event::End(TagEnd::List(_)) if state.list_overflow > 0 => {
            state.list_overflow -= 1;
        }
        Event::Start(Tag::Item) if state.list_overflow > 0 => {
            // Kept apart from the text before it, the way a line break would.
            if !state.paragraph_buffer.is_empty() {
                state.add_inline_text(" ");
            }
        }
        Event::End(TagEnd::Item) | Event::TaskListMarker(_) if state.list_overflow > 0 => {}
        Event::Start(Tag::List(start_number)) => {
            state.list_stack.push(ListFrame {
                ordered: start_number.is_some(),
                start: start_number,
                items: Vec::new(),
            });
        }
        Event::End(TagEnd::List(_)) => {
            state.close_list(blocks);
        }
        Event::Start(Tag::Item) => {
            // Whatever the enclosing item (or the top-level document) had
            // pending has to survive this item's own accumulation: a tight
            // outer item's text is sitting in `paragraph_buffer` right now,
            // and starting this item fresh must not overwrite it.
            state.item_stack.push(ItemFrame {
                checked: None,
                blocks: Vec::new(),
                start_line: state.current_line,
                saved_paragraph_buffer: std::mem::take(&mut state.paragraph_buffer),
                saved_inline_buffer: std::mem::take(&mut state.inline_buffer),
                saved_in_paragraph: state.in_paragraph,
            });
            state.in_paragraph = false;
        }
        Event::End(TagEnd::Item) => {
            let Some(frame) = state.item_stack.pop() else {
                return;
            };
            let mut remaining_blocks = frame.blocks;
            // Only a leading paragraph is taken out, and it is moved rather
            // than cloned: cloning `first()` to look at it deep-copied a
            // nested list's whole subtree at every level it was nested in.
            let (content, mut inline) = if !state.paragraph_buffer.is_empty() {
                (
                    std::mem::take(&mut state.paragraph_buffer),
                    std::mem::take(&mut state.inline_buffer),
                )
            } else if matches!(
                remaining_blocks.first(),
                Some(ContentBlock::Paragraph { .. })
            ) {
                match remaining_blocks.remove(0) {
                    ContentBlock::Paragraph { content, inline } => (content, inline),
                    _ => (String::new(), Vec::new()),
                }
            } else {
                (String::new(), Vec::new())
            };

            // Collect inline elements from all nested blocks (paragraphs, lists, etc.)
            collect_inline_elements(&remaining_blocks, &mut inline);

            let item = ListItem::new(frame.checked, content, inline, remaining_blocks);
            if let Some(list) = state.list_stack.last_mut() {
                list.items.push(item);
            }

            // Hand the enclosing item's own pending text back so it can keep
            // accumulating, the same as it would have if this item had never
            // opened.
            state.paragraph_buffer = frame.saved_paragraph_buffer;
            state.inline_buffer = frame.saved_inline_buffer;
            state.in_paragraph = frame.saved_in_paragraph;
        }
        Event::TaskListMarker(checked) => {
            if let Some(item) = state.item_stack.last_mut() {
                item.checked = Some(checked);
            }
        }
        Event::Start(Tag::BlockQuote(_)) => {
            // Anchor on the outermost quote only. A nested quote accumulates
            // into the same buffer, so re-anchoring here would measure the
            // buffer's height from the inner quote's line and leave every sync
            // below it a no-op, which ran the nested quote's paragraph onto the
            // outer quote's line.
            if !state.in_blockquote {
                state.blockquote_start_line = state.current_line;
            }
            state.in_blockquote = true;
            state.blockquote_depth += 1;
        }
        // A nested quote's end is not the buffer's. Flushing here closed the
        // outer quote with it: the rest of the outer quote came back as
        // top-level blocks, and the ends of any quoted item and list still
        // open around the nested quote reached the main tree as if they were
        // its own, closing a real list early and losing the items after it.
        Event::End(TagEnd::BlockQuote(_)) if state.blockquote_depth > 1 => {
            state.blockquote_depth -= 1;
        }
        Event::End(TagEnd::BlockQuote(_)) => {
            state.blockquote_depth = 0;
            // A quote inside a list item is one of that item's blocks. Sending
            // it to the top-level `blocks` put it ahead of the list it was
            // written in, since the list itself only lands there when it
            // closes, and left the item with no trace of it.
            if let Some(quote) = state.take_blockquote() {
                state.push_to_container(blocks, quote);
            }
            // `flush_blockquote` only resets the flag when it had something to
            // emit, so a quote that produced no text (`>` on a line by itself)
            // left it set and every block after it was swallowed into a quote
            // that had already closed.
            state.in_blockquote = false;
            state.quoted_lists.clear();
            state.quoted_list_overflow = 0;
            state.quoted_item_indents.clear();
        }
        Event::Start(Tag::Table(alignments)) => {
            // A tight item's text is still pending when a table opens right
            // under it, and the table's cells collect in the same buffer.
            // It becomes the item's first block, where closing the item
            // looks for its text.
            if !state.in_blockquote
                && !state.paragraph_buffer.is_empty()
                && let Some(item) = state.item_stack.last_mut()
            {
                item.blocks.push(ContentBlock::Paragraph {
                    content: std::mem::take(&mut state.paragraph_buffer),
                    inline: std::mem::take(&mut state.inline_buffer),
                });
            }
            state.in_table = true;
            state.table_alignments = alignments
                .iter()
                .map(|a| match a {
                    CmarkAlignment::Left => TableAlignment::Left,
                    CmarkAlignment::Center => TableAlignment::Center,
                    CmarkAlignment::Right => TableAlignment::Right,
                    CmarkAlignment::None => TableAlignment::None,
                })
                .collect();
        }
        Event::End(TagEnd::Table) => {
            if state.in_blockquote {
                state.write_quoted_table();
            } else {
                state.flush_table(blocks);
            }
        }
        Event::Start(Tag::TableHead) => {}
        Event::End(TagEnd::TableHead) => {
            state.table_headers = state.current_row.clone();
            state.current_row.clear();
        }
        Event::Start(Tag::TableRow) => {}
        Event::End(TagEnd::TableRow) => {
            state.table_rows.push(state.current_row.clone());
            state.current_row.clear();
        }
        Event::Start(Tag::TableCell) => {
            state.paragraph_buffer.clear();
            state.inline_buffer.clear();
        }
        Event::End(TagEnd::TableCell) => {
            // A table in a quote is written back out for the quote's
            // re-parse, which needs the cell's Markdown whatever the cells
            // of the result hold.
            let cell = match state.context.cells {
                Cells::Text if !state.in_blockquote => state
                    .inline_buffer
                    .iter()
                    .map(InlineElement::to_plain_text)
                    .collect(),
                _ => state.paragraph_buffer.clone(),
            };
            state.current_row.push(cell);
            state.paragraph_buffer.clear();
            state.inline_buffer.clear();
        }
        Event::Start(Tag::FootnoteDefinition(label)) => {
            state.flush_paragraph(blocks);
            state.footnote_stack.push(FootnoteFrame {
                label: label.to_string(),
                blocks: Vec::new(),
                saved_paragraph_buffer: std::mem::take(&mut state.paragraph_buffer),
                saved_inline_buffer: std::mem::take(&mut state.inline_buffer),
                saved_in_paragraph: state.in_paragraph,
            });
            state.in_paragraph = false;
        }
        Event::End(TagEnd::FootnoteDefinition) => {
            state.flush_paragraph(blocks);
            if let Some(frame) = state.footnote_stack.pop() {
                state.paragraph_buffer = frame.saved_paragraph_buffer;
                state.inline_buffer = frame.saved_inline_buffer;
                state.in_paragraph = frame.saved_in_paragraph;
                state.push_to_container(
                    blocks,
                    ContentBlock::FootnoteDefinition {
                        label: frame.label,
                        blocks: frame.blocks,
                    },
                );
            }
        }
        Event::FootnoteReference(label) => {
            let label = label.to_string();
            if state.in_blockquote && !state.in_table {
                state.blockquote_buffer.push_str("[^");
                state.blockquote_buffer.push_str(&label);
                state.blockquote_buffer.push(']');
            } else if state.in_heading {
                state
                    .heading_inline
                    .push(InlineElement::FootnoteReference { label });
            } else {
                state
                    .inline_buffer
                    .push(InlineElement::FootnoteReference { label });
            }
        }
        Event::Start(Tag::DefinitionList) => {
            state.flush_paragraph(blocks);
            state.def_list_stack.push(DefListFrame {
                items: Vec::new(),
                current_term: None,
                current_defs: Vec::new(),
                in_title: false,
                in_def: false,
                def_blocks: Vec::new(),
                saved_paragraph_buffer: std::mem::take(&mut state.paragraph_buffer),
                saved_inline_buffer: std::mem::take(&mut state.inline_buffer),
                saved_in_paragraph: state.in_paragraph,
            });
            state.in_paragraph = false;
        }
        Event::End(TagEnd::DefinitionList) => {
            if let Some(mut frame) = state.def_list_stack.pop() {
                if let Some((term, inline)) = frame.current_term.take() {
                    frame.items.push(DefinitionListItem::new(
                        term,
                        inline,
                        std::mem::take(&mut frame.current_defs),
                    ));
                }
                state.paragraph_buffer = frame.saved_paragraph_buffer;
                state.inline_buffer = frame.saved_inline_buffer;
                state.in_paragraph = frame.saved_in_paragraph;
                if !frame.items.is_empty() {
                    state.push_to_container(
                        blocks,
                        ContentBlock::DefinitionList { items: frame.items },
                    );
                }
            }
        }
        Event::Start(Tag::DefinitionListTitle) => {
            if let Some(frame) = state.def_list_stack.last_mut() {
                if let Some((term, inline)) = frame.current_term.take() {
                    frame.items.push(DefinitionListItem::new(
                        term,
                        inline,
                        std::mem::take(&mut frame.current_defs),
                    ));
                }
                frame.in_title = true;
                frame.in_def = false;
            }
            state.paragraph_buffer.clear();
            state.inline_buffer.clear();
        }
        Event::End(TagEnd::DefinitionListTitle) => {
            let term = std::mem::take(&mut state.paragraph_buffer);
            let inline = std::mem::take(&mut state.inline_buffer);
            if let Some(frame) = state.def_list_stack.last_mut() {
                frame.in_title = false;
                frame.current_term = Some((term, inline));
            }
        }
        Event::Start(Tag::DefinitionListDefinition) => {
            if let Some(frame) = state.def_list_stack.last_mut() {
                frame.in_title = false;
                frame.in_def = true;
                frame.def_blocks.clear();
            }
            state.paragraph_buffer.clear();
            state.inline_buffer.clear();
        }
        Event::End(TagEnd::DefinitionListDefinition) => {
            state.flush_paragraph(blocks);
            if !state.paragraph_buffer.is_empty() {
                let block = ContentBlock::Paragraph {
                    content: std::mem::take(&mut state.paragraph_buffer),
                    inline: std::mem::take(&mut state.inline_buffer),
                };
                if let Some(frame) = state.def_list_stack.last_mut() {
                    frame.def_blocks.push(block);
                }
            }
            if let Some(frame) = state.def_list_stack.last_mut() {
                frame.in_def = false;
                let def_blocks = std::mem::take(&mut frame.def_blocks);
                if !def_blocks.is_empty() {
                    frame.current_defs.push(def_blocks);
                }
            }
        }
        Event::InlineMath(tex) => {
            let value = tex.to_string();
            if state.in_blockquote && !state.in_table {
                state.blockquote_buffer.push('$');
                state.blockquote_buffer.push_str(&value);
                state.blockquote_buffer.push('$');
            } else if state.in_link || state.in_image {
                state.link_text.push_str(&value);
            } else {
                let el = InlineElement::Math {
                    value: value.clone(),
                    display: false,
                };
                state.push_inline(el, &format!("${value}$"), &value);
            }
        }
        Event::DisplayMath(tex) => {
            let value = tex.to_string();
            if state.in_blockquote && !state.in_table {
                state.blockquote_buffer.push_str("$$");
                state.blockquote_buffer.push_str(&value);
                state.blockquote_buffer.push_str("$$");
            } else if state.in_heading
                || state.in_table
                || !state.item_stack.is_empty()
                || !state.paragraph_buffer.is_empty()
            {
                let el = InlineElement::Math {
                    value: value.clone(),
                    display: true,
                };
                state.push_inline(el, &format!("$${value}$$"), &value);
            } else {
                state.flush_paragraph(blocks);
                state.push_to_container(
                    blocks,
                    ContentBlock::Math {
                        content: value,
                        display: true,
                    },
                );
            }
        }
        Event::Start(Tag::Superscript) => {
            state.in_superscript = true;
        }
        Event::End(TagEnd::Superscript) => {
            state.in_superscript = false;
        }
        Event::Start(Tag::Subscript) => {
            state.in_subscript = true;
        }
        Event::End(TagEnd::Subscript) => {
            state.in_subscript = false;
        }
        Event::InlineHtml(html) => {
            if state.context.dialect.features().html_img {
                let imgs = crate::html_img::find_html_imgs(&html);
                if !imgs.is_empty() {
                    if state.in_blockquote && !state.in_table {
                        state.blockquote_buffer.push_str(&html);
                    } else {
                        for img in imgs {
                            if state.in_heading
                                || state.in_paragraph
                                || state.in_table
                                || !state.item_stack.is_empty()
                            {
                                let element = InlineElement::Image {
                                    alt: img.alt.clone(),
                                    src: img.src.clone(),
                                    title: img.title.clone(),
                                    line_offset: state.item_line_offset(),
                                    width: img.width,
                                    height: img.height,
                                };
                                let source = &html[img.range.clone()];
                                state.push_inline(element, source, "");
                            } else {
                                state.flush_paragraph(blocks);
                                state.push_to_container(
                                    blocks,
                                    ContentBlock::Image {
                                        alt: img.alt,
                                        src: img.src,
                                        title: img.title,
                                        width: img.width,
                                        height: img.height,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
        Event::Start(Tag::Strong) => {
            state.in_strong = true;
        }
        Event::End(TagEnd::Strong) => {
            state.in_strong = false;
        }
        Event::Start(Tag::Emphasis) => {
            state.in_emphasis = true;
        }
        Event::End(TagEnd::Emphasis) => {
            state.in_emphasis = false;
        }
        Event::Start(Tag::Strikethrough) => {
            state.in_strikethrough = true;
        }
        Event::End(TagEnd::Strikethrough) => {
            state.in_strikethrough = false;
        }
        Event::Code(text) => {
            if state.in_image || state.in_link {
                state.link_text.push_str(&text);
            } else if state.in_heading {
                state.heading_buffer.push_str(&text);
                state.heading_inline.push(InlineElement::Code {
                    value: text.to_string(),
                });
            } else if state.in_blockquote && !state.in_table {
                // Re-emit with delimiters so the buffer is re-parseable as inline code
                state.blockquote_buffer.push('`');
                state.blockquote_buffer.push_str(&text);
                state.blockquote_buffer.push('`');
            } else if state.in_table {
                // Re-emit with delimiters so table cell strings carry inline code markers
                state.paragraph_buffer.push('`');
                state.paragraph_buffer.push_str(&text);
                state.paragraph_buffer.push('`');
                state.inline_buffer.push(InlineElement::Code {
                    value: text.to_string(),
                });
            } else {
                state.in_code_inline = true;
                state.add_inline_text(&text);
                state.in_code_inline = false;
            }
        }
        Event::Start(Tag::Link { dest_url, .. }) => {
            state.in_link = true;
            state.link_url = dest_url.to_string();
            state.link_text.clear();
        }
        Event::End(TagEnd::Link) => {
            state.in_link = false;

            // Same as images: inside a quote only the buffer reaches the
            // re-parse, so the destination has to be written back out. A link
            // wrapping an image re-emits the image as its label, which is the
            // one case where `link_text` is not the whole story. A link in a
            // table cell goes into the cell like any, and the table is
            // written out whole when it ends.
            if state.in_blockquote && !state.in_table {
                let label = if state.image_in_link {
                    format_image(&state.link_text, &state.link_url, None)
                } else {
                    state.link_text.clone()
                };
                let url = if state.image_in_link {
                    state.saved_link_url.clone()
                } else {
                    state.link_url.clone()
                };
                state
                    .blockquote_buffer
                    .push_str(&format!("[{label}]({url})"));
                state.link_text.clear();
                state.link_url.clear();
                state.saved_link_url.clear();
                state.image_in_link = false;
                return;
            }

            let line_offset = state.item_line_offset();

            // A linked image carries the image's own destination in `link_url`
            // by this point, so the wrapper reads its href from `saved_link_url`.
            let url = if state.image_in_link {
                state.saved_link_url.clone()
            } else {
                state.link_url.clone()
            };
            let element = InlineElement::Link {
                text: if state.image_in_link && matches!(state.context.cells, Cells::Text) {
                    String::new()
                } else {
                    state.link_text.clone()
                },
                url: url.clone(),
                title: None,
                line_offset,
            };
            let source = format!("[{}]({})", state.link_text, url);
            // A link renders as its label, except when its label is an image,
            // which renders as nothing.
            let rendered = if state.image_in_link {
                String::new()
            } else {
                state.link_text.clone()
            };
            state.push_inline(element, &source, &rendered);

            state.link_text.clear();
            state.link_url.clear();
            state.saved_link_url.clear();
            state.image_in_link = false;
        }
        Event::Start(Tag::Image {
            dest_url, title, ..
        }) => {
            if state.in_link {
                state.image_in_link = true;
                state.saved_link_url = state.link_url.clone();
            }
            state.in_image = true;
            state.link_url = dest_url.to_string();
            state.link_text.clear();
            // NOT `paragraph_buffer`: text already collected for the enclosing
            // paragraph has to survive an image appearing partway through it.
            state.image_title = title.to_string();
        }
        Event::End(TagEnd::Image) => {
            state.in_image = false;

            let title = if state.image_title.is_empty() {
                None
            } else {
                Some(std::mem::take(&mut state.image_title))
            };

            let line_offset = state.item_line_offset();

            // Inside a quote the buffer is the only thing that survives to the
            // re-parse, so re-emit the whole element rather than the alt alone.
            // A linked image writes nothing here; `TagEnd::Link` emits the
            // wrapper with this image nested inside it.
            if state.in_blockquote && !state.in_table && !state.image_in_link {
                state.blockquote_buffer.push_str(&format_image(
                    &state.link_text,
                    &state.link_url,
                    title.as_deref(),
                ));
                state.link_text.clear();
                state.link_url.clear();
                return;
            }

            if state.image_in_link {
                let element = InlineElement::Image {
                    alt: state.link_text.clone(),
                    src: state.link_url.clone(),
                    title,
                    line_offset,
                    width: None,
                    height: None,
                };
                state.inline_elements().push(element);
                return;
            }

            if state.in_heading
                || state.in_paragraph
                || state.in_table
                || !state.item_stack.is_empty()
            {
                let element = InlineElement::Image {
                    alt: state.link_text.clone(),
                    src: state.link_url.clone(),
                    title,
                    line_offset,
                    width: None,
                    height: None,
                };
                // Append the image's source spelling to whatever the container
                // has so far, rather than replacing it. An image renders as
                // itself and contributes no text, so a heading gets nothing.
                let source = format!("![{}]({})", state.link_text, state.link_url);
                state.push_inline(element, &source, "");
            } else {
                state.flush_paragraph(blocks);
                blocks.push(ContentBlock::Image {
                    alt: state.link_text.clone(),
                    src: state.link_url.clone(),
                    title,
                    width: None,
                    height: None,
                });
                state.paragraph_buffer.clear();
            }

            state.link_text.clear();
            state.link_url.clear();
        }
        Event::Text(text) => {
            if state.in_code {
                state.code_buffer.push_str(&text);
            } else if state.in_blockquote && !state.in_table && (state.in_image || state.in_link) {
                // An image's alt or a link's label, which is only half of the
                // element. Held here so the end tag can re-emit the whole
                // `![alt](src)` / `[text](url)` into the buffer. Appending it
                // straight to `blockquote_buffer` is what dropped every
                // destination inside a quote: the re-parse saw bare text.
                state.link_text.push_str(&text);
            } else if state.in_blockquote && !state.in_table {
                state.push_quoted_text(&text);
            } else if state.in_heading && (state.in_image || state.in_link) {
                // An image's alt or a link's label inside a heading. Held for
                // the end tag like everywhere else, because letting it fall
                // into `heading_buffer` is what made `# Title ![h](h.png)`
                // read as "Title h" with the image reporting an empty alt.
                state.link_text.push_str(&text);
            } else if state.in_heading {
                state.heading_buffer.push_str(&text);
                let element = if state.in_code_inline {
                    InlineElement::Code {
                        value: text.to_string(),
                    }
                } else if state.in_strong {
                    InlineElement::Strong {
                        value: text.to_string(),
                    }
                } else if state.in_emphasis {
                    InlineElement::Emphasis {
                        value: text.to_string(),
                    }
                } else {
                    InlineElement::Text {
                        value: text.to_string(),
                    }
                };
                state.heading_inline.push(element);
            } else if state.in_link || state.in_image {
                state.link_text.push_str(&text);
            } else if state.in_code_inline {
                state.add_inline_text(&text);
            } else {
                state.push_inline_with_extensions(&text);
            }
        }
        // A break inside a blockquote separates two source lines, and the
        // blockquote is reconstructed from raw text, so the break has to reach
        // that buffer. Sending it to `paragraph_buffer` instead is what joined
        // `> a` and `> b` into "ab" and left a stray whitespace-only paragraph
        // beside the blockquote. This arm must precede the `in_paragraph` ones,
        // since pulldown-cmark opens a paragraph inside the quote too.
        Event::SoftBreak | Event::HardBreak if state.in_blockquote => {
            state.blockquote_buffer.push('\n');
        }
        Event::SoftBreak if state.in_paragraph => {
            state.paragraph_buffer.push(' ');
            state.inline_buffer.push(InlineElement::Text {
                value: " ".to_string(),
            });
        }
        Event::HardBreak if state.in_paragraph => {
            state.paragraph_buffer.push('\n');
            state.inline_buffer.push(InlineElement::HardBreak);
        }
        Event::HardBreak if !state.item_stack.is_empty() => {
            if state.in_link || state.in_image {
                state.link_text.push('\n');
            } else {
                state.paragraph_buffer.push('\n');
                state.inline_buffer.push(InlineElement::HardBreak);
            }
        }
        // A setext heading can span lines, and its lines are one heading.
        Event::SoftBreak | Event::HardBreak if state.in_heading => {
            if state.in_image || state.in_link {
                state.link_text.push(' ');
            } else {
                state.heading_buffer.push(' ');
                state.heading_inline.push(InlineElement::Text {
                    value: " ".to_string(),
                });
            }
        }
        // A tight list item's text is not in a paragraph, so the arm above
        // never saw its line breaks and `- first line` / `  continued` read
        // as `first linecontinued`.
        Event::SoftBreak if !state.item_stack.is_empty() => {
            if state.in_link || state.in_image {
                state.link_text.push(' ');
            } else {
                state.add_inline_text(" ");
            }
        }
        Event::Rule => {
            state.flush_paragraph(blocks);
            blocks.push(ContentBlock::HorizontalRule);
        }
        Event::Start(Tag::Heading { level, .. }) => {
            state.flush_paragraph(blocks);
            state.in_heading = true;
            state.heading_level = Some(level as usize);
            state.heading_buffer.clear();
            state.heading_inline.clear();
        }
        Event::End(TagEnd::Heading(_)) => {
            // A banner heading is all image and no text. Requiring text was
            // safe only while an image's markup counted as text; now that it
            // does not, that rule would delete the block outright.
            if state.in_heading
                && !(state.heading_buffer.is_empty() && state.heading_inline.is_empty())
                && let Some(level) = state.heading_level
            {
                let content = normalize_heading_text(&state.heading_buffer);
                let slug = slugify(&content);
                blocks.push(ContentBlock::Heading {
                    level,
                    content,
                    inline: state.heading_inline.clone(),
                    // A heading with no text has no slug to offer, and one cut
                    // from its markup is worse than none.
                    anchor: state
                        .explicit_id
                        .take()
                        .or_else(|| (!slug.is_empty()).then_some(slug)),
                });
            }
            state.in_heading = false;
            state.heading_level = None;
            state.heading_buffer.clear();
            state.heading_inline.clear();
        }
        _ => {}
    }
}

// ============================================================================
// Slug generation
// ============================================================================

/// Generate URL-friendly slug from heading text.
/// A heading's text as a label: no leading or trailing space, and no doubled
/// run of whitespace where an element that renders as nothing was dropped out
/// from between two words.
fn normalize_heading_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A heading's anchor: lowercased, with whitespace as `-` and anything
/// else that isn't a letter or digit dropped.
pub fn slugify(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c
            } else if c.is_whitespace() || c == '-' {
                '-'
            } else {
                '\0'
            }
        })
        .filter(|&c| c != '\0')
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

// ============================================================================
// Helper functions
// ============================================================================

/// Recursively collect inline elements from content blocks.
///
/// This traverses nested structures (paragraphs, lists, blockquotes) to gather
/// all inline elements, enabling consumers to find links and other inline
/// content from nested list items.
fn collect_inline_elements(blocks: &[ContentBlock], output: &mut Vec<InlineElement>) {
    for block in blocks {
        match block {
            ContentBlock::Paragraph { inline, .. } | ContentBlock::Heading { inline, .. } => {
                output.extend(inline.iter().cloned());
            }
            // A list item's own `inline` is already this recursive collection
            // applied to it, gathered when the item itself was closed (see the
            // `Event::End(TagEnd::Item)` handler). Walking `item.blocks` here
            // too would gather a nested item's links twice.
            ContentBlock::List { items, .. } => {
                for item in items {
                    output.extend(item.inline.iter().cloned());
                }
            }
            ContentBlock::Blockquote { blocks, .. }
            | ContentBlock::Details { blocks, .. }
            | ContentBlock::Callout { blocks, .. }
            | ContentBlock::FootnoteDefinition { blocks, .. } => {
                collect_inline_elements(blocks, output);
            }
            ContentBlock::DefinitionList { items } => {
                for item in items {
                    output.extend(item.inline.iter().cloned());
                    for def in &item.definitions {
                        collect_inline_elements(def, output);
                    }
                }
            }
            _ => {}
        }
    }
}

// ============================================================================
// Public API
// ============================================================================

/// Parse markdown content into structured blocks.
///
/// This is the main entry point for block-level parsing. It handles:
/// - Wikilink preprocessing (converts `[[x]]` to markdown links)
/// - HTML details block extraction
/// - Full pulldown-cmark parsing with GFM extensions
///
/// Code is literal: a wikilink or a `<details>` tag in a code block or in
/// inline code is left as written. Any other HTML block with text in it
/// comes back as a paragraph, its HTML as the paragraph's `content` and
/// its text as the paragraph's one inline element. A table cell holds the
/// cell's Markdown.
///
/// # Example
///
/// ```
/// use turbovault_parser::parse_blocks;
/// use turbovault_core::ContentBlock;
///
/// let markdown = "# Hello World\n\nThis is a **paragraph** with *inline* formatting.";
///
/// let blocks = parse_blocks(markdown);
/// assert!(matches!(blocks[0], ContentBlock::Heading { level: 1, .. }));
/// ```
pub fn parse_blocks(markdown: &str) -> Vec<ContentBlock> {
    parse_blocks_from_line(markdown, 1)
}

/// Parse markdown content into structured blocks using an explicit [`MarkdownDialect`].
pub fn parse_blocks_with_dialect(markdown: &str, dialect: MarkdownDialect) -> Vec<ContentBlock> {
    parse_fragment(markdown, Context::document(1, dialect))
}

/// Byte offset at which each line of `text` begins.
fn line_start_offsets(text: &str) -> Vec<usize> {
    let mut starts = Vec::with_capacity(text.len() / 32 + 1);
    starts.push(0);
    starts.extend(text.match_indices('\n').map(|(index, _)| index + 1));
    starts
}

/// Index of the line containing `offset`, counting the first line as 0.
///
/// `starts` is sorted, so the search either lands on a line start or reports
/// the insertion point, in which case the offset falls inside the line before.
fn line_index_of(starts: &[usize], offset: usize) -> usize {
    match starts.binary_search(&offset) {
        Ok(index) => index,
        Err(index) => index.saturating_sub(1),
    }
}

/// Parse markdown content into structured blocks, starting from a specific line.
///
/// Use this when you need accurate line numbers for nested content.
pub fn parse_blocks_from_line(markdown: &str, start_line: usize) -> Vec<ContentBlock> {
    parse_fragment(
        markdown,
        Context::document(start_line, MarkdownDialect::Obsidian),
    )
}

/// Parse `markdown` into blocks in `context`: a document, or a fragment of
/// one (what a quote or a `<details>` block holds) that takes its line
/// numbers and its settings from the parse around it.
fn parse_fragment(markdown: &str, context: Context) -> Vec<ContentBlock> {
    visit_fragment(markdown, context, None)
}

fn visit_fragment(
    markdown: &str,
    context: Context,
    mut emit: Option<&mut dyn FnMut(ContentBlock)>,
) -> Vec<ContentBlock> {
    let start_line = context.start_line;
    let features = context.dialect.features();
    let options = features.block_options();
    // A byte order mark is not text, and a lone `\r` is a line ending:
    // left alone, the first hides a heading on the first line and the
    // second runs every line of the document into one. Neither changes
    // which line anything is on.
    let markdown = markdown
        .strip_prefix(crate::frontmatter::BYTE_ORDER_MARK)
        .unwrap_or(markdown);
    let markdown = &*crate::frontmatter::lone_cr_to_lf(markdown);
    let visible: Cow<'_, str> = if features.comments {
        crate::visible_body(markdown)
    } else {
        Cow::Borrowed(markdown)
    };

    // Pre-process wikilinks
    let preprocessed: Cow<'_, str> = if features.wikilinks || features.embeds {
        Cow::Owned(preprocess_wikilinks(&visible, options))
    } else {
        visible
    };

    // Pre-process links with spaces
    let preprocessed: Cow<'_, str> = if features.links_with_spaces {
        Cow::Owned(preprocess_links_with_spaces(&preprocessed, options))
    } else {
        preprocessed
    };

    // Extract MkDocs/Docusaurus/MyST/Quarto admonitions into slot comments.
    let (preprocessed, mut admonition_slots) =
        extract_admonitions(&preprocessed, context, features);

    // Extract details blocks
    let (processed_markdown, mut details_blocks) = extract_details_blocks(&preprocessed, context);

    // `into_offset_iter` carries each event's source span, which is the only
    // way a block learns where it sits.
    let line_starts = line_start_offsets(&processed_markdown);
    let parser = Parser::new_ext(&processed_markdown, options).into_offset_iter();
    let mut blocks = Vec::new();
    let mut state = BlockParserState::new(context);

    let mut heading_end = None;
    let mut nested_alt = 0;
    for (mut event, span) in parser {
        // The state owns open containers. Completed top-level blocks can
        // leave the parser before we consume the next event.
        if !blocks.is_empty()
            && let Some(emit) = emit.as_deref_mut()
        {
            blocks.drain(..).for_each(emit);
        }
        let line = |offset| {
            let after = details_blocks.partition_point(|d| d.end <= offset);
            let shift = if after == 0 {
                0
            } else {
                details_blocks[after - 1].extra_lines
            };
            start_line + line_index_of(&line_starts, offset).saturating_sub(shift)
        };
        state.current_line = line(span.start);
        state.current_end_line = line(span.end.saturating_sub(1));
        if matches!(event, Event::Html(_) | Event::InlineHtml(_)) {
            if let Ok(i) = details_blocks.binary_search_by_key(&span.start, |slot| slot.offset)
                && let Some(detail) = details_blocks[i].block.take()
            {
                state.push_to_container(&mut blocks, detail);
                continue;
            }
            if let Ok(i) = admonition_slots.binary_search_by_key(&span.start, |slot| slot.offset)
                && let Some(callout) = admonition_slots[i].block.take()
            {
                state.push_to_container(&mut blocks, callout);
                continue;
            }
        }
        if state.in_image {
            match event {
                Event::Start(Tag::Image { .. } | Tag::Link { .. }) => {
                    nested_alt += 1;
                    continue;
                }
                Event::End(TagEnd::Image | TagEnd::Link) if nested_alt > 0 => {
                    nested_alt -= 1;
                    continue;
                }
                _ => {}
            }
        }
        match &event {
            Event::Start(Tag::Heading { .. }) if features.heading_attributes => {
                let attrs = crate::engine::HeadingAttributes::of(&processed_markdown[span.clone()]);
                heading_end = attrs.as_ref().map(|a| span.start + a.text_end);
                state.explicit_id = attrs.and_then(|a| a.id);
            }
            Event::End(TagEnd::Heading(_)) => heading_end = None,
            Event::Text(text) if !state.in_code => {
                if let Some(end) = heading_end {
                    if span.start >= end {
                        continue;
                    }
                    if span.end > end && span.len() == text.len() {
                        event = Event::Text(processed_markdown[span.start..end].to_owned().into());
                    }
                }
            }
            _ => {}
        }
        process_event(event, &mut state, &mut blocks);
    }
    state.finalize(&mut blocks);
    if let Some(emit) = emit {
        blocks.drain(..).for_each(emit);
    }
    blocks
}

/// Extract plain text from markdown content.
///
/// Strips all markdown syntax, returning only text that would be
/// visible when rendered. This is useful for:
/// - **Search indexing**: Index only searchable text
/// - **Accessibility**: Screen reader text extraction
/// - **Word counts**: Accurate content word counts
/// - **Diffs**: Compare semantic content, not syntax
///
/// # Elements stripped
///
/// | Markdown | Plain Text |
/// |----------|------------|
/// | `[text](url)` | `text` |
/// | `![alt](url)` | `alt` |
/// | `[[Page]]` | `Page` |
/// | `[[Page\|Display]]` | `Display` |
/// | `**bold**` | `bold` |
/// | `*italic*` | `italic` |
/// | `` `code` `` | `code` |
/// | `~~strike~~` | `strike` |
/// | `# Heading` | `Heading` |
/// | `> quote` | (quote content) |
/// | Code fences | (content preserved) |
/// | A table | each row on a line, its cells' text tab-separated |
/// | `<div>text</div>` | `text` |
///
/// A list item is a line of its own, however deep it nests, and so is each
/// block inside a quote or a `<details>` block.
///
/// # Example
///
/// ```
/// use turbovault_parser::to_plain_text;
///
/// let plain = to_plain_text("[Overview](#overview) and **bold**");
/// assert_eq!(plain, "Overview and bold");
///
/// // Wikilinks are handled properly
/// let plain = to_plain_text("See [[Note]] and [[Other|display]]");
/// assert_eq!(plain, "See Note and display");
/// ```
pub fn to_plain_text(markdown: &str) -> String {
    let mut text = String::new();
    visit_plain_text(markdown, |part| text.push_str(part));
    text
}

/// Feed rendered text to a consumer one completed block at a time using
/// the default Obsidian dialect.
pub fn visit_plain_text(markdown: &str, emit: impl FnMut(&str)) {
    visit_plain_text_with_dialect(markdown, MarkdownDialect::Obsidian, emit);
}

/// Extract plain text from markdown content using an explicit [`MarkdownDialect`].
pub fn to_plain_text_with_dialect(markdown: &str, dialect: MarkdownDialect) -> String {
    let mut text = String::new();
    visit_plain_text_with_dialect(markdown, dialect, |part| text.push_str(part));
    text
}

/// Feed rendered text to a consumer one completed block at a time using an
/// explicit [`MarkdownDialect`].
pub fn visit_plain_text_with_dialect(
    markdown: &str,
    dialect: MarkdownDialect,
    mut emit: impl FnMut(&str),
) {
    let mut first = true;
    visit_fragment(
        markdown,
        Context {
            cells: Cells::Text,
            ..Context::document(1, dialect)
        },
        Some(&mut |block: ContentBlock| {
            if !first {
                emit("\n");
            }
            first = false;
            emit(&block.to_plain_text());
        }),
    );
}

/// Extract MkDocs (`!!!`/`???`/`???+`) and Docusaurus/MyST/Quarto (`:::`)
/// admonition blocks into placeholder HTML comment slots so their bodies
/// parse as nested `ContentBlock::Callout` blocks.
fn extract_admonitions<'a>(
    markdown: &'a str,
    context: Context,
    features: crate::dialect::DialectFeatures,
) -> (Cow<'a, str>, Vec<DetailSlot>) {
    if context.quote_depth >= MAX_QUOTE_DEPTH
        || (!features.admonitions_mkdocs && !features.admonitions_container)
        || (!markdown.contains("!!!") && !markdown.contains("???") && !markdown.contains(":::"))
    {
        return (Cow::Borrowed(markdown), Vec::new());
    }

    let lines: Vec<&str> = markdown.split_inclusive('\n').collect();
    let mut out = String::with_capacity(markdown.len());
    let mut slots = Vec::new();
    let mut in_fence: Option<u8> = None;
    let mut i = 0usize;
    let mut extra_lines = 0usize;

    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim_start_matches(' ');
        if let Some(ch) = trimmed.as_bytes().first().copied()
            && matches!(ch, b'`' | b'~')
            && trimmed.bytes().take_while(|&b| b == ch).count() >= 3
        {
            in_fence = match in_fence {
                Some(open) if open == ch => None,
                Some(open) => Some(open),
                None => Some(ch),
            };
            out.push_str(raw);
            i += 1;
            continue;
        }
        if in_fence.is_some() {
            out.push_str(raw);
            i += 1;
            continue;
        }

        // Container admonition: `:::note Title` ... `:::`
        if features.admonitions_container
            && let Some(after) = trimmed.strip_prefix(":::")
            && !after.trim().is_empty()
            && let Some((kind, title)) = parse_container_admonition_header(after.trim())
        {
            let mut body_lines = Vec::new();
            let mut j = i + 1;
            let mut closed = false;
            while j < lines.len() {
                if lines[j].trim() == ":::" {
                    closed = true;
                    break;
                }
                body_lines.push(lines[j]);
                j += 1;
            }
            if closed {
                let body = body_lines.concat();
                let body_trimmed = body.trim_end();
                let nested = if body_trimmed.is_empty() {
                    Vec::new()
                } else {
                    parse_fragment(
                        body_trimmed,
                        Context {
                            start_line: context.start_line + i + 1,
                            outer_item_line: None,
                            quote_depth: context.quote_depth + 1,
                            ..context
                        },
                    )
                };
                let block = ContentBlock::Callout {
                    callout_type: crate::engine::parse_callout_type(kind),
                    identifier: kind.to_string(),
                    title,
                    foldable: false,
                    initially_expanded: None,
                    metadata: None,
                    content: body_trimmed.to_string(),
                    blocks: nested,
                };
                let offset = out.len();
                out.push_str("<!--tv-adm-->\n");
                let consumed = (j - i) + 1;
                for _ in 1..consumed {
                    out.push('\n');
                }
                extra_lines += 0usize;
                slots.push(DetailSlot {
                    offset,
                    end: out.len(),
                    extra_lines,
                    block: Some(block),
                });
                i = j + 1;
                continue;
            }
        }

        // MkDocs admonition: `!!! note "Title"`, `??? note`, `???+ note`
        if features.admonitions_mkdocs
            && let Some((kind, foldable, expanded, title)) = parse_mkdocs_admonition_header(trimmed)
        {
            let mut body_lines = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j];
                let line_no_nl = l.trim_end_matches(['\r', '\n']);
                if line_no_nl.trim().is_empty() {
                    body_lines.push("\n");
                    j += 1;
                } else if let Some(stripped) = l.strip_prefix("    ") {
                    body_lines.push(stripped);
                    j += 1;
                } else if let Some(stripped) = l.strip_prefix('\t') {
                    body_lines.push(stripped);
                    j += 1;
                } else {
                    break;
                }
            }
            while body_lines.last().is_some_and(|l| l.trim().is_empty()) {
                body_lines.pop();
                j -= 1;
            }
            let body = body_lines.concat();
            let body_trimmed = body.trim_end();
            let nested = if body_trimmed.is_empty() {
                Vec::new()
            } else {
                parse_fragment(
                    body_trimmed,
                    Context {
                        start_line: context.start_line + i + 1,
                        outer_item_line: None,
                        quote_depth: context.quote_depth + 1,
                        ..context
                    },
                )
            };
            let block = ContentBlock::Callout {
                callout_type: crate::engine::parse_callout_type(kind),
                identifier: kind.to_string(),
                title,
                foldable,
                initially_expanded: expanded,
                metadata: None,
                content: body_trimmed.to_string(),
                blocks: nested,
            };
            let offset = out.len();
            out.push_str("<!--tv-adm-->\n");
            let consumed = j - i;
            for _ in 1..consumed {
                out.push('\n');
            }
            extra_lines += 0usize;
            slots.push(DetailSlot {
                offset,
                end: out.len(),
                extra_lines,
                block: Some(block),
            });
            i = j;
            continue;
        }

        out.push_str(raw);
        i += 1;
    }

    if slots.is_empty() {
        (Cow::Borrowed(markdown), Vec::new())
    } else {
        (Cow::Owned(out), slots)
    }
}

fn parse_container_admonition_header(rest: &str) -> Option<(&str, Option<String>)> {
    // Handles `:::note Title`, `::: note Title`, `:::{note} Title`
    let (kind, title_raw) = if let Some(braced) = rest.strip_prefix('{') {
        let close = braced.find('}')?;
        (&braced[..close], braced[close + 1..].trim())
    } else {
        let mut parts = rest.splitn(2, char::is_whitespace);
        let k = parts.next()?.trim();
        let t = parts.next().unwrap_or("").trim();
        (k, t)
    };
    if kind.is_empty()
        || !kind
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return None;
    }
    let title = (!title_raw.is_empty()).then(|| title_raw.trim_matches('"').to_string());
    Some((kind, title))
}

fn parse_mkdocs_admonition_header(
    line: &str,
) -> Option<(&str, bool, Option<bool>, Option<String>)> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (foldable, expanded, after) = if let Some(rest) = line.strip_prefix("???+") {
        (true, Some(true), rest)
    } else if let Some(rest) = line.strip_prefix("???") {
        (true, Some(false), rest)
    } else {
        let rest = line.strip_prefix("!!!")?;
        (false, None, rest)
    };
    let rest = after.strip_prefix([' ', '\t'])?.trim_start();
    let mut parts = rest.splitn(2, char::is_whitespace);
    let kind = parts.next()?;
    if kind.is_empty()
        || !kind
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return None;
    }
    let title_raw = parts.next().unwrap_or("").trim();
    let title = if title_raw.is_empty() {
        None
    } else {
        Some(title_raw.trim_matches('"').to_string())
    };
    Some((kind, foldable, expanded, title))
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// A tight item's text is not in a paragraph, and its line breaks were
    /// dropped, so a wrapped item ran its lines together.
    #[test]
    fn a_tight_list_item_keeps_the_space_at_its_line_breaks() {
        let blocks = parse_blocks("- first line\n  continued\n- next\n");
        let ContentBlock::List { items, .. } = &blocks[0] else {
            panic!("expected a list, got {blocks:?}");
        };
        assert_eq!(items[0].content, "first line continued");
        let text: String = items[0]
            .inline
            .iter()
            .map(|e| match e {
                InlineElement::Text { value } => value.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(text, "first line continued");
        assert_eq!(items[1].content, "next");
    }

    #[test]
    fn html_text_is_what_lies_outside_the_tags() {
        assert_eq!(
            html_text("<div align=\"center\">Roadmap</div>\n"),
            "Roadmap"
        );
        // A tag stands between words, wherever it is.
        assert_eq!(html_text("<td>one</td><td>two</td>"), "one two");
        assert_eq!(html_text("<p\n class=\"x\">a\n  b</p>"), "a b");
        // What a reader never sees is not text.
        assert_eq!(html_text("a <!-- hidden --> b <!-- unclosed"), "a b");
        assert_eq!(
            html_text("a<STYLE type=\"text/css\">p { x: y }</Style>b<script>let c;</script >d"),
            "a b d"
        );
        assert_eq!(html_text("a<script>never closed"), "a");
        // A tag that only starts like one of those is an ordinary tag.
        assert_eq!(html_text("<styled>kept</styled>"), "kept");
        // A `<` that opens no tag is text.
        assert_eq!(html_text("<b>a</b> < b"), "a < b");
        assert_eq!(html_text("<br>\n<hr/>"), "");
    }

    #[test]
    fn a_link_destination_is_bracketed_only_when_it_has_to_be() {
        assert_eq!(link_destination("wikilink:Note"), "wikilink:Note");
        assert_eq!(link_destination("wikilink:Note(1)"), "wikilink:Note(1)");
        assert_eq!(link_destination("wikilink:My Note"), "<wikilink:My Note>");
        assert_eq!(link_destination("wikilink:Smile :)"), "<wikilink:Smile :)>");
        assert_eq!(link_destination("wikilink:)("), "<wikilink:)(>");
        assert_eq!(link_destination("wikilink:a<b>"), "<wikilink:a\\<b\\>>");
        assert_eq!(link_destination(""), "<>");
    }

    /// The outermost blocks, each with the text between its tags.
    fn details(markdown: &str) -> Vec<&str> {
        details_spans(markdown)
            .into_iter()
            .map(|span| &markdown[span.inner])
            .collect()
    }

    #[test]
    fn details_tags_pair_the_way_html_nests() {
        assert_eq!(
            details("<details>a</details> <details open>b</details>"),
            ["a", "b"]
        );
        assert_eq!(
            details("<details>a<details>b</details>c</details>d"),
            ["a<details>b</details>c"]
        );
        // An opening tag that is never closed leaves the blocks after it alone.
        assert_eq!(details("<details>a<details>b</details>c"), ["b"]);
        assert_eq!(details("</details><details>a</details></details>"), ["a"]);
        // Not a details tag, and tags inside code.
        assert_eq!(details("<detailsx>a</details>"), Vec::<&str>::new());
        assert_eq!(details("<details a</details>"), Vec::<&str>::new());
        assert_eq!(
            details("`<details>` a </details>\n\n```\n<details>b</details>\n```\n"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn a_setext_heading_spanning_lines_is_one_spaced_heading() {
        let blocks = parse_blocks("Line one\nline two\n===\n");
        let ContentBlock::Heading { content, .. } = &blocks[0] else {
            panic!("expected a heading, got {blocks:?}");
        };
        assert_eq!(content, "Line one line two");
    }

    #[test]
    fn test_parse_paragraph() {
        let markdown = "This is a simple paragraph.";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        assert!(matches!(blocks[0], ContentBlock::Paragraph { .. }));
        if let ContentBlock::Paragraph { content, .. } = &blocks[0] {
            assert_eq!(content, "This is a simple paragraph.");
        }
    }

    #[test]
    fn test_parse_heading() {
        let markdown = "# Hello World";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Heading {
            level,
            content,
            anchor,
            ..
        } = &blocks[0]
        {
            assert_eq!(*level, 1);
            assert_eq!(content, "Hello World");
            assert_eq!(anchor.as_deref(), Some("hello-world"));
        } else {
            panic!("Expected Heading block");
        }
    }

    #[test]
    fn test_parse_code_block() {
        let markdown = "```rust\nfn main() {}\n```";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Code {
            language, content, ..
        } = &blocks[0]
        {
            assert_eq!(language.as_deref(), Some("rust"));
            assert_eq!(content, "fn main() {}");
        } else {
            panic!("Expected Code block");
        }
    }

    #[test]
    fn test_parse_unordered_list() {
        let markdown = "- Item 1\n- Item 2\n- Item 3";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::List { ordered, items, .. } = &blocks[0] {
            assert!(!ordered);
            assert_eq!(items.len(), 3);
            assert_eq!(items[0].content, "Item 1");
            assert_eq!(items[1].content, "Item 2");
            assert_eq!(items[2].content, "Item 3");
        } else {
            panic!("Expected List block");
        }
    }

    #[test]
    fn test_parse_ordered_list() {
        let markdown = "1. First\n2. Second\n3. Third";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::List { ordered, items, .. } = &blocks[0] {
            assert!(ordered);
            assert_eq!(items.len(), 3);
        } else {
            panic!("Expected List block");
        }
    }

    #[test]
    fn test_parse_task_list() {
        let markdown = "- [ ] Todo\n- [x] Done";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::List { items, .. } = &blocks[0] {
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].checked, Some(false));
            assert_eq!(items[0].content, "Todo");
            assert_eq!(items[1].checked, Some(true));
            assert_eq!(items[1].content, "Done");
        } else {
            panic!("Expected List block");
        }
    }

    #[test]
    fn test_parse_table() {
        let markdown = "| A | B |\n|---|---|\n| 1 | 2 |";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Table { headers, rows, .. } = &blocks[0] {
            assert_eq!(headers.len(), 2);
            assert_eq!(headers[0], "A");
            assert_eq!(headers[1], "B");
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0][0], "1");
            assert_eq!(rows[0][1], "2");
        } else {
            panic!("Expected Table block");
        }
    }

    #[test]
    fn test_parse_blockquote() {
        let markdown = "> This is a quote";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Blockquote { content, .. } = &blocks[0] {
            assert!(content.contains("This is a quote"));
        } else {
            panic!("Expected Blockquote block");
        }
    }

    #[test]
    fn test_parse_horizontal_rule() {
        let markdown = "Before\n\n---\n\nAfter";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 3);
        assert!(matches!(blocks[1], ContentBlock::HorizontalRule));
    }

    #[test]
    fn test_parse_inline_formatting() {
        let markdown = "This has **bold** and *italic* and `code`.";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Paragraph { inline, .. } = &blocks[0] {
            assert!(
                inline
                    .iter()
                    .any(|e| matches!(e, InlineElement::Strong { .. }))
            );
            assert!(
                inline
                    .iter()
                    .any(|e| matches!(e, InlineElement::Emphasis { .. }))
            );
            assert!(
                inline
                    .iter()
                    .any(|e| matches!(e, InlineElement::Code { .. }))
            );
        } else {
            panic!("Expected Paragraph block");
        }
    }

    #[test]
    fn test_parse_link() {
        let markdown = "See [example](https://example.com) for more.";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Paragraph { inline, .. } = &blocks[0] {
            let link = inline
                .iter()
                .find(|e| matches!(e, InlineElement::Link { .. }));
            assert!(link.is_some());
            if let Some(InlineElement::Link { text, url, .. }) = link {
                assert_eq!(text, "example");
                assert_eq!(url, "https://example.com");
            }
        } else {
            panic!("Expected Paragraph block");
        }
    }

    #[test]
    fn test_wikilink_preprocessing() {
        let markdown = "See [[Note]] and [[Other|display]] for info.";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Paragraph { inline, .. } = &blocks[0] {
            let links: Vec<_> = inline
                .iter()
                .filter(|e| matches!(e, InlineElement::Link { .. }))
                .collect();
            assert_eq!(links.len(), 2);

            if let InlineElement::Link { text, url, .. } = &links[0] {
                assert_eq!(text, "Note");
                assert_eq!(url, "wikilink:Note");
            }
            if let InlineElement::Link { text, url, .. } = &links[1] {
                assert_eq!(text, "display");
                assert_eq!(url, "wikilink:Other");
            }
        } else {
            panic!("Expected Paragraph block");
        }
    }

    /// A wikilink in code is text: it isn't rewritten into a link, in a
    /// fence or inline.
    #[test]
    fn test_wikilinks_in_code_stay_text() {
        let markdown = "```\n[[Note|alias]] and [a](my file.md)\n```\n\nRun `[[Code]]` here.\n";
        let blocks = parse_blocks(markdown);

        let ContentBlock::Code { content, .. } = &blocks[0] else {
            panic!("expected a code block: {blocks:?}");
        };
        assert_eq!(content, "[[Note|alias]] and [a](my file.md)");

        let ContentBlock::Paragraph { inline, .. } = &blocks[1] else {
            panic!("expected a paragraph: {blocks:?}");
        };
        assert!(
            inline
                .iter()
                .any(|e| matches!(e, InlineElement::Code { value } if value == "[[Code]]")),
            "{inline:?}"
        );
        assert!(
            !inline
                .iter()
                .any(|e| matches!(e, InlineElement::Link { .. })),
            "{inline:?}"
        );
    }

    #[test]
    fn test_list_with_nested_code() {
        let markdown = r#"1. First item
   ```rust
   code here
   ```

2. Second item"#;

        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::List { items, .. } = &blocks[0] {
            assert_eq!(items.len(), 2);
            assert!(!items[0].blocks.is_empty());
            assert!(matches!(items[0].blocks[0], ContentBlock::Code { .. }));
        } else {
            panic!("Expected List block");
        }
    }

    #[test]
    fn test_parse_image() {
        // Standalone image is wrapped in paragraph by pulldown-cmark
        let markdown = "![Alt text](image.png)";
        let blocks = parse_blocks(markdown);

        // pulldown-cmark wraps standalone images in paragraphs
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Paragraph { inline, .. } = &blocks[0] {
            let img = inline
                .iter()
                .find(|e| matches!(e, InlineElement::Image { .. }));
            assert!(img.is_some(), "Should have inline image");
        } else {
            panic!("Expected Paragraph block with inline image");
        }
    }

    #[test]
    fn test_parse_block_image() {
        // Image following other content becomes a block image
        let markdown = "Some text\n\n![Alt](image.png)";
        let blocks = parse_blocks(markdown);

        // First paragraph, then image (inline or block)
        assert!(blocks.len() >= 2);
    }

    #[test]
    fn test_parse_details_block() {
        let markdown = r#"<details>
<summary>Click to expand</summary>

Inner content here.

</details>"#;

        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Details {
            summary,
            blocks: inner,
            ..
        } = &blocks[0]
        {
            assert_eq!(summary, "Click to expand");
            assert!(!inner.is_empty());
        } else {
            panic!("Expected Details block");
        }
    }

    #[test]
    fn test_slugify() {
        assert_eq!(slugify("Hello World"), "hello-world");
        assert_eq!(slugify("API Reference"), "api-reference");
        assert_eq!(slugify("1. Getting Started"), "1-getting-started");
        assert_eq!(slugify("What's New?"), "whats-new");
    }

    #[test]
    fn test_strikethrough() {
        let markdown = "This is ~~deleted~~ text.";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Paragraph { inline, .. } = &blocks[0] {
            assert!(
                inline
                    .iter()
                    .any(|e| matches!(e, InlineElement::Strikethrough { .. }))
            );
        }
    }

    #[test]
    fn test_indented_code_blocks_in_list_items() {
        // Bug report: indented fenced code blocks in list items should be recognized
        // Per CommonMark spec, code blocks can be indented up to 3 spaces to be part of a list item
        let markdown = r#"## Installation

1. Install from crates.io:
   ```bash
   cargo install treemd
   ```

2. Or build from source:
   ```bash
   git clone https://github.com/example/repo
   cd repo
   cargo install --path .
   ```"#;

        let blocks = parse_blocks(markdown);

        // Should have: Heading, List
        assert_eq!(blocks.len(), 2, "Expected 2 blocks (heading + list)");
        assert!(
            matches!(blocks[0], ContentBlock::Heading { level: 2, .. }),
            "First block should be H2"
        );

        if let ContentBlock::List { ordered, items, .. } = &blocks[1] {
            assert!(ordered, "Should be an ordered list");
            assert_eq!(items.len(), 2, "Should have 2 list items");

            // First item should have code block in its nested blocks
            assert!(
                !items[0].blocks.is_empty(),
                "First item should have nested blocks"
            );
            assert!(
                matches!(items[0].blocks[0], ContentBlock::Code { .. }),
                "First item's nested block should be Code"
            );
            if let ContentBlock::Code {
                language, content, ..
            } = &items[0].blocks[0]
            {
                assert_eq!(language.as_deref(), Some("bash"));
                assert!(content.contains("cargo install treemd"));
            }

            // Second item should also have code block in its nested blocks
            assert!(
                !items[1].blocks.is_empty(),
                "Second item should have nested blocks"
            );
            assert!(
                matches!(items[1].blocks[0], ContentBlock::Code { .. }),
                "Second item's nested block should be Code"
            );
            if let ContentBlock::Code {
                language, content, ..
            } = &items[1].blocks[0]
            {
                assert_eq!(language.as_deref(), Some("bash"));
                assert!(content.contains("git clone"));
            }
        } else {
            panic!("Expected List block");
        }
    }

    // ========================================================================
    // to_plain_text tests
    // ========================================================================

    #[test]
    fn test_to_plain_text_simple_paragraph() {
        let markdown = "This is a simple paragraph.";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "This is a simple paragraph.");
    }

    #[test]
    fn test_to_plain_text_with_link() {
        let markdown = "[Overview](#overview) and more text";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "Overview and more text");
    }

    #[test]
    fn test_to_plain_text_with_bold_and_italic() {
        let markdown = "This has **bold** and *italic* text.";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "This has bold and italic text.");
    }

    #[test]
    fn test_to_plain_text_with_inline_code() {
        let markdown = "Use the `println!` macro.";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "Use the println! macro.");
    }

    #[test]
    fn test_to_plain_text_with_strikethrough() {
        let markdown = "This is ~~deleted~~ text.";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "This is deleted text.");
    }

    #[test]
    fn test_to_plain_text_wikilinks() {
        let markdown = "See [[Note]] and [[Other|display]] for info.";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "See Note and display for info.");
    }

    #[test]
    fn test_to_plain_text_heading() {
        let markdown = "# Hello World";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "Hello World");
    }

    #[test]
    fn test_to_plain_text_code_block() {
        let markdown = "```rust\nfn main() {}\n```";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "fn main() {}");
    }

    #[test]
    fn test_to_plain_text_list() {
        let markdown = "- Item 1\n- Item 2\n- Item 3";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "Item 1\nItem 2\nItem 3");
    }

    #[test]
    fn test_to_plain_text_table() {
        let markdown = "| A | B |\n|---|---|\n| 1 | 2 |";
        let plain = to_plain_text(markdown);
        // Table headers and rows separated by tabs
        assert!(plain.contains("A\tB"));
        assert!(plain.contains("1\t2"));
    }

    #[test]
    fn test_to_plain_text_blockquote() {
        let markdown = "> This is a quote";
        let plain = to_plain_text(markdown);
        assert!(plain.contains("This is a quote"));
    }

    #[test]
    fn test_to_plain_text_image() {
        let markdown = "![Alt text](image.png)";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "Alt text");
    }

    #[test]
    fn test_to_plain_text_horizontal_rule() {
        let markdown = "Before\n\n---\n\nAfter";
        let plain = to_plain_text(markdown);
        // Horizontal rules produce empty strings, paragraphs separated by newlines
        assert!(plain.contains("Before"));
        assert!(plain.contains("After"));
    }

    #[test]
    fn test_to_plain_text_complex_document() {
        let markdown = r#"# Document Title

This is a paragraph with **bold** and *italic* text.

- [Link One](#one)
- [Link Two](#two)
- [Link Three](#three)

See [[WikiNote]] for more info."#;

        let plain = to_plain_text(markdown);

        // Should contain heading text
        assert!(plain.contains("Document Title"));
        // Should contain paragraph with formatting stripped
        assert!(plain.contains("bold"));
        assert!(plain.contains("italic"));
        // Should contain link text, not URLs
        assert!(plain.contains("Link One"));
        assert!(plain.contains("Link Two"));
        // Should contain wikilink display text
        assert!(plain.contains("WikiNote"));
        // Should NOT contain URLs
        assert!(!plain.contains("#one"));
        assert!(!plain.contains("#two"));
    }

    #[test]
    fn test_to_plain_text_treemd_use_case() {
        // This test validates the original treemd use case:
        // searching in "[Overview](#overview)" should only match visible text "Overview"
        // not the hidden anchor "#overview"
        let markdown = "[Overview](#overview)";
        let plain = to_plain_text(markdown);
        assert_eq!(plain, "Overview");

        // The visible text "Overview" has 1 'O', while raw markdown has 2 'o's total
        // (capital O in "Overview" + lowercase o in "#overview")
        // Plain text extraction should only show the visible part
        let o_count = plain.chars().filter(|c| *c == 'o' || *c == 'O').count();
        assert_eq!(
            o_count, 1,
            "Should only count 'o' in visible text, not hidden anchor"
        );

        // More explicitly: the anchor URL should not be in plain text
        assert!(!plain.contains("#overview"));
        assert!(!plain.contains("overview")); // lowercase version from anchor
    }

    #[test]
    fn test_to_plain_text_nested_formatting() {
        // Test nested structures
        let markdown = "**[bold link](url)** and *[italic link](url2)*";
        let plain = to_plain_text(markdown);
        // The link text should be extracted
        assert!(plain.contains("bold link"));
        assert!(plain.contains("italic link"));
        // URLs should not appear
        assert!(!plain.contains("url"));
    }

    #[test]
    fn test_nested_list_item_inline_elements() {
        // Test that inline elements from nested list items are collected
        // into the parent item's inline field
        let markdown = r#"- [Features](#features)
  - [Interactive TUI](#interactive-tui)
  - [CLI Mode](#cli-mode)"#;

        let blocks = parse_blocks(markdown);
        assert_eq!(blocks.len(), 1);

        if let ContentBlock::List { items, .. } = &blocks[0] {
            assert_eq!(items.len(), 1, "Should have 1 top-level item");

            let item = &items[0];
            // The inline field should contain ALL links, including from nested items
            let links: Vec<_> = item
                .inline
                .iter()
                .filter_map(|e| {
                    if let InlineElement::Link { text, url, .. } = e {
                        Some((text.as_str(), url.as_str()))
                    } else {
                        None
                    }
                })
                .collect();

            assert_eq!(links.len(), 3, "Should have 3 links total");
            assert!(
                links.iter().any(|(text, _)| *text == "Features"),
                "Should have Features link"
            );
            assert!(
                links.iter().any(|(text, _)| *text == "Interactive TUI"),
                "Should have Interactive TUI link"
            );
            assert!(
                links.iter().any(|(text, _)| *text == "CLI Mode"),
                "Should have CLI Mode link"
            );
        } else {
            panic!("Expected List block");
        }
    }

    #[test]
    fn test_deeply_nested_list_inline_elements() {
        // Test deeply nested list items
        let markdown = r#"- Level 1 [link1](url1)
  - Level 2 [link2](url2)
    - Level 3 [link3](url3)"#;

        let blocks = parse_blocks(markdown);

        if let ContentBlock::List { items, .. } = &blocks[0] {
            let item = &items[0];
            let links: Vec<_> = item
                .inline
                .iter()
                .filter(|e| matches!(e, InlineElement::Link { .. }))
                .collect();

            assert_eq!(links.len(), 3, "Should collect all 3 nested links");
        } else {
            panic!("Expected List block");
        }
    }

    #[test]
    fn test_inline_element_line_offset() {
        // Test that line_offset is correctly tracked for nested list items
        let markdown = r#"- [Features](#features)
  - [Interactive TUI](#interactive-tui)
  - [CLI Mode](#cli-mode)"#;

        let blocks = parse_blocks(markdown);

        if let ContentBlock::List { items, .. } = &blocks[0] {
            let item = &items[0];
            let links: Vec<_> = item
                .inline
                .iter()
                .filter_map(|e| {
                    if let InlineElement::Link {
                        text, line_offset, ..
                    } = e
                    {
                        Some((text.as_str(), *line_offset))
                    } else {
                        None
                    }
                })
                .collect();

            assert_eq!(links.len(), 3);

            // Features is on line 0 (first line of the item)
            let features = links.iter().find(|(t, _)| *t == "Features").unwrap();
            assert_eq!(features.1, Some(0), "Features should be on line 0");

            // Interactive TUI is on line 1 (after first newline)
            let tui = links.iter().find(|(t, _)| *t == "Interactive TUI").unwrap();
            assert_eq!(tui.1, Some(1), "Interactive TUI should be on line 1");

            // CLI Mode is on line 2 (after second newline)
            let cli = links.iter().find(|(t, _)| *t == "CLI Mode").unwrap();
            assert_eq!(cli.1, Some(2), "CLI Mode should be on line 2");
        } else {
            panic!("Expected List block");
        }
    }

    #[test]
    fn test_line_offset_not_set_outside_lists() {
        // line_offset should be None for links outside of list items
        let markdown = "See [example](url) for more.";
        let blocks = parse_blocks(markdown);

        if let ContentBlock::Paragraph { inline, .. } = &blocks[0] {
            let link = inline
                .iter()
                .find(|e| matches!(e, InlineElement::Link { .. }));
            if let Some(InlineElement::Link { line_offset, .. }) = link {
                assert_eq!(
                    *line_offset, None,
                    "line_offset should be None outside lists"
                );
            }
        } else {
            panic!("Expected Paragraph block");
        }
    }

    // Regression tests for PR #15: inline code in headings/blockquotes/tables
    // previously leaked into the following paragraph's buffers.

    #[test]
    fn test_inline_code_in_heading_does_not_leak() {
        let markdown = "# Use `foo()` carefully\n\nThis is the body.";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 2);

        let ContentBlock::Heading {
            content, inline, ..
        } = &blocks[0]
        else {
            panic!("Expected Heading block, got {:?}", blocks[0]);
        };
        assert_eq!(content, "Use foo() carefully");
        assert!(
            inline
                .iter()
                .any(|e| matches!(e, InlineElement::Code { value } if value == "foo()")),
            "heading inline elements should include the Code element"
        );

        let ContentBlock::Paragraph { content, .. } = &blocks[1] else {
            panic!("Expected Paragraph block, got {:?}", blocks[1]);
        };
        assert_eq!(
            content, "This is the body.",
            "inline code from heading must not leak into the following paragraph"
        );
    }

    #[test]
    fn test_inline_code_in_blockquote_preserved() {
        let markdown = "> Run `cargo test` before committing";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        let ContentBlock::Blockquote { content, .. } = &blocks[0] else {
            panic!("Expected Blockquote block, got {:?}", blocks[0]);
        };
        assert!(
            content.contains("`cargo test`"),
            "blockquote content should preserve inline code with backticks, got: {content:?}"
        );
    }

    #[test]
    fn test_inline_code_in_table_cell_preserved() {
        let markdown = "| Command | Effect |\n|---|---|\n| `ls` | list files |";
        let blocks = parse_blocks(markdown);

        assert_eq!(blocks.len(), 1);
        let ContentBlock::Table { rows, .. } = &blocks[0] else {
            panic!("Expected Table block, got {:?}", blocks[0]);
        };
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0][0].contains("`ls`"),
            "table cell should preserve inline code with backticks, got: {:?}",
            rows[0][0]
        );
        assert_eq!(rows[0][1], "list files");
    }

    /// An empty fence was never closed: the paragraph after it went into
    /// the next code block's text and disappeared as a paragraph.
    #[test]
    fn an_empty_fence_closes() {
        for markdown in [
            "```\n```\n\ntext\n\n```py\nreal\n```\n",
            "~~~\n~~~\n\ntext\n\n~~~py\nreal\n~~~\n",
            "- item\n\n  ```\n  ```\n\ntext\n\n```py\nreal\n```\n",
        ] {
            let blocks = parse_blocks(markdown);
            let codes: Vec<&str> = blocks
                .iter()
                .flat_map(|block| match block {
                    ContentBlock::Code { content, .. } => vec![content.as_str()],
                    ContentBlock::List { items, .. } => items
                        .iter()
                        .flat_map(|item| item.blocks.iter())
                        .filter_map(|block| match block {
                            ContentBlock::Code { content, .. } => Some(content.as_str()),
                            _ => None,
                        })
                        .collect(),
                    _ => vec![],
                })
                .collect();
            assert_eq!(codes, ["", "real"], "{markdown:?}: {blocks:?}");
            assert!(
                blocks.iter().any(
                    |b| matches!(b, ContentBlock::Paragraph { content, .. } if content == "text")
                ),
                "{markdown:?}: {blocks:?}"
            );
        }
    }

    /// The whole info string was the language, so rustdoc, Docusaurus and
    /// Pandoc attributes hid it.
    #[test]
    fn a_fence_language_is_the_first_word_of_its_info_string() {
        for (info, language) in [
            ("rust,no_run", Some("rust")),
            ("python title=\"x\"", Some("python")),
            ("{.python .numberLines}", Some("python")),
            ("  js  ", Some("js")),
            ("", None),
        ] {
            let blocks = parse_blocks(&format!("```{info}\nx\n```\n"));
            let ContentBlock::Code {
                language: found, ..
            } = &blocks[0]
            else {
                panic!("{blocks:?}");
            };
            assert_eq!(found.as_deref(), language, "{info:?}");
        }
    }

    /// Text in a table inside a quote went to the quote's text, so the cells
    /// were empty and the quote read `qr12`.
    #[test]
    fn a_table_in_a_quote_keeps_its_cells() {
        let blocks = parse_blocks("> | q | r |\n> |:--|--:|\n> | 1 | [two](t.md) |\n");
        let ContentBlock::Blockquote { blocks: inner, .. } = &blocks[0] else {
            panic!("{blocks:?}");
        };
        let ContentBlock::Table {
            headers,
            rows,
            alignments,
        } = &inner[0]
        else {
            panic!("{inner:?}");
        };
        assert_eq!(headers, &["q", "r"]);
        assert_eq!(rows, &[vec!["1".to_string(), "[two](t.md)".to_string()]]);
        assert_eq!(alignments, &[TableAlignment::Left, TableAlignment::Right]);
    }
}
