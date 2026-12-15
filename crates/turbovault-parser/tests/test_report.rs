//! Cross-view contracts for the parser, report and automatic edit spans.
use turbovault_parser::*;

#[test]
fn report_binds_sections_destinations_and_editor_positions_to_source() {
    let text = "\u{feff}---\r\ntags: [demo]\r\n---\r\n# [[Old|Alias]]\r\n😀 [[A]]\r\n\r\n## Child {#here}\r\n[![a](img.png)](Note.md#Part)\r\n\r\n[read][r]\r\n\r\n[r]: <My Note.md>\r\n\r\n# Next\r\n";
    let report = ParseReport::parse(text);
    assert_eq!(report.sections.len(), 3);
    assert_eq!(report.sections[1].parent, Some(0));
    assert_eq!(
        report
            .section_at(text.find("img").unwrap())
            .unwrap()
            .heading,
        1
    );
    assert!(report.section_text(0).unwrap().ends_with("\r\n\r\n"));
    assert_eq!(
        report.utf16_position(text.find("[[A").unwrap()),
        Some((4, 3))
    );
    assert_eq!(report.utf16_position(text.find('😀').unwrap() + 1), None);
    assert_eq!(report.utf16_position(usize::MAX), None);
    assert_eq!(report.parsed.headings[0].anchor.as_deref(), Some("alias"));
    assert_eq!(report.parsed.headings[1].anchor.as_deref(), Some("here"));
    let mut map = DestinationMap::new(text);
    let paths: Vec<_> = report
        .links()
        .into_iter()
        .map(|l| &text[map.locate(l).unwrap().path])
        .collect();
    assert_eq!(paths, ["Old", "A", "Note.md", "img.png", "My Note.md"]);
}

#[test]
fn hidden_regions_are_neither_links_nor_tasks() {
    let text = "%%\n# Omitted\n- [ ] secret [[X]] #no\n%%\n\nSee <span>[[X]]</span> <!-- [[X]] --> $[[X]]$ \\[[X]] and [[A]].\n\n`%%` #yes";
    let p = ParseReport::parse(text);
    assert_eq!(p.comments.len(), 1);
    assert!(!to_plain_text(text).contains("secret"));
    assert_eq!(p.parsed.tags.len(), 1);
    assert!(p.parsed.headings.is_empty() && p.parsed.tasks.is_empty());
    assert_eq!(p.links().len(), 1);
    assert_eq!(p.links()[0].target, "A");
    assert_eq!(parse_wikilinks("%% aside %% [[Live]]")[0].target, "Live");
    assert_eq!(parse_wikilinks("%% unmatched [[Live]]")[0].target, "Live");
}

#[test]
fn checkbox_and_metadata_classification_do_not_depend_on_the_view() {
    let text = "- [a] Ship\n- [ ] Show `📅 2030-01-01`\n- [ ] Read [#tag](P.md) 📅 2030-12-01\n- [ ]\n\n[a]: A.md";
    let p = ParsedContent::parse(text);
    assert_eq!(p.tasks.len(), 4);
    assert_eq!(p.link_count(), 1);
    assert_eq!(internal_links(text).len(), 1);
    assert_eq!(parse_markdown_links(text)[0].target, "P.md");
    assert!(p.tasks[1].due_date.is_none());
    assert!(p.tasks[2].tags.is_empty());
    assert!(p.tasks[2].due_date.is_some());
    assert_eq!(p.tasks[2].content, "Read #tag");
}

#[test]
fn ids_are_attached_to_real_blocks_and_duplicates_are_diagnosed() {
    let text = "Alpha ^one\n\n> quote\n\n^two\n\n```\nexample ^three\n```\n\nBeta ^one";
    let p = ParseReport::parse(text);
    assert_eq!(p.blocks.len(), 3);
    assert_eq!(p.blocks_named("one").count(), 2);
    assert_eq!(p.blocks_named("three").count(), 0);
    assert_eq!(p.blocks[1].type_, "quote");
    assert_eq!(p.blocks[1].content, "> quote");
    assert_eq!(p.diagnostics[0].code, "duplicate_block_id");
    for block in &p.blocks {
        let pos = block.position;
        assert_eq!(&text[pos.offset..pos.offset + pos.length], block.content);
    }
}

#[test]
fn properties_only_index_values() {
    for s in [
        "---\n'[[key]]': '[[V]]' # [[comment]]\n---\n",
        "+++\n[[items]]\nrefs = ['[[V]]']# [[comment]]\n+++\n",
    ] {
        let p = ParsedContent::parse(s);
        assert_eq!(p.link_count(), 1);
        assert_eq!(p.wikilinks[0].target, "V");
    }
    assert_eq!(
        ParsedContent::parse("---\nkey: '[[V]](2020)'\n---").link_count(),
        1
    );
    assert_eq!(
        parse_embeds("---\nx: '![x](asset.png)'\n---")[0].target,
        "asset.png"
    );
    for text in [
        "---\nkey: [\n---\nBody".to_owned(),
        format!("+++\n{}key = 1\n+++", "t.".repeat(70)),
        format!(
            "---\n{}---",
            (0..70)
                .map(|n| format!("{}k:\n", " ".repeat(n)))
                .collect::<String>()
        ),
    ] {
        assert_eq!(
            ParseReport::parse(&text).diagnostics[0].code,
            "invalid_properties"
        );
    }
}

#[test]
fn reader_text_and_citations_respect_containers() {
    let text = "# Citations\r\r```\r[demo](fake)\r```\r\r[1] [Paper](https://example.org/a(b))";
    let citations = parse_citations(text);
    assert_eq!(citations.len(), 1);
    assert_eq!(citations[0].index, Some(1));
    assert_eq!(citations[0].url, "https://example.org/a(b)");
    assert_eq!(to_plain_text("[![moon](img.png)](p.md)"), "moon");
    assert_eq!(to_plain_text("==visible=="), "visible");
    assert_eq!(to_plain_text("`==literal==`"), "==literal==");
    assert!(to_plain_text("Note[^1]\n\n[^1]: Evidence").contains("Evidence"));
    assert!(
        to_plain_text("[DETAILS_BLOCK_0]\n\n<details>Body</details>").contains("[DETAILS_BLOCK_0]")
    );
    let blocks = parse_blocks("<details>Body</details>\n\n```\nX\n```");
    assert!(matches!(
        blocks.last(),
        Some(ContentBlock::Code { start_line: 3, .. })
    ));
}

#[test]
fn callout_bodies_have_a_budget_and_remain_available_lazily() {
    let text = (1..=160)
        .map(|n| format!("{}[!tip|aside]- {n}\n", "> ".repeat(n)))
        .collect::<String>();
    let p = parse_callouts_full(&text);
    let omitted = p.iter().find(|c| c.body_omitted).unwrap();
    assert!(callout_body(&text, omitted).unwrap().contains("[!tip"));
    assert_eq!(p[0].initially_expanded, Some(false));
    assert_eq!(p[0].metadata.as_deref(), Some("aside"));
    assert!(p.iter().map(|c| c.content.len()).sum::<usize>() <= (text.len() * 8).max(256 * 1024));
}

#[test]
fn embed_parameters_and_canvas_backgrounds_are_references() {
    let p = ParseReport::parse("![[image.png|640x480]] ![[book.pdf#page=5]]");
    let views: Vec<_> = p.embeds().collect();
    assert_eq!((views[0].width, views[0].height), (Some(640), Some(480)));
    assert_eq!(views[1].page, Some(5));
    let board = parse_canvas(r#"{"nodes":[{"type":"group","background":"a.png","x":1,"y":2,"height":5,"width":5,"id":"g"}],"edges":[{"id":"e","fromNode":"g","toNode":"e"}]}"#).unwrap();
    assert!(matches!(
        board.references()[0],
        CanvasReference::Background { .. }
    ));
    assert_eq!(board.problems().len(), 1);
}

#[test]
fn property_links_keep_both_destinations_of_a_linked_image() {
    let text = "---\ncover: '[![photo](pic.jpg)](Info.md)'\n---\n";
    let report = ParseReport::parse(text);
    assert_eq!(report.parsed.embeds[0].target, "pic.jpg");
    assert_eq!(report.parsed.markdown_links[0].target, "Info.md");
    assert_eq!(
        report.parsed.markdown_links[0].display_text.as_deref(),
        Some("photo")
    );
}

#[test]
fn comments_after_an_html_comment_are_filtered_in_fallback_text() {
    let note = "<!-- %% literal %% --> visible%% hidden %%";
    assert_eq!(visible_body(note), "<!-- %% literal %% --> visible");
    let multi = "<!--\n%% literal %%\n--> visible%% hidden %%";
    assert_eq!(visible_body(multi), "<!--\n%% literal %%\n--> visible");
    assert_eq!(
        comment_ranges(note),
        vec![note.find("%% hidden").unwrap()..note.len()]
    );
}

#[test]
fn yaml_edit_preserves_nested_styles_and_comments() {
    let note = "\u{feff}---\r\néquipe:\r\n  - {a/b: 'Ana', title: \"T\"} # keep me\r\nratio: 1.10\r\n---\r\n# Body";
    let target = serde_json::json!({"équipe":[{"a/b":"O'Brien","title":"New"}],"ratio":1.1});
    let spans = yaml_scalars(note).unwrap();
    assert_eq!(spans[0].pointer, "/équipe/0/a~1b");
    assert_eq!(&note[spans[0].range.clone()], "'Ana'");
    assert_eq!(
        rewrite_yaml_scalars(note, &target).unwrap(),
        note.replace("Ana", "O''Brien").replace("\"T\"", "\"New\"")
    );
    assert!(rewrite_yaml_scalars(note, &serde_json::json!({})).is_none());
}

#[test]
fn fields_and_cursor_positions_follow_visible_source() {
    let note = "---\nx: 'a:: b'\n---\n😀 [name:: [[A]]] (name:: second)\nTotal cost:: 4\n%% [gone:: 1] %% `[demo:: 2]`\n";
    let p = ParseReport::parse(note);
    assert_eq!(p.fields.len(), 3, "{:?}", p.fields);
    assert_eq!(p.fields[0].value, "[[A]]");
    assert!(p.fields[1].hidden_key);
    assert_eq!(p.fields[2].name, "Total cost");
    assert_eq!(p.byte_offset(3, 1), None);
    assert_eq!(p.byte_offset(3, 3), Some(p.fields[0].range.start));
    assert_eq!(p.byte_offset(usize::MAX, 2), None);
}

#[test]
fn text_sink_matches_tree_on_nested_blocks() {
    let s = "# Heading\n\n- list\n  - nested\n\n> hello\n\n---\n\n[link](file.md)";
    let mut text = String::new();
    visit_plain_text(s, |part| text.push_str(part));
    let expected = parse_blocks(s)
        .iter()
        .map(ContentBlock::to_plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(text, expected);
}

#[test]
fn editor_changes_match_fresh_positions_and_reject_stale_edits() {
    let mut doc = EditorDocument::new("α\r😀\r\nz\n".to_owned());
    assert_eq!(doc.replace(0, (1, 1)..(1, 2), "x"), None);
    assert_eq!(doc.replace(0, (1, 0)..(1, 0), "\n"), Some(1));
    assert_eq!(doc.replace(0, (1, 0)..(1, 2), "oops"), None);
    assert_eq!(doc.source(), "α\r\n😀\r\nz\n");
    for (a, b, text) in [
        ((0, 1), (1, 2), "b\n\nx"),
        ((1, 0), (3, 1), "😀\r"),
        ((0, 0), (1, 0), "# New\n"),
        ((0, 0), (0, 0), ""),
    ] {
        doc.replace(doc.version(), a..b, text).unwrap();
        let report = doc.report();
        for line in 0..8 {
            for column in 0..8 {
                assert_eq!(
                    doc.byte_offset(line, column),
                    report.byte_offset(line, column),
                    "{:?}",
                    doc.source()
                );
            }
        }
    }
}

#[test]
fn masked_comments_cannot_create_editable_wiki_spans() {
    for source in ["[[%%> [!note] %%]]", "![[before %% [text] %% after]]"] {
        assert!(internal_links(source).is_empty());
    }
}
