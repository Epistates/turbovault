//! The block parser and `to_plain_text`, which the search index, similarity,
//! quality scoring and export render every note through. What comes out is
//! what a search can find, so each test here is a word that used to go
//! missing, come out glued to its neighbour, or come out twice.

use turbovault_parser::{ContentBlock, InlineElement, parse_blocks, to_plain_text};

fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect()
}

/// The `url` of every link in the paragraphs of `blocks`.
fn link_urls(blocks: &[ContentBlock]) -> Vec<String> {
    let mut urls = Vec::new();
    for block in blocks {
        if let ContentBlock::Paragraph { inline, .. } = block {
            for element in inline {
                if let InlineElement::Link { url, .. } = element {
                    urls.push(url.clone());
                }
            }
        }
    }
    urls
}

/// An item with a sub-list used to render as its own text run straight into
/// the sub-list's, then the sub-list's text again on its own line:
/// `Buy milkfrom the store\nfrom the store`. `milk` was no longer a word,
/// and the sub-list counted twice (three times one level deeper).
#[test]
fn a_nested_list_renders_each_word_once_and_whole() {
    let plain = to_plain_text("- Buy milk\n  - from the store\n");
    assert_eq!(plain, "Buy milk\nfrom the store");

    let plain = to_plain_text("- one\n  - two\n    - three\n  - four\n- five\n");
    assert_eq!(plain, "one\ntwo\nthree\nfour\nfive");

    let plain = to_plain_text("1. Step\n\n   Detail of the step.\n\n   - a sub point\n\n2. Next\n");
    assert_eq!(
        words(&plain),
        [
            "Step", "Detail", "of", "the", "step", "a", "sub", "point", "Next"
        ]
    );
}

/// The same inside a quote, and for a quote or a code block inside an item.
#[test]
fn a_nested_list_in_a_quote_renders_once() {
    let plain = to_plain_text("> - Buy milk\n>   - from the store\n");
    assert_eq!(words(&plain), ["Buy", "milk", "from", "the", "store"]);

    let plain = to_plain_text("- item\n\n  > quoted in the item\n\n  ```\n  code\n  ```\n");
    assert_eq!(
        words(&plain),
        ["item", "quoted", "in", "the", "item", "code"]
    );
}

/// The parser still copies a nested item's links up to its parent, so a
/// consumer can find every link under an item. Rendering no longer reads
/// them as the parent's text.
#[test]
fn a_parent_item_still_carries_its_nested_links() {
    let blocks = parse_blocks("- parent [a](a.md)\n  - child [b](b.md)\n");
    let ContentBlock::List { items, .. } = &blocks[0] else {
        panic!("expected a list, got {blocks:?}");
    };
    let urls: Vec<&str> = items[0]
        .inline
        .iter()
        .filter_map(|element| match element {
            InlineElement::Link { url, .. } => Some(url.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(urls, ["a.md", "b.md"]);
    assert_eq!(items[0].to_plain_text(), "parent a\nchild b");
}

/// `<details>` blocks are lifted out of the text before it is parsed. One
/// inside a code block is code, and used to be lifted out of it, leaving
/// the placeholder `[DETAILS_BLOCK_0]` as the block's content.
#[test]
fn a_details_tag_in_a_code_block_is_code() {
    let blocks = parse_blocks("```html\n<details><summary>More</summary>hidden</details>\n```\n");
    let ContentBlock::Code { content, .. } = &blocks[0] else {
        panic!("expected a code block, got {blocks:?}");
    };
    assert_eq!(content, "<details><summary>More</summary>hidden</details>");

    let blocks = parse_blocks("Like this:\n\n    <details>\n    hidden\n    </details>\n");
    assert!(
        matches!(&blocks[1], ContentBlock::Code { content, .. } if content.contains("hidden")),
        "{blocks:?}"
    );
}

/// The same for inline code, which used to render as
/// `Use [DETAILS_BLOCK_0] tags.`
#[test]
fn a_details_tag_in_inline_code_is_code() {
    let plain = to_plain_text("Use `<details>` and `</details>` tags.\n");
    assert_eq!(plain, "Use <details> and </details> tags.");
}

/// A real block beside the code is still a block.
#[test]
fn a_details_block_beside_code_is_still_a_block() {
    let blocks = parse_blocks(
        "`<details>` opens one.\n\n<details>\n<summary>Real</summary>\n\nBody.\n\n</details>\n",
    );
    assert!(
        matches!(&blocks[1], ContentBlock::Details { summary, .. } if summary == "Real"),
        "{blocks:?}"
    );
}

/// A closing tag closes the nearest block still open, so a block inside a
/// block is inside it. The first closing tag used to close the outermost
/// block, which cut it short and left the rest outside.
#[test]
fn a_details_block_nests_in_another() {
    let blocks = parse_blocks(
        "<details>\n<summary>Outer</summary>\n\nBefore.\n\n<details>\n<summary>Inner</summary>\n\nInside.\n\n</details>\n\nAfter.\n\n</details>\n\nOutside.\n",
    );
    let [
        ContentBlock::Details {
            summary,
            blocks: outer,
            ..
        },
        ContentBlock::Paragraph { content, .. },
    ] = blocks.as_slice()
    else {
        panic!("expected a details block and a paragraph, got {blocks:?}");
    };
    assert_eq!(summary, "Outer");
    assert_eq!(content, "Outside.");
    assert!(
        matches!(&outer[1], ContentBlock::Details { summary, .. } if summary == "Inner"),
        "{outer:?}"
    );
}

/// A block written in the middle of a line is still a block, and the text
/// either side of it is still text. The marker that stands in for a block
/// while the rest is parsed used to stay in that text.
#[test]
fn a_details_block_in_the_middle_of_a_line_is_a_block() {
    assert_eq!(
        to_plain_text("before <details><summary>S</summary>hidden</details> after\n"),
        "before\nS\nhidden\nafter"
    );
    assert_eq!(
        to_plain_text(
            "<details><summary>O</summary>a <details><summary>I</summary>b</details> c</details>"
        ),
        "O\na\nI\nb\nc"
    );
}

/// An opening tag that is never closed opens nothing: its summary and the
/// text after it are still text of the note.
#[test]
fn an_unclosed_details_tag_keeps_the_text_after_it() {
    let plain = to_plain_text("<details>\n<summary>Never closed</summary>\n\nStill here.\n");
    assert_eq!(words(&plain), ["Never", "closed", "Still", "here"]);
}

/// A note name with parentheses is an ordinary link target. The link used
/// to come back cut at the first `)`, as `wikilink:Meeting (2024`.
#[test]
fn a_wikilink_with_parentheses_keeps_its_target() {
    let source = "See [[Meeting (2024)]] and [[Note (draft)|the draft]].\n";
    assert_eq!(
        link_urls(&parse_blocks(source)),
        ["wikilink:Meeting (2024)", "wikilink:Note (draft)"]
    );
    assert_eq!(to_plain_text(source), "See Meeting (2024) and the draft.");

    // An unpaired parenthesis, and a name with angle brackets.
    let source = "[[Smile :)]] and [[a <b> c]]\n";
    assert_eq!(
        link_urls(&parse_blocks(source)),
        ["wikilink:Smile :)", "wikilink:a <b> c"]
    );
}

/// The same in a quote, whose text is written back out and parsed again.
#[test]
fn a_wikilink_with_parentheses_survives_a_quote() {
    let source = "> See [[Meeting (2024)]] and [[Plain]].\n";
    let blocks = parse_blocks(source);
    let ContentBlock::Blockquote { blocks: inner, .. } = &blocks[0] else {
        panic!("expected a quote, got {blocks:?}");
    };
    assert_eq!(
        link_urls(inner),
        ["wikilink:Meeting (2024)", "wikilink:Plain"]
    );
    assert_eq!(to_plain_text(source), "See Meeting (2024) and Plain.");
}

/// A Markdown link whose destination has a space and parentheses is taken
/// whole too.
#[test]
fn a_spaced_destination_with_parentheses_is_one_destination() {
    let blocks = parse_blocks("[report](Reports/Q3 (final).md)\n");
    assert_eq!(link_urls(&blocks), ["Reports/Q3 (final).md"]);
}

/// In a table Obsidian writes the alias pipe escaped, `[[Note\|Alias]]`.
/// The block parser used to turn that into `[Alias](wikilink:Note\)`, which
/// is no link, and the cell held that markup.
#[test]
fn a_table_cell_wikilink_with_an_alias_renders_as_its_alias() {
    let source = "| Area | Link |\n|---|---|\n| MCP | [[turbomcp\\|TurboMCP]] |\n";
    assert_eq!(to_plain_text(source), "Area\tLink\nMCP\tTurboMCP");

    // The blocks keep the cell's Markdown, with the link as a link.
    let blocks = parse_blocks(source);
    let ContentBlock::Table { rows, .. } = &blocks[0] else {
        panic!("expected a table, got {blocks:?}");
    };
    assert_eq!(rows[0][1], "[TurboMCP](wikilink:turbomcp)");
}

/// A table renders as the text of its cells: no backticks, no link syntax.
#[test]
fn a_table_renders_as_the_text_of_its_cells() {
    let source = "| Command | Docs |\n|---|---|\n| `ls -la` | [the **manual**](man.md) and ![icon](i.png) |\n| ~~old~~ *new* | [[Note]] |\n";
    assert_eq!(
        to_plain_text(source),
        "Command\tDocs\nls -la\tthe manual and icon\nold new\tNote"
    );
    // In a quote and in a list item too.
    assert_eq!(
        to_plain_text("> | a |\n> |---|\n> | `b` [c](c.md) |\n"),
        "a\nb c"
    );
    assert_eq!(
        to_plain_text("- item\n\n  | a |\n  |---|\n  | `b` |\n"),
        "item\na\nb"
    );
}

/// A table in a list item is one of the item's blocks. It used to land
/// ahead of the list, and when it sat right under the item's text, that
/// text was lost.
#[test]
fn a_table_in_a_list_item_stays_in_the_item() {
    for source in [
        "- item\n  | a |\n  |---|\n  | b |\n- next\n",
        "- item\n\n  | a |\n  |---|\n  | b |\n\n- next\n",
    ] {
        let blocks = parse_blocks(source);
        let [ContentBlock::List { items, .. }] = blocks.as_slice() else {
            panic!("expected one list, got {blocks:?}");
        };
        assert_eq!(items[0].content, "item", "{source:?}");
        assert!(
            matches!(items[0].blocks.as_slice(), [ContentBlock::Table { .. }]),
            "{source:?}: {:?}",
            items[0].blocks
        );
        assert_eq!(to_plain_text(source), "item\na\nb\nnext", "{source:?}");
    }
}

/// Text inside a block-level HTML element is text of the note. The block
/// used to be dropped whole, so the note could not be found by it.
#[test]
fn text_in_an_html_block_is_text() {
    let source = "<div align=\"center\">Quarterly roadmap</div>\n\nBody.\n";
    assert_eq!(to_plain_text(source), "Quarterly roadmap\nBody.");

    // The block is a paragraph that keeps its HTML as its source.
    let blocks = parse_blocks(source);
    assert_eq!(
        blocks[0],
        ContentBlock::Paragraph {
            content: "<div align=\"center\">Quarterly roadmap</div>".to_string(),
            inline: vec![InlineElement::Text {
                value: "Quarterly roadmap".to_string()
            }],
        }
    );
}

/// Tags stand between words, and what a reader never sees is not text.
#[test]
fn an_html_block_renders_as_what_a_reader_sees() {
    let source = "<table>\n<tr><td>one</td><td>two</td></tr>\n</table>\n\n<!-- a comment -->\n\n<style>\np { color: red; }\n</style>\n\n<script>\nlet hidden = 1;\n</script>\n\n<p\n  class=\"x\">three</p>\n";
    assert_eq!(to_plain_text(source), "one two\nthree");
    // A block with nothing to read is no block, as before.
    assert_eq!(parse_blocks("<!-- note to self -->\n\n<br>\n"), []);
}

/// An HTML block keeps its place in a list item and in a quote.
#[test]
fn an_html_block_stays_where_it_was_written() {
    let plain = to_plain_text("- before\n\n  <div>inside the item</div>\n\n- after\n");
    assert_eq!(plain, "before\ninside the item\nafter");

    let blocks = parse_blocks("> quoted\n>\n> <div>inside the quote</div>\n\nOutside.\n");
    let ContentBlock::Blockquote { blocks: inner, .. } = &blocks[0] else {
        panic!("expected a quote, got {blocks:?}");
    };
    assert_eq!(inner.len(), 2, "{inner:?}");
    assert_eq!(inner[1].to_plain_text(), "inside the quote");
}

/// An image in a table cell belongs to the cell. It used to be hoisted out
/// as a block of its own ahead of the table, leaving the cell empty.
#[test]
fn an_image_in_a_table_cell_stays_in_the_table() {
    let blocks = parse_blocks("| Logo | Name |\n|---|---|\n| ![logo](l.png) | Acme |\n");
    let [ContentBlock::Table { rows, .. }] = blocks.as_slice() else {
        panic!("expected one table, got {blocks:?}");
    };
    assert_eq!(rows[0], ["![logo](l.png)", "Acme"]);

    // In a quote as well, where the table is written out and parsed again.
    let blocks = parse_blocks("> | Logo |\n> |---|\n> | ![logo](l.png) |\n");
    let ContentBlock::Blockquote { blocks: inner, .. } = &blocks[0] else {
        panic!("expected a quote, got {blocks:?}");
    };
    let [ContentBlock::Table { rows, .. }] = inner.as_slice() else {
        panic!("expected one table in the quote, got {inner:?}");
    };
    assert_eq!(rows[0], ["![logo](l.png)"]);
}
