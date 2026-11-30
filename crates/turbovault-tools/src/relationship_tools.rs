//! Relationship analysis tools for link strength, suggestions, and centrality
//!
//! Each analysis walks the link graph on the blocking pool, so a large vault
//! never ties up an async worker, and counts a note's neighbours without
//! cloning its links.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use turbovault_core::prelude::*;
use turbovault_graph::{LinkGraph, NoteCentrality};
use turbovault_vault::VaultManager;

/// Suggested link with reasoning
#[derive(Debug, Clone)]
pub struct LinkSuggestion {
    /// The note to link to, vault-relative.
    pub target: String,
    /// How strongly it's suggested, 0.0 to 1.0.
    pub strength: f64,
    /// Why it's suggested.
    pub reasons: Vec<String>,
}

/// Relationship analysis tools
pub struct RelationshipTools {
    /// The vault whose link graph is analyzed.
    pub manager: Arc<VaultManager>,
}

impl RelationshipTools {
    /// Create new relationship tools
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Run `analysis` over the link graph (after the freshness gate) on the
    /// blocking pool.
    async fn with_graph<T, F>(&self, analysis: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&LinkGraph, &VaultManager) -> T + Send + 'static,
    {
        let graph = self.manager.link_graph_flushed().await;
        let manager = Arc::clone(&self.manager);
        tokio::task::spawn_blocking(move || analysis(&graph.blocking_read(), &manager))
            .await
            .map_err(|e| Error::other(format!("graph analysis task failed: {e}")))
    }

    /// Calculate link strength between two files (0.0-1.0)
    pub async fn get_link_strength(&self, source: &str, target: &str) -> Result<Value> {
        let source_path = self.manager.resolve_path(std::path::Path::new(source))?;
        let target_path = self.manager.resolve_path(std::path::Path::new(target))?;

        let (direct_links, backlinks, shared_references) = self
            .with_graph(move |read, _| {
                // A direct link from source to target, and one back
                let direct_links = usize::from(
                    read.forward_link_targets(&source_path)
                        .contains(&&target_path),
                );
                let backlinks = usize::from(
                    read.forward_link_targets(&target_path)
                        .contains(&&source_path),
                );

                // Shared references: the other notes that link to both
                let to_target: HashSet<&PathBuf> =
                    read.backlink_sources(&target_path).into_iter().collect();
                let shared_references = read
                    .backlink_sources(&source_path)
                    .into_iter()
                    .filter(|file| **file != source_path && **file != target_path)
                    .filter(|file| to_target.contains(file))
                    .count();
                (direct_links, backlinks, shared_references)
            })
            .await?;

        // Calculate strength: direct*1.0 + backlinks*0.7 + shared*0.3
        let raw_strength = (direct_links as f64 * 1.0)
            + (backlinks as f64 * 0.7)
            + (shared_references as f64 * 0.3);

        // Normalize to 0.0-1.0
        let strength = (raw_strength / 2.0).min(1.0);

        Ok(json!({
            "source": source,
            "target": target,
            "strength": strength,
            "components": {
                "direct_links": direct_links,
                "backlinks": backlinks,
                "shared_references": shared_references
            },
            "interpretation": interpret_strength(strength)
        }))
    }

    /// Suggest files to link from a given file
    pub async fn suggest_links(&self, file: &str, limit: usize) -> Result<Value> {
        let file_path = self.manager.resolve_path(std::path::Path::new(file))?;

        let mut suggestions = self
            .with_graph(move |read, manager| link_suggestions(read, manager, &file_path))
            .await?;

        // Sort by strength descending (total_cmp is panic-free for f64)
        suggestions.sort_by(|a, b| {
            b.strength
                .total_cmp(&a.strength)
                .then_with(|| a.target.cmp(&b.target))
        });

        // Take top N
        let results: Vec<_> = suggestions
            .into_iter()
            .take(limit)
            .map(|s| {
                json!({
                    "target": s.target,
                    "strength": s.strength,
                    "reasons": s.reasons
                })
            })
            .collect();

        Ok(json!({
            "file": file,
            "suggestions": results
        }))
    }

    /// Rank every note by how central it is to the link graph.
    ///
    /// Each ranking carries the note's `betweenness`, `closeness` and
    /// `eigenvector` centrality as [`LinkGraph::centrality`] measures them
    /// (links count in both directions, each from 0 to 1), a `score` that
    /// combines the three, and an `interpretation` of where the note stands.
    /// In a vault too large to measure exactly, betweenness and closeness
    /// are estimates and the result says so with `sampled_notes`, the number
    /// of notes they were worked out from.
    pub async fn get_centrality_ranking(&self) -> Result<Value> {
        let (mut rankings, sampled_notes) = self.with_graph(centrality_scores).await?;

        // Sort by combined score descending (total_cmp is panic-free for f64)
        // Ties broken by path, so the ranking and its pages are the same on
        // every call.
        rankings.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.file.cmp(&b.file))
        });

        let ranked: Vec<_> = rankings
            .into_iter()
            .enumerate()
            .map(|(idx, note)| {
                json!({
                    "rank": idx + 1,
                    "file": note.file,
                    "score": note.score,
                    "betweenness": note.betweenness,
                    "closeness": note.closeness,
                    "eigenvector": note.eigenvector,
                    "interpretation": note.interpretation
                })
            })
            .collect();

        let mut result = json!({
            "total_files": ranked.len(),
            "rankings": ranked
        });
        if let Some(sampled_notes) = sampled_notes {
            result["sampled_notes"] = json!(sampled_notes);
        }
        Ok(result)
    }
}

/// Every note `file_path` might link to, in graph order: those that notes
/// linking to it also link to (shared backlinks), apart from itself and the
/// notes it links to already.
fn link_suggestions(
    read: &LinkGraph,
    manager: &VaultManager,
    file_path: &PathBuf,
) -> Vec<LinkSuggestion> {
    // Get existing forward links to exclude
    let existing_links: HashSet<&PathBuf> =
        read.forward_link_targets(file_path).into_iter().collect();

    // Co-reference strength: how many of the notes linking here also link
    // to each candidate
    let mut shared: HashMap<&PathBuf, usize> = HashMap::new();
    for source in read.backlink_sources(file_path) {
        for candidate in read.forward_link_targets(source) {
            *shared.entry(candidate).or_insert(0) += 1;
        }
    }

    // Score each candidate
    let mut suggestions: Vec<LinkSuggestion> = Vec::new();
    for (candidate, _, _) in read.degrees() {
        // Skip self and existing links
        if candidate == file_path || existing_links.contains(candidate) {
            continue;
        }

        let shared_count = shared.get(candidate).copied().unwrap_or(0);
        let strength = ((shared_count as f64) * 0.3).min(1.0);

        if strength > 0.0 || shared_count > 0 {
            let mut reasons = Vec::new();
            if shared_count > 0 {
                reasons.push(format!("{} shared backlinks", shared_count));
            }
            if strength > 0.7 {
                reasons.push("Frequently co-referenced".to_string());
            }
            if reasons.is_empty() {
                reasons.push("Related file".to_string());
            }

            suggestions.push(LinkSuggestion {
                target: manager.relative_path(candidate),
                strength,
                reasons,
            });
        }
    }
    suggestions
}

/// One note's place in the centrality ranking.
struct RankedNote {
    /// The note, vault-relative.
    file: String,
    score: f64,
    betweenness: f64,
    closeness: f64,
    eigenvector: f64,
    interpretation: &'static str,
}

/// A note stands out on a measure when it has more than this share of the
/// highest value any note in the vault has.
const STANDS_OUT: f64 = 0.7;

/// Each note's centrality, combined score and interpretation, in graph
/// order, and how many notes betweenness and closeness were sampled from
/// when they are estimates.
///
/// The three measures have different scales: in a large vault even the note
/// most often between others is between a small share of all pairs. So the
/// score and the interpretation take each measure as a share of the highest
/// value in the vault. The score weighs the three equally, and a note is
/// read by the first measure it stands out on: a "Central hub" is among the
/// notes most often between others, an "Authority file" is linked with the
/// vault's best linked notes, and a "Highly connected" note is few links
/// from everything without being either.
fn centrality_scores(read: &LinkGraph, manager: &VaultManager) -> (Vec<RankedNote>, Option<usize>) {
    let centrality = read.centrality();
    let highest = |measure: fn(&NoteCentrality) -> f64| {
        centrality.notes.iter().map(measure).fold(0.0, f64::max)
    };
    let highest_betweenness = highest(|note| note.betweenness);
    let highest_closeness = highest(|note| note.closeness);
    let highest_eigenvector = highest(|note| note.eigenvector);
    let share = |value: f64, highest: f64| if highest > 0.0 { value / highest } else { 0.0 };

    let rankings = centrality
        .notes
        .iter()
        .map(|note| {
            let betweenness = share(note.betweenness, highest_betweenness);
            let closeness = share(note.closeness, highest_closeness);
            let eigenvector = share(note.eigenvector, highest_eigenvector);
            let interpretation = if betweenness > STANDS_OUT {
                "Central hub"
            } else if eigenvector > STANDS_OUT {
                "Authority file"
            } else if closeness > STANDS_OUT {
                "Highly connected"
            } else {
                "Peripheral"
            };
            RankedNote {
                file: manager.relative_path(&note.path),
                score: betweenness * 0.33 + closeness * 0.33 + eigenvector * 0.34,
                betweenness: note.betweenness,
                closeness: note.closeness,
                eigenvector: note.eigenvector,
                interpretation,
            }
        })
        .collect();
    (rankings, centrality.sampled_sources)
}

/// Interpret link strength as human-readable text
fn interpret_strength(strength: f64) -> String {
    match strength {
        s if s > 0.8 => "Very strong - extensively cross-referenced".to_string(),
        s if s > 0.6 => "Strong - frequently connected".to_string(),
        s if s > 0.4 => "Moderate - some connection".to_string(),
        s if s > 0.2 => "Weak - minimal connection".to_string(),
        _ => "No connection".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_interpret_strength() {
        assert!(interpret_strength(0.9).contains("Very strong"));
        assert!(interpret_strength(0.7).contains("Strong"));
        assert!(interpret_strength(0.5).contains("Moderate"));
        assert!(interpret_strength(0.3).contains("Weak"));
        assert!(interpret_strength(0.0).contains("No"));
    }

    /// A small vault where notes link each other with repeats, self links,
    /// mutual links and missing targets.
    async fn linked_vault() -> (tempfile::TempDir, Arc<VaultManager>) {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        for i in 0..40 {
            let links: Vec<String> = (0..next(7))
                .map(|_| match next(10) {
                    0 => "[[missing]]".to_string(),
                    _ => format!("[[n{}]]", next(40)),
                })
                .collect();
            std::fs::write(
                tmp.path().join(format!("n{i}.md")),
                format!("# n{i}\n\n{}\n", links.join(" ")),
            )
            .unwrap();
        }
        let mut config = turbovault_core::ServerConfig::new();
        config.vaults.push(
            turbovault_core::VaultConfig::builder("v", tmp.path())
                .build()
                .unwrap(),
        );
        let manager = Arc::new(VaultManager::new(config).unwrap());
        manager.initialize().await.unwrap();
        (tmp, manager)
    }

    /// The counts by distinct neighbour are the ones the old scans made
    /// over every note's cloned links.
    #[tokio::test]
    async fn matches_scanning_every_note() {
        let (_tmp, manager) = linked_vault().await;
        let tools = RelationshipTools::new(Arc::clone(&manager));
        let graph = manager.link_graph_flushed().await;
        let read = graph.read().await;
        let all = read.all_files();

        // The ranking reports the graph's own measures for every note.
        let measured = read.centrality();
        assert_eq!(measured.sampled_sources, None);
        let centrality = tools.get_centrality_ranking().await.unwrap();
        assert!(centrality.get("sampled_notes").is_none());
        let rankings = centrality["rankings"].as_array().unwrap();
        assert_eq!(rankings.len(), all.len());
        for entry in rankings {
            let path = manager.vault_path().join(entry["file"].as_str().unwrap());
            let note = measured
                .notes
                .iter()
                .find(|note| note.path == path)
                .expect("a ranked note is a note of the graph");
            assert_eq!(entry["betweenness"].as_f64().unwrap(), note.betweenness);
            assert_eq!(entry["closeness"].as_f64().unwrap(), note.closeness);
            assert_eq!(entry["eigenvector"].as_f64().unwrap(), note.eigenvector);
        }
        assert!(
            rankings
                .iter()
                .any(|entry| entry["betweenness"].as_f64().unwrap() > 0.0)
        );

        for i in [0, 3, 11, 25] {
            let file = manager.vault_path().join(format!("n{i}.md"));
            let existing: HashSet<PathBuf> = read
                .forward_links(&file)
                .unwrap()
                .into_iter()
                .map(|(p, _)| p)
                .collect();
            let sources: HashSet<PathBuf> = read
                .backlinks(&file)
                .unwrap()
                .into_iter()
                .map(|(p, _)| p)
                .collect();
            let mut expected: Vec<(String, usize)> = all
                .iter()
                .filter(|c| **c != file && !existing.contains(*c))
                .filter_map(|c| {
                    let theirs: HashSet<PathBuf> = read
                        .backlinks(c)
                        .unwrap()
                        .into_iter()
                        .map(|(p, _)| p)
                        .collect();
                    let shared = sources.intersection(&theirs).count();
                    (shared > 0).then(|| (manager.relative_path(c), shared))
                })
                .collect();
            expected.sort();
            let mut found: Vec<(String, usize)> = link_suggestions(&read, &manager, &file)
                .into_iter()
                .map(|s| {
                    let count = s.reasons[0].split(' ').next().unwrap().parse().unwrap();
                    (s.target, count)
                })
                .collect();
            found.sort();
            assert_eq!(found, expected, "suggestions for n{i}");

            for j in [1, 7, 30] {
                let other = manager.vault_path().join(format!("n{j}.md"));
                let shared = all
                    .iter()
                    .filter(|f| **f != file && **f != other)
                    .filter(|f| {
                        let links = read.forward_links(f).unwrap();
                        links.iter().any(|(t, _)| *t == file)
                            && links.iter().any(|(t, _)| *t == other)
                    })
                    .count();
                let strength = tools
                    .get_link_strength(&format!("n{i}.md"), &format!("n{j}.md"))
                    .await
                    .unwrap();
                assert_eq!(
                    strength["components"]["shared_references"]
                        .as_u64()
                        .unwrap() as usize,
                    shared,
                    "n{i} and n{j}"
                );
            }
        }
    }
}
