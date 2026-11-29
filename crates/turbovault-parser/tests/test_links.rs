//! Links, as the vault reads them from a note: the ones Obsidian has and
//! no others, each with the text and the span it was written with.

use std::path::{Path, PathBuf};
use turbovault_core::{Link, LinkType};
use turbovault_parser::{Parser, parse_markdown_links, parse_wikilinks};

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

fn targets(links: &[Link]) -> Vec<&str> {
    links.iter().map(|link| link.target.as_str()).collect()
}

/// Footnotes are Obsidian syntax (its help, "Basic formatting syntax",
/// Footnotes). With footnotes off, a definition whose text is one word is a
/// CommonMark reference definition, and every `[^1]` in the note was a
/// Markdown link to that word: a broken link, or a backlink to whichever
/// note has that name.
#[test]
fn a_footnote_is_not_a_link() {
    let note = "A claim.[^1] Another.[^2] A third.[^3] And[^1] again.\n\n[^1]: Ibid.\n[^2]: Ibid\n[^3]: https://example.com/paper\n";
    assert_eq!(shown(note), []);
    // An inline footnote and a reference with no definition are text too.
    assert_eq!(shown("Inline.^[a note] Missing.[^nope]\n"), []);
}

/// A footnote's text is Markdown, so a link in it is a link.
#[test]
fn a_link_in_a_footnote_is_a_link() {
    let found = links("A claim.[^1]\n\n[^1]: See [[Source]] and [the paper](paper.md).\n");
    assert_eq!(targets(&found), ["Source", "paper.md"]);
}

/// `[[Smith]](2020)` is a wikilink and then a parenthesis. CommonMark reads
/// a link to `2020` whose text is `[Smith]`, which used to hide the wikilink
/// and report a note called `2020`.
#[test]
fn a_wikilink_followed_by_a_parenthesis_is_a_wikilink() {
    let note = "As [[Smith]](2020) said, and [[Jones|J.]](ibid.) agreed.\n";
    let wikilinks = parse_wikilinks(note);
    assert_eq!(targets(&wikilinks), ["Smith", "Jones"]);
    assert_eq!(
        &note[wikilinks[0].position.offset..][..wikilinks[0].position.length],
        "[[Smith]]"
    );
    assert_eq!(targets(&parse_markdown_links(note)), Vec::<&str>::new());
    // A Markdown link that only starts with a bracket is still one.
    assert_eq!(
        targets(&parse_markdown_links("[[1] a citation](cite.md)\n")),
        ["cite.md"]
    );
}

/// A wikilink sits on one line, and a `[[` that never closes is text: it
/// does not swallow the link after it.
#[test]
fn a_wikilink_stays_on_one_line_and_starts_at_its_own_brackets() {
    assert_eq!(
        targets(&parse_wikilinks("matrix [[1, 2\n3, 4]] end\n")),
        Vec::<&str>::new()
    );
    let note = "an abandoned [[ and then [[Real]] and ![[ then ![[Shown]]\n";
    let found = links(note);
    assert_eq!(targets(&found), ["Real", "Shown"]);
    assert_eq!(
        &note[found[0].position.offset..][..found[0].position.length],
        "[[Real]]"
    );
}

/// `<someone@example.com>` is an email autolink. Its destination has no
/// scheme, so it used to be read as a file and reported as a broken link.
#[test]
fn an_email_autolink_is_external() {
    let found = parse_markdown_links("Write to <someone@example.com> or <https://example.com>.\n");
    let shown: Vec<_> = found
        .iter()
        .map(|link| (link.target.as_str(), link.type_))
        .collect();
    assert_eq!(
        shown,
        [
            ("someone@example.com", LinkType::ExternalLink),
            ("https://example.com", LinkType::ExternalLink)
        ]
    );
}

/// A property value holds a link whether or not it is quoted. Obsidian asks
/// for the quotes, but people write both and mean the same link.
#[test]
fn a_property_value_holds_a_link_quoted_or_not() {
    let note = "---\nup: \"[[Quoted]]\"\nnext: [[Bare]]\nrelated:\n  - \"[[In a list]]\"\n  - [[Bare in a list|shown]]\n---\nBody\n";
    assert_eq!(
        targets(&parse_wikilinks(note)),
        ["Quoted", "Bare", "In a list", "Bare in a list"]
    );
}

/// A YAML comment is not a value, so a link in one is not a link. A `#`
/// inside a link or a quoted value is not a comment.
#[test]
fn a_link_in_a_front_matter_comment_is_not_a_link() {
    let note = "---\n# TODO link this to [[Commented]]\nup: \"[[Real]]\" # was [[Old]] and ![[Old.png]]\nsection: \"[[Note#Heading]]\"\nissue: \"[[Bug #12]]\"\nsource: \"[Paper](paper.md)\" # not [Draft](draft.md)\n---\nBody\n";
    let found = links(note);
    assert_eq!(
        targets(&found),
        ["Real", "Note#Heading", "Bug #12", "paper.md"]
    );
}

/// Unquoted, `[[10, 20]]` is YAML for a list of two numbers, not a link to
/// a note called `10, 20`. A single number may be a note: `[[2024]]`.
#[test]
fn a_list_of_numbers_in_a_property_is_not_a_link() {
    let note = "---\ncoords: [[10, 20]]\nsize: [[1.5, 2, -3]]\nyear: [[2024]]\nnamed: \"[[10, 20]]\"\n---\nBody\n";
    assert_eq!(targets(&parse_wikilinks(note)), ["2024", "10, 20"]);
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
