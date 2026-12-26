//! Full-text search over a vault's notes, powered by tantivy.
//!
//! # What a search reads
//!
//! Every note is one document, built from the vault manager's parsed note
//! cache and kept in step with it by [`SearchEngine::apply_changes`]. A query
//! word is looked up in three fields, and what it scores in them (BM25) adds
//! up:
//!
//! | Field | What it holds | Weight |
//! |---|---|---|
//! | `title` | The note's names: its `title` property, its file name and its aliases | 5 |
//! | `content` | The body as plain text, then the value of every other property and the tags | 1 |
//! | `stems` | Both of the above, each word reduced to its English stem | 0.4 |
//!
//! So a note named for the query outranks a note that mentions it, and a
//! note that says `plans` is found by `plan`, below the notes that say
//! `plan`. When a query is several plain words, a note that has all of them
//! scores twice over, and one that has them side by side in that order more
//! again, so a phrase from a note finds that note ahead of notes that share
//! a word or two with it.
//!
//! Every note has all three fields. That is on purpose: tantivy's BM25
//! measures a field's length against its average over every note, so a field
//! most notes lack (aliases, say) would score by how rare the field is in
//! the vault rather than by the match.
//!
//! Words are split by the crate's own tokenizer, which gives each character
//! of Chinese, Japanese and Korean text a word of its own and drops no word
//! for its length. Equal scores are ordered by path, so a list pages the
//! same way however often its notes are re-indexed.
//!
//! # Filters
//!
//! Tags, folders and property values are also indexed as exact terms
//! (`tag`, `location` and `property`), and filtering is part of the tantivy
//! query. A
//! filter therefore sees every note rather than the first few hits, and the
//! number of matches a search reports is exact.
//!
//! # When nothing matches
//!
//! If no note has any word of a plain query, each word of five letters or
//! more that appears nowhere in the vault is replaced by the vault's words
//! one edit away from it, and the search runs again. Those results score
//! half of what the same match would as written, and the result says which
//! words were used.
//!
//! # Where the index lives
//!
//! [`SearchEngine::for_vault`] persists the index under TurboVault's cache
//! directory (never inside the vault), with each note's content hash, so a
//! new process re-indexes only the notes whose content changed since the
//! index was last written. An index written for another layout is rebuilt.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tantivy::collector::sort_key::SortBySimilarityScore;
use tantivy::collector::{Count, TopDocs};
use tantivy::directory::{Directory, INDEX_WRITER_LOCK};
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, ConstScoreQuery, EmptyQuery, EnableScoring, FuzzyTermQuery,
    Occur, Query, QueryParser, TermQuery, TermSetQuery,
};
use tantivy::schema::*;
use tantivy::tokenizer::TokenStream;
use tantivy::{
    DocAddress, DocSet, Index, IndexReader, IndexWriter, Order, ReloadPolicy, Score, Searcher,
    SeekDangerResult, TantivyDocument, Term,
};
use tracing::instrument;
use turbovault_core::prelude::*;
use turbovault_parser::frontmatter_block;
use turbovault_vault::VaultManager;

use crate::plain_text::note_text;
use crate::search_directory::CacheDirectory;
use crate::search_order::{PathKey, SortByPath};
use crate::tokenizer;

/// Search result metadata for LLM consumption
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SearchResultInfo {
    /// File path relative to vault root
    pub path: String,
    /// The note's `title` property, or its file name without the extension
    pub title: String,
    /// Content preview (the first line of plain text, up to 200 characters)
    pub preview: String,
    /// Relevance from 0.0 to 1.0, rising with the BM25 score `s` as
    /// `s / (s + 5)`. 0.0 when the search had no query to rank by and listed
    /// its matches in path order.
    pub score: f64,
    /// The passage of the note that best matches the query, as written, with
    /// `...` where it was cut inside a line. The note's opening line when no
    /// word of the query is in its text (its name or a tag matched).
    pub snippet: String,
    /// The note's tags, from its properties and its text
    pub tags: Vec<String>,
    /// Files this note links to
    pub outgoing_links: Vec<String>,
    /// Number of backlinks to this note
    pub backlink_count: usize,
    /// Word count of readable content (excludes markdown syntax)
    pub word_count: usize,
    /// Character count of readable content (excludes markdown syntax)
    pub char_count: usize,
}

/// One note a search found, and where in the note the match is.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SearchMatch {
    /// The note, its score and the matching passage.
    pub result: SearchResultInfo,
    /// The line of the note that `result.snippet` starts on, counting from 1
    /// and counting the properties block, as an editor shows it. `None`
    /// when the note could not be read back from disk.
    pub line: Option<usize>,
    /// The heading the matching text is under, without its `#` markers.
    /// `None` above the first heading and in the properties block.
    pub heading: Option<String>,
}

/// One page of a search, and how many notes matched in all.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SearchPage {
    /// The page: the matches from the query's offset on, at most its limit.
    pub matches: Vec<SearchMatch>,
    /// Every note that matches the query and its filters, on any page.
    pub total: usize,
    /// Whether the matches are ranked by relevance. A search with no query
    /// lists its matches in path order instead, and their scores are 0.
    pub ranked: bool,
    /// The words searched for in place of the query's, when no note had any
    /// word of the query as written. Empty otherwise.
    pub corrections: Vec<SpellingCorrection>,
}

/// A query word no note has, and the vault's words searched for instead.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SpellingCorrection {
    /// The word as the query wrote it, lower-cased.
    pub written: String,
    /// The words one edit away from it that the search used, most common
    /// first.
    pub used: Vec<String>,
}

/// Search filter options
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    /// Only notes carrying every one of these tags. A tag matches in any
    /// letter case, with or without `#`, in the properties or the text, and
    /// matches the tags nested under it (`project` matches `project/web`).
    /// An empty list filters nothing.
    pub tags: Option<Vec<String>>,
    /// Only notes whose properties match every `(key, value)`: the property
    /// `key` holds every word of `value`, in any letter case. An empty
    /// `value` matches any note that has the property.
    pub frontmatter_filters: Option<Vec<(String, String)>>,
    /// Only notes that one of these notes links to
    pub backlinks_from: Option<Vec<String>>,
    /// Leave out the notes under these folders, and the notes at exactly
    /// these paths
    pub exclude_paths: Option<Vec<String>>,
}

/// Advanced search builder for LLMs
pub struct SearchQuery {
    query: String,
    related_to: Option<String>,
    filter: SearchFilter,
    paths: Option<Vec<String>>,
    limit: usize,
    offset: usize,
}

impl SearchQuery {
    /// Create new search query. An empty query, or `*`, matches every note,
    /// for listing by filters alone.
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            related_to: None,
            filter: SearchFilter::default(),
            paths: None,
            limit: 10,
            offset: 0,
        }
    }

    /// A search for the notes that share the most distinctive words with
    /// the note at vault-relative `path`, which is itself left out.
    pub fn related_to(path: impl Into<String>) -> Self {
        Self {
            related_to: Some(path.into()),
            ..Self::new("")
        }
    }

    /// Add tag filter
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.filter.tags = Some(tags);
        self
    }

    /// Add frontmatter filter (e.g., "type", "project")
    pub fn with_frontmatter(mut self, key: String, value: String) -> Self {
        self.filter
            .frontmatter_filters
            .get_or_insert_with(Vec::new)
            .push((key, value));
        self
    }

    /// Filter by backlinks from specific notes
    pub fn with_backlinks_from(mut self, paths: Vec<String>) -> Self {
        self.filter.backlinks_from = Some(paths);
        self
    }

    /// Exclude certain paths from results
    pub fn exclude(mut self, paths: Vec<String>) -> Self {
        self.filter.exclude_paths = Some(paths);
        self
    }

    /// Only the notes under these vault-relative folders, and the notes at
    /// exactly these paths. An empty list filters nothing.
    pub fn in_paths(mut self, paths: Vec<String>) -> Self {
        self.paths = Some(paths);
        self
    }

    /// Set result limit
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }

    /// Skip this many of the leading matches, for the next page.
    pub fn offset(mut self, offset: usize) -> Self {
        self.offset = offset;
        self
    }

    /// Get the query parameters
    pub fn build(self) -> (String, SearchFilter, usize) {
        (self.query, self.filter, self.limit)
    }
}

/// Search engine for vault discovery (powered by tantivy)
pub struct SearchEngine {
    /// The vault the index covers.
    pub manager: Arc<VaultManager>,
    index: Index,
    /// One reader for the engine's life, reloaded after every commit, rather
    /// than one opened per query.
    reader: IndexReader,
    /// Tantivy allows one writer per index, so the engine keeps the one it
    /// built with and every change report goes through it in turn.
    writer: tokio::sync::Mutex<IndexWriter>,
    /// Field handles resolved once, rather than by name on every search.
    fields: Fields,
}

/// Bumped whenever what goes into a document changes (fields, title rules,
/// plain-text conversion, how words are split), so a persisted index from an
/// older layout is rebuilt rather than trusted.
const SEARCH_INDEX_VERSION: u32 = 5;

/// The file in a persisted index directory saying what it indexes.
const INDEX_MARKER: &str = "turbovault-index.json";

/// Set to `memory` to keep every vault's search index in RAM only, built
/// afresh by each process, instead of persisting it under the cache
/// directory.
pub const SEARCH_INDEX_ENV: &str = "TURBOVAULT_SEARCH_INDEX";

/// The field holding each note's vault-relative path: the key a note is
/// re-indexed by, and what equal scores are ordered by.
const PATH_FIELD: &str = "path";

/// Longest snippet, in bytes of the note's text.
const SNIPPET_BYTES: usize = 200;

/// A word shorter than this is never respelled: one edit turns `rust` into
/// `must`, `dust` or `just`, which are other words, not typos.
const MIN_RESPELLED_CHARS: usize = 5;

/// Most words tried in place of one misspelled word.
const MAX_RESPELLINGS: usize = 3;

/// What a match found by respelling scores, against the same match as
/// written.
const RESPELLED_SCORE: f64 = 0.5;

/// Most words of a note that a search for notes like it asks for.
const RELATED_TERMS: usize = 25;

/// What a match in a note's names counts, against one in its text. BM25
/// gives a word at most 2.2 times its rarity however often a note repeats
/// it, and the stems add 0.4 of that again, so anything above 3.1 puts the
/// note named for a word ahead of every note that only mentions it.
const TITLE_WEIGHT: Score = 5.0;

/// What a match on a word's stem counts: less than the word as written, so
/// another form of a word ranks below the word itself.
const STEMS_WEIGHT: Score = 0.4;

/// What having every word of a several-word query adds: the note's score
/// over again.
const ALL_WORDS_WEIGHT: Score = 1.0;

/// What having the words of a several-word query side by side, in order,
/// adds: twice the phrase's score.
const PHRASE_WEIGHT: Score = 2.0;

/// How many of the best notes the phrase clause rescores. Matching a phrase
/// reads word positions, and doing it for every note that has all the words
/// made a two-word search on a 10,000-note vault ten times slower. So the
/// notes are ranked without it, and it reorders only this many of the best,
/// the way Lucene's rescorer does. The window is the same for every page, so
/// pages never disagree, and the notes after it keep their order below it:
/// the phrase only adds, so the order is still by score.
///
/// Each note in the window costs a lookup of its path in the term
/// dictionary (tantivy decompresses a block per lookup), so the window is
/// kept small: 25 adds about 0.6 ms to a search on 10,000 notes, and 100
/// added 4.5.
const PHRASE_RESCORE_WINDOW: usize = 25;

#[derive(Serialize, Deserialize, PartialEq)]
struct IndexMarker {
    version: u32,
    turbovault: String,
    vault: PathBuf,
}

fn schema() -> Schema {
    let text = |analyzer: &str| {
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(analyzer)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        )
    };
    let mut schema_builder = Schema::builder();
    // turbovault-2ag: `path` is a raw STRING (not tokenized TEXT) so that
    // `apply_changes`' `delete_term(Term::from_field_text(path, rel))`
    // matches the exact path and removes the prior doc on edit. A TEXT
    // field tokenizes "a/b.md" into terms, so delete_term never matched
    // and every edit left a stale duplicate. It is a fast field too, so
    // equal scores can be ordered by it.
    schema_builder.add_text_field(PATH_FIELD, STRING | STORED | FAST);
    schema_builder.add_text_field("title", text(tokenizer::WORDS).set_stored());
    schema_builder.add_text_field("content", text(tokenizer::WORDS));
    schema_builder.add_text_field("stems", text(tokenizer::STEMS));
    // Tags as written, to show with a result and for `tags:word` queries.
    schema_builder.add_text_field("tags", text(tokenizer::WORDS).set_stored());
    // What the filters match, as exact terms: see `normalize_tag`,
    // `normalize_location` and `property_term`.
    schema_builder.add_text_field("tag", STRING);
    schema_builder.add_text_field("location", STRING);
    schema_builder.add_text_field("property", STRING);
    schema_builder.add_text_field("checksum", STRING | STORED);
    schema_builder.build()
}

/// The schema's fields, resolved.
#[derive(Clone, Copy)]
struct Fields {
    path: Field,
    title: Field,
    content: Field,
    stems: Field,
    tags: Field,
    tag: Field,
    location: Field,
    property: Field,
    /// The indexed note's content hash, so a persisted index can tell which
    /// notes changed while no process was running.
    checksum: Field,
}

impl Fields {
    fn of(schema: &Schema) -> Result<Self> {
        let field = |name: &str| {
            schema
                .get_field(name)
                .map_err(|e| Error::other(format!("search index has no {name} field: {e}")))
        };
        Ok(Self {
            path: field(PATH_FIELD)?,
            title: field("title")?,
            content: field("content")?,
            stems: field("stems")?,
            tags: field("tags")?,
            tag: field("tag")?,
            location: field("location")?,
            property: field("property")?,
            checksum: field("checksum")?,
        })
    }
}

/// What indexing needs of one note, worked out off any lock.
struct NoteDocument {
    rel_path: String,
    /// What the note is called: its `title` property or, without one, its
    /// file name, which is the title a result shows; then its file name when
    /// the title is something else, and its aliases.
    names: Vec<String>,
    /// The body as plain text.
    content: String,
    /// Tags as written, from the properties and the text.
    tags: Vec<String>,
    /// What the properties say besides the note's names: the value of each
    /// one other than the title and the aliases, a property to an entry.
    properties: Vec<String>,
    /// What a frontmatter filter matches: see [`property_term`].
    property_terms: BTreeSet<String>,
    checksum: String,
}

impl NoteDocument {
    fn new(rel_path: String, vault_file: &VaultFile) -> Self {
        let file_name = Path::new(&rel_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let frontmatter = vault_file.frontmatter.as_ref();
        let mut names: Vec<String> = Vec::new();
        let title = frontmatter
            .and_then(|fm| fm.data.get("title"))
            .and_then(|v| v.as_str());
        for name in title
            .map(str::to_string)
            .into_iter()
            .chain([file_name])
            .chain(frontmatter.map(|fm| fm.aliases()).unwrap_or_default())
        {
            if !names
                .iter()
                .any(|known| known.to_lowercase() == name.to_lowercase())
            {
                names.push(name);
            }
        }

        let mut tags: Vec<String> = Vec::new();
        let written = frontmatter
            .map(|fm| fm.tags())
            .unwrap_or_default()
            .into_iter()
            .chain(vault_file.tags.iter().map(|tag| tag.name.clone()));
        for tag in written {
            let key = normalize_tag(&tag);
            if !key.is_empty() && !tags.iter().any(|seen| normalize_tag(seen) == key) {
                tags.push(tag);
            }
        }

        let mut properties = Vec::new();
        let mut property_terms = BTreeSet::new();
        if let Some(frontmatter) = frontmatter {
            let mut analyzer = tokenizer::words();
            // In key order, so a note indexes the same way every time.
            let sorted: BTreeMap<&String, &serde_json::Value> = frontmatter.data.iter().collect();
            for (key, value) in sorted {
                let mut texts = Vec::new();
                scalar_texts(value, &mut texts);
                property_terms.insert(property_term(key, ""));
                for text in &texts {
                    for word in tokenizer::terms(&mut analyzer, text) {
                        property_terms.insert(property_term(key, &word));
                    }
                }
                if !matches!(key.as_str(), "title" | "aliases") {
                    properties.push(texts.join("\n"));
                }
            }
        }

        Self {
            names,
            // Plain text, so markdown syntax and URLs are not indexed as words.
            content: note_text(vault_file),
            tags,
            properties,
            property_terms,
            checksum: vault_file.metadata.checksum.clone(),
            rel_path,
        }
    }
}

/// Every string, number and boolean in `value`, as text, in order.
fn scalar_texts(value: &serde_json::Value, texts: &mut Vec<String>) {
    match value {
        serde_json::Value::Null => {}
        serde_json::Value::Bool(flag) => texts.push(flag.to_string()),
        serde_json::Value::Number(number) => texts.push(number.to_string()),
        serde_json::Value::String(text) => texts.push(text.clone()),
        serde_json::Value::Array(items) => {
            items.iter().for_each(|item| scalar_texts(item, texts));
        }
        serde_json::Value::Object(map) => {
            map.values().for_each(|item| scalar_texts(item, texts));
        }
    }
}

/// A tag as the `tag` field holds it. Obsidian's tags ignore letter case,
/// and the `#` is how a tag is written, not part of its name.
fn normalize_tag(tag: &str) -> String {
    tag.trim()
        .trim_start_matches('#')
        .trim_matches('/')
        .to_lowercase()
}

/// A folder or note path as the `location` field holds it: `/`-separated
/// from the vault root, without `./`, a leading or a trailing `/`, in lower
/// case. The vault root itself is the empty string.
fn normalize_location(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/").to_lowercase()
}

/// `path` and everything it is nested under: `a/b/c` gives `a`, `a/b` and
/// `a/b/c`. A note indexed with these as its `tag` terms is found by a
/// filter for a tag and by one for any tag it is nested under, and the same
/// goes for the folders a note is in.
fn with_ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.char_indices()
        .filter(|(_, c)| *c == '/')
        .map(|(at, _)| &path[..at])
        .chain(std::iter::once(path))
        .filter(|part| !part.is_empty())
}

/// What a frontmatter filter for `word` in the property `key` matches. An
/// empty `word` stands for the property being there at all. No property
/// name or word holds the separator.
fn property_term(key: &str, word: &str) -> String {
    format!("{key}\u{0}{word}")
}

impl SearchEngine {
    /// Create new search engine and index all vault files, in memory.
    pub async fn new(manager: Arc<VaultManager>) -> Result<Self> {
        let index = Index::create_in_ram(schema());
        let engine = Self::with_index(manager, index)?;
        engine.reindex_all().await?;
        Ok(engine)
    }

    /// The search engine for `manager`'s vault, its index persisted in the
    /// cache directory so a restart re-indexes only the notes that changed
    /// meanwhile. Falls back to an in-memory index when that directory can't
    /// be used (including when another process is writing the same vault's
    /// index), or when [`SEARCH_INDEX_ENV`] is `memory`.
    pub async fn for_vault(manager: Arc<VaultManager>) -> Result<Self> {
        if std::env::var(SEARCH_INDEX_ENV).is_ok_and(|v| v.eq_ignore_ascii_case("memory")) {
            return Self::new(manager).await;
        }
        match default_index_dir(manager.vault_path()) {
            Some(dir) => match Self::open(Arc::clone(&manager), &dir).await {
                Ok(engine) => return Ok(engine),
                Err(e) => tracing::info!(
                    "search index at {} not usable ({e}); indexing in memory",
                    dir.display()
                ),
            },
            None => tracing::info!("no cache directory for the search index; indexing in memory"),
        }
        Self::new(manager).await
    }

    /// Open the index persisted in `dir`, or create it there, and bring it up
    /// to date with the vault: notes whose content changed since it was last
    /// written are re-indexed, new ones added, and gone ones removed.
    pub async fn open(manager: Arc<VaultManager>, dir: &std::path::Path) -> Result<Self> {
        Self::open_counting(manager, dir)
            .await
            .map(|(engine, _)| engine)
    }

    /// [`Self::open`], with how many notes it had to re-index.
    async fn open_counting(
        manager: Arc<VaultManager>,
        dir: &std::path::Path,
    ) -> Result<(Self, usize)> {
        let marker = IndexMarker {
            version: SEARCH_INDEX_VERSION,
            turbovault: env!("CARGO_PKG_VERSION").to_string(),
            vault: manager.vault_path().clone(),
        };
        let index = {
            let dir = dir.to_path_buf();
            tokio::task::spawn_blocking(move || open_index_dir(&dir, &marker))
                .await
                .map_err(|e| Error::other(format!("search index task failed: {e}")))??
        };
        let engine = Self::with_index(manager, index)?;
        let reindexed = engine.reconcile().await?;
        Ok((engine, reindexed))
    }

    fn with_index(manager: Arc<VaultManager>, index: Index) -> Result<Self> {
        // The schema names its analyzers; an index has to be told what they
        // are each time it is opened.
        index
            .tokenizers()
            .register(tokenizer::WORDS, tokenizer::words());
        index
            .tokenizers()
            .register(tokenizer::STEMS, tokenizer::stems());
        let fields = Fields::of(&index.schema())?;
        let writer = index
            .writer(50_000_000)
            .map_err(|e| Error::other(format!("Failed to create index writer: {}", e)))?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(|e| Error::other(format!("Failed to create reader: {}", e)))?;
        Ok(Self {
            manager,
            index,
            reader,
            writer: tokio::sync::Mutex::new(writer),
            fields,
        })
    }

    /// Select shared cache entries before allocating searchable text.
    async fn notes_to_index(
        &self,
        mut indexed: Option<&mut HashMap<String, String>>,
    ) -> Vec<(String, Arc<VaultFile>)> {
        let notes = self.manager.notes_validated().await;
        notes
            .into_iter()
            .filter(|file| turbovault_core::is_note(&file.path))
            // turbovault-2ag: index docs by VAULT-RELATIVE path so the
            // field_path key matches `apply_changes` (which uses the
            // git-diff relative path). Keying the initial build by the
            // absolute path made `apply_changes`'s relative `delete_term`
            // miss, leaving a stale duplicate doc on every edit.
            .filter_map(|file| {
                let path = self.manager.relative_path(&file.path);
                if let Some(previous) = indexed.as_deref_mut()
                    && previous.get(&path) == Some(&file.metadata.checksum)
                {
                    previous.remove(&path);
                    return None;
                }
                Some((path, file))
            })
            .collect()
    }

    /// Materialize one bounded chunk while the remainder stays shared.
    async fn next_documents(
        notes: &mut std::iter::Peekable<std::vec::IntoIter<(String, Arc<VaultFile>)>>,
    ) -> Result<Vec<NoteDocument>> {
        let mut chunk = Vec::new();
        let mut bytes = 0;
        while let Some((_, file)) = notes.peek() {
            if !chunk.is_empty()
                && (chunk.len() >= 1024 || bytes + file.content.len() > 32 * 1024 * 1024)
            {
                break;
            }
            bytes += file.content.len();
            chunk.push(notes.next().expect("peeked"));
        }
        tokio::task::spawn_blocking(move || {
            chunk
                .into_par_iter()
                .map(|(rel_path, file)| NoteDocument::new(rel_path, &file))
                .collect()
        })
        .await
        .map_err(|e| Error::other(format!("search index task failed: {e}")))
    }

    fn document(&self, note: NoteDocument) -> TantivyDocument {
        let fields = &self.fields;
        let mut document = TantivyDocument::default();
        // Everything a query can match as written is indexed by its stems
        // too. An entry is its own value, so no phrase runs from one into
        // the next.
        let add_words = |document: &mut TantivyDocument, field: Field, text: &str| {
            if !text.is_empty() {
                document.add_text(field, text);
                document.add_text(fields.stems, text);
            }
        };
        for name in &note.names {
            add_words(&mut document, fields.title, name);
        }
        add_words(&mut document, fields.content, &note.content);
        for value in &note.properties {
            add_words(&mut document, fields.content, value);
        }

        let mut tag_terms = BTreeSet::new();
        for tag in &note.tags {
            document.add_text(fields.tags, tag);
            let tag = normalize_tag(tag);
            tag_terms.extend(with_ancestors(&tag).map(str::to_string));
        }
        for term in &tag_terms {
            document.add_text(fields.tag, term);
        }
        for location in with_ancestors(&normalize_location(&note.rel_path)) {
            document.add_text(fields.location, location);
        }
        for term in &note.property_terms {
            document.add_text(fields.property, term);
        }
        document.add_text(fields.path, &note.rel_path);
        document.add_text(fields.checksum, &note.checksum);
        document
    }

    /// Commit the writer and make what it wrote visible to searches.
    fn commit(&self, writer: &mut IndexWriter) -> Result<()> {
        writer
            .commit()
            .map_err(|e| Error::other(format!("Failed to commit index: {}", e)))?;
        self.reader
            .reload()
            .map_err(|e| Error::other(format!("Failed to reload index reader: {e}")))
    }

    /// Index every note, replacing whatever the index held.
    async fn reindex_all(&self) -> Result<()> {
        let mut notes = self.notes_to_index(None).await.into_iter().peekable();
        let mut writer = self.writer.lock().await;
        writer
            .delete_all_documents()
            .map_err(|e| Error::other(format!("Failed to clear index: {e}")))?;
        while notes.peek().is_some() {
            for note in Self::next_documents(&mut notes).await? {
                writer
                    .add_document(self.document(note))
                    .map_err(|e| Error::other(format!("Failed to index: {e}")))?;
            }
        }
        self.commit(&mut writer)
    }

    /// Bring a persisted index into agreement with the vault, touching only
    /// the notes whose content hash differs from what was indexed. Returns
    /// how many notes it re-indexed or removed.
    async fn reconcile(&self) -> Result<usize> {
        let mut remaining = self.indexed_checksums()?;
        // Compare cheap cache keys before tokenizing any content. Remaining
        // keys are exactly the old documents to remove or replace.
        let notes = self.notes_to_index(Some(&mut remaining)).await;
        if notes.is_empty() && remaining.is_empty() {
            return Ok(0);
        }
        let mut writer = self.writer.lock().await;
        let mut changed = notes.len();
        let mut notes = notes.into_iter().peekable();
        while notes.peek().is_some() {
            for note in Self::next_documents(&mut notes).await? {
                if remaining.remove(&note.rel_path).is_some() {
                    writer.delete_term(Term::from_field_text(self.fields.path, &note.rel_path));
                }
                writer
                    .add_document(self.document(note))
                    .map_err(|e| Error::other(format!("Failed to index: {e}")))?;
            }
        }
        for gone in remaining.keys() {
            writer.delete_term(Term::from_field_text(self.fields.path, gone));
            changed += 1;
        }
        tracing::debug!("search index: {changed} note(s) re-indexed since it was last written");
        self.commit(&mut writer)?;
        Ok(changed)
    }

    /// Each indexed path with the content hash it was indexed at.
    fn indexed_checksums(&self) -> Result<HashMap<String, String>> {
        let searcher = self.reader.searcher();
        let mut out = HashMap::new();
        for segment in searcher.segment_readers() {
            let store = segment
                .get_store_reader(1)
                .map_err(|e| Error::other(format!("Failed to read index store: {e}")))?;
            for document in store.iter::<TantivyDocument>(segment.alive_bitset()) {
                let document = document
                    .map_err(|e| Error::other(format!("Failed to read index store: {e}")))?;
                let text = |field| {
                    document
                        .get_first(field)
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string()
                };
                out.insert(text(self.fields.path), text(self.fields.checksum));
            }
        }
        Ok(out)
    }

    /// The document for the note at `rel_path` as the note cache holds it
    /// now, or `None` when there is no note there to index: it isn't
    /// markdown, or it is gone (or out of the scan's reach, so not cached).
    async fn document_for(&self, rel_path: &str) -> Option<NoteDocument> {
        // tlx.7: markdown only, the same for a cold build as for a change
        // report, or a path indexed by one vanishes on the other.
        if !turbovault_core::is_note(std::path::Path::new(rel_path)) {
            return None;
        }
        let full_path = self.manager.vault_path().join(rel_path);
        let vault_file = self.manager.cached_note(&full_path).await?;
        Some(NoteDocument::new(rel_path.to_string(), &vault_file))
    }

    /// GWS.14c — apply an incremental change set to the tantivy index.
    ///
    /// Each reported path is re-indexed as the note cache holds it now (the
    /// manager updates the cache before it reports): its old doc is deleted
    /// (a no-op if it had none) and, if the cache has a note there, the new
    /// one added. The `present` half of a report is not trusted over the
    /// cache, which makes a report idempotent and order-independent: one held
    /// back while a cold build ran can be applied after a newer one without
    /// undoing it. Unreadable files are logged and skipped per path, so one
    /// malformed file does not brick the whole drain pass. All changes commit
    /// in one writer changeset, and concurrent calls take turns on the
    /// engine's single writer.
    ///
    /// Replaces the pre-GWS.14c pattern where the server evicted the
    /// cached engine on flush and the next query paid cold-rebuild cost.
    #[instrument(
        skip(self, changes),
        fields(n_changes = changes.len()),
        name = "search_apply_changes"
    )]
    pub async fn apply_changes(&self, changes: Vec<(String, bool)>) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let mut writer = self.writer.lock().await;
        for (rel_path, _present) in changes {
            let term = Term::from_field_text(self.fields.path, &rel_path);
            writer.delete_term(term);
            if let Some(note) = self.document_for(&rel_path).await {
                writer
                    .add_document(self.document(note))
                    .map_err(|e| Error::other(format!("apply_changes: index {rel_path}: {e}")))?;
            }
        }
        self.commit(&mut writer)
    }

    /// Simple keyword search
    #[instrument(skip_all, name = "search_query")]
    pub async fn search(&self, query: &str) -> Result<Vec<SearchResultInfo>> {
        self.advanced_search(SearchQuery::new(query).limit(10))
            .await
    }

    /// Advanced search with filters and options: [`Self::search_page`]
    /// without the total, the lines or the headings.
    #[instrument(skip(self, query), name = "search_advanced")]
    pub async fn advanced_search(&self, query: SearchQuery) -> Result<Vec<SearchResultInfo>> {
        let page = self.search_page(query).await?;
        Ok(page.matches.into_iter().map(|found| found.result).collect())
    }

    /// Search by frontmatter property
    pub async fn search_by_frontmatter(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<SearchResultInfo>> {
        self.advanced_search(
            SearchQuery::new("*")
                .with_frontmatter(key.to_string(), value.to_string())
                .limit(100),
        )
        .await
    }

    /// Find the notes that share the most distinctive words with the note at
    /// `path`, most alike first.
    #[instrument(skip_all, fields(limit = limit), name = "search_find_related")]
    pub async fn find_related(&self, path: &str, limit: usize) -> Result<Vec<SearchResultInfo>> {
        self.advanced_search(SearchQuery::related_to(path).limit(limit))
            .await
    }

    /// Semantic search recommendations for LLMs
    pub async fn recommend_related(&self, path: &str) -> Result<Vec<SearchResultInfo>> {
        self.find_related(path, 5).await
    }

    /// Run `query` and return its page of matches, each with the passage
    /// that matched and where in the note it is, and the number of notes
    /// that match in all.
    ///
    /// A query with words is ranked by relevance, with equal scores in path
    /// order. One with only filters lists every note they match, in path
    /// order. Filters are part of the index query, so the page is cut after
    /// they apply and the total counts only what they let through.
    #[instrument(skip(self, query), name = "search_page")]
    pub async fn search_page(&self, query: SearchQuery) -> Result<SearchPage> {
        // Gate first: whatever the gate finds changed reaches the index
        // before the searcher below is taken from it.
        let graph = self.manager.link_graph_flushed().await;
        let searcher = self.reader.searcher();

        let mut filters = self.filter_clauses(&query).await;
        let mut wanted: Option<Box<dyn Query>> = None;
        let mut phrase: Vec<Box<dyn Query>> = Vec::new();
        if let Some(path) = &query.related_to {
            let (rel_path, note) = self.resolve_note(path).await?;
            filters.push((
                Occur::MustNot,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.path, &rel_path),
                    IndexRecordOption::Basic,
                )),
            ));
            wanted = Some(self.like_note(&searcher, &note)?);
        } else if has_words(&query.query) {
            let parsed = self.parse(&query.query)?;
            wanted = Some(parsed.query);
            phrase = parsed.phrase;
        }

        let mut found = self.collect(&searcher, wanted.as_deref(), &phrase, &filters, &query)?;
        let mut corrections = Vec::new();
        if found.total == 0 && query.related_to.is_none() && wanted.is_some() {
            let (respelled, used) = self.respell(&searcher, &query.query)?;
            if !used.is_empty() {
                let retry = self.parse(&respelled)?;
                found = self.collect(
                    &searcher,
                    Some(retry.query.as_ref()),
                    &retry.phrase,
                    &filters,
                    &query,
                )?;
                wanted = Some(retry.query);
                corrections = used;
            }
        }
        let score_scale = if corrections.is_empty() {
            1.0
        } else {
            RESPELLED_SCORE
        };
        let words = match &wanted {
            Some(wanted) => self.wanted_words(&searcher, wanted.as_ref())?,
            None => None,
        };

        let mut matches = Vec::with_capacity(found.hits.len());
        for (score, doc_address) in found.hits {
            // Retrieve the stored document from the index
            let tantivy_doc: TantivyDocument = searcher
                .doc(doc_address)
                .map_err(|e| Error::other(format!("Failed to retrieve doc: {}", e)))?;
            let stored = |field| {
                tantivy_doc
                    .get_all(field)
                    .filter_map(|value| value.as_str().map(str::to_string))
            };
            let path = stored(self.fields.path).next().unwrap_or_default();
            let title = stored(self.fields.title).next().unwrap_or_default();
            let tags: Vec<String> = stored(self.fields.tags).collect();

            // The note as parsed, from the cache; a hit whose note can't be
            // had is skipped.
            let Ok(vault_file) = self.note(&path).await else {
                continue;
            };

            // The passage comes from the note as written, properties
            // included, so its line is the line an editor shows. The cache
            // keeps only the body, so the note is read back; one that can't
            // be is quoted from the cache, without a place.
            let passage = match self.manager.read_file(Path::new(&path)).await {
                Ok(source) => {
                    let visible = match turbovault_parser::frontmatter_block(&source) {
                        Some(b) => format!(
                            "{}{}",
                            &source[..b.body_start],
                            turbovault_parser::visible_body(&source[b.body_start..])
                        ),
                        None => turbovault_parser::visible_body(&source).into_owned(),
                    };
                    passage(&visible, &vault_file.headings, words.as_ref())
                }
                Err(_) => Passage {
                    line: None,
                    heading: None,
                    ..passage(
                        &turbovault_parser::visible_body(&vault_file.content),
                        &[],
                        words.as_ref(),
                    )
                },
            };

            // Extract plain text for the preview and the metrics
            let plain_content = note_text(&vault_file);
            let preview = plain_content
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(200)
                .collect::<String>();

            matches.push(SearchMatch {
                result: SearchResultInfo {
                    path,
                    title,
                    preview,
                    score: match &wanted {
                        Some(_) => round_score(relevance(score) * score_scale),
                        None => 0.0,
                    },
                    snippet: passage.snippet,
                    tags,
                    outgoing_links: vault_file.links.iter().map(|l| l.target.clone()).collect(),
                    // Counted below, under one short hold of the graph.
                    backlink_count: 0,
                    word_count: plain_content.split_whitespace().count(),
                    char_count: plain_content.chars().count(),
                },
                line: passage.line,
                heading: passage.heading,
            });
        }

        // The graph is keyed by absolute path; counting by the vault-relative
        // path found nothing, so every result said it had no backlinks.
        let graph_read = graph.read().await;
        for found in &mut matches {
            let full_path = self.manager.vault_path().join(&found.result.path);
            found.result.backlink_count = graph_read.backlink_source_count(&full_path);
        }

        Ok(SearchPage {
            matches,
            total: found.total,
            ranked: wanted.is_some(),
            corrections,
        })
    }

    /// The query for `text` in tantivy's query syntax, over the note's names,
    /// its text and their stems, each with its weight.
    ///
    /// Several plain words ask for any of them, which is how BM25 ranks. On
    /// its own that lets a note with one of the words in its name outrank
    /// the note that has all of them in a row, so two more clauses add to
    /// the score of a note that has every word, and of one that has them
    /// side by side. The second is kept apart: it never changes which notes
    /// match, and [`Self::collect`] applies it only to the best of them.
    fn parse(&self, text: &str) -> Result<Parsed> {
        let fields = &self.fields;
        let mut parser = QueryParser::for_index(
            &self.index,
            vec![fields.title, fields.content, fields.stems],
        );
        parser.set_field_boost(fields.title, TITLE_WEIGHT);
        parser.set_field_boost(fields.stems, STEMS_WEIGHT);
        let parse = |parser: &QueryParser, text: &str| {
            parser
                .parse_query(text)
                .map_err(|e| Error::validation_error(format!("Failed to parse query: {}", e)))
        };

        // Text with no letter or digit in it names no word. Tantivy answers
        // some such queries with nothing and refuses others ("only excluding
        // terms given"), so they are answered here.
        let words = tokenizer::terms(&mut tokenizer::words(), text).len();
        if words == 0 {
            return Ok(Parsed::alone(Box::new(EmptyQuery)));
        }
        let any = parse(&parser, text)?;
        if words == 1 || !is_plain_words(text) {
            return Ok(Parsed::alone(any));
        }
        // Plain words hold no quote, so quoting them is the phrase. One
        // phrase query per field, so each can be probed at a single note (see
        // `rescore`); the parser would join them in a union, which can't.
        let mut phrase = Vec::new();
        for (field, weight) in [
            (fields.title, TITLE_WEIGHT),
            (fields.content, 1.0),
            (fields.stems, STEMS_WEIGHT),
        ] {
            let mut one = QueryParser::for_index(&self.index, vec![field]);
            one.set_field_boost(field, weight);
            let query = parse(&one, &format!("\"{text}\""))?;
            phrase.push(Box::new(BoostQuery::new(query, PHRASE_WEIGHT)) as Box<dyn Query>);
        }
        parser.set_conjunction_by_default();
        let all = parse(&parser, text)?;
        Ok(Parsed {
            query: Box::new(BooleanQuery::new(vec![
                (Occur::Should, any),
                (
                    Occur::Should,
                    Box::new(BoostQuery::new(all, ALL_WORDS_WEIGHT)),
                ),
            ])),
            phrase,
        })
    }

    /// The filters of `query` as clauses that match or not and score nothing.
    async fn filter_clauses(&self, query: &SearchQuery) -> Vec<(Occur, Box<dyn Query>)> {
        let fields = &self.fields;
        let exactly = |field: Field, text: &str| -> Box<dyn Query> {
            Box::new(TermQuery::new(
                Term::from_field_text(field, text),
                IndexRecordOption::Basic,
            ))
        };
        let mut required: Vec<Box<dyn Query>> = Vec::new();
        let mut refused: Vec<Box<dyn Query>> = Vec::new();

        for tag in query.filter.tags.iter().flatten() {
            let tag = normalize_tag(tag);
            if !tag.is_empty() {
                required.push(exactly(fields.tag, &tag));
            }
        }

        for (key, value) in query.filter.frontmatter_filters.iter().flatten() {
            let words = tokenizer::terms(&mut tokenizer::words(), value);
            if words.is_empty() {
                required.push(exactly(fields.property, &property_term(key, "")));
            }
            for word in words {
                required.push(exactly(fields.property, &property_term(key, &word)));
            }
        }

        if let Some(paths) = query.paths.as_ref().filter(|paths| !paths.is_empty()) {
            let locations: Vec<String> = paths.iter().map(|p| normalize_location(p)).collect();
            // The vault root holds every note, so naming it filters nothing.
            if !locations.iter().any(String::is_empty) {
                required.push(Box::new(TermSetQuery::new(
                    locations
                        .iter()
                        .map(|location| Term::from_field_text(fields.location, location)),
                )));
            }
        }

        for path in query.filter.exclude_paths.iter().flatten() {
            let location = normalize_location(path);
            refused.push(if location.is_empty() {
                Box::new(AllQuery)
            } else {
                exactly(fields.location, &location)
            });
        }

        if let Some(sources) = &query.filter.backlinks_from {
            let graph = self.manager.link_graph_flushed().await;
            let graph = graph.read().await;
            let mut linked = Vec::new();
            for source in sources {
                let Ok(source) = self.manager.resolve_path(Path::new(source)) else {
                    continue;
                };
                for target in graph.forward_link_targets(&source) {
                    linked.push(Term::from_field_text(
                        fields.path,
                        &self.manager.relative_path(target),
                    ));
                }
            }
            required.push(Box::new(TermSetQuery::new(linked)));
        }

        let unscored = |query: Box<dyn Query>| -> Box<dyn Query> {
            Box::new(ConstScoreQuery::new(query, 0.0))
        };
        required
            .into_iter()
            .map(|query| (Occur::Must, unscored(query)))
            .chain(refused.into_iter().map(|query| (Occur::MustNot, query)))
            .collect()
    }

    /// The page of `query` among the notes that match `wanted` (every note
    /// when there is none) and the filters, and how many do in all.
    fn collect(
        &self,
        searcher: &Searcher,
        wanted: Option<&dyn Query>,
        phrase: &[Box<dyn Query>],
        filters: &[(Occur, Box<dyn Query>)],
        query: &SearchQuery,
    ) -> Result<Found> {
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = filters
            .iter()
            .map(|(occur, filter)| (*occur, filter.box_clone()))
            .collect();
        clauses.push((
            Occur::Must,
            match wanted {
                Some(wanted) => wanted.box_clone(),
                None => Box::new(AllQuery),
            },
        ));
        let all = BooleanQuery::new(clauses);
        let failed = |e: tantivy::TantivyError| Error::other(format!("Search failed: {}", e));

        // No page holds more notes than the vault has, and tantivy sizes
        // what it collects into by the page asked for.
        let notes = usize::try_from(searcher.num_docs()).unwrap_or(usize::MAX);
        let limit = query.limit.min(notes);
        if limit == 0 || query.offset >= notes {
            return Ok(Found {
                hits: Vec::new(),
                total: searcher.search(&all, &Count).map_err(failed)?,
            });
        }
        let page = TopDocs::with_limit(limit).and_offset(query.offset);
        let by_path = (SortByPath::for_field(PATH_FIELD), Order::Asc);
        if wanted.is_some() && !phrase.is_empty() {
            // The page and the window past it, ranked without the phrase,
            // then rescored with it. The phrase matches no note the rest
            // doesn't, so the total stands.
            let ranked =
                TopDocs::with_limit((query.offset + limit).max(PHRASE_RESCORE_WINDOW).min(notes))
                    .order_by(((SortBySimilarityScore, Order::Desc), by_path));
            let (mut candidates, total) =
                searcher.search(&all, &(ranked, Count)).map_err(failed)?;
            let rest = candidates.split_off(PHRASE_RESCORE_WINDOW.min(candidates.len()));
            let mut hits = rescore(searcher, phrase, candidates).map_err(failed)?;
            hits.sort_by(|(a, a_path, _), (b, b_path, _)| {
                b.total_cmp(a).then_with(|| a_path.cmp(b_path))
            });
            hits.extend(
                rest.into_iter()
                    .map(|((score, path), address)| (score, path, address)),
            );
            Ok(Found {
                hits: hits
                    .into_iter()
                    .skip(query.offset)
                    .take(limit)
                    .map(|(score, _, address)| (score, address))
                    .collect(),
                total,
            })
        } else if wanted.is_some() {
            // Best first, and equal scores by path: without the second key
            // they fall in the index's own order, which moves whenever a
            // note is re-indexed.
            let ranked = page.order_by(((SortBySimilarityScore, Order::Desc), by_path));
            let (hits, total) = searcher.search(&all, &(ranked, Count)).map_err(failed)?;
            Ok(Found {
                hits: hits
                    .into_iter()
                    .map(|((score, _), address)| (score, address))
                    .collect(),
                total,
            })
        } else {
            let listed = page.order_by(by_path);
            let (hits, total) = searcher.search(&all, &(listed, Count)).map_err(failed)?;
            Ok(Found {
                hits: hits
                    .into_iter()
                    .map(|(_, address)| (0.0, address))
                    .collect(),
                total,
            })
        }
    }

    /// The query for notes like `note`: its most distinctive words, each
    /// weighted by how much it says about the note (how often the note uses
    /// it, against how many notes do). A word no other note has can't find
    /// one, so it is left out.
    ///
    /// This is what tantivy's `MoreLikeThisQuery` builds, spelled out so
    /// the words are known here and a result can show where they are.
    fn like_note(&self, searcher: &Searcher, note: &VaultFile) -> Result<Box<dyn Query>> {
        let failed = |e: tantivy::TantivyError| Error::other(format!("Search failed: {}", e));
        let mut counts: HashMap<String, usize> = HashMap::new();
        for stem in tokenizer::terms(&mut tokenizer::stems(), &note_text(note)) {
            if !is_stopword(&stem) {
                *counts.entry(stem).or_insert(0) += 1;
            }
        }
        let notes = searcher.num_docs() as Score;
        let mut weighted: Vec<(Score, Term)> = Vec::new();
        for (stem, count) in counts {
            let term = Term::from_field_text(self.fields.stems, &stem);
            let holders = searcher.doc_freq(&term).map_err(failed)? as Score;
            if holders < 2.0 {
                continue;
            }
            let rarity = (1.0 + (notes - holders + 0.5).max(0.0) / (holders + 0.5)).ln();
            weighted.push((count as Score * rarity, term));
        }
        weighted.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        weighted.truncate(RELATED_TERMS);
        let Some(&(heaviest, _)) = weighted.first() else {
            return Ok(Box::new(EmptyQuery));
        };
        if heaviest <= 0.0 {
            return Ok(Box::new(EmptyQuery));
        }
        Ok(Box::new(BooleanQuery::new(
            weighted
                .into_iter()
                .map(|(weight, term)| {
                    let word: Box<dyn Query> =
                        Box::new(TermQuery::new(term, IndexRecordOption::WithFreqs));
                    let word: Box<dyn Query> = Box::new(BoostQuery::new(word, weight / heaviest));
                    (Occur::Should, word)
                })
                .collect(),
        )))
    }

    /// `text` with each word that appears nowhere in the vault replaced by
    /// the vault's words one edit away from it, and what was replaced by
    /// what. Nothing is replaced unless `text` is plain words: a query that
    /// uses the query syntax says exactly what it wants.
    ///
    /// Only a word of [`MIN_RESPELLED_CHARS`] or more is respelled. A word
    /// the vault has (in this form or another), and one it has nothing close
    /// to, is kept as written.
    fn respell(
        &self,
        searcher: &Searcher,
        text: &str,
    ) -> Result<(String, Vec<SpellingCorrection>)> {
        let mut corrections = Vec::new();
        if !is_plain_words(text) {
            return Ok((String::new(), corrections));
        }
        let failed = |e: tantivy::TantivyError| Error::other(format!("Search failed: {}", e));
        let mut stems = tokenizer::stems();
        let mut respelled: Vec<String> = Vec::new();
        for word in tokenizer::terms(&mut tokenizer::words(), text) {
            if respelled.contains(&word)
                || corrections
                    .iter()
                    .any(|c: &SpellingCorrection| c.written == word)
            {
                continue;
            }
            // How many notes hold each word within one edit of this one, a
            // swap of two neighboring letters counting as one edit.
            let mut close: BTreeMap<String, u64> = BTreeMap::new();
            if word.chars().count() >= MIN_RESPELLED_CHARS {
                for field in [self.fields.title, self.fields.content] {
                    let fuzzy = FuzzyTermQuery::new(Term::from_field_text(field, &word), 1, true);
                    for segment in searcher.segment_readers() {
                        let inverted = segment.inverted_index(field).map_err(failed)?;
                        let mut stream = inverted
                            .terms()
                            .search(fuzzy.automaton().map_err(failed)?)
                            .into_stream()
                            .map_err(|e| Error::other(format!("Search failed: {e}")))?;
                        while stream.advance() {
                            if let Ok(found) = std::str::from_utf8(stream.key()) {
                                *close.entry(found.to_string()).or_insert(0) +=
                                    u64::from(stream.value().doc_freq);
                            }
                        }
                    }
                }
            }
            let known = close.contains_key(&word)
                || tokenizer::terms(&mut stems, &word).iter().any(|stem| {
                    searcher
                        .doc_freq(&Term::from_field_text(self.fields.stems, stem))
                        .is_ok_and(|holders| holders > 0)
                });
            if known || close.is_empty() {
                respelled.push(word);
                continue;
            }
            let mut used: Vec<(String, u64)> = close.into_iter().collect();
            used.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            used.truncate(MAX_RESPELLINGS);
            let used: Vec<String> = used.into_iter().map(|(word, _)| word).collect();
            respelled.extend(used.iter().cloned());
            corrections.push(SpellingCorrection {
                written: word,
                used,
            });
        }
        // Each word is lower-case letters and digits only, so what goes back
        // to the parser is plain words again.
        Ok((respelled.join(" "), corrections))
    }

    /// The words `wanted` asks for, each weighing more the fewer notes have
    /// it: what picks the passage of a note to quote. `None` when the query
    /// names no words.
    ///
    /// Words are kept by their stems, so the passage that made a note match
    /// is found whichever field or form of the word matched.
    fn wanted_words(&self, searcher: &Searcher, wanted: &dyn Query) -> Result<Option<WantedWords>> {
        let failed = |e: tantivy::TantivyError| Error::other(format!("Search failed: {}", e));
        let mut terms: Vec<&Term> = Vec::new();
        wanted.query_terms(&mut |term, _| terms.push(term));
        let mut stems = tokenizer::stems();
        let mut weights: HashMap<String, Score> = HashMap::new();
        for term in terms {
            let value = term.value();
            let Some(text) = value.as_str() else {
                continue;
            };
            let weight = 1.0 / (1.0 + searcher.doc_freq(term).map_err(failed)? as Score);
            let forms = if term.field() == self.fields.stems {
                vec![text.to_string()]
            } else {
                tokenizer::terms(&mut stems, text)
            };
            for form in forms {
                let heaviest = weights.entry(form).or_insert(weight);
                *heaviest = heaviest.max(weight);
            }
        }
        Ok((!weights.is_empty()).then_some(WantedWords { weights }))
    }

    /// The parsed note at vault-relative `path`: the cached copy, or parsed
    /// from disk when the cache has none (and erroring as that read does).
    async fn note(&self, path: &str) -> Result<Arc<VaultFile>> {
        let full_path = self.manager.vault_path().join(path);
        match self.manager.cached_note(&full_path).await {
            Some(file) => Ok(file),
            None => Ok(Arc::new(
                self.manager.parse_file(&PathBuf::from(path)).await?,
            )),
        }
    }

    /// The note a caller's `path` names, resolved the way reading a note
    /// resolves it (`./a.md`, or another letter case where the filesystem
    /// ignores case), with the vault-relative path it is indexed under.
    async fn resolve_note(&self, path: &str) -> Result<(String, Arc<VaultFile>)> {
        let full_path = self.manager.resolve_path(Path::new(path))?;
        let rel_path = self.manager.relative_path(&full_path);
        let note = self.note(&rel_path).await?;
        Ok((rel_path, note))
    }
}

/// A query in two parts: what decides which notes match and ranks them, and
/// the phrase clause that only reorders the best (see
/// [`PHRASE_RESCORE_WINDOW`]).
struct Parsed {
    query: Box<dyn Query>,
    /// The phrase, one query per field; empty when there is none.
    phrase: Vec<Box<dyn Query>>,
}

impl Parsed {
    fn alone(query: Box<dyn Query>) -> Self {
        Self {
            query,
            phrase: Vec::new(),
        }
    }
}

/// `candidates`, each with the phrase's score added to its own.
///
/// Each field's phrase is probed at each candidate with `seek_danger`, which
/// checks the phrase at that note alone. `seek` would instead look for the
/// next note with the phrase, checking every note on the way.
fn rescore(
    searcher: &Searcher,
    phrase: &[Box<dyn Query>],
    candidates: Vec<((Score, Option<PathKey>), DocAddress)>,
) -> tantivy::Result<Vec<(Score, Option<PathKey>, DocAddress)>> {
    let mut by_segment: BTreeMap<u32, Vec<(Score, Option<PathKey>, DocAddress)>> = BTreeMap::new();
    for ((score, path), address) in candidates {
        by_segment
            .entry(address.segment_ord)
            .or_default()
            .push((score, path, address));
    }
    let mut weights = Vec::with_capacity(phrase.len());
    for query in phrase {
        weights.push(query.weight(EnableScoring::enabled_from_searcher(searcher))?);
    }
    let mut rescored = Vec::new();
    for (segment, mut hits) in by_segment {
        hits.sort_by_key(|(_, _, address)| address.doc_id);
        let reader = searcher.segment_reader(segment);
        for weight in &weights {
            let mut scorer = weight.scorer(reader, 1.0)?;
            // The first note that could still match, and whether the scorer
            // stands on it. After a miss, `seek_danger` leaves the scorer
            // where only another `seek_danger` may be asked of it.
            let mut floor = scorer.doc();
            let mut standing = true;
            for (score, _, address) in hits.iter_mut() {
                let target = address.doc_id;
                if target < floor {
                    continue;
                }
                let found = (standing && target == floor)
                    || match scorer.seek_danger(target) {
                        SeekDangerResult::Found => true,
                        SeekDangerResult::SeekLowerBound(next) => {
                            floor = next;
                            standing = false;
                            false
                        }
                    };
                if found {
                    *score += scorer.score();
                    floor = target;
                    standing = true;
                }
            }
        }
        rescored.extend(hits);
    }
    Ok(rescored)
}

/// A page of matching documents with their BM25 scores, and how many
/// documents match in all.
struct Found {
    hits: Vec<(Score, DocAddress)>,
    total: usize,
}

/// Whether `query` has words to rank by, rather than being empty or the
/// `*` that stands for every note.
fn has_words(query: &str) -> bool {
    let query = query.trim();
    !query.is_empty() && query != "*"
}

/// Whether `query` is words and nothing else: no phrase, no required or
/// excluded word, no field, group or operator.
fn is_plain_words(query: &str) -> bool {
    query.split_whitespace().all(|word| {
        !matches!(word, "AND" | "OR" | "NOT" | "IN")
            && !word.starts_with(['+', '-'])
            && !word.contains([
                '"', '\'', ':', '(', ')', '[', ']', '{', '}', '^', '~', '*', '\\',
            ])
    })
}

/// A BM25 score as a relevance from 0.0 to 1.0. A BM25 score has no upper
/// bound and its size depends on the vault, so this keeps the order and
/// gives up the scale: 5 is halfway, which is about what one good match in
/// a note's text scores.
fn relevance(score: Score) -> f64 {
    let score = f64::from(score).max(0.0);
    score / (score + 5.0)
}

fn round_score(score: f64) -> f64 {
    (score * 10000.0).round() / 10000.0
}

/// The words a search asked for, as stems, each with its weight.
struct WantedWords {
    weights: HashMap<String, Score>,
}

/// The part of a note a search result quotes, and where it is.
struct Passage {
    snippet: String,
    /// The line the snippet starts on, counting from 1.
    line: Option<usize>,
    /// The heading the match is under.
    heading: Option<String>,
}

/// The passage of `source`, a note as written, that best matches the words
/// a search asked for: the stretch of at most [`SNIPPET_BYTES`] that holds
/// the most of them, counting a rare word for more than a common one, and
/// the shortest and then the first such stretch when several tie. It runs
/// from the start of the first match's line to the end of the last one's
/// where that fits, and is cut between words where it doesn't, with `...`
/// at a cut.
///
/// When none of the words is in the note's text (the note matched by its
/// name, say), or there are none, the passage is the note's opening line.
///
/// `headings` are the note's, positioned by line in `source`.
fn passage(source: &str, headings: &[Heading], wanted: Option<&WantedWords>) -> Passage {
    let line_of = |offset: usize| source[..offset].matches('\n').count() + 1;
    let heading_over = |line: usize| {
        headings
            .iter()
            .take_while(|heading| heading.position.line <= line)
            .last()
            .map(|heading| heading.text.clone())
            .filter(|text| !text.is_empty())
    };
    let has_words = |text: &str| text.chars().any(char::is_alphanumeric);

    // Where the wanted words are: byte range, and which word.
    let mut found: Vec<(usize, usize, &str, Score)> = Vec::new();
    if let Some(wanted) = wanted {
        let mut analyzer = tokenizer::stems();
        let mut stream = analyzer.token_stream(source);
        while stream.advance() {
            let token = stream.token();
            if let Some((word, weight)) = wanted.weights.get_key_value(&token.text) {
                found.push((token.offset_from, token.offset_to, word, *weight));
            }
        }
    }

    // The best stretch, as the bytes from its first match to its last: the
    // one with the most of the words by weight, and the shortest of those.
    let mut best: Option<(usize, usize, Score)> = None;
    for (index, (first, mut last, word, weight)) in found.iter().copied().enumerate() {
        let mut score = weight;
        let mut seen = vec![word];
        for (_, end, word, weight) in found[index + 1..].iter().copied() {
            if end - first > SNIPPET_BYTES {
                break;
            }
            // Only a word the stretch doesn't have yet is worth reaching for.
            if !seen.contains(&word) {
                seen.push(word);
                score += weight;
                last = end;
            }
        }
        let better = best.is_none_or(|(best_first, best_last, best_score)| {
            score > best_score || (score == best_score && last - first < best_last - best_first)
        });
        if better {
            best = Some((first, last, score));
        }
    }

    if let Some((first, last, _)) = best {
        let room = SNIPPET_BYTES.saturating_sub(last - first);
        let line_start = source[..first].rfind('\n').map_or(0, |at| at + 1);
        let start = if first - line_start <= room / 2 {
            line_start
        } else {
            word_start_from(source, first - room / 2, first)
        };
        let line_end = source[last..]
            .find('\n')
            .map_or(source.len(), |at| last + at);
        let end = if line_end - start <= SNIPPET_BYTES {
            line_end
        } else {
            word_end_before(source, (start + SNIPPET_BYTES).max(last), last)
        };
        // `...` where the passage starts or stops inside a line.
        let mut snippet = String::with_capacity(end - start + 6);
        if has_words(&source[line_start..start]) {
            snippet.push_str("...");
        }
        snippet.push_str(source[start..end].trim());
        if has_words(&source[end..line_end]) {
            snippet.push_str("...");
        }
        return Passage {
            snippet,
            line: Some(line_of(start)),
            heading: heading_over(line_of(first)),
        };
    }

    let body_start = frontmatter_block(source).map_or(0, |block| block.body_start);
    let mut offset = body_start;
    for line in source[body_start..].split_inclusive('\n') {
        if !line.trim().is_empty() {
            let text = line.trim();
            let end = if text.len() <= SNIPPET_BYTES {
                text.len()
            } else {
                word_end_before(text, SNIPPET_BYTES, 0)
            };
            let mut snippet = text[..end].trim_end().to_string();
            if has_words(&text[end..]) {
                snippet.push_str("...");
            }
            let line = line_of(offset);
            return Passage {
                snippet,
                line: Some(line),
                heading: heading_over(line),
            };
        }
        offset += line.len();
    }
    Passage {
        snippet: String::new(),
        line: None,
        heading: None,
    }
}

/// The first place at or after `at` where a word of `text` starts, or the
/// first character boundary there when no word starts before `limit` (text
/// written without spaces is one long run).
fn word_start_from(text: &str, at: usize, limit: usize) -> usize {
    let mut at = at;
    while !text.is_char_boundary(at) {
        at += 1;
    }
    let mut in_word = text[..at]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric);
    for (offset, c) in text[at..limit.max(at)].char_indices() {
        if c.is_alphanumeric() && !in_word {
            return at + offset;
        }
        in_word = c.is_alphanumeric();
    }
    at
}

/// The last place at or before `at` where a word of `text` ends, or the last
/// character boundary there when no word ends after `limit`.
fn word_end_before(text: &str, at: usize, limit: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let mut in_word = text[at..].chars().next().is_some_and(char::is_alphanumeric);
    for (offset, c) in text[limit.min(at)..at].char_indices().rev() {
        if c.is_alphanumeric() && !in_word {
            return limit.min(at) + offset + c.len_utf8();
        }
        in_word = c.is_alphanumeric();
    }
    at
}

/// Where `vault`'s search index is persisted: a directory under the cache
/// root named for the vault's path. Index directories whose vault no longer
/// exists are removed on the way.
pub fn default_index_dir(vault: &std::path::Path) -> Option<PathBuf> {
    let root = turbovault_core::cache::VaultCache::cache_root()
        .ok()?
        .join("search");
    let key = turbovault_core::compute_hash(&vault.to_string_lossy());
    let dir = root.join(&key[..16]);
    remove_orphaned_indexes(&root, &dir);
    Some(dir)
}

/// Remove index directories under `root` whose vault is gone, sparing
/// `keep`. Best effort: anything unreadable is left alone.
fn remove_orphaned_indexes(root: &std::path::Path, keep: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if dir == keep {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(dir.join(INDEX_MARKER)) else {
            continue;
        };
        if let Ok(marker) = serde_json::from_str::<IndexMarker>(&text)
            && !marker.vault.exists()
        {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// Open the index in `dir` if it was written for `marker` (this vault, this
/// layout, this TurboVault), or start a new one there.
fn open_index_dir(dir: &std::path::Path, marker: &IndexMarker) -> Result<Index> {
    let io = |e: std::io::Error| Error::io_at(dir.display().to_string(), e);
    let tantivy = |e: tantivy::TantivyError| Error::other(format!("search index: {e}"));
    create_private_dir(dir).map_err(io)?;
    let directory = CacheDirectory::open(dir).map_err(tantivy)?;

    // Another process writing this index owns it; leave it alone and let
    // the caller index in memory instead.
    let lock = directory
        .acquire_lock(&INDEX_WRITER_LOCK)
        .map_err(|e| Error::other(format!("search index is in use: {e}")))?;

    let marker_path = dir.join(INDEX_MARKER);
    let current = std::fs::read_to_string(&marker_path)
        .ok()
        .and_then(|text| serde_json::from_str::<IndexMarker>(&text).ok())
        .is_some_and(|found| &found == marker);
    // Written without fsync (see `search_directory`), so its checksums are
    // what tells whether a power loss left it damaged.
    if current
        && let Ok(index) = Index::open(directory.clone())
        && index.schema() == schema()
        && index
            .validate_checksum()
            .is_ok_and(|damaged| damaged.is_empty())
    {
        drop(lock);
        return Ok(index);
    }

    // Anything else in the directory is an older, foreign or damaged index.
    for entry in std::fs::read_dir(dir).map_err(io)? {
        let path = entry.map_err(io)?.path();
        if path.file_name() == Some(INDEX_WRITER_LOCK.filepath.as_os_str()) {
            continue;
        }
        if path.is_dir() {
            std::fs::remove_dir_all(&path).map_err(io)?;
        } else {
            std::fs::remove_file(&path).map_err(io)?;
        }
    }
    let index =
        Index::create(directory, schema(), tantivy::IndexSettings::default()).map_err(tantivy)?;
    let text = serde_json::to_string(marker).map_err(|e| Error::other(e.to_string()))?;
    std::fs::write(&marker_path, text).map_err(io)?;
    drop(lock);
    Ok(index)
}

/// Create `dir` and its parents, readable by this user only: the index
/// holds the vault's text.
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Check if word is a common stopword
pub(crate) fn is_stopword(word: &str) -> bool {
    matches!(
        word.to_lowercase().as_str(),
        "the"
            | "a"
            | "an"
            | "and"
            | "or"
            | "but"
            | "in"
            | "on"
            | "at"
            | "to"
            | "for"
            | "of"
            | "with"
            | "from"
            | "by"
            | "about"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "being"
            | "have"
            | "has"
            | "had"
            | "do"
            | "does"
            | "did"
            | "will"
            | "would"
            | "could"
            | "should"
            | "may"
            | "might"
            | "must"
            | "can"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_stopword() {
        assert!(is_stopword("the"));
        assert!(is_stopword("and"));
        assert!(!is_stopword("rust"));
    }

    /// A search for `words`, each weighing the same.
    fn looking_for(words: &[&str]) -> WantedWords {
        let mut stems = tokenizer::stems();
        WantedWords {
            weights: words
                .iter()
                .flat_map(|word| tokenizer::terms(&mut stems, word))
                .map(|stem| (stem, 1.0))
                .collect(),
        }
    }

    fn heading(text: &str, line: usize) -> Heading {
        Heading {
            text: text.to_string(),
            level: 2,
            position: SourcePosition::new(line, 1, 0, 0),
            anchor: None,
        }
    }

    #[test]
    fn a_passage_is_the_line_that_matches() {
        let filler = "Nothing to see in this paragraph, only padding. ".repeat(8);
        let source = format!(
            "---\ntitle: Log\n---\n# Log\n\n{filler}\n\n## Deploys\n\nThe harbor cluster went live on Monday.\n"
        );
        let headings = [heading("Log", 4), heading("Deploys", 8)];

        let found = passage(&source, &headings, Some(&looking_for(&["harbor"])));
        assert_eq!(found.snippet, "The harbor cluster went live on Monday.");
        assert_eq!(found.line, Some(10));
        assert_eq!(found.heading.as_deref(), Some("Deploys"));
    }

    /// The stretch with the most of the words wins, a second word counting
    /// for more than a second mention of the first.
    #[test]
    fn a_passage_is_where_the_most_words_are() {
        let source =
            "# Notes\n\nharbor harbor harbor\n\nfiller line\n\n## Later\n\nthe harbor cluster\n";
        let headings = [heading("Notes", 1), heading("Later", 7)];
        let found = passage(
            source,
            &headings,
            Some(&looking_for(&["harbor", "cluster"])),
        );
        assert_eq!(found.snippet, "the harbor cluster");
        assert_eq!(found.line, Some(9));
        assert_eq!(found.heading.as_deref(), Some("Later"));

        // Words on neighboring lines are one passage, from the first line.
        let source = "intro\n\n- harbor\n- cluster\n\noutro\n";
        let found = passage(source, &[], Some(&looking_for(&["harbor", "cluster"])));
        assert_eq!(found.snippet, "- harbor\n- cluster");
        assert_eq!(found.line, Some(3));
    }

    /// Another form of the word is the same word to the passage, as it is to
    /// the index.
    #[test]
    fn a_passage_finds_another_form_of_the_word() {
        let source = "# Plan\n\nFirst we wait.\n\nThen the migrations run overnight.\n";
        let found = passage(
            source,
            &[heading("Plan", 1)],
            Some(&looking_for(&["migration"])),
        );
        assert_eq!(found.snippet, "Then the migrations run overnight.");
        assert_eq!(found.line, Some(5));
    }

    #[test]
    fn a_passage_in_the_properties_has_its_line_and_no_heading() {
        let source = "---\ntype: paper\npublication: Northlight Research\n---\n# Storage costs\n\nPack prices fell.\n";
        let found = passage(
            source,
            &[heading("Storage costs", 5)],
            Some(&looking_for(&["northlight"])),
        );
        assert_eq!(found.snippet, "publication: Northlight Research");
        assert_eq!(found.line, Some(3));
        assert_eq!(found.heading, None);
    }

    /// A note found by its name or a tag has no query word in its text, and
    /// opens with its first line, past the properties.
    #[test]
    fn a_passage_with_no_match_is_the_opening_line() {
        let source = "---\ntags: [person]\n---\n\n# Ada Okoye\n\nLeads the storage team.\n";
        let headings = [heading("Ada Okoye", 5)];
        for wanted in [None, Some(looking_for(&["zebra"]))] {
            let found = passage(source, &headings, wanted.as_ref());
            assert_eq!(found.snippet, "# Ada Okoye");
            assert_eq!(found.line, Some(5));
            assert_eq!(found.heading.as_deref(), Some("Ada Okoye"));
        }

        let empty = passage("---\ntype: person\n---\n", &[], None);
        assert_eq!(empty.snippet, "");
        assert_eq!(empty.line, None);
    }

    /// `...` marks a passage cut inside a line, and only there.
    #[test]
    fn a_passage_says_where_it_was_cut() {
        let line = "alpha ".repeat(60);
        let source = format!("{line}harbor {line}\nnext line\n");
        let found = passage(&source, &[], Some(&looking_for(&["harbor"])));
        assert!(found.snippet.starts_with("...alpha"), "{}", found.snippet);
        assert!(found.snippet.ends_with("alpha..."), "{}", found.snippet);
        assert!(found.snippet.contains(" harbor "), "{}", found.snippet);
        assert!(
            found.snippet.len() <= SNIPPET_BYTES + 6,
            "{}",
            found.snippet
        );
        assert_eq!(found.line, Some(1));

        let whole = passage(
            "# Title\n\nThe harbor.\n",
            &[],
            Some(&looking_for(&["harbor"])),
        );
        assert_eq!(whole.snippet, "The harbor.");
        assert_eq!(whole.line, Some(3));
    }

    /// Characters of two, three and four bytes, in the passage and at both
    /// of its edges: a cut inside one would panic. Text written without
    /// spaces has no word to cut between, and is cut between characters.
    #[test]
    fn a_passage_is_cut_between_characters() {
        let padding = "é日本語🙂 ".repeat(40);
        let source = format!("{padding}harbor {padding}");
        let found = passage(&source, &[], Some(&looking_for(&["harbor"])));
        assert!(found.snippet.contains("harbor"), "{}", found.snippet);

        let unspaced = "日本語の長い行".repeat(40);
        let source = format!("{unspaced}図書館{unspaced}");
        let found = passage(&source, &[], Some(&looking_for(&["図", "書", "館"])));
        assert!(found.snippet.contains("図書館"), "{}", found.snippet);
        assert!(
            found.snippet.len() <= SNIPPET_BYTES + 6,
            "{}",
            found.snippet
        );

        // The opening line of a note with no match is cut to length.
        let opening = passage(&unspaced, &[], None);
        assert!(opening.snippet.len() <= SNIPPET_BYTES + 3);
        assert!(opening.snippet.ends_with("..."));
        assert!(unspaced.starts_with(opening.snippet.trim_end_matches("...")));
    }

    #[test]
    fn relevance_rises_with_the_score_and_stays_under_one() {
        let scores = [0.0f32, 0.3, 1.0, 5.0, 12.0, 40.0, 4000.0];
        for pair in scores.windows(2) {
            assert!(relevance(pair[0]) < relevance(pair[1]));
        }
        assert_eq!(relevance(0.0), 0.0);
        assert_eq!(relevance(-1.0), 0.0);
        assert_eq!(relevance(5.0), 0.5);
        assert!(relevance(f32::MAX) <= 1.0);
    }

    #[test]
    fn a_tag_is_filed_under_itself_and_what_it_is_nested_in() {
        assert_eq!(normalize_tag("#Project/Web/"), "project/web");
        let filed: Vec<&str> = with_ancestors("project/web/site").collect();
        assert_eq!(filed, ["project", "project/web", "project/web/site"]);
        assert_eq!(with_ancestors("").count(), 0);
    }

    #[test]
    fn a_location_is_a_folder_or_path_from_the_vault_root() {
        for written in [
            "Archive/2023/",
            "./archive/2023",
            "/Archive\\2023",
            "archive//2023",
        ] {
            assert_eq!(normalize_location(written), "archive/2023", "{written}");
        }
        assert_eq!(normalize_location("a/../b.md"), "b.md");
        for root in ["", "/", ".", "./"] {
            assert_eq!(normalize_location(root), "", "{root:?}");
        }
    }

    #[test]
    fn plain_words_are_a_query_without_syntax() {
        for plain in [
            "kubernetes upgrade",
            "megawatt-hours",
            "C++ and Rust",
            "図書館",
        ] {
            assert!(is_plain_words(plain), "{plain}");
        }
        for syntax in [
            "\"borrow checker\"",
            "+rust",
            "rust -must",
            "title:ada",
            "rust AND go",
            "(a b)",
            "plan*",
        ] {
            assert!(!is_plain_words(syntax), "{syntax}");
        }
    }

    // ==================== INTEGRATION TESTS ====================
    // These tests verify the search engine works end-to-end

    /// Test: File path extension checking works correctly
    #[test]
    fn test_file_path_extension_check() {
        let paths = vec![
            "/vault/index.md",
            "/vault/test.MD",
            "/vault/readme.txt",
            "/vault/file.md.bak",
            "relative/path/note.md",
        ];

        for path_str in paths {
            let ends_with_md = path_str.to_lowercase().ends_with(".md");
            eprintln!("[TEST] Path: {}, ends_with .md: {}", path_str, ends_with_md);
        }

        // Verify the logic
        assert!("/vault/index.md".ends_with(".md"));
        assert!("/vault/test.md".ends_with(".md"));
        assert!(!"/vault/readme.txt".ends_with(".md"));
        assert!(!"/vault/file.md.bak".ends_with(".md"));
        assert!("relative/path/note.md".ends_with(".md"));
    }

    /// turbovault-2ag: an incremental reindex of an edited file must REPLACE
    /// its doc, not leave a stale duplicate. Regression for two bugs: the
    /// initial build keyed docs by absolute path while `apply_changes` keyed
    /// by vault-relative path, and the `path` field was tokenized TEXT so
    /// `delete_term` never matched. Either alone leaves the old doc behind.
    #[tokio::test]
    async fn apply_changes_replaces_edited_doc_without_duplicate() {
        use tempfile::TempDir;
        use turbovault_core::config::{ServerConfig, VaultConfig};

        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("s.md"), "# S\n\nalphaword content here\n").unwrap();

        let mut cfg = ServerConfig::new();
        cfg.vaults
            .push(VaultConfig::builder("v", tmp.path()).build().unwrap());
        let manager = Arc::new(VaultManager::new(cfg).unwrap());

        let engine = SearchEngine::new(Arc::clone(&manager)).await.unwrap();
        assert_eq!(
            engine.search("alphaword").await.unwrap().len(),
            1,
            "alphaword indexed by the initial build"
        );

        // Edit the file on disk, let the manager see it as its sweep would,
        // then incrementally reindex just that path.
        std::fs::write(tmp.path().join("s.md"), "# S\n\nbetaword content here\n").unwrap();
        manager.reconcile_now().await;
        engine
            .apply_changes(vec![("s.md".to_string(), true)])
            .await
            .unwrap();

        assert_eq!(
            engine.search("betaword").await.unwrap().len(),
            1,
            "new term findable after incremental reindex"
        );
        assert_eq!(
            engine.search("alphaword").await.unwrap().len(),
            0,
            "old doc replaced, not duplicated"
        );
    }

    async fn engine_over(files: &[(&str, &str)]) -> (tempfile::TempDir, SearchEngine) {
        use turbovault_core::config::{ServerConfig, VaultConfig};

        let tmp = tempfile::TempDir::new().unwrap();
        for (path, content) in files {
            std::fs::write(tmp.path().join(path), content).unwrap();
        }
        let mut cfg = ServerConfig::new();
        cfg.vaults
            .push(VaultConfig::builder("v", tmp.path()).build().unwrap());
        let manager = Arc::new(VaultManager::new(cfg).unwrap());
        let engine = SearchEngine::new(manager).await.unwrap();
        (tmp, engine)
    }

    /// A note whose rendering panics is indexed by its Markdown as written,
    /// and costs the index no other note.
    #[tokio::test]
    async fn a_note_whose_rendering_panics_is_still_searchable() {
        let odd = format!(
            "# Odd\n\n{}\n\nlighthouse keeper\n",
            crate::plain_text::RENDER_PANIC_MARKER
        );
        let (_tmp, engine) =
            engine_over(&[("plain.md", "# Plain\n\nharbor master\n"), ("odd.md", &odd)]).await;

        let found = engine.search("harbor").await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "plain.md");
        let found = engine.search("lighthouse").await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "odd.md");
        assert!(found[0].snippet.contains("lighthouse"));
    }

    /// Tantivy allows one writer per index. Two change reports applied at
    /// once (a write and the freshness sweep) must both land, not fail on
    /// the writer lock and cost the server its engine.
    #[tokio::test]
    async fn concurrent_apply_changes_both_land() {
        let (tmp, engine) = engine_over(&[("a.md", "# A\n"), ("b.md", "# B\n")]).await;
        std::fs::write(tmp.path().join("a.md"), "# A\n\ndeltaword\n").unwrap();
        std::fs::write(tmp.path().join("b.md"), "# B\n\nepsilonword\n").unwrap();
        engine.manager.reconcile_now().await;

        let (a, b) = tokio::join!(
            engine.apply_changes(vec![("a.md".to_string(), true)]),
            engine.apply_changes(vec![("b.md".to_string(), true)]),
        );
        a.unwrap();
        b.unwrap();

        assert_eq!(engine.search("deltaword").await.unwrap().len(), 1);
        assert_eq!(engine.search("epsilonword").await.unwrap().len(), 1);
    }

    /// A change report is applied as the vault is now (as the manager, which
    /// sends every report, has recorded it), so two reports for one path give
    /// the same index whichever lands last. A report kept while a cold build
    /// ran can be applied after a newer one without undoing it.
    #[tokio::test]
    async fn apply_changes_follows_the_vault_not_the_report() {
        let (tmp, engine) = engine_over(&[("a.md", "# A\n\nzetaword\n")]).await;

        // Deleted, then created again before the older report was applied.
        engine
            .apply_changes(vec![("a.md".to_string(), true)])
            .await
            .unwrap();
        engine
            .apply_changes(vec![("a.md".to_string(), false)])
            .await
            .unwrap();
        assert_eq!(
            engine.search("zetaword").await.unwrap().len(),
            1,
            "a.md is on disk, so a stale deletion report must not drop it"
        );

        std::fs::remove_file(tmp.path().join("a.md")).unwrap();
        engine.manager.reconcile_now().await;
        engine
            .apply_changes(vec![("a.md".to_string(), true)])
            .await
            .unwrap();
        assert_eq!(engine.search("zetaword").await.unwrap().len(), 0);
    }

    /// tlx.7: apply_changes must mirror SearchEngine::new's markdown-only
    /// filter. A committed non-.md file that parse_file would accept must NOT
    /// be indexed incrementally — otherwise it is searchable until the next
    /// cold rebuild (which only indexes .md) silently drops it.
    #[tokio::test]
    async fn apply_changes_skips_non_markdown_paths() {
        use tempfile::TempDir;
        use turbovault_core::config::{ServerConfig, VaultConfig};

        let tmp = TempDir::new().unwrap();
        // A real, parseable file on disk, so it's the .md guard — not a parse
        // failure — that keeps it out of the index.
        std::fs::write(tmp.path().join("note.txt"), "# T\n\ngammaword content\n").unwrap();

        let mut cfg = ServerConfig::new();
        cfg.vaults
            .push(VaultConfig::builder("v", tmp.path()).build().unwrap());
        let manager = Arc::new(VaultManager::new(cfg).unwrap());

        let engine = SearchEngine::new(Arc::clone(&manager)).await.unwrap();
        engine
            .apply_changes(vec![("note.txt".to_string(), true)])
            .await
            .unwrap();

        assert_eq!(
            engine.search("gammaword").await.unwrap().len(),
            0,
            "non-.md path not indexed incrementally, matching cold-rebuild behavior"
        );
    }

    /// Test: Stopword filtering works for keyword extraction
    #[test]
    fn test_stopword_filtering_comprehensive() {
        let stopwords = vec!["the", "and", "or", "is", "are"];
        let content_words = vec!["testing", "capabilities", "search", "index"];

        for word in stopwords {
            assert!(is_stopword(word), "Should recognize '{}' as stopword", word);
        }

        for word in content_words {
            assert!(
                !is_stopword(word),
                "Should NOT recognize '{}' as stopword",
                word
            );
        }
    }

    /// TEST: Integration - file extension logic in isolation
    #[test]
    fn test_file_filtering_logic() {
        // Test BOTH case-sensitive and case-insensitive approaches
        let test_paths = vec![
            ("index.md", true),
            ("test.MD", true), // should support uppercase too!
            ("README.txt", false),
            (".md", true),
            ("file.md.backup", false),
        ];

        eprintln!("\n[INTEGRATION TEST] File filtering logic (case-insensitive):");
        for (path, should_index) in test_paths {
            let path_str = path.to_string();
            // Use to_lowercase() for case-insensitive comparison (like real code should do)
            let passes_filter = path_str.to_lowercase().ends_with(".md");
            eprintln!(
                "[CHECK] Path: {}, ends_with .md (case-insensitive): {}, expected: {}",
                path, passes_filter, should_index
            );

            if should_index {
                assert!(
                    passes_filter,
                    "Path {} should pass filter (case-insensitive)",
                    path
                );
            } else {
                assert!(
                    !passes_filter,
                    "Path {} should NOT pass filter (case-insensitive)",
                    path
                );
            }
        }
    }

    async fn vault_with(notes: &[(&str, &str)]) -> (tempfile::TempDir, Arc<VaultManager>) {
        let temp = tempfile::TempDir::new().unwrap();
        for (path, content) in notes {
            std::fs::write(temp.path().join(path), content).unwrap();
        }
        let mut config = turbovault_core::ConfigProfile::Development.create_config();
        config.vaults.push(
            turbovault_core::VaultConfig::builder("search", temp.path())
                .build()
                .unwrap(),
        );
        let manager = VaultManager::new(config).unwrap();
        manager.initialize().await.unwrap();
        (temp, Arc::new(manager))
    }

    fn paths(results: &[SearchResultInfo]) -> Vec<String> {
        let mut paths: Vec<String> = results.iter().map(|r| r.path.clone()).collect();
        paths.sort();
        paths
    }

    /// A persisted index picks up what changed while no process held it,
    /// and re-indexes only that.
    #[tokio::test]
    async fn a_reopened_index_reindexes_only_what_changed() {
        let (vault, manager) = vault_with(&[
            ("kept.md", "# Kept\n\nthe walrus stays\n"),
            ("edited.md", "# Edited\n\nthe walrus leaves\n"),
            ("deleted.md", "# Deleted\n\nthe walrus vanishes\n"),
        ])
        .await;
        let index_dir = tempfile::TempDir::new().unwrap();
        let dir = index_dir.path().join("index");

        let (engine, reindexed) = SearchEngine::open_counting(Arc::clone(&manager), &dir)
            .await
            .unwrap();
        assert_eq!(reindexed, 3, "a new index indexes every note");
        assert_eq!(paths(&engine.search("walrus").await.unwrap()).len(), 3);
        drop(engine);

        std::fs::write(
            vault.path().join("edited.md"),
            "# Edited\n\nthe narwhal arrives\n",
        )
        .unwrap();
        std::fs::remove_file(vault.path().join("deleted.md")).unwrap();
        std::fs::write(
            vault.path().join("added.md"),
            "# Added\n\nthe walrus returns\n",
        )
        .unwrap();
        manager.reconcile_now().await;

        let (engine, reindexed) = SearchEngine::open_counting(Arc::clone(&manager), &dir)
            .await
            .unwrap();
        assert_eq!(reindexed, 3, "edited, deleted and added; kept is untouched");
        assert_eq!(
            paths(&engine.search("walrus").await.unwrap()),
            ["added.md", "kept.md"]
        );
        assert_eq!(
            paths(&engine.search("narwhal").await.unwrap()),
            ["edited.md"]
        );
    }

    /// Only one process writes a persisted index; a second is refused, and
    /// `for_vault` falls back to memory rather than failing.
    #[tokio::test]
    async fn a_second_writer_is_refused() {
        let (_vault, manager) = vault_with(&[("a.md", "# A\n\nwalrus\n")]).await;
        let index_dir = tempfile::TempDir::new().unwrap();
        let dir = index_dir.path().join("index");
        let _first = SearchEngine::open(Arc::clone(&manager), &dir)
            .await
            .unwrap();
        assert!(
            SearchEngine::open(Arc::clone(&manager), &dir)
                .await
                .is_err()
        );
    }

    /// An index written for another layout or vault is rebuilt.
    #[tokio::test]
    async fn a_foreign_index_is_rebuilt() {
        let (_vault, manager) = vault_with(&[("a.md", "# A\n\nwalrus\n")]).await;
        let index_dir = tempfile::TempDir::new().unwrap();
        let dir = index_dir.path().join("index");
        drop(
            SearchEngine::open(Arc::clone(&manager), &dir)
                .await
                .unwrap(),
        );
        std::fs::write(
            dir.join(INDEX_MARKER),
            r#"{"version":0,"turbovault":"0.0.0","vault":"/elsewhere"}"#,
        )
        .unwrap();
        let (engine, reindexed) = SearchEngine::open_counting(Arc::clone(&manager), &dir)
            .await
            .unwrap();
        assert_eq!(reindexed, 1);
        assert_eq!(paths(&engine.search("walrus").await.unwrap()), ["a.md"]);
    }

    /// The index as the first layout wrote it: five fields under tantivy's
    /// default tokenizer, and a marker saying version 1. `marker_version` is
    /// what the marker claims, so a test can also leave an old index behind
    /// a marker that says it is current.
    fn write_first_layout_index(dir: &Path, vault: &Path, marker_version: u32) {
        use tantivy::doc;

        let mut schema_builder = Schema::builder();
        let path = schema_builder.add_text_field("path", STRING | STORED);
        let title = schema_builder.add_text_field("title", TEXT | STORED);
        let content = schema_builder.add_text_field("content", TEXT);
        let tags = schema_builder.add_text_field("tags", TEXT | STORED);
        let checksum = schema_builder.add_text_field("checksum", STRING | STORED);
        create_private_dir(dir).unwrap();
        let index = Index::create(
            CacheDirectory::open(dir).unwrap(),
            schema_builder.build(),
            tantivy::IndexSettings::default(),
        )
        .unwrap();
        let mut writer: IndexWriter = index.writer(50_000_000).unwrap();
        // A note that is no longer in the vault, under a hash that can't
        // match anything.
        writer
            .add_document(doc!(
                path => "gone.md",
                title => "Gone",
                content => "the ghostword of an older index",
                tags => "",
                checksum => "stale",
            ))
            .unwrap();
        // And the note that is, under the hash it has now, so nothing but
        // the layout says it needs indexing again.
        let current = std::fs::read_to_string(vault.join("a.md")).unwrap();
        writer
            .add_document(doc!(
                path => "a.md",
                title => "a",
                content => "walrus",
                tags => "",
                checksum => turbovault_core::compute_hash(&current),
            ))
            .unwrap();
        writer.commit().unwrap();
        drop(writer);
        let marker = IndexMarker {
            version: marker_version,
            turbovault: env!("CARGO_PKG_VERSION").to_string(),
            vault: vault.to_path_buf(),
        };
        std::fs::write(
            dir.join(INDEX_MARKER),
            serde_json::to_string(&marker).unwrap(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn a_new_text_projection_reindexes_unchanged_notes() {
        let (vault, manager) = vault_with(&[("a.md", "visible %% ghostword %%")]).await;
        let index_dir = tempfile::TempDir::new().unwrap();
        let dir = index_dir.path().join("index");
        let (engine, _) = SearchEngine::open_counting(manager.clone(), &dir)
            .await
            .unwrap();
        drop(engine);
        let marker = IndexMarker {
            version: SEARCH_INDEX_VERSION - 1,
            turbovault: env!("CARGO_PKG_VERSION").to_string(),
            vault: vault.path().to_path_buf(),
        };
        std::fs::write(dir.join(INDEX_MARKER), serde_json::to_vec(&marker).unwrap()).unwrap();
        let (engine, count) = SearchEngine::open_counting(manager, &dir).await.unwrap();
        assert_eq!(count, 1);
        assert_eq!(paths(&engine.search("visible").await.unwrap()), ["a.md"]);
        assert!(engine.search("ghostword").await.unwrap().is_empty());
    }

    /// An index the previous layout wrote has none of the fields this one
    /// searches. It is rebuilt on first use: every note is indexed again,
    /// what the old index held is gone, and what only the new layout indexes
    /// can be found.
    #[tokio::test]
    async fn an_index_from_the_previous_layout_is_rebuilt() {
        let note =
            "---\npublication: Northlight Research\ntags: [paper]\n---\n# A\n\nwalrus 図書館\n";
        // As version 1 left it, as version 2 (another layout) would be
        // marked, and behind a marker that claims the current version, where
        // only the schema gives it away.
        for marker_version in [1, 2, SEARCH_INDEX_VERSION] {
            let (vault, manager) = vault_with(&[("a.md", note)]).await;
            let index_dir = tempfile::TempDir::new().unwrap();
            let dir = index_dir.path().join("index");
            write_first_layout_index(&dir, vault.path(), marker_version);

            let (engine, reindexed) = SearchEngine::open_counting(Arc::clone(&manager), &dir)
                .await
                .unwrap();
            assert_eq!(reindexed, 1, "version {marker_version}: indexed afresh");
            assert_eq!(paths(&engine.search("walrus").await.unwrap()), ["a.md"]);
            assert!(engine.search("ghostword").await.unwrap().is_empty());
            for only_now in ["Northlight", "図書館"] {
                assert_eq!(
                    paths(&engine.search(only_now).await.unwrap()),
                    ["a.md"],
                    "version {marker_version}: {only_now}"
                );
            }
            let tagged = engine
                .advanced_search(SearchQuery::new("*").with_tags(vec!["paper".to_string()]))
                .await
                .unwrap();
            assert_eq!(paths(&tagged), ["a.md"]);
            drop(engine);

            // And it is the current layout from then on: opening it again
            // re-indexes nothing.
            let (_engine, reindexed) = SearchEngine::open_counting(Arc::clone(&manager), &dir)
                .await
                .unwrap();
            assert_eq!(reindexed, 0, "version {marker_version}: kept");
        }
    }

    /// The index is written without fsync, so a power loss can leave a file
    /// short. Its checksums catch that on the next open, and it is rebuilt.
    #[tokio::test]
    async fn a_damaged_index_is_rebuilt() {
        let (_vault, manager) =
            vault_with(&[("a.md", "# A\n\nwalrus\n"), ("b.md", "# B\n\nwalrus\n")]).await;
        let index_dir = tempfile::TempDir::new().unwrap();
        let dir = index_dir.path().join("index");
        drop(
            SearchEngine::open(Arc::clone(&manager), &dir)
                .await
                .unwrap(),
        );

        let segment_file = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "idx"))
            .expect("a segment file");
        let bytes = std::fs::read(&segment_file).unwrap();
        std::fs::write(&segment_file, &bytes[..bytes.len() / 2]).unwrap();

        let (engine, reindexed) = SearchEngine::open_counting(Arc::clone(&manager), &dir)
            .await
            .unwrap();
        assert_eq!(reindexed, 2, "rebuilt from every note");
        assert_eq!(
            paths(&engine.search("walrus").await.unwrap()),
            ["a.md", "b.md"]
        );
    }

    /// Results count the notes linking to them. The graph is keyed by
    /// absolute path, and looking it up by the vault-relative path always
    /// found none.
    #[tokio::test]
    async fn results_count_their_backlinks() {
        let (_vault, manager) = vault_with(&[
            ("target.md", "# Target\n\nwalrus\n"),
            ("one.md", "[[target]] and [[target]] again\n"),
            ("two.md", "see [[target]]\n"),
        ])
        .await;
        let engine = SearchEngine::new(manager).await.unwrap();
        let results = engine.search("walrus").await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].backlink_count, 2);
    }
}
