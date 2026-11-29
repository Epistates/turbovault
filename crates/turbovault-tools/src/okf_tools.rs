//! Open Knowledge Format (OKF) tools.
//!
//! Two capabilities that make TurboVault a first-class OKF *consumer* and
//! *maintainer*:
//!
//! - [`OkfTools::validate`] — checks a vault (or subtree) against OKF 0.3
//!   (spec §11.1) and surfaces each concept's OKF metadata (`type`, `title`,
//!   `description`, `resource`, when it last changed, how many sources it
//!   cites). Designed to double as a CI gate: a document is non-conformant
//!   when its frontmatter block doesn't parse as a mapping.
//! - [`OkfTools::generate_index`] — synthesizes/refreshes `index.md` files for
//!   progressive disclosure (spec §6), enumerating each directory's concepts
//!   and subdirectories using their frontmatter `description`.
//!
//! Both operate on the existing vault model — OKF is layered semantics over
//! markdown + frontmatter, not a separate store.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use turbovault_core::Result;
use turbovault_core::okf::{self, ReservedFile};
use turbovault_core::{ChangePlan, Precondition};
use turbovault_parser::parse_citations;
use turbovault_parser::parsers::link_utils::markdown_link_path;
use turbovault_vault::VaultManager;

use crate::read_modify_write::{Change, read_modify_write};

/// OKF metadata and conformance for a single document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct OkfConceptInfo {
    /// Vault-relative path.
    pub path: String,
    /// OKF concept ID (bundle-relative path minus `.md`).
    pub concept_id: String,
    /// Whether the document is OKF-conformant.
    pub conformant: bool,
    /// Reserved-file kind (`index`/`log`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved: Option<ReservedFile>,
    /// OKF `type` — the only required field.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub type_: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The document's `title`, if set.
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Its `description`, if set.
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Its `resource`, the thing it describes, if set.
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Its `timestamp`, if set.
    pub timestamp: Option<String>,
    /// Number of citations under a `# Citations` heading (spec §8).
    pub citation_count: usize,
    /// Conformance issues, if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
}

/// Vault-wide OKF conformance report.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct OkfValidateReport {
    /// Total markdown documents examined.
    pub total: usize,
    /// Documents that are OKF-conformant.
    pub conformant: usize,
    /// Documents that are not conformant (the CI gate fails when > 0).
    pub non_conformant: usize,
    /// Non-reserved concept documents.
    pub concepts: usize,
    /// Reserved files (`index.md` / `log.md`).
    pub reserved_files: usize,
    /// Count of concepts per `type` value (bundle's type vocabulary).
    pub type_distribution: BTreeMap<String, usize>,
    /// Vault-relative paths of non-conformant documents (quick CI summary).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub non_conformant_paths: Vec<String>,
    /// Per-document detail.
    pub files: Vec<OkfConceptInfo>,
}

/// One generated/previewed index file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GeneratedIndex {
    /// Vault-relative path of the `index.md`.
    pub path: String,
    /// Number of entries (concepts + subdirectories) listed.
    pub entries: usize,
    /// Whether the file was written (false in dry-run, or if unchanged).
    pub written: bool,
}

/// Result of an index-generation run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GenerateIndexReport {
    /// Indexes generated or previewed, one per directory.
    pub indexes: Vec<GeneratedIndex>,
    /// Total entries across all generated indexes.
    pub total_entries: usize,
    /// Whether this was a dry run (nothing written).
    pub dry_run: bool,
}

/// What to index, and how, for [`OkfTools::refresh_indexes`]. Start from
/// `IndexRequest::default()`, which indexes the bundle root alone.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct IndexRequest<'a> {
    /// Vault-relative folder to index. `None` is the bundle root.
    pub directory: Option<&'a str>,
    /// Also index every folder below it.
    pub recursive: bool,
    /// Report what would be written without writing it.
    pub dry_run: bool,
    /// Replace an index that someone wrote by hand. Without it such an index
    /// is left alone and reported as [`IndexStatus::HandWritten`].
    pub replace_hand_written: bool,
    /// The commit message on a Git-backed vault.
    pub commit_message: Option<&'a str>,
}

/// What became of one folder's `index.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IndexStatus {
    /// It was written.
    Written,
    /// It already said what it should.
    Unchanged,
    /// A dry run: it would be written.
    WouldWrite,
    /// Someone wrote it by hand, so it was left alone.
    HandWritten,
}

/// One folder's index, as [`OkfTools::refresh_indexes`] reports it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct IndexOutcome {
    /// Vault-relative path of the `index.md`.
    pub path: String,
    /// Number of entries (notes and subfolders) the index lists.
    pub entries: usize,
    /// What became of it.
    pub status: IndexStatus,
    /// Whether the file was written: `status` is `written`. Kept for
    /// callers that read this before `status` existed.
    pub written: bool,
}

/// What [`OkfTools::refresh_indexes`] did.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct IndexReport {
    /// One entry per folder, by path.
    pub indexes: Vec<IndexOutcome>,
    /// Entries across all of them.
    pub total_entries: usize,
    /// Whether this was a dry run.
    pub dry_run: bool,
}

/// The last line of an index this tool wrote. It is how a later refresh
/// knows the file is its own to replace, and it tells a reader where the
/// text comes from.
const GENERATED_MARKER: &str = "<!-- Written by generate_index from each note's description. Change the notes, not this file. -->";

/// The frontmatter a new bundle-root index starts with (OKF §8.1).
const NEW_ROOT_FRONTMATTER: &str = "---\nokf_version: \"0.3\"\n---\n";

/// Whether an index's body is one this tool wrote: it ends with the marker,
/// or it has exactly the shape earlier versions wrote, which carried none
/// (a title, `## Notes` and `## Subdirectories`, and link entries).
fn looks_generated(body: &str) -> bool {
    if body.contains("<!-- Written by generate_index") {
        return true;
    }
    let mut lines = body.lines().filter(|line| !line.trim().is_empty());
    lines.next().is_some_and(|first| first.starts_with("# "))
        && lines.all(|line| {
            line == "## Notes" || line == "## Subdirectories" || line.starts_with("* [")
        })
}

/// Result of appending an entry to a `log.md` (spec §7).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct LogEntryResult {
    /// Vault-relative path of the `log.md`.
    pub path: String,
    /// The date section the entry was filed under (`YYYY-MM-DD`).
    pub date: String,
    /// Whether the `log.md` file was newly created.
    pub created_file: bool,
    /// Whether a new date section was created for this entry.
    pub created_section: bool,
}

/// OKF tooling over a vault.
pub struct OkfTools {
    manager: Arc<VaultManager>,
}

impl OkfTools {
    /// OKF tools over `manager`'s vault.
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    fn rel(&self, path: &Path) -> String {
        self.manager.relative_path(path)
    }

    /// Bundle-level OKF orientation signals: is this an OKF bundle, where is the
    /// progressive-disclosure entry point, and what is its type vocabulary.
    ///
    /// Cache-first (parsed notes validated against disk mtime, no re-scan) so it
    /// is cheap enough to fold into a first-contact discovery call.
    pub async fn bundle_info(&self) -> okf::BundleInfo {
        let files = self.manager.notes_validated().await;
        okf::detect_bundle(self.manager.vault_path().as_path(), &files)
    }

    /// Validate the vault (or a subtree) as an OKF 0.3 bundle (§11.1).
    ///
    /// A document is non-conformant when it has a frontmatter block that
    /// doesn't parse as a mapping. One with no `type` is not a concept,
    /// which is allowed; its `issues` say so. `subtree`, when given, is a
    /// vault-relative directory; only documents under it are examined, and
    /// one that isn't there is an error.
    pub async fn validate(&self, subtree: Option<&str>) -> Result<OkfValidateReport> {
        // Cache-first: parsed notes validated against disk mtime, no re-scan.
        let files = self.manager.notes_validated().await;
        let root = self.manager.vault_path();
        let filter_prefix = match subtree {
            Some(folder) => {
                let prefix = self.manager.resolve_path(Path::new(folder))?;
                if !prefix.is_dir() {
                    return Err(turbovault_core::Error::not_found(format!(
                        "folder {folder}: there is no such folder in the vault"
                    )));
                }
                Some(prefix)
            }
            None => None,
        };

        let mut infos: Vec<OkfConceptInfo> = Vec::new();
        let mut type_distribution: BTreeMap<String, usize> = BTreeMap::new();

        for vault_file in &files {
            let path = &vault_file.path;
            if let Some(prefix) = &filter_prefix
                && !path.starts_with(prefix)
            {
                continue;
            }

            let fm = vault_file.frontmatter.as_ref();
            let mut conformance = okf::check_concept(fm, path);
            // The one thing that makes a document non-conformant: a
            // frontmatter block that is there and can't be read.
            if let Some(reason) =
                crate::validation_tools::unreadable_frontmatter_reason(&self.manager, vault_file)
                    .await
            {
                conformance.conformant = false;
                conformance.issues = vec![format!(
                    "its frontmatter doesn't parse as a mapping: {reason}"
                )];
            }

            let type_ = fm.and_then(|f| f.okf_type());
            if let (Some(t), None) = (&type_, conformance.reserved) {
                *type_distribution.entry(t.clone()).or_insert(0) += 1;
            }

            infos.push(OkfConceptInfo {
                path: self.rel(path),
                concept_id: okf::concept_id(root, path),
                conformant: conformance.conformant,
                reserved: conformance.reserved,
                type_,
                title: fm.and_then(|f| f.okf_title()),
                description: fm.and_then(|f| f.okf_description()),
                resource: fm.and_then(|f| f.okf_resource()),
                timestamp: fm.and_then(|f| f.okf_timestamp()),
                // What the concept says it draws on: `sources`, or the
                // `# Citations` list OKF 0.1 used for it.
                citation_count: match fm.map(|f| f.okf_sources().len()) {
                    Some(sources) if sources > 0 => sources,
                    _ => parse_citations(&vault_file.content).len(),
                },
                issues: conformance.issues,
            });
        }

        // Stable, path-sorted output (cache iteration order is unspecified).
        infos.sort_by(|a, b| a.path.cmp(&b.path));

        let total = infos.len();
        let conformant = infos.iter().filter(|i| i.conformant).count();
        let reserved_files = infos.iter().filter(|i| i.reserved.is_some()).count();
        let non_conformant_paths: Vec<String> = infos
            .iter()
            .filter(|i| !i.conformant)
            .map(|i| i.path.clone())
            .collect();

        Ok(OkfValidateReport {
            total,
            conformant,
            non_conformant: total - conformant,
            concepts: infos
                .iter()
                .filter(|info| info.reserved.is_none() && info.type_.is_some())
                .count(),
            reserved_files,
            type_distribution,
            non_conformant_paths,
            files: infos,
        })
    }

    /// Generate or refresh `index.md` files, replacing whatever is there.
    ///
    /// [`Self::refresh_indexes`] is the fuller form: it leaves an index
    /// someone wrote by hand alone unless asked, and says what became of each
    /// one. This keeps the earlier behavior for callers that have it.
    ///
    /// - `directory`: vault-relative directory to index. `None` = the bundle
    ///   root.
    /// - `recursive`: also index every subdirectory.
    /// - `dry_run`: compute the indexes but do not write them.
    /// - `commit_message`: the commit message on a Git-backed vault.
    pub async fn generate_index(
        &self,
        directory: Option<&str>,
        recursive: bool,
        dry_run: bool,
        commit_message: Option<&str>,
    ) -> Result<GenerateIndexReport> {
        let report = self
            .refresh_indexes(&IndexRequest {
                directory,
                recursive,
                dry_run,
                replace_hand_written: true,
                commit_message,
            })
            .await?;
        Ok(GenerateIndexReport {
            indexes: report
                .indexes
                .into_iter()
                .map(|index| GeneratedIndex {
                    path: index.path,
                    entries: index.entries,
                    written: index.status == IndexStatus::Written,
                })
                .collect(),
            total_entries: report.total_entries,
            dry_run: report.dry_run,
        })
    }

    /// Write or refresh `index.md` files for progressive disclosure (OKF
    /// §8): each indexed folder gets one listing its notes, with their
    /// descriptions, and its subfolders.
    ///
    /// An index is replaced only when this tool wrote it, unless the request
    /// says otherwise: a catalog someone curated by hand is not something to
    /// overwrite on a routine refresh. Folders the vault keeps immutable are
    /// not indexed. The bundle root's index keeps the frontmatter it has, and
    /// a new one declares the OKF version. Every index that changes is
    /// written in one plan, so on a Git-backed vault a refresh is one commit.
    pub async fn refresh_indexes(&self, request: &IndexRequest<'_>) -> Result<IndexReport> {
        let IndexRequest {
            directory,
            recursive,
            dry_run,
            replace_hand_written,
            commit_message,
        } = *request;
        // Cache-first: parsed notes (validated against disk mtime) instead of a
        // fresh scan + re-parse of every file.
        let validated = self.manager.notes_validated().await;
        let root = self.manager.vault_path().clone();
        let base = match directory {
            Some(d) => {
                let base = self.manager.resolve_path(Path::new(d))?;
                if !base.is_dir() {
                    return Err(turbovault_core::Error::not_found(format!(
                        "folder {d}: there is no such folder in the vault"
                    )));
                }
                base
            }
            None => root.clone(),
        };
        // A folder the vault keeps immutable holds sources, not pages, and an
        // index written there could never be refreshed.
        let policy = self.manager.policy().unwrap_or_default();
        let immutable = |path: &Path| policy.immutable_root(&self.rel(path)).is_some();

        // Prefetch (title, description) per concept so index rendering needs no
        // further I/O.
        let meta: HashMap<PathBuf, ConceptMeta> = validated
            .iter()
            .map(|vf| {
                let fm = vf.frontmatter.as_ref();
                (
                    vf.path.clone(),
                    ConceptMeta {
                        title: fm.and_then(|f| f.okf_title()),
                        description: fm.and_then(|f| f.okf_description()),
                    },
                )
            })
            .collect();

        // Map each directory to its direct concept files (non-reserved .md) and
        // the set of its direct subdirectories.
        let mut dir_concepts: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        let mut dir_subdirs: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();

        // The folders that already have an index, which a parent's index
        // can link to.
        let mut indexed: HashSet<PathBuf> = HashSet::new();

        for vf in &validated {
            let path = &vf.path;
            let Some(parent) = path.parent() else {
                continue;
            };
            if immutable(path) {
                continue;
            }
            if okf::reserved_file(path) == Some(ReservedFile::Index) {
                indexed.insert(parent.to_path_buf());
            }
            if okf::reserved_file(path).is_none() {
                dir_concepts
                    .entry(parent.to_path_buf())
                    .or_default()
                    .push(path.clone());
            }
            // Register every ancestor directory up to root as a subdir of its parent.
            let mut cur = parent.to_path_buf();
            while cur.starts_with(&root) && cur != root {
                let Some(grandparent) = cur.parent() else {
                    break;
                };
                dir_subdirs
                    .entry(grandparent.to_path_buf())
                    .or_default()
                    .insert(cur.clone());
                if grandparent == root {
                    break;
                }
                cur = grandparent.to_path_buf();
            }
        }

        // Which directories to index.
        let mut target_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        let all_dirs: BTreeSet<PathBuf> = dir_concepts
            .keys()
            .chain(dir_subdirs.keys())
            .chain(dir_subdirs.values().flatten())
            .cloned()
            .collect();
        for dir in &all_dirs {
            let include = if recursive {
                dir.starts_with(&base)
            } else {
                *dir == base
            };
            if include {
                target_dirs.insert(dir.clone());
            }
        }
        // Ensure the base directory is considered even if it has no entries yet.
        if recursive || target_dirs.is_empty() {
            target_dirs.insert(base.clone());
        }

        // Every folder this run writes an index for can be linked to as well.
        for dir in &target_dirs {
            let has_entries = dir_concepts.get(dir).is_some_and(|notes| !notes.is_empty())
                || dir_subdirs.get(dir).is_some_and(|dirs| !dirs.is_empty());
            if has_entries {
                indexed.insert(dir.clone());
            }
        }

        let mut indexes = Vec::new();
        let mut total_entries = 0usize;
        let mut plan: Option<ChangePlan> = None;
        let mut written_at: Vec<usize> = Vec::new();

        for dir in &target_dirs {
            let concepts = dir_concepts.get(dir).cloned().unwrap_or_default();
            let subdirs = dir_subdirs.get(dir).cloned().unwrap_or_default();
            if concepts.is_empty() && subdirs.is_empty() {
                continue;
            }
            let entries = concepts.len() + subdirs.len();
            total_entries += entries;

            let index_abs = dir.join("index.md");
            let index_rel = self.rel(&index_abs);
            // Only a missing index counts as absent. One that can't be
            // read is somebody's file, not a gap to fill.
            let existing = match self.manager.read_file(&index_abs).await {
                Ok(existing) => Some(existing),
                Err(turbovault_core::Error::FileNotFound { .. }) => None,
                Err(e) => return Err(e),
            };

            // The bundle root's index may carry frontmatter (the OKF version,
            // a title, a license), which a refresh must keep. A new one
            // declares the version.
            let existing_block = existing
                .as_deref()
                .and_then(|text| Some((text, turbovault_parser::frontmatter_block(text)?)));
            let (frontmatter, existing_body) = match (&existing, existing_block) {
                (_, Some((text, block))) => (&text[..block.body_start], &text[block.body_start..]),
                (Some(text), None) => ("", text.as_str()),
                (None, None) if *dir == root => (NEW_ROOT_FRONTMATTER, ""),
                (None, None) => ("", ""),
            };
            let body = Self::render_index(dir, &concepts, &subdirs, &meta, &indexed);
            let content = format!("{frontmatter}{body}");

            let status = match &existing {
                Some(existing) if *existing == content => IndexStatus::Unchanged,
                Some(_) if !replace_hand_written && !looks_generated(existing_body) => {
                    IndexStatus::HandWritten
                }
                _ if dry_run => IndexStatus::WouldWrite,
                _ => {
                    // Held to what was just read, so an edit made since is
                    // refused rather than overwritten.
                    let precondition = match &existing {
                        Some(existing) => {
                            Precondition::ExpectBlob(self.manager.hash_bytes(existing.as_bytes())?)
                        }
                        None => Precondition::ExpectAbsent,
                    };
                    let so_far = plan.take().unwrap_or_else(|| ChangePlan::new(""));
                    plan = Some(
                        so_far
                            .upsert(index_rel.clone(), content.into_bytes())
                            .with_precondition(index_rel.clone(), precondition),
                    );
                    written_at.push(indexes.len());
                    IndexStatus::Written
                }
            };
            indexes.push(IndexOutcome {
                path: index_rel,
                entries,
                status,
                written: status == IndexStatus::Written,
            });
        }

        if let Some(mut plan) = plan {
            plan.message = match commit_message {
                Some(message) => message.to_string(),
                None if written_at.len() == 1 => {
                    format!("generate_index {}", indexes[written_at[0]].path)
                }
                None => format!("generate_index: {} indexes", written_at.len()),
            };
            self.manager.apply_changes(&plan).await?.into_result()?;
        }

        indexes.sort_by(|a, b| a.path.cmp(&b.path));

        Ok(IndexReport {
            indexes,
            total_entries,
            dry_run,
        })
    }

    /// Render an `index.md` body for a directory (spec §6 — no frontmatter),
    /// using prefetched concept metadata so no per-file I/O is needed.
    fn render_index(
        dir: &Path,
        concepts: &[PathBuf],
        subdirs: &BTreeSet<PathBuf>,
        meta: &HashMap<PathBuf, ConceptMeta>,
        indexed: &HashSet<PathBuf>,
    ) -> String {
        // Heading is the directory's own name (the bundle's folder name at root).
        let heading = dir.file_name().and_then(|n| n.to_str()).unwrap_or("Index");

        let mut out = format!("# {}\n", heading);

        // Concept entries, sorted by display title.
        let mut concept_entries: Vec<(String, String, Option<String>)> = Vec::new();
        for path in concepts {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let stem_title = || {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&file_name)
                    .to_string()
            };
            let (title, description) = match meta.get(path) {
                Some(m) => (
                    m.title.clone().unwrap_or_else(stem_title),
                    m.description.clone(),
                ),
                None => (stem_title(), None),
            };
            concept_entries.push((title, file_name, description));
        }
        // By title, then by file name, so two notes with one title keep
        // their order from run to run.
        concept_entries.sort_by(|a, b| (a.0.to_lowercase(), &a.1).cmp(&(b.0.to_lowercase(), &b.1)));

        if !concept_entries.is_empty() {
            out.push_str("\n## Notes\n\n");
            for (title, link, description) in &concept_entries {
                let title = escape_link_text(title);
                // A name with a space in it is only a link when escaped.
                let link = markdown_link_path(link);
                match description {
                    Some(d) => {
                        out.push_str(&format!("* [{}]({}) - {}\n", title, link, one_line(d)))
                    }
                    None => out.push_str(&format!("* [{}]({})\n", title, link)),
                }
            }
        }

        // Subdirectory entries.
        if !subdirs.is_empty() {
            // A link to a folder goes nowhere in Obsidian, so a subfolder
            // that has an index is linked by it.
            let mut sub_entries: Vec<(String, String)> = subdirs
                .iter()
                .filter_map(|s| {
                    let name = s.file_name().and_then(|n| n.to_str())?;
                    let target = if indexed.contains(s) {
                        format!("{name}/index.md")
                    } else {
                        format!("{name}/")
                    };
                    Some((name.to_string(), markdown_link_path(&target)))
                })
                .collect();
            sub_entries.sort_by_key(|e| e.0.to_lowercase());

            out.push_str("\n## Subdirectories\n\n");
            for (name, link) in &sub_entries {
                out.push_str(&format!("* [{}]({})\n", escape_link_text(name), link));
            }
        }

        out.push('\n');
        out.push_str(GENERATED_MARKER);
        out.push('\n');
        out
    }

    /// Append an entry to a directory's `log.md` (spec §7).
    ///
    /// - `directory`: vault-relative directory whose `log.md` to update. `None`
    ///   = the bundle root.
    /// - `kind`: the leading bold word (`Update`, `Creation`, `Deprecation`, …).
    ///   Defaults to `Update`.
    /// - `text`: the entry prose.
    /// - `date`: ISO `YYYY-MM-DD`. Defaults to today (local time).
    /// - `commit_message`: overrides the auto-derived `append_log_entry
    ///   <path>` subject (turbovault-qae.5.2 — same rationale as
    ///   [`Self::generate_index`]'s `commit_message`).
    ///
    /// Entries are filed newest-first: a new date becomes the first `##`
    /// section; an existing date gains another bullet.
    pub async fn append_log_entry(
        &self,
        directory: Option<&str>,
        kind: Option<&str>,
        text: &str,
        date: Option<&str>,
        commit_message: Option<&str>,
    ) -> Result<LogEntryResult> {
        let date = match date {
            Some(d) => {
                chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(|_| {
                    turbovault_core::Error::parse_error(format!(
                        "invalid date '{d}' — expected ISO YYYY-MM-DD"
                    ))
                })?;
                d.to_string()
            }
            None => chrono::Local::now().format("%Y-%m-%d").to_string(),
        };
        let kind = kind.unwrap_or("Update");

        let log_rel = log_rel_for(directory);
        let log_path = std::path::PathBuf::from(&log_rel);

        // The log is read, the entry filed into it and the result written
        // back. A missing log is created; one that can't be read is an error,
        // never a log to replace. Each write is held to the text it was
        // built from, so entries filed at the same moment all land.
        let auto_message = format!("append_log_entry {log_rel}");
        let (created_file, created_section) = read_modify_write(
            &self.manager,
            &log_path,
            &Precondition::Blind,
            commit_message.unwrap_or(&auto_message),
            |existing| {
                let (content, created_file, created_section) =
                    build_log_content(existing.unwrap_or_default(), &date, kind, text);
                Ok(Change::Write {
                    content,
                    report: (created_file, created_section),
                })
            },
        )
        .await?;

        Ok(LogEntryResult {
            path: log_rel,
            date,
            created_file,
            created_section,
        })
    }
}

/// Vault-relative path of `directory`'s `log.md` (spec §7 naming: the bundle
/// root's `log.md` when `directory` is `None`/empty/`"."`, else
/// `<directory>/log.md`). Exposed so the MCP tool layer can compute the same
/// name `append_log_entry`'s auto-derived commit-message fallback uses,
/// without duplicating the match (turbovault-qae.5.2).
pub fn log_rel_for(directory: Option<&str>) -> String {
    match directory {
        Some(d) if !d.is_empty() && d != "." => format!("{}/log.md", d.trim_end_matches('/')),
        _ => "log.md".to_string(),
    }
}

/// Title + description prefetched for a concept, used to render index entries.
struct ConceptMeta {
    title: Option<String>,
    description: Option<String>,
}

/// Escape a string for use as markdown link text, so a `]`/`[` in a title
/// can't break the generated `[title](link)` entry.
fn escape_link_text(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

/// Collapse a (possibly multi-line) description to a single line, so it can't
/// break the `* [title](link) - description` bullet.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Pure builder for `log.md` content: insert `entry` under a `## {date}`
/// section, newest-first. Returns `(content, created_file, created_section)`.
fn build_log_content(existing: &str, date: &str, kind: &str, text: &str) -> (String, bool, bool) {
    let entry = format!("* **{}**: {}", kind, text);

    if existing.trim().is_empty() {
        let content = format!("# Update Log\n\n## {}\n\n{}\n", date, entry);
        return (content, true, true);
    }

    let date_heading = format!("## {}", date);
    let mut out: Vec<String> = existing.lines().map(|s| s.to_string()).collect();
    let trailing_newline = existing.ends_with('\n');

    if let Some(idx) = out.iter().position(|l| l.trim() == date_heading) {
        // Existing date section: append the bullet at its end (before the next
        // heading), skipping trailing blank lines.
        let mut end = out.len();
        for (j, line) in out.iter().enumerate().skip(idx + 1) {
            if line.trim_start().starts_with("# ") || line.trim_start().starts_with("## ") {
                end = j;
                break;
            }
        }
        let mut insert_at = end;
        while insert_at > idx + 1 && out[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        out.insert(insert_at, entry);
        return (join_lines(&out, trailing_newline), false, false);
    }

    // No section for this date: insert it as the first `##` section, right after
    // the document title (and its blank line), so newest sits on top.
    let title_idx = out
        .iter()
        .position(|l| l.trim_start().starts_with("# ") && !l.trim_start().starts_with("## "));
    let insert_pos = match title_idx {
        Some(t) => {
            let mut p = t + 1;
            if out.get(p).map(|l| l.trim().is_empty()).unwrap_or(false) {
                p += 1;
            }
            p
        }
        None => 0,
    };
    for (k, line) in [date_heading, String::new(), entry, String::new()]
        .into_iter()
        .enumerate()
    {
        out.insert(insert_pos + k, line);
    }
    (join_lines(&out, trailing_newline), false, true)
}

fn join_lines(lines: &[String], trailing_newline: bool) -> String {
    let mut s = lines.join("\n");
    if trailing_newline {
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_manager(vault_dir: &Path) -> Arc<VaultManager> {
        use turbovault_core::{ServerConfig, VaultConfig};
        let mut config = ServerConfig::new();
        config
            .vaults
            .push(VaultConfig::builder("test", vault_dir).build().unwrap());
        Arc::new(VaultManager::new(config).unwrap())
    }

    #[tokio::test]
    async fn validate_flags_missing_type() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("tables")).unwrap();
        std::fs::write(
            temp.path().join("tables/orders.md"),
            "---\ntype: BigQuery Table\ntitle: Orders\ndescription: One row per order.\n---\n# Schema\n\n# Citations\n\n[1] [src](https://x.example)\n",
        )
        .unwrap();
        std::fs::write(
            temp.path().join("loose.md"),
            "---\ntitle: No type here\n---\n# Body\n",
        )
        .unwrap();
        std::fs::write(temp.path().join("index.md"), "# Index\n").unwrap();

        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = OkfTools::new(manager.clone());

        // A block that is there and can't be read is the one thing OKF 0.3
        // calls non-conformant. A note with no `type` is not a concept.
        std::fs::write(
            temp.path().join("broken.md"),
            "---\ntype: [unclosed\n---\n# Body\n",
        )
        .unwrap();
        manager.reconcile_now().await;

        let report = tools.validate(None).await.unwrap();
        assert_eq!(report.total, 4);
        assert_eq!(report.concepts, 1);
        assert_eq!(report.non_conformant, 1);
        assert_eq!(report.non_conformant_paths, vec!["broken.md".to_string()]);
        let loose = report
            .files
            .iter()
            .find(|file| file.path == "loose.md")
            .unwrap();
        assert!(loose.conformant);
        assert_eq!(
            loose.issues,
            ["not a concept: its frontmatter has no `type`"]
        );
        assert_eq!(report.reserved_files, 1); // index.md
        assert_eq!(
            report.type_distribution.get("BigQuery Table").copied(),
            Some(1)
        );

        let orders = report
            .files
            .iter()
            .find(|f| f.path == "tables/orders.md")
            .unwrap();
        assert!(orders.conformant);
        assert_eq!(orders.concept_id, "tables/orders");
        assert_eq!(orders.type_.as_deref(), Some("BigQuery Table"));
        assert_eq!(orders.citation_count, 1);
    }

    #[tokio::test]
    async fn validate_subtree_filter() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("tables")).unwrap();
        std::fs::write(
            temp.path().join("tables/orders.md"),
            "---\ntype: Table\n---\n# x\n",
        )
        .unwrap();
        std::fs::write(temp.path().join("root.md"), "---\ntype: Note\n---\n# y\n").unwrap();

        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = OkfTools::new(manager);

        let report = tools.validate(Some("tables")).await.unwrap();
        assert_eq!(report.total, 1);
        assert_eq!(report.files[0].path, "tables/orders.md");
    }

    #[tokio::test]
    async fn generate_index_dry_run_lists_entries() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("tables")).unwrap();
        std::fs::write(
            temp.path().join("tables/orders.md"),
            "---\ntype: Table\ntitle: Orders\ndescription: One per order.\n---\n# x\n",
        )
        .unwrap();
        std::fs::write(
            temp.path().join("tables/customers.md"),
            "---\ntype: Table\ntitle: Customers\n---\n# y\n",
        )
        .unwrap();

        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = OkfTools::new(manager);

        // Root index (non-recursive): one subdirectory entry, no concepts.
        let report = tools.generate_index(None, false, true, None).await.unwrap();
        assert!(report.dry_run);
        let root_index = report
            .indexes
            .iter()
            .find(|i| i.path == "index.md")
            .unwrap();
        assert_eq!(root_index.entries, 1); // the `tables/` subdirectory
        assert!(!root_index.written);

        // Nothing should have been written in dry-run.
        assert!(!temp.path().join("index.md").exists());
    }

    #[tokio::test]
    async fn generate_index_recursive_writes_files() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("tables")).unwrap();
        std::fs::write(
            temp.path().join("tables/orders.md"),
            "---\ntype: Table\ntitle: Orders\ndescription: One per order.\n---\n# x\n",
        )
        .unwrap();

        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = OkfTools::new(manager);

        let report = tools.generate_index(None, true, false, None).await.unwrap();
        assert!(!report.dry_run);

        // tables/index.md should now list Orders with its description.
        let tables_index = std::fs::read_to_string(temp.path().join("tables/index.md")).unwrap();
        assert!(tables_index.contains("# tables"));
        assert!(tables_index.contains("* [Orders](orders.md) - One per order."));

        // Re-running should be idempotent (no rewrite when content is unchanged).
        let rerun = tools.generate_index(None, true, false, None).await.unwrap();
        let tables = rerun
            .indexes
            .iter()
            .find(|i| i.path == "tables/index.md")
            .unwrap();
        assert!(!tables.written);
    }

    /// An `index.md` that can't be read is not taken for a missing one and
    /// overwritten.
    #[tokio::test]
    async fn generate_index_keeps_an_index_it_cannot_read() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("tables")).unwrap();
        std::fs::write(
            temp.path().join("tables/orders.md"),
            "---\ntype: Table\ntitle: Orders\n---\n# x\n",
        )
        .unwrap();
        let unreadable = b"# Hand written\n\xff\xfe\n";
        std::fs::write(temp.path().join("tables/index.md"), unreadable).unwrap();

        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let result = OkfTools::new(manager)
            .generate_index(None, true, false, None)
            .await;

        assert!(result.is_err());
        assert_eq!(
            std::fs::read(temp.path().join("tables/index.md")).unwrap(),
            unreadable
        );
    }

    #[test]
    fn index_entry_escapes_title_and_flattens_description() {
        assert_eq!(
            escape_link_text("Orders [archived]"),
            "Orders \\[archived\\]"
        );
        assert_eq!(
            one_line("line one\n  line two\t three"),
            "line one line two three"
        );
    }

    #[test]
    fn build_log_creates_file_when_empty() {
        let (content, created_file, created_section) =
            build_log_content("", "2026-06-13", "Creation", "Established the bundle.");
        assert!(created_file);
        assert!(created_section);
        assert!(content.starts_with("# Update Log\n"));
        assert!(content.contains("## 2026-06-13"));
        assert!(content.contains("* **Creation**: Established the bundle."));
    }

    #[test]
    fn build_log_appends_to_existing_date_section() {
        let existing = "# Update Log\n\n## 2026-06-13\n\n* **Update**: First.\n";
        let (content, created_file, created_section) =
            build_log_content(existing, "2026-06-13", "Update", "Second.");
        assert!(!created_file);
        assert!(!created_section);
        // Both bullets under the same date, in order.
        let first = content.find("First.").unwrap();
        let second = content.find("Second.").unwrap();
        assert!(first < second);
        assert_eq!(content.matches("## 2026-06-13").count(), 1);
    }

    #[test]
    fn build_log_inserts_new_date_newest_first() {
        let existing = "# Update Log\n\n## 2026-06-10\n\n* **Update**: Old.\n";
        let (content, _, created_section) =
            build_log_content(existing, "2026-06-13", "Update", "New.");
        assert!(created_section);
        // The new date section comes before the old one (newest-first).
        let new_pos = content.find("## 2026-06-13").unwrap();
        let old_pos = content.find("## 2026-06-10").unwrap();
        assert!(new_pos < old_pos);
    }

    #[tokio::test]
    async fn append_log_entry_writes_file() {
        let temp = tempfile::TempDir::new().unwrap();
        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = OkfTools::new(manager);

        let result = tools
            .append_log_entry(
                None,
                Some("Creation"),
                "Bootstrapped.",
                Some("2026-06-13"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(result.path, "log.md");
        assert!(result.created_file);

        let written = std::fs::read_to_string(temp.path().join("log.md")).unwrap();
        assert!(written.contains("## 2026-06-13"));
        assert!(written.contains("* **Creation**: Bootstrapped."));

        // A second entry on the same day appends under the same section.
        tools
            .append_log_entry(None, None, "Refined.", Some("2026-06-13"), None)
            .await
            .unwrap();
        let written = std::fs::read_to_string(temp.path().join("log.md")).unwrap();
        assert_eq!(written.matches("## 2026-06-13").count(), 1);
        assert!(written.contains("* **Update**: Refined."));
    }

    /// Entries filed at the same moment each read the log, added their line
    /// and wrote the whole log back without looking, so one of six survived.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn log_entries_filed_in_parallel_all_land() {
        const CALLS: usize = 12;
        let temp = tempfile::TempDir::new().unwrap();
        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = Arc::new(OkfTools::new(manager));
        tools
            .append_log_entry(None, None, "seed", Some("2026-11-28"), None)
            .await
            .unwrap();

        let handles: Vec<_> = (0..CALLS)
            .map(|i| {
                let tools = Arc::clone(&tools);
                tokio::spawn(async move {
                    tools
                        .append_log_entry(
                            None,
                            None,
                            &format!("decision {i}."),
                            Some("2026-11-29"),
                            None,
                        )
                        .await
                })
            })
            .collect();
        for handle in handles {
            handle.await.unwrap().expect("every entry lands");
        }

        let log = std::fs::read_to_string(temp.path().join("log.md")).unwrap();
        assert!(log.contains("* **Update**: seed"), "{log}");
        assert_eq!(log.matches("## 2026-11-29").count(), 1, "{log}");
        for i in 0..CALLS {
            assert_eq!(log.matches(&format!("decision {i}.")).count(), 1, "{log}");
        }
    }

    /// Two first entries filed at once: the log does not exist for either
    /// read. The second write is held to the log still being absent, so it
    /// builds on the first instead of replacing it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn first_log_entries_filed_in_parallel_all_land() {
        const CALLS: usize = 6;
        let temp = tempfile::TempDir::new().unwrap();
        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = Arc::new(OkfTools::new(manager));

        let handles: Vec<_> = (0..CALLS)
            .map(|i| {
                let tools = Arc::clone(&tools);
                tokio::spawn(async move {
                    tools
                        .append_log_entry(
                            None,
                            None,
                            &format!("decision {i}."),
                            Some("2026-11-29"),
                            None,
                        )
                        .await
                })
            })
            .collect();
        for handle in handles {
            handle.await.unwrap().expect("every entry lands");
        }

        let log = std::fs::read_to_string(temp.path().join("log.md")).unwrap();
        assert_eq!(log.matches("# Update Log").count(), 1, "{log}");
        for i in 0..CALLS {
            assert_eq!(log.matches(&format!("decision {i}.")).count(), 1, "{log}");
        }
    }

    #[tokio::test]
    async fn bundle_info_detects_okf_bundle_end_to_end() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("tables")).unwrap();
        std::fs::write(
            temp.path().join("tables/orders.md"),
            "---\ntype: BigQuery Table\n---\n# x\n",
        )
        .unwrap();
        std::fs::write(
            temp.path().join("tables/customers.md"),
            "---\ntype: BigQuery Table\n---\n# y\n",
        )
        .unwrap();
        std::fs::write(temp.path().join("index.md"), "# Index\n").unwrap();

        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = OkfTools::new(manager);

        let info = tools.bundle_info().await;
        assert!(info.is_okf_bundle);
        assert_eq!(info.concept_docs, 2);
        assert!(info.has_root_index);
        assert_eq!(info.top_types, vec![("BigQuery Table".to_string(), 2)]);
    }

    #[tokio::test]
    async fn append_log_entry_rejects_bad_date() {
        let temp = tempfile::TempDir::new().unwrap();
        let manager = make_manager(temp.path());
        manager.initialize().await.unwrap();
        let tools = OkfTools::new(manager);

        let err = tools
            .append_log_entry(None, None, "x", Some("June 13"), None)
            .await;
        assert!(err.is_err());
    }
}
