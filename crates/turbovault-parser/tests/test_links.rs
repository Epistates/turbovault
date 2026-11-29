//! Links, as the vault reads them from a note: the ones Obsidian has and
//! no others, each with the text and the span it was written with.

use std::path::{Path, PathBuf};
use turbovault_core::Link;
use turbovault_parser::Parser;

/// Every link in `content`, as the vault parses a note.
fn links(content: &str) -> Vec<Link> {
    Parser::new(PathBuf::from("/vault"))
        .parse_file(Path::new("/vault/note.md"), content)
        .unwrap()
        .links
}

/// `(target, display text)` of every link in `content`.
fn shown(content: &str) -> Vec<(String, Option<String>)> {
    links(content)
        .into_iter()
        .map(|link| (link.target, link.display_text))
        .collect()
}

fn link(target: &str, text: &str) -> (String, Option<String>) {
    (target.to_string(), Some(text.to_string()))
}

/// A link's text is its text wherever the link is. Inside a task or a
/// heading the text used to go to the task or heading alone, and the link
/// reported an empty label.
#[test]
fn a_link_in_a_task_or_heading_keeps_its_text() {
    assert_eq!(
        shown("- [ ] read [the docs](docs.md)\n"),
        [link("docs.md", "the docs")]
    );
    assert_eq!(
        shown("## See [the docs](docs.md)\n"),
        [link("docs.md", "the docs")]
    );
    assert_eq!(
        shown("- [/] ask [Ann](people/ann.md) and [Bob](people/bob.md)\n"),
        [link("people/ann.md", "Ann"), link("people/bob.md", "Bob")]
    );
}

/// Inline code and a line break are part of a link's text too.
#[test]
fn a_links_text_keeps_its_code_and_its_line_breaks() {
    assert_eq!(
        shown("See [the `parse` function](parse.md).\n"),
        [link("parse.md", "the parse function")]
    );
    assert_eq!(
        shown("See [a long\nlabel](label.md).\n"),
        [link("label.md", "a long label")]
    );
}
