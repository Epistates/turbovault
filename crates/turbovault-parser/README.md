# turbovault-parser

[![Crates.io](https://img.shields.io/crates/v/turbovault-parser.svg)](https://crates.io/crates/turbovault-parser)
[![Docs.rs](https://docs.rs/turbovault-parser/badge.svg)](https://docs.rs/turbovault-parser)
[![License](https://img.shields.io/crates/l/turbovault-parser.svg)](https://github.com/epistates/turbovault/blob/main/LICENSE)

An Obsidian Flavored Markdown parser, and a JSON Canvas 1.0 reader and writer, for [TurboVault](https://github.com/epistates/turbovault).

The parser uses pulldown-cmark to identify code, links and structure. It excludes literal regions from automatic edits and records positions against the full source, including frontmatter and any byte order mark.

## What it reads

- **Wikilinks and embeds**: `[[Note]]`, `[[Note|alias]]`, `[[Note#Heading]]`, `[[Note#^block]]`, `![[image.png]]`, and the table-escaped `[[Note\|alias]]`. A Markdown-style embed of a file in the vault, `![alt](Note.md)`, is an embed too.
- **Markdown links**: inline (`[x](My%20Note.md)`, `[x](<My Note.md>)`), reference-style (`[x][ref]`, `[ref][]`, `[ref]` with `[ref]: target`), with destinations percent-decoded. Footnotes are footnotes, not links, and an email autolink is external.
- **Frontmatter** as YAML between `---` lines, TOML between `+++` lines, or JSON between `;;;` lines, at the start of the document only, bounded in size and depth; wikilinks and Markdown links in property values count as links, and those in comments do not. `frontmatter_block` reports where the block is and its `FrontmatterFormat`.
- **Multi-flavor dialects**: `MarkdownDialect` (`CommonMark`, `Gfm`, `Obsidian`, `Pandoc`, `Extended`, `Custom(DialectFeatures)`) selects exact syntax extensions via `ParseReport::parse_with_dialect`.
- **HTML `<img>` elements**: extracted with `src`, `alt`, `width`, and `height` attributes as images and internal embeds.
- **Extended syntax**: first-class AST nodes for inline and display math (`$...$`, `$$...$$`), highlights (`==text==`), footnotes (`[^id]`, `[^id]: ...`) and inline footnotes (`^[note]`), definition lists, superscript/subscript (`^sup^`, `~sub~`), callouts (Obsidian `> [!type]`, MkDocs `!!!`, container `:::`), and hard breaks.
- **Tags** in any script (`#tag`, `#parent/child`, `#café`, `#日本語`, `#🔥`; a number such as `#1984` is not a tag).
- **Tasks**: every list item that opens with a checkbox, with any character as its status (`[ ]`, `[x]`, `[/]`, `[-]`, `[?]`), in bulleted and numbered lists, quotes and callouts, each nested task on its own, with Tasks-plugin emoji and Dataview fields.
- **Callouts**: a quote whose first line is `[!type]`, with Obsidian's types and aliases, custom types, fold markers and callouts nested in callouts.
- **Headings** with anchors (a trailing Pandoc attribute block such as `{#id .class}` sets the anchor; any other `{...}` is text), and **citations**.
- **Any text file**: a UTF-8 byte order mark is skipped, and `\n`, `\r\n` and a lone `\r` all end a line. Offsets always index the text as given.
- **Blocks**: `parse_blocks` turns a note into a tree of paragraphs, headings, lists, quotes, tables, code and `<details>` blocks, for renderers and outline tools. `to_plain_text` renders that tree as the text a reader sees, which is what search indexes.
- **JSON Canvas 1.0**: `parse_canvas` reads `.canvas` files into nodes and edges; canvases validate and serialize back in Obsidian's own layout.

## Example

```rust
use turbovault_parser::{ParsedContent, parse_markdown_links, parse_wikilinks};

let note = "---\ntags: [project]\n---\n# Plan\n\nSee [[Roadmap|the roadmap]] and [notes][n].\n\n- [ ] Ship it\n\n[n]: Meeting%20Notes.md\n";

let parsed = ParsedContent::parse(note);
assert_eq!(parsed.headings[0].text, "Plan");
assert_eq!(parsed.tasks.len(), 1);

assert_eq!(parse_wikilinks(note)[0].target, "Roadmap");
assert_eq!(parse_markdown_links(note)[0].target, "Meeting Notes.md");
```

`Parser::new(vault_root).parse_file(path, content)` returns a `VaultFile` with the path, metadata and every element above, which is what the rest of TurboVault works from.

## Editor and navigation API

```rust
use turbovault_parser::{DestinationMap, ParseReport};

let source = "# Plan\nSee [[Roadmap|next]] ^step\n";
let report = ParseReport::parse(source);
let link = report.links()[0];
let dest = DestinationMap::new(source).locate(link).unwrap();
assert_eq!(&source[dest.path], "Roadmap");
assert_eq!(report.blocks_named("step").count(), 1);
assert_eq!(report.utf16_position(link.position.offset), Some((1, 4)));
```

`ParseReport::VERSION` identifies the API contract. The report borrows the original source. Compare its `revision` with the current source hash before applying edits. Use `section_at` and `section_text` for heading ranges including their subsections. `links()` orders occurrences by their starting byte. `embeds()` interprets image sizes and PDF pages. `DestinationMap` locates the path alone, preserving fragments, aliases and titles. A reference link can point outside its own span to a shared definition. A missing destination means the edit cannot be planned from this API.

`SourcePosition` uses byte offsets, byte lengths and one-based line and column numbers. `utf16_position` returns zero-based lines and UTF-16 columns. A `VaultFile` stores body text separately. Use the original file when slicing a position. `blocks_named` returns every matching block so callers can detect ambiguous IDs.

### Editing and indexing

`yaml_scalars` indexes existing scalar values by JSON Pointer, including sequence indices and escaped keys. Ranges refer to original UTF-8 bytes. `rewrite_yaml_scalars` takes the desired complete property mapping and returns a new note only after a typed reparse matches it. It preserves surrounding formatting, comments, CRLF and the body. It returns `None` when it cannot verify an edit. The existing metadata tools try this path first for updates to existing keys. Their older entry and document serialization paths remain available for structural changes and unsupported YAML.

`ParseReport::fields` lists Dataview-style `key:: value`, `[key:: value]` and `(key:: value)` fields in source order. Repeated names, link markup and source spans survive. Values remain text. This API does not execute expressions or infer plugin-specific types.

`EditorDocument` updates its line index around each accepted edit. Its `replace` method accepts the current version and a half-open range of zero-based UTF-16 positions. Stale versions and invalid surrogate boundaries leave the buffer untouched. Call `report()` after a batch of edits for a full syntax refresh. Both the buffer and report expose `byte_offset`.

```rust
use turbovault_parser::EditorDocument;
let mut doc = EditorDocument::new("Owner:: Jo".into());
assert_eq!(doc.replace(0, (0, 8)..(0, 10), "Ana"), Some(1));
assert_eq!(doc.report().fields[0].value, "Ana");
```

`visit_plain_text` sends completed top-level blocks and separators to a callback. Search and embedding text use the same path through `to_plain_text`. Source preprocessing and nested containers still need memory proportional to their contents.

## Visibility and limits

- Paired `%%` comments are hidden from reader text and metadata. Unpaired markers remain literal. Code examples retain their content. Source reads still include comments. Use `comment_ranges` on the body or `report.comments` for full-file positions.
- `invalid_properties` retains body results. `duplicate_block_id` identifies repeated definitions. `image_label_budget` marks the first skipped nested image label. Its target and position remain available.
- Property parsing limits input to 256 KiB, nesting to 64 levels below the root, and decoded values to 100,000. Expanded YAML string data is limited to 4 MiB. The reader accepts common unquoted YAML wikilinks. Use quoted property strings for predictable editing.
- `parse_callouts_full` limits aggregate body expansion to the larger of 256 KiB and eight times the input size. Use `callout_body(source, callout)` to render an omitted body. The original identifier, metadata and expansion state are retained. Nested image labels have a separate budget.

## License

MIT
