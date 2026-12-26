//! Integration tests for multi-flavor Markdown support across CommonMark,
//! GFM, Obsidian (OFM), Pandoc, and Extended dialects.

use turbovault_core::{CalloutType, ContentBlock, InlineElement};
use turbovault_parser::{
    DestinationMap, FrontmatterFormat, MarkdownDialect, ParseReport, ParsedContent,
    frontmatter_block, parse_blocks, parse_blocks_with_dialect, parse_frontmatter_json,
    to_plain_text, to_plain_text_with_dialect,
};

#[test]
fn json_frontmatter_parses_and_extracts_links() {
    let note = ";;;\n{\"title\": \"Spec\", \"related\": \"[[Target Note]]\", \"tags\": [\"a\", \"b\"]}\n;;;\n\n# Body\n";
    let block = frontmatter_block(note).expect("json block detected");
    assert_eq!(block.format, FrontmatterFormat::Json);
    let parsed = ParsedContent::parse(note);
    let fm = parsed.frontmatter.expect("frontmatter parsed");
    assert_eq!(fm.data["title"], "Spec");
    assert_eq!(parsed.wikilinks.len(), 1);
    assert_eq!(parsed.wikilinks[0].target, "Target Note");
    assert!(parse_frontmatter_json("[1, 2, 3]").is_err());
    assert!(parse_frontmatter_json("{\"a\": 1} trailing").is_err());
}

#[test]
fn html_img_tag_parsed_as_block_inline_embed_and_rewritable() {
    let note = r#"<img src="assets/diagram.png" alt="Arch" width="640" height="360px" />

Inline <img src="icons/star.svg" alt="Star" title="Favorite"> here.
"#;
    let blocks = parse_blocks(note);
    assert!(matches!(
        &blocks[0],
        ContentBlock::Image { alt, src, width: Some(640), height: Some(360), .. }
        if alt == "Arch" && src == "assets/diagram.png"
    ));
    let ContentBlock::Paragraph { inline, .. } = &blocks[1] else {
        panic!("expected paragraph, got {:?}", blocks[1]);
    };
    assert!(inline.iter().any(|el| matches!(
        el,
        InlineElement::Image { alt, src, title: Some(t), .. }
        if alt == "Star" && src == "icons/star.svg" && t == "Favorite"
    )));

    let report = ParseReport::parse(note);
    let embeds: Vec<_> = report
        .parsed
        .embeds
        .iter()
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(embeds, ["assets/diagram.png", "icons/star.svg"]);
    let mut map = DestinationMap::new(note);
    let dest = map.locate(&report.parsed.embeds[0]).expect("img dest");
    assert_eq!(&note[dest.path], "assets/diagram.png");
}

#[test]
fn obsidian_callouts_emit_callout_blocks_and_omit_marker_from_plain_text() {
    let note = "> [!WARNING]+ Heads up\n> Read the **docs** first.\n";
    let blocks = parse_blocks(note);
    assert!(matches!(
        &blocks[0],
        ContentBlock::Callout {
            callout_type: CalloutType::Warning,
            identifier,
            title: Some(t),
            foldable: true,
            initially_expanded: Some(true),
            ..
        } if identifier == "WARNING" && t == "Heads up"
    ));
    let plain = to_plain_text(note);
    assert!(
        !plain.contains("[!WARNING]"),
        "plain text leaked marker: {plain}"
    );
    assert!(plain.contains("Heads up"));
    assert!(plain.contains("Read the docs first."));
}

#[test]
fn mkdocs_and_container_admonitions_parse_in_extended_dialect() {
    let note = r#"!!! tip "Pro Tip"
    Use `cargo nextest` for speed.

:::warning Be careful
Do not skip checks.
:::
"#;
    let blocks = parse_blocks_with_dialect(note, MarkdownDialect::Extended);
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert!(matches!(
        &blocks[0],
        ContentBlock::Callout { callout_type: CalloutType::Tip, title: Some(t), .. }
        if t == "Pro Tip"
    ));
    assert!(matches!(
        &blocks[1],
        ContentBlock::Callout { callout_type: CalloutType::Warning, title: Some(t), .. }
        if t == "Be careful"
    ));
}

#[test]
fn math_highlight_footnotes_and_inline_footnotes_supported() {
    let note = r#"Formula $a_1 + b_1$ and ==important== with ref[^1] and note^[inline note].

$$
x_1^2 + y_1^2 = z_1^2
$$

[^1]: Footnote body text.
"#;
    let blocks = parse_blocks(note);
    let ContentBlock::Paragraph { inline, .. } = &blocks[0] else {
        panic!("expected paragraph, got {:?}", blocks[0]);
    };
    assert!(inline.iter().any(
        |e| matches!(e, InlineElement::Math { value, display: false } if value == "a_1 + b_1")
    ));
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Highlight { value } if value == "important"))
    );
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::FootnoteReference { label } if label == "1"))
    );
    assert!(inline.iter().any(
        |e| matches!(e, InlineElement::InlineFootnote { content, .. } if content == "inline note")
    ));
    assert!(blocks.iter().any(
        |b| matches!(b, ContentBlock::Math { content, display: true } if content.contains("x_1^2"))
    ));
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::FootnoteDefinition { label, .. } if label == "1"))
    );

    let report = ParseReport::parse(note);
    assert_eq!(report.math.len(), 2);
    assert_eq!(report.highlights.len(), 1);
    assert_eq!(report.footnotes.len(), 1);
    assert_eq!(report.footnote_refs.len(), 1);
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.code == "unresolved_footnote_ref" || d.code == "unused_footnote_def")
    );
}

#[test]
fn pandoc_features_definition_list_sup_sub_and_citations() {
    let note = "H~2~O and x^2^ citing [@knuth1984; @lamport1994].\n\nTerm\n: Definition body.\n";
    let blocks = parse_blocks_with_dialect(note, MarkdownDialect::Pandoc);
    let ContentBlock::Paragraph { inline, .. } = &blocks[0] else {
        panic!("expected paragraph, got {:?}", blocks[0]);
    };
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Subscript { value } if value == "2"))
    );
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Superscript { value } if value == "2"))
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::DefinitionList { items } if items.len() == 1))
    );

    let report = ParseReport::parse_with_dialect(note, MarkdownDialect::Pandoc);
    assert_eq!(report.citations.len(), 1);
    assert_eq!(report.citations[0].keys, ["knuth1984", "lamport1994"]);
}

#[test]
fn commonmark_dialect_keeps_extensions_literal() {
    let note = "[[NotALink]] and ==plain== and [x](a b.md)\n\n---\ntitle: literal\n---\n";
    let parsed = ParsedContent::parse_with_dialect(note, MarkdownDialect::CommonMark);
    assert!(parsed.frontmatter.is_none());
    assert!(parsed.wikilinks.is_empty());
    assert!(parsed.markdown_links.is_empty());

    let plain = to_plain_text_with_dialect("[[NotALink]]", MarkdownDialect::CommonMark);
    assert_eq!(plain, "[[NotALink]]");
}

#[test]
fn footnote_and_comment_diagnostics_reported() {
    let note = "Missing [^nope] and %%unclosed\n\n[^orphan]: Unused.\n";
    let report = ParseReport::parse(note);
    let codes: Vec<_> = report.diagnostics.iter().map(|d| d.code).collect();
    assert!(codes.contains(&"unresolved_footnote_ref"), "{codes:?}");
    assert!(codes.contains(&"unused_footnote_def"), "{codes:?}");
    assert!(codes.contains(&"unclosed_comment"), "{codes:?}");
}
