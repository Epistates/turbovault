//! Shared utilities for operations across turbovault crates.
//!
//! Provides DRY helpers for:
//! - Serialization with consistent error handling
//! - Result/report builders
//! - Path validation
//! - Transaction tracking

use crate::{Error, Result};
use std::path::{Path, PathBuf};

/// Render `path` as a `/`-separated string, the spelling Obsidian vault paths
/// (and this server's MCP surface) always use.
///
/// Only touches [`std::path::MAIN_SEPARATOR`], and only when it is not
/// already `/`. On Unix that separator IS `/`, so this is a no-op, which
/// matters because a backslash is a legal filename character there; an
/// unconditional `.replace('\\', "/")` would corrupt a component that
/// legitimately contains one. On Windows it rewrites the `\` the platform
/// APIs return so a path looks identical regardless of which OS produced it.
///
/// A hand-rolled helper rather than the `path-slash` crate: the conversion
/// is exactly this one conditional replace, small enough that a dependency
/// (plus its `Path`/`PathBuf` extension-trait surface we would not use) buys
/// nothing a doc comment doesn't already cover.
pub fn path_to_slash(path: &Path) -> String {
    let rendered = path.to_string_lossy();
    if std::path::MAIN_SEPARATOR == '/' {
        rendered.into_owned()
    } else {
        rendered.replace(std::path::MAIN_SEPARATOR, "/")
    }
}

/// Whether `path` is a *note*: what the note cache, the link graph and the
/// search index model. Markdown, by extension, in any case: `Note.MD` is as
/// much a note as `Note.md`.
///
/// Every consumer has to use this one test. The freshness sweep compares what
/// the cache holds against what a scan finds, and the parser decides whether
/// to read a file's links, so two tests that disagree about a path leave it
/// cached but unparsed, or reported changed on every pass.
///
/// ```
/// use std::path::Path;
/// use turbovault_core::is_note;
///
/// assert!(is_note(Path::new("wiki/Note.MD")));
/// assert!(!is_note(Path::new("board.canvas")));
/// ```
pub fn is_note(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

/// The first thing in `name`, a file name, that an Obsidian link can't
/// carry, if it holds one. In a link `#` starts a heading, `^` a block and
/// `|` the display text, `[` and `]` are the link's own brackets, and `%%`
/// opens a comment, so `[[C# Notes]]` is the note `C` at the heading
/// ` Notes`, not a note named `C# Notes`.
///
/// ```
/// use turbovault_core::unlinkable_in_name;
///
/// assert_eq!(unlinkable_in_name("C# Notes.md"), Some("#"));
/// assert_eq!(unlinkable_in_name("Plan (v2).md"), None);
/// ```
pub fn unlinkable_in_name(name: &str) -> Option<&'static str> {
    ["#", "^", "|", "[", "]", "%%"]
        .into_iter()
        .find(|unlinkable| name.contains(unlinkable))
}

/// Refuse a path whose file name Obsidian can't link to
/// ([`unlinkable_in_name`]): a note created or moved there could never be
/// reached by a wikilink, and every link rewritten to follow it would point
/// somewhere else.
pub fn ensure_linkable_name(path: &Path) -> crate::Result<()> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    match unlinkable_in_name(&name) {
        Some(unlinkable) => Err(crate::Error::validation_error(format!(
            "`{name}` has `{unlinkable}` in its name, and Obsidian can't link to a name holding any of # ^ | [ ] or %%: a link to it would point at another note, or at none. Choose a name without them."
        ))),
        None => Ok(()),
    }
}

/// Whether a link target names something outside the vault: a URL with a
/// scheme (`https://…`, `mailto:…`, `obsidian://…`, in any case) or a
/// network path (`//host/file`). Everything else is a path to a file.
///
/// A scheme is a letter followed by letters, digits, `+`, `-` or `.`, as RFC
/// 3986 defines it, and at least two characters long, so the drive letter of
/// a Windows path such as `C:\notes\a.md` isn't one.
///
/// ```
/// use turbovault_core::is_external_target;
///
/// assert!(is_external_target("HTTPS://example.com"));
/// assert!(is_external_target("tel:+15550100"));
/// assert!(is_external_target("//cdn.example.com/a.png"));
/// assert!(!is_external_target("projects/Plan.md"));
/// assert!(!is_external_target("C:/notes/a.md"));
/// ```
pub fn is_external_target(target: &str) -> bool {
    if target.starts_with("//") {
        return true;
    }
    let Some((scheme, _)) = target.split_once(':') else {
        return false;
    };
    scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// A file, folder or alias name in the form link resolution compares names
/// in: lowercased, and in Unicode NFC.
///
/// A link names a note whatever its case, as in Obsidian. It also names it
/// whichever way its accents are encoded: macOS and iCloud Drive often store
/// `é` in a file name as `e` followed by a combining accent, while a
/// keyboard types the single character, and the two look the same.
///
/// ```
/// use turbovault_core::fold_link_name;
///
/// assert_eq!(fold_link_name("Projects"), "projects");
/// // One character for the é, or an e and a combining accent.
/// assert_eq!(fold_link_name("Caf\u{e9}"), fold_link_name("Cafe\u{301}"));
/// ```
pub fn fold_link_name(name: &str) -> String {
    use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

    let lower = name.to_lowercase();
    if is_nfc_quick(lower.chars()) == IsNormalized::Yes {
        lower
    } else {
        lower.nfc().collect()
    }
}

/// A file or folder name in the form a filesystem that ignores case finds
/// it under, for comparing names that guard something.
///
/// The name is put in Unicode NFC, case-folded in full (so `ß` is `ss` and
/// the long `ſ` is `s`), and has trailing dots and spaces dropped. The
/// default macOS filesystem ignores case and Unicode form, and Windows also
/// drops trailing dots and spaces, so `.Git`, `.ob\u{17f}idian` and `.git.`
/// can each open the folder their folded name is. A check that compares
/// names byte for byte lets them through.
///
/// ```
/// use turbovault_core::fold_file_name;
///
/// assert_eq!(fold_file_name(".Git. "), ".git");
/// assert_eq!(fold_file_name(".ob\u{17f}idian"), ".obsidian");
/// assert_eq!(fold_file_name("Priv\u{e9}"), fold_file_name("Prive\u{301}"));
/// ```
pub fn fold_file_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;

    let name = name.trim_end_matches(['.', ' ']);
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    let composed: String = name.nfc().collect();
    unicase::UniCase::unicode(composed)
        .to_folded_case()
        .nfc()
        .collect()
}

/// The content hash TurboVault hands out for a note: lowercase hex SHA-256 of
/// its Unicode NFC form. It is the `expected_hash` a Direct-backed write
/// checks, the hash `read_note` reports, the before/after hash on an audit
/// entry, and `FileMetadata::checksum`, so any two of them can be compared.
///
/// Normalizing first means the same text typed on two platforms (macOS input
/// often produces decomposed accents) hashes the same. Text that is already
/// NFC, which is nearly all of it, is hashed without being copied.
pub fn compute_hash(content: &str) -> String {
    use sha2::{Digest, Sha256};
    use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

    let digest = if is_nfc_quick(content.chars()) == IsNormalized::Yes {
        Sha256::digest(content.as_bytes())
    } else {
        let normalized: String = content.nfc().collect();
        Sha256::digest(normalized.as_bytes())
    };
    bytes_to_lower_hex(digest)
}

/// [`compute_hash`] for bytes that may not be text: the same hash when they
/// are UTF-8, and a plain SHA-256 of the bytes when they are not (an
/// attachment).
pub fn compute_hash_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    match std::str::from_utf8(bytes) {
        Ok(text) => compute_hash(text),
        Err(_) => bytes_to_lower_hex(Sha256::digest(bytes)),
    }
}

/// Encode bytes as lowercase hexadecimal.
pub fn bytes_to_lower_hex(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);

    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }

    out
}

/// What a caught panic said, for a log line or an error message.
///
/// The payload [`std::panic::catch_unwind`] hands back is whatever `panic!`
/// was given: a `&str` for a literal message, a `String` for a formatted one.
/// Anything else has no text to report.
///
/// ```
/// use turbovault_core::panic_message;
///
/// let panic = std::panic::catch_unwind(|| panic!("out of range: {}", 7)).unwrap_err();
/// assert_eq!(panic_message(panic.as_ref()), "out of range: 7");
/// ```
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic payload was not a string".to_string()
    }
}

/// Generic JSON serialization with consistent error handling
/// Works with any type that implements Serialize (including slices)
pub fn to_json_string<T: serde::Serialize + ?Sized>(data: &T, context: &str) -> Result<String> {
    serde_json::to_string_pretty(data)
        .map_err(|e| Error::other(format!("Failed to serialize {} as JSON: {}", context, e)))
}

/// A path inside a vault, checked against where it lands on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPath {
    /// The path as addressed: the vault root joined with the request, with
    /// `.` and `..` resolved. This is the path to open and to key caches by.
    pub path: PathBuf,
    /// Where that path really is, relative to the vault root's real location,
    /// once every symlink along it has been followed. Empty for the root.
    pub real_relative: PathBuf,
}

/// Path validation helpers
pub struct PathValidator;

impl PathValidator {
    /// Resolve `path` against `vault_root`, refusing it unless it stays inside
    /// the vault both as written and as the filesystem will resolve it.
    ///
    /// Checking the text alone is not enough, because the text is not what
    /// gets opened. A symlink inside the vault can point anywhere, and a note
    /// that does not exist yet cannot be canonicalized the ordinary way, which
    /// is exactly when the check used to fall back to the text and let a new
    /// note be written through a link to anywhere on the machine. The real
    /// location is found by following every link along the path as far as it
    /// exists, including a dangling one at the end, which writing through
    /// would create.
    ///
    /// The resolved path is still the one as addressed, not the real one, so a
    /// vault registered through a symlinked directory keeps its own paths.
    pub fn resolve_in_vault(vault_root: &Path, path: &Path) -> Result<ResolvedPath> {
        Self::resolve_in_vault_at(vault_root, &Self::real_root(vault_root)?, path)
    }

    /// Where `vault_root` really is, every symlink to it followed: what
    /// [`Self::resolve_in_vault_at`] takes as `real_root`.
    pub fn real_root(vault_root: &Path) -> Result<PathBuf> {
        Ok(soft_canonicalize::soft_canonicalize(lexically_normalize(
            vault_root,
        ))?)
    }

    /// [`Self::resolve_in_vault`] for a caller that has already resolved where
    /// the vault root really is (`real_root`, every symlink to it followed),
    /// which costs a walk of the root's own path on each call.
    pub fn resolve_in_vault_at(
        vault_root: &Path,
        real_root: &Path,
        path: &Path,
    ) -> Result<ResolvedPath> {
        resolve_with(vault_root, real_root, path, |path| {
            soft_canonicalize::soft_canonicalize(path)
        })
    }

    /// Ensure a path is within a vault root (prevents directory traversal).
    ///
    /// See [`Self::resolve_in_vault`], which this is the path half of.
    pub fn validate_path_in_vault(vault_root: &Path, path: &Path) -> Result<PathBuf> {
        Ok(Self::resolve_in_vault(vault_root, path)?.path)
    }
}

/// [`PathValidator::resolve_in_vault_at`], with the filesystem's answer to
/// where a path really is supplied by `canonicalize`.
fn resolve_with(
    vault_root: &Path,
    real_root: &Path,
    path: &Path,
    canonicalize: impl Fn(&Path) -> std::io::Result<PathBuf>,
) -> Result<ResolvedPath> {
    let root = lexically_normalize(vault_root);
    let addressed = lexically_normalize(&root.join(path));
    if !addressed.starts_with(&root) {
        return Err(Error::path_traversal(path));
    }

    let inside = |real: PathBuf| {
        real.strip_prefix(real_root)
            .ok()
            .map(|relative| relative.to_path_buf())
    };
    // A path the filesystem cannot resolve (a symlink loop, a directory
    // that cannot be read) cannot be shown to stay inside, so it does not.
    let real_relative = canonicalize(&addressed)
        .ok()
        .and_then(inside)
        .or_else(|| {
            // On Windows a file can't be canonicalized for a moment while
            // another write replaces it, and a canonicalize that falls back
            // keeps an 8.3 short name (`RUNNER~1`) the root's real spelling
            // doesn't have. The file's folder is stable: place the file by
            // it, unless the file is itself a link, which only the whole
            // path's resolution may follow, or its name is one Windows reads
            // as more than a name (a stream such as `::$DATA`, which is the
            // file itself, or a character it can't store), which only the
            // whole path's resolution may judge.
            let (folder, name) = (addressed.parent()?, addressed.file_name()?);
            if name
                .to_string_lossy()
                .contains([':', '<', '>', '"', '|', '?', '*'])
            {
                return None;
            }
            let folder = canonicalize(folder).ok().and_then(inside)?;
            match std::fs::symlink_metadata(&addressed) {
                Ok(metadata) if !metadata.file_type().is_symlink() => Some(folder.join(name)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Some(folder.join(name))
                }
                _ => None,
            }
        })
        .ok_or_else(|| Error::path_traversal(path))?;

    Ok(ResolvedPath {
        real_relative,
        path: addressed,
    })
}

/// Resolve `.` and `..` in a path by its text alone, without touching the
/// filesystem. `..` at the root stays at the root.
fn lexically_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                None | Some(Component::ParentDir | Component::CurDir) => {
                    out.push(Component::ParentDir);
                }
            },
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    /// A vault with one note, `n.md`, and the real location of its root.
    fn vault_with_note() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("n.md"), "# n\n").unwrap();
        let real_root = PathValidator::real_root(&root).unwrap();
        (dir, root, real_root)
    }

    /// On Windows a note can't be canonicalized for a moment while another
    /// write replaces it, and a canonicalize that falls back keeps the 8.3
    /// short name a root was given by (`RUNNER~1`), which isn't the real
    /// root's spelling. Either refused a note inside the vault as traversal.
    /// Its folder is stable, so the note is placed by its folder.
    #[test]
    fn a_note_that_cannot_be_canonicalized_for_a_moment_is_still_inside() {
        let (_dir, root, real_root) = vault_with_note();
        let note = root.join("n.md");

        let failing = |path: &Path| {
            if path == note {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                soft_canonicalize::soft_canonicalize(path)
            }
        };
        let resolved = resolve_with(&root, &real_root, Path::new("n.md"), failing).unwrap();
        assert_eq!(resolved.path, note);
        assert_eq!(resolved.real_relative, Path::new("n.md"));

        // The note spelled through a name that isn't the root's real one.
        let short = |path: &Path| {
            if path == note {
                Ok(PathBuf::from("/SHORT~1/vault/n.md"))
            } else {
                soft_canonicalize::soft_canonicalize(path)
            }
        };
        let resolved = resolve_with(&root, &real_root, Path::new("n.md"), short).unwrap();
        assert_eq!(resolved.real_relative, Path::new("n.md"));
    }

    /// The fallback places only a plain name. A name Windows reads as more
    /// than a file name, such as a stream suffix (`::$DATA` is the file
    /// itself, so `.turbovault.yaml::$DATA` would pass for another name) or
    /// a character Windows can't store, is refused when the whole path
    /// couldn't be resolved, as before.
    #[test]
    fn the_fallback_refuses_a_name_windows_reads_as_more_than_a_name() {
        let (_dir, root, real_root) = vault_with_note();
        for request in [
            "n.md::$DATA",
            "n.md:hidden",
            "a|b.md",
            "a?.md",
            "a*.md",
            "a<b>.md",
            "a\"b.md",
        ] {
            let addressed = root.join(request);
            let failing = |path: &Path| {
                if path == addressed {
                    Err(std::io::Error::from(std::io::ErrorKind::InvalidInput))
                } else {
                    soft_canonicalize::soft_canonicalize(path)
                }
            };
            let error = resolve_with(&root, &real_root, Path::new(request), failing).unwrap_err();
            assert!(
                matches!(error, Error::PathTraversalAttempt { .. }),
                "{request}: {error}"
            );
        }
    }

    /// The fallback never lets a link out: a note that is a link to a file
    /// outside the vault is refused, and so is a folder whose real location
    /// is outside.
    #[cfg(unix)]
    #[test]
    fn the_fallback_still_refuses_a_link_out_of_the_vault() {
        let (dir, root, real_root) = vault_with_note();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret.md"), "x").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), root.join("link.md")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("away")).unwrap();

        for request in ["link.md", "away/secret.md", "away/new.md"] {
            let error = resolve_with(&root, &real_root, Path::new(request), |path| {
                soft_canonicalize::soft_canonicalize(path)
            })
            .unwrap_err();
            assert!(
                matches!(error, Error::PathTraversalAttempt { .. }),
                "{request}: {error}"
            );
        }
    }

    #[test]
    fn panic_message_reads_literal_and_formatted_messages() {
        let literal = std::panic::catch_unwind(|| panic!("literal")).unwrap_err();
        assert_eq!(panic_message(literal.as_ref()), "literal");
        let formatted = std::panic::catch_unwind(|| panic!("note {}", 3)).unwrap_err();
        assert_eq!(panic_message(formatted.as_ref()), "note 3");
        let other = std::panic::catch_unwind(|| std::panic::panic_any(3u8)).unwrap_err();
        assert_eq!(
            panic_message(other.as_ref()),
            "panic payload was not a string"
        );
    }

    #[derive(Serialize, Deserialize)]
    struct TestData {
        name: String,
        value: i32,
    }

    #[test]
    fn test_to_json_string() {
        let data = TestData {
            name: "test".to_string(),
            value: 42,
        };
        let json = to_json_string(&data, "test_data").unwrap();
        assert!(json.contains("test"));
        assert!(json.contains("42"));
    }

    #[test]
    fn test_bytes_to_lower_hex() {
        assert_eq!(bytes_to_lower_hex([0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
    }

    #[test]
    fn path_to_slash_leaves_an_already_slashed_path_untouched() {
        assert_eq!(path_to_slash(Path::new("a/b")), "a/b");
    }

    #[cfg(not(windows))]
    #[test]
    fn path_to_slash_preserves_a_literal_backslash_in_a_unix_filename() {
        // A backslash is a legal filename character on Unix. MAIN_SEPARATOR
        // there is '/', so the conditional replace must be a no-op and leave
        // this real filename intact rather than corrupt it.
        assert_eq!(path_to_slash(Path::new(r"weird\name.md")), r"weird\name.md");
    }

    #[cfg(windows)]
    #[test]
    fn path_to_slash_converts_backslashes_on_windows() {
        assert_eq!(path_to_slash(Path::new(r"islands\a.md")), "islands/a.md");
        assert_eq!(
            path_to_slash(Path::new(r"C:\vault\guides\authentication.md")),
            "C:/vault/guides/authentication.md"
        );
    }

    #[cfg(windows)]
    #[test]
    fn path_to_slash_leaves_an_already_slashed_windows_path_untouched() {
        assert_eq!(path_to_slash(Path::new("a/b")), "a/b");
    }

    #[test]
    fn test_path_validator_valid() {
        let vault_root = PathBuf::from("/vault");
        let path = Path::new("notes/file.md");
        let result = PathValidator::validate_path_in_vault(&vault_root, path);
        assert!(result.is_ok());
    }

    #[test]
    fn test_path_validator_traversal() {
        let vault_root = PathBuf::from("/vault");
        let path = Path::new("../../../etc/passwd");
        let result = PathValidator::validate_path_in_vault(&vault_root, path);
        assert!(result.is_err());
    }
}
