//! Vault lint: what in a vault needs upkeep.
//!
//! A knowledge base decays quietly. Links point at pages nobody wrote, pages
//! drift out of every index, a source changes after the page built on it, a
//! page names a concept without linking to it. None of that breaks a note,
//! so nothing reports it, and the upkeep is exactly the bookkeeping people
//! give up on.
//!
//! [`LintTools::lint`] finds it in one pass over what the server already
//! holds: the parsed notes, the link graph and the vault's own rules. Every
//! check is deterministic and cheap. What needs judgment (do two pages
//! contradict each other, is a claim still true) is left to the reader, with
//! the candidates laid out.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aho_corasick::{AhoCorasick, MatchKind};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use turbovault_core::okf::{self, StaleAfter, Status};
use turbovault_core::{Link, LinkType, Result, Severity, VaultFile, is_external_target};
use turbovault_parser::parsers::link_utils::markdown_link_target;
use turbovault_parser::slugify;
use turbovault_vault::{VaultManager, VaultPolicy};

/// One kind of upkeep [`LintTools::lint`] looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LintCheck {
    /// Links to notes that don't exist, and to headings or blocks that
    /// aren't in the note they name.
    Links,
    /// Notes no other note links to.
    Orphans,
    /// A note names another note in plain text without linking to it.
    Mentions,
    /// Pages past their `stale_after`, or older than a source they cite.
    Stale,
    /// Sources that can't be found, and sources no page cites yet.
    Sources,
    /// Links to deprecated pages, replacements that don't exist, pages
    /// changed since they were last verified.
    Lifecycle,
    /// Notes missing from their folder's `index.md`, and pages with no
    /// description for an index to show.
    Catalog,
}

impl LintCheck {
    /// Every check, in the order their findings are reported.
    pub const ALL: [LintCheck; 7] = [
        LintCheck::Links,
        LintCheck::Stale,
        LintCheck::Sources,
        LintCheck::Lifecycle,
        LintCheck::Catalog,
        LintCheck::Orphans,
        LintCheck::Mentions,
    ];

    /// The check's name, as tools take and report it.
    pub fn name(self) -> &'static str {
        match self {
            LintCheck::Links => "links",
            LintCheck::Orphans => "orphans",
            LintCheck::Mentions => "mentions",
            LintCheck::Stale => "stale",
            LintCheck::Sources => "sources",
            LintCheck::Lifecycle => "lifecycle",
            LintCheck::Catalog => "catalog",
        }
    }

    /// The check named `name`, if there is one.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|check| check.name().eq_ignore_ascii_case(name.trim()))
    }
}

/// One thing that needs upkeep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LintIssue {
    /// The check that found it.
    pub check: LintCheck,
    /// How much it matters. Lint findings are `Info` or `Warning`: nothing
    /// here stops a note from working.
    pub severity: Severity,
    /// Vault-relative path of the note to look at. `None` when the finding
    /// is about a note that doesn't exist.
    pub path: Option<String>,
    /// The line in that note, when the finding has one.
    pub line: Option<usize>,
    /// What is wrong.
    pub message: String,
    /// What to do about it.
    pub suggestion: Option<String>,
    /// Vault-relative paths of the other notes involved.
    pub related: Vec<String>,
}

/// The most other notes one finding lists. The message says how many there
/// are in all.
const MAX_RELATED: usize = 20;

/// The most unlinked mentions reported for one note. Past this the note is a
/// page of prose that names half the vault, and more findings add nothing.
const MAX_MENTIONS_PER_NOTE: usize = 10;

/// The shortest note name looked for in other notes' text. Shorter names
/// (`AI`, `Go`) match too much prose to be worth reporting.
const MIN_MENTION_CHARS: usize = 3;

/// The most files looked at under the immutable folders when listing
/// sources no page cites.
const MAX_SOURCE_FILES: usize = 10_000;

/// The most folders walked under the immutable folders.
const MAX_SOURCE_FOLDERS: usize = 10_000;

/// File extensions that are a source's attachments rather than sources:
/// nobody writes a page about a screenshot.
const ASSET_EXTENSIONS: [&str; 20] = [
    "avif", "bmp", "gif", "jpeg", "jpg", "png", "svg", "webp", "ico", "flac", "m4a", "mp3", "ogg",
    "wav", "webm", "3gp", "mkv", "mov", "mp4", "ogv",
];

/// Vault lint over a vault. See the [module docs](self).
pub struct LintTools {
    manager: Arc<VaultManager>,
}

/// What the checks read: the notes, and what the link graph says about them.
struct Snapshot {
    root: PathBuf,
    notes: Vec<Arc<VaultFile>>,
    /// Index into `notes` by absolute path.
    by_path: HashMap<PathBuf, usize>,
    /// Vault-relative path of each note, in step with `notes`.
    relative: Vec<String>,
    /// Links that resolve to no note, by the note they are in.
    unresolved: HashMap<PathBuf, Vec<Link>>,
    /// How many links point at each note.
    inbound: HashMap<PathBuf, usize>,
    /// The notes each note links to.
    forward: HashMap<PathBuf, HashSet<PathBuf>>,
    /// The notes that link to each deprecated note.
    backlinks_of_deprecated: HashMap<PathBuf, Vec<PathBuf>>,
    policy: Arc<VaultPolicy>,
    now: DateTime<Utc>,
}

impl LintTools {
    /// Lint over `manager`'s vault.
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Run `checks` and return what they find, most pressing kind first and
    /// in a stable order within each kind.
    ///
    /// With `note`, a vault-relative path, only findings about that note
    /// come back, and its broken links are listed one by one with their
    /// lines instead of grouped by the missing page.
    pub async fn lint(&self, checks: &[LintCheck], note: Option<&str>) -> Result<Vec<LintIssue>> {
        let only = match note {
            Some(path) => {
                let resolved = self.manager.resolve_path(Path::new(path))?;
                self.manager.ensure_exists(Path::new(path)).await?;
                Some(resolved)
            }
            None => None,
        };
        let snapshot = self.snapshot().await;
        let wanted = |check: LintCheck| checks.contains(&check);

        let mut issues = Vec::new();
        for check in LintCheck::ALL {
            if !wanted(check) {
                continue;
            }
            match check {
                LintCheck::Links => snapshot.links(only.as_deref(), &mut issues),
                LintCheck::Stale => snapshot.stale(&mut issues),
                LintCheck::Sources => snapshot.sources(&mut issues),
                LintCheck::Lifecycle => snapshot.lifecycle(&mut issues),
                LintCheck::Catalog => snapshot.catalog(&mut issues),
                LintCheck::Orphans => snapshot.orphans(&mut issues),
                LintCheck::Mentions => snapshot.mentions(only.as_deref(), &mut issues),
            }
        }

        if let Some(only) = &only {
            let relative = self.manager.relative_path(only);
            issues.retain(|issue| issue.path.as_deref() == Some(relative.as_str()));
        }
        Ok(issues)
    }

    async fn snapshot(&self) -> Snapshot {
        let notes = self.manager.notes_validated().await;
        let root = self.manager.vault_path().clone();
        let by_path: HashMap<PathBuf, usize> = notes
            .iter()
            .enumerate()
            .map(|(index, note)| (note.path.clone(), index))
            .collect();
        let relative: Vec<String> = notes
            .iter()
            .map(|note| self.manager.relative_path(&note.path))
            .collect();
        let deprecated: Vec<&PathBuf> = notes
            .iter()
            .filter(|note| {
                note.frontmatter
                    .as_ref()
                    .is_some_and(|fm| fm.okf_status() == Status::Deprecated)
            })
            .map(|note| &note.path)
            .collect();

        let graph = self.manager.link_graph_flushed().await;
        let graph = graph.read().await;
        let unresolved = graph.all_unresolved_links().clone();
        let inbound = graph
            .degrees()
            .map(|(path, inbound, _)| (path.clone(), inbound))
            .collect();
        let forward = notes
            .iter()
            .map(|note| {
                let targets = graph
                    .forward_link_targets(&note.path)
                    .into_iter()
                    .cloned()
                    .collect();
                (note.path.clone(), targets)
            })
            .collect();
        let backlinks_of_deprecated = deprecated
            .into_iter()
            .map(|path| {
                let mut sources: Vec<PathBuf> =
                    graph.backlink_sources(path).into_iter().cloned().collect();
                sources.sort();
                sources.dedup();
                (path.clone(), sources)
            })
            .collect();
        drop(graph);

        Snapshot {
            root,
            notes,
            by_path,
            relative,
            unresolved,
            inbound,
            forward,
            backlinks_of_deprecated,
            // A policy that can't be read protects nothing the lint could
            // report on; writes are what it stops.
            policy: self.manager.policy().unwrap_or_default(),
            now: Utc::now(),
        }
    }
}

impl Snapshot {
    fn relative_of(&self, path: &Path) -> String {
        match self.by_path.get(path) {
            Some(&index) => self.relative[index].clone(),
            None => turbovault_core::path_to_slash(path.strip_prefix(&self.root).unwrap_or(path)),
        }
    }

    /// Whether the note at `index` is one of the vault's captured sources.
    fn is_source(&self, index: usize) -> bool {
        self.policy.immutable_root(&self.relative[index]).is_some()
    }

    /// Notes in path order, with their index: the order findings come in.
    fn in_path_order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.notes.len()).collect();
        order.sort_by(|&a, &b| self.relative[a].cmp(&self.relative[b]));
        order
    }

    // ----- links ----------------------------------------------------------

    fn links(&self, only: Option<&Path>, issues: &mut Vec<LintIssue>) {
        match only {
            Some(note) => self.broken_links_of(note, issues),
            None => self.wanted_pages(issues),
        }
        self.broken_anchors(only, issues);
    }

    /// Each broken link of one note, with its line.
    fn broken_links_of(&self, note: &Path, issues: &mut Vec<LintIssue>) {
        let Some(links) = self.unresolved.get(note) else {
            return;
        };
        let mut links: Vec<&Link> = links.iter().collect();
        links.sort_by_key(|link| (link.position.line, link.position.column));
        for link in links {
            issues.push(LintIssue {
                check: LintCheck::Links,
                severity: Severity::Warning,
                path: Some(self.relative_of(note)),
                line: Some(link.position.line),
                message: format!("Links to `{}`, which doesn't exist", link.target),
                suggestion: Some(
                    "Repoint the link at the note that was meant, or create the note".to_string(),
                ),
                related: Vec::new(),
            });
        }
    }

    /// Missing pages, most linked-to first: the concepts the vault mentions
    /// and never wrote up.
    fn wanted_pages(&self, issues: &mut Vec<LintIssue>) {
        // Missing target (as first written) and the notes that link to it,
        // keyed by the target folded for comparison.
        let mut wanted: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
        // In path order, so the spelling a page is listed under is the first
        // note's, the same on every run.
        let mut by_source: Vec<(String, &Vec<Link>)> = self
            .unresolved
            .iter()
            .map(|(source, links)| (self.relative_of(source), links))
            .collect();
        by_source.sort_by(|a, b| a.0.cmp(&b.0));
        for (source, links) in by_source {
            let mut links: Vec<&Link> = links.iter().collect();
            links.sort_by_key(|link| (link.position.line, link.position.column));
            for link in links {
                let name = link.target.split('#').next().unwrap_or("").trim();
                if name.is_empty() {
                    continue;
                }
                let entry = wanted
                    .entry(name.to_lowercase())
                    .or_insert_with(|| (name.to_string(), Vec::new()));
                entry.1.push(source.clone());
            }
        }
        let mut wanted: Vec<(String, Vec<String>)> = wanted
            .into_values()
            .map(|(name, mut sources)| {
                sources.sort();
                sources.dedup();
                (name, sources)
            })
            .collect();
        wanted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

        for (name, sources) in wanted {
            let count = sources.len();
            issues.push(LintIssue {
                check: LintCheck::Links,
                severity: Severity::Warning,
                path: None,
                line: None,
                message: format!(
                    "`{name}` doesn't exist, and {count} {} to it",
                    plural(count, "note links", "notes link")
                ),
                suggestion: Some(
                    "Write the page if the vault should have one, or repoint the links".to_string(),
                ),
                related: capped(sources),
            });
        }
    }

    /// Links to a heading or block that isn't in the note they name.
    fn broken_anchors(&self, only: Option<&Path>, issues: &mut Vec<LintIssue>) {
        for index in self.in_path_order() {
            let note = &self.notes[index];
            if only.is_some_and(|only| only != note.path) {
                continue;
            }
            for link in &note.links {
                if !matches!(
                    link.type_,
                    LinkType::HeadingRef | LinkType::BlockRef | LinkType::Anchor
                ) {
                    continue;
                }
                let Some((name, fragment)) = link.target.split_once('#') else {
                    continue;
                };
                // The note the link names: itself for `[[#Heading]]`.
                let target = if name.trim().is_empty() {
                    Some(index)
                } else {
                    self.resolve_note(index, name)
                };
                let Some(target) = target else {
                    continue; // A missing note is the broken-link check's.
                };
                let target_note = &self.notes[target];
                let found = match fragment.strip_prefix('^') {
                    Some(block) => target_note
                        .blocks
                        .iter()
                        .any(|b| b.block_id.as_deref() == Some(block.trim())),
                    None => has_heading(target_note, fragment),
                };
                if found {
                    continue;
                }
                let what = if fragment.starts_with('^') {
                    "block"
                } else {
                    "heading"
                };
                issues.push(LintIssue {
                    check: LintCheck::Links,
                    severity: Severity::Warning,
                    path: Some(self.relative[index].clone()),
                    line: Some(link.position.line),
                    message: format!(
                        "Links to the {what} `{fragment}` of `{}`, which has no such {what}",
                        self.relative[target]
                    ),
                    suggestion: Some(format!(
                        "Read the note's headings (read_note) and repoint the link, or link the note without the {what}"
                    )),
                    related: vec![self.relative[target].clone()],
                });
            }
        }
    }

    /// The note a link target written in note `from` resolves to, among the
    /// notes `from` is known to link to.
    fn resolve_note(&self, from: usize, name: &str) -> Option<usize> {
        let name = markdown_link_target(name.trim());
        let stem = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&name)
            .trim_end_matches(".md")
            .to_lowercase();
        self.forward
            .get(&self.notes[from].path)?
            .iter()
            .filter_map(|path| self.by_path.get(path).copied())
            .find(|&candidate| {
                let path = &self.notes[candidate].path;
                path.file_stem()
                    .is_some_and(|found| found.to_string_lossy().to_lowercase() == stem)
                    || self.notes[candidate]
                        .frontmatter
                        .as_ref()
                        .is_some_and(|fm| {
                            fm.aliases()
                                .iter()
                                .any(|alias| alias.to_lowercase() == stem)
                        })
            })
    }

    // ----- orphans --------------------------------------------------------

    fn orphans(&self, issues: &mut Vec<LintIssue>) {
        for index in self.in_path_order() {
            let note = &self.notes[index];
            if self.inbound.get(&note.path).copied().unwrap_or(0) > 0 {
                continue;
            }
            // A source nobody cites is the sources check's finding, and the
            // notes a vault is entered through are not linked to by design.
            if self.is_source(index) || self.is_entry_point(index) {
                continue;
            }
            issues.push(LintIssue {
                check: LintCheck::Orphans,
                severity: Severity::Info,
                path: Some(self.relative[index].clone()),
                line: None,
                message: "No other note links here".to_string(),
                suggestion: Some(
                    "Link it from a related note or an index, so it can be found by following links"
                        .to_string(),
                ),
                related: Vec::new(),
            });
        }
    }

    /// A note at the vault root that readers start from rather than arrive
    /// at: the index, the log, the conventions note, a README.
    fn is_entry_point(&self, index: usize) -> bool {
        let relative = &self.relative[index];
        if relative.contains('/') {
            return false;
        }
        let name = relative.to_lowercase();
        matches!(
            name.as_str(),
            "index.md" | "log.md" | "readme.md" | "agents.md" | "claude.md" | "home.md"
        ) || self
            .policy
            .conventions
            .as_deref()
            .is_some_and(|conventions| conventions.eq_ignore_ascii_case(relative))
    }

    // ----- mentions -------------------------------------------------------

    fn mentions(&self, only: Option<&Path>, issues: &mut Vec<LintIssue>) {
        // Every name a note answers to, as written, and the note it names.
        // The first note in path order keeps a name two notes share.
        let mut names: Vec<(String, usize)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for index in self.in_path_order() {
            let note = &self.notes[index];
            if okf::reserved_file(&note.path).is_some() {
                continue;
            }
            let mut candidates = vec![
                note.path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ];
            if let Some(fm) = &note.frontmatter {
                candidates.extend(fm.okf_title());
                candidates.extend(fm.aliases());
            }
            for name in candidates {
                let name = name.trim();
                if is_mentionable(name) && seen.insert(name.to_lowercase()) {
                    names.push((name.to_string(), index));
                }
            }
        }
        if names.is_empty() {
            return;
        }
        let Ok(matcher) = AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .match_kind(MatchKind::LeftmostLongest)
            .build(names.iter().map(|(name, _)| name.as_str()))
        else {
            return;
        };

        for index in self.in_path_order() {
            let note = &self.notes[index];
            if only.is_some_and(|only| only != note.path)
                || self.is_source(index)
                || okf::reserved_file(&note.path).is_some()
            {
                continue;
            }
            let linked = self.forward.get(&note.path);
            let text = prose_only(note);
            let mut reported: HashSet<usize> = HashSet::new();
            for found in matcher.find_iter(&text) {
                if reported.len() >= MAX_MENTIONS_PER_NOTE {
                    break;
                }
                let (name, target) = &names[found.pattern().as_usize()];
                let target = *target;
                let written = &text[found.start()..found.end()];
                if target == index
                    || reported.contains(&target)
                    || linked.is_some_and(|linked| linked.contains(&self.notes[target].path))
                    || !is_whole_word(&text, found.start(), found.end())
                    // A one-word name is an ordinary word as often as not:
                    // a note called `Plan` is not named by "the plan". It
                    // counts only when written with the name's own capitals.
                    || (!name.contains(char::is_whitespace) && written != name)
                {
                    continue;
                }
                reported.insert(target);
                issues.push(LintIssue {
                    check: LintCheck::Mentions,
                    severity: Severity::Info,
                    path: Some(self.relative[index].clone()),
                    line: None,
                    message: format!(
                        "Names `{written}` without linking to `{}`: \"{}\"",
                        self.relative[target],
                        excerpt(&note.content, found.start(), found.end())
                    ),
                    suggestion: Some(format!(
                        "Make it a link: [[{}]]",
                        self.relative[target].trim_end_matches(".md")
                    )),
                    related: vec![self.relative[target].clone()],
                });
            }
        }
    }

    // ----- stale ----------------------------------------------------------

    fn stale(&self, issues: &mut Vec<LintIssue>) {
        for index in self.in_path_order() {
            let note = &self.notes[index];
            let fm = note.frontmatter.as_ref();

            match fm.and_then(|fm| fm.okf_stale_after()) {
                Some(StaleAfter::At(instant)) if self.now >= instant => issues.push(LintIssue {
                    check: LintCheck::Stale,
                    severity: Severity::Warning,
                    path: Some(self.relative[index].clone()),
                    line: None,
                    message: format!(
                        "Stale since {}: its `stale_after` has passed",
                        instant.format("%Y-%m-%d")
                    ),
                    suggestion: Some(
                        "Check it against its sources, then update the page and its `stale_after`, or record the check in `verified`"
                            .to_string(),
                    ),
                    related: Vec::new(),
                }),
                Some(StaleAfter::Malformed(written)) => issues.push(LintIssue {
                    check: LintCheck::Stale,
                    severity: Severity::Warning,
                    path: Some(self.relative[index].clone()),
                    line: None,
                    message: format!(
                        "`stale_after: {written}` isn't a date, so the page can't be shown to be fresh"
                    ),
                    suggestion: Some(
                        "Write a date (`2026-09-30`) or a date and time with an offset (`2026-09-30T00:00:00Z`)"
                            .to_string(),
                    ),
                    related: Vec::new(),
                }),
                _ => {}
            }

            // A source file changed after the page built on it was last
            // written. Both times come from the same disk, so a copy or a
            // clone, which resets them together, flags nothing.
            if self.is_source(index) {
                continue;
            }
            let mut newer: Vec<String> = self
                .cited_files(index)
                .into_iter()
                .filter(|source| {
                    modified_at(source).is_some_and(|changed| {
                        changed > note.metadata.modified_at + MTIME_SLACK_SECONDS
                    })
                })
                .map(|source| self.relative_of(&source))
                .collect();
            newer.sort();
            newer.dedup();
            if !newer.is_empty() {
                let count = newer.len();
                issues.push(LintIssue {
                    check: LintCheck::Stale,
                    severity: Severity::Warning,
                    path: Some(self.relative[index].clone()),
                    line: None,
                    message: format!(
                        "{count} {} changed after this page was last written",
                        plural(count, "source it cites has", "sources it cites have")
                    ),
                    suggestion: Some(
                        "Read the changed sources and bring the page up to date".to_string(),
                    ),
                    related: capped(newer),
                });
            }
        }
    }

    /// The vault files a page cites: what its `sources` name, and the
    /// captured sources it links to.
    fn cited_files(&self, index: usize) -> Vec<PathBuf> {
        let note = &self.notes[index];
        let mut cited: Vec<PathBuf> = Vec::new();
        if let Some(fm) = &note.frontmatter {
            for source in fm.okf_sources() {
                if let PathField::Found(path) = self.path_field(index, &source.resource) {
                    cited.push(path);
                }
            }
        }
        if let Some(targets) = self.forward.get(&note.path) {
            for target in targets {
                if self
                    .by_path
                    .get(target)
                    .is_some_and(|&target| self.is_source(target))
                {
                    cited.push(target.clone());
                }
            }
        }
        cited
    }

    // ----- sources --------------------------------------------------------

    fn sources(&self, issues: &mut Vec<LintIssue>) {
        for index in self.in_path_order() {
            let Some(fm) = &self.notes[index].frontmatter else {
                continue;
            };
            for source in fm.okf_sources() {
                if let PathField::Missing(tried) = self.path_field(index, &source.resource) {
                    issues.push(LintIssue {
                        check: LintCheck::Sources,
                        severity: Severity::Warning,
                        path: Some(self.relative[index].clone()),
                        line: None,
                        message: format!(
                            "Its source `{}` isn't in the vault (looked for `{tried}`)",
                            source.resource
                        ),
                        suggestion: Some(
                            "Fix the path in `sources`, or capture the source into the vault"
                                .to_string(),
                        ),
                        related: Vec::new(),
                    });
                }
            }
        }
        self.uncited_sources(issues);
    }

    /// Captured sources that no page cites yet: what is waiting to be read.
    fn uncited_sources(&self, issues: &mut Vec<LintIssue>) {
        if self.policy.immutable.is_empty() {
            return;
        }
        // Every file a page outside the source folders points at, by path
        // and by bare name, lowercased.
        let mut cited: HashSet<String> = HashSet::new();
        for index in 0..self.notes.len() {
            if self.is_source(index) {
                continue;
            }
            let note = &self.notes[index];
            for link in &note.links {
                if link.type_ == LinkType::ExternalLink {
                    continue;
                }
                let target = markdown_link_target(link.target.split('#').next().unwrap_or(""));
                remember_target(&mut cited, &target);
            }
            if let Some(fm) = &note.frontmatter {
                for source in fm.okf_sources() {
                    if !is_external_target(&source.resource) {
                        remember_target(&mut cited, &markdown_link_target(&source.resource));
                    }
                }
            }
        }

        let mut files: Vec<String> = Vec::new();
        let mut folders = 0usize;
        for root in &self.policy.immutable {
            // Only a folder that is really inside the vault: a symlink to
            // somewhere else would list that place's files.
            let inside = self
                .root
                .join(root)
                .canonicalize()
                .ok()
                .zip(self.root.canonicalize().ok())
                .is_some_and(|(real, vault)| real.starts_with(vault));
            if inside {
                collect_files(&self.root, Path::new(root), &mut files, &mut folders);
            }
        }
        files.sort();
        files.dedup();
        for file in files {
            let lower = file.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            let stem = name.strip_suffix(".md").unwrap_or(name);
            if cited.contains(&lower)
                || cited.contains(lower.strip_suffix(".md").unwrap_or(&lower))
                || cited.contains(name)
                || cited.contains(stem)
            {
                continue;
            }
            issues.push(LintIssue {
                check: LintCheck::Sources,
                severity: Severity::Info,
                path: Some(file),
                line: None,
                message: "No page cites this source yet".to_string(),
                suggestion: Some(
                    "Read it and work what it says into the vault's pages, citing it".to_string(),
                ),
                related: Vec::new(),
            });
        }
    }

    /// Where a path field (OKF §6) written in note `index` leads.
    fn path_field(&self, index: usize, value: &str) -> PathField {
        let value = value.trim();
        if value.is_empty() || is_external_target(value) {
            return PathField::Elsewhere;
        }
        let path = markdown_link_target(value.split('#').next().unwrap_or(""));
        let from_root = path.starts_with('/');
        let folder = self.relative[index]
            .rsplit_once('/')
            .map_or("", |(folder, _)| folder);

        // From the note's own folder first, then from the vault root, which
        // is where OKF 0.2 and earlier wrote bare paths from.
        let mut candidates = Vec::new();
        if !from_root {
            candidates.extend(normalized(&format!("{folder}/{path}")));
        }
        candidates.extend(normalized(&path));
        for candidate in &candidates {
            let absolute = self.root.join(candidate);
            if self.by_path.contains_key(&absolute) || absolute.exists() {
                return PathField::Found(absolute);
            }
        }
        match candidates.into_iter().next() {
            // A description of a scope, such as `all queries in project X`,
            // is a source nobody can follow, not a path that fails.
            Some(_) if value.contains(char::is_whitespace) => PathField::Elsewhere,
            Some(tried) => PathField::Missing(tried),
            // It climbs out of the vault: external, and not ours to read.
            None => PathField::Elsewhere,
        }
    }

    // ----- lifecycle ------------------------------------------------------

    fn lifecycle(&self, issues: &mut Vec<LintIssue>) {
        for index in self.in_path_order() {
            let note = &self.notes[index];
            let Some(fm) = &note.frontmatter else {
                continue;
            };
            let status = fm.okf_status();

            if let Status::Other(written) = &status {
                issues.push(LintIssue {
                    check: LintCheck::Lifecycle,
                    severity: Severity::Info,
                    path: Some(self.relative[index].clone()),
                    line: None,
                    message: format!(
                        "`status: {written}` isn't `draft`, `stable` or `deprecated`, so readers that keep to current pages leave this one out"
                    ),
                    suggestion: Some("Use one of the three, or drop the key for `stable`".to_string()),
                    related: Vec::new(),
                });
            }

            if status == Status::Deprecated {
                let replacement = fm.okf_superseded_by();
                let replacement_path = replacement
                    .as_deref()
                    .map(|written| (written, self.path_field(index, written)));
                if let Some((written, PathField::Missing(tried))) = &replacement_path {
                    issues.push(LintIssue {
                        check: LintCheck::Lifecycle,
                        severity: Severity::Warning,
                        path: Some(self.relative[index].clone()),
                        line: None,
                        message: format!(
                            "`superseded_by: {written}` names a page that isn't in the vault (looked for `{tried}`)"
                        ),
                        suggestion: Some("Point it at the page that replaces this one".to_string()),
                        related: Vec::new(),
                    });
                }

                // Pages that still lean on it. An index or a log lists
                // history on purpose, and a replacement links back to what
                // it replaced.
                let replacement_file = match replacement_path {
                    Some((_, PathField::Found(path))) => Some(path),
                    _ => None,
                };
                let linking: Vec<String> = self
                    .backlinks_of_deprecated
                    .get(&note.path)
                    .into_iter()
                    .flatten()
                    .filter(|source| {
                        **source != note.path
                            && okf::reserved_file(source).is_none()
                            && replacement_file.as_ref() != Some(*source)
                    })
                    .map(|source| self.relative_of(source))
                    .collect();
                if !linking.is_empty() {
                    let count = linking.len();
                    let suggestion = match &replacement_file {
                        Some(path) => format!(
                            "Repoint the links at its replacement, `{}`",
                            self.relative_of(path)
                        ),
                        None => "Repoint the links at what replaced it, or remove them".to_string(),
                    };
                    issues.push(LintIssue {
                        check: LintCheck::Lifecycle,
                        severity: Severity::Info,
                        path: Some(self.relative[index].clone()),
                        line: None,
                        message: format!(
                            "Deprecated, and {count} {} to it",
                            plural(count, "page still links", "pages still link")
                        ),
                        suggestion: Some(suggestion),
                        related: capped(linking),
                    });
                }
            }

            // Checked once, then changed: the check no longer covers what
            // the page says.
            let changed = fm.okf_timestamp().as_deref().and_then(okf::parse_timestamp);
            let last_check = fm
                .okf_verified()
                .into_iter()
                .filter_map(|event| Some((okf::parse_timestamp(&event.at)?, event.by)))
                .max_by_key(|(at, _)| *at);
            if let (Some(changed), Some((checked, by))) = (changed, last_check)
                && checked < changed
            {
                issues.push(LintIssue {
                    check: LintCheck::Lifecycle,
                    severity: Severity::Info,
                    path: Some(self.relative[index].clone()),
                    line: None,
                    message: format!(
                        "Changed on {} after it was last verified ({} by {by}), so it counts as unverified",
                        changed.format("%Y-%m-%d"),
                        checked.format("%Y-%m-%d")
                    ),
                    suggestion: Some(
                        "Check the page against its sources and add the check to `verified`"
                            .to_string(),
                    ),
                    related: Vec::new(),
                });
            }
        }
    }

    // ----- catalog --------------------------------------------------------

    fn catalog(&self, issues: &mut Vec<LintIssue>) {
        // The index of each folder that has one.
        let indexes: HashMap<&Path, usize> = (0..self.notes.len())
            .filter(|&index| {
                okf::reserved_file(&self.notes[index].path) == Some(okf::ReservedFile::Index)
            })
            .filter_map(|index| Some((self.notes[index].path.parent()?, index)))
            .collect();
        if indexes.is_empty() {
            return;
        }

        let mut unlisted: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for index in self.in_path_order() {
            let note = &self.notes[index];
            if okf::reserved_file(&note.path).is_some() {
                continue;
            }
            let Some(&folder_index) = note.path.parent().and_then(|folder| indexes.get(folder))
            else {
                continue;
            };
            let listed = self
                .forward
                .get(&self.notes[folder_index].path)
                .is_some_and(|targets| targets.contains(&note.path));
            if !listed {
                unlisted
                    .entry(folder_index)
                    .or_default()
                    .push(self.relative[index].clone());
            }

            // An index entry is a link and a one-line summary. A page with
            // no description gives its index nothing to say about it.
            let is_concept_without_description = note
                .frontmatter
                .as_ref()
                .is_some_and(|fm| fm.is_okf_concept() && fm.okf_description().is_none());
            if is_concept_without_description {
                issues.push(LintIssue {
                    check: LintCheck::Catalog,
                    severity: Severity::Info,
                    path: Some(self.relative[index].clone()),
                    line: None,
                    message: "No `description`, so its entry in the folder's index has no summary"
                        .to_string(),
                    suggestion: Some(
                        "Add a one-sentence `description` to its frontmatter (update_frontmatter)"
                            .to_string(),
                    ),
                    related: Vec::new(),
                });
            }
        }

        let mut by_index: Vec<(usize, Vec<String>)> = unlisted.into_iter().collect();
        by_index.sort_by(|a, b| self.relative[a.0].cmp(&self.relative[b.0]));
        for (folder_index, notes) in by_index {
            let count = notes.len();
            issues.push(LintIssue {
                check: LintCheck::Catalog,
                severity: Severity::Info,
                path: Some(self.relative[folder_index].clone()),
                line: None,
                message: format!(
                    "{count} {} in its folder",
                    plural(
                        count,
                        "note isn't listed by the index",
                        "notes aren't listed by the index"
                    )
                ),
                suggestion: Some(
                    "Add them to the index (generate_index refreshes one it wrote)".to_string(),
                ),
                related: capped(notes),
            });
        }
    }
}

/// Where a path field leads.
enum PathField {
    /// To this file in the vault.
    Found(PathBuf),
    /// Nowhere: the vault has no file at this vault-relative path.
    Missing(String),
    /// Out of the vault (a URL, a path outside it) or to nothing that can
    /// be followed.
    Elsewhere,
}

/// File times can differ by a filesystem's rounding without anything having
/// changed.
const MTIME_SLACK_SECONDS: f64 = 2.0;

/// When the file at `path` was last modified, in seconds since the epoch.
fn modified_at(path: &Path) -> Option<f64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64(),
    )
}

/// `path` with `.` and `..` worked out, or `None` if it climbs out of the
/// vault or names nothing.
fn normalized(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            segment => parts.push(segment),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Record a link target under the spellings a source could be named by.
fn remember_target(cited: &mut HashSet<String>, target: &str) {
    let target = target
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/');
    if target.is_empty() {
        return;
    }
    let lower = target.to_lowercase();
    let name = lower
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&lower)
        .to_string();
    cited.insert(name.strip_suffix(".md").unwrap_or(&name).to_string());
    cited.insert(name);
    cited.insert(lower.strip_suffix(".md").unwrap_or(&lower).to_string());
    cited.insert(lower);
}

/// The files under `folder` (vault-relative) that are sources rather than a
/// source's attachments, as vault-relative paths.
fn collect_files(root: &Path, folder: &Path, files: &mut Vec<String>, folders: &mut usize) {
    let absolute = root.join(folder);
    if absolute.is_file() {
        files.push(turbovault_core::path_to_slash(folder));
        return;
    }
    *folders += 1;
    if *folders > MAX_SOURCE_FOLDERS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&absolute) else {
        return;
    };
    for entry in entries.flatten() {
        if files.len() >= MAX_SOURCE_FILES {
            return;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let relative = folder.join(&*name);
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_files(root, &relative, files, folders);
        } else if kind.is_file() {
            let extension = relative
                .extension()
                .map(|extension| extension.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let reserved = okf::reserved_file(&relative).is_some();
            if !reserved && !ASSET_EXTENSIONS.contains(&extension.as_str()) {
                files.push(turbovault_core::path_to_slash(&relative));
            }
        }
    }
}

/// Whether `note` has a heading a link fragment names. Obsidian matches a
/// heading's text loosely (case, punctuation and spacing don't count), so
/// both sides compare as slugs. `A#B` names the heading `B` under `A`; the
/// last part is the one that must exist.
fn has_heading(note: &VaultFile, fragment: &str) -> bool {
    let path: Vec<_> = fragment
        .split('#')
        .map(|s| slugify(&markdown_link_target(s)))
        .collect();
    if path.last().is_none_or(String::is_empty) {
        return true;
    }
    let mut parents: Vec<(u8, String, Option<&str>)> = Vec::new();
    for h in &note.headings {
        while parents.last().is_some_and(|(level, ..)| *level >= h.level) {
            parents.pop();
        }
        parents.push((h.level, slugify(&h.text), h.anchor.as_deref()));
        if parents.len() >= path.len()
            && path
                .iter()
                .rev()
                .zip(parents.iter().rev())
                .all(|(want, (_, text, id))| want == text || *id == Some(want.as_str()))
        {
            return true;
        }
    }
    false
}

/// Whether a note's name is worth looking for in other notes' text. A short
/// name, a number or a date (a daily note's name) matches prose that has
/// nothing to do with the note.
fn is_mentionable(name: &str) -> bool {
    name.chars().count() >= MIN_MENTION_CHARS
        && name.chars().any(char::is_alphabetic)
        && !name.contains('\n')
}

/// Whether the match at `start..end` of `text` stands alone, rather than
/// inside a longer word.
fn is_whole_word(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
}

/// A note's body with everything that isn't prose blanked out: links (a
/// name inside one is already linked), code and URLs. Every byte keeps its
/// place, so a match's offsets index the body too.
fn prose_only(note: &VaultFile) -> String {
    let body = &note.content;
    let mut bytes = body.as_bytes().to_vec();
    let mut blank = |range: std::ops::Range<usize>| {
        for byte in &mut bytes[range] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };

    // Paired Obsidian comments (`%% ... %%`) are never visible prose.
    for span in turbovault_parser::comment_ranges(body) {
        blank(span);
    }

    // Link positions index the whole file; the body is its tail.
    let prefix = (note.metadata.size as usize).checked_sub(body.len());
    if let Some(prefix) = prefix {
        for link in &note.links {
            let Some(start) = link.position.offset.checked_sub(prefix) else {
                continue; // In the frontmatter.
            };
            let end = start + link.position.length;
            if body
                .get(start..end)
                .is_some_and(|span| span.starts_with(['[', '!', '<']))
            {
                blank(start..end);
            }
        }
    }

    // Fenced code, indented code, math blocks, inline code/math and bare URLs.
    let mut offset = 0;
    let mut fence: Option<&str> = None;
    let mut in_display_math = false;
    let mut in_indented_code = false;
    let mut prev_blank = true;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let is_blank = trimmed.is_empty();
        let is_indented = line.starts_with("    ") || line.starts_with('\t');
        let opens = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker));
        match (fence, in_display_math, opens) {
            (None, false, Some(marker)) => {
                in_indented_code = false;
                fence = Some(marker);
                blank(offset..offset + line.len());
            }
            (Some(open), _, _) => {
                if trimmed.starts_with(open) {
                    fence = None;
                }
                blank(offset..offset + line.len());
            }
            (None, true, _) => {
                if trimmed.contains("$$") {
                    in_display_math = false;
                }
                blank(offset..offset + line.len());
            }
            (None, false, None) => {
                if let Some(after_open) = trimmed.strip_prefix("$$") {
                    in_indented_code = false;
                    if !after_open.contains("$$") {
                        in_display_math = true;
                    }
                    blank(offset..offset + line.len());
                } else if !is_blank && is_indented && (prev_blank || in_indented_code) {
                    in_indented_code = true;
                    blank(offset..offset + line.len());
                } else {
                    if !is_blank {
                        in_indented_code = false;
                    }
                    let line_bytes = line.as_bytes();
                    let mut code_start: Option<usize> = None;
                    let mut math_start: Option<usize> = None;
                    for (at, &byte) in line_bytes.iter().enumerate() {
                        if byte == b'`' && math_start.is_none() {
                            match code_start.take() {
                                Some(start) => blank(offset + start..offset + at + 1),
                                None => code_start = Some(at),
                            }
                        } else if byte == b'$' && code_start.is_none() {
                            let prev = at.checked_sub(1).map(|i| line_bytes[i]);
                            let next = line_bytes.get(at + 1).copied();
                            let escaped = prev == Some(b'\\');
                            if escaped {
                                continue;
                            }
                            match math_start {
                                Some(start) => {
                                    // Closing `$`: not preceded by ASCII whitespace,
                                    // not empty (`$$`), and not immediately followed by an ASCII digit.
                                    let valid_close = at > start + 1
                                        && !prev.is_some_and(|b| b.is_ascii_whitespace())
                                        && !next.is_some_and(|b| b.is_ascii_digit());
                                    if valid_close {
                                        blank(offset + start..offset + at + 1);
                                        math_start = None;
                                    } else if !next.is_some_and(|b| b.is_ascii_whitespace()) {
                                        // Treat this `$` as a potential new opening delimiter instead.
                                        math_start = Some(at);
                                    } else {
                                        math_start = None;
                                    }
                                }
                                None => {
                                    // Opening `$`: must not be followed by ASCII whitespace.
                                    if !next.is_some_and(|b| b.is_ascii_whitespace()) {
                                        math_start = Some(at);
                                    }
                                }
                            }
                        }
                    }
                    let mut search = 0;
                    while let Some(found) = line[search..].find("://") {
                        let at = search + found;
                        let start = line[..at]
                            .rfind(|c: char| c.is_whitespace() || matches!(c, '(' | '<' | '['))
                            .map_or(0, |before| before + 1);
                        let end = line[at..]
                            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '>' | ']'))
                            .map_or(line.len(), |after| at + after);
                        blank(offset + start..offset + end);
                        search = end.max(at + 3).min(line.len());
                    }
                }
            }
        }
        prev_blank = is_blank;
        offset += line.len();
    }
    // Only ASCII bytes were replaced, each by a space, and only whole spans
    // that began and ended on character boundaries.
    String::from_utf8(bytes).unwrap_or_else(|_| body.clone())
}

/// The text around `start..end` of `body`, on one line and trimmed to a
/// readable length.
fn excerpt(body: &str, start: usize, end: usize) -> String {
    const CONTEXT: usize = 40;
    let line_start = body[..start].rfind('\n').map_or(0, |at| at + 1);
    let line_end = body[end..].find('\n').map_or(body.len(), |at| end + at);
    let mut from = start.saturating_sub(CONTEXT).max(line_start);
    while !body.is_char_boundary(from) {
        from += 1;
    }
    let mut to = (end + CONTEXT).min(line_end);
    while !body.is_char_boundary(to) {
        to -= 1;
    }
    let mut text = String::new();
    if from > line_start {
        text.push('…');
    }
    text.push_str(body[from..to].trim());
    if to < line_end {
        text.push('…');
    }
    text
}

/// At most [`MAX_RELATED`] of `paths`.
fn capped(mut paths: Vec<String>) -> Vec<String> {
    paths.truncate(MAX_RELATED);
    paths
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_names_round_trip() {
        for check in LintCheck::ALL {
            assert_eq!(LintCheck::parse(check.name()), Some(check));
        }
        assert_eq!(LintCheck::parse(" Orphans "), Some(LintCheck::Orphans));
        assert_eq!(LintCheck::parse("typos"), None);
    }

    #[test]
    fn a_path_is_normalized_inside_the_vault_or_not_at_all() {
        assert_eq!(normalized("a/./b/../c.md").as_deref(), Some("a/c.md"));
        assert_eq!(normalized("/raw/x.md").as_deref(), Some("raw/x.md"));
        assert_eq!(normalized("../x.md"), None);
        assert_eq!(normalized("a/../../x.md"), None);
        assert_eq!(normalized(""), None);
    }

    #[test]
    fn a_block_id_ends_a_line() {
        let has_block = |text: &str, id: &str| {
            let file = turbovault_parser::Parser::new("/vault".into())
                .parse_file(Path::new("a.md"), text)
                .unwrap();
            file.blocks_with_ids().contains_key(id)
        };
        assert!(has_block("A claim. ^abc123\nNext.", "abc123"));
        assert!(has_block("^solo", "solo"));
        assert!(!has_block("A claim. ^abc1234", "abc123"));
        assert!(!has_block("x^abc123", "abc123"));
    }

    #[test]
    fn a_mention_is_a_whole_word() {
        let text = "the plans and a plan.";
        assert!(!is_whole_word(text, 4, 8)); // "plan" in "plans"
        assert!(is_whole_word(text, 16, 20));
    }

    #[test]
    fn an_excerpt_stays_on_its_line_and_on_character_boundaries() {
        let body = "first line\nécrit par Ada Okoye à Genève\nlast";
        let start = body.find("Ada").unwrap();
        assert_eq!(
            excerpt(body, start, start + 9),
            "écrit par Ada Okoye à Genève"
        );
        let long = format!("{} Ada {}", "é".repeat(60), "ü".repeat(60));
        let start = long.find("Ada").unwrap();
        let shown = excerpt(&long, start, start + 3);
        assert!(shown.starts_with('…') && shown.ends_with('…'), "{shown}");
    }
}
