//! Lossless edits of existing YAML scalar values.
use saphyr_parser::{Event, Parser, ScalarStyle};
use serde_json::Value;
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
/// One YAML value in the original note.
pub struct YamlScalar {
    /// RFC 6901 pointer, including list indices.
    pub pointer: String,
    /// Full-source byte range including quote delimiters.
    pub range: Range<usize>,
    /// YAML scalar style.
    pub style: ScalarStyle,
}

enum Frame {
    Map(String, Option<String>),
    Seq(String, usize),
}

/// Index editable scalar values in bounded YAML. Complex keys and unsupported
/// representations return None. Anchors, aliases and block scalars are skipped.
pub fn yaml_scalars(source: &str) -> Option<Vec<YamlScalar>> {
    let block = crate::frontmatter_block(source)?;
    if block.format != crate::FrontmatterFormat::Yaml {
        return None;
    }
    let yaml = &source[block.content.clone()];
    let _: Value = crate::parse_frontmatter_yaml(yaml).ok()?;
    scalar_spans(yaml, block.content.start, None)
}

struct Collection {
    pointer: String,
    start: usize,
    end: usize,
    // Direct children. A mapping entry starts at its key.
    entries: Vec<(Option<String>, usize)>,
}

fn scalar_spans(
    yaml: &str,
    base: usize,
    mut collections: Option<&mut Vec<Collection>>,
) -> Option<Vec<YamlScalar>> {
    let offsets: Vec<_> = yaml
        .char_indices()
        .map(|(i, _)| i)
        .chain([yaml.len()])
        .collect();
    let mut frames = Vec::new();
    let mut open = Vec::<Collection>::new();
    let mut result = Vec::new();
    let mut bytes = 0usize;
    for event in Parser::new_from_iter(yaml.chars()) {
        let (event, span) = event.ok()?;
        match event {
            Event::MappingEnd | Event::SequenceEnd => {
                frames.pop()?;
                if let Some(out) = collections.as_mut() {
                    let mut group = open.pop()?;
                    group.end = base + offsets.get(span.start.index())?;
                    out.push(group);
                }
                continue;
            }
            Event::MappingStart(..)
            | Event::SequenceStart(..)
            | Event::Scalar(..)
            | Event::Alias(_) => {}
            _ => continue,
        }
        if frames.len() > crate::MAX_FRONTMATTER_DEPTH + 1 {
            return None;
        }
        let pos = base + offsets.get(span.start.index())?;
        if let Some(parent) = open.last_mut() {
            match frames.last()? {
                Frame::Seq(..) => parent.entries.push((None, pos)),
                Frame::Map(_, None) => {
                    let Event::Scalar(name, ..) = &event else {
                        return None;
                    };
                    parent.entries.push((Some(name.to_string()), pos));
                }
                Frame::Map(_, Some(_)) => {}
            }
        }
        let pointer = match frames.last_mut() {
            Some(Frame::Map(_, key @ None)) => {
                let Event::Scalar(name, ..) = event else {
                    return None;
                };
                *key = Some(name.replace('~', "~0").replace('/', "~1"));
                continue;
            }
            Some(Frame::Map(prefix, key)) => format!("{prefix}/{}", key.take()?),
            Some(Frame::Seq(prefix, i)) => {
                let path = format!("{prefix}/{i}");
                *i += 1;
                path
            }
            None => String::new(),
        };
        bytes = bytes.checked_add(pointer.len())?;
        if bytes > 4 * 1024 * 1024 {
            return None;
        }
        if collections.is_some()
            && matches!(event, Event::MappingStart(..) | Event::SequenceStart(..))
        {
            open.push(Collection {
                pointer: pointer.clone(),
                start: pos,
                end: pos,
                entries: Vec::new(),
            });
        }
        match event {
            Event::MappingStart(..) => frames.push(Frame::Map(pointer, None)),
            Event::SequenceStart(..) => frames.push(Frame::Seq(pointer, 0)),
            Event::Scalar(_, style, 0, None)
                if !matches!(style, ScalarStyle::Folded | ScalarStyle::Literal) =>
            {
                let start = base + offsets.get(span.start.index())?;
                let end = base + offsets.get(span.end.index())?;
                let raw = yaml.get(start - base..end - base)?;
                if !raw.is_empty() && !raw.contains(['\r', '\n']) {
                    result.push(YamlScalar {
                        pointer,
                        range: start..end,
                        style,
                    });
                }
            }
            _ => {}
        }
    }
    Some(result)
}

/// Replace scalar leaves while preserving all other bytes. Returns None
/// if a structural change or an unsupported spelling prevents a verified edit.
pub fn rewrite_yaml_scalars(source: &str, target: &Value) -> Option<String> {
    rewrite(source, target, false)
}

/// Update existing scalar leaves, single-line flow collections and simple
/// block mapping entries. Returns None if the byte edits cannot be verified.
pub fn rewrite_yaml_properties(source: &str, target: &Value) -> Option<String> {
    rewrite(source, target, true)
}

fn rewrite(source: &str, target: &Value, structural: bool) -> Option<String> {
    let block = crate::frontmatter_block(source)?;
    if block.format != crate::FrontmatterFormat::Yaml {
        return None;
    }
    let yaml = &source[block.content.clone()];
    let mut data: Value = crate::parse_frontmatter_yaml(yaml).ok()?;
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0;
    let mut groups = Vec::new();
    let spans = scalar_spans(yaml, block.content.start, structural.then_some(&mut groups))?;
    if structural {
        let mut changes = Vec::new();
        for group in groups {
            // Keys added to or removed from the top level are left to the
            // caller's line editor, which writes them in the note's own block
            // style. Only nested collections are reshaped here.
            if group.pointer.is_empty() {
                continue;
            }
            let Some(old) = data.pointer(&group.pointer) else {
                continue;
            };
            let Some(new) = target.pointer(&group.pointer) else {
                continue;
            };
            let changed = match (old, new) {
                (Value::Object(a), Value::Object(b)) => {
                    a.len() != b.len() || a.keys().any(|k| !b.contains_key(k))
                }
                (Value::Array(a), Value::Array(b)) => a.len() != b.len(),
                _ => false,
            };
            if changed {
                group.plan(source, old, new, &mut changes)?;
            }
        }
        if !changes.is_empty() {
            changes.sort_by_key(|(r, _)| r.start);
            for (range, text) in changes {
                out.push_str(source.get(cursor..range.start)?);
                out.push_str(&text);
                cursor = range.end;
            }
            out.push_str(source.get(cursor..)?);
            let next = crate::frontmatter_block(&out)?;
            if out[next.body_start..] != source[block.body_start..] {
                return None;
            }
            return rewrite(&out, target, false);
        }
    }
    for scalar in spans {
        let old = data.pointer_mut(&scalar.pointer)?;
        let new = target.pointer(&scalar.pointer)?;
        if old == new {
            continue;
        }
        if new.is_array() || new.is_object() || new.is_null() {
            return None;
        }
        let raw = source.get(scalar.range.clone())?;
        if crate::parse_frontmatter_yaml::<Value>(raw).ok()?.ne(old) {
            return None;
        }
        let replacement = match (scalar.style, new) {
            (ScalarStyle::SingleQuoted, Value::String(s)) if !s.contains(['\r', '\n']) => {
                format!("'{}'", s.replace('\'', "''"))
            }
            (ScalarStyle::Plain, Value::String(s))
                if !s.is_empty()
                    && s.trim() == s
                    && !s.contains(['\r', '\n', ',', '[', ']', '{', '}'])
                    && crate::parse_frontmatter_yaml::<Value>(s).ok().as_ref() == Some(new) =>
            {
                s.clone()
            }
            _ => serde_json::to_string(new).ok()?,
        };
        out.push_str(source.get(cursor..scalar.range.start)?);
        out.push_str(&replacement);
        cursor = scalar.range.end;
        old.clone_from(new);
    }
    if &data != target {
        return None;
    }
    out.push_str(source.get(cursor..)?);
    let after = crate::frontmatter_block(&out)?;
    let decoded: Value = crate::parse_frontmatter_yaml(&out[after.content]).ok()?;
    (decoded == data).then_some(out)
}

fn render(value: &Value) -> String {
    if let Some(text) = value.as_str()
        && text.starts_with(char::is_alphanumeric)
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_'))
        && crate::parse_frontmatter_yaml::<Value>(text).ok().as_ref() == Some(value)
    {
        return text.to_owned();
    }
    value.to_string()
}

impl Collection {
    fn plan(
        &self,
        source: &str,
        old: &Value,
        new: &Value,
        changes: &mut Vec<(Range<usize>, String)>,
    ) -> Option<()> {
        let raw = source.get(self.start..self.end)?;
        if raw.starts_with(['[', '{']) {
            if raw.contains(['\n', '\r']) {
                return None;
            }
            let mut items = Vec::new();
            for (i, (key, start)) in self.entries.iter().enumerate() {
                let end = self.entries.get(i + 1).map_or(self.end, |(_, p)| *p);
                let entry = source
                    .get(*start..end)?
                    .trim_end()
                    .trim_end_matches(',')
                    .trim_end();
                if let Some(k) = key {
                    if new.get(k).is_some() {
                        items.push(entry.to_owned());
                    }
                } else if new.get(i).is_some() {
                    items.push(entry.to_owned());
                }
            }
            if let Some(map) = new.as_object() {
                for (k, v) in map {
                    if old.get(k).is_none() {
                        items.push(format!(
                            "{}: {}",
                            render(&Value::String(k.clone())),
                            render(v)
                        ));
                    }
                }
            } else {
                let list = new.as_array()?;
                items.extend(list.iter().skip(self.entries.len()).map(render));
            }
            changes.push((self.start + 1..self.end, items.join(", ")));
            return Some(());
        }
        let map = new.as_object()?;
        if map.is_empty() {
            return None;
        }
        let line_start = |at| source[..at].rfind(['\n', '\r']).map_or(0, |p| p + 1);
        let indent = &source[line_start(self.start)..self.start];
        if !indent.trim().is_empty() {
            return None;
        }
        let eol = if source.contains("\r\n") {
            "\r\n"
        } else if source.contains('\r') {
            "\r"
        } else {
            "\n"
        };
        for (key, start) in &self.entries {
            let key = key.as_ref()?;
            if !map.contains_key(key) {
                let from = line_start(*start);
                let end = from + source[from..].find(eol)? + eol.len();
                // Only remove a self-contained entry, never its neighbors.
                let parsed: Value = crate::parse_frontmatter_yaml(&source[from..end]).ok()?;
                if parsed.get(key) != old.get(key) {
                    return None;
                }
                changes.push((from..end, String::new()));
            }
        }
        let mut added = String::new();
        for (k, v) in map {
            if old.get(k).is_none() {
                added.push_str(&format!(
                    "{indent}{}: {}{eol}",
                    render(&Value::String(k.clone())),
                    render(v)
                ));
            }
        }
        if !added.is_empty() {
            let at = line_start(self.end);
            changes.push((at..at, added));
        }
        Some(())
    }
}
