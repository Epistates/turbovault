# turbovault-parser

[![Crates.io](https://img.shields.io/crates/v/turbovault-parser.svg)](https://crates.io/crates/turbovault-parser)
[![Docs.rs](https://docs.rs/turbovault-parser/badge.svg)](https://docs.rs/turbovault-parser)
[![License](https://img.shields.io/crates/l/turbovault-parser.svg)](https://github.com/epistates/turbovault/blob/main/LICENSE)

An Obsidian Flavored Markdown parser, and a JSON Canvas 1.0 reader and writer, for [TurboVault](https://github.com/epistates/turbovault).

One pulldown-cmark pass finds code, links and structure; Obsidian syntax is then read outside the code ranges it found, so a `[[link]]` in a code block is never a link. Positions are byte offsets plus line and column.

## What it reads

- **Wikilinks and embeds**: `[[Note]]`, `[[Note|alias]]`, `[[Note#Heading]]`, `[[Note#^block]]`, `![[image.png]]`, and the table-escaped `[[Note\|alias]]`. A Markdown-style embed of a file in the vault, `![alt](Note.md)`, is an embed too.
- **Markdown links**: inline (`[x](My%20Note.md)`, `[x](<My Note.md>)`), reference-style (`[x][ref]`, `[ref][]`, `[ref]` with `[ref]: target`), with destinations percent-decoded. Footnotes are footnotes, not links, and an email autolink is external.
- **Frontmatter** as YAML between `---` lines, or TOML between `+++` lines, at the start of the document only, bounded in size and depth; wikilinks and Markdown links in property values count as links, and those in comments do not. `frontmatter_block` reports where the block is.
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

## License

MIT
