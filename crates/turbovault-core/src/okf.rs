//! Open Knowledge Format (OKF) support.
//!
//! [OKF](https://github.com/open-knowledge-format/open-knowledge-format) is an
//! open, vendor-neutral format for representing knowledge as a directory of
//! markdown files with YAML frontmatter. It is deliberately close to the
//! substrate TurboVault already operates on (markdown + frontmatter +
//! cross-links + index files), so this module layers OKF *semantics* on top of
//! the existing [`Frontmatter`] / [`VaultFile`] model rather than introducing a
//! parallel one.
//!
//! This module reads OKF v0.3 ([`OKF_VERSION`]) and the v0.1 and v0.2 forms it
//! replaced. It provides:
//! - Frontmatter accessors for the descriptive fields (`type`, `title`,
//!   `description`, `resource`).
//! - Provenance, trust and lifecycle (spec §5): [`Source`] entries from
//!   `sources`, who [`Generated`] the content and each [`Verification`] of it,
//!   the [`TrustTier`] those give, the concept's [`Status`] and when it goes
//!   stale ([`StaleAfter`]).
//! - [`concept_id`] — the OKF identity of a document (its bundle-relative path
//!   minus the `.md` suffix).
//! - Reserved-filename detection (`index.md`, `log.md`).
//! - [`normalize_link_target`] — turns an OKF cross-link target
//!   (`/tables/orders.md`, `./customers.md`) into the form the link graph
//!   resolves against.
//! - [`Citation`] — the v0.1 `# Citations` convention type (parsing lives in
//!   the parser crate; the shared type lives here). v0.2 moved provenance to
//!   `sources`.
//! - [`check_concept`] — whether a document is a concept, and conformant.
//!
//! See the spec for details. OKF is intentionally permissive: unknown `type`
//! values, extra frontmatter keys, and broken cross-links are all valid.

use std::path::Path;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{Frontmatter, VaultFile};

/// The OKF version TurboVault writes, and the newest it reads.
pub const OKF_VERSION: &str = "0.3";

/// OKF frontmatter accessors layered over the generic [`Frontmatter`] map.
///
/// These read the small set of OKF-recommended keys. Only `type` is required
/// by the spec; the rest are optional.
impl Frontmatter {
    /// Read a string-valued frontmatter field, trimming surrounding whitespace.
    ///
    /// Returns `None` for missing keys, non-string values, or empty strings.
    fn okf_str_field(&self, key: &str) -> Option<String> {
        let s = self.data.get(key)?.as_str()?.trim();
        if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        }
    }

    /// The OKF `type` — the only required field. Identifies the kind of concept
    /// (e.g. `BigQuery Table`, `Playbook`, `Reference`). Not registered
    /// centrally; consumers must tolerate unknown values.
    pub fn okf_type(&self) -> Option<String> {
        self.okf_str_field("type")
    }

    /// The OKF `title` — human-readable display name.
    pub fn okf_title(&self) -> Option<String> {
        self.okf_str_field("title")
    }

    /// The OKF `description` — one-line summary, used for index entries and
    /// search snippets.
    pub fn okf_description(&self) -> Option<String> {
        self.okf_str_field("description")
    }

    /// The OKF `resource` — canonical URI for the underlying asset, if any.
    pub fn okf_resource(&self) -> Option<String> {
        self.okf_str_field("resource")
    }

    /// When the content last changed in a way that matters, as authored:
    /// `generated.at`, or the `timestamp` field OKF v0.1 used for it when the
    /// concept has no `generated`.
    pub fn okf_timestamp(&self) -> Option<String> {
        match self.okf_generated() {
            Some(generated) => generated.at,
            None => self.okf_str_field("timestamp"),
        }
    }

    /// The materials the concept derives from: its `sources` entries
    /// (spec §5.1). One entry written without the list dash counts as a list
    /// of one, and an entry with no `resource` is left out.
    pub fn okf_sources(&self) -> Vec<Source> {
        one_or_many(self.data.get("sources"))
            .into_iter()
            .filter_map(|entry| {
                Some(Source {
                    resource: text_of(entry.get("resource")?)?,
                    id: entry.get("id").and_then(text_of),
                    title: entry.get("title").and_then(text_of),
                    author: entry.get("author").and_then(text_of),
                    last_modified: entry.get("last_modified").and_then(text_of),
                })
            })
            .collect()
    }

    /// Who or what wrote the current content, and when (`generated`, §5.2).
    /// `None` when the key is absent or has no `by`.
    pub fn okf_generated(&self) -> Option<Generated> {
        let generated = self.data.get("generated")?;
        Some(Generated {
            by: text_of(generated.get("by")?)?,
            at: generated.get("at").and_then(text_of),
        })
    }

    /// Each check of the content against its sources (`verified`, §5.2), in
    /// the order written. One event written without the list dash counts as
    /// a list of one, and an event without both `by` and `at` is left out.
    pub fn okf_verified(&self) -> Vec<Verification> {
        one_or_many(self.data.get("verified"))
            .into_iter()
            .filter_map(|event| {
                Some(Verification {
                    by: text_of(event.get("by")?)?,
                    at: text_of(event.get("at")?)?,
                })
            })
            .collect()
    }

    /// How far the content has been confirmed (§5.3), from the verification
    /// events that are current: those at or after the content last changed.
    /// A check made before an agent rewrote the concept says nothing about
    /// the text that is there now.
    pub fn okf_trust_tier(&self) -> TrustTier {
        // A malformed `generated.at` cannot prove any verification is newer
        // than the content change, so fail closed to Unverified.
        let changed = match self.okf_timestamp() {
            None => None,
            Some(raw) => match parse_timestamp(&raw) {
                Some(ts) => Some(ts),
                None => return TrustTier::Unverified,
            },
        };
        let mut tier = TrustTier::Unverified;
        for event in self.okf_verified() {
            let Some(checked) = parse_timestamp(&event.at) else {
                continue;
            };
            if changed.is_some_and(|changed| checked < changed) {
                continue;
            }
            if is_human_actor(&event.by) {
                return TrustTier::HumanReviewed;
            }
            tier = TrustTier::MachineConfirmed;
        }
        tier
    }

    /// Where the concept is in its life (`status`, §5.4). Absent means
    /// [`Status::Stable`].
    pub fn okf_status(&self) -> Status {
        match self
            .okf_str_field("status")
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            None | Some("stable") => Status::Stable,
            Some("draft") => Status::Draft,
            Some("deprecated") => Status::Deprecated,
            Some(_) => Status::Other(self.okf_str_field("status").unwrap_or_default()),
        }
    }

    /// The path of the concept that replaces this one (`superseded_by`,
    /// §5.4), as authored. It means something only on a deprecated concept.
    pub fn okf_superseded_by(&self) -> Option<String> {
        self.okf_str_field("superseded_by")
    }

    /// The instant from which the content needs checking again
    /// (`stale_after`, §5.5). `None` when the key is absent or empty.
    pub fn okf_stale_after(&self) -> Option<StaleAfter> {
        let written = text_of(self.data.get("stale_after")?)?;
        Some(match parse_timestamp(&written) {
            Some(instant) => StaleAfter::At(instant),
            None => StaleAfter::Malformed(written),
        })
    }

    /// True if this frontmatter carries a non-empty OKF `type`, the minimum bar
    /// for an OKF-conformant concept document (§9).
    pub fn is_okf_concept(&self) -> bool {
        self.okf_type().is_some()
    }
}

/// A scalar as text: a string trimmed of surrounding space, or a number or
/// boolean as YAML wrote it. `None` for null, an empty string, a list or a
/// mapping, which the spec reads as an absent key (§11.2).
fn text_of(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

/// The items of a list field. One item written without the list dash is a
/// list of one, and null, an empty string or an absent key is an empty list
/// (§11.2).
fn one_or_many(value: Option<&Value>) -> Vec<&Value> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) if text.trim().is_empty() => Vec::new(),
        Some(Value::Array(items)) => items.iter().collect(),
        Some(single) => vec![single],
    }
}

/// Read an OKF timestamp (§5): an RFC 3339 date-time with an offset, or a
/// date alone, which means the start of that day in UTC. Anything else,
/// including a date-time with no offset, is `None`.
///
/// ```
/// use turbovault_core::okf::parse_timestamp;
///
/// let instant = parse_timestamp("2026-06-30T14:00:00+02:00").unwrap();
/// assert_eq!(instant.to_rfc3339(), "2026-06-30T12:00:00+00:00");
/// let day = parse_timestamp("2026-06-30").unwrap();
/// assert_eq!(day.to_rfc3339(), "2026-06-30T00:00:00+00:00");
/// assert!(parse_timestamp("2026-06-30T14:00:00").is_none());
/// ```
pub fn parse_timestamp(text: &str) -> Option<DateTime<Utc>> {
    let text = text.trim();
    if let Ok(instant) = DateTime::parse_from_rfc3339(text) {
        return Some(instant.with_timezone(&Utc));
    }
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    Some(date.and_hms_opt(0, 0, 0)?.and_utc())
}

/// Whether an actor (§7) is a person: `human:<id>`. Only a person's check
/// gives the human-reviewed trust tier; a `team:` or `process:` actor, or an
/// agent written as `<producer>/<version>`, does not.
pub fn is_human_actor(actor: &str) -> bool {
    actor
        .strip_prefix("human:")
        .is_some_and(|id| !id.trim().is_empty())
}

/// One of the materials a concept derives from: an entry of `sources`
/// (spec §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Source {
    /// What the source is: a URL, a path in the bundle, or a description of
    /// a scope that can't be followed, such as `all queries in project X`.
    pub resource: String,
    /// The key a footnote in the body uses to attribute a claim to this
    /// source (`[^id]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// A label for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Who or what made the source, as an actor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// When the source itself last changed, as authored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

/// Who or what wrote a concept's current content (`generated`, spec §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Generated {
    /// The actor that wrote it.
    pub by: String,
    /// When the content last changed in a way that matters, as authored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// One check of a concept's content against its sources (an entry of
/// `verified`, spec §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Verification {
    /// The actor that checked it.
    pub by: String,
    /// When, as authored.
    pub at: String,
}

/// How far a concept's current content has been confirmed (spec §5.3). The
/// tiers are advice for a reader, lowest first; none of them is a reason to
/// reject a concept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TrustTier {
    /// Nothing has checked the content since it last changed.
    Unverified,
    /// Something has, but no person.
    MachineConfirmed,
    /// A person has.
    HumanReviewed,
}

/// Where a concept is in its life (`status`, spec §5.4).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Status {
    /// Not yet reviewed, possibly incomplete.
    Draft,
    /// Ready to use. What an absent `status` means.
    Stable,
    /// Kept for links and history; not current.
    Deprecated,
    /// A value the spec doesn't define, as written. It is not `Stable`.
    Other(String),
}

impl Status {
    /// Whether the concept counts as current knowledge: only `Stable` does.
    pub fn is_current(&self) -> bool {
        matches!(self, Status::Stable)
    }
}

/// When a concept goes stale (`stale_after`, spec §5.5). Stale means someone
/// should check the content again, not that it is wrong.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum StaleAfter {
    /// The instant from which the concept is stale.
    At(DateTime<Utc>),
    /// A value that isn't an OKF timestamp, as written. The spec forbids
    /// reading it as fresh.
    Malformed(String),
}

impl StaleAfter {
    /// Whether the concept is stale at `now`. A malformed value always is.
    pub fn is_stale(&self, now: DateTime<Utc>) -> bool {
        match self {
            StaleAfter::At(instant) => now >= *instant,
            StaleAfter::Malformed(_) => true,
        }
    }
}

/// A reserved OKF filename with defined meaning at any level of the hierarchy.
///
/// Reserved files MUST NOT be used for concept documents (spec §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum ReservedFile {
    /// `index.md` — directory listing for progressive disclosure (§6).
    Index,
    /// `log.md` — chronological update history (§7).
    Log,
}

impl ReservedFile {
    /// The on-disk filename for this reserved file.
    pub fn filename(self) -> &'static str {
        match self {
            ReservedFile::Index => "index.md",
            ReservedFile::Log => "log.md",
        }
    }
}

/// Classify a path's filename as an OKF reserved file, if it is one.
///
/// Matching is case-insensitive, mirroring TurboVault's link resolution.
pub fn reserved_file(path: &Path) -> Option<ReservedFile> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    match name.as_str() {
        "index.md" => Some(ReservedFile::Index),
        "log.md" => Some(ReservedFile::Log),
        _ => None,
    }
}

/// Compute the OKF **concept ID** for a document: its path within the bundle
/// with the `.md` suffix removed and `/` separators.
///
/// `bundle_root` is the bundle (vault) root; `path` may be absolute (under the
/// root) or already bundle-relative. For example, with a root of `/vault`,
/// `/vault/tables/users.md` has concept ID `tables/users`.
///
/// Falls back to the file stem when `path` is not under `bundle_root`.
pub fn concept_id(bundle_root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(bundle_root).unwrap_or(path);
    let s = crate::utils::path_to_slash(rel);
    let s = s.trim_start_matches('/');
    if s.len() >= 3 && s[s.len() - 3..].eq_ignore_ascii_case(".md") {
        s[..s.len() - 3].to_string()
    } else {
        s.to_string()
    }
}

/// A link path with the characters a link target reads as its own syntax
/// written as percent escapes: `#`, which starts the fragment, as `%23`, and
/// a `%` that would otherwise read as one of these two escapes as `%25`.
///
/// A link target is one string, path then `#fragment`. A Markdown link can
/// point at a note with `#` in its name by writing it `%23`
/// (`[x](C%23%20Notes.md)`); decoded all the way, that target would read as
/// the note `C` at the heading ` Notes`. Keeping this one escape keeps the
/// first `#` of a target where its fragment starts.
/// [`unescape_link_path`] undoes it once the fragment is split off.
///
/// ```
/// use turbovault_core::okf::{escape_link_path, unescape_link_path};
///
/// assert_eq!(escape_link_path("C# Notes.md"), "C%23 Notes.md");
/// assert_eq!(escape_link_path("100% done.md"), "100% done.md");
/// assert_eq!(unescape_link_path(&escape_link_path("50%23.md")), "50%23.md");
/// ```
pub fn escape_link_path(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for (at, c) in path.char_indices() {
        let rest = &path[at + c.len_utf8()..];
        match c {
            '#' => escaped.push_str("%23"),
            '%' if rest.starts_with("23") || rest.starts_with("25") => escaped.push_str("%25"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// The path [`escape_link_path`] was given: `%23` read as `#` and `%25` as
/// `%`, in one pass.
pub fn unescape_link_path(path: &str) -> std::borrow::Cow<'_, str> {
    if !path.contains("%2") {
        return std::borrow::Cow::Borrowed(path);
    }
    let mut unescaped = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find("%2") {
        unescaped.push_str(&rest[..at]);
        let (replacement, skip) = match rest.as_bytes().get(at + 2) {
            Some(b'3') => ("#", 3),
            Some(b'5') => ("%", 3),
            _ => ("%2", 2),
        };
        unescaped.push_str(replacement);
        rest = &rest[at + skip..];
    }
    unescaped.push_str(rest);
    std::borrow::Cow::Owned(unescaped)
}

/// Normalize an OKF cross-link / citation target into the path-shaped form the
/// link graph resolves against.
///
/// Handles the two OKF link forms (spec §5):
/// - **Bundle-relative** (`/tables/orders.md`) — leading `/` stripped.
/// - **Relative** (`./other.md`, `../x.md`) — `.`/`..` segments dropped.
///
/// Any `#heading` / `#^block` fragment is removed, the `.md` suffix is stripped,
/// and the result is folded ([`crate::fold_link_name`]: lowercased, Unicode
/// NFC) into `/`-joined path components for suffix-matching. A `#` that is
/// part of the path arrives as `%23` (see [`escape_link_path`]) and is read
/// back as `#` once the fragment is off. Returns `None` for external URLs,
/// pure anchors, or empty targets (nothing a vault file could resolve to).
///
/// # Examples
/// ```
/// use turbovault_core::okf::normalize_link_target;
///
/// assert_eq!(normalize_link_target("/tables/orders.md"), Some(vec!["tables".into(), "orders".into()]));
/// assert_eq!(normalize_link_target("./customers.md#schema"), Some(vec!["customers".into()]));
/// assert_eq!(normalize_link_target("C%23 Notes.md#Part"), Some(vec!["c# notes".into()]));
/// assert_eq!(normalize_link_target("https://example.com"), None);
/// assert_eq!(normalize_link_target("#section"), None);
/// ```
pub fn normalize_link_target(target: &str) -> Option<Vec<String>> {
    // External links and pure anchors never resolve to a vault file.
    if crate::is_external_target(target) || target.starts_with('#') {
        return None;
    }

    // Drop any heading/block fragment, then read a `#` the path carries.
    let path_part = target.split('#').next().unwrap_or("").trim();
    if path_part.is_empty() {
        return None;
    }
    let path_part = unescape_link_path(path_part);

    let mut parts: Vec<String> = path_part
        .split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .map(crate::fold_link_name)
        .collect();
    if let Some(last) = parts.last_mut()
        && let Some(stripped) = last.strip_suffix(".md")
    {
        *last = stripped.to_string();
    }

    if parts.is_empty() { None } else { Some(parts) }
}

/// A citation backing a claim in a concept body (spec §8).
///
/// Citations are numbered markdown links listed under a `# Citations` heading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Citation {
    /// The `[N]` ordinal, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// The link text (the cited source's display name).
    pub text: String,
    /// The citation target — an external URL or a bundle/relative path.
    pub url: String,
}

/// What a document is to an OKF bundle (spec §3.2, §11.1).
///
/// A `.md` file with a non-empty `type` in its frontmatter is a concept.
/// One without is not a concept, and that is allowed: a bundle can hold a
/// README or a conventions note. `index.md` and `log.md` are reserved and
/// never concepts. Since OKF 0.3 only one thing makes a document
/// non-conformant, a frontmatter block that doesn't parse as a mapping,
/// and the parser reports such a note as having no frontmatter at all. So
/// [`check_concept`] can't see it: a caller that has the note's text
/// decides that part (`okf_validate` does).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConceptConformance {
    /// Whether the document is conformant. Always true from
    /// [`check_concept`]; see above.
    pub conformant: bool,
    /// Whether a frontmatter block was present and parseable.
    pub has_frontmatter: bool,
    /// Whether a non-empty `type` field was present: the document is a
    /// concept.
    pub has_type: bool,
    /// The reserved-file kind, if this path is a reserved file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved: Option<ReservedFile>,
    /// Notes for a reader, such as why the document isn't a concept. The
    /// spec asks validators to say so, though it doesn't affect conformance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
}

/// Classify a single document for an OKF 0.3 bundle (§3.2).
///
/// `frontmatter` is the already-parsed frontmatter (or `None` if absent /
/// unparseable). `path` decides whether the file is reserved. OKF 0.1
/// required a `type` on every document; 0.3 calls a document without one
/// "not a concept" and leaves the bundle conformant.
pub fn check_concept(frontmatter: Option<&Frontmatter>, path: &Path) -> ConceptConformance {
    let reserved = reserved_file(path);
    let has_frontmatter = frontmatter.is_some();
    let has_type = frontmatter.is_some_and(Frontmatter::is_okf_concept);
    let mut issues = Vec::new();

    if reserved.is_none() && !has_type {
        issues.push(if has_frontmatter {
            "not a concept: its frontmatter has no `type`".to_string()
        } else {
            "not a concept: it has no frontmatter".to_string()
        });
    }

    ConceptConformance {
        conformant: true,
        has_frontmatter,
        has_type,
        reserved,
        issues,
    }
}

/// Minimum fraction of non-reserved documents that must carry a `type` for a
/// vault to be flagged an OKF bundle on metadata alone (a root `index.md` also
/// qualifies it — see [`detect_bundle`]).
const BUNDLE_CONCEPT_RATIO_THRESHOLD: f64 = 0.5;

/// Bundle-level OKF signals — orientation for a consumer landing in a vault.
///
/// This answers an agent's first questions on connecting: *is this an OKF
/// bundle, and where do I start?* It is a cheap heuristic over already-parsed
/// frontmatter, not a conformance verdict — use [`check_concept`] /
/// `okf_validate` for that.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleInfo {
    /// Heuristic: is this vault shaped like an OKF bundle? True when it has at
    /// least one concept document and either a root `index.md` or a majority of
    /// non-reserved documents carry a `type`.
    pub is_okf_bundle: bool,
    /// Total markdown documents considered.
    pub total_docs: usize,
    /// Non-reserved documents carrying a non-empty OKF `type` (concepts).
    pub concept_docs: usize,
    /// Reserved files (`index.md` / `log.md`) anywhere in the bundle.
    pub reserved_files: usize,
    /// Fraction of non-reserved documents that are OKF concepts (0.0–1.0).
    pub concept_ratio: f64,
    /// Whether the bundle root has an `index.md` — the progressive-disclosure
    /// entry point (§6). This is the path a consumer should read first.
    pub has_root_index: bool,
    /// Whether the bundle root has a `log.md` (§7).
    pub has_root_log: bool,
    /// Concept `type` vocabulary, most-common first (ties broken by name).
    pub top_types: Vec<(String, usize)>,
}

/// Detect whether a vault is an OKF bundle and surface orientation signals.
///
/// `root` is the vault/bundle root; `files` are its already-parsed documents
/// (typically the cache-validated set). Reserved files (`index.md`/`log.md`)
/// are excluded from the concept ratio — they are structural, not concepts.
pub fn detect_bundle<F: std::borrow::Borrow<VaultFile>>(root: &Path, files: &[F]) -> BundleInfo {
    let total_docs = files.len();
    let mut reserved_files = 0usize;
    let mut non_reserved = 0usize;
    let mut concept_docs = 0usize;
    let mut has_root_index = false;
    let mut has_root_log = false;
    let mut type_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();

    for vf in files.iter().map(std::borrow::Borrow::borrow) {
        match reserved_file(&vf.path) {
            Some(kind) => {
                reserved_files += 1;
                if vf.path.parent() == Some(root) {
                    match kind {
                        ReservedFile::Index => has_root_index = true,
                        ReservedFile::Log => has_root_log = true,
                    }
                }
            }
            None => {
                non_reserved += 1;
                if let Some(t) = vf.frontmatter.as_ref().and_then(Frontmatter::okf_type) {
                    concept_docs += 1;
                    *type_counts.entry(t).or_insert(0) += 1;
                }
            }
        }
    }

    let concept_ratio = if non_reserved == 0 {
        0.0
    } else {
        concept_docs as f64 / non_reserved as f64
    };

    let is_okf_bundle =
        concept_docs >= 1 && (concept_ratio >= BUNDLE_CONCEPT_RATIO_THRESHOLD || has_root_index);

    // Most-common type first; ties broken alphabetically (BTreeMap key order).
    let mut top_types: Vec<(String, usize)> = type_counts.into_iter().collect();
    top_types.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    BundleInfo {
        is_okf_bundle,
        total_docs,
        concept_docs,
        reserved_files,
        concept_ratio,
        has_root_index,
        has_root_log,
        top_types,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SourcePosition;
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn fm(pairs: &[(&str, serde_json::Value)]) -> Frontmatter {
        let mut data = HashMap::new();
        for (k, v) in pairs {
            data.insert((*k).to_string(), v.clone());
        }
        Frontmatter {
            data,
            position: SourcePosition::start(),
        }
    }

    #[test]
    fn accessors_read_recommended_fields() {
        let f = fm(&[
            ("type", serde_json::json!("BigQuery Table")),
            ("title", serde_json::json!("Customer Orders")),
            ("description", serde_json::json!("One row per order.")),
            (
                "resource",
                serde_json::json!("https://console.cloud.google.com/x"),
            ),
            ("timestamp", serde_json::json!("2026-05-28T14:30:00Z")),
        ]);
        assert_eq!(f.okf_type().as_deref(), Some("BigQuery Table"));
        assert_eq!(f.okf_title().as_deref(), Some("Customer Orders"));
        assert_eq!(f.okf_description().as_deref(), Some("One row per order."));
        assert_eq!(
            f.okf_resource().as_deref(),
            Some("https://console.cloud.google.com/x")
        );
        assert_eq!(f.okf_timestamp().as_deref(), Some("2026-05-28T14:30:00Z"));
        assert!(f.is_okf_concept());
    }

    #[test]
    fn sources_read_as_a_list_whatever_shape_they_were_written_in() {
        let f = fm(&[(
            "sources",
            serde_json::json!([
                {"id": "ga4", "resource": "https://example.com/schema", "title": "Schema",
                 "author": "team:docs", "last_modified": "2026-05-30"},
                {"resource": "/references/paper.md"},
                {"title": "no resource, so not a source"},
                "not a mapping",
            ]),
        )]);
        let sources = f.okf_sources();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].id.as_deref(), Some("ga4"));
        assert_eq!(sources[0].author.as_deref(), Some("team:docs"));
        assert_eq!(sources[1].resource, "/references/paper.md");
        assert_eq!(sources[1].id, None);

        // One entry written without the list dash is a list of one.
        let single = fm(&[("sources", serde_json::json!({"resource": "raw/a.md"}))]);
        assert_eq!(single.okf_sources().len(), 1);
        // Null, an empty string and an absent key are all no sources.
        assert!(
            fm(&[("sources", serde_json::Value::Null)])
                .okf_sources()
                .is_empty()
        );
        assert!(
            fm(&[("sources", serde_json::json!(""))])
                .okf_sources()
                .is_empty()
        );
        assert!(fm(&[]).okf_sources().is_empty());
    }

    #[test]
    fn generated_replaces_the_v01_timestamp() {
        let current = fm(&[
            (
                "generated",
                serde_json::json!({"by": "agent/1", "at": "2026-06-20T22:53:05Z"}),
            ),
            ("timestamp", serde_json::json!("2020-01-01T00:00:00Z")),
        ]);
        assert_eq!(current.okf_generated().unwrap().by, "agent/1");
        assert_eq!(
            current.okf_timestamp().as_deref(),
            Some("2026-06-20T22:53:05Z")
        );

        let legacy = fm(&[("timestamp", serde_json::json!("2026-05-28T14:30:00Z"))]);
        assert_eq!(legacy.okf_generated(), None);
        assert_eq!(
            legacy.okf_timestamp().as_deref(),
            Some("2026-05-28T14:30:00Z")
        );

        // `by` is required: without it there is no `generated`.
        let anonymous = fm(&[("generated", serde_json::json!({"at": "2026-06-20"}))]);
        assert_eq!(anonymous.okf_generated(), None);
    }

    #[test]
    fn timestamps_are_a_date_time_with_an_offset_or_a_date() {
        let instant = parse_timestamp("2026-06-30T14:00:00+02:00").unwrap();
        assert_eq!(instant.to_rfc3339(), "2026-06-30T12:00:00+00:00");
        assert_eq!(
            parse_timestamp(" 2026-06-30 ").unwrap().to_rfc3339(),
            "2026-06-30T00:00:00+00:00"
        );
        for malformed in [
            "2026-06-30T14:00:00",
            "30/06/2026",
            "next week",
            "",
            "2026-13-01",
        ] {
            assert!(parse_timestamp(malformed).is_none(), "{malformed:?}");
        }
    }

    fn verified(generated_at: Option<&str>, events: serde_json::Value) -> TrustTier {
        let mut pairs = vec![("verified", events)];
        if let Some(at) = generated_at {
            pairs.push(("generated", serde_json::json!({"by": "agent/1", "at": at})));
        }
        fm(&pairs).okf_trust_tier()
    }

    #[test]
    fn the_trust_tier_counts_only_checks_made_since_the_content_changed() {
        let changed = Some("2026-06-20T00:00:00Z");
        assert_eq!(
            verified(changed, serde_json::json!([])),
            TrustTier::Unverified
        );
        assert_eq!(
            verified(
                changed,
                serde_json::json!([{"by": "process:nightly", "at": "2026-06-26T02:00:00Z"}])
            ),
            TrustTier::MachineConfirmed
        );
        assert_eq!(
            verified(
                changed,
                serde_json::json!([
                    {"by": "process:nightly", "at": "2026-06-26T02:00:00Z"},
                    {"by": "human:ada", "at": "2026-06-25T09:00:00Z"},
                ])
            ),
            TrustTier::HumanReviewed
        );
        // A person read the text before an agent rewrote it: that review
        // says nothing about what is there now.
        assert_eq!(
            verified(
                changed,
                serde_json::json!([{"by": "human:ada", "at": "2026-06-19T09:00:00Z"}])
            ),
            TrustTier::Unverified
        );
        // A check at the very instant of the change is current.
        assert_eq!(
            verified(
                changed,
                serde_json::json!({"by": "human:ada", "at": "2026-06-20"})
            ),
            TrustTier::HumanReviewed
        );
        // With no `generated`, every check is current.
        assert_eq!(
            verified(
                None,
                serde_json::json!({"by": "human:ada", "at": "2019-01-01"})
            ),
            TrustTier::HumanReviewed
        );
        // A team is not a person, and an event missing a key or a readable
        // time is no event.
        assert_eq!(
            verified(
                None,
                serde_json::json!([{"by": "team:finance", "at": "2026-06-26"}])
            ),
            TrustTier::MachineConfirmed
        );
        assert_eq!(
            verified(
                None,
                serde_json::json!([{"by": "human:ada"}, {"by": "human:bo", "at": "soon"}])
            ),
            TrustTier::Unverified
        );
        assert!(TrustTier::Unverified < TrustTier::MachineConfirmed);
        assert!(TrustTier::MachineConfirmed < TrustTier::HumanReviewed);
    }

    #[test]
    fn status_defaults_to_stable_and_an_unknown_value_is_not_stable() {
        assert_eq!(fm(&[]).okf_status(), Status::Stable);
        assert_eq!(
            fm(&[("status", serde_json::json!("draft"))]).okf_status(),
            Status::Draft
        );
        assert_eq!(
            fm(&[("status", serde_json::json!("deprecated"))]).okf_status(),
            Status::Deprecated
        );
        let odd = fm(&[("status", serde_json::json!("in review"))]).okf_status();
        assert_eq!(odd, Status::Other("in review".to_string()));
        assert!(!odd.is_current());
        assert!(Status::Stable.is_current());
        assert!(!Status::Deprecated.is_current());
    }

    #[test]
    fn a_stale_after_that_does_not_parse_is_never_fresh() {
        let now = parse_timestamp("2026-07-01").unwrap();
        let past = fm(&[("stale_after", serde_json::json!("2026-06-30"))]);
        assert!(past.okf_stale_after().unwrap().is_stale(now));
        let future = fm(&[("stale_after", serde_json::json!("2026-09-23T00:00:00Z"))]);
        assert!(!future.okf_stale_after().unwrap().is_stale(now));
        // Stale exactly at the instant.
        let exactly = fm(&[("stale_after", serde_json::json!("2026-07-01T00:00:00Z"))]);
        assert!(exactly.okf_stale_after().unwrap().is_stale(now));

        let malformed = fm(&[("stale_after", serde_json::json!("in three months"))]);
        assert_eq!(
            malformed.okf_stale_after(),
            Some(StaleAfter::Malformed("in three months".to_string()))
        );
        assert!(malformed.okf_stale_after().unwrap().is_stale(now));
        // Empty and null are an absent key.
        assert_eq!(
            fm(&[("stale_after", serde_json::json!(""))]).okf_stale_after(),
            None
        );
        assert_eq!(
            fm(&[("stale_after", serde_json::Value::Null)]).okf_stale_after(),
            None
        );
    }

    #[test]
    fn only_a_person_is_a_human_actor() {
        assert!(is_human_actor("human:ada"));
        for other in [
            "human:",
            "team:finance",
            "process:nightly",
            "agent/1.0",
            "Human:ada",
        ] {
            assert!(!is_human_actor(other), "{other}");
        }
    }

    #[test]
    fn empty_and_missing_fields_are_none() {
        let f = fm(&[("type", serde_json::json!("   "))]);
        assert_eq!(f.okf_type(), None);
        assert!(!f.is_okf_concept());
        let g = fm(&[]);
        assert_eq!(g.okf_title(), None);
    }

    #[test]
    fn reserved_files_detected_case_insensitively() {
        assert_eq!(
            reserved_file(Path::new("/v/index.md")),
            Some(ReservedFile::Index)
        );
        assert_eq!(
            reserved_file(Path::new("/v/sub/LOG.md")),
            Some(ReservedFile::Log)
        );
        assert_eq!(reserved_file(Path::new("/v/orders.md")), None);
    }

    #[test]
    fn concept_id_strips_root_and_suffix() {
        let root = PathBuf::from("/vault");
        assert_eq!(
            concept_id(&root, &PathBuf::from("/vault/tables/users.md")),
            "tables/users"
        );
        assert_eq!(
            concept_id(&root, &PathBuf::from("tables/users.md")),
            "tables/users"
        );
    }

    #[test]
    fn normalize_targets() {
        assert_eq!(
            normalize_link_target("/tables/orders.md"),
            Some(vec!["tables".to_string(), "orders".to_string()])
        );
        assert_eq!(
            normalize_link_target("./customers.md#schema"),
            Some(vec!["customers".to_string()])
        );
        assert_eq!(
            normalize_link_target("../shared/glossary.md"),
            Some(vec!["shared".to_string(), "glossary".to_string()])
        );
        assert_eq!(normalize_link_target("https://example.com"), None);
        assert_eq!(normalize_link_target("#anchor"), None);
        assert_eq!(normalize_link_target(""), None);
        // A `#` in a note's name, kept escaped so it isn't read as the
        // start of a fragment.
        assert_eq!(
            normalize_link_target("C%23 Notes.md#Part"),
            Some(vec!["c# notes".to_string()])
        );
        assert_eq!(
            normalize_link_target("C# Notes.md"),
            Some(vec!["c".to_string()])
        );
        // Backslash separators normalize the same as `/` (consistent with concept_id).
        assert_eq!(
            normalize_link_target("\\tables\\orders.md"),
            Some(vec!["tables".to_string(), "orders".to_string()])
        );
        // A name is the same name whichever way its accents are encoded.
        assert_eq!(
            normalize_link_target("Notes/Cafe\u{301}.md"),
            normalize_link_target("notes/CAF\u{c9}")
        );
    }

    #[test]
    fn link_path_escapes_round_trip() {
        for path in [
            "C# Notes.md",
            "100% done.md",
            "50%23.md",
            "a%25b.md",
            "%2523 #%.md",
            "plain.md",
            "%2",
        ] {
            let escaped = escape_link_path(path);
            assert!(!escaped.contains('#'), "{escaped}");
            assert_eq!(unescape_link_path(&escaped), path, "{escaped}");
        }
        assert_eq!(escape_link_path("C# Notes.md"), "C%23 Notes.md");
        assert_eq!(escape_link_path("50%23.md"), "50%2523.md");
        assert_eq!(escape_link_path("100% done.md"), "100% done.md");
    }

    #[test]
    fn a_document_without_a_type_is_not_a_concept_and_still_conformant() {
        let ok = check_concept(
            Some(&fm(&[("type", serde_json::json!("Playbook"))])),
            Path::new("/v/playbooks/x.md"),
        );
        assert!(ok.conformant && ok.has_type && ok.issues.is_empty());

        let no_type = check_concept(Some(&fm(&[])), Path::new("/v/x.md"));
        assert!(no_type.conformant);
        assert!(no_type.has_frontmatter);
        assert!(!no_type.has_type);
        assert_eq!(
            no_type.issues,
            ["not a concept: its frontmatter has no `type`"]
        );

        let no_fm = check_concept(None, Path::new("/v/AGENTS.md"));
        assert!(no_fm.conformant);
        assert!(!no_fm.has_frontmatter);
        assert_eq!(no_fm.issues, ["not a concept: it has no frontmatter"]);
    }

    #[test]
    fn reserved_files_are_conformant_without_type() {
        let idx = check_concept(None, Path::new("/v/index.md"));
        assert!(idx.conformant);
        assert_eq!(idx.reserved, Some(ReservedFile::Index));
        assert!(idx.issues.is_empty());
    }

    fn vfile(path: &str, type_: Option<&str>) -> VaultFile {
        use crate::models::FileMetadata;
        let p = PathBuf::from(path);
        let meta = FileMetadata {
            path: p.clone(),
            size: 0,
            created_at: 0.0,
            modified_at: 0.0,
            checksum: String::new(),
            is_attachment: false,
        };
        let mut vf = VaultFile::new(p, String::new(), meta);
        vf.frontmatter = type_.map(|t| fm(&[("type", serde_json::json!(t))]));
        vf
    }

    #[test]
    fn detect_bundle_flags_a_typed_vault() {
        let root = PathBuf::from("/v");
        let files = vec![
            vfile("/v/tables/orders.md", Some("BigQuery Table")),
            vfile("/v/tables/customers.md", Some("BigQuery Table")),
            vfile("/v/playbooks/etl.md", Some("Playbook")),
            vfile("/v/index.md", None),
            vfile("/v/log.md", None),
        ];
        let info = detect_bundle(&root, &files);
        assert!(info.is_okf_bundle);
        assert_eq!(info.total_docs, 5);
        assert_eq!(info.concept_docs, 3);
        assert_eq!(info.reserved_files, 2);
        assert_eq!(info.concept_ratio, 1.0);
        assert!(info.has_root_index);
        assert!(info.has_root_log);
        // Most-common type first; ties broken alphabetically.
        assert_eq!(
            info.top_types,
            vec![
                ("BigQuery Table".to_string(), 2),
                ("Playbook".to_string(), 1)
            ]
        );
    }

    #[test]
    fn detect_bundle_ignores_plain_obsidian_vault() {
        let root = PathBuf::from("/v");
        // Untyped notes, even with a stray index.md, are not an OKF bundle.
        let files = vec![
            vfile("/v/daily/monday.md", None),
            vfile("/v/ideas.md", None),
            vfile("/v/index.md", None),
        ];
        let info = detect_bundle(&root, &files);
        assert!(!info.is_okf_bundle);
        assert_eq!(info.concept_docs, 0);
        assert_eq!(info.concept_ratio, 0.0);
        assert!(info.has_root_index);
        assert!(info.top_types.is_empty());
    }

    #[test]
    fn detect_bundle_root_index_qualifies_below_ratio() {
        let root = PathBuf::from("/v");
        // One typed concept out of three (ratio 0.33 < 0.5), but a root index.md
        // present plus at least one concept → still a bundle.
        let files = vec![
            vfile("/v/orders.md", Some("Table")),
            vfile("/v/notes.md", None),
            vfile("/v/scratch.md", None),
            vfile("/v/index.md", None),
        ];
        let info = detect_bundle(&root, &files);
        assert!(info.concept_ratio < BUNDLE_CONCEPT_RATIO_THRESHOLD);
        assert!(info.has_root_index);
        assert!(info.is_okf_bundle);
    }

    #[test]
    fn detect_bundle_nested_reserved_not_counted_as_root() {
        let root = PathBuf::from("/v");
        let files = vec![
            vfile("/v/tables/orders.md", Some("Table")),
            vfile("/v/tables/index.md", None), // nested index, not root
        ];
        let info = detect_bundle(&root, &files);
        assert!(!info.has_root_index);
        assert_eq!(info.reserved_files, 1);
        // Ratio is 1.0 (one concept, one reserved excluded) → still a bundle.
        assert!(info.is_okf_bundle);
    }
}
