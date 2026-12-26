//! Regression cover for two reports from treemd against turbovault-parser 1.6.0.
//!
//! - <https://github.com/Epistates/treemd/issues/79> (images)
//! - <https://github.com/Epistates/treemd/issues/80> (blockquotes)
//!
//! Every case here failed before the fix, and none of them could be worked
//! around downstream: the information was already gone by the time a consumer
//! received the blocks.

use turbovault_parser::{ContentBlock, InlineElement, parse_blocks};

/// Every image reachable from a block, whether it is a block of its own or an
/// inline element, including inside list items and blockquotes.
fn collect_images(blocks: &[ContentBlock]) -> Vec<(String, String, Option<String>)> {
    fn walk_inline(inline: &[InlineElement], out: &mut Vec<(String, String, Option<String>)>) {
        for element in inline {
            if let InlineElement::Image {
                alt, src, title, ..
            } = element
            {
                out.push((alt.clone(), src.clone(), title.clone()));
            }
        }
    }

    fn walk(blocks: &[ContentBlock], out: &mut Vec<(String, String, Option<String>)>) {
        for block in blocks {
            match block {
                ContentBlock::Image {
                    alt, src, title, ..
                } => {
                    out.push((alt.clone(), src.clone(), title.clone()));
                }
                ContentBlock::Paragraph { inline, .. } => walk_inline(inline, out),
                ContentBlock::Heading { inline, .. } => walk_inline(inline, out),
                ContentBlock::Blockquote { blocks, .. } => walk(blocks, out),
                ContentBlock::List { items, .. } => {
                    for item in items {
                        walk_inline(&item.inline, out);
                        walk(&item.blocks, out);
                    }
                }
                _ => {}
            }
        }
    }

    let mut out = Vec::new();
    walk(blocks, &mut out);
    out
}

fn first_blockquote(blocks: &[ContentBlock]) -> (&str, &[ContentBlock]) {
    blocks
        .iter()
        .find_map(|b| match b {
            ContentBlock::Blockquote { content, blocks }
            | ContentBlock::Callout {
                content, blocks, ..
            } => Some((content.as_str(), &blocks[..])),
            _ => None,
        })
        .expect("expected a blockquote")
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

/// A badge row is the single most common shape of this: an image wrapped in a
/// link. The image used to be dropped outright, so a README reported none.
#[test]
fn image_wrapped_in_a_link_is_still_an_image() {
    let blocks = parse_blocks("[![badge](b.png)](https://ci.example)\n");
    let images = collect_images(&blocks);

    assert_eq!(
        images,
        vec![("badge".to_string(), "b.png".to_string(), None)],
        "a linked image must still be reported as an image"
    );
}

/// The enclosing link keeps pointing at the link's own destination, not the
/// image's. These two are easy to cross-wire, since both pass through
/// `link_url`.
#[test]
fn a_linked_image_keeps_both_destinations_distinct() {
    let blocks = parse_blocks("[![badge](b.png)](https://ci.example)\n");
    let ContentBlock::Paragraph { inline, .. } = &blocks[0] else {
        panic!("expected a paragraph, got {:?}", blocks[0]);
    };

    let link = inline
        .iter()
        .find_map(|e| match e {
            InlineElement::Link { url, .. } => Some(url.as_str()),
            _ => None,
        })
        .expect("expected the enclosing link");
    let image = inline
        .iter()
        .find_map(|e| match e {
            InlineElement::Image { src, .. } => Some(src.as_str()),
            _ => None,
        })
        .expect("expected the wrapped image");

    assert_eq!(link, "https://ci.example");
    assert_eq!(image, "b.png");
}

/// A title is not part of the destination. The spaced-link preprocessor used
/// to wrap `x.png "Title"` whole in angle brackets, which made the title part
/// of the URL and left `title: None`.
#[test]
fn an_image_title_is_not_folded_into_the_source() {
    let images = collect_images(&parse_blocks("![a](x.png \"Title\")\n"));

    assert_eq!(
        images,
        vec![(
            "a".to_string(),
            "x.png".to_string(),
            Some("Title".to_string())
        )]
    );
}

/// The preprocessor still has a job to do: a destination that genuinely
/// contains a space needs the angle brackets, and a title alongside it must
/// survive that rewrite.
#[test]
fn a_spaced_destination_still_works_and_keeps_its_title() {
    let images = collect_images(&parse_blocks("![a](my file.png \"Title\")\n"));

    assert_eq!(
        images,
        vec![(
            "a".to_string(),
            "my file.png".to_string(),
            Some("Title".to_string())
        )]
    );
}

/// Tight and loose lists differ only by a blank line, so they must not differ
/// in what they report. The tight form used to hoist the image out to a
/// top-level block and discard the item's own text with it.
#[test]
fn a_list_item_image_reports_the_same_tight_or_loose() {
    let tight = parse_blocks("- item ![a](a.png)\n- second item\n");
    let loose = parse_blocks("- item ![a](a.png)\n\n- second item\n");

    assert_eq!(
        collect_images(&tight),
        vec![("a".to_string(), "a.png".to_string(), None)],
        "tight list item image"
    );
    assert_eq!(
        collect_images(&tight),
        collect_images(&loose),
        "a blank line between items must not change what is reported"
    );

    for (label, blocks) in [("tight", &tight), ("loose", &loose)] {
        assert!(
            matches!(blocks.first(), Some(ContentBlock::List { .. })),
            "{label}: the image must stay inside the list, got {:?}",
            blocks.first()
        );
    }
}

/// Text before an image in the same item is part of that item. The image's
/// title used to be parked in the paragraph buffer, overwriting it.
#[test]
fn text_before_an_image_survives_the_image() {
    let blocks = parse_blocks("- item ![a](a.png)\n");
    let ContentBlock::List { items, .. } = &blocks[0] else {
        panic!("expected a list, got {:?}", blocks[0]);
    };

    assert!(
        items[0].content.starts_with("item "),
        "expected the item text to survive, got {:?}",
        items[0].content
    );
}

// ---------------------------------------------------------------------------
// Blockquotes
// ---------------------------------------------------------------------------

/// The highest-impact case: every multi-line blockquote. Body lines were
/// concatenated with no separator, so a GFM alert or Obsidian callout, which
/// takes the first line as its marker and the rest as the body, swallowed the
/// entire body into the title.
#[test]
fn blockquote_body_lines_stay_separable() {
    let blocks = parse_blocks("> [!NOTE] Heads up\n> Some text.\n> More text.\n");
    let ContentBlock::Callout { title, content, .. } = &blocks[0] else {
        panic!("expected a callout, got {:?}", blocks[0]);
    };

    assert_eq!(title.as_deref(), Some("Heads up"));
    assert_eq!(content, "Some text.\nMore text.");

    let mut lines = content.lines();
    assert_eq!(lines.next(), Some("Some text."));
    assert_eq!(lines.next(), Some("More text."));
    assert_eq!(lines.next(), None);
}

/// The stray whitespace-only paragraph that used to be emitted alongside a
/// blockquote, because soft breaks inside the quote landed in the paragraph
/// buffer.
#[test]
fn a_blockquote_emits_no_stray_paragraph() {
    let blocks = parse_blocks("> [!NOTE] Heads up\n> Some text.\n> More text.\n");

    assert_eq!(
        blocks.len(),
        1,
        "expected only the blockquote, got {blocks:?}"
    );
}

/// A nested quote shares its outer quote's buffer, and closing the nested one
/// used to flush and close both. Whatever the outer quote said after it came
/// back as a top-level paragraph, outside any quote.
#[test]
fn the_outer_quote_continues_after_a_nested_quote() {
    let blocks = parse_blocks("> before\n>\n> > nested\n>\n> after\n");
    assert_eq!(
        blocks.len(),
        1,
        "expected only the blockquote, got {blocks:?}"
    );
    let (content, nested) = first_blockquote(&blocks);
    assert_eq!(content, "before\n\nnested\n\nafter");
    let paragraphs: Vec<_> = nested
        .iter()
        .map(|block| match block {
            ContentBlock::Paragraph { content, .. } => content.as_str(),
            other => panic!("expected only paragraphs in the quote, got {other:?}"),
        })
        .collect();
    assert_eq!(paragraphs, ["before", "nested", "after"]);
}

/// A fenced block inside a quote was emitted as a top-level sibling *ahead of*
/// the blockquote, so it rendered above the callout header instead of within
/// the callout.
#[test]
fn a_fenced_block_inside_a_blockquote_stays_inside_it() {
    let blocks = parse_blocks("> [!NOTE] Hi\n> Text.\n>\n> ```rust\n> fn main() {}\n> ```\n");

    assert_eq!(
        blocks.len(),
        1,
        "the code block must not escape the quote, got {blocks:?}"
    );

    let (_, nested) = first_blockquote(&blocks);
    let code = nested
        .iter()
        .find_map(|b| match b {
            ContentBlock::Code {
                language, content, ..
            } => Some((language.clone(), content.clone())),
            _ => None,
        })
        .expect("expected the fenced block nested in the quote");

    assert_eq!(code.0, Some("rust".to_string()));
    assert_eq!(code.1, "fn main() {}");

    // Order matters: the prose introduces the code, so it has to come first.
    assert!(
        matches!(nested.first(), Some(ContentBlock::Paragraph { .. })),
        "expected prose before the code block, got {nested:?}"
    );
}

/// A quote with no code and one line is the ordinary case, and must not have
/// picked up a trailing separator from the paragraph-break handling.
#[test]
fn a_single_line_blockquote_has_no_trailing_whitespace() {
    let blocks = parse_blocks("> Just one line.\n");
    let (content, _) = first_blockquote(&blocks);

    assert_eq!(content, "Just one line.");
}

// ---------------------------------------------------------------------------
// Inline elements inside a blockquote (Epistates/turbovault#68)
// ---------------------------------------------------------------------------

/// A blockquote is rebuilt from raw text and re-parsed, and that pass used to
/// see only the alt or label, so every destination inside a quote was lost.
///
/// 1.6.0 flattened these the same way, but also hoisted a copy of the image out
/// of the quote as a top-level sibling, so a consumer scanning top-level blocks
/// still found a source. 2.0.0 correctly stopped hoisting, which is what made
/// the loss visible.
#[test]
fn a_blockquote_image_keeps_its_source() {
    let images = collect_images(&parse_blocks("> ![a](a.png)\n"));

    assert_eq!(
        images,
        vec![("a".to_string(), "a.png".to_string(), None)],
        "an image in a quote must keep its source"
    );
}

#[test]
fn a_blockquote_link_keeps_its_destination() {
    let blocks = parse_blocks("> [link](https://example.com)\n");
    let (_, nested) = first_blockquote(&blocks);

    let ContentBlock::Paragraph { inline, .. } = &nested[0] else {
        panic!("expected a paragraph in the quote, got {:?}", nested[0]);
    };
    let link = inline
        .iter()
        .find_map(|e| match e {
            InlineElement::Link { text, url, .. } => Some((text.clone(), url.clone())),
            _ => None,
        })
        .expect("expected a link, not flattened text");

    assert_eq!(
        link,
        ("link".to_string(), "https://example.com".to_string())
    );
}

/// The title has to survive the round trip through raw text too.
#[test]
fn a_blockquote_image_keeps_its_title() {
    let images = collect_images(&parse_blocks("> ![a](a.png \"Title\")\n"));

    assert_eq!(
        images,
        vec![(
            "a".to_string(),
            "a.png".to_string(),
            Some("Title".to_string())
        )]
    );
}

/// A destination with a space is not a link at all to a strict parser, so
/// rebuilding it bare would come back as literal text.
#[test]
fn a_blockquote_image_survives_a_spaced_destination() {
    let images = collect_images(&parse_blocks("> ![a](my file.png)\n"));

    assert_eq!(
        images,
        vec![("a".to_string(), "my file.png".to_string(), None)]
    );
}

/// The badge row case, inside a quote: the image and its wrapping link each
/// keep their own destination.
#[test]
fn a_blockquote_linked_image_keeps_both_destinations() {
    let blocks = parse_blocks("> [![badge](b.png)](https://ci.example)\n");
    let (_, nested) = first_blockquote(&blocks);

    let ContentBlock::Paragraph { inline, .. } = &nested[0] else {
        panic!("expected a paragraph, got {:?}", nested[0]);
    };
    let image = inline.iter().find_map(|e| match e {
        InlineElement::Image { src, .. } => Some(src.as_str()),
        _ => None,
    });
    let link = inline.iter().find_map(|e| match e {
        InlineElement::Link { url, .. } => Some(url.as_str()),
        _ => None,
    });

    assert_eq!(image, Some("b.png"));
    assert_eq!(link, Some("https://ci.example"));
}

/// Prose, inline code, a link and an image in one quoted line. Inline code
/// already round-tripped; this pins that the new handling did not disturb it.
#[test]
fn a_blockquote_keeps_mixed_inline_elements_together() {
    let blocks = parse_blocks("> text with `code` and [a](u) and ![i](s)\n");
    let (content, nested) = first_blockquote(&blocks);

    assert_eq!(content, "text with `code` and [a](u) and ![i](s)");

    let ContentBlock::Paragraph { inline, .. } = &nested[0] else {
        panic!("expected a paragraph, got {:?}", nested[0]);
    };
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Code { value } if value == "code")),
        "inline code must still round-trip, got {inline:?}"
    );
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Link { url, .. } if url == "u")),
        "link must survive, got {inline:?}"
    );
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Image { src, .. } if src == "s")),
        "image must survive, got {inline:?}"
    );
}

// ---------------------------------------------------------------------------
// Images in headings
// ---------------------------------------------------------------------------
//
// The fourth item on <https://github.com/Epistates/turbovault/issues/68>.
// `TagEnd::Image` routed to the inline buffer only when `in_paragraph` or
// `item_depth >= 1` held, and a heading sets neither, so the image fell through
// to the block arm and was pushed as a top-level `ContentBlock::Image` ahead of
// its own heading. Meanwhile the alt had already gone into `heading_buffer`,
// which left the image reporting an empty alt and the heading reading the alt
// as if it were prose. This predates 2.0.0.

/// The heading keeps its own text and the image keeps its alt.
#[test]
fn an_image_in_a_heading_keeps_its_alt() {
    let blocks = parse_blocks("# Title ![h](h.png)");
    assert_eq!(
        collect_images(&blocks),
        vec![("h".to_string(), "h.png".to_string(), None)]
    );
    let ContentBlock::Heading { content, .. } = &blocks[0] else {
        panic!("expected a heading first, got {blocks:?}");
    };
    assert!(
        !content.contains("Title h"),
        "the alt leaked into the heading text: {content:?}"
    );
}

/// The image used to be emitted as a sibling block before its own heading, so a
/// document outline saw an image where it expected the first heading.
#[test]
fn an_image_in_a_heading_is_not_hoisted_out_of_it() {
    let blocks = parse_blocks("# Title ![h](h.png)");
    assert!(
        matches!(blocks[0], ContentBlock::Heading { .. }),
        "the heading must come first, got {blocks:?}"
    );
    assert!(
        !blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. })),
        "the image was hoisted to the top level: {blocks:?}"
    );
}

/// Text on both sides of the image has to survive, the same way it does when a
/// paragraph carries an image partway through.
#[test]
fn a_heading_keeps_the_text_around_its_image() {
    let blocks = parse_blocks("## A ![x](x.png) B\n");
    let ContentBlock::Heading {
        content, inline, ..
    } = &blocks[0]
    else {
        panic!("expected a heading, got {blocks:?}");
    };
    assert!(
        content.starts_with("A ") && content.ends_with(" B"),
        "surrounding text lost: {content:?}"
    );
    assert!(
        inline.iter().any(
            |e| matches!(e, InlineElement::Image { alt, src, .. } if alt == "x" && src == "x.png")
        ),
        "the image is missing from the heading's inline elements: {inline:?}"
    );
}

/// A linked image in a heading, which is the badge shape one level up. Both the
/// image and its wrapping link have to reach the heading.
#[test]
fn a_linked_image_in_a_heading_keeps_both_destinations() {
    let blocks = parse_blocks("# T [![b](b.png)](http://c)\n");
    let ContentBlock::Heading { inline, .. } = &blocks[0] else {
        panic!("expected a heading, got {blocks:?}");
    };
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Image { src, .. } if src == "b.png")),
        "image destination lost: {inline:?}"
    );
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Link { url, .. } if url == "http://c")),
        "link destination lost: {inline:?}"
    );
}

// ---------------------------------------------------------------------------
// A heading's text is text, not markup
// <https://github.com/Epistates/turbovault/issues/78>
// ---------------------------------------------------------------------------
//
// #74 gave headings their own inline sink so an image stopped being hoisted out
// of one, but that sink also collects the source spelling a paragraph needs in
// order to be re-serialized, and a heading is never re-serialized. So the whole
// `![alt](src)` landed in the heading's own text and in the slug built from it.
// A heading's content is a label: it is what an outline prints and what an
// anchor is cut from, so an image contributes what it renders as, which is
// nothing, and a link contributes its label.

/// The reported case. `# Title ![a](a.png)` is a title with a badge in it, and
/// the title is `Title`.
#[test]
fn an_image_in_a_heading_contributes_nothing_to_the_heading_text() {
    let blocks = parse_blocks("# Title ![a](a.png)\n");
    let ContentBlock::Heading {
        content, anchor, ..
    } = &blocks[0]
    else {
        panic!("expected a heading, got {blocks:?}");
    };
    assert_eq!(content, "Title");
    assert_eq!(anchor.as_deref(), Some("title"));
}

/// A link renders as its label, so that is what it contributes. The
/// destination never belonged in the text and least of all in the slug.
#[test]
fn a_link_in_a_heading_contributes_its_label_and_not_its_destination() {
    let blocks = parse_blocks("# Title [a](https://example.com/x)\n");
    let ContentBlock::Heading {
        content, anchor, ..
    } = &blocks[0]
    else {
        panic!("expected a heading, got {blocks:?}");
    };
    assert_eq!(content, "Title a");
    assert_eq!(anchor.as_deref(), Some("title-a"));
}

/// A linked image is a link whose label is an image, so it contributes the
/// image's contribution: nothing. This is the badge-in-a-title shape.
#[test]
fn a_linked_image_in_a_heading_contributes_nothing_to_the_heading_text() {
    let blocks = parse_blocks("# Title [![b](b.png)](http://c)\n");
    let ContentBlock::Heading {
        content, anchor, ..
    } = &blocks[0]
    else {
        panic!("expected a heading, got {blocks:?}");
    };
    assert_eq!(content, "Title");
    assert_eq!(anchor.as_deref(), Some("title"));
}

/// Dropping the image leaves the spaces that were on either side of it, and two
/// of them in an outline is a visible wart, so the text is normalized the same
/// way the slug already was.
#[test]
fn a_heading_does_not_keep_the_gap_left_by_a_dropped_image() {
    let blocks = parse_blocks("## A ![x](x.png) B\n");
    let ContentBlock::Heading {
        content, anchor, ..
    } = &blocks[0]
    else {
        panic!("expected a heading, got {blocks:?}");
    };
    assert_eq!(content, "A B");
    assert_eq!(anchor.as_deref(), Some("a-b"));
}

/// Dropping the markup must not drop the element. The inline list is what a
/// renderer draws the heading from, and it still has to carry the image.
#[test]
fn a_heading_that_drops_image_markup_still_reports_the_image() {
    let blocks = parse_blocks("# Title ![a](a.png)\n");
    let ContentBlock::Heading { inline, .. } = &blocks[0] else {
        panic!("expected a heading, got {blocks:?}");
    };
    assert!(
        inline.iter().any(
            |e| matches!(e, InlineElement::Image { alt, src, .. } if alt == "a" && src == "a.png")
        ),
        "the image is missing from the heading's inline elements: {inline:?}"
    );
}

/// A banner heading is all image and no text. Emitting a heading only when it
/// had text was safe while the markup counted as text, and once it stops
/// counting that rule would delete the block outright.
#[test]
fn a_heading_that_is_only_an_image_is_still_reported() {
    let blocks = parse_blocks("# ![a](a.png)\n");
    let ContentBlock::Heading {
        level,
        content,
        inline,
        anchor,
    } = &blocks[0]
    else {
        panic!("expected a heading, got {blocks:?}");
    };
    assert_eq!(*level, 1);
    assert_eq!(content, "");
    assert!(
        anchor.is_none(),
        "a heading with no text has no slug to offer, got {anchor:?}"
    );
    assert!(
        inline
            .iter()
            .any(|e| matches!(e, InlineElement::Image { src, .. } if src == "a.png")),
        "the image is missing from the heading: {inline:?}"
    );
}

/// A paragraph is re-serialized by its consumers, so it keeps the source
/// spelling. Only the heading changes.
#[test]
fn a_paragraph_still_keeps_the_source_spelling_of_its_image() {
    let blocks = parse_blocks("Text with ![a](a.png) in it.\n");
    let ContentBlock::Paragraph { content, .. } = &blocks[0] else {
        panic!("expected a paragraph, got {blocks:?}");
    };
    assert_eq!(content, "Text with ![a](a.png) in it.");
}
