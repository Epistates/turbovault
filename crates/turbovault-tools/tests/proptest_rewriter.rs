//! Property tests for the link rewriter that move_note and delete_note run
//! over every note linking to the one that changed. Moving a note there and
//! back restores the linking note byte for byte, a second rewrite finds
//! nothing left to change, text outside the links is never touched, and a
//! link in a property leaves the note's front matter readable whatever the
//! new name holds, and every link that meant the note before the move still
//! resolves to it after.

use std::path::{Path, PathBuf};

use proptest::prelude::*;
use turbovault_parser::parsers::link_utils::markdown_link_path;
use turbovault_tools::wikilink_rewriter::{links_in, rewrite_wikilinks, wrap_wikilinks_as_stale};

/// A note as the link graph needs it to answer for its name: a path.
fn named(path: PathBuf) -> turbovault_core::VaultFile {
    let metadata = turbovault_core::FileMetadata {
        path: path.clone(),
        size: 0,
        created_at: 0.0,
        modified_at: 0.0,
        checksum: String::new(),
        is_attachment: false,
    };
    turbovault_core::VaultFile::new(path, String::new(), metadata)
}

/// Every link in `content`, written in the note at `source`, mapped to the
/// note the link graph of `notes` resolves it to.
fn resolved(content: &str, source: &Path, notes: &[PathBuf]) -> Vec<Option<PathBuf>> {
    let mut graph = turbovault_graph::LinkGraph::new();
    for note in notes {
        graph.add_file(&named(note.clone())).unwrap();
    }
    links_in(content)
        .iter()
        .map(|link| graph.resolve_from(source, &link.target).cloned())
        .collect()
}

/// A note name: letters, digits, spaces and a dash, never empty and never
/// starting or ending with a space (Obsidian trims those).
fn note_name() -> impl Strategy<Value = String> {
    "[A-Za-z0-9][A-Za-z0-9 -]{0,10}[A-Za-z0-9]"
        .prop_filter("no double spaces", |s| !s.contains("  "))
}

/// One link to `name` (in folder `dir`) in a form a vault holds it in.
fn link_to(name: &str, dir: &str, form: u8) -> String {
    let path = format!("{dir}/{name}");
    match form % 10 {
        0 => format!("[[{name}]]"),
        1 => format!("[[{path}]]"),
        2 => format!("[[{name}|Shown text]]"),
        3 => format!("[[{name}#A heading]]"),
        4 => format!("![[{name}#^block1]]"),
        5 => format!("[x]({})", markdown_link_path(&format!("{name}.md"))),
        6 => format!("[x]({}#part)", markdown_link_path(&format!("{path}.md"))),
        7 => format!("[x](<{name}.md> \"Title\")"),
        8 => format!(
            "[x][r{form}]\n\n[r{form}]: {}\n",
            markdown_link_path(&format!("{path}.md"))
        ),
        _ => format!("| [[{name}\\|cell]] |"),
    }
}

/// A note name holding the characters that end or escape a YAML scalar.
fn name_with_quotes() -> impl Strategy<Value = String> {
    "[A-Za-z][A-Za-z '\"\\\\:,&*!@`-]{0,10}[A-Za-z]"
        .prop_filter("no double spaces", |s| !s.contains("  "))
}

/// Prose around the links, with nothing in it that could itself be a link,
/// and no run of four spaces: indented that far, a line is a code block,
/// and a link in code is left alone on purpose.
fn prose() -> impl Strategy<Value = String> {
    "[a-z ,.\n]{0,20}".prop_filter("no indented code", |s| !s.contains("    "))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn moving_a_note_there_and_back_restores_its_links(
        old in note_name(),
        new in note_name(),
        forms in prop::collection::vec(any::<u8>(), 1..6),
        gaps in prop::collection::vec(prose(), 7),
    ) {
        prop_assume!(!old.eq_ignore_ascii_case(&new));
        let mut content = gaps[0].clone();
        for (i, form) in forms.iter().enumerate() {
            content.push_str(&link_to(&old, "notes", *form));
            content.push_str(&gaps[i + 1]);
        }
        let old_path = format!("notes/{old}.md");
        let new_path = format!("archive/{new}.md");

        let moved = rewrite_wikilinks(&content, &old_path, &new_path);
        prop_assert_ne!(&moved, &content, "a link to the moved note was not rewritten");
        prop_assert_eq!(
            rewrite_wikilinks(&moved, &old_path, &new_path),
            moved.clone(),
            "a second rewrite changed the note again"
        );
        let back = rewrite_wikilinks(&moved, &new_path, &old_path);
        prop_assert_eq!(back, content);
    }

    #[test]
    fn every_link_to_a_moved_note_still_resolves_to_it(
        old in note_name(),
        new in note_name(),
        forms in prop::collection::vec(any::<u8>(), 1..6),
        gaps in prop::collection::vec(prose(), 7),
    ) {
        prop_assume!(!old.eq_ignore_ascii_case(&new));
        let mut content = gaps[0].clone();
        for (i, form) in forms.iter().enumerate() {
            content.push_str(&link_to(&old, "notes", *form));
            content.push_str(&gaps[i + 1]);
        }
        let root = Path::new("/vault");
        let source = root.join("index.md");
        let old_note = root.join(format!("notes/{old}.md"));
        let new_note = root.join(format!("archive/{new}.md"));

        let before = resolved(&content, &source, &[source.clone(), old_note.clone()]);
        prop_assert!(before.iter().all(|note| note.as_ref() == Some(&old_note)), "{:?}", before);

        let moved = rewrite_wikilinks(&content, &format!("notes/{old}.md"), &format!("archive/{new}.md"));
        let after = resolved(&moved, &source, &[source.clone(), new_note.clone()]);
        prop_assert_eq!(after.len(), before.len(), "{}", moved);
        prop_assert!(
            after.iter().all(|note| note.as_ref() == Some(&new_note)),
            "{:?} in {}", after, moved
        );
    }

    #[test]
    fn a_renamed_link_in_a_property_reads_back_as_the_new_name(
        new in name_with_quotes(),
        double_quoted in any::<bool>(),
        in_a_list in any::<bool>(),
    ) {
        let quote = if double_quoted { '"' } else { '\'' };
        let value = format!("{quote}[[Parent]]{quote}");
        let property = if in_a_list {
            format!("up:\n  - {value}")
        } else {
            format!("up: {value}")
        };
        let content = format!("---\ntags: [project]\n{property}\n---\n# Child\n");

        let moved = rewrite_wikilinks(&content, "Parent.md", &format!("{new}.md"));

        let block = turbovault_parser::frontmatter_block(&moved).expect("front matter");
        let parsed: serde_json::Value =
            turbovault_parser::parse_frontmatter_yaml(&moved[block.content])
                .map_err(|error| TestCaseError::fail(format!("{moved}: {error}")))?;
        prop_assert_eq!(&parsed["tags"], &serde_json::json!(["project"]));
        let link = if in_a_list { &parsed["up"][0] } else { &parsed["up"] };
        prop_assert_eq!(link, &serde_json::json!(format!("[[{new}]]")), "{}", moved);
    }

    #[test]
    fn links_to_other_notes_are_left_alone(
        old in note_name(),
        other in note_name(),
        forms in prop::collection::vec(any::<u8>(), 1..6),
        gap in prose(),
    ) {
        prop_assume!(!old.eq_ignore_ascii_case(&other));
        let content: String = forms
            .iter()
            .map(|form| format!("{}{gap}", link_to(&other, "notes", *form)))
            .collect();
        prop_assert_eq!(
            rewrite_wikilinks(&content, &format!("notes/{old}.md"), "archive/x.md"),
            content.clone()
        );
        prop_assert_eq!(wrap_wikilinks_as_stale(&content, &format!("notes/{old}.md")), content);
    }

    #[test]
    fn marking_links_stale_is_idempotent(
        name in note_name(),
        forms in prop::collection::vec(any::<u8>(), 1..6),
        gap in prose(),
    ) {
        let content: String = forms
            .iter()
            .map(|form| format!("{}{gap}", link_to(&name, "notes", *form)))
            .collect();
        let path = format!("notes/{name}.md");
        let once = wrap_wikilinks_as_stale(&content, &path);
        prop_assert_eq!(wrap_wikilinks_as_stale(&once, &path), once);
    }
}
