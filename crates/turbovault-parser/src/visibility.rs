//! Source-preserving exclusions for OFM. Every range indexes the caller's bytes.
use pulldown_cmark::{Event, Options, Parser, Tag};
use std::{borrow::Cow, ops::Range};

pub(crate) fn escaped(text: &str, offset: usize) -> bool {
    text.as_bytes()[..offset]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 1
}

/// Paired Obsidian comments, ignoring delimiters inside code and math.
/// Unpaired markers stay literal. Offsets are relative to the supplied body.
pub fn comment_ranges(body: &str) -> Vec<Range<usize>> {
    if !body.contains("%%") {
        return Vec::new();
    }
    let mut literal = Vec::new();
    for (event, range) in
        Parser::new_ext(body, Options::ENABLE_MATH | Options::ENABLE_TABLES).into_offset_iter()
    {
        match event {
            Event::Start(Tag::CodeBlock(_))
            | Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::InlineHtml(_) => literal.push(range),
            Event::Start(Tag::HtmlBlock) => {
                // A raw block can span multiple Html events. CommonMark
                // includes the whole closing line of an HTML comment, even
                // if reader text follows the terminator on that line.
                let raw = &body[range.clone()];
                if !raw.trim_start().starts_with("<!--") {
                    literal.push(range);
                    continue;
                }
                let mut cursor = range.start;
                while let Some(i) = body[cursor..range.end].find("<!--") {
                    let start = cursor + i;
                    let end = body[start + 4..range.end]
                        .find("-->")
                        .map_or(range.end, |j| start + 4 + j + 3);
                    literal.push(start..end);
                    cursor = end;
                }
            }
            _ => {}
        }
    }
    let mut open = None;
    let mut spans = Vec::new();
    for (i, _) in body.match_indices("%%") {
        let j = literal.partition_point(|r| r.start <= i);
        if escaped(body, i) || (j > 0 && literal[j - 1].contains(&i)) {
            continue;
        }
        if let Some(start) = open.take() {
            spans.push(start..i + 2);
        } else {
            open = Some(i);
        }
    }
    spans
}

/// Keep line endings and offsets stable for graph, edit and outline consumers.
pub(crate) fn visible_source(source: &str, body_start: usize) -> Cow<'_, str> {
    let spans = comment_ranges(&source[body_start..]);
    if spans.is_empty() {
        return Cow::Borrowed(source);
    }
    let mut bytes = source.as_bytes().to_vec();
    for span in spans {
        let masked = &mut bytes[body_start + span.start..body_start + span.end];
        for b in masked.iter_mut() {
            if !matches!(*b, b'\n' | b'\r') {
                *b = b' ';
            }
        }
        // Four leading ASCII spaces turn following prose into indented
        // code. Keep the byte width but break indentation on the closing
        // line if more text follows it.
        if source
            .as_bytes()
            .get(body_start + span.end)
            .is_some_and(|b| !matches!(b, b'\n' | b'\r'))
        {
            let last = masked
                .iter()
                .rposition(|b| matches!(b, b'\n' | b'\r'))
                .map_or(0, |i| i + 1);
            masked[last..last + 2].copy_from_slice("\u{a0}".as_bytes());
        }
    }
    Cow::Owned(String::from_utf8(bytes).expect("only whole UTF-8 characters were blanked"))
}

/// Render the body without comments. Keep newlines for source coordinates.
pub fn visible_body(body: &str) -> Cow<'_, str> {
    let mut cursor = 0;
    let mut out = String::new();
    for span in comment_ranges(body) {
        out.push_str(&body[cursor..span.start]);
        out.extend(
            body[span.clone()]
                .chars()
                .filter(|c| matches!(c, '\n' | '\r')),
        );
        cursor = span.end;
    }
    if cursor == 0 {
        return Cow::Borrowed(body);
    }
    out.push_str(&body[cursor..]);
    Cow::Owned(out)
}

/// An element's contents are literal for OFM link discovery, even when
/// CommonMark emits the opening and closing tags as separate events.
pub(crate) fn html_element(tag: &str) -> Option<(bool, String)> {
    let tag = tag.strip_prefix('<')?.strip_suffix('>')?;
    let closing = tag.starts_with('/');
    let name = tag
        .trim_start_matches('/')
        .split_whitespace()
        .next()?
        .to_ascii_lowercase();
    if !name.starts_with(|c: char| c.is_ascii_alphabetic())
        || tag.ends_with('/')
        || matches!(
            name.as_str(),
            "br" | "img"
                | "hr"
                | "input"
                | "wbr"
                | "meta"
                | "link"
                | "source"
                | "area"
                | "base"
                | "col"
                | "embed"
                | "param"
                | "track"
        )
    {
        return None;
    }
    Some((closing, name))
}
