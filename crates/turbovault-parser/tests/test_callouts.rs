//! Callouts, read as Obsidian's help describes them ("Callouts"): "To
//! create a callout, add `[!info]` to the first line of a blockquote, where
//! `info` is the type identifier."
//!
//! A callout is read off the quote it opens rather than off any line that
//! looks like one, which is what settles every case here.

use turbovault_parser::prelude::{Callout, CalloutType};
use turbovault_parser::{parse_callouts, parse_callouts_full};

fn types(content: &str) -> Vec<CalloutType> {
    parse_callouts(content)
        .into_iter()
        .map(|callout| callout.type_)
        .collect()
}

/// The source text a callout's position covers.
fn span<'a>(content: &'a str, callout: &Callout) -> &'a str {
    &content[callout.position.offset..callout.position.offset + callout.position.length]
}

/// The help: "The value of the `data-callout` attribute is the type
/// identifier you want to use, for example `[!custom-question-type]`." A
/// type with a hyphen used to be no callout at all.
#[test]
fn a_custom_type_is_a_callout() {
    let found = parse_callouts("> [!custom-question-type] Title\n> body\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].title.as_deref(), Some("Title"));
    // "Any unsupported type defaults to the `note` type."
    assert_eq!(found[0].type_, CalloutType::Note);

    // What follows a `|` is metadata for a theme, not part of the type.
    let found = parse_callouts("> [!tip|right] Aside\n");
    assert_eq!(
        (found[0].type_, found[0].title.as_deref()),
        (CalloutType::Tip, Some("Aside"))
    );
}

/// The help's "Supported types": every type and each of its aliases, in
/// any case. The aliases used to come back as `Note`.
#[test]
fn every_documented_type_and_alias_maps_to_its_type() {
    for (identifiers, type_) in [
        (&["note"][..], CalloutType::Note),
        (&["abstract", "summary", "tldr"], CalloutType::Abstract),
        (&["info"], CalloutType::Info),
        (&["todo"], CalloutType::Todo),
        (&["tip", "hint"], CalloutType::Tip),
        (&["success", "check", "done"], CalloutType::Success),
        (&["question", "help", "faq"], CalloutType::Question),
        (&["warning", "caution", "attention"], CalloutType::Warning),
        (&["failure", "fail", "missing"], CalloutType::Failure),
        (&["danger", "error"], CalloutType::Danger),
        (&["bug"], CalloutType::Bug),
        (&["example"], CalloutType::Example),
        (&["quote", "cite"], CalloutType::Quote),
        // Obsidian styles it as a tip; it has had a variant of its own.
        (&["important"], CalloutType::Important),
    ] {
        for identifier in identifiers {
            assert_eq!(types(&format!("> [!{identifier}] x\n")), [type_]);
            assert_eq!(
                types(&format!("> [!{}] x\n", identifier.to_uppercase())),
                [type_]
            );
        }
    }
}

/// The help's own foldable example.
#[test]
fn a_fold_marker_follows_the_type() {
    let found = parse_callouts(
        "> [!faq]- Are callouts foldable?\n> Yes!\n\n> [!tip]+\n> Open.\n\n> [!note] Plain\n",
    );
    let shown: Vec<_> = found
        .iter()
        .map(|callout| (callout.type_, callout.is_foldable, callout.title.as_deref()))
        .collect();
    assert_eq!(
        shown,
        [
            (CalloutType::Question, true, Some("Are callouts foldable?")),
            (CalloutType::Tip, true, None),
            (CalloutType::Note, false, Some("Plain")),
        ]
    );
}

/// The help, "Nested callouts": "You can nest callouts in multiple levels",
/// with this example. Only the outermost used to be reported.
#[test]
fn a_callout_inside_a_callout_is_a_callout() {
    let content = "> [!question] Can callouts be nested?\n> > [!todo] Yes!, they can.\n> > > [!example]  You can even use multiple layers of nesting.\n";
    let found = parse_callouts_full(content);
    let shown: Vec<_> = found
        .iter()
        .map(|callout| (callout.type_, callout.title.as_deref().unwrap_or_default()))
        .collect();
    assert_eq!(
        shown,
        [
            (CalloutType::Question, "Can callouts be nested?"),
            (CalloutType::Todo, "Yes!, they can."),
            (
                CalloutType::Example,
                "You can even use multiple layers of nesting."
            ),
        ]
    );
    // Each one's content is the Markdown inside it.
    assert_eq!(
        found[0].content,
        "> [!todo] Yes!, they can.\n> > [!example]  You can even use multiple layers of nesting."
    );
    assert_eq!(
        found[1].content,
        "> [!example]  You can even use multiple layers of nesting."
    );
    assert_eq!(found[2].content, "");
    // And each one's position is its own first line, from its own marker
    // when another quote opens the line.
    assert_eq!(
        span(content, &found[0]),
        "> [!question] Can callouts be nested?"
    );
    assert_eq!(span(content, &found[1]), "> [!todo] Yes!, they can.");
    assert_eq!(found[1].position.line, 2);
}

/// A marker on a later line of a quote is the quote's text. It used to
/// start a callout, and to end the callout above it.
#[test]
fn a_marker_on_a_later_line_of_a_quote_is_text() {
    let found = parse_callouts("> He wrote:\n> [!note] is how a callout starts\n> in Obsidian.\n");
    assert!(found.is_empty(), "{found:?}");

    let found =
        parse_callouts_full("> [!note] First\n> Line 1\n> [!warning] not a second\n> Line 2\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].content, "Line 1\n[!warning] not a second\nLine 2");
}

/// Code is code: four spaces after a blank line, or a fence.
#[test]
fn a_marker_in_a_code_block_is_code() {
    let found = parse_callouts("Write it like this:\n\n    > [!note] Title\n    > body\n");
    assert!(found.is_empty(), "{found:?}");
    let found = parse_callouts("```md\n> [!note] Title\n```\n\n`> [!tip] inline`\n");
    assert!(found.is_empty(), "{found:?}");
}

/// A callout's content is what is inside it. With a fenced block inside,
/// the opening fence used to be kept and the code and closing fence
/// dropped.
#[test]
fn a_callout_keeps_the_code_block_inside_it() {
    let found = parse_callouts_full(
        "> [!tip] Setup\n> Install:\n> ```sh\n> brew install turbovault\n> ```\n> Then restart.\n",
    );
    assert_eq!(
        found[0].content,
        "Install:\n```sh\nbrew install turbovault\n```\nThen restart."
    );
}

/// Content is the quote's lines without their markers, so indentation that
/// means something in Markdown is kept: a nested list, an indented line.
#[test]
fn a_callouts_content_keeps_its_indentation() {
    let found = parse_callouts_full("> [!todo] Plan\n> - one\n>   - nested\n>\n> After.\n>\n");
    assert_eq!(found[0].content, "- one\n  - nested\n\nAfter.");
}

/// The title is the text after the type, not the spaces around it.
#[test]
fn a_title_has_no_space_around_it() {
    let found = parse_callouts("> [!note]   Title   \n> body\n\n> [!note]   \n> body\n");
    assert_eq!(found[0].title.as_deref(), Some("Title"));
    assert_eq!(found[1].title, None);
}

/// A callout is found wherever a quote can be, with any line ending, and
/// its position is its first line.
#[test]
fn a_callout_is_found_wherever_a_quote_is() {
    let content = "- item\n\n  > [!tip] In a list\n  > body\n\n>[!note] No space\n\n   > [!info] Indented\r\n   > body\r\n";
    let found = parse_callouts_full(content);
    let shown: Vec<_> = found
        .iter()
        .map(|callout| {
            (
                callout.title.as_deref().unwrap_or_default(),
                callout.content.as_str(),
                span(content, callout),
                callout.position.line,
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("In a list", "body", "  > [!tip] In a list", 3),
            ("No space", "", ">[!note] No space", 6),
            ("Indented", "body", "   > [!info] Indented", 8),
        ]
    );
}

/// What is not a callout: a quote that opens with something else, a
/// linked image, an empty type, and a marker outside a quote.
#[test]
fn what_is_not_a_callout() {
    for content in [
        "> Just a quote\n",
        "> [![badge](b.svg)](https://example.com)\n",
        "> [!] nothing\n",
        "> [! ] nothing\n",
        "[!note] no quote\n",
        "> - [!note] in a list in a quote\n",
        ">\n> [!note] under an empty first line\n",
    ] {
        let found = parse_callouts(content);
        assert!(found.is_empty(), "{content:?}: {found:?}");
    }
}
