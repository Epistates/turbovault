//! Property tests for the note parser: whatever the input, parsing returns
//! rather than panicking, and every position it reports is a span of the
//! note on character boundaries. The link rewriter and the outline tools
//! slice notes at exactly these offsets, so an off-by-one here is a panic or
//! a corrupted note there.

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use turbovault_parser::{
    Parser, frontmatter_block, parse_blocks, parse_callouts_full, parse_embeds,
    parse_reference_definitions, parse_wikilinks, to_plain_text,
};

/// Text made of the pieces Markdown and Obsidian syntax are built from, so
/// generated notes hit link, embed, code, quote, list, table and frontmatter
/// paths far more often than uniformly random text would.
fn markdownish() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("[[".to_string()),
        Just("]]".to_string()),
        Just("![[".to_string()),
        Just("|".to_string()),
        Just("\\|".to_string()),
        Just("#".to_string()),
        Just("#^".to_string()),
        Just(" #1984".to_string()),
        Just(" #日本/🔥-x".to_string()),
        Just("[".to_string()),
        Just("]".to_string()),
        Just("](".to_string()),
        Just(")".to_string()),
        Just("<".to_string()),
        Just(">".to_string()),
        Just("<details>".to_string()),
        Just("</details>".to_string()),
        Just("<summary>s</summary>".to_string()),
        Just("<div>".to_string()),
        Just("![".to_string()),
        Just("![a](b.md)".to_string()),
        Just("![](".to_string()),
        Just("]: ".to_string()),
        Just("[^1]".to_string()),
        Just("\n[^1]: ".to_string()),
        Just("<a@b.co>".to_string()),
        Just(" # ".to_string()),
        Just("[]".to_string()),
        Just("`".to_string()),
        Just("```\n".to_string()),
        Just("---\n".to_string()),
        Just("+++\n".to_string()),
        Just("...\n".to_string()),
        Just("\u{feff}".to_string()),
        Just("\r".to_string()),
        Just("\r\n".to_string()),
        Just("## ".to_string()),
        Just("\n===\n".to_string()),
        Just(" {#id .class}".to_string()),
        Just(" {word}".to_string()),
        Just("{".to_string()),
        Just("}".to_string()),
        Just("\\".to_string()),
        Just("k = \"v\"\n".to_string()),
        Just("\n".to_string()),
        Just("\n\n".to_string()),
        Just("> ".to_string()),
        Just("> [!note] ".to_string()),
        Just("> > [!faq]- ".to_string()),
        Just("> [!custom-type|meta]+ ".to_string()),
        Just("- ".to_string()),
        Just("- [ ] ".to_string()),
        Just("- [/] ".to_string()),
        Just("  - [x] ".to_string()),
        Just("2. [?] ".to_string()),
        Just("    ".to_string()),
        Just("%%".to_string()),
        Just("%20".to_string()),
        Just(".md".to_string()),
        Just("tags: [a, b]\n".to_string()),
        "[a-zA-Z0-9 _/.-]{1,8}",
        "[éßİ日本😀\u{301}]{1,3}",
    ];
    prop::collection::vec(piece, 0..60).prop_map(|pieces| pieces.concat())
}

fn assert_span(text: &str, offset: usize, length: usize, what: &str) {
    assert!(
        text.get(offset..offset + length).is_some(),
        "{what} span {offset}..{} is not a span of the {}-byte note {text:?}",
        offset + length,
        text.len()
    );
}

fn check_note(text: &str) {
    let parser = Parser::new(PathBuf::from("/vault"));
    let file = parser
        .parse_file(Path::new("/vault/note.md"), text)
        .expect("parse_file does not fail on text");
    for link in &file.links {
        assert_span(text, link.position.offset, link.position.length, "link");
    }
    // A wikilink is `[[...]]` on one line with no bracket inside, so an
    // unclosed `[[` never swallows the text after it.
    for link in parse_wikilinks(text) {
        let span = &text[link.position.offset..link.position.offset + link.position.length];
        let inner = span
            .strip_prefix("[[")
            .and_then(|rest| rest.strip_suffix("]]"));
        assert!(
            inner.is_some_and(|inner| !inner.is_empty() && !inner.contains(['[', ']', '\n'])),
            "wikilink span {span:?} in {text:?}"
        );
    }
    // A callout's position is its first line, which holds its `[!type]`,
    // and a callout's content never holds more than the note does.
    let callouts = parse_callouts_full(text);
    assert_eq!(callouts.len(), file.callouts.len(), "in {text:?}");
    for callout in &callouts {
        assert_span(
            text,
            callout.position.offset,
            callout.position.length,
            "callout",
        );
        let line =
            &text[callout.position.offset..callout.position.offset + callout.position.length];
        assert!(
            line.contains("[!") && !line.contains('\n'),
            "callout line {line:?} in {text:?}"
        );
        assert!(callout.content.len() <= text.len(), "in {text:?}");
    }
    assert!(
        callouts
            .windows(2)
            .all(|pair| pair[0].position.offset <= pair[1].position.offset),
        "callouts out of order in {text:?}"
    );
    // An embed is `![[...]]` or a Markdown image, `![alt]...`, and embeds
    // of both kinds come in the order they are written.
    let embeds = parse_embeds(text);
    for embed in &embeds {
        let span = &text[embed.position.offset..embed.position.offset + embed.position.length];
        assert!(span.starts_with("!["), "embed span {span:?} in {text:?}");
    }
    assert!(
        embeds
            .windows(2)
            .all(|pair| pair[0].position.offset <= pair[1].position.offset),
        "embeds out of order in {text:?}"
    );
    for heading in &file.headings {
        assert_span(
            text,
            heading.position.offset,
            heading.position.length,
            "heading",
        );
    }
    // A tag's span is its `#` and its name, and a name is never all digits.
    for tag in &file.tags {
        assert_span(text, tag.position.offset, tag.position.length, "tag");
        let span = &text[tag.position.offset..tag.position.offset + tag.position.length];
        assert_eq!(
            span.strip_prefix('#'),
            Some(tag.name.as_str()),
            "in {text:?}"
        );
        assert!(
            !tag.name.chars().all(char::is_numeric),
            "the number {:?} was read as a tag in {text:?}",
            tag.name
        );
    }
    // A task is one line of the note, the line holds a checkbox with the
    // task's status, and tasks come in the order they are written.
    for task in &file.tasks {
        assert_span(text, task.position.offset, task.position.length, "task");
        let line = &text[task.position.offset..task.position.offset + task.position.length];
        assert!(
            !line.contains('\n'),
            "task {line:?} spans lines in {text:?}"
        );
        assert!(
            line.contains(&format!("[{}]", task.status)),
            "task {line:?} has no checkbox holding {:?} in {text:?}",
            task.status
        );
    }
    assert!(
        file.tasks
            .windows(2)
            .all(|pair| pair[0].position.offset <= pair[1].position.offset),
        "tasks out of order in {text:?}"
    );
    for definition in parse_reference_definitions(text) {
        assert!(
            text.get(definition.destination.clone()).is_some(),
            "definition destination {:?} is not a span of {text:?}",
            definition.destination
        );
    }
    // The front matter block is a span of the note, its text lies between
    // its fences, and nothing the parser found in the body starts inside it.
    if let Some(block) = frontmatter_block(text) {
        assert!(text.get(block.range.clone()).is_some(), "block {block:?}");
        assert!(text.get(block.content.clone()).is_some(), "block {block:?}");
        assert!(text.get(block.body_start..).is_some(), "block {block:?}");
        assert!(
            block.range.start <= block.content.start
                && block.content.end <= block.range.end
                && block.range.end <= block.body_start,
            "block {block:?} in {text:?}"
        );
        for heading in &file.headings {
            assert!(
                heading.position.offset >= block.range.end,
                "heading at {} inside the front matter {:?} of {text:?}",
                heading.position.offset,
                block.range
            );
        }
        for tag in &file.tags {
            assert!(
                tag.position.offset >= block.range.end,
                "tag at {} inside the front matter {:?} of {text:?}",
                tag.position.offset,
                block.range
            );
        }
    }
    let _ = parse_blocks(text);
    let _ = to_plain_text(text);
}

/// An outline: one word per bullet, each bullet nested at most one level
/// deeper than the one before it.
fn outline() -> impl Strategy<Value = (String, Vec<String>)> {
    prop::collection::vec((0usize..4, "[a-z]{1,8}"), 1..24).prop_map(|items| {
        let mut markdown = String::new();
        let mut words = Vec::new();
        let mut depth = 0;
        for (wanted, word) in items {
            depth = wanted.min(depth + 1).min(words.len());
            markdown.push_str(&format!("{}- {word}\n", "  ".repeat(depth)));
            words.push(word);
        }
        (markdown, words)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn parsing_markdownish_text_reports_valid_spans(text in markdownish()) {
        check_note(&text);
    }

    #[test]
    fn parsing_arbitrary_text_reports_valid_spans(text in any::<String>()) {
        check_note(&text);
    }

    /// Code is literal, whatever it holds: a fence around any text comes
    /// back as one code block with that text. Wikilinks and `<details>`
    /// blocks are rewritten in the text before it is parsed, and both used
    /// to be rewritten inside code as well.
    #[test]
    fn a_fence_keeps_its_text_as_written(text in markdownish()) {
        // Line endings are the parser's to normalize, and no piece holds a
        // tilde, so nothing in the text can close this fence.
        let text = text.replace('\r', "");
        let fenced = format!("~~~~~~~~\n{text}\n~~~~~~~~\n");
        let blocks = parse_blocks(&fenced);
        let [turbovault_parser::ContentBlock::Code { content, .. }] = blocks.as_slice() else {
            return Err(TestCaseError::fail(format!(
                "{fenced:?} parsed as {blocks:?}"
            )));
        };
        prop_assert_eq!(content.as_str(), text.trim_end());
        prop_assert_eq!(to_plain_text(&fenced), text.trim_end());
    }

    /// However an outline nests, its plain text is its words, each once
    /// and in order, in a list of its own and in a quote. A parent item used
    /// to run into its first sub-item and then repeat every item under it.
    #[test]
    fn an_outline_renders_each_word_once((markdown, words) in outline()) {
        for prefix in ["", "> "] {
            let source: String = markdown
                .lines()
                .map(|line| format!("{prefix}{line}\n"))
                .collect();
            let plain = to_plain_text(&source);
            let rendered: Vec<&str> = plain.split_whitespace().collect();
            prop_assert_eq!(&rendered, &words, "{:?} rendered as {:?}", source, plain);
        }
    }

    #[test]
    fn a_frontmatter_block_parses_with_its_body(
        body in markdownish(),
        key in "[a-z]{1,6}",
        value in markdownish(),
    ) {
        let text = format!("---\n{key}: {value:?}\n---\n{body}");
        check_note(&text);
    }
}
