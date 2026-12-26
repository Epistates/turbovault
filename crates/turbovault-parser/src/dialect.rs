//! Markdown dialect presets and feature flags.
//!
//! TurboVault parses Obsidian Flavored Markdown (OFM) by default, matching
//! every previous release's behavior while adding opt-in presets for
//! CommonMark 0.31.2, GitHub Flavored Markdown (GFM), Pandoc, and a full
//! extended superset (MkDocs / Docusaurus / MyST / Quarto admonitions,
//! definition lists, citations, superscript/subscript, smart punctuation).

/// Fine-grained feature flags controlling how a document is parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(clippy::struct_excessive_bools)]
#[non_exhaustive]
pub struct DialectFeatures {
    /// Obsidian wikilinks (`[[Note]]`, `[[Note|Alias]]`).
    pub wikilinks: bool,
    /// Obsidian embeds (`![[Note]]`, `![[image.png]]`).
    pub embeds: bool,
    /// Inline hashtags (`#tag`, `#nested/tag`).
    pub tags: bool,
    /// Obsidian hidden comments (`%% ... %%`).
    pub comments: bool,
    /// Obsidian block reference IDs (`^block-id`).
    pub block_ids: bool,
    /// Obsidian callouts and GFM alerts (`> [!NOTE]`).
    pub callouts_obsidian: bool,
    /// MkDocs / Python-Markdown admonitions (`!!! note`, `??? note`, `???+ note`).
    pub admonitions_mkdocs: bool,
    /// Docusaurus / MyST / Quarto container admonitions (`:::note ... :::`).
    pub admonitions_container: bool,
    /// YAML frontmatter between `---` fences.
    pub frontmatter_yaml: bool,
    /// TOML frontmatter between `+++` fences.
    pub frontmatter_toml: bool,
    /// JSON frontmatter between `;;;` fences (or leading `{ ... }` when framed).
    pub frontmatter_json: bool,
    /// GFM tables.
    pub tables: bool,
    /// GFM strikethrough (`~~text~~`).
    pub strikethrough: bool,
    /// GFM / Obsidian task lists (`- [ ]`, `- [x]`, `- [/]`).
    pub tasklists: bool,
    /// Footnote definitions and references (`[^1]`, `[^1]: ...`).
    pub footnotes: bool,
    /// Pandoc / Obsidian inline footnotes (`^[note]`).
    pub inline_footnotes: bool,
    /// TeX math (`$...$`, `$$...$$`).
    pub math: bool,
    /// Highlighted text (`==text==`).
    pub highlight: bool,
    /// Definition lists (`Term\n: Definition`).
    pub definition_lists: bool,
    /// Superscript (`^text^`). Disabled in [`MarkdownDialect::Obsidian`] so
    /// `^block-id` markers stay literal in `engine.rs`.
    pub superscript: bool,
    /// Subscript (`~text~`).
    pub subscript: bool,
    /// Smart quotes, dashes, and ellipses.
    pub smart_punctuation: bool,
    /// Heading attribute blocks (`## Title {#custom-id}`).
    pub heading_attributes: bool,
    /// HTML `<img src="...">` tags as images and internal embeds.
    pub html_img: bool,
    /// GFM bare autolink literals (`https://example.com`, `www.example.com`).
    pub gfm_autolinks: bool,
    /// Pandoc citations (`[@key]`, `[@a; @b]`).
    pub citations: bool,
    /// Dataview inline fields (`key:: value`, `[key:: value]`, `(key:: value)`).
    pub dataview_fields: bool,
    /// Rewrite `[text](my file.md)` into angle-bracketed destinations in block parsing.
    pub links_with_spaces: bool,
}

impl Default for DialectFeatures {
    fn default() -> Self {
        Self::obsidian()
    }
}

impl DialectFeatures {
    /// Strict CommonMark 0.31.2 with all extensions disabled.
    #[must_use]
    pub const fn commonmark() -> Self {
        Self {
            wikilinks: false,
            embeds: false,
            tags: false,
            comments: false,
            block_ids: false,
            callouts_obsidian: false,
            admonitions_mkdocs: false,
            admonitions_container: false,
            frontmatter_yaml: false,
            frontmatter_toml: false,
            frontmatter_json: false,
            tables: false,
            strikethrough: false,
            tasklists: false,
            footnotes: false,
            inline_footnotes: false,
            math: false,
            highlight: false,
            definition_lists: false,
            superscript: false,
            subscript: false,
            smart_punctuation: false,
            heading_attributes: false,
            html_img: false,
            gfm_autolinks: false,
            citations: false,
            dataview_fields: false,
            links_with_spaces: false,
        }
    }

    /// GitHub Flavored Markdown (tables, strikethrough, task lists, footnotes,
    /// autolink literals, alerts, HTML `<img>`).
    #[must_use]
    pub const fn gfm() -> Self {
        Self {
            tables: true,
            strikethrough: true,
            tasklists: true,
            footnotes: true,
            gfm_autolinks: true,
            callouts_obsidian: true,
            html_img: true,
            ..Self::commonmark()
        }
    }

    /// Obsidian Flavored Markdown (TurboVault default).
    #[must_use]
    pub const fn obsidian() -> Self {
        Self {
            wikilinks: true,
            embeds: true,
            tags: true,
            comments: true,
            block_ids: true,
            callouts_obsidian: true,
            admonitions_mkdocs: false,
            admonitions_container: false,
            frontmatter_yaml: true,
            frontmatter_toml: true,
            frontmatter_json: true,
            tables: true,
            strikethrough: true,
            tasklists: true,
            footnotes: true,
            inline_footnotes: true,
            math: true,
            highlight: true,
            definition_lists: false,
            superscript: false,
            subscript: false,
            smart_punctuation: false,
            heading_attributes: true,
            html_img: true,
            gfm_autolinks: true,
            citations: false,
            dataview_fields: true,
            links_with_spaces: true,
        }
    }

    /// Pandoc Markdown (YAML/TOML/JSON frontmatter, math, footnotes, inline
    /// footnotes, definition lists, superscript/subscript, smart punctuation,
    /// heading attributes, citations).
    #[must_use]
    pub const fn pandoc() -> Self {
        Self {
            frontmatter_yaml: true,
            frontmatter_toml: true,
            frontmatter_json: true,
            tables: true,
            strikethrough: true,
            footnotes: true,
            inline_footnotes: true,
            math: true,
            definition_lists: true,
            superscript: true,
            subscript: true,
            smart_punctuation: true,
            heading_attributes: true,
            html_img: true,
            citations: true,
            ..Self::commonmark()
        }
    }

    /// Superset with every supported Markdown extension enabled.
    #[must_use]
    pub const fn extended() -> Self {
        Self {
            wikilinks: true,
            embeds: true,
            tags: true,
            comments: true,
            block_ids: true,
            callouts_obsidian: true,
            admonitions_mkdocs: true,
            admonitions_container: true,
            frontmatter_yaml: true,
            frontmatter_toml: true,
            frontmatter_json: true,
            tables: true,
            strikethrough: true,
            tasklists: true,
            footnotes: true,
            inline_footnotes: true,
            math: true,
            highlight: true,
            definition_lists: true,
            superscript: true,
            subscript: true,
            smart_punctuation: true,
            heading_attributes: true,
            html_img: true,
            gfm_autolinks: true,
            citations: true,
            dataview_fields: true,
            links_with_spaces: true,
        }
    }

    /// Translate the relevant flags into `pulldown_cmark::Options` for the
    /// block parser.
    #[must_use]
    pub(crate) fn block_options(self) -> pulldown_cmark::Options {
        use pulldown_cmark::Options;
        let mut opts = Options::empty();
        if self.tables {
            opts |= Options::ENABLE_TABLES;
        }
        if self.strikethrough {
            opts |= Options::ENABLE_STRIKETHROUGH;
        }
        if self.tasklists {
            opts |= Options::ENABLE_TASKLISTS;
        }
        if self.footnotes {
            opts |= Options::ENABLE_FOOTNOTES;
        }
        if self.math {
            opts |= Options::ENABLE_MATH;
        }
        if self.definition_lists {
            opts |= Options::ENABLE_DEFINITION_LIST;
        }
        if self.subscript {
            opts |= Options::ENABLE_SUBSCRIPT;
        }
        if self.smart_punctuation {
            opts |= Options::ENABLE_SMART_PUNCTUATION;
        }
        opts
    }

    /// Translate the relevant flags into `pulldown_cmark::Options` for the
    /// link/OFM engine. Superscript is deliberately kept off here when
    /// `block_ids` is active so Obsidian `^block-id` markers stay untouched.
    #[must_use]
    pub(crate) fn engine_options(self) -> pulldown_cmark::Options {
        use pulldown_cmark::Options;
        let mut opts = self.block_options();
        if self.block_ids {
            opts.remove(Options::ENABLE_SUPERSCRIPT);
        }
        // Smart punctuation alters quote characters inside headings/links;
        // keep source text verbatim in the structural engine.
        opts.remove(Options::ENABLE_SMART_PUNCTUATION);
        opts
    }
}

/// Named Markdown dialect presets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MarkdownDialect {
    /// Strict CommonMark 0.31.2.
    CommonMark,
    /// GitHub Flavored Markdown.
    Gfm,
    /// Obsidian Flavored Markdown (default).
    #[default]
    Obsidian,
    /// Pandoc Markdown.
    Pandoc,
    /// Full extended superset (Obsidian + Pandoc + MkDocs + Docusaurus/MyST/Quarto).
    Extended,
    /// Caller-supplied feature flags.
    Custom(DialectFeatures),
}

impl MarkdownDialect {
    /// Resolve this dialect to its concrete feature flags.
    #[must_use]
    pub const fn features(self) -> DialectFeatures {
        match self {
            Self::CommonMark => DialectFeatures::commonmark(),
            Self::Gfm => DialectFeatures::gfm(),
            Self::Obsidian => DialectFeatures::obsidian(),
            Self::Pandoc => DialectFeatures::pandoc(),
            Self::Extended => DialectFeatures::extended(),
            Self::Custom(features) => features,
        }
    }
}
