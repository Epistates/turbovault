//! Which note a link means, and how that follows the vault as it changes.
//!
//! The first half pins the resolution rules: a link is read from its own
//! folder first, then as a path from the vault root, then by name, alias
//! and trailing path; names compare without regard to case or to how
//! accents are encoded; a note is tried before a file that is not one.
//!
//! The second half has one scenario per way a graph that is updated note by
//! note could drift from one built from scratch. Each drives the graph the
//! way the vault manager does (`add_file` then `update_links` for a written
//! note, `remove_file` for a deleted one) and compares it with a rebuild.
//! `test_incremental_matches_rebuild.rs` checks the same property over
//! random sequences.

use std::collections::HashMap;
use std::path::PathBuf;
use turbovault_core::prelude::*;
use turbovault_graph::LinkGraph;

const ROOT: &str = "/vault";

fn full(rel: &str) -> PathBuf {
    PathBuf::from(ROOT).join(rel)
}

/// The note at `rel` inside the vault, holding wikilinks to `links` and
/// listing `aliases`.
fn note(rel: &str, links: &[&str], aliases: &[&str]) -> VaultFile {
    note_at(full(rel), links, aliases)
}

fn note_at(path: PathBuf, links: &[&str], aliases: &[&str]) -> VaultFile {
    let mut file = VaultFile::new(
        path.clone(),
        String::new(),
        FileMetadata {
            path: path.clone(),
            size: 0,
            created_at: 0.0,
            modified_at: 0.0,
            checksum: String::new(),
            is_attachment: false,
        },
    );
    file.links = links
        .iter()
        .enumerate()
        .map(|(i, target)| Link {
            type_: LinkType::WikiLink,
            source_file: path.clone(),
            target: (*target).to_string(),
            display_text: None,
            position: SourcePosition::new(i + 1, 0, i * 10, 10),
            resolved_target: None,
            is_valid: true,
        })
        .collect();
    if !aliases.is_empty() {
        let mut data = HashMap::new();
        data.insert(
            "aliases".to_string(),
            serde_json::Value::Array(
                aliases
                    .iter()
                    .map(|a| serde_json::Value::String((*a).to_string()))
                    .collect(),
            ),
        );
        file.frontmatter = Some(Frontmatter {
            data,
            position: SourcePosition::start(),
        });
    }
    file
}

/// A written note: `add_file`, then `update_links`.
fn write(graph: &mut LinkGraph, file: &VaultFile) {
    graph.add_file(file).unwrap();
    graph.update_links(file).unwrap();
}

/// A graph as startup builds it: every note added, then every note's links
/// resolved.
fn build(files: &[&VaultFile]) -> LinkGraph {
    build_in(LinkGraph::with_root(ROOT), files)
}

fn build_in(mut graph: LinkGraph, files: &[&VaultFile]) -> LinkGraph {
    for file in files {
        graph.add_file(file).unwrap();
    }
    for file in files {
        graph.update_links(file).unwrap();
    }
    graph
}

fn rel(path: &std::path::Path) -> String {
    path.strip_prefix(ROOT)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// (source, target note, target as written), sorted.
fn edges(graph: &LinkGraph) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for source in graph.all_files() {
        for (target, links) in graph.forward_links(&source).unwrap() {
            for link in links {
                out.push((rel(&source), rel(&target), link.target));
            }
        }
    }
    out.sort();
    out
}

/// (source, target as written), sorted.
fn broken(graph: &LinkGraph) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = graph
        .all_unresolved_links()
        .iter()
        .flat_map(|(source, links)| links.iter().map(|l| (rel(source), l.target.clone())))
        .collect();
    out.sort();
    out
}

fn backlinks(graph: &LinkGraph, rel_path: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .backlink_sources(&full(rel_path))
        .into_iter()
        .map(|p| rel(p))
        .collect();
    out.sort();
    out
}

/// The note `target` means when written in the note at `source`.
fn from(graph: &LinkGraph, source: &str, target: &str) -> Option<String> {
    graph.resolve_from(&full(source), target).map(|p| rel(p))
}

fn edge(source: &str, target: &str, written: &str) -> (String, String, String) {
    (source.into(), target.into(), written.into())
}

// ---------------------------------------------------------------------------
// Which note a link means
// ---------------------------------------------------------------------------

/// `[readme](README.md)` in `zeta/plan.md` is zeta's README, not alpha's,
/// and the same holds for a bare `[[README]]` and for a path into a
/// subfolder. Obsidian resolves a link from the note that holds it
/// (`getFirstLinkpathDest(linkpath, sourcePath)`), and writes links this way
/// under "Relative path to file".
#[test]
fn a_link_means_the_note_in_its_own_folder_first() {
    let files = [
        note("alpha/README.md", &[], &[]),
        note("zeta/README.md", &[], &[]),
        note("zeta/plan.md", &["README.md", "README"], &[]),
        note("alpha/docs/setup.md", &[], &[]),
        note("zeta/docs/setup.md", &[], &[]),
        note("zeta/index.md", &["docs/setup.md"], &[]),
        note("elsewhere/far.md", &["README", "docs/setup"], &[]),
    ];
    let graph = build(&files.iter().collect::<Vec<_>>());

    assert_eq!(backlinks(&graph, "zeta/README.md"), ["zeta/plan.md"]);
    assert_eq!(backlinks(&graph, "zeta/docs/setup.md"), ["zeta/index.md"]);
    // From a folder with neither, the name-anywhere rules decide: the
    // fewest folders, then the first by path.
    assert_eq!(backlinks(&graph, "alpha/README.md"), ["elsewhere/far.md"]);
    assert_eq!(
        backlinks(&graph, "alpha/docs/setup.md"),
        ["elsewhere/far.md"]
    );
}

/// The order the rules are tried in, from one vault.
#[test]
fn a_link_is_read_from_its_folder_then_the_root_then_by_name() {
    let files = [
        note("a/Note.md", &[], &[]),
        note("b/Note.md", &[], &[]),
        note("b/c/Note.md", &[], &[]),
        note("b/src.md", &[], &[]),
        note("b/c/src.md", &[], &[]),
        note("z/sub/Doc.md", &[], &[]),
        note("b/sub/Doc.md", &[], &[]),
        note("z/src.md", &[], &[]),
        note("B/x.md", &[], &[]),
        note("a/x.md", &[], &[]),
        note("sub/Doc.md", &[], &["z/top"]),
        note("z/top.md", &[], &[]),
    ];
    let graph = build(&files.iter().collect::<Vec<_>>());
    let from = |source: &str, target: &str| from(&graph, source, target);

    // A bare name: the note beside the linking note.
    assert_eq!(from("b/src.md", "Note"), Some("b/Note.md".into()));
    assert_eq!(from("b/c/src.md", "Note"), Some("b/c/Note.md".into()));
    // A path: from the linking note's folder before anywhere else.
    assert_eq!(from("b/src.md", "sub/Doc.md"), Some("b/sub/Doc.md".into()));
    assert_eq!(from("z/src.md", "sub/Doc.md"), Some("z/sub/Doc.md".into()));
    // Then the exact path from the vault root, ahead of deeper notes whose
    // path merely ends that way.
    assert_eq!(from("a/x.md", "sub/Doc"), Some("sub/Doc.md".into()));
    // A target written from the root is not read from the folder at all.
    assert_eq!(from("b/src.md", "/sub/Doc.md"), Some("sub/Doc.md".into()));
    // An exact path beats another note's alias of the same spelling.
    assert_eq!(from("a/x.md", "z/top"), Some("z/top.md".into()));
    // `./` and `../` are read from the folder too, and fall back to the
    // name when no note is at that path.
    assert_eq!(from("b/src.md", "./Note"), Some("b/Note.md".into()));
    assert_eq!(from("b/c/src.md", "../Note"), Some("b/Note.md".into()));
    assert_eq!(from("z/sub/Doc.md", "./Note"), Some("a/Note.md".into()));
    // By name: the fewest folders, then the first path in byte order.
    assert_eq!(from("z/src.md", "Note"), Some("a/Note.md".into()));
    assert_eq!(from("z/src.md", "x"), Some("B/x.md".into()));
    // With no note to read it from, a link starts at the root.
    assert_eq!(
        graph.resolve("sub/Doc").map(|p| rel(p)),
        Some("sub/Doc.md".into())
    );
    assert_eq!(
        graph.resolve("Note").map(|p| rel(p)),
        Some("a/Note.md".into())
    );
}

/// With the vault at `/home/me/notes`, `[[notes/Todo]]` and
/// `[[me/notes/Todo]]` name nothing: the vault has no `notes/Todo.md`. A
/// note answers to its path inside the vault, not to the folders the vault
/// sits in.
#[test]
fn a_path_through_the_vaults_parent_folders_does_not_resolve() {
    let vault = PathBuf::from("/home/me/notes");
    let todo = note_at(vault.join("Todo.md"), &[], &[]);
    let index = note_at(
        vault.join("index.md"),
        &[
            "notes/Todo",
            "me/notes/Todo",
            "/home/me/notes/Todo.md",
            "Todo",
        ],
        &[],
    );
    let graph = build_in(LinkGraph::with_root(&vault), &[&todo, &index]);

    let broken: Vec<&str> = graph
        .all_unresolved_links()
        .get(&vault.join("index.md"))
        .map(|links| links.iter().map(|l| l.target.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(
        broken,
        ["notes/Todo", "me/notes/Todo", "/home/me/notes/Todo.md"]
    );
    assert_eq!(graph.edge_count(), 1);

    // A vault that does have a `notes` folder is another matter.
    let nested = note_at(vault.join("notes/Todo.md"), &[], &[]);
    let graph = build_in(LinkGraph::with_root(&vault), &[&todo, &nested, &index]);
    assert_eq!(
        graph.backlink_sources(&vault.join("notes/Todo.md")),
        [&vault.join("index.md")]
    );
}

/// A graph made with `LinkGraph::new()` has no root, so it names each note
/// by the whole path it was given, as before.
#[test]
fn a_graph_with_no_root_names_notes_by_their_whole_path() {
    let files = [
        note_at("wiki/Topic.md".into(), &[], &[]),
        note_at("index.md".into(), &["wiki/Topic", "Topic"], &[]),
        note_at("/abs/tables/customers.md".into(), &[], &[]),
        note_at(
            "/abs/tables/orders.md".into(),
            &["/tables/customers.md"],
            &[],
        ),
    ];
    let graph = build_in(LinkGraph::new(), &files.iter().collect::<Vec<_>>());
    assert_eq!(graph.edge_count(), 3);
    assert!(graph.all_unresolved_links().is_empty());
}

/// A link typed with one character for `é` reaches a file whose name is
/// stored as `e` and a combining accent, as macOS and iCloud Drive often
/// store it, and the other way round. Aliases compare the same way.
#[test]
fn names_match_however_their_accents_are_encoded() {
    let decomposed = "Cafe\u{301}";
    let composed = "Caf\u{e9}";
    let files = [
        note(&format!("{decomposed}.md"), &[], &[]),
        note("lieux/Cr\u{e8}me.md", &[], &["Re\u{301}sume\u{301}"]),
        note(
            "index.md",
            &[
                composed,
                "CAF\u{c9}.md#Menu",
                "lieux/Cre\u{300}me",
                "r\u{e9}sum\u{e9}",
            ],
            &[],
        ),
    ];
    let graph = build(&files.iter().collect::<Vec<_>>());
    assert_eq!(broken(&graph), []);
    assert_eq!(backlinks(&graph, &format!("{decomposed}.md")), ["index.md"]);
    assert_eq!(backlinks(&graph, "lieux/Cr\u{e8}me.md"), ["index.md"]);
    assert_eq!(graph.edge_count(), 4);
}

// ---------------------------------------------------------------------------
// Notes and the files that are not notes
// ---------------------------------------------------------------------------

/// A note titled `Node.js` is the file `Node.js.md`, and `[[Node.js]]` is
/// the link Obsidian writes to it. A target is tried against the notes
/// before its last few characters are read as a file extension.
#[test]
fn a_link_to_a_note_named_like_a_file_is_an_edge() {
    let files = [
        note("Node.js.md", &[], &[]),
        note("package.json.md", &[], &[]),
        note("Vue.js.md", &[], &[]),
        note("styles/site.css.md", &[], &[]),
        note(
            "stack.md",
            &[
                "Node.js",
                "package.json#scripts",
                "Vue.js",
                "styles/site.css",
            ],
            &[],
        ),
    ];
    let graph = build(&files.iter().collect::<Vec<_>>());

    assert_eq!(graph.resolve("Node.js"), Some(&full("Node.js.md")));
    assert_eq!(
        graph.resolve("package.json#scripts"),
        Some(&full("package.json.md"))
    );
    assert_eq!(backlinks(&graph, "Node.js.md"), ["stack.md"]);
    assert_eq!(graph.edge_count(), 4);
    assert_eq!(broken(&graph), []);
}

/// A graph that has not been told which files the vault holds takes a
/// target with an attachment's extension to be one, and says nothing about
/// it. That covers every format Obsidian opens besides Markdown.
#[test]
fn without_a_listing_an_attachment_is_known_by_its_extension() {
    let accepted = [
        "base", "canvas", "avif", "bmp", "gif", "jpeg", "jpg", "png", "svg", "webp", "flac", "m4a",
        "mp3", "ogg", "wav", "webm", "3gp", "mkv", "mov", "mp4", "ogv", "pdf",
    ];
    let targets: Vec<String> = accepted
        .iter()
        .map(|ext| format!("assets/File.{}", ext.to_uppercase()))
        .chain(["Board.canvas#node".to_string(), "unwritten".to_string()])
        .collect();
    let targets: Vec<&str> = targets.iter().map(String::as_str).collect();
    let index = note("index.md", &targets, &[]);
    let graph = build(&[&index]);

    assert_eq!(graph.edge_count(), 0);
    assert_eq!(broken(&graph), [("index.md".into(), "unwritten".into())]);
}

/// Told which files the vault holds, the graph goes by whether the file is
/// there: found by name or by path like a note, and broken when missing.
#[test]
fn with_a_listing_an_attachment_link_is_valid_when_the_file_exists() {
    let index = note(
        "notes/index.md",
        &[
            "Board.canvas",
            "Tasks.base",
            "memo.3gp",
            "media/clip.ogv",
            "/media/clip.ogv",
            "CHART.PNG",
            "./chart.png",
            "../media/photo.jpg#crop",
            "notes.txt",
            "missing.png",
            "media/missing.pdf",
            "Board",
        ],
        &[],
    );
    let mut graph = LinkGraph::with_root(ROOT);
    graph.add_file(&index).unwrap();
    graph.set_attachments(
        [
            "Board.canvas",
            "Tasks.base",
            "audio/memo.3gp",
            "media/clip.ogv",
            "notes/chart.png",
            "media/photo.jpg",
            "notes.txt",
        ]
        .map(full),
    );
    graph.update_links(&index).unwrap();

    assert_eq!(
        graph.edge_count(),
        0,
        "a file that is not a note is no node"
    );
    assert_eq!(
        broken(&graph),
        [
            // A file other than a note needs its extension, as in Obsidian.
            ("notes/index.md".into(), "Board".into()),
            ("notes/index.md".into(), "media/missing.pdf".into()),
            ("notes/index.md".into(), "missing.png".into()),
        ]
    );
}

/// The listing changes without any note changing: a file that arrives mends
/// the links that asked for it, and one that goes breaks them.
#[test]
fn links_follow_attachments_as_they_come_and_go() {
    let index = note("index.md", &["chart.png", "assets/chart.png"], &[]);
    let mut graph = LinkGraph::with_root(ROOT);
    graph.set_attachments([]);
    write(&mut graph, &index);
    assert_eq!(broken(&graph).len(), 2);

    // One changed path, as a write through the server reports it.
    graph.attachment_changed(&full("assets/chart.png"), true);
    assert_eq!(broken(&graph), []);
    graph.attachment_changed(&full("assets/chart.png"), false);
    assert_eq!(broken(&graph).len(), 2);

    // A new listing, as a scan of the vault finds it.
    let listing: std::collections::HashSet<PathBuf> = [full("img/chart.png")].into();
    assert_eq!(
        graph.attachments_differing(&listing),
        Some(vec![full("img/chart.png")])
    );
    graph.set_attachments(listing.clone());
    assert_eq!(graph.attachments_differing(&listing), Some(vec![]));
    assert_eq!(
        broken(&graph),
        [("index.md".into(), "assets/chart.png".into())]
    );
}

/// A first listing replaces the guesses made from extensions.
#[test]
fn a_first_listing_settles_the_links_judged_by_extension() {
    let index = note("index.md", &["here.png", "gone.png", "notes.txt"], &[]);
    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &index);
    assert_eq!(broken(&graph), [("index.md".into(), "notes.txt".into())]);

    graph.set_attachments([full("here.png"), full("notes.txt")]);
    assert_eq!(broken(&graph), [("index.md".into(), "gone.png".into())]);

    // One changed path means nothing to a graph with no listing.
    let mut unlisted = LinkGraph::with_root(ROOT);
    write(&mut unlisted, &index);
    assert_eq!(unlisted.attachments_differing(&Default::default()), None);
    unlisted.attachment_changed(&full("notes.txt"), true);
    assert_eq!(broken(&unlisted), [("index.md".into(), "notes.txt".into())]);
}

/// `[[Node.js]]` is satisfied by a file `Node.js` until the note
/// `Node.js.md` is written; then it is a link to the note.
#[test]
fn a_new_note_takes_the_links_a_file_was_answering() {
    let stack = note("stack.md", &["Node.js"], &[]);
    let node = note("Node.js.md", &[], &[]);
    let mut graph = LinkGraph::with_root(ROOT);
    graph.set_attachments([full("vendor/Node.js")]);
    write(&mut graph, &stack);
    assert!(edges(&graph).is_empty() && broken(&graph).is_empty());

    write(&mut graph, &node);
    assert_eq!(edges(&graph), [edge("stack.md", "Node.js.md", "Node.js")]);

    graph.remove_file(&full("Node.js.md")).unwrap();
    assert!(edges(&graph).is_empty() && broken(&graph).is_empty());
}

// ---------------------------------------------------------------------------
// A new name that outranks what a link resolved to
// ---------------------------------------------------------------------------

/// `x.md` links `[[Foo]]`, answered by the alias `Foo` on `a.md`. Then the
/// note `Foo.md` is created. A note's own name outranks an alias, so the
/// link now means `Foo.md`, as it would after a restart.
#[test]
fn a_new_note_takes_the_links_an_alias_was_answering() {
    let a = note("a.md", &[], &["Foo"]);
    let x = note("x.md", &["Foo"], &[]);
    let foo = note("Foo.md", &[], &[]);

    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &a);
    write(&mut graph, &x);
    assert_eq!(backlinks(&graph, "a.md"), ["x.md"]);
    write(&mut graph, &foo);

    let fresh = build(&[&a, &x, &foo]);
    assert_eq!(edges(&fresh), [edge("x.md", "Foo.md", "Foo")]);
    assert_eq!(edges(&graph), edges(&fresh));
}

/// `x.md` links `[[Note]]`, answered by `deep/Note.md`, the only note of
/// that name. Then `Note.md` is created beside `x.md`.
#[test]
fn a_new_namesake_takes_the_bare_links_it_is_nearer_to() {
    let deep = note("deep/Note.md", &[], &[]);
    let x = note("x.md", &["Note"], &[]);
    let root = note("Note.md", &[], &[]);

    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &deep);
    write(&mut graph, &x);
    assert_eq!(backlinks(&graph, "deep/Note.md"), ["x.md"]);
    write(&mut graph, &root);

    let fresh = build(&[&deep, &x, &root]);
    assert_eq!(backlinks(&fresh, "Note.md"), ["x.md"]);
    assert_eq!(backlinks(&graph, "Note.md"), ["x.md"]);
    assert_eq!(backlinks(&graph, "deep/Note.md"), Vec::<String>::new());
    assert_eq!(edges(&graph), edges(&fresh));
}

/// `x.md` links `[[Bar]]`, answered by the alias `Bar` on `b.md`. Then
/// `a.md`, which sorts first, is edited to list the alias `Bar` too.
#[test]
fn a_gained_alias_takes_the_links_it_now_outranks() {
    let a_before = note("a.md", &[], &[]);
    let a_after = note("a.md", &[], &["Bar"]);
    let b = note("b.md", &[], &["Bar"]);
    let x = note("x.md", &["Bar"], &[]);

    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &a_before);
    write(&mut graph, &b);
    write(&mut graph, &x);
    assert_eq!(backlinks(&graph, "b.md"), ["x.md"]);
    write(&mut graph, &a_after);

    let fresh = build(&[&a_after, &b, &x]);
    assert_eq!(backlinks(&fresh, "a.md"), ["x.md"]);
    assert_eq!(edges(&graph), edges(&fresh));
}

/// `a.md` has the alias `Foo` and links `[[Foo]]`: a link to itself, which
/// is valid and draws no edge. Once `Foo.md` exists the link means that
/// note. (A bare link to a note's own name stays a link to itself whatever
/// else is created, since its own folder is read first.)
#[test]
fn a_link_to_the_note_itself_follows_a_note_that_outranks_it() {
    let a = note("a.md", &["Foo"], &["Foo"]);
    let foo = note("Foo.md", &[], &[]);
    let deep = note("deep/Note.md", &["Note"], &[]);
    let root = note("Note.md", &[], &[]);

    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &a);
    write(&mut graph, &deep);
    assert!(edges(&graph).is_empty() && broken(&graph).is_empty());
    write(&mut graph, &foo);
    write(&mut graph, &root);

    let fresh = build(&[&a, &foo, &deep, &root]);
    assert_eq!(edges(&fresh), [edge("a.md", "Foo.md", "Foo")]);
    assert_eq!(edges(&graph), edges(&fresh));
    assert_eq!(broken(&graph), []);

    // And back to itself when that note goes.
    graph.remove_file(&full("Foo.md")).unwrap();
    assert!(edges(&graph).is_empty() && broken(&graph).is_empty());
}

/// `a/src.md` links `./x`. There is no `a/x.md`, so the link falls back to
/// the only `x`, `b/x.md`. Then `a/x.md` is created: the note the relative
/// path names.
#[test]
fn a_relative_link_follows_the_note_created_at_its_path() {
    let other = note("b/x.md", &[], &[]);
    let src = note("a/src.md", &["./x"], &[]);
    let named = note("a/x.md", &[], &[]);

    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &other);
    write(&mut graph, &src);
    assert_eq!(backlinks(&graph, "b/x.md"), ["a/src.md"]);
    write(&mut graph, &named);

    let fresh = build(&[&other, &src, &named]);
    assert_eq!(backlinks(&fresh, "a/x.md"), ["a/src.md"]);
    assert_eq!(edges(&graph), edges(&fresh));
}

/// `Note.md` and `deep/Note.md`; `x.md` links `[[Note]]`, which means the
/// one beside it. Delete `Note.md` and the link falls through to
/// `deep/Note.md`; write `Note.md` again (an undo, a rollback, a move away
/// and back, or a Git commit applied to the index, which removes and
/// re-adds every note it modified) and the link is back.
#[test]
fn deleting_and_recreating_a_note_gives_it_its_backlinks_back() {
    let root = note("Note.md", &[], &[]);
    let deep = note("deep/Note.md", &[], &[]);
    let x = note("x.md", &["Note"], &[]);

    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &root);
    write(&mut graph, &deep);
    write(&mut graph, &x);
    assert_eq!(backlinks(&graph, "Note.md"), ["x.md"]);

    graph.remove_file(&full("Note.md")).unwrap();
    assert_eq!(backlinks(&graph, "deep/Note.md"), ["x.md"]);
    write(&mut graph, &root);

    let fresh = build(&[&root, &deep, &x]);
    assert_eq!(backlinks(&fresh, "Note.md"), ["x.md"]);
    assert_eq!(edges(&graph), edges(&fresh));
}

/// Broken relative links resolve when the note each one names appears.
#[test]
fn a_broken_relative_link_resolves_when_its_note_appears() {
    let src = note("b/src.md", &["../a/x.md", "./y#Part", "../../top"], &[]);
    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &src);
    assert_eq!(broken(&graph).len(), 3);

    let x = note("a/x.md", &[], &[]);
    let y = note("b/y.md", &[], &[]);
    write(&mut graph, &x);
    write(&mut graph, &y);

    let fresh = build(&[&src, &x, &y]);
    assert_eq!(edges(&graph), edges(&fresh));
    assert_eq!(broken(&graph), broken(&fresh));
    assert_eq!(edges(&graph).len(), 2);
}

#[test]
fn removing_a_note_repoints_or_breaks_its_inbound_links() {
    let root = note("Note.md", &[], &["Shortcut"]);
    let deep = note("deep/Note.md", &[], &[]);
    let x = note("x.md", &["Note", "note.md#H", "Shortcut", "./Note"], &[]);

    let mut graph = build(&[&root, &deep, &x]);
    graph.remove_file(&full("Note.md")).unwrap();

    let fresh = build(&[&deep, &x]);
    assert_eq!(edges(&graph), edges(&fresh));
    assert_eq!(broken(&graph), broken(&fresh));
    assert_eq!(broken(&graph), [("x.md".into(), "Shortcut".into())]);
}

#[test]
fn a_dropped_alias_releases_its_links() {
    let a_before = note("a.md", &["Plan"], &["Plan"]);
    let a_after = note("a.md", &["Plan"], &[]);
    let b = note("b.md", &[], &["Plan"]);
    let x = note("x.md", &["Plan"], &[]);

    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &a_before);
    write(&mut graph, &b);
    write(&mut graph, &x);
    assert_eq!(backlinks(&graph, "a.md"), ["x.md"]);
    // The aliases alone change here, as `add_file` reports them.
    graph.add_file(&a_after).unwrap();

    let fresh = build(&[&a_after, &b, &x]);
    assert_eq!(edges(&graph), edges(&fresh));
    // Both `x.md`'s link and the one `a.md` held to itself now mean `b.md`.
    assert_eq!(backlinks(&graph, "b.md"), ["a.md", "x.md"]);
}

/// A note's broken links are kept in the order the note holds them, whenever
/// each one broke.
#[test]
fn broken_links_stay_in_the_order_of_the_note() {
    let targets = note("t.md", &[], &["one", "three"]);
    let x = note("x.md", &["one", "two", "three", "four"], &[]);
    let mut graph = LinkGraph::with_root(ROOT);
    write(&mut graph, &targets);
    write(&mut graph, &x);
    graph.remove_file(&full("t.md")).unwrap();

    let held: Vec<&str> = graph.all_unresolved_links()[&full("x.md")]
        .iter()
        .map(|link| link.target.as_str())
        .collect();
    assert_eq!(held, ["one", "two", "three", "four"]);
}
