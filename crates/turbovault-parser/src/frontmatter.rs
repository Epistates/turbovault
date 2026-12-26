//! Front matter: where the block is, and bounded parsing of what is in it.
//!
//! [`frontmatter_block`] is the one definition of the block. The parse engine
//! reads a document's body from where it ends, and anything that rewrites a
//! note's front matter should find it the same way, so the two can't disagree
//! about which bytes are metadata.
//!
//! Frontmatter is parsed on every write and every freshness pass, so its cost
//! is paid by the server whenever any note changes, and the YAML parser's cost
//! on nested flow collections (`[[[[...`) grows with the square of the depth:
//! 16k unclosed brackets take a quarter of a second to reject and 64k take
//! several. Nothing a person writes in frontmatter comes close to either
//! limit below, so a block past them is refused before a parser sees it.
//!
//! Aliases are the other cost. Each `*name` repeats the value its anchor
//! names, so a few kilobytes of anchors and aliases can stand for millions
//! of values, and the YAML parser's own repetition limit grows with the
//! document. Frontmatter that holds an alias is counted first, value by
//! value without building anything, and refused once it passes
//! [`MAX_FRONTMATTER_VALUES`].

use std::borrow::Cow;
use std::fmt;
use std::ops::Range;

use serde::de::{self, DeserializeOwned, DeserializeSeed, Visitor};

/// The largest frontmatter block that is parsed, in bytes.
pub const MAX_FRONTMATTER_BYTES: usize = 256 * 1024;

/// Limit on flow syntax nesting and decoded collection depth.
pub const MAX_FRONTMATTER_DEPTH: usize = 64;

/// The most values (scalars, keys, lists and maps) YAML frontmatter may
/// stand for once its aliases are expanded.
pub const MAX_FRONTMATTER_VALUES: usize = 100_000;

/// Parse a frontmatter block (the YAML between the `---` fences) into `T`,
/// checking byte size and flow depth before parsing. Enforce decoded depth,
/// expanded string bytes and value count before materializing `T`.
///
/// Every place that parses frontmatter should come through here.
pub fn parse_frontmatter_yaml<T: DeserializeOwned>(yaml: &str) -> Result<T, String> {
    if yaml.len() > MAX_FRONTMATTER_BYTES {
        return Err(format!(
            "frontmatter is {} bytes, over the {MAX_FRONTMATTER_BYTES}-byte limit",
            yaml.len()
        ));
    }
    let depth = flow_depth(yaml);
    if depth > MAX_FRONTMATTER_DEPTH {
        return Err(format!(
            "frontmatter nests {depth} levels deep, over the limit of {MAX_FRONTMATTER_DEPTH}"
        ));
    }
    // Count decoded containers too. Block mappings and aliases need no
    // square brackets and therefore have no useful lexical depth bound.
    let mut counted = 0;
    let mut bytes = 0;
    ValueCount {
        counted: &mut counted,
        bytes: &mut bytes,
        depth: 0,
    }
    .deserialize(yaml_serde::Deserializer::from_str(yaml))
    .map_err(|e| e.to_string())?;
    yaml_serde::from_str(yaml).map_err(|e| e.to_string())
}

/// Counts the values a YAML document stands for, aliases expanded, and
/// fails once the count passes [`MAX_FRONTMATTER_VALUES`]. It keeps nothing,
/// so the count costs time in proportion to the limit and no memory.
struct ValueCount<'a> {
    counted: &'a mut usize,
    bytes: &'a mut usize,
    depth: usize,
}

impl ValueCount<'_> {
    fn add<E: de::Error>(&mut self) -> Result<(), E> {
        *self.counted += 1;
        if *self.counted > MAX_FRONTMATTER_VALUES {
            return Err(E::custom(format!(
                "frontmatter aliases expand it to more than {MAX_FRONTMATTER_VALUES} values"
            )));
        }
        Ok(())
    }

    fn reborrow(&mut self) -> ValueCount<'_> {
        ValueCount {
            counted: self.counted,
            bytes: self.bytes,
            depth: self.depth + 1,
        }
    }
}

impl<'de> DeserializeSeed<'de> for ValueCount<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ValueCount<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("any YAML value")
    }

    fn visit_bool<E: de::Error>(mut self, _: bool) -> Result<(), E> {
        self.add()
    }

    fn visit_i64<E: de::Error>(mut self, _: i64) -> Result<(), E> {
        self.add()
    }

    fn visit_i128<E: de::Error>(mut self, _: i128) -> Result<(), E> {
        self.add()
    }

    fn visit_u64<E: de::Error>(mut self, _: u64) -> Result<(), E> {
        self.add()
    }

    fn visit_u128<E: de::Error>(mut self, _: u128) -> Result<(), E> {
        self.add()
    }

    fn visit_f64<E: de::Error>(mut self, _: f64) -> Result<(), E> {
        self.add()
    }

    fn visit_str<E: de::Error>(mut self, value: &str) -> Result<(), E> {
        *self.bytes = self.bytes.saturating_add(value.len());
        if *self.bytes > 16 * MAX_FRONTMATTER_BYTES {
            return Err(E::custom("expanded property text exceeds the byte limit"));
        }
        self.add()
    }

    fn visit_bytes<E: de::Error>(mut self, _: &[u8]) -> Result<(), E> {
        self.add()
    }

    fn visit_unit<E: de::Error>(mut self) -> Result<(), E> {
        self.add()
    }

    fn visit_none<E: de::Error>(mut self) -> Result<(), E> {
        self.add()
    }

    fn visit_some<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        self.deserialize(deserializer)
    }

    fn visit_newtype_struct<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<(), D::Error> {
        self.deserialize(deserializer)
    }

    fn visit_seq<A: de::SeqAccess<'de>>(mut self, mut items: A) -> Result<(), A::Error> {
        if self.depth > MAX_FRONTMATTER_DEPTH {
            return Err(de::Error::custom("frontmatter exceeds the nesting limit"));
        }
        self.add()?;
        while items.next_element_seed(self.reborrow())?.is_some() {}
        Ok(())
    }

    fn visit_map<A: de::MapAccess<'de>>(mut self, mut entries: A) -> Result<(), A::Error> {
        if self.depth > MAX_FRONTMATTER_DEPTH {
            return Err(de::Error::custom("frontmatter exceeds the nesting limit"));
        }
        self.add()?;
        while entries.next_key_seed(self.reborrow())?.is_some() {
            entries.next_value_seed(self.reborrow())?;
        }
        Ok(())
    }

    /// A tagged value (`!tag value`): the tag is a name, the value counts.
    fn visit_enum<A: de::EnumAccess<'de>>(self, data: A) -> Result<(), A::Error> {
        use de::VariantAccess;
        let (_tag, variant) = data.variant::<de::IgnoredAny>()?;
        variant.newtype_variant_seed(self)
    }
}

/// Parse a TOML front matter block (the text between the `+++` fences) into
/// the same JSON values YAML frontmatter is read as, under the limits
/// [`parse_frontmatter_yaml`] applies. A date or time becomes the string it
/// was written as.
pub fn parse_frontmatter_toml(
    toml: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    if toml.len() > MAX_FRONTMATTER_BYTES {
        return Err(format!(
            "frontmatter is {} bytes, over the {MAX_FRONTMATTER_BYTES}-byte limit",
            toml.len()
        ));
    }
    let depth = flow_depth(toml);
    if depth > MAX_FRONTMATTER_DEPTH {
        return Err(format!(
            "frontmatter nests {depth} levels deep, over the limit of {MAX_FRONTMATTER_DEPTH}"
        ));
    }
    let table: toml::Table = toml::from_str(toml).map_err(|e| e.to_string())?;
    let mut pending: Vec<_> = table.values().map(|v| (v, 1)).collect();
    let mut count = 0usize;
    while let Some((value, depth)) = pending.pop() {
        count += 1;
        if count > MAX_FRONTMATTER_VALUES {
            return Err("TOML value limit exceeded".into());
        }
        if depth > MAX_FRONTMATTER_DEPTH
            && matches!(value, toml::Value::Table(_) | toml::Value::Array(_))
        {
            return Err("TOML nesting limit exceeded".into());
        }
        match value {
            toml::Value::Array(a) => pending.extend(a.iter().map(|v| (v, depth + 1))),
            toml::Value::Table(t) => pending.extend(t.values().map(|v| (v, depth + 1))),
            _ => {}
        }
    }
    Ok(table
        .into_iter()
        .map(|(key, value)| (key, toml_to_json(value)))
        .collect())
}

fn toml_to_json(value: toml::Value) -> serde_json::Value {
    use serde_json::Value as Json;
    match value {
        toml::Value::String(text) => Json::String(text),
        toml::Value::Integer(number) => Json::from(number),
        // JSON has no NaN or infinity; TOML does.
        toml::Value::Float(number) => {
            serde_json::Number::from_f64(number).map_or(Json::Null, Json::Number)
        }
        toml::Value::Boolean(flag) => Json::Bool(flag),
        toml::Value::Datetime(datetime) => Json::String(datetime.to_string()),
        toml::Value::Array(items) => Json::Array(items.into_iter().map(toml_to_json).collect()),
        toml::Value::Table(table) => Json::Object(
            table
                .into_iter()
                .map(|(key, value)| (key, toml_to_json(value)))
                .collect(),
        ),
    }
}

/// The serialization a front matter block is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FrontmatterFormat {
    /// YAML between `---` fences, closed by `---` or `...`. The only form
    /// Obsidian reads as properties.
    Yaml,
    /// TOML between `+++` fences, as Hugo and Zola write it.
    Toml,
    /// JSON between `;;;` fences, as Hugo supports.
    Json,
}

/// Parse a JSON front matter block (the text between `;;;` fences) under the
/// same byte, depth, and value limits as [`parse_frontmatter_yaml`].
pub fn parse_frontmatter_json(
    json: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    if json.len() > MAX_FRONTMATTER_BYTES {
        return Err(format!(
            "frontmatter is {} bytes, over the {MAX_FRONTMATTER_BYTES}-byte limit",
            json.len()
        ));
    }
    let depth = flow_depth(json);
    if depth > MAX_FRONTMATTER_DEPTH {
        return Err(format!(
            "frontmatter nests {depth} levels deep, over the limit of {MAX_FRONTMATTER_DEPTH}"
        ));
    }
    let mut counted = 0;
    let mut bytes = 0;
    let mut deserializer = serde_json::Deserializer::from_str(json);
    ValueCount {
        counted: &mut counted,
        bytes: &mut bytes,
        depth: 0,
    }
    .deserialize(&mut deserializer)
    .map_err(|e| e.to_string())?;
    deserializer.end().map_err(|e| e.to_string())?;
    match serde_json::from_str::<serde_json::Value>(json).map_err(|e| e.to_string())? {
        serde_json::Value::Object(map) => Ok(map),
        _ => Err("JSON frontmatter must be a JSON object".into()),
    }
}

/// Byte spans of JSON string *values* (excluding object keys and surrounding
/// quotes) in the original note.
pub fn json_string_ranges(source: &str) -> Vec<Range<usize>> {
    let Some(block) = frontmatter_block(source) else {
        return Vec::new();
    };
    if block.format != FrontmatterFormat::Json || block.content.len() > MAX_FRONTMATTER_BYTES {
        return Vec::new();
    }
    let text = &source[block.content.clone()];
    if parse_frontmatter_json(text).is_err() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut ranges = Vec::new();
    // Track whether we're expecting an object key at each container level.
    // `Some(true)` = inside object expecting key, `Some(false)` = expecting value, `None` = array.
    let mut stack: Vec<Option<bool>> = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                stack.push(Some(true));
                i += 1;
            }
            b'[' => {
                stack.push(None);
                i += 1;
            }
            b'}' | b']' => {
                stack.pop();
                i += 1;
            }
            b',' => {
                if let Some(Some(expecting_key)) = stack.last_mut() {
                    *expecting_key = true;
                }
                i += 1;
            }
            b':' => {
                if let Some(Some(expecting_key)) = stack.last_mut() {
                    *expecting_key = false;
                }
                i += 1;
            }
            b'"' => {
                let start = i + 1;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = i.saturating_add(2);
                        continue;
                    }
                    if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
                let end = i.min(bytes.len());
                if stack.last().copied().flatten() != Some(true) {
                    ranges.push(block.content.start + start..block.content.start + end);
                }
                i = i.saturating_add(1);
            }
            _ => i += 1,
        }
    }
    ranges
}

/// The front matter block that opens a document. See [`frontmatter_block`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FrontmatterBlock {
    /// What the block is written in.
    pub format: FrontmatterFormat,
    /// Byte range of the whole block: the opening fence through the closing
    /// fence, without the line ending after it.
    pub range: Range<usize>,
    /// Byte range of the text between the fences.
    pub content: Range<usize>,
    /// Byte offset where the document's body starts: past the closing fence
    /// and its line ending.
    pub body_start: usize,
}

/// A UTF-8 byte order mark. Some Windows editors write one at the start of
/// a file; it is not part of the text.
pub(crate) const BYTE_ORDER_MARK: char = '\u{feff}';

/// Find the front matter block at the start of `content`.
///
/// A block opens on the document's first line, with `---` (YAML) or `+++`
/// (TOML) and nothing after it but spaces, and runs to the next line that is
/// the same fence, or `...` for YAML. It must be closed. Its first line can't
/// be blank unless every line in it is (an empty block), which is what tells
/// front matter from a note that begins with a horizontal rule. A byte order
/// mark before the opening fence is skipped. A fence anywhere later in the
/// document is Markdown, not front matter.
///
/// Line endings may be `\n`, `\r\n` or a lone `\r`, and every offset
/// indexes `content` as given.
///
/// # Example
/// ```
/// use turbovault_parser::{FrontmatterFormat, frontmatter_block};
///
/// let note = "---\ntitle: Plan\n---\n# Plan\n";
/// let block = frontmatter_block(note).unwrap();
/// assert_eq!(block.format, FrontmatterFormat::Yaml);
/// assert_eq!(&note[block.content.clone()], "title: Plan\n");
/// assert_eq!(&note[block.body_start..], "# Plan\n");
///
/// assert!(frontmatter_block("# Plan\n\n---\nnot: metadata\n---\n").is_none());
/// ```
pub fn frontmatter_block(content: &str) -> Option<FrontmatterBlock> {
    let bytes = content.as_bytes();
    let start = if content.starts_with(BYTE_ORDER_MARK) {
        BYTE_ORDER_MARK.len_utf8()
    } else {
        0
    };

    let (format, fence) = match bytes.get(start)? {
        b'-' => (FrontmatterFormat::Yaml, b'-'),
        b'+' => (FrontmatterFormat::Toml, b'+'),
        b';' => (FrontmatterFormat::Json, b';'),
        _ => return None,
    };
    let opening = fence_line(bytes, start, fence)?;
    let content_start = opening.next_line?;

    let mut line = content_start;
    let mut blank_so_far = true;
    loop {
        let closing = fence_line(bytes, line, fence).or_else(|| {
            (format == FrontmatterFormat::Yaml)
                .then(|| fence_line(bytes, line, b'.'))
                .flatten()
        });
        if let Some(closing) = closing {
            return Some(FrontmatterBlock {
                format,
                range: start..closing.end,
                content: content_start..line,
                body_start: closing.next_line.unwrap_or(bytes.len()),
            });
        }
        let (end, next_line) = line_end(bytes, line);
        let blank = bytes[line..end].iter().all(u8::is_ascii_whitespace);
        // Text after a blank first line is a note that opens with a rule.
        if !blank && blank_so_far && line != content_start {
            return None;
        }
        blank_so_far &= blank;
        line = next_line?;
    }
}

/// A line that is exactly three `fence` bytes and then only spaces or tabs.
struct FenceLine {
    /// Where the line's text ends, before its line ending.
    end: usize,
    /// Where the next line starts, or `None` when the document ends here.
    next_line: Option<usize>,
}

fn fence_line(bytes: &[u8], start: usize, fence: u8) -> Option<FenceLine> {
    let (end, next_line) = line_end(bytes, start);
    let line = &bytes[start..end];
    let fenced = line.len() >= 3
        && line[..3].iter().all(|&byte| byte == fence)
        && line[3..].iter().all(|byte| matches!(byte, b' ' | b'\t'));
    fenced.then_some(FenceLine { end, next_line })
}

/// Where the line starting at `start` ends, and where the next one starts
/// if there is one. A line ends at `\n`, `\r\n`, a lone `\r` or the end of
/// the text.
fn line_end(bytes: &[u8], start: usize) -> (usize, Option<usize>) {
    match bytes[start..]
        .iter()
        .position(|byte| matches!(byte, b'\n' | b'\r'))
    {
        Some(length) => {
            let end = start + length;
            let ending = if bytes[end] == b'\r' && bytes.get(end + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            (end, Some(end + ending))
        }
        None => (bytes.len(), None),
    }
}

/// `content` with each `\r` that is not part of a `\r\n` made a `\n`.
///
/// CommonMark counts a lone carriage return as a line ending (a file saved
/// with classic Mac line endings has nothing else), but pulldown-cmark reads
/// it as text, so every line of such a file ran into one. One byte replaces
/// another, so offsets into the result index the original too.
pub(crate) fn lone_cr_to_lf(content: &str) -> Cow<'_, str> {
    let bytes = content.as_bytes();
    let lone = |at: usize| bytes[at] == b'\r' && bytes.get(at + 1) != Some(&b'\n');
    if !bytes.contains(&b'\r') || !(0..bytes.len()).any(lone) {
        return Cow::Borrowed(content);
    }
    let normalized: Vec<u8> = (0..bytes.len())
        .map(|at| if lone(at) { b'\n' } else { bytes[at] })
        .collect();
    // One ASCII byte replaced by another keeps the text UTF-8.
    Cow::Owned(String::from_utf8(normalized).unwrap_or_else(|_| content.to_string()))
}

/// Byte spans of TOML string values, including their delimiters, in the
/// original note. Table headers, keys and comments never appear here.
pub fn toml_string_ranges(source: &str) -> Vec<Range<usize>> {
    use toml_edit::{Item, Value};
    fn collect(value: &Value, base: usize, out: &mut Vec<Range<usize>>) {
        match value {
            Value::String(_) => {
                if let Some(span) = value.span() {
                    out.push(base + span.start..base + span.end);
                }
            }
            Value::Array(a) => {
                for item in a {
                    collect(item, base, out);
                }
            }
            Value::InlineTable(t) => {
                for (_, v) in t {
                    collect(v, base, out);
                }
            }
            _ => {}
        }
    }
    let Some(block) = frontmatter_block(source) else {
        return Vec::new();
    };
    if block.format != FrontmatterFormat::Toml || block.content.len() > MAX_FRONTMATTER_BYTES {
        return Vec::new();
    }
    let text = &source[block.content.clone()];
    if parse_frontmatter_toml(text).is_err() {
        return Vec::new();
    }
    let Ok(doc) = toml_edit::Document::parse(text) else {
        return Vec::new();
    };
    let mut tables = vec![doc.as_table()];
    let mut ranges = Vec::new();
    while let Some(table) = tables.pop() {
        for (_, item) in table {
            match item {
                Item::Value(v) => collect(v, block.content.start, &mut ranges),
                Item::Table(t) => tables.push(t),
                Item::ArrayOfTables(t) => tables.extend(t),
                Item::None => {}
            }
        }
    }
    ranges.sort_unstable_by_key(|r| r.start);
    ranges
}

/// Frontmatter bytes where a link cannot start. The YAML fallback also
/// accepts unquoted wiki syntax used in existing vaults.
pub(crate) fn property_exclusions(text: &str, format: FrontmatterFormat) -> Vec<Range<usize>> {
    if matches!(format, FrontmatterFormat::Toml | FrontmatterFormat::Json) {
        let mut start = 0;
        let mut excluded = Vec::new();
        let spans = match format {
            FrontmatterFormat::Toml => toml_string_ranges(text),
            FrontmatterFormat::Json => json_string_ranges(text),
            FrontmatterFormat::Yaml => unreachable!(),
        };
        for span in spans {
            excluded.push(start..span.start);
            start = span.end;
        }
        excluded.push(start..text.len());
        return excluded;
    }
    let mut excluded = front_matter_comments(text);
    let mut start = 0;
    let mut scalar = None;
    for raw in text.split_inclusive('\n') {
        let base = start;
        start += raw.len();
        let line = raw.trim_end_matches(['\r', '\n']);
        let indent = line.len() - line.trim_start().len();
        if let Some(parent) = scalar {
            if indent == line.len() || indent > parent {
                continue;
            }
            scalar = None;
        }
        let line = &line[..comment_start(line).unwrap_or(line.len())];
        if opens_block_scalar(line) {
            scalar = Some(indent);
        }
        if !line.contains('[') {
            continue;
        }
        let mut quote = None;
        let mut key = 0;
        let mut iter = line.char_indices().peekable();
        while let Some((i, ch)) = iter.next() {
            match quote {
                Some('"') if ch == '\\' => {
                    iter.next();
                }
                Some(q) if q == ch => quote = None,
                Some(_) => {}
                None => match ch {
                    '\'' | '"' => quote = Some(ch),
                    '{' | ',' => key = i + 1,
                    ':' if iter.peek().is_none_or(|(_, c)| {
                        c.is_whitespace() || matches!(c, '[' | '{' | '"' | '\'')
                    }) =>
                    {
                        excluded.push(base + key..base + i + 1);
                        key = i + 1;
                    }
                    _ => {}
                },
            }
        }
    }
    excluded
}

/// A `#` starts a comment at the start of a line or after a space, and the
/// comment runs to the end of the line. A `#` inside a quoted value is
/// text (`"[[Note #1]]"`), and so is every line of a block scalar
/// (`summary: |`). TOML uses parsed string ranges instead.
///
/// This is a scan of lines, not a YAML parse: it has to answer for front
/// matter that does not parse, and a parser would not say where its
/// comments were.
pub(crate) fn front_matter_comments(text: &str) -> Vec<Range<usize>> {
    let mut comments = Vec::new();
    // The indentation of the key a block scalar belongs to. The scalar's
    // lines are the ones indented further, and blank ones.
    let mut block_scalar: Option<usize> = None;
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        let start = line_start;
        line_start += line.len();

        let line = line.trim_end_matches(['\n', '\r']);
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        if let Some(key_indent) = block_scalar {
            if indent == line.len() || indent > key_indent {
                continue;
            }
            block_scalar = None;
        }

        let comment = comment_start(line);
        if let Some(at) = comment {
            comments.push(start + at..start + line.len());
        }
        if opens_block_scalar(&line[..comment.unwrap_or(line.len())]) {
            block_scalar = Some(indent);
        }
    }
    comments
}

/// Where the comment on `line` starts, if it has one.
fn comment_start(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    // The quote a quoted scalar opened with, while inside one.
    let mut quote: Option<u8> = None;
    // The last byte that was not a space, outside quotes.
    let mut before = None;
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        match quote {
            Some(b'"') if byte == b'\\' => at += 1,
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None => match byte {
                b'#' if at == 0 || matches!(bytes[at - 1], b' ' | b'\t') => return Some(at),
                // A quote opens a scalar only where a value can start. An
                // apostrophe in `title: Don't panic` is text.
                b'"' | b'\''
                    if matches!(before, None | Some(b':' | b'-' | b'[' | b'{' | b',' | b'=')) =>
                {
                    quote = Some(byte);
                }
                b' ' | b'\t' => {}
                _ => before = Some(byte),
            },
        }
        at += 1;
    }
    None
}

/// Whether `line`, without its comment, ends with a block scalar header:
/// `key: |`, `- >-`, `key: |2+`.
fn opens_block_scalar(line: &str) -> bool {
    let header = line
        .trim_end()
        .trim_end_matches(|c: char| c == '+' || c == '-' || c.is_ascii_digit());
    header
        .strip_suffix(['|', '>'])
        .is_some_and(|key| key.ends_with([' ', '\t']) && key.trim_end().ends_with([':', '-']))
}

/// The deepest `[` / `{` nesting in `yaml`, counting brackets everywhere,
/// quoted text included. Tracking quotes would let an apostrophe in a plain
/// scalar hide real nesting from this scan; counting everything can only
/// over-estimate, and only for text with dozens of unbalanced brackets.
fn flow_depth(yaml: &str) -> usize {
    let mut depth = 0usize;
    let mut deepest = 0usize;
    for byte in yaml.bytes() {
        match byte {
            b'[' | b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn ordinary_frontmatter_parses() {
        let fm: serde_json::Map<String, Value> =
            parse_frontmatter_yaml("title: Note\ntags: [a, b]\nnested: {x: [1, [2]]}\n").unwrap();
        assert_eq!(fm["title"], "Note");
    }

    /// #88: a bracket bomb used to cost seconds per parse, on every write
    /// and freshness pass. It is refused without reaching the YAML parser.
    #[test]
    fn deep_flow_nesting_is_refused_quickly() {
        let bomb = format!("k: {}", "[".repeat(64_000));
        let started = std::time::Instant::now();
        let err = parse_frontmatter_yaml::<Value>(&bomb).unwrap_err();
        assert!(err.contains("nests"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
    }

    /// RUSTSEC-2026-0650 through a note. serde_json's `Value` parses the
    /// string under a `$serde_json::private::RawValue` key as JSON, whatever
    /// format it came from, and before serde_json 1.0.157 each such string
    /// started a fresh nesting limit, so strings nested in strings overflowed
    /// the stack. The brackets are YAML escapes, which [`flow_depth`] doesn't
    /// count, so only serde_json can refuse this.
    #[test]
    fn nested_raw_values_in_frontmatter_are_refused() {
        let yaml = nested_raw_value_frontmatter(100);
        assert!(yaml.len() <= MAX_FRONTMATTER_BYTES);
        assert!(flow_depth(&yaml) <= MAX_FRONTMATTER_DEPTH);
        let err = parse_frontmatter_yaml::<Value>(&yaml).unwrap_err();
        assert!(err.contains("RawValue"), "{err}");
    }

    /// Frontmatter whose `k` holds the RUSTSEC-2026-0650 payload: `layers`
    /// strings, each holding 120 levels of arrays around the next.
    fn nested_raw_value_frontmatter(layers: usize) -> String {
        let mut nested = "1".to_string();
        for layer in 0..layers {
            let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120));
            if layer + 1 == layers {
                nested = text;
                break;
            }
            let text = text.replace('\\', "\\u005c").replace('"', "\\u0022");
            nested = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
        }
        let escaped = nested
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('[', "\\x5b")
            .replace(']', "\\x5d")
            .replace('{', "\\x7b")
            .replace('}', "\\x7d");
        format!("k:\n  \"$serde_json::private::RawValue\": \"{escaped}\"\n")
    }

    #[test]
    fn nesting_at_the_limit_still_parses() {
        let yaml = format!(
            "k: {}{}",
            "[".repeat(MAX_FRONTMATTER_DEPTH),
            "]".repeat(MAX_FRONTMATTER_DEPTH)
        );
        assert!(parse_frontmatter_yaml::<Value>(&yaml).is_ok());
    }

    #[test]
    fn oversized_frontmatter_is_refused() {
        let yaml = format!("k: \"{}\"", "x".repeat(MAX_FRONTMATTER_BYTES));
        let err = parse_frontmatter_yaml::<Value>(&yaml).unwrap_err();
        assert!(err.contains("bytes"), "{err}");
    }

    /// The block as `(format, whole block, text between the fences, body)`.
    fn block(note: &str) -> Option<(FrontmatterFormat, &str, &str, &str)> {
        frontmatter_block(note).map(|block| {
            (
                block.format,
                &note[block.range],
                &note[block.content],
                &note[block.body_start..],
            )
        })
    }

    #[test]
    fn a_block_is_found_with_its_text_and_the_body_after_it() {
        use FrontmatterFormat::{Toml, Yaml};
        assert_eq!(
            block("---\na: 1\n---\nbody"),
            Some((Yaml, "---\na: 1\n---", "a: 1\n", "body"))
        );
        assert_eq!(
            block("+++\na = 1\n+++\nbody"),
            Some((Toml, "+++\na = 1\n+++", "a = 1\n", "body"))
        );
        // YAML's document end closes a YAML block, as Pandoc writes it.
        assert_eq!(
            block("---\na: 1\n...\nbody"),
            Some((Yaml, "---\na: 1\n...", "a: 1\n", "body"))
        );
        // The block can be the whole document, and fences can trail spaces.
        assert_eq!(
            block("--- \na: 1\n---  "),
            Some((Yaml, "--- \na: 1\n---  ", "a: 1\n", ""))
        );
    }

    #[test]
    fn an_empty_block_is_a_block() {
        use FrontmatterFormat::Yaml;
        assert_eq!(
            block("---\n---\nbody"),
            Some((Yaml, "---\n---", "", "body"))
        );
        assert_eq!(
            block("---\n\n  \n---\nbody"),
            Some((Yaml, "---\n\n  \n---", "\n  \n", "body"))
        );
    }

    #[test]
    fn every_line_ending_ends_a_line() {
        use FrontmatterFormat::Yaml;
        assert_eq!(
            block("---\r\na: 1\r\n---\r\nbody"),
            Some((Yaml, "---\r\na: 1\r\n---", "a: 1\r\n", "body"))
        );
        assert_eq!(
            block("---\ra: 1\r---\rbody"),
            Some((Yaml, "---\ra: 1\r---", "a: 1\r", "body"))
        );
    }

    #[test]
    fn a_byte_order_mark_comes_before_the_block() {
        let note = "\u{feff}---\na: 1\n---\nbody";
        let found = frontmatter_block(note).unwrap();
        assert_eq!(found.range, 3..15);
        assert_eq!(&note[found.body_start..], "body");
    }

    #[test]
    fn what_is_not_a_block() {
        // A rule, then text: the note opens with a horizontal rule.
        assert_eq!(block("---\n\ntext\n\n---\n"), None);
        // Never closed.
        assert_eq!(block("---\na: 1\n"), None);
        assert_eq!(block("---"), None);
        // Four dashes are a rule, and a TOML block isn't closed by dashes.
        assert_eq!(block("----\na: 1\n----\n"), None);
        assert_eq!(block("+++\na = 1\n---\n"), None);
        assert_eq!(block("+++\na = 1\n...\n"), None);
        // An indented or trailing-text fence is not a fence.
        assert_eq!(block(" ---\na: 1\n---\n"), None);
        assert_eq!(block("--- x\na: 1\n---\n"), None);
        // Only the start of the document can hold front matter.
        assert_eq!(block("# Title\n\n---\na: 1\n---\n"), None);
        assert_eq!(block("\n---\na: 1\n---\n"), None);
        assert_eq!(block(""), None);
    }

    #[test]
    fn toml_reads_as_the_values_yaml_would() {
        let fm = parse_frontmatter_toml(
            "title = \"Post\"\ndraft = false\nweight = 3\ndate = 2026-01-02T03:04:05Z\n\
             tags = [\"a\", \"b\"]\n[extra]\nratio = 0.5\n",
        )
        .unwrap();
        assert_eq!(fm["title"], "Post");
        assert_eq!(fm["draft"], false);
        assert_eq!(fm["weight"], 3);
        assert_eq!(fm["date"], "2026-01-02T03:04:05Z");
        assert_eq!(fm["tags"], serde_json::json!(["a", "b"]));
        assert_eq!(fm["extra"]["ratio"], 0.5);
    }

    #[test]
    fn toml_is_bounded_like_yaml() {
        let bomb = format!("k = {}", "[".repeat(64_000));
        assert!(parse_frontmatter_toml(&bomb).unwrap_err().contains("nests"));
        let long = format!("k = \"{}\"", "x".repeat(MAX_FRONTMATTER_BYTES));
        assert!(parse_frontmatter_toml(&long).unwrap_err().contains("bytes"));
        assert!(parse_frontmatter_toml("not toml").is_err());
    }

    #[test]
    fn a_lone_carriage_return_becomes_a_line_feed_in_place() {
        assert!(matches!(lone_cr_to_lf("a\r\nb\n"), Cow::Borrowed(_)));
        assert_eq!(lone_cr_to_lf("a\rb\r\nc\r"), "a\nb\r\nc\n");
    }

    /// The text of each comment `front_matter_comments` finds.
    fn comments(text: &str) -> Vec<&str> {
        front_matter_comments(text)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn a_hash_after_a_space_starts_a_comment() {
        assert_eq!(
            comments("---\n# top\nkey: value # trailing\n  # indented\nlist: [a, b] #c\n---"),
            ["# top", "# trailing", "# indented", "#c"]
        );
    }

    #[test]
    fn a_hash_in_a_value_is_not_a_comment() {
        // Inside a word, and inside either kind of quotes.
        assert_eq!(
            comments("up: [[Note#Heading]]\ncolor: a#b\nx: \"[[Note #1]]\"\ny: '[[Note #2]]'\n"),
            Vec::<&str>::new()
        );
        // A quote closes, and an escaped one does not close it.
        assert_eq!(
            comments("x: \"a \\\" # b\" # real\ny: 'it''s # in' # real too\n"),
            ["# real", "# real too"]
        );
        // An apostrophe in a plain value opens nothing.
        assert_eq!(comments("title: Don't panic # note\n"), ["# note"]);
        assert_eq!(
            comments("links: [\"[[A #1]]\", '[[B #2]]'] # two\n"),
            ["# two"]
        );
    }

    #[test]
    fn a_block_scalars_lines_are_text() {
        assert_eq!(
            comments("summary: |\n  # a heading [[Link]]\n\n  more # text\nnext: 1 # yes\n"),
            ["# yes"]
        );
        assert_eq!(
            comments("- >-\n    # folded\n- b # yes\nkey: |2+ # header\n   # text\n"),
            ["# yes", "# header"]
        );
        // A value that only ends with a bar is not a block scalar.
        assert_eq!(comments("path: a |\n  # comment\n"), ["# comment"]);
    }

    #[test]
    fn many_balanced_collections_are_not_deep() {
        let yaml: String = (0..5_000)
            .map(|i| format!("k{i}: [[a], {{b: c}}]\n"))
            .collect();
        assert!(parse_frontmatter_yaml::<Value>(&yaml).is_ok());
    }
}
