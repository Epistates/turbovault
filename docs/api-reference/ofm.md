# Obsidian Flavored Markdown Reference

Reference for Obsidian Flavored Markdown (OFM) syntax currently parsed or classified by TurboVault.

## Overview

TurboVault parses Obsidian Flavored Markdown (OFM) by default and supports multiple Markdown flavors via `MarkdownDialect` (`CommonMark`, `Gfm`, `Obsidian`, `Pandoc`, `Extended`, and `Custom(DialectFeatures)`). First-class AST nodes cover links, embeds, HTML `<img>` elements, YAML/TOML/JSON frontmatter, headings, tags, tasks, callouts (Obsidian, MkDocs, container), tables, code blocks, highlights, math, footnotes, inline footnotes, definition lists, superscript/subscript, hard breaks, and link type classification.

## Core Syntax

### Text Formatting

```markdown
**bold**
*italic*
~~strikethrough~~
`code`
```

First-class AST nodes also cover highlights (`==text==`), inline and display math (`$...$`, `$$...$$`), footnotes (`[^id]`, `[^id]: ...`, inline `^[note]`), definition lists, superscript/subscript (`^sup^`, `~sub~`), hard breaks, and HTML `<img>` elements (depending on the active `MarkdownDialect`). Comments (`%%hidden%%`) are tracked as byte spans in `ParseReport::comments` and excluded from links and prose.

### Wikilinks

```markdown
[[Note Name]]
[[Note Name|Alias]]
[[Note Name#Heading]]
[[Note Name#^block-id]]
![[image.png]]
![[Note Name#section]]
```

A wikilink sits on one line and holds no bracket, so a `[[` that is never closed is text. `[[Smith]](2020)` is the wikilink `Smith` followed by a parenthesis, not a Markdown link to `2020`.

### Link Type Classification

TurboVault classifies links into specific types for graph analysis:

| Syntax | LinkType | Description |
|--------|----------|-------------|
| `[[Note]]` | `WikiLink` | Basic wikilink |
| `[[Note#Heading]]` | `HeadingRef` | Cross-file heading reference |
| `[[Note#^blockid]]` | `BlockRef` | Block reference |
| `[[#Heading]]` | `Anchor` | Same-document heading anchor |
| `[[#^blockid]]` | `BlockRef` | Same-document block reference |
| `![[Note]]` | `Embed` | Embedded content |
| `![alt](Note.md)` | `Embed` | Markdown-style embed of a file in the vault, in any form a Markdown link takes. An image at a URL is not a link |
| `[text](./file.md)` | `MarkdownLink` | Standard markdown link to file |
| `[text](file.md#section)` | `HeadingRef` | Markdown link with heading |
| `[text](#section)` | `Anchor` | Same-document anchor (markdown) |
| `[text](https://...)` | `ExternalLink` | External URL: any URI scheme (`mailto:`, `obsidian://`, `FTP://`) or a leading `//` |
| `<someone@example.com>` | `ExternalLink` | Email autolink |

### Which note a link means

A link's target is read as a path, with any `#heading` cut off, and compared without regard to case, to a trailing `.md`, or to how accents are encoded (a name typed with a single `é` finds a file macOS stored as `e` plus a combining accent). The first of these that finds a note decides:

1. The note at that path from the linking note's own folder, unless the target starts with `/`. `[[README]]` and `[setup](docs/setup.md)` written in `zeta/plan.md` mean `zeta/README.md` and `zeta/docs/setup.md` when those exist. `../` steps up a folder.
2. The note at exactly that path from the vault root.
3. A note with that name, then a note with that alias, then a note whose path ends with the target's folders and name. Of several, the one in the fewest folders wins, then the first by path.

A link never resolves through the folders the vault itself sits in: with the vault at `~/notes`, `[[notes/Todo]]` needs a `notes/Todo.md` inside the vault.

Notes are tried first, so `[[Node.js]]` is a link to the note `Node.js.md` when there is one. A target no note answers to can still name a file that isn't a note, such as `![[chart.png]]`, `[[Board.canvas]]` or `[report](files/report.pdf)`. Such a link is valid when the file exists in the vault (found by path or by name, like a note) and broken when it doesn't. It is not a backlink of anything, since the link graph's nodes are notes. A link to a note that could not be indexed (not UTF-8, or larger than `max_file_size`) is reported broken.

An alias resolves a link here: `[[AI]]` reaches a note with `aliases: [AI]`. Obsidian itself leaves that link unresolved and writes `[[Artificial Intelligence|AI]]` instead.

The graph follows the vault as it changes. Creating a note, removing one, changing an alias, or adding or removing an attachment re-points the links in other notes that the change affects, so a running server answers the same as one just started.

### Callouts

```markdown
> [!note] Title
> Content here

> [!warning]
> Multiple lines
> Of content
```

A callout is a block quote whose first line opens with `[!type]`, as Obsidian's help defines it. The marker on a later line of a quote is the quote's text, and in a code block it is code. A callout can sit inside another callout (`> > [!todo]`), and each one is reported. A `+` or `-` after the type makes it foldable, and the text after that is the title.

Types follow Obsidian's list, case-insensitively: note, abstract (summary, tldr), info, todo, tip (hint), success (check, done), question (help, faq), warning (caution, attention), failure (fail, missing), danger (error), bug, example and quote (cite). `important`, which Obsidian styles as a tip, has a type of its own. Any other identifier, such as a custom `[!my-type]`, is a callout of type note. With full callouts on, a callout's content is the quote's lines without their `>` markers, code blocks and nested callouts included.

### Task Lists

```markdown
- [ ] Incomplete
- [x] Complete
- [/] In progress
- [-] Cancelled
- [?] Any other character is a custom status
1. [ ] A task in a numbered list
> - [ ] A task in a quote or a callout
```

Every list item that opens with a checkbox is a task of its own, so a task and its subtask are two tasks. A task's text is the first paragraph of its item: the bullets and paragraphs under it are not part of it. Only `x` and `X` count as completed. Tasks are reported in the order they are written.

### Tags

```markdown
#project  #project/alpha  #café  #日本語  #🔥
```

A tag starts at the start of a line or after whitespace, `(` or `[`. Its name follows Obsidian's tag format: letters and numbers of any script, `_`, `-`, `/` for nesting, and emoji and other symbols, with at least one character that is not a digit. `#1984` is a number, not a tag; `#y1984` is a tag. A `#` in code, in a link or in a URL is not a tag.

### Frontmatter

```yaml
---
id: unique-id
title: Note Title
tags: [tag1, tag2]
source: "[Paper](papers/paper.md)"
---
```

Frontmatter is the block that opens the note: `---` on the first line, closed by the next `---` (or `...`) line. A `---` pair further down is a horizontal rule and a heading, as Obsidian reads it. A leading UTF-8 byte order mark is skipped.

TOML front matter between `+++` lines, as Hugo and Zola write it, is read the same way, and its values are the note's properties. Obsidian shows such a block as text, and TurboVault doesn't rewrite it: `update_frontmatter` and `manage_tags` refuse a note that has one, and `edit_note` still edits it.

`update_frontmatter` and `manage_tags` edit the block in place. Only the keys whose value changes are rewritten, so the rest keeps its text exactly: comments, key order, numbers written a particular way (`version: 1.10`, `weight: 007`), empty values, the style of each list and the note's line endings. A list that gains or loses an item keeps its style too, on one line or one item per line. In a merge, `null` removes a key (the JSON Merge Patch rule), an object is merged into the object already there, and a list replaces the old one. A call that asks for what the note already holds writes nothing and answers `unchanged`. `manage_tags` accepts a tag with or without its `#`, and refuses to add one that contains a space or is digits only, since Obsidian wouldn't read it as a tag.

`tags`, `aliases` and `cssclasses` are read the way Obsidian 1.9 and later read them: as YAML lists only. A comma-separated string or the singular `tag`, `alias` and `cssclass` don't count; `validate_vault` reports notes still written that way. Wikilinks and Markdown links inside properties are links, as in Obsidian 1.11. A property value holds a link whether or not it is quoted (`up: "[[Note]]"` and `up: [[Note]]`), except that an unquoted list of numbers such as `[[10, 20]]` is a list. A link in a YAML comment is not a link.

### Markdown links

```markdown
[text](Note.md)
[text](folder/My%20Note.md#Heading)
[text](<My Note.md> "Title")
[text][ref]   [ref][]   [ref]

[ref]: Note.md
```

Destinations are percent-decoded, so `My%20Note.md` is the note `My Note.md`. Reference links take their destination from the definition. Inside a table, Obsidian writes a wikilink alias as `[[Note\|Shown]]`; the escaped pipe is read as the alias separator. Moving a note rewrites every form in the way it was written, including relative paths, reference definitions, Markdown-style embeds and canvas file cards.

### Footnotes

```markdown
A claim.[^1] An inline one.^[Said in passing.]

[^1]: The source, with a [[link]] if it has one.
```

Footnotes are read as footnotes. A reference and its definition are not links, and a link inside a footnote's text is a link like any other. Footnotes are not yet extracted as first-class structured data.

### Canvases and Bases

`.canvas` files are read and written as JSON Canvas 1.0 (`read_canvas`, `write_canvas`); a canvas's file cards and the links in its text cards count as backlinks of the notes they show. `.base` files are evaluated by `query_base`: filters, formulas, sort, `groupBy`, `groupOrder` and limit over the vault's notes. A view's `order`, `sort` and `groupBy` name properties, so `note.due-date` and `note.date created` are those properties. A property is a date when `.obsidian/types.json` types it `date` or `datetime`, or, with no type there, when its text is an ISO date or date-time; subtracting two dates gives a duration, and a duration can be multiplied or divided by a number. Text sorts alphabetically, ignoring case. Functions TurboVault doesn't evaluate are refused by name.

## Advanced Features

### Block References

```markdown
^block-id  # Define at end of content block
[[Note#^block-id]]  # Reference in wikilink
```

TurboVault classifies block reference links. Block reference definitions are not yet represented as first-class content block nodes.

### Attributes

```markdown
```attr
status: evergreen
owner: name
```
```

Attribute code blocks are currently treated as code blocks, not parsed as typed attributes.

### Callout Variations

- `note` - Default note
- `warning` - Important warning
- `tip` - Helpful tip
- `example` - Example content
- `error` - Error message, an alias of `danger`
- `faq` - A question, an alias of `question`
- `[!tip]-` - Foldable, collapsed by default

## Tables

```markdown
| Header 1 | Header 2 |
|----------|----------|
| Cell 1   | Cell 2   |
```

## Plain Text

Search, similarity and the quality tools index a note's plain text: what a reader sees, without the Markdown. A link is its label, a wikilink its alias or its target, a table its cells' text, and each list item is a line of its own, however deep it nests. Text inside an HTML block is text (tags, comments, `<script>` and `<style>` are not). Code is kept as written, so a `<details>` tag or a `[[link]]` in code is code.

## Code Blocks

````markdown
```rust
fn main() {
    println!("Hello");
}
```
````

## See Also

- The `get_ofm_guide` tool and the `obsidian://syntax/quick-ref` and `obsidian://syntax/complete-guide` resources, which serve TurboVault's own guide
- [Main Documentation](../README.md)
