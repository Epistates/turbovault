//! OFM parser implementation using unified ParseEngine.

use std::path::{Path, PathBuf};
use turbovault_core::{FileMetadata, Frontmatter, Result, SourcePosition, VaultFile};

use crate::ParseOptions;
use crate::engine::ParseEngine;

pub mod citations;
pub mod link_utils;

/// Main parser for OFM files.
///
/// Uses the unified ParseEngine internally for efficient, single-source parsing.
pub struct Parser {
    vault_root: PathBuf,
    dialect: crate::MarkdownDialect,
}

impl Parser {
    /// Create a new parser for the given vault root using [`crate::MarkdownDialect::Obsidian`].
    pub fn new(vault_root: PathBuf) -> Self {
        Self {
            vault_root,
            dialect: crate::MarkdownDialect::Obsidian,
        }
    }

    /// Configure the [`crate::MarkdownDialect`] used by this parser.
    #[must_use]
    pub fn with_dialect(mut self, dialect: crate::MarkdownDialect) -> Self {
        self.dialect = dialect;
        self
    }

    /// Get the configured dialect.
    pub fn dialect(&self) -> crate::MarkdownDialect {
        self.dialect
    }

    /// Get the vault root path.
    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    /// Parse a file from path and content.
    pub fn parse_file(&self, path: &Path, content: &str) -> Result<VaultFile> {
        let metadata = self.extract_metadata(path, content)?;
        let mut vault_file = VaultFile::new(path.to_path_buf(), content.to_string(), metadata);

        // Parse content if markdown
        if turbovault_core::is_note(path) {
            self.parse_content(&mut vault_file)?;
            vault_file.is_parsed = true;
            vault_file.last_parsed = Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64(),
            );
        }

        Ok(vault_file)
    }

    fn extract_metadata(&self, path: &Path, content: &str) -> Result<FileMetadata> {
        let size = content.len() as u64;
        let checksum = turbovault_core::compute_hash(content);

        Ok(FileMetadata {
            path: path.to_path_buf(),
            size,
            created_at: 0.0,
            modified_at: 0.0,
            checksum,
            is_attachment: !(turbovault_core::is_note(path)
                || path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))),
        })
    }

    /// Parse all content elements from file using unified engine.
    fn parse_content(&self, vault_file: &mut VaultFile) -> Result<()> {
        let content = &vault_file.content;

        // Use ParseEngine with source file for vault-aware parsing
        let engine =
            ParseEngine::with_source_file_and_dialect(content, &vault_file.path, self.dialect);
        let result = engine.parse(&ParseOptions::all());

        // Transfer results to VaultFile
        vault_file.frontmatter = result.frontmatter;
        if result.property_error {
            vault_file.parse_error =
                Some("Invalid or over-limit frontmatter. Body parsed independently.".into());
        }

        // The note's content is its body: what follows a byte order mark and
        // the front matter block.
        if result.body_start > 0 {
            vault_file.content = content[result.body_start..].to_string();
        }

        // Links (wikilinks, embeds, markdown links)
        vault_file.links.extend(result.wikilinks);
        vault_file.links.extend(result.embeds);
        vault_file.links.extend(result.markdown_links);

        // Other elements
        vault_file.blocks = result.blocks;
        vault_file.tags.extend(result.tags);
        vault_file.tasks.extend(result.tasks);
        vault_file.callouts.extend(result.callouts);
        vault_file.headings.extend(result.headings);

        Ok(())
    }

    /// Parse frontmatter from YAML string.
    #[allow(dead_code)]
    fn parse_frontmatter(&self, fm_str: &str) -> Result<Option<Frontmatter>> {
        match crate::parse_frontmatter_yaml::<serde_json::Value>(fm_str) {
            Ok(serde_json::Value::Object(map)) => {
                let data = map.into_iter().collect();
                Ok(Some(Frontmatter {
                    data,
                    position: SourcePosition::start(),
                }))
            }
            Ok(_) => Ok(None),
            Err(_) => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parser_creation() {
        let parser = Parser::new(PathBuf::from("/vault"));
        assert_eq!(parser.vault_root, PathBuf::from("/vault"));
    }

    /// The vault caches `Note.MD` as a note, so its links and tags count.
    #[test]
    fn test_parse_file_upper_case_extension() {
        let parser = Parser::new(PathBuf::from("/vault"));
        let file = parser
            .parse_file(Path::new("/vault/Note.MD"), "See [[Other]] #tag\n")
            .unwrap();
        assert!(file.is_parsed);
        assert_eq!(file.links.len(), 1);
        assert_eq!(file.tags.len(), 1);
        assert!(!file.metadata.is_attachment);
    }

    #[test]
    fn test_parse_file_complete() {
        let parser = Parser::new(PathBuf::from("/vault"));
        let content = r#"---
title: Test
---

# Heading

[[Link]] and [md](url) with #tag

- [ ] Task

> [!NOTE] Callout
"#;
        let result = parser
            .parse_file(&PathBuf::from("test.md"), content)
            .unwrap();

        assert!(result.frontmatter.is_some());
        assert_eq!(result.headings.len(), 1);
        assert!(result.links.len() >= 2); // wikilink + markdown link
        assert_eq!(result.tags.len(), 1);
        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.callouts.len(), 1);
    }

    /// A daily note: properties, then sections set off by rules, each rule
    /// directly followed by its heading. A rule, a line of text and another
    /// rule used to be read as a second frontmatter block, which dropped
    /// everything above it from the note.
    #[test]
    fn a_note_with_ruled_sections_is_read_whole() {
        let daily = "---\ntags: [daily]\n---\n# 2024-01-01\n\nMorning #journal [[Yesterday]]\n\n- [ ] early task\n- [/] half done\n\n> [!note] Early callout\n\n```\nexample: [[in-code]]\n```\n\n---\n## Tasks\n- [ ] write report #work\n\n---\n## Notes\nSaw [[Alice]] #people\n";
        let file = Parser::new(PathBuf::from("/vault"))
            .parse_file(Path::new("/vault/daily.md"), daily)
            .unwrap();

        let frontmatter = file.frontmatter.as_ref().unwrap();
        assert_eq!(frontmatter.data.keys().collect::<Vec<_>>(), ["tags"]);
        // The note's content is everything after its properties.
        assert!(file.content.trim_start().starts_with("# 2024-01-01"));
        assert!(file.content.contains("write report"));

        let headings: Vec<_> = file.headings.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(headings, ["2024-01-01", "Tasks", "Notes"]);
        let tags: Vec<_> = file.tags.iter().map(|tag| tag.name.as_str()).collect();
        assert_eq!(tags, ["journal", "work", "people"]);
        let links: Vec<_> = file.links.iter().map(|link| link.target.as_str()).collect();
        assert_eq!(links, ["Yesterday", "Alice"]);
        // A task's trailing tag is its metadata, not its text.
        let tasks: Vec<_> = file
            .tasks
            .iter()
            .map(|task| (task.status, task.content.as_str(), task.tags.as_slice()))
            .collect();
        assert_eq!(
            tasks,
            [
                (' ', "early task", &[][..]),
                ('/', "half done", &[][..]),
                (' ', "write report", &["work".to_string()][..]),
            ]
        );
        assert_eq!(file.callouts.len(), 1);
    }

    /// A ruled section whose lines read as `key: value` does not replace
    /// the note's properties.
    #[test]
    fn a_ruled_section_does_not_replace_the_notes_properties() {
        let note = "---\ntags: [meeting]\n---\n# Standup\n\n---\nDate: 2024-01-01\nAttendees: Ann, Bob\n---\n\nNotes\n";
        let file = Parser::new(PathBuf::from("/vault"))
            .parse_file(Path::new("/vault/standup.md"), note)
            .unwrap();
        let frontmatter = file.frontmatter.unwrap();
        assert_eq!(frontmatter.data.keys().collect::<Vec<_>>(), ["tags"]);
    }

    #[test]
    fn test_parse_file_non_markdown() {
        let parser = Parser::new(PathBuf::from("/vault"));
        let content = "[[Link]] #tag";
        let result = parser
            .parse_file(&PathBuf::from("test.txt"), content)
            .unwrap();

        // .txt files are not parsed for OFM elements
        assert!(!result.is_parsed);
    }
}
