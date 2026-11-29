//! `find_duplicates` and `compare_notes`: which pairs of notes count as
//! alike, and by what score.
//!
//! A pair's score is the TF-IDF cosine similarity of the two notes, the same
//! number a similarity ranking from either note gives the other. Duplicates
//! are the pairs at or above a threshold on that score, all of them, and
//! nothing that the score itself would not call alike.

use std::collections::HashSet;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, Error, VaultConfig};
use turbovault_tools::{DuplicateTools, SimilarityEngine};
use turbovault_vault::VaultManager;

const NOTES: &[(&str, &str)] = &[
    (
        "rust.md",
        "# Rust ownership\n\nOwnership and borrowing rules keep memory safe without a garbage collector. The borrow checker enforces them.\n",
    ),
    (
        "rust-copy.md",
        "# Rust ownership\n\nOwnership and borrowing rules keep memory safe without a garbage collector. The borrow checker enforces these.\n",
    ),
    (
        "garden.md",
        "# Garden\n\nTomatoes need full sun, regular watering and a stake once the vines get heavy.\n",
    ),
    (
        "bread.md",
        "# Bread\n\nA sourdough starter needs feeding daily, and the dough wants a long cold proof overnight.\n",
    ),
];

async fn vault() -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().unwrap();
    for (path, content) in NOTES {
        tokio::fs::write(temp.path().join(path), content)
            .await
            .unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("dups", temp.path()).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (temp, Arc::new(manager))
}

#[tokio::test]
async fn a_pair_scores_the_same_as_the_ranking_says() {
    let (_temp, manager) = vault().await;
    let engine = SimilarityEngine::new(manager).await.unwrap();

    for (a, _) in NOTES {
        let ranked = engine.find_similar_notes(a, NOTES.len());
        for (b, _) in NOTES {
            if a == b {
                continue;
            }
            let from_ranking = ranked.iter().find(|r| r.path == *b).map(|r| r.score);
            let direct = engine
                .pair_similarity(a, b)
                .map(|score| (score * 10000.0).round() / 10000.0);
            assert_eq!(direct, from_ranking, "{a} against {b}");
        }
    }
}

/// The threshold is lower than the tool's default because four notes make a
/// harsh corpus for TF-IDF: the one word the copies differ by is rare, so it
/// weighs as much as several they share, and the pair scores about 0.78.
#[tokio::test]
async fn the_obvious_duplicate_is_found_and_nothing_else() {
    let (_temp, manager) = vault().await;
    let groups = DuplicateTools::new(manager)
        .find_duplicates(0.7, 10)
        .await
        .unwrap();
    assert_eq!(groups.len(), 1, "{groups:?}");
    let mut paths: Vec<String> = groups[0]
        .notes
        .iter()
        .map(|note| note.path.clone())
        .collect();
    paths.sort();
    assert_eq!(paths, vec!["rust-copy.md", "rust.md"]);
}

async fn vault_of(notes: &[(String, String)]) -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().unwrap();
    for (path, content) in notes {
        let full = temp.path().join(path);
        tokio::fs::create_dir_all(full.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(full, content).await.unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("dups", temp.path()).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (temp, Arc::new(manager))
}

fn note(path: &str, content: &str) -> (String, String) {
    (path.to_string(), content.to_string())
}

const RUST: &str = "# Rust ownership\n\nOwnership and borrowing rules keep memory safe without a \
                    garbage collector. The borrow checker enforces them at compile time, so data \
                    races are impossible in safe code.\n";
const GARDEN: &str = "# Garden\n\nTomatoes need full sun, regular watering and a stake.\n";
const BREAD: &str = "# Bread\n\nA sourdough starter needs feeding daily and a long cold proof.\n";

/// A note with no body (properties only, or empty) has no words to compare.
/// Such notes used to be exact duplicates of one another at 1.0, and filled
/// the limit before any real duplicate was reached.
#[tokio::test]
async fn notes_without_a_body_are_not_duplicates_and_hide_nothing() {
    let mut notes: Vec<(String, String)> = (0..25)
        .map(|i| {
            note(
                &format!("people/person-{i:02}.md"),
                &format!(
                    "---\ntype: person\nname: Person {i}\nemail: p{i}@example.com\ncompany: Company {i}\n---\n"
                ),
            )
        })
        .collect();
    notes.push(note("empty-one.md", ""));
    notes.push(note("empty-two.md", "\n"));
    notes.push(note("rust.md", RUST));
    notes.push(note("rust-copy.md", RUST));
    notes.push(note("garden.md", GARDEN));
    notes.push(note("bread.md", BREAD));
    let (_temp, manager) = vault_of(&notes).await;

    // The tool's defaults: threshold 0.8, limit 20.
    let groups = DuplicateTools::new(manager)
        .find_duplicates(0.8, 20)
        .await
        .unwrap();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].similarity, 1.0);
    let paths: Vec<&str> = groups[0].notes.iter().map(|n| n.path.as_str()).collect();
    assert_eq!(paths, ["rust-copy.md", "rust.md"]);
}

/// Two notes with no word in common used to be scored by how close their
/// 64-bit fingerprints happened to fall, which passed a threshold of 0.5 for
/// about one pair in ten.
#[tokio::test]
async fn notes_that_share_no_word_are_not_duplicates() {
    const SYLLABLES: [&str; 12] = [
        "ba", "ce", "di", "fo", "gu", "ha", "je", "ki", "lo", "mu", "na", "pe",
    ];
    // Twenty notes, twelve words each, no word in more than one note.
    let notes: Vec<(String, String)> = (0..20)
        .map(|i| {
            let words: Vec<String> = (0..12)
                .map(|j| {
                    format!(
                        "{}{}{}{}",
                        SYLLABLES[i % 12],
                        SYLLABLES[i / 12],
                        SYLLABLES[j],
                        SYLLABLES[(i + j) % 12]
                    )
                })
                .collect();
            note(
                &format!("unrelated-{i:02}.md"),
                &format!("{}\n", words.join(" ")),
            )
        })
        .collect();
    let (_temp, manager) = vault_of(&notes).await;
    let engine = SimilarityEngine::new(Arc::clone(&manager)).await.unwrap();
    let tools = DuplicateTools::new(manager);

    for threshold in [0.8, 0.5, 0.0] {
        let groups = tools.find_duplicates_with(&engine, threshold, 500);
        assert!(groups.is_empty(), "threshold {threshold}: {groups:?}");
    }
}

/// Deterministic pseudo-random words, so the vault is the same on every run.
struct Words(u64);

impl Words {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    /// One of 3,375 made-up words (or of another 3,375 when `other`).
    fn word(&mut self, other: bool) -> String {
        const A: [&str; 15] = [
            "ba", "ce", "di", "fo", "gu", "ha", "je", "ki", "lo", "mu", "na", "pe", "ri", "so",
            "tu",
        ];
        let tail = if other { "x" } else { "n" };
        format!(
            "{}{}{}{tail}",
            A[self.next(15)],
            A[self.next(15)],
            A[self.next(15)]
        )
    }

    fn words(&mut self, count: usize) -> Vec<String> {
        (0..count).map(|_| self.word(false)).collect()
    }
}

/// Candidates used to be cut by fingerprint distance before anything was
/// scored, which is no bound on the score: of 32 pairs the tool itself
/// scored above 0.8, it listed 16. Every pair at or above the threshold is
/// listed now, whatever kind of edit made the copy.
#[tokio::test]
async fn every_pair_at_or_above_the_threshold_is_listed() {
    let mut rng = Words(0x9e37_79b9_7f4a_7c15);
    let mut notes: Vec<(String, String)> = (0..60)
        .map(|i| {
            note(
                &format!("filler-{i:02}.md"),
                &format!("# Filler {i}\n\n{}\n", rng.words(120).join(" ")),
            )
        })
        .collect();

    let kinds = [
        "every 15th word replaced",
        "every 20th word replaced",
        "20 bullets reordered",
        "40-word note, 3 words changed",
    ];
    let mut pairs = Vec::new();
    for k in 0..32 {
        let kind = k % kinds.len();
        let (base, variant) = match kind {
            0 | 1 => {
                let step = if kind == 0 { 15 } else { 20 };
                let words = rng.words(120);
                let mut edited = words.clone();
                for j in (5..edited.len()).step_by(step) {
                    edited[j] = rng.word(true);
                }
                (words.join(" "), edited.join(" "))
            }
            2 => {
                let bullets: Vec<String> = (0..20)
                    .map(|_| format!("- {}", rng.words(6).join(" ")))
                    .collect();
                let mut shuffled = bullets.clone();
                for j in (1..shuffled.len()).rev() {
                    shuffled.swap(j, rng.next(j + 1));
                }
                (bullets.join("\n"), shuffled.join("\n"))
            }
            _ => {
                let words = rng.words(40);
                let mut edited = words.clone();
                for _ in 0..3 {
                    let at = rng.next(edited.len());
                    edited[at] = rng.word(true);
                }
                (words.join(" "), edited.join(" "))
            }
        };
        let (a, b) = (format!("base-{k:02}.md"), format!("variant-{k:02}.md"));
        notes.push(note(&a, &format!("# Topic {k}\n\n{base}\n")));
        notes.push(note(&b, &format!("# Topic {k}\n\n{variant}\n")));
        pairs.push((a, b, kinds[kind]));
    }
    let (_temp, manager) = vault_of(&notes).await;
    let engine = SimilarityEngine::new(Arc::clone(&manager)).await.unwrap();
    let tools = DuplicateTools::new(manager);

    for threshold in [0.8, 0.6] {
        let groups = tools.find_duplicates_with(&engine, threshold, 500);
        let listed: HashSet<(String, String)> = groups
            .iter()
            .map(|g| (g.notes[0].path.clone(), g.notes[1].path.clone()))
            .collect();

        let mut above = 0;
        for (a, b, kind) in &pairs {
            // The score `find_duplicates` reports for a pair, and
            // `compare_notes` reports as `similarity_score`.
            let score = engine.pair_similarity(a, b).unwrap_or(0.0);
            if score >= threshold {
                above += 1;
                assert!(
                    listed.contains(&(a.clone(), b.clone())),
                    "threshold {threshold}: {a} / {b} [{kind}] scores {score:.4} and is not listed"
                );
            }
        }
        assert!(
            above >= 16,
            "the fixture should hold many pairs above {threshold}"
        );
        // And nothing is listed that the score puts below the threshold.
        for group in &groups {
            let (a, b) = (&group.notes[0].path, &group.notes[1].path);
            let score = engine.pair_similarity(a, b).unwrap_or(0.0);
            assert!(score >= threshold, "{a} / {b} scores {score:.4}");
            assert_eq!(group.similarity, (score * 10000.0).round() / 10000.0);
        }
        // Most alike first.
        assert!(
            groups
                .windows(2)
                .all(|pair| pair[0].similarity >= pair[1].similarity)
        );
    }
}

/// Three copies of a note are two pairs, and the limit is a limit.
#[tokio::test]
async fn copies_are_listed_once_each_and_the_limit_holds() {
    let (_temp, manager) = vault_of(&[
        note("a.md", RUST),
        note("b.md", RUST),
        note("c.md", RUST),
        note("garden.md", GARDEN),
        note("bread.md", BREAD),
    ])
    .await;
    let engine = SimilarityEngine::new(Arc::clone(&manager)).await.unwrap();
    let tools = DuplicateTools::new(manager);

    let groups = tools.find_duplicates_with(&engine, 0.8, 20);
    let listed: Vec<(&str, &str)> = groups
        .iter()
        .map(|g| (g.notes[0].path.as_str(), g.notes[1].path.as_str()))
        .collect();
    assert_eq!(listed, [("a.md", "b.md"), ("a.md", "c.md")]);

    assert_eq!(tools.find_duplicates_with(&engine, 0.8, 1).len(), 1);
    assert!(tools.find_duplicates_with(&engine, 0.8, 0).is_empty());
}

/// `compare_notes` looked the two notes up by the strings it was given, so a
/// path spelled another way was "0.0, different content" for a note the diff
/// half of the same answer had found identical.
#[tokio::test]
async fn compare_notes_resolves_its_paths_as_reading_a_note_does() {
    let (temp, manager) = vault_of(&[
        note("rust.md", RUST),
        note("sub/rust-copy.md", RUST),
        note("garden.md", GARDEN),
        note("bread.md", BREAD),
    ])
    .await;
    let tools = DuplicateTools::new(Arc::clone(&manager));

    let mut spellings = vec![
        ("rust.md", "sub/rust-copy.md"),
        ("./rust.md", "sub/rust-copy.md"),
        ("rust.md", "sub/../sub/rust-copy.md"),
    ];
    // Where the filesystem ignores case, so does a note's path.
    if temp.path().join("RUST.md").exists() {
        spellings.push(("RUST.md", "Sub/Rust-Copy.md"));
    }
    for (left, right) in spellings {
        let result = tools.compare_notes(left, right).await.unwrap();
        assert_eq!(result.similarity_score, 1.0, "{left} / {right}");
        assert_eq!(result.diff_summary.similarity_ratio, 1.0);
        assert!(
            result.recommendation.starts_with("Likely duplicate"),
            "{}",
            result.recommendation
        );
        assert!(!result.shared_terms.is_empty());
        // The result names the notes by their vault-relative paths.
        assert_eq!(result.left_path, "rust.md");
        assert_eq!(result.right_path, "sub/rust-copy.md");
    }

    let unrelated = tools.compare_notes("rust.md", "garden.md").await.unwrap();
    assert_eq!(unrelated.similarity_score, 0.0);
    assert!(unrelated.recommendation.starts_with("Different content"));

    // A note compared with itself is the same note, not a duplicate of it.
    let itself = tools.compare_notes("rust.md", "./rust.md").await.unwrap();
    assert_eq!(itself.similarity_score, 1.0);
    assert_eq!(itself.recommendation, "Both paths name the same note");

    // A note that isn't there is not found, whichever side it is on.
    for (left, right) in [
        ("rust.md", "no-such-note.md"),
        ("no-such-note.md", "rust.md"),
    ] {
        let error = tools.compare_notes(left, right).await.unwrap_err();
        assert!(matches!(error, Error::FileNotFound { .. }), "{error}");
    }
}
