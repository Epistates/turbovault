//! The full note parse a vault runs on every file across every Markdown
//! dialect: frontmatter, headings, wikilinks, embeds, Markdown and reference
//! links, tags, tasks, callouts, math, footnotes, highlights, definition
//! lists, and HTML images. Every reported position must be a span of the
//! text on character boundaries.
#![no_main]

use libfuzzer_sys::fuzz_target;
use std::path::{Path, PathBuf};
use turbovault_parser::{
    DestinationMap, MarkdownDialect, ParseOptions, ParseReport, ParsedContent, Parser,
};

fuzz_target!(|text: &str| {
    let parser = Parser::new(PathBuf::from("/vault"));
    let Ok(file) = parser.parse_file(Path::new("/vault/note.md"), text) else {
        return;
    };
    for link in &file.links {
        let start = link.position.offset;
        let end = start + link.position.length;
        assert!(
            text.get(start..end).is_some(),
            "link span {start}..{end} is not a span of the {}-byte note",
            text.len()
        );
    }

    for dialect in [
        MarkdownDialect::CommonMark,
        MarkdownDialect::Gfm,
        MarkdownDialect::Obsidian,
        MarkdownDialect::Pandoc,
        MarkdownDialect::Extended,
    ] {
        let report = ParseReport::parse_with_dialect(text, dialect);
        for field in &report.fields {
            assert!(text.get(field.range.clone()).is_some());
        }
        for section in &report.sections {
            assert!(text.get(section.range.clone()).is_some());
        }
        for comment in &report.comments {
            let raw = &text[comment.clone()];
            assert!(raw.starts_with("%%") && raw.ends_with("%%"));
        }
        let mut map = DestinationMap::new(text);
        for link in report.links() {
            if let Some(dest) = map.locate(link) {
                assert!(text.get(dest.path).is_some());
            }
        }
    }

    let report = ParseReport::parse(text);
    let selective = ParsedContent::parse_with_options(text, ParseOptions::links_only());
    assert_eq!(selective.wikilinks, report.parsed.wikilinks);
    assert_eq!(selective.embeds, report.parsed.embeds);
    assert_eq!(selective.markdown_links, report.parsed.markdown_links);

    if let Some(scalars) = turbovault_parser::yaml_scalars(text) {
        for scalar in scalars {
            assert!(text.get(scalar.range).is_some());
        }
    }
    // Replace the first line, exercising CRLF boundary changes, then
    // compare the incremental editor index to a fresh parse.
    let mut editor = turbovault_parser::EditorDocument::new(text.to_owned());
    let end = text
        .split(['\r', '\n'])
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count();
    editor.replace(0, (0, 0)..(0, end), "😀\r").unwrap();
    let updated = editor.report();
    for row in 0..4 {
        for column in 0..4 {
            assert_eq!(
                editor.byte_offset(row, column),
                updated.byte_offset(row, column)
            );
        }
    }
    let _ = turbovault_parser::parse_citations(text);
    if let Ok(board) = turbovault_parser::parse_canvas(text) {
        let _ = board.references();
        let _ = board.problems();
    }
    for definition in turbovault_parser::parse_reference_definitions(text) {
        assert!(text.get(definition.destination.clone()).is_some());
    }
});
