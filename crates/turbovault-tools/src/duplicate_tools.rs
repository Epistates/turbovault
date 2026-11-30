//! Duplicate and near-duplicate note detection
//!
//! Two notes are duplicates when the TF-IDF cosine similarity of their text
//! is at or above a threshold. The similarity engine finds every such pair
//! from its own vectors: each note is compared with the notes that share one
//! of its rarest terms, which no pair at or above the threshold can fail to
//! (see `SimilarityEngine::similar_pairs`), and each of those pairs is
//! scored exactly. So the score a pair is reported with is the score that
//! decided it, a pair that shares no word is never reported, and a note with
//! no words at all (properties only, say) is in no pair.
//!
//! Also provides pairwise note comparison with diff summaries.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use turbovault_core::prelude::*;
use turbovault_vault::VaultManager;

use crate::diff_tools::{DiffSummary, DiffTools};
use crate::similarity_engine::{NoteSummary, SimilarityEngine};

/// Duplicate detection tools
#[derive(Clone)]
pub struct DuplicateTools {
    /// The vault searched for duplicates.
    pub manager: Arc<VaultManager>,
}

/// A group of near-duplicate notes
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DuplicateGroup {
    /// How alike the pair is, 0.0 to 1.0, to four decimal places.
    pub similarity: f64,
    /// The notes that are alike.
    pub notes: Vec<DuplicateNote>,
}

/// A note within a duplicate group
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DuplicateNote {
    /// Vault-relative path.
    pub path: String,
    /// The note's title.
    pub title: String,
    /// Words of plain text.
    pub word_count: usize,
    /// When it was last modified, RFC 3339 in UTC, or `unknown`.
    pub modified_at: String,
}

/// Detailed comparison of two notes
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CompareResult {
    /// One note, vault-relative.
    pub left_path: String,
    /// The other note, vault-relative.
    pub right_path: String,
    /// How alike they are, 0.0 to 1.0, to four decimal places.
    pub similarity_score: f64,
    /// Terms the two notes share.
    pub shared_terms: Vec<String>,
    /// Line-level diff counts.
    pub diff_summary: DiffSummary,
    /// What to do about the pair, in words.
    pub recommendation: String,
}

impl DuplicateTools {
    /// Duplicate tools over `manager`'s vault.
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Find near-duplicate notes across the vault
    pub async fn find_duplicates(
        &self,
        threshold: f64,
        limit: usize,
    ) -> Result<Vec<DuplicateGroup>> {
        let engine = SimilarityEngine::new(self.manager.clone()).await?;
        Ok(self.find_duplicates_with(&engine, threshold, limit))
    }

    /// [`Self::find_duplicates`] with an engine already built for this vault.
    ///
    /// Pairs come most alike first, then by path, and at most `limit` of
    /// them. A pair is left out when both its notes are already in pairs
    /// listed above it, so three copies of one note are two pairs, not
    /// three. `threshold` is held to 0.0 through 1.0, and at most
    /// [`crate::similarity_engine::MAX_SIMILAR_PAIRS`] of the closest pairs
    /// are considered.
    pub fn find_duplicates_with(
        &self,
        engine: &SimilarityEngine,
        threshold: f64,
        limit: usize,
    ) -> Vec<DuplicateGroup> {
        // A cosine is between 0 and 1; anything else is held to that.
        let threshold = if threshold.is_nan() {
            1.0
        } else {
            threshold.clamp(0.0, 1.0)
        };
        let mut groups: Vec<DuplicateGroup> = Vec::new();
        let mut grouped: HashSet<PathBuf> = HashSet::new();
        for (left, right, similarity) in engine.similar_pairs(threshold) {
            if groups.len() >= limit {
                break;
            }
            if grouped.contains(&left.path) && grouped.contains(&right.path) {
                continue;
            }
            grouped.insert(left.path.clone());
            grouped.insert(right.path.clone());
            groups.push(DuplicateGroup {
                similarity,
                notes: vec![make_duplicate_note(&left), make_duplicate_note(&right)],
            });
        }
        groups
    }

    /// Compare two specific notes in detail
    pub async fn compare_notes(&self, left: &str, right: &str) -> Result<CompareResult> {
        let engine = SimilarityEngine::new(self.manager.clone()).await?;
        self.compare_notes_with(&engine, left, right).await
    }

    /// [`Self::compare_notes`] with an engine already built for this vault.
    ///
    /// Both paths are resolved the way reading a note resolves them, so
    /// `./a.md`, or `A.md` where the filesystem ignores case, is the note
    /// `a.md`, and the result names the notes by their vault-relative paths.
    /// A path with no file behind it is [`Error::FileNotFound`].
    pub async fn compare_notes_with(
        &self,
        engine: &SimilarityEngine,
        left: &str,
        right: &str,
    ) -> Result<CompareResult> {
        let resolve = |path: &str| -> Result<String> {
            let full_path = self.manager.resolve_path(Path::new(path))?;
            Ok(self.manager.relative_path(&full_path))
        };
        let (left, right) = (resolve(left)?, resolve(right)?);

        // Get diff summary. This reads both notes, so a missing one is
        // reported before anything is said about how alike they are.
        let diff_tools = DiffTools::new(self.manager.clone());
        let diff_result = diff_tools.diff_notes(&left, &right).await?;

        // Get similarity score and shared terms. Notes that share no word,
        // or one of which has none, score 0.
        let (similarity_score, shared_terms) = engine
            .pair_details(&left, &right)
            .map(|(score, terms)| ((score * 10000.0).round() / 10000.0, terms))
            .unwrap_or((0.0, vec![]));
        // A note is exactly like itself, even one with no words to compare.
        let same_note = left == right;
        let similarity_score = if same_note { 1.0 } else { similarity_score };

        let recommendation = if same_note {
            "Both paths name the same note".to_string()
        } else if similarity_score >= 0.9 {
            "Likely duplicate — consider merging these notes".to_string()
        } else if similarity_score >= 0.7 {
            "Highly similar — consider linking or consolidating overlapping content".to_string()
        } else if similarity_score >= 0.4 {
            "Related content — consider adding links between these notes".to_string()
        } else {
            "Different content — no action needed".to_string()
        };

        Ok(CompareResult {
            left_path: left,
            right_path: right,
            similarity_score,
            shared_terms,
            diff_summary: diff_result.summary,
            recommendation,
        })
    }
}

fn make_duplicate_note(note: &NoteSummary) -> DuplicateNote {
    let modified_at = chrono::DateTime::from_timestamp(note.modified_at as i64, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| "unknown".to_string());

    DuplicateNote {
        path: note.path.to_string_lossy().to_string(),
        title: note.title.clone(),
        word_count: note.word_count,
        modified_at,
    }
}
