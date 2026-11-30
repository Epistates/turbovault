//! One work limit covers everything `edit_note` does to find its search
//! text: counting an exact match's other occurrences, both line-by-line
//! strategies and the Levenshtein one. Only the last was limited, so a note
//! and a search of tens of kilobytes kept the others busy for most of a
//! minute.

//!
//! Each strategy's stop is checked by what it reports, not by how long it
//! took, which depends on the machine.

use turbovault_vault::{EditEngine, SearchReplaceBlock};

fn apply(content: &str, search: String) -> ((), Result<String, String>) {
    let engine = EditEngine::new();
    let block = SearchReplaceBlock {
        search,
        replace: String::new(),
    };
    let outcome = engine
        .apply_edits(content, std::slice::from_ref(&block), false)
        .map(|(_, content)| content)
        .map_err(|error| error.to_string());
    ((), outcome)
}

#[test]
fn the_line_strategies_stop_at_the_work_limit() {
    // Every window matches until its last line, and the search is too long
    // for the Levenshtein strategy.
    let content = "a\n".repeat(40_000);
    let (_, outcome) = apply(&content, format!("{}b", " a\n".repeat(20_000)));
    let error = outcome.unwrap_err();
    assert!(error.contains("work limit"), "{error}");
}

#[test]
fn counting_repeated_matches_stops_at_the_work_limit() {
    let content = "a".repeat(400_000);
    let (_, outcome) = apply(&content, "a".repeat(200_000));
    let error = outcome.unwrap_err();
    assert!(error.contains("or more places"), "{error}");
}

#[test]
fn ordinary_edits_are_unchanged() {
    let content = "# Plan\n\n  - one\n  - two\n\nend\n";
    // Exact, then whitespace and indentation that differ.
    let (_, outcome) = apply(content, "- two".to_string());
    assert_eq!(outcome.unwrap(), "# Plan\n\n  - one\n  \n\nend\n");
    let (_, outcome) = apply(content, "-  one\n-   two".to_string());
    assert_eq!(outcome.unwrap(), "# Plan\n\n\n\nend\n");
    // A search found twice is still refused with its count.
    let (_, outcome) = apply("x y x", "x".to_string());
    assert!(outcome.unwrap_err().contains("matches 2 places"));
}
