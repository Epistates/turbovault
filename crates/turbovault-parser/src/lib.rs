//! # TurboVault Parser
//!
//! Obsidian Flavored Markdown (OFM) parser built on `pulldown-cmark`.
//!
//! This crate provides:
//! - Fast markdown parsing via `pulldown-cmark` (CommonMark foundation)
//! - Frontmatter extraction (YAML between `---` lines, TOML between `+++` lines)
//! - Obsidian-specific syntax: wikilinks, embeds, callouts, tags
//! - **Code block awareness**: patterns inside code blocks/inline code are excluded
//! - Link extraction and resolution
//! - **Standalone parsing without vault context** (for tools like treemd)
//!
//! ## Architecture
//!
//! The parser uses a hybrid two-phase approach via unified `ParseEngine`:
//!
//! The front matter block is found first ([`frontmatter_block`]); both
//! phases read the body after it.
//!
//! ### Phase 1: pulldown-cmark pass
//! - Extracts what Markdown's block structure decides: headings, Markdown
//!   links and embeds, tasks (one per list item) and callouts (a quote whose
//!   first line is `[!type]`)
//! - Builds excluded ranges (code blocks, inline code, HTML) for Phase 2
//!
//! ### Phase 2: Regex pass (OFM extensions)
//! - Parses Obsidian-specific inline syntax: wikilinks `[[]]`, embeds `![[]]`, tags `#tag`
//! - **Skips excluded ranges** to avoid matching inside code blocks
//!
//! ### Performance optimizations
//! - Builds a `LineIndex` once for O(log n) position lookups
//! - Uses fast pre-filters to skip regex when patterns aren't present
//!
//! ## Quick Start
//!
//! ### With Vault Context
//!
//! ```
//! use turbovault_parser::Parser;
//! use std::path::PathBuf;
//!
//! let content = r#"---
//! title: My Note
//! tags: [important, review]
//! ---
//!
//! # Heading
//!
//! [[WikiLink]] and [[Other Note#Heading]].
//!
//! - [x] Completed task
//! - [ ] Pending task
//! "#;
//!
//! let vault_path = PathBuf::from("/vault");
//! let parser = Parser::new(vault_path);
//!
//! let path = PathBuf::from("my-note.md");
//! if let Ok(result) = parser.parse_file(&path, content) {
//!     // Access parsed components
//!     if let Some(frontmatter) = &result.frontmatter {
//!         println!("Frontmatter data: {:?}", frontmatter.data);
//!     }
//!     println!("Links: {}", result.links.len());
//!     println!("Tasks: {}", result.tasks.len());
//! }
//! ```
//!
//! ### Standalone Parsing (No Vault Required)
//!
//! ```
//! use turbovault_parser::{ParsedContent, ParseOptions};
//!
//! let content = "# Title\n\n[[WikiLink]] and [markdown](url) with #tag";
//!
//! // Parse everything
//! let parsed = ParsedContent::parse(content);
//! assert_eq!(parsed.wikilinks.len(), 1);
//! assert_eq!(parsed.markdown_links.len(), 1);
//! assert_eq!(parsed.tags.len(), 1);
//!
//! // Or parse selectively for better performance
//! let parsed = ParsedContent::parse_with_options(content, ParseOptions::links_only());
//! ```
//!
//! ### Individual Parsers (Granular Control)
//!
//! ```
//! use turbovault_parser::{parse_wikilinks, parse_tags, parse_callouts};
//!
//! let content = "[[Link]] with #tag and > [!NOTE] callout";
//!
//! let wikilinks = parse_wikilinks(content);
//! let tags = parse_tags(content);
//! let callouts = parse_callouts(content);
//! ```
//!
//! ## Supported OFM Features
//!
//! ### Links
//! - Wikilinks: `[[Note]]`
//! - Aliases: `[[Note|Alias]]`
//! - Block references: `[[Note#^blockid]]`
//! - Heading references: `[[Note#Heading]]`
//! - Embeds: `![[Note]]`, and the Markdown form `![alt](Note.md)`
//! - Markdown links: `[text](url)`
//! - Footnotes (`[^1]`) are footnotes, not links
//!
//! ### Frontmatter
//! The block that opens the document is extracted and parsed: YAML between
//! `---` lines, or TOML between `+++` lines. A fence pair anywhere else is
//! Markdown. A UTF-8 byte order mark before it is skipped.
//!
//! ### Elements
//! - **Headings**: H1-H6 with level tracking
//! - **Tasks**: every list item that opens with a checkbox, with any
//!   character as its status (`[ ]`, `[x]`, `[/]`, `[?]`)
//! - **Tags**: Inline tags like `#important`, in any script (`#café`, `#日本語`)
//! - **Callouts**: Obsidian callout syntax `> [!TYPE]` with multi-line content,
//!   nested callouts included
//!
//! ## Performance
//!
//! The parser uses:
//! - `pulldown-cmark` for CommonMark parsing + code block detection (O(n) linear time)
//! - `std::sync::LazyLock` for compiled regex patterns (Rust 1.80+)
//! - `LineIndex` for O(log n) position lookups via binary search
//! - Fast pre-filters to skip regex when patterns aren't present
//! - Excluded range tracking to avoid parsing inside code blocks

#![warn(missing_docs, unreachable_pub)]

// Core modules
mod blocks;
pub mod canvas;
mod dialect;
mod engine;
mod frontmatter;
mod html_img;
pub mod models;
pub mod parsers;
mod properties;
pub use dialect::{DialectFeatures, MarkdownDialect};
pub use saphyr_parser::ScalarStyle as YamlScalarStyle;
mod dataview;
mod report;
pub use dataview::FieldValue;
pub use properties::{YamlScalar, rewrite_yaml_properties, rewrite_yaml_scalars, yaml_scalars};
mod standalone;
mod visibility;
pub use report::{
    Destination, DestinationMap, Diagnostic, EditorDocument, EmbedView, Footnote, FootnoteRef,
    Highlight, InlineField, MathExpression, PandocCitation, ParseReport, Section,
};
pub use visibility::{comment_ranges, visible_body};

// Main exports
pub use canvas::{Canvas, CanvasEdge, CanvasNode, CanvasReference, parse_canvas};
pub use engine::{ReferenceDefinition, callout_body, reference_destinations};
pub use frontmatter::{
    FrontmatterBlock, FrontmatterFormat, MAX_FRONTMATTER_BYTES, MAX_FRONTMATTER_DEPTH,
    MAX_FRONTMATTER_VALUES, frontmatter_block, json_string_ranges, parse_frontmatter_json,
    parse_frontmatter_toml, parse_frontmatter_yaml, toml_string_ranges,
};
pub use models::TaskStatus;
pub use parsers::Parser;
pub use standalone::{ParseOptions, ParsedContent};

// Block-level parsing (for treemd integration)
pub use blocks::{
    MAX_DETAILS_DEPTH, MAX_LIST_DEPTH, MAX_QUOTE_DEPTH, parse_blocks, parse_blocks_from_line,
    parse_blocks_with_dialect, slugify, to_plain_text, to_plain_text_with_dialect,
    visit_plain_text, visit_plain_text_with_dialect,
};

// OKF citation parsing (`# Citations` convention)
pub use parsers::citations::parse_citations;

// Re-export core types for consumers (no need to depend on turbovault-core separately)
pub use turbovault_core::{
    ContentBlock, DefinitionListItem, InlineElement, LineIndex, LinkType, ListItem, SourcePosition,
    TableAlignment,
};

// ============================================================================
// Simplified Public API - Individual Parser Functions
// ============================================================================
//
// These functions provide granular parsing when you only need specific elements.
// They all use the unified engine internally with LineIndex for efficient position tracking.

/// Collect wiki links, embeds and internal Markdown links with a single parse.
/// The ordering matches the legacy helpers. Same-note wiki anchors are kept.
pub fn internal_links(content: &str) -> Vec<turbovault_core::Link> {
    let mut parsed = ParsedContent::parse_with_options(content, ParseOptions::links_only());
    parsed.wikilinks.append(&mut parsed.embeds);
    parsed.wikilinks.extend(
        parsed
            .markdown_links
            .into_iter()
            .filter(|link| !matches!(link.type_, LinkType::ExternalLink | LinkType::Anchor)),
    );
    parsed.wikilinks
}

/// Parse wikilinks from content.
///
/// Returns links with empty `source_file`. Use `Parser::parse_file()` for vault-aware parsing.
///
/// # Example
/// ```
/// use turbovault_parser::parse_wikilinks;
///
/// let links = parse_wikilinks("See [[Note]] and [[Other|alias]]");
/// assert_eq!(links.len(), 2);
/// assert_eq!(links[0].target, "Note");
/// ```
pub fn parse_wikilinks(content: &str) -> Vec<turbovault_core::Link> {
    let engine = engine::ParseEngine::new(content);
    let opts = ParseOptions {
        parse_wikilinks: true,
        ..ParseOptions::none()
    };
    engine.parse(&opts).wikilinks
}

/// Parse embeds from content: `![[Note]]`, and a Markdown-style embed of
/// a file in the vault, `![alt](Note.md)`. An image at a URL is not a link.
///
/// # Example
/// ```
/// use turbovault_parser::parse_embeds;
///
/// let embeds = parse_embeds("![[image.png]] and ![[Note]]");
/// assert_eq!(embeds.len(), 2);
///
/// let embeds = parse_embeds("![chart](assets/chart.png) ![logo](https://example.com/logo.png)");
/// assert_eq!(embeds.len(), 1);
/// assert_eq!(embeds[0].target, "assets/chart.png");
/// ```
pub fn parse_embeds(content: &str) -> Vec<turbovault_core::Link> {
    let engine = engine::ParseEngine::new(content);
    let opts = ParseOptions {
        parse_wikilinks: true, // Embeds are parsed with wikilinks
        ..ParseOptions::none()
    };
    engine.parse(&opts).embeds
}

/// Parse markdown links from content.
///
/// # Example
/// ```
/// use turbovault_parser::parse_markdown_links;
///
/// let links = parse_markdown_links("[text](url) and [other](http://example.com)");
/// assert_eq!(links.len(), 2);
/// ```
pub fn parse_markdown_links(content: &str) -> Vec<turbovault_core::Link> {
    let engine = engine::ParseEngine::new(content);
    let opts = ParseOptions {
        parse_markdown_links: true,
        ..ParseOptions::none()
    };
    engine.parse(&opts).markdown_links
}

/// Parse the reference definitions (`[label]: destination`) that reference
/// links in `content` take their destinations from. The links themselves,
/// `[text][label]`, `[label][]` and `[label]`, are among
/// [`parse_markdown_links`], with the definition's destination as target.
///
/// # Example
/// ```
/// use turbovault_parser::parse_reference_definitions;
///
/// let content = "See [the paper][p].\n\n[p]: papers/My%20Paper.md \"Title\"\n";
/// let definitions = parse_reference_definitions(content);
/// assert_eq!(definitions[0].target, "papers/My Paper.md");
/// assert_eq!(&content[definitions[0].destination.clone()], "papers/My%20Paper.md");
/// ```
pub fn parse_reference_definitions(content: &str) -> Vec<ReferenceDefinition> {
    engine::reference_definitions(content)
}

/// Parse tags from content, by Obsidian's tag format: letters and numbers
/// of any script, `_`, `-`, `/` for nesting, and emoji, with at least one
/// character that is not a digit.
///
/// # Example
/// ```
/// use turbovault_parser::parse_tags;
///
/// let tags = parse_tags("Has #tag and #nested/tag");
/// assert_eq!(tags.len(), 2);
/// assert!(tags[1].is_nested);
///
/// let tags = parse_tags("#café is a tag, #1984 is a number");
/// assert_eq!(tags.len(), 1);
/// assert_eq!(tags[0].name, "café");
/// ```
pub fn parse_tags(content: &str) -> Vec<turbovault_core::Tag> {
    let engine = engine::ParseEngine::new(content);
    let opts = ParseOptions {
        parse_tags: true,
        ..ParseOptions::none()
    };
    engine.parse(&opts).tags
}

/// Parse headings from content.
///
/// # Example
/// ```
/// use turbovault_parser::parse_headings;
///
/// let headings = parse_headings("# H1\n## H2\n### H3");
/// assert_eq!(headings.len(), 3);
/// assert_eq!(headings[0].level, 1);
/// ```
pub fn parse_headings(content: &str) -> Vec<turbovault_core::Heading> {
    let engine = engine::ParseEngine::new(content);
    let opts = ParseOptions {
        parse_headings: true,
        ..ParseOptions::none()
    };
    engine.parse(&opts).headings
}

/// Parse tasks from content: every list item that opens with a checkbox,
/// in the order they are written. Any single character is a status, and a
/// task's text is the first paragraph of its item, so a subtask is a task
/// of its own.
///
/// # Example
/// ```
/// use turbovault_parser::parse_tasks;
///
/// let tasks = parse_tasks("- [ ] Todo\n- [x] Done");
/// assert_eq!(tasks.len(), 2);
/// assert!(!tasks[0].is_completed);
/// assert!(tasks[1].is_completed);
///
/// let tasks = parse_tasks("- [/] Parent\n  - [?] Child");
/// assert_eq!((tasks[0].status, tasks[0].content.as_str()), ('/', "Parent"));
/// assert_eq!((tasks[1].status, tasks[1].content.as_str()), ('?', "Child"));
/// ```
pub fn parse_tasks(content: &str) -> Vec<turbovault_core::TaskItem> {
    let engine = engine::ParseEngine::new(content);
    let opts = ParseOptions {
        parse_tasks: true,
        ..ParseOptions::none()
    };
    engine.parse(&opts).tasks
}

/// Parse callouts from content (header only, no multi-line content).
///
/// A callout is a block quote whose first line opens with `[!type]`. One
/// nested in another is reported too, after the one that holds it.
///
/// # Example
/// ```
/// use turbovault_parser::parse_callouts;
///
/// let callouts = parse_callouts("> [!NOTE] Title\n> Content");
/// assert_eq!(callouts.len(), 1);
/// ```
pub fn parse_callouts(content: &str) -> Vec<turbovault_core::Callout> {
    let engine = engine::ParseEngine::new(content);
    let opts = ParseOptions {
        parse_callouts: true,
        full_callouts: false,
        ..ParseOptions::none()
    };
    engine.parse(&opts).callouts
}

/// Parse callouts with full multi-line content extraction. A callout's
/// body is omitted when cumulative expansion would exceed eight times the
/// input size or 256 KiB, whichever is larger. Check `body_omitted` and use
/// [`callout_body`] to render an individual callout. Its content is the quote's lines after the first, without their `>` markers.
///
/// # Example
/// ```
/// use turbovault_parser::parse_callouts_full;
///
/// let callouts = parse_callouts_full("> [!NOTE] Title\n> Line 1\n> Line 2");
/// assert_eq!(callouts[0].content, "Line 1\nLine 2");
/// ```
pub fn parse_callouts_full(content: &str) -> Vec<turbovault_core::Callout> {
    let engine = engine::ParseEngine::new(content);
    let opts = ParseOptions {
        parse_callouts: true,
        full_callouts: true,
        ..ParseOptions::none()
    };
    engine.parse(&opts).callouts
}

/// Convenient prelude for common imports.
///
/// Includes core types, the main parser, standalone parsing API, and all parser functions.
pub mod prelude {
    // Core types from turbovault-core
    pub use turbovault_core::{
        Callout, CalloutType, ContentBlock, Frontmatter, Heading, InlineElement, LineIndex, Link,
        LinkType, ListItem, SourcePosition, TableAlignment, Tag, TaskItem,
    };

    // Main parser
    pub use crate::Parser;

    // Standalone parsing API
    pub use crate::{ParseOptions, ParsedContent};

    // Individual parsers
    pub use crate::{
        parse_blocks, parse_blocks_from_line, parse_callouts, parse_callouts_full, parse_citations,
        parse_embeds, parse_headings, parse_markdown_links, parse_tags, parse_tasks,
        parse_wikilinks, slugify, to_plain_text,
    };
}
