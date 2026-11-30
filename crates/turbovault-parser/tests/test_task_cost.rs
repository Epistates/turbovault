//! A task line costs time in proportion to its length.
//!
//! Every note's tasks are read when a vault opens and on every freshness
//! pass, so a task that costs the square of its length stalls the server on
//! a note that size. Each case below grew with the square of its size, and
//! the first two took tens of seconds at these sizes. The bounds leave room
//! for a debug build on a busy machine.

use std::path::Path;
use std::time::{Duration, Instant};

use turbovault_core::task_parser::parse_task_content;
use turbovault_parser::Parser;

const BOUND: Duration = Duration::from_secs(5);

fn parse_timed(note: &str) -> (turbovault_core::VaultFile, Duration) {
    let parser = Parser::new("/vault".into());
    let started = Instant::now();
    let file = parser
        .parse_file(Path::new("/vault/tasks.md"), note)
        .expect("the note parses");
    (file, started.elapsed())
}

#[test]
fn many_checkboxes_on_one_line_are_read_in_one_pass() {
    let note = format!("{}x\n", "- [ ] ".repeat(80_000));
    let (file, took) = parse_timed(&note);
    assert!(took < BOUND, "{took:?}");
    assert_eq!(file.tasks.len(), 1);
}

#[test]
fn a_task_with_many_tags_before_a_word_is_read_in_one_pass() {
    let note = format!("- [ ] ship it {}soon\n", "#t ".repeat(8_000));
    let (file, took) = parse_timed(&note);
    assert!(took < BOUND, "{took:?}");
    assert_eq!(file.tasks.len(), 1);
}

#[test]
fn trailing_metadata_is_found_in_one_pass() {
    let cases = [
        // Tags, then a plain word, so the parse from each tag fails at the end.
        format!("ship {}soon", "#t ".repeat(20_000)),
        // Inline fields that never close.
        format!("ship {}soon", "[k:: ".repeat(20_000)),
        // Recurrences, each running to the next.
        format!("ship {}soon", "🔁 every day ".repeat(20_000)),
        // Bracketed words that open no field.
        format!("ship {}#t", "[x ".repeat(20_000)),
    ];
    for content in cases {
        let started = Instant::now();
        let parsed = parse_task_content(&content);
        let took = started.elapsed();
        assert!(took < BOUND, "{took:?} for {}", &content[..20]);
        assert!(!parsed.description.is_empty());
    }
}

#[test]
fn trailing_metadata_reads_as_before() {
    let parsed = parse_task_content("ship it #a [due:: 2026-01-02] 🔁 every week #b");
    assert_eq!(parsed.description, "ship it");
    assert_eq!(parsed.tags, ["a", "b"]);
    assert_eq!(parsed.due.as_deref(), Some("2026-01-02"));
    assert_eq!(parsed.recurrence.as_deref(), Some("every week"));

    // A tag in the middle is description, and so is everything before it.
    let parsed = parse_task_content("call #mom about the trip #travel");
    assert_eq!(parsed.description, "call #mom about the trip");
    assert_eq!(parsed.tags, ["travel"]);

    // A field's value may hold brackets, but not another field.
    let parsed = parse_task_content("read [source:: [[Paper]]]");
    assert_eq!(parsed.description, "read");
    assert_eq!(parsed.metadata["source"], "[[Paper]]");
    let parsed = parse_task_content("read [a:: [b:: c]]");
    assert_eq!(parsed.description, "read [a:: [b:: c]]");
}
