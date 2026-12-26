//! Wikilink rewriter for atomic move_note + delete_note (turbovault-lqr / oz6).
//!
//! Rewrites Obsidian-Flavored Markdown wikilinks targeting one vault path
//! to target another vault path. Handles every common form:
//!
//! - Bare basename: `[[old]]` -> `[[new]]`
//! - Path-prefix:   `[[wiki/old]]` -> `[[wiki/new]]`
//! - Alias:         `[[old|My Alias]]` -> `[[new|My Alias]]`
//! - Section:       `[[old#Header]]` -> `[[new#Header]]`
//! - Block anchor:  `[[old#^block-id]]` -> `[[new#^block-id]]`
//! - Embed:         `![[old]]` -> `![[new]]` (plus all the variants above)
//!
//! Markdown links to a note are rewritten too, in the form they were written
//! in, the way Obsidian updates them:
//!
//! - Name:          `[x](old.md)` -> `[x](new.md)`
//! - Vault path:    `[x](wiki/old.md)` -> `[x](archive/new.md)`
//! - Relative path: `[x](../wiki/old.md)` -> `[x](../archive/new.md)`, from
//!   the linking note's folder ([`rewrite_links_from`] only)
//! - Escaped:       `[x](My%20Old.md)` and `[x](<My Old.md>)` keep their
//!   escaping, and a fragment or title after the path is kept as written
//! - Reference:     `[x][ref]`, `[ref][]` and `[ref]` take their destination
//!   from a definition, `[ref]: old.md`, which is rewritten the same way
//! - Embed:         `![x](old.md)` -> `![x](new.md)`, in each of the forms
//!   above
//!
//! Links are found by the parser, not by a pattern over the text, so a
//! link inside code is never touched and every edit lands on a span the
//! parser reported. Which links to edit is the caller's choice:
//! [`rewrite_wikilinks`] / [`wrap_wikilinks_as_stale`] pick them by name,
//! case-insensitively like Obsidian; the move and delete paths pass
//! [`links_in`] filtered through the link graph's own resolution, so they
//! rewrite exactly the links the graph reported as backlinks.
//! [`retarget_links`] picks the links written as one target and writes
//! another in its place, which is the batch `UpdateLinks` operation.

use std::collections::BTreeMap;
use std::ops::Range;

use turbovault_core::okf::{escape_link_path, normalize_link_target, unescape_link_path};
use turbovault_core::{Error, Link, Result as VaultResult};
use turbovault_parser::parsers::link_utils::markdown_link_path;

/// Every wikilink, embed, internal Markdown link and Markdown image in
/// `content`, with the spans the parser reports. Links inside code are not
/// links and are not returned, and neither are external URLs or same-note
/// anchors.
pub fn links_in(content: &str) -> Vec<Link> {
    turbovault_parser::internal_links(content)
}

/// Rewrite every wikilink in `content` that targets `old_vault_path`
/// (vault-relative `.md` path, e.g. `wiki/old.md`) to target
/// `new_vault_path`. Bare-basename forms (`[[old]]`) and path forms
/// (`[[wiki/old]]`) are both rewritten, matched case-insensitively.
///
/// If a link's existing form is a path, it stays a path (re-targeted to the
/// new path-with-extension-stripped). If it's a bare basename, it stays bare
/// (re-targeted to the new basename). The caller doesn't need to know which
/// form the source used.
pub fn rewrite_wikilinks(content: &str, old_vault_path: &str, new_vault_path: &str) -> String {
    let links = links_named(content, old_vault_path);
    rewrite_links(content, &links, old_vault_path, new_vault_path)
}

/// turbovault-oz6: wrap every wikilink in `content` targeting
/// `deleted_vault_path` in `~~strikethrough~~` markdown, marking it as a dead
/// reference to a deleted page. Matches the same forms as
/// [`rewrite_wikilinks`].
///
/// Idempotent: a link already wrapped (`~~[[old]]~~`) is not wrapped again.
pub fn wrap_wikilinks_as_stale(content: &str, deleted_vault_path: &str) -> String {
    let links = links_named(content, deleted_vault_path);
    wrap_links_as_stale(content, &links)
}

/// Re-point every link in `content` whose target is written as `old_target`
/// at `new_target`: `[[Plan]]`, `[[Plan|shown]]`, `![[Plan#Part]]` and
/// `[x](Plan.md)` for the target `Plan`. Only links the parser finds are
/// touched, so the same word in prose, a heading, code or a longer link
/// (`[[Planning Poker]]`) is left alone.
///
/// The targets are compared as link paths: without regard to case, to a
/// `.md` extension or to a leading `./`. A link keeps its form: its alias,
/// fragment, embed marker, and `.md` extension if it had one.
pub fn retarget_links(content: &str, old_target: &str, new_target: &str) -> String {
    try_retarget_links(content, old_target, new_target).unwrap_or_else(|_| content.to_owned())
}

pub(crate) fn try_retarget_links(
    content: &str,
    old_target: &str,
    new_target: &str,
) -> VaultResult<String> {
    let old = written_key(old_target);
    let new_path = strip_md(new_target.trim());
    let links: Vec<Link> = links_in(content)
        .into_iter()
        .filter(|link| {
            let path = link.target.split('#').next().unwrap_or_default();
            written_key(path) == old
        })
        .collect();
    repath(content, &links, |written| {
        (written_key(written.path) == old).then(|| {
            let extension = if has_md_extension(written.path.trim_end()) {
                ".md"
            } else {
                ""
            };
            format!("{new_path}{extension}")
        })
    })
}

/// A link path as [`retarget_links`] compares it: lowercased, with `/`
/// separators, and without a leading `./` or a `.md` extension. A leading
/// `/` or `../` stays, since it changes which note the path names. A `#` a
/// Markdown link's path carries as `%23` is read as `#`.
fn written_key(path: &str) -> String {
    let path = unescape_link_path(path.trim());
    let mut path = path.replace('\\', "/");
    while let Some(rest) = path.strip_prefix("./") {
        path = rest.to_string();
    }
    strip_md(&path).to_lowercase()
}

/// Rewrite exactly `links`, which must be spans of `content` as the parser
/// reported them, from `old_vault_path` to `new_vault_path`.
///
/// A link whose target names the old note by basename or by path is
/// re-targeted in the same form. A link that reached the note some other way
/// (an alias in its frontmatter) is left alone: the alias moves with the
/// note, so the link still resolves after the move.
///
/// Without the linking note's path a relative Markdown link cannot be
/// re-pointed, so it is left alone too; [`rewrite_links_from`] rewrites it.
pub fn rewrite_links(
    content: &str,
    links: &[Link],
    old_vault_path: &str,
    new_vault_path: &str,
) -> String {
    rewrite(None, content, links, old_vault_path, new_vault_path)
}

/// [`rewrite_links`] for `content` read from `source_vault_path`, so that a
/// Markdown link written relative to that note's folder (`../wiki/old.md`)
/// is re-pointed from the same folder.
pub fn rewrite_links_from(
    source_vault_path: &str,
    content: &str,
    links: &[Link],
    old_vault_path: &str,
    new_vault_path: &str,
) -> String {
    rewrite(
        Some(source_vault_path),
        content,
        links,
        old_vault_path,
        new_vault_path,
    )
}

fn rewrite(
    source_vault_path: Option<&str>,
    content: &str,
    links: &[Link],
    old_vault_path: &str,
    new_vault_path: &str,
) -> String {
    let moved = Moved {
        old: old_vault_path,
        new: new_vault_path,
        // Without the link graph there is nothing to ask, so the name is
        // taken to be the note's alone, as `links_named` takes it.
        name_reaches_it: true,
    };
    match source_vault_path {
        Some(source) => rewrite_links_to_moved(source, content, links, &moved),
        None => {
            let old_parts = parts_of(moved.old);
            let new_path = strip_md(moved.new);
            repath(content, links, |written| {
                moved_path(written, None, &old_parts, &new_path, moved.name_reaches_it)
            })
        }
    }
    .unwrap_or_else(|_| content.to_owned())
}

/// A move, as the rewriter is told of it.
pub(crate) struct Moved<'a> {
    /// The vault path the note had.
    pub old: &'a str,
    /// The vault path it has now.
    pub new: &'a str,
    /// Whether the new name on its own (`[[new]]`, `[x](new.md)`), written
    /// in the note being rewritten, reaches the moved note. When another
    /// note answers to the same name it may not, and a link by name alone
    /// is then written with the note's vault path instead, which is
    /// Obsidian's "shortest path when possible".
    pub name_reaches_it: bool,
}

/// [`rewrite_links_from`] for a caller that has asked the link graph what
/// the new name would resolve to ([`Moved::name_reaches_it`]).
pub(crate) fn rewrite_links_to_moved(
    source_vault_path: &str,
    content: &str,
    links: &[Link],
    moved: &Moved,
) -> VaultResult<String> {
    let old_parts = parts_of(moved.old);
    let new_path = strip_md(moved.new);
    let source_dir = folder_of(source_vault_path);
    repath(content, links, |written| {
        moved_path(
            written,
            Some(&source_dir),
            &old_parts,
            &new_path,
            moved.name_reaches_it,
        )
    })
}

/// What [`rewrite_own_links`] asks about the links a moved note holds
/// itself. The answers are the link graph's and the vault's, which the
/// rewriter doesn't hold.
pub(crate) struct OwnLinks<'a> {
    /// The move. [`Moved::name_reaches_it`] is for the note's new name
    /// written in the note itself.
    pub moved: Moved<'a>,
    /// The vault path of the note a link target written in the moved note
    /// resolved to before the move, read from where the note was.
    pub before: &'a dyn Fn(&str) -> Option<String>,
    /// The same once the note has moved, read from where it is now.
    pub after: &'a dyn Fn(&str) -> Option<String>,
    /// Whether a vault path names a file that is there. Asked only about
    /// the paths [`folder_relative_candidates`] lists.
    pub exists: &'a dyn Fn(&str) -> bool,
}

/// The content of a moved note with its own links brought along:
///
/// - a link to the note itself, by its old name or path, takes the new one
///   (`[[old#Part]]` in `old.md` would name nothing once it is `new.md`);
/// - a link written as a path from the note's folder (`./sib.md`,
///   `../top.md`, or `sub/deep.md` where that names a file from the folder)
///   is written from the new folder, so it names the same file;
/// - a link by name that would mean another note from the new place (the
///   name is shared, and which note it means can depend on where the link
///   is) takes the vault path of the note it meant.
///
/// Everything else is left as written: a name that is one note's alone, or
/// a path from the vault root, means the same wherever the note is.
pub(crate) fn rewrite_own_links(content: &str, own: &OwnLinks) -> VaultResult<String> {
    let old_parts = parts_of(own.moved.old);
    let new_path = strip_md(own.moved.new);
    let old_dir = folder_of(own.moved.old);
    let new_dir = folder_of(own.moved.new);
    let links = links_in(content);
    repath(content, &links, |written| {
        let target = written.path;
        let before = (own.before)(target);
        if before.as_deref() == Some(own.moved.old) {
            return moved_path_between(
                written,
                Some(&old_dir),
                Some(&new_dir),
                &old_parts,
                &new_path,
                own.moved.name_reaches_it,
            );
        }
        if old_dir != new_dir
            && let Some(rebased) = rebased_path(written, &old_dir, &new_dir, own.exists)
        {
            return (rebased != target).then_some(rebased);
        }
        // A link by name, to another note.
        let before = before?;
        if (own.after)(target).as_deref() == Some(before.as_str()) {
            return None;
        }
        let extension = if has_md_extension(target.trim_end()) {
            ".md"
        } else {
            ""
        };
        Some(format!("{}{extension}", strip_md(&before)))
    })
}

/// The vault paths the Markdown links in the note at `vault_path` name if
/// read as paths from the note's own folder: `sub/deep.md` in `wiki/old.md`
/// names `wiki/sub/deep.md`. Such a link is a path from the folder only if
/// that file exists; otherwise it is a path from the vault root, or a name.
/// The caller checks which, and answers [`OwnLinks::exists`] with it.
pub(crate) fn folder_relative_candidates(content: &str, vault_path: &str) -> Vec<String> {
    let dir = folder_of(vault_path);
    links_in(content)
        .iter()
        .filter(|link| !is_wikilink(content, link))
        .filter_map(|link| {
            let path = link.target.split('#').next().unwrap_or_default();
            let path = unescape_link_path(path);
            (names_folders(&path) && !is_dotted(&path) && !path.starts_with('/'))
                .then(|| from_folder(&dir, &path))
                .flatten()
        })
        .collect()
}

/// Where a link written as a path from the folder `old_dir` points when it
/// is written from `new_dir` instead. `None` for a link that isn't such a
/// path: a name, a path from the vault root, or a path with folders in it
/// that names no file from `old_dir`.
fn rebased_path(
    written: &Written,
    old_dir: &[&str],
    new_dir: &[&str],
    exists: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let path = if written.markdown {
        unescape_link_path(written.path)
    } else {
        std::borrow::Cow::Borrowed(written.path)
    };
    if path.starts_with('/') {
        return None;
    }
    let named = from_folder(old_dir, &path)?;
    if !is_dotted(&path) && !(written.markdown && names_folders(&path) && exists(&named)) {
        return None;
    }
    let relative = relative_path(new_dir, &named);
    Some(if path.starts_with("./") && !relative.starts_with("../") {
        format!("./{relative}")
    } else {
        relative
    })
}

/// Whether a link path is written relative to its note's folder in so many
/// words.
fn is_dotted(path: &str) -> bool {
    path.starts_with("./") || path.starts_with("../")
}

/// Whether a link path has a folder in it, rather than being a name alone.
fn names_folders(path: &str) -> bool {
    path.trim_matches('/').contains('/')
}

/// The vault path `path` names when read from the folder `dir`, or `None`
/// when its `..` climb out of the vault.
fn from_folder(dir: &[&str], path: &str) -> Option<String> {
    let mut named: Vec<&str> = dir.to_vec();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                named.pop()?;
            }
            segment => named.push(segment),
        }
    }
    Some(named.join("/"))
}

/// Whether `link` is written as a wikilink or embed, `[[x]]` or `![[x]]`.
fn is_wikilink(content: &str, link: &Link) -> bool {
    let end = link.position.offset + link.position.length;
    content
        .get(link.position.offset..end)
        .is_some_and(|span| open_bracket(span).is_some())
}

/// The folders a vault path's file is in, outermost first.
fn folder_of(vault_path: &str) -> Vec<&str> {
    let mut folder: Vec<&str> = vault_path.split('/').filter(|s| !s.is_empty()).collect();
    folder.pop();
    folder
}

/// The path of one link, as it is written and as [`repath`] hands it to the
/// caller's policy: `Folder/Note`, `./note.md`, `/wiki/My Note.md`. Without
/// any `#fragment`, alias or title, and with a Markdown link's percent
/// escapes decoded.
struct Written<'a> {
    path: &'a str,
    /// A Markdown link destination, inline or in a reference definition,
    /// rather than the inside of a wikilink or embed.
    markdown: bool,
}

/// Give each of `links`, which must be spans of `content` as the parser
/// reported them, the path `new_path` returns for the one it has now. `None`
/// leaves a link as it is.
///
/// This is the mechanical half of every rewrite: finding the path inside
/// the link, keeping what surrounds it (the embed marker, a fragment, an
/// alias, a title) as written, and writing the new path the way that kind of
/// link carries one. Which path to write is the policy's.
///
/// A reference link, `[x][ref]`, holds no destination of its own; the
/// definition it goes through, `[ref]: old.md`, does. Rewriting that
/// definition re-points every link through it at once.
fn repath(
    content: &str,
    links: &[Link],
    new_path: impl Fn(&Written) -> Option<String>,
) -> VaultResult<String> {
    use turbovault_parser::{FrontmatterFormat, frontmatter_block};
    let unsafe_edit = || {
        Error::validation_error(
            "Cannot safely rewrite a link or property. No changes were applied.".to_owned(),
        )
    };
    let mut destinations = turbovault_parser::DestinationMap::new(content);
    let block = frontmatter_block(content);
    let mut edits = BTreeMap::new();
    let mut expected = BTreeMap::new();
    let mut property_edit = false;
    let mut toml = None;
    for link in links {
        let path = link.target.split('#').next().unwrap_or_default();
        let Some(mut replacement) = new_path(&Written {
            path,
            markdown: !is_wikilink(content, link),
        }) else {
            continue;
        };
        let dest = destinations.locate(link).ok_or_else(unsafe_edit)?;
        let range = dest.path;
        expected.insert(
            range.start,
            if dest.wiki {
                replacement.clone()
            } else {
                escape_link_path(&replacement)
            },
        );
        if dest.angled {
            replacement = replacement
                .replace('%', "%25")
                .replace('<', "%3C")
                .replace('>', "%3E")
                .replace('#', "%23");
        } else if !dest.wiki {
            replacement = markdown_link_path(&replacement);
        }
        if let Some(b) = block.as_ref().filter(|b| b.content.contains(&range.start)) {
            property_edit = true;
            if b.format == FrontmatterFormat::Yaml {
                replacement =
                    Quoting::at(&content[b.content.clone()], range.start - b.content.start)
                        .escape(replacement);
            } else if b.format == FrontmatterFormat::Json {
                let scalars = turbovault_parser::json_string_ranges(content);
                let index = scalars.partition_point(|s| s.end <= range.start);
                scalars
                    .get(index)
                    .filter(|s| s.contains(&range.start) && s.end >= range.end)
                    .ok_or_else(unsafe_edit)?;
                replacement = Quoting::Double.escape(replacement);
            } else {
                let scalars =
                    toml.get_or_insert_with(|| turbovault_parser::toml_string_ranges(content));
                let index = scalars.partition_point(|s| s.end <= range.start);
                let scalar = scalars
                    .get(index)
                    .filter(|s| s.contains(&range.start) && s.end >= range.end)
                    .ok_or_else(unsafe_edit)?;
                let raw = &content[scalar.clone()];
                if raw.starts_with('\'') {
                    // TOML multiline literal strings can contain apostrophes.
                    if replacement.contains('\'') && !raw.starts_with("'''") {
                        for pos in [scalar.start, scalar.end - 1] {
                            edits.insert(pos, (pos + 1, "'''".to_owned()));
                        }
                    }
                } else {
                    replacement = Quoting::Double.escape(replacement);
                }
            }
        }
        let edit = (range.end, replacement);
        match edits.entry(range.start) {
            std::collections::btree_map::Entry::Occupied(old) if *old.get() != edit => {
                return Err(unsafe_edit());
            }
            slot => {
                slot.or_insert(edit);
            }
        }
    }
    if edits.is_empty() {
        return Ok(content.to_owned());
    }
    let mut out = String::with_capacity(content.len());
    let mut cursor = 0;
    for (start, (end, replacement)) in edits {
        out.push_str(content.get(cursor..start).ok_or_else(unsafe_edit)?);
        out.push_str(&replacement);
        cursor = end;
    }
    out.push_str(content.get(cursor..).ok_or_else(unsafe_edit)?);
    if property_edit {
        let properties = |source: &str| {
            let b = frontmatter_block(source)?;
            let text = &source[b.content];
            match b.format {
                FrontmatterFormat::Yaml => {
                    turbovault_parser::parse_frontmatter_yaml::<serde_json::Value>(text).ok()
                }
                FrontmatterFormat::Toml => turbovault_parser::parse_frontmatter_toml(text)
                    .ok()
                    .map(serde_json::Value::Object),
                FrontmatterFormat::Json => turbovault_parser::parse_frontmatter_json(text)
                    .ok()
                    .map(serde_json::Value::Object),
                _ => None,
            }
        };
        let before = properties(content).ok_or_else(unsafe_edit)?;
        let after = properties(&out).ok_or_else(unsafe_edit)?;
        if !same_structure(&before, &after) {
            return Err(unsafe_edit());
        }
    }
    // A syntactically valid property can still change a link's meaning.
    // Compare every occurrence, including all uses of a shared definition,
    // against the original inventory with only the planned paths changed.
    let before = links_in(content);
    let after = links_in(&out);
    if before.len() != after.len() {
        return Err(unsafe_edit());
    }
    for (original, actual) in before.iter().zip(after) {
        let planned = destinations
            .locate(original)
            .and_then(|dest| expected.get(&dest.path.start));
        let (path, fragment) = original
            .target
            .split_at(original.target.find('#').unwrap_or(original.target.len()));
        let (new_path, new_fragment) = actual
            .target
            .split_at(actual.target.find('#').unwrap_or(actual.target.len()));
        if actual.type_ != original.type_
            || new_path != planned.map_or(path, String::as_str)
            || new_fragment != fragment
        {
            return Err(unsafe_edit());
        }
    }
    Ok(out)
}

fn same_structure(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value::*;
    match (a, b) {
        (Object(a), Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|w| same_structure(v, w)))
        }
        (Array(a), Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(v, w)| same_structure(v, w))
        }
        (String(_), String(_)) => true,
        _ => a == b,
    }
}

/// How the YAML scalar a link sits in is quoted, which decides how text
/// written into it has to be escaped. A new note name holding the quote
/// character would otherwise end the scalar early, and the note's whole
/// front matter would stop parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quoting {
    /// Not in front matter, or in a plain or block scalar, where text is
    /// written as it is.
    None,
    /// In a single-quoted scalar, where `'` is written `''`.
    Single,
    /// In a double-quoted scalar, where `"` and `\` take a backslash.
    Double,
}

impl Quoting {
    /// `text`, as this kind of scalar writes it.
    fn escape(self, text: String) -> String {
        match self {
            Quoting::None => text,
            Quoting::Single => text.replace('\'', "''"),
            Quoting::Double => text.replace('\\', "\\\\").replace('"', "\\\""),
        }
    }

    /// The quoting of the scalar holding byte `at` of `yaml`, the text of a
    /// YAML front matter block.
    ///
    /// This reads only as much YAML as that takes: where a quoted scalar
    /// opens and closes, comments, and block scalars (`|`, `>`), whose text
    /// is literal. A quote opens a scalar only where a value can start, so
    /// the apostrophe in `title: Parent's notes` is text.
    fn at(yaml: &str, at: usize) -> Self {
        let mut quoting = Quoting::None;
        // The indentation of the line that opened a block scalar, inside one.
        let mut block: Option<usize> = None;
        let mut line_start = 0;
        for line in yaml.split_inclusive('\n') {
            let text = line.trim_end_matches(['\n', '\r']);
            let indent = text.len() - text.trim_start_matches(' ').len();
            if quoting == Quoting::None
                && let Some(parent) = block
            {
                if text.trim().is_empty() || indent > parent {
                    if at < line_start + line.len() {
                        return Quoting::None;
                    }
                    line_start += line.len();
                    continue;
                }
                block = None;
            }

            let mut value_start = true;
            let mut chars = text.char_indices().peekable();
            while let Some((i, c)) = chars.next() {
                if line_start + i >= at {
                    return quoting;
                }
                let next = chars.peek().map(|&(_, next)| next);
                match quoting {
                    Quoting::Single if c == '\'' && next == Some('\'') => {
                        chars.next();
                    }
                    Quoting::Single if c == '\'' => quoting = Quoting::None,
                    Quoting::Double if c == '\\' => {
                        chars.next();
                    }
                    Quoting::Double if c == '"' => quoting = Quoting::None,
                    Quoting::Single | Quoting::Double => {}
                    Quoting::None => match c {
                        '\'' if value_start => quoting = Quoting::Single,
                        '"' if value_start => quoting = Quoting::Double,
                        '|' | '>' if value_start && opens_block_scalar(&text[i..]) => {
                            block = Some(indent);
                            break;
                        }
                        // A comment runs to the end of the line.
                        '#' if i == 0 || text[..i].ends_with([' ', '\t']) => break,
                        ' ' | '\t' => {}
                        ',' | '[' | '{' => value_start = true,
                        ':' | '-' | '?' if next.is_none_or(|next| next == ' ' || next == '\t') => {
                            value_start = true
                        }
                        _ => value_start = false,
                    },
                }
            }
            line_start += line.len();
            if at < line_start {
                return quoting;
            }
        }
        quoting
    }
}

/// Whether `rest`, from a `|` or `>` to the end of its line, is a block
/// scalar header: the indicator, an optional chomping sign and indentation
/// digit in either order, then nothing but a comment.
fn opens_block_scalar(rest: &str) -> bool {
    let header = rest[1..].split(" #").next().unwrap_or_default().trim();
    header.len() <= 2
        && header
            .chars()
            .all(|c| c == '+' || c == '-' || c.is_ascii_digit())
}

/// The path a link that names the note `old_parts` takes once the note is at
/// `new_path` (a vault path without `.md`), in the form it was written in.
/// `None` for a link that names another note, and for a relative Markdown
/// link when the folder it is relative to (`source_dir`) isn't known.
///
/// A link by name alone stays one only while `name_reaches_it` (see
/// [`Moved::name_reaches_it`]); otherwise it takes the vault path.
fn moved_path(
    written: &Written,
    source_dir: Option<&[&str]>,
    old_parts: &[String],
    new_path: &str,
    name_reaches_it: bool,
) -> Option<String> {
    moved_path_between(
        written,
        source_dir,
        source_dir,
        old_parts,
        new_path,
        name_reaches_it,
    )
}

/// [`moved_path`] for a link in a note that is itself moving: the link was
/// written to be read from `read_dir`, and is rewritten to be read from
/// `write_dir`. For every other note the two are the same folder.
fn moved_path_between(
    written: &Written,
    read_dir: Option<&[&str]>,
    write_dir: Option<&[&str]>,
    old_parts: &[String],
    new_path: &str,
    name_reaches_it: bool,
) -> Option<String> {
    let path = written.path;
    let parts = normalize_link_target(path)?;
    let names_old = if parts.len() == 1 {
        old_parts.last() == parts.first()
    } else {
        old_parts.ends_with(&parts)
    };
    if !names_old {
        return None;
    }
    let extension = if has_md_extension(path.trim_end()) {
        ".md"
    } else {
        ""
    };
    let by_name = if name_reaches_it {
        basename(new_path)
    } else {
        new_path
    };

    if !written.markdown {
        return Some(if parts.len() == 1 {
            format!("{by_name}{extension}")
        } else {
            let root = if path.starts_with('/') { "/" } else { "" };
            format!("{root}{new_path}{extension}")
        });
    }

    let dotted = path.starts_with("./") || path.starts_with("../");
    let from_source = read_dir.is_some_and(|dir| resolve_from(dir, path) == old_parts);
    Some(if path.starts_with('/') {
        format!("/{new_path}{extension}")
    } else if dotted || (parts.len() > 1 && from_source) {
        let relative = relative_path(write_dir?, &format!("{new_path}{extension}"));
        if path.starts_with("./") && !relative.starts_with("../") {
            format!("./{relative}")
        } else {
            relative
        }
    } else if parts.len() == 1 {
        format!("{by_name}{extension}")
    } else {
        format!("{new_path}{extension}")
    })
}

/// Whether `span` is written as a Markdown link, `[text]...`, or as a
/// Markdown-style embed, `![alt]...`.
fn is_markdown_link(span: &str) -> bool {
    span.strip_prefix('!').unwrap_or(span).starts_with('[')
}

/// The note `path` names when read from the folder `dir`, as the lowercased,
/// `.md`-stripped components [`parts_of`] gives a vault path.
fn resolve_from(dir: &[&str], path: &str) -> Vec<String> {
    // `dir` holds a vault path's names and `path` is a link's, which keeps a
    // `#` in a name escaped. The folder's names are escaped to match.
    let mut resolved: Vec<String> = dir.iter().map(|name| escape_link_path(name)).collect();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                resolved.pop();
            }
            segment => resolved.push(segment.to_string()),
        }
    }
    normalize_link_target(&strip_md(&resolved.join("/"))).unwrap_or_default()
}

/// `target` (a vault path) as a path relative to the folder `dir`.
fn relative_path(dir: &[&str], target: &str) -> String {
    let target: Vec<&str> = target.split('/').filter(|s| !s.is_empty()).collect();
    let common = dir.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let mut parts = vec![".."; dir.len() - common];
    parts.extend(&target[common..]);
    parts.join("/")
}

/// Wrap exactly `links`, which must be spans of `content` as the parser
/// reported them, in `~~ ~~`. A span already wrapped is left as it is.
pub fn wrap_links_as_stale(content: &str, links: &[Link]) -> String {
    let mut spans = link_spans(links);
    spans.retain(|span| {
        content.get(span.clone()).is_some()
            && !(content[..span.start].ends_with("~~") && content[span.end..].starts_with("~~"))
    });
    splice(content, spans, |span| {
        // A wikilink, embed or Markdown link of any form starts with a
        // bracket, after the `!` of an embed; anything else is not a span
        // the parser reported as a link.
        if !is_markdown_link(span) {
            return None;
        }
        Some(format!("~~{span}~~"))
    })
}

/// The links in `content` that name `vault_path` by basename or by path,
/// case-insensitively. Without the link graph there is no way to tell which
/// of two same-named notes a bare `[[Note]]` means, so this takes it to mean
/// this one; the move and delete paths resolve through the graph instead.
fn links_named(content: &str, vault_path: &str) -> Vec<Link> {
    let target = parts_of(vault_path);
    links_in(content)
        .into_iter()
        .filter(|link| {
            normalize_link_target(&link.target).is_some_and(|parts| {
                (parts.len() == 1 && target.last() == parts.first()) || target.ends_with(&parts)
            })
        })
        .collect()
}

fn link_spans(links: &[Link]) -> Vec<Range<usize>> {
    links
        .iter()
        .map(|link| {
            let start = link.position.offset;
            start..start.saturating_add(link.position.length)
        })
        .collect()
}

/// Replace each span with `edit(text)`, where it returns one
/// (`start` is the span's byte offset in `content`). Spans
/// are applied back to front so earlier offsets stay valid; a span that is
/// not text of `content`, or that overlaps one already edited, is skipped
/// rather than trusted.
fn splice(
    content: &str,
    mut spans: Vec<Range<usize>>,
    edit: impl Fn(&str) -> Option<String>,
) -> String {
    spans.retain(|span| content.get(span.clone()).is_some());
    spans.sort_unstable_by_key(|span| (span.start, span.end));
    spans.dedup();

    let mut out = content.to_string();
    let mut floor = usize::MAX;
    for span in spans.into_iter().rev() {
        if span.end > floor {
            continue;
        }
        if let Some(replacement) = edit(&content[span.clone()]) {
            floor = span.start;
            out.replace_range(span, &replacement);
        }
    }
    out
}

/// Split a wikilink span into its opening (`[[` or `![[`) and the rest.
fn open_bracket(span: &str) -> Option<(&'static str, &str)> {
    if let Some(rest) = span.strip_prefix("![[") {
        Some(("![[", rest))
    } else {
        span.strip_prefix("[[").map(|rest| ("[[", rest))
    }
}

/// A vault path as the lowercased, `.md`-stripped components the link graph
/// resolves against.
fn parts_of(vault_path: &str) -> Vec<String> {
    // A `#` in a vault path is part of a name. Escaped, it isn't read as
    // the start of a link's fragment.
    normalize_link_target(&escape_link_path(&strip_md(vault_path))).unwrap_or_default()
}

fn has_md_extension(p: &str) -> bool {
    p.get(p.len().saturating_sub(3)..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".md"))
}

fn strip_md(p: &str) -> String {
    // tlx.10/[17]: case-insensitive — a path ending in `.MD`/`.Md` must still
    // strip to the bare stem, else moving `Foo.MD` looks for `[[Foo.MD]]` and
    // leaves backlinks unrewritten. A matched ascii `.md` suffix guarantees
    // `len - 3` is a char boundary.
    if has_md_extension(p) {
        p[..p.len() - 3].to_string()
    } else {
        p.to_string()
    }
}

fn basename(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_verifies_the_decoded_destinations_before_publication() {
        let text = "[![photo](Old.md)](Old.md#Part) [[Old|name]] [ref][]\r\n\r\n[ref]: <Old.md>\r\n[unused]: Old.md";
        assert_eq!(
            try_retarget_links(text, "Old", "My New").unwrap(),
            "[![photo](My%20New.md)](My%20New.md#Part) [[My New|name]] [ref][]\r\n\r\n[ref]: <My New.md>\r\n[unused]: Old.md"
        );
        assert!(try_retarget_links(text, "Old", "New|accidental alias").is_err());
        assert_eq!(retarget_links(text, "Old", "New|accidental alias"), text);
    }

    #[test]
    fn rewrites_bare_basename() {
        let out = rewrite_wikilinks("see [[old]] for more", "old.md", "new.md");
        assert_eq!(out, "see [[new]] for more");
    }

    #[test]
    fn rewrites_path_prefix() {
        let out = rewrite_wikilinks("see [[wiki/old]] for more", "wiki/old.md", "wiki/new.md");
        assert_eq!(out, "see [[wiki/new]] for more");
    }

    #[test]
    fn rewrites_alias_form() {
        let out = rewrite_wikilinks("see [[old|My Alias]]", "old.md", "new.md");
        assert_eq!(out, "see [[new|My Alias]]");
    }

    #[test]
    fn rewrites_section_anchor() {
        let out = rewrite_wikilinks("see [[old#Header]]", "old.md", "new.md");
        assert_eq!(out, "see [[new#Header]]");
    }

    #[test]
    fn rewrites_block_anchor() {
        let out = rewrite_wikilinks("see [[old#^block-id]]", "old.md", "new.md");
        assert_eq!(out, "see [[new#^block-id]]");
    }

    #[test]
    fn rewrites_embed_form() {
        let out = rewrite_wikilinks("![[old]]", "old.md", "new.md");
        assert_eq!(out, "![[new]]");
    }

    #[test]
    fn rewrites_embed_with_section() {
        let out = rewrite_wikilinks("![[old#Header]]", "old.md", "new.md");
        assert_eq!(out, "![[new#Header]]");
    }

    #[test]
    fn does_not_rewrite_partial_basename_match() {
        // `[[older]]` is a different target — must NOT be rewritten when
        // we rewrite `old` -> `new`.
        let out = rewrite_wikilinks("see [[older]] and [[old]]", "old.md", "new.md");
        assert_eq!(out, "see [[older]] and [[new]]");
    }

    #[test]
    fn does_not_rewrite_suffix_match() {
        // `[[my-old]]` is a different target.
        let out = rewrite_wikilinks("see [[my-old]] vs [[old]]", "old.md", "new.md");
        assert_eq!(out, "see [[my-old]] vs [[new]]");
    }

    #[test]
    fn rewrites_multiple_matches_in_one_file() {
        let out = rewrite_wikilinks(
            "first [[old]], second [[old|alias]], third ![[old#Sec]]",
            "old.md",
            "new.md",
        );
        assert_eq!(
            out,
            "first [[new]], second [[new|alias]], third ![[new#Sec]]"
        );
    }

    #[test]
    fn passthrough_when_no_matches() {
        let original = "no wikilinks here, just text";
        let out = rewrite_wikilinks(original, "old.md", "new.md");
        assert_eq!(out, original);
    }

    #[test]
    fn rewrites_path_form_when_source_uses_path_target_uses_basename() {
        // Source uses bare basename; the rewrite still applies because
        // basename-form rewrites also run.
        let out = rewrite_wikilinks("use [[old]] here", "wiki/old.md", "concepts/new.md");
        assert_eq!(out, "use [[new]] here");
    }

    #[test]
    fn rewrites_path_form_keeps_path_target_when_directory_changes() {
        // Source uses `wiki/old`; the rewrite produces `concepts/new`.
        let out = rewrite_wikilinks("use [[wiki/old]] here", "wiki/old.md", "concepts/new.md");
        assert_eq!(out, "use [[concepts/new]] here");
    }

    #[test]
    fn rewrites_uppercase_md_extension() {
        // tlx.10/[17]: moving `Foo.MD` must still target the bare `[[Foo]]`
        // link, not look for a non-existent `[[Foo.MD]]`.
        let out = rewrite_wikilinks("see [[Foo]] here", "Foo.MD", "Bar.md");
        assert_eq!(out, "see [[Bar]] here");
    }

    #[test]
    fn rewrites_regex_special_chars_in_basename() {
        // A filename with regex metacharacters like `+` or `.` should be
        // escaped before being inserted into the rewrite regex.
        let out = rewrite_wikilinks("see [[c++]]", "c++.md", "rust.md");
        assert_eq!(out, "see [[rust]]");
    }

    #[test]
    fn rewrites_regardless_of_case() {
        // #88: Obsidian (and the link graph) resolve targets case-insensitively.
        let out = rewrite_wikilinks(
            "see [[Old Note]] and [[OLD NOTE|x]]",
            "old note.md",
            "new note.md",
        );
        assert_eq!(out, "see [[new note]] and [[new note|x]]");
    }

    #[test]
    fn keeps_an_explicit_md_extension() {
        let out = rewrite_wikilinks(
            "see [[old.md]] and [[wiki/old.MD#H]]",
            "wiki/old.md",
            "wiki/new.md",
        );
        assert_eq!(out, "see [[new.md]] and [[wiki/new.md#H]]");
    }

    #[test]
    fn rewrites_the_target_of_a_table_escaped_alias() {
        let out = rewrite_wikilinks("| [[old\\|shown]] |", "old.md", "new.md");
        assert_eq!(out, "| [[new\\|shown]] |");
    }

    #[test]
    fn rewrites_a_path_suffix_to_the_full_new_path() {
        let out = rewrite_wikilinks("[[sub/old]]", "a/sub/old.md", "b/new.md");
        assert_eq!(out, "[[b/new]]");
    }

    // -------- tlx.3: code-aware masking --------

    #[test]
    fn does_not_rewrite_inside_fenced_code() {
        let input = "before [[old]]\n```\nexample [[old]] in code\n```\nafter [[old]]";
        let out = rewrite_wikilinks(input, "old.md", "new.md");
        assert_eq!(
            out,
            "before [[new]]\n```\nexample [[old]] in code\n```\nafter [[new]]"
        );
    }

    #[test]
    fn does_not_rewrite_inside_inline_code() {
        let out = rewrite_wikilinks("real [[old]] but `[[old]]` literal", "old.md", "new.md");
        assert_eq!(out, "real [[new]] but `[[old]]` literal");
    }

    #[test]
    fn does_not_rewrite_tilde_fenced_code() {
        let input = "~~~\n[[old]]\n~~~\nplain [[old]]";
        let out = rewrite_wikilinks(input, "old.md", "new.md");
        assert_eq!(out, "~~~\n[[old]]\n~~~\nplain [[new]]");
    }

    #[test]
    fn wrap_stale_skips_fenced_code() {
        let input = "see [[old]]\n```\ncode [[old]]\n```";
        let out = wrap_wikilinks_as_stale(input, "old.md");
        assert_eq!(out, "see ~~[[old]]~~\n```\ncode [[old]]\n```");
    }

    // -------- turbovault-oz6: stale-callout wrapper --------

    #[test]
    fn wrap_stale_bare_basename() {
        let out = wrap_wikilinks_as_stale("see [[old]] here", "old.md");
        assert_eq!(out, "see ~~[[old]]~~ here");
    }

    #[test]
    fn wrap_stale_with_alias() {
        let out = wrap_wikilinks_as_stale("see [[old|My Alias]] here", "old.md");
        assert_eq!(out, "see ~~[[old|My Alias]]~~ here");
    }

    #[test]
    fn wrap_stale_with_section() {
        let out = wrap_wikilinks_as_stale("see [[old#Header]] here", "old.md");
        assert_eq!(out, "see ~~[[old#Header]]~~ here");
    }

    #[test]
    fn wrap_stale_embed() {
        let out = wrap_wikilinks_as_stale("![[old]]", "old.md");
        assert_eq!(out, "~~![[old]]~~");
    }

    #[test]
    fn wrap_stale_path_prefix() {
        let out = wrap_wikilinks_as_stale("see [[wiki/old]]", "wiki/old.md");
        // Path-form wrapped; basename pass does NOT re-wrap because the
        // already-wrapped guard fires on the inner `old` match (its prefix
        // is now `/` plus our `~~`).
        assert!(out.contains("~~[[wiki/old]]~~"));
    }

    #[test]
    fn wrap_stale_idempotent() {
        let already = "see ~~[[old]]~~ here";
        let out = wrap_wikilinks_as_stale(already, "old.md");
        assert_eq!(out, already, "already-wrapped links must not double-wrap");
    }

    #[test]
    fn wrap_stale_skips_partial_basename_match() {
        let out = wrap_wikilinks_as_stale("see [[older]] and [[old]]", "old.md");
        assert_eq!(out, "see [[older]] and ~~[[old]]~~");
    }

    #[test]
    fn wrap_stale_multiple_links() {
        let out = wrap_wikilinks_as_stale(
            "first [[old]] then [[old|alias]] then ![[old#Sec]]",
            "old.md",
        );
        assert_eq!(
            out,
            "first ~~[[old]]~~ then ~~[[old|alias]]~~ then ~~![[old#Sec]]~~"
        );
    }

    #[test]
    fn wrap_stale_no_matches_passes_through() {
        let original = "no wikilinks here";
        let out = wrap_wikilinks_as_stale(original, "old.md");
        assert_eq!(out, original);
    }

    // ==================== Markdown images ====================

    #[test]
    fn markdown_images_are_rewritten_like_links() {
        let content = "![d](assets/diagram.svg) ![d](<assets/diagram.svg> \"t\") ![r][i] [![d](diagram.svg)](https://example.com)\n\n[i]: ./assets/diagram.svg\n";
        assert_eq!(
            move_from(
                "index.md",
                content,
                "assets/diagram.svg",
                "assets/flow chart.svg"
            ),
            "![d](assets/flow%20chart.svg) ![d](<assets/flow chart.svg> \"t\") ![r][i] [![d](flow%20chart.svg)](https://example.com)\n\n[i]: ./assets/flow%20chart.svg\n"
        );
    }

    #[test]
    fn wrap_stale_markdown_image() {
        let out = wrap_wikilinks_as_stale("![x](old.md) and `![x](old.md)`", "old.md");
        assert_eq!(out, "~~![x](old.md)~~ and `![x](old.md)`");
    }

    // ==================== A name another note answers to ====================

    #[test]
    fn a_link_by_name_takes_the_vault_path_when_the_name_is_not_the_notes_alone() {
        let content = "[[notes]] [[notes#Part|shown]] ![[notes.md]] [n](notes.md) [p](B/notes.md) [[B/notes]]";
        let links = links_in(content);
        let moved = |name_reaches_it| Moved {
            old: "Projects/B/notes.md",
            new: "Projects/B/README.md",
            name_reaches_it,
        };
        assert_eq!(
            rewrite_links_to_moved("index.md", content, &links, &moved(true)).unwrap(),
            "[[README]] [[README#Part|shown]] ![[README.md]] [n](README.md) [p](Projects/B/README.md) [[Projects/B/README]]"
        );
        assert_eq!(
            rewrite_links_to_moved("index.md", content, &links, &moved(false)).unwrap(),
            "[[Projects/B/README]] [[Projects/B/README#Part|shown]] ![[Projects/B/README.md]] [n](Projects/B/README.md) [p](Projects/B/README.md) [[Projects/B/README]]"
        );
    }

    // ==================== A moved note's own links ====================

    /// `rewrite_own_links` for a vault of `notes` (vault paths), where a
    /// name means the note of that name and a path the note at that path.
    fn own_links(content: &str, old: &str, new: &str, notes: &[&str]) -> String {
        let resolve = |from: &str, moved_to: Option<&str>, target: &str| -> Option<String> {
            let path = target.trim_start_matches('/');
            let dotted = is_dotted(path);
            let wanted = if dotted {
                from_folder(&folder_of(from), path)?
            } else {
                path.to_string()
            };
            let wanted = strip_md(&wanted).to_lowercase();
            notes
                .iter()
                .map(|note| match moved_to {
                    Some(to) if *note == old => to,
                    _ => note,
                })
                .find(|note| {
                    let note = strip_md(note).to_lowercase();
                    if dotted || wanted.contains('/') {
                        note == wanted
                    } else {
                        basename(&note) == wanted
                    }
                })
                .map(|note| note.to_string())
        };
        rewrite_own_links(
            content,
            &OwnLinks {
                moved: Moved {
                    old,
                    new,
                    name_reaches_it: true,
                },
                before: &|target| resolve(old, None, target),
                after: &|target| resolve(new, Some(new), target),
                exists: &|path| notes.contains(&path),
            },
        )
        .unwrap()
    }

    #[test]
    fn a_moved_notes_links_to_itself_take_its_new_name() {
        let content =
            "See [[old#Part]], [[wiki/old|me]], [above](old.md#Part) and [here](./old.md).";
        assert_eq!(
            own_links(content, "wiki/old.md", "wiki/new.md", &["wiki/old.md"]),
            "See [[new#Part]], [[wiki/new|me]], [above](new.md#Part) and [here](./new.md)."
        );
        assert_eq!(
            own_links(
                content,
                "wiki/old.md",
                "archive/2024/new.md",
                &["wiki/old.md"]
            ),
            "See [[new#Part]], [[archive/2024/new|me]], [above](new.md#Part) and [here](./new.md)."
        );
    }

    #[test]
    fn a_moved_notes_relative_links_are_written_from_its_new_folder() {
        let notes = [
            "wiki/old.md",
            "wiki/sib.md",
            "top.md",
            "wiki/sub/deep.md",
            "other/far.md",
        ];
        let content = "[s](./sib.md) [p](../top.md) [c](sub/deep.md#Part) [v](other/far.md) [n](sib.md) [[sib]] [[../top]]";
        assert_eq!(
            own_links(content, "wiki/old.md", "archive/2024/new.md", &notes),
            "[s](../../wiki/sib.md) [p](../../top.md) [c](../../wiki/sub/deep.md#Part) [v](other/far.md) [n](sib.md) [[sib]] [[../../top]]"
        );
        // Up a folder: the paths get shorter, and `./` stays where it was.
        assert_eq!(
            own_links(content, "wiki/old.md", "new.md", &notes),
            "[s](./wiki/sib.md) [p](top.md) [c](wiki/sub/deep.md#Part) [v](other/far.md) [n](sib.md) [[sib]] [[top]]"
        );
        // A rename in place moves no relative link.
        assert_eq!(
            own_links(content, "wiki/old.md", "wiki/new.md", &notes),
            content
        );
    }

    #[test]
    fn folder_relative_candidates_are_markdown_paths_with_folders() {
        let content = "[a](sub/deep.md#Part) [b](My%20Dir/x.md) [c](./sib.md) [d](sib.md) [[sub/wiki]] [e](/root/x.md)";
        assert_eq!(
            folder_relative_candidates(content, "wiki/old.md"),
            ["wiki/sub/deep.md", "wiki/My Dir/x.md"]
        );
    }

    // ==================== Links in properties ====================

    #[test]
    fn a_new_name_is_escaped_for_the_scalar_it_is_written_into() {
        let content = "---\nup: '[[Parent]]'\nsee: \"[[Parent|shown]]\"\nsource: \"[Paper](Parent.md)\"\nplain: [[Parent]]\nnote: |\n  Text with '[[Parent]]' in it.\n---\nBody [[Parent]]\n";
        assert_eq!(
            move_from("child.md", content, "Parent.md", "Parent's \"big\" plan.md"),
            "---\nup: '[[Parent''s \"big\" plan]]'\nsee: \"[[Parent's \\\"big\\\" plan|shown]]\"\nsource: \"[Paper](Parent's%20\\\"big\\\"%20plan.md)\"\nplain: [[Parent's \"big\" plan]]\nnote: |\n  Text with '[[Parent's \"big\" plan]]' in it.\n---\nBody [[Parent's \"big\" plan]]\n"
        );
    }

    #[test]
    fn rewritten_properties_still_parse() {
        for (property, new_name) in [
            ("up: '[[Parent]]'", "Parent's notes.md"),
            ("up: \"[[Parent]]\"", "The \"big\" plan.md"),
            ("up: \"[[Parent]]\"", "Back\\slash.md"),
            (
                "related:\n  - '[[Parent]]'\n  - \"[[Parent#Part]]\"",
                "It's \"quoted\".md",
            ),
            (
                "related: ['[[Parent]]', \"[[Parent]]\"]",
                "It's \"quoted\".md",
            ),
        ] {
            let content = format!("---\ntags: [project]\n{property}\n---\n# Child\n");
            let rewritten = move_from("child.md", &content, "Parent.md", new_name);
            assert_ne!(rewritten, content, "{property}");
            let block = turbovault_parser::frontmatter_block(&rewritten).unwrap();
            let parsed: serde_json::Value =
                turbovault_parser::parse_frontmatter_yaml(&rewritten[block.content])
                    .unwrap_or_else(|error| panic!("{rewritten}: {error}"));
            assert_eq!(
                parsed["tags"],
                serde_json::json!(["project"]),
                "{rewritten}"
            );
        }
    }

    #[test]
    fn quoting_follows_yaml_scalars() {
        let yaml = "a: 'one'' two'\nb: \"x \\\" y\"\nc: it's plain # 'comment'\nd: >-\n  'folded'\ne: 'multi\n  line'\n";
        let at = |needle: &str| Quoting::at(yaml, yaml.find(needle).unwrap());
        assert_eq!(at("two"), Quoting::Single);
        assert_eq!(at("y\""), Quoting::Double);
        assert_eq!(at("plain"), Quoting::None);
        assert_eq!(at("comment"), Quoting::None);
        assert_eq!(at("folded"), Quoting::None);
        assert_eq!(at("line"), Quoting::Single);
        assert_eq!(at("e:"), Quoting::None);
    }

    // ==================== retarget_links ====================

    #[test]
    fn retarget_changes_links_and_nothing_else() {
        let note = "\
---
title: Planning notes
---
# Planning

See [[Plan]] and [[Plan|the plan]]. The Plan is due Friday.
A different note: [[Planning Poker]].

```sh
cp Plan.md backup/
```
";
        let expected = note
            .replace("[[Plan]]", "[[Roadmap]]")
            .replace("[[Plan|the plan]]", "[[Roadmap|the plan]]");
        assert_eq!(retarget_links(note, "Plan", "Roadmap"), expected);
    }

    #[test]
    fn retarget_keeps_each_links_form() {
        let note =
            "![[plan#Goals]] [a](Plan.md) [b](./plan.md#Goals) [c](<Plan.md> \"t\") [[PLAN.md]]";
        assert_eq!(
            retarget_links(note, "Plan", "Road Map"),
            "![[Road Map#Goals]] [a](Road%20Map.md) [b](Road%20Map.md#Goals) [c](<Road Map.md> \"t\") [[Road Map.md]]"
        );
    }

    #[test]
    fn retarget_takes_the_target_as_written() {
        // `wiki/Plan` and `../Plan` are other paths than `Plan`, and may be
        // other notes.
        let note = "[[Plan]] [[wiki/Plan]] [x](../Plan.md) [y][r]\n\n[r]: Plan.md\n";
        assert_eq!(
            retarget_links(note, "Plan.md", "Archive/Roadmap"),
            "[[Archive/Roadmap]] [[wiki/Plan]] [x](../Plan.md) [y][r]\n\n[r]: Archive/Roadmap.md\n"
        );
        assert_eq!(
            retarget_links(note, "wiki/Plan", "Roadmap"),
            "[[Plan]] [[Roadmap]] [x](../Plan.md) [y][r]\n\n[r]: Plan.md\n"
        );
    }

    // ==================== Markdown links ====================

    /// `rewrite_links_from` over every link `links_in` finds, the way the move
    /// path calls it.
    fn move_from(source: &str, content: &str, old: &str, new: &str) -> String {
        rewrite_links_from(source, content, &links_in(content), old, new)
    }

    #[test]
    fn markdown_link_keeps_its_form() {
        let content = "[a](old.md) [b](wiki/old.md#Part) [c](/wiki/old.md) [d](old)";
        assert_eq!(
            move_from("index.md", content, "wiki/old.md", "archive/new.md"),
            "[a](new.md) [b](archive/new.md#Part) [c](/archive/new.md) [d](new)"
        );
    }

    #[test]
    fn relative_markdown_link_is_repointed_from_its_note() {
        let content = "[a](../wiki/old.md) and [b](./old.md) and [c](sub/old.md)";
        assert_eq!(
            move_from(
                "wiki/index.md",
                content,
                "wiki/old.md",
                "archive/deep/new.md"
            ),
            "[a](../archive/deep/new.md) and [b](../archive/deep/new.md) and [c](sub/old.md)"
        );
        assert_eq!(
            move_from(
                "notes/index.md",
                "[a](sub/old.md)",
                "notes/sub/old.md",
                "notes/new.md"
            ),
            "[a](new.md)",
            "a path that resolves from the note's folder is relative"
        );
        assert_eq!(
            move_from(
                "wiki/index.md",
                "[a](./old.md)",
                "wiki/old.md",
                "wiki/new.md"
            ),
            "[a](./new.md)"
        );
    }

    #[test]
    fn relative_markdown_link_needs_its_note() {
        let content = "[a](../wiki/old.md)";
        let links = links_in(content);
        assert_eq!(
            rewrite_links(content, &links, "wiki/old.md", "archive/new.md"),
            content
        );
    }

    #[test]
    fn markdown_link_keeps_its_escaping_and_title() {
        let content = "[a](My%20Old.md#Part%20Two) [b](<My Old.md> \"Title\")";
        assert_eq!(
            move_from("index.md", content, "My Old.md", "Done/My New.md"),
            "[a](My%20New.md#Part%20Two) [b](<My New.md> \"Title\")"
        );
    }

    #[test]
    fn markdown_link_in_a_property_is_rewritten() {
        let content = "---\nsource: \"[Paper](old.md)\"\n---\nBody [[old]]\n";
        assert_eq!(
            move_from("index.md", content, "old.md", "new.md"),
            "---\nsource: \"[Paper](new.md)\"\n---\nBody [[new]]\n"
        );
    }

    #[test]
    fn other_markdown_links_are_left_alone() {
        let content =
            "[web](https://example.com/old.md) [ref][r] [other](other.md)\n\n[r]: other.md\n";
        assert_eq!(move_from("index.md", content, "old.md", "new.md"), content);
    }

    #[test]
    fn reference_links_are_rewritten_through_their_definition() {
        let content = "[Full][r], [r][] and [R].\n\n[r]: wiki/old.md#Part \"Title\"\n";
        assert_eq!(
            move_from("index.md", content, "wiki/old.md", "archive/new.md"),
            "[Full][r], [r][] and [R].\n\n[r]: archive/new.md#Part \"Title\"\n"
        );
    }

    #[test]
    fn reference_definition_keeps_its_form() {
        let content = "[a][1] [b][2] [c][3]\n\n[1]: <My Old.md>\n[2]:\n    My%20Old.md\n> [3]: ../wiki/My%20Old.md\n";
        assert_eq!(
            move_from(
                "notes/index.md",
                content,
                "wiki/My Old.md",
                "Done/My New.md"
            ),
            "[a][1] [b][2] [c][3]\n\n[1]: <My New.md>\n[2]:\n    My%20New.md\n> [3]: ../Done/My%20New.md\n"
        );
    }

    #[test]
    fn reference_definition_moves_with_an_inline_link_beside_it() {
        let content = "[a](old.md) [b][r] [[old]]\n\n[r]: old.md\n[unused]: old.md\n";
        assert_eq!(
            move_from("index.md", content, "old.md", "new.md"),
            "[a](new.md) [b][r] [[new]]\n\n[r]: new.md\n[unused]: old.md\n"
        );
    }

    #[test]
    fn wikilink_beside_a_matching_definition_is_rewritten_once() {
        let content = "[[old]]\n\n[old]: https://example.com\n";
        assert_eq!(
            move_from("index.md", content, "old.md", "new.md"),
            "[[new]]\n\n[old]: https://example.com\n"
        );
    }

    /// A Markdown-style embed, `![alt](old.md)`, is a link to the note it
    /// embeds, so a move re-points it in the form it was written in.
    #[test]
    fn markdown_style_embed_keeps_its_form() {
        let content = "![a](old.md) ![](wiki/old.md#Part) ![c](<old.md> \"Title\") ![[old]]";
        assert_eq!(
            move_from("index.md", content, "wiki/old.md", "archive/My New.md"),
            "![a](My%20New.md) ![](archive/My%20New.md#Part) ![c](<My New.md> \"Title\") ![[My New]]"
        );
        assert_eq!(
            move_from(
                "wiki/index.md",
                "![a](../wiki/old.md)",
                "wiki/old.md",
                "archive/new.md"
            ),
            "![a](../archive/new.md)"
        );
    }

    #[test]
    fn markdown_style_embed_is_rewritten_through_its_definition() {
        let content = "![Full][r], ![r][] and ![r].\n\n[r]: wiki/old.md\n";
        assert_eq!(
            move_from("index.md", content, "wiki/old.md", "archive/new.md"),
            "![Full][r], ![r][] and ![r].\n\n[r]: archive/new.md\n"
        );
    }

    #[test]
    fn other_images_are_left_alone() {
        let content = "![web](https://example.com/old.md) ![other](other.png) ![old](old.png)";
        assert_eq!(move_from("index.md", content, "old.md", "new.md"), content);
    }

    #[test]
    fn wrap_stale_markdown_style_embed() {
        let out =
            wrap_wikilinks_as_stale("![x](old.md) ![r][] ![[old]]\n\n[r]: old.md\n", "old.md");
        assert_eq!(
            out,
            "~~![x](old.md)~~ ~~![r][]~~ ~~![[old]]~~\n\n[r]: old.md\n"
        );
    }

    #[test]
    fn wrap_stale_markdown_link() {
        let out = wrap_wikilinks_as_stale("see [x](old.md) and [[old]]", "old.md");
        assert_eq!(out, "see ~~[x](old.md)~~ and ~~[[old]]~~");
    }

    #[test]
    fn wrap_stale_reference_links() {
        let out = wrap_wikilinks_as_stale("[x][r] [r][] [r]\n\n[r]: old.md\n", "old.md");
        assert_eq!(out, "~~[x][r]~~ ~~[r][]~~ ~~[r]~~\n\n[r]: old.md\n");
    }
}
