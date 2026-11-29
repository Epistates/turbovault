//! The link graph after any sequence of changes equals one rebuilt from the
//! notes that are left.
//!
//! The vault manager drives the graph two ways:
//! - at startup, `add_file` for every note, the listing of the vault's other
//!   files, then `update_links` for every note;
//! - on every write, outside edit, move and delete, and each drained Git
//!   commit: per changed path, `add_file` + `update_links` for a note that
//!   is there, `remove_file` for one that is gone, and `attachment_changed`
//!   or a new listing for a file that is not a note.
//!
//! Which note a link means depends on which notes exist, so a change to one
//! note can re-point links in others. These tests apply random sequences of
//! the second kind and, after every step, compare the graph with one built
//! the first way from the same notes. Edges (source, target, target as
//! written), broken links and the node set must all agree. A failure prints
//! the shortest sequence of steps that still diverges.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use turbovault_core::prelude::*;
use turbovault_graph::LinkGraph;

const ROOT: &str = "/vault";

#[derive(Clone, Debug, PartialEq)]
struct Spec {
    links: Vec<String>,
    aliases: Vec<String>,
}

#[derive(Clone, Debug)]
enum Op {
    /// A note written or changed.
    Upsert(String, Spec),
    /// A note gone.
    Remove(String),
    /// A file that is not a note appears (`true`) or goes, reported as one
    /// changed path.
    Attachment(String, bool),
    /// The same, found by listing the vault again.
    Relisted(String, bool),
}

/// The vault a sequence of steps leaves behind.
#[derive(Clone, Debug, Default)]
struct Model {
    notes: BTreeMap<String, Spec>,
    attachments: BTreeSet<String>,
    /// Whether the graph is told which files the vault holds. Without a
    /// listing it goes by a target's extension.
    listed: bool,
}

impl Model {
    fn listing(&self) -> Vec<PathBuf> {
        self.attachments.iter().map(|rel| full(rel)).collect()
    }

    fn record(&mut self, op: &Op) {
        match op {
            Op::Upsert(rel, spec) => {
                self.notes.insert(rel.clone(), spec.clone());
            }
            Op::Remove(rel) => {
                self.notes.remove(rel);
            }
            Op::Attachment(rel, present) | Op::Relisted(rel, present) => {
                if *present {
                    self.attachments.insert(rel.clone());
                } else {
                    self.attachments.remove(rel);
                }
            }
        }
    }

    /// A graph for this vault, as startup builds it.
    fn rebuild(&self) -> LinkGraph {
        let files: Vec<VaultFile> = self
            .notes
            .iter()
            .map(|(rel, spec)| vault_file(rel, spec))
            .collect();
        let mut graph = LinkGraph::with_root(ROOT);
        for file in &files {
            graph.add_file(file).unwrap();
        }
        if self.listed {
            graph.set_attachments(self.listing());
        }
        for file in &files {
            graph.update_links(file).unwrap();
        }
        graph
    }
}

fn full(rel: &str) -> PathBuf {
    PathBuf::from(ROOT).join(rel)
}

fn vault_file(rel: &str, spec: &Spec) -> VaultFile {
    let path = full(rel);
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
    file.links = spec
        .links
        .iter()
        .enumerate()
        .map(|(i, target)| Link {
            type_: LinkType::WikiLink,
            source_file: path.clone(),
            target: target.clone(),
            display_text: None,
            position: SourcePosition::new(0, 0, i * 10, 10),
            resolved_target: None,
            is_valid: true,
        })
        .collect();
    if !spec.aliases.is_empty() {
        let mut data = HashMap::new();
        data.insert(
            "aliases".to_string(),
            serde_json::Value::Array(
                spec.aliases
                    .iter()
                    .map(|a| serde_json::Value::String(a.clone()))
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

/// One changed path, applied the way the manager applies it. `model` is the
/// vault with the step already made.
fn apply(graph: &mut LinkGraph, op: &Op, model: &Model) {
    match op {
        Op::Upsert(rel, spec) => {
            let file = vault_file(rel, spec);
            graph.add_file(&file).unwrap();
            graph.update_links(&file).unwrap();
        }
        Op::Remove(rel) => graph.remove_file(&full(rel)).unwrap(),
        Op::Attachment(rel, present) => graph.attachment_changed(&full(rel), *present),
        Op::Relisted(..) => graph.set_attachments(model.listing()),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    nodes: Vec<String>,
    /// (source, target note, target as written)
    edges: Vec<(String, String, String)>,
    /// (source, target as written), each note's in the order the graph
    /// holds them.
    broken: Vec<(String, Vec<String>)>,
}

fn rel(path: &std::path::Path) -> String {
    path.strip_prefix(ROOT)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn snapshot(graph: &LinkGraph) -> Snapshot {
    let mut nodes: Vec<String> = graph.all_files().iter().map(|p| rel(p)).collect();
    nodes.sort();
    let mut edges = Vec::new();
    for source in graph.all_files() {
        for (target, links) in graph.forward_links(&source).unwrap() {
            for link in links {
                assert!(link.is_valid, "an edge is a valid link");
                edges.push((rel(&source), rel(&target), link.target));
            }
        }
    }
    edges.sort();
    let mut broken = Vec::new();
    for (source, links) in graph.all_unresolved_links() {
        assert!(
            !links.is_empty(),
            "a note with no broken links has no entry"
        );
        for link in links {
            assert!(!link.is_valid, "a broken link is not valid");
        }
        broken.push((
            rel(source),
            links.iter().map(|link| link.target.clone()).collect(),
        ));
    }
    broken.sort();
    Snapshot {
        nodes,
        edges,
        broken,
    }
}

/// Run `ops` one at a time. The index of the first step after which the
/// graph differs from a rebuild, with both snapshots.
fn first_divergence(ops: &[Op], listed: bool) -> Option<(usize, Snapshot, Snapshot)> {
    let mut model = Model {
        listed,
        ..Model::default()
    };
    let mut graph = LinkGraph::with_root(ROOT);
    if listed {
        graph.set_attachments(model.listing());
    }
    for (step, op) in ops.iter().enumerate() {
        model.record(op);
        apply(&mut graph, op, &model);
        let incremental = snapshot(&graph);
        let fresh = snapshot(&model.rebuild());
        if incremental != fresh {
            return Some((step, incremental, fresh));
        }
    }
    None
}

/// Greedy minimisation: drop whole steps, then single links and aliases,
/// while the sequence still diverges.
fn minimise(mut ops: Vec<Op>, listed: bool) -> Vec<Op> {
    let diverges = |ops: &[Op]| first_divergence(ops, listed).is_some();
    loop {
        let mut shrunk = false;
        let mut i = 0;
        while i < ops.len() {
            let mut candidate = ops.clone();
            candidate.remove(i);
            if diverges(&candidate) {
                ops = candidate;
                shrunk = true;
            } else {
                i += 1;
            }
        }
        for i in 0..ops.len() {
            while let Op::Upsert(rel, spec) = &ops[i] {
                let mut smaller = None;
                for l in 0..spec.links.len() {
                    let mut s = spec.clone();
                    s.links.remove(l);
                    let mut candidate = ops.clone();
                    candidate[i] = Op::Upsert(rel.clone(), s);
                    if diverges(&candidate) {
                        smaller = Some(candidate);
                        break;
                    }
                }
                if smaller.is_none() {
                    for a in 0..spec.aliases.len() {
                        let mut s = spec.clone();
                        s.aliases.remove(a);
                        let mut candidate = ops.clone();
                        candidate[i] = Op::Upsert(rel.clone(), s);
                        if diverges(&candidate) {
                            smaller = Some(candidate);
                            break;
                        }
                    }
                }
                match smaller {
                    Some(candidate) => {
                        ops = candidate;
                        shrunk = true;
                    }
                    None => break,
                }
            }
        }
        if !shrunk {
            return ops;
        }
    }
}

/// A small deterministic generator, so a failure reproduces exactly.
struct XorShift(u64);

impl XorShift {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

struct Universe {
    /// Vault-relative note paths.
    paths: Vec<&'static str>,
    /// Aliases a note may list; `None` owner means any note may take it.
    aliases: Vec<(&'static str, Option<&'static str>)>,
    /// Link targets as written.
    targets: Vec<&'static str>,
    /// Vault-relative paths of files that are not notes. With none, the
    /// graph is never given a listing.
    attachments: Vec<&'static str>,
}

fn random_ops(rng: &mut XorShift, universe: &Universe, steps: usize) -> Vec<Op> {
    let mut live: Vec<&str> = Vec::new();
    let mut attached: BTreeSet<&str> = BTreeSet::new();
    let mut ops = Vec::with_capacity(steps);
    let spec = |rng: &mut XorShift, path: &str| {
        let links = (0..rng.below(4))
            .map(|_| rng.pick(&universe.targets).to_string())
            .collect();
        let mut aliases: Vec<String> = Vec::new();
        if !universe.aliases.is_empty() {
            for _ in 0..rng.below(3) {
                let (alias, owner) = universe.aliases[rng.below(universe.aliases.len())];
                if owner.is_none_or(|owner| owner == path) {
                    aliases.push(alias.to_string());
                }
            }
        }
        Spec { links, aliases }
    };
    for _ in 0..steps {
        match rng.below(12) {
            // A delete.
            0 | 1 if !live.is_empty() => {
                let gone = live.swap_remove(rng.below(live.len()));
                ops.push(Op::Remove(gone.to_string()));
            }
            // A rename: the note's links and aliases under a new path. A
            // link-aware move reports the destination first and the source
            // last; a plain `move_file` reports the source first.
            2 if !live.is_empty() => {
                let from = live.swap_remove(rng.below(live.len()));
                let to = rng.pick(&universe.paths);
                let moved = spec(rng, to);
                if !live.contains(&to) {
                    live.push(to);
                }
                if rng.below(2) == 0 {
                    ops.push(Op::Upsert(to.to_string(), moved));
                    if from != to {
                        ops.push(Op::Remove(from.to_string()));
                    }
                } else {
                    if from != to {
                        ops.push(Op::Remove(from.to_string()));
                    }
                    ops.push(Op::Upsert(to.to_string(), moved));
                }
            }
            // A file that is not a note comes or goes.
            3 | 4 if !universe.attachments.is_empty() => {
                let path = rng.pick(&universe.attachments);
                let present = !attached.remove(path);
                if present {
                    attached.insert(path);
                }
                ops.push(if rng.below(2) == 0 {
                    Op::Attachment(path.to_string(), present)
                } else {
                    Op::Relisted(path.to_string(), present)
                });
            }
            // A create or an edit (links and aliases both change).
            _ => {
                let path = rng.pick(&universe.paths);
                if !live.contains(&path) {
                    live.push(path);
                }
                ops.push(Op::Upsert(path.to_string(), spec(rng, path)));
            }
        }
    }
    ops
}

fn describe(ops: &[Op]) -> String {
    ops.iter()
        .map(|op| match op {
            Op::Upsert(rel, spec) => format!(
                "  write  {rel}  links={:?} aliases={:?}",
                spec.links, spec.aliases
            ),
            Op::Remove(rel) => format!("  delete {rel}"),
            Op::Attachment(rel, true) => format!("  attach {rel}"),
            Op::Attachment(rel, false) => format!("  detach {rel}"),
            Op::Relisted(rel, true) => format!("  attach {rel} (found by listing)"),
            Op::Relisted(rel, false) => format!("  detach {rel} (found by listing)"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Run `steps` random steps per seed, and fail with the shortest diverging
/// sequence of any seed that diverges.
fn assert_matches_a_rebuild(universe: &Universe, steps: usize) {
    let listed = !universe.attachments.is_empty();
    let mut reports = Vec::new();
    for seed in [0x9e37_79b9_7f4a_7c15u64, 0x2545_f491_4f6c_dd1d, 7, 99] {
        let mut rng = XorShift(seed);
        let ops = random_ops(&mut rng, universe, steps);
        if let Some((step, _, _)) = first_divergence(&ops, listed) {
            let minimal = minimise(ops[..=step].to_vec(), listed);
            let (_, incremental, fresh) = first_divergence(&minimal, listed).unwrap();
            reports.push(format!(
                "seed {seed:#x}: diverged at step {step}. Shortest sequence ({} steps):\n{}\n  incremental edges: {:?}\n  rebuild edges:     {:?}\n  incremental broken: {:?}\n  rebuild broken:     {:?}",
                minimal.len(),
                describe(&minimal),
                incremental.edges,
                fresh.edges,
                incremental.broken,
                fresh.broken,
            ));
        }
    }
    assert!(
        reports.is_empty(),
        "the incremental graph differs from a rebuild:\n\n{}",
        reports.join("\n\n")
    );
}

/// Names that cannot outrank one another: every stem lives at one path only,
/// every alias belongs to one note and equals no stem or path suffix. Still
/// covered: folders, relative targets (`./`, `../`, with and without `.md`),
/// `/`-rooted targets, fragments, mixed case, self-links, same-note anchors,
/// links to notes that do not exist yet, deletes and renames.
#[test]
fn no_outranking_universe_matches_a_rebuild() {
    let universe = Universe {
        paths: vec![
            "n0.md",
            "n1.md",
            "d/n2.md",
            "d/n3.md",
            "d/e/n4.md",
            "f/n5.md",
            "f/g/n6.md",
            "n7.md",
        ],
        aliases: vec![
            ("zero", Some("n0.md")),
            ("Two Words", Some("d/n2.md")),
            ("deep/alias", Some("d/e/n4.md")),
            ("five", Some("f/n5.md")),
        ],
        targets: vec![
            "n0",
            "N1",
            "n2.md",
            "n3#Part",
            "d/n3",
            "d/e/n4",
            "e/n4.md",
            "/f/n5.md",
            "f/g/n6#^block",
            "n7",
            "./n3",
            "./e/n4.md",
            "../n0",
            "../d/n2.md",
            "../../n1",
            "./n9",
            "../f/n5",
            "zero",
            "two words",
            "Deep/Alias",
            "five#H",
            "missing",
            "#anchor",
            "n6",
        ],
        attachments: vec![],
    };
    assert_matches_a_rebuild(&universe, 2000);
}

/// The names a real vault has: the same stem in several folders, names that
/// differ only by case, an alias equal to another note's stem or path, a
/// folder named like a note, relative targets whose note appears later, and
/// a note named like an image. Each new note or alias can take links that
/// resolved somewhere else until then.
#[test]
fn colliding_names_match_a_rebuild() {
    let universe = Universe {
        paths: vec![
            "note.md",
            "Note.md",
            "a/note.md",
            "b/note.md",
            "a/b/note.md",
            "foo.md",
            "a/foo.md",
            "x.md",
            "a/x.md",
            "b/x.md",
            "a.md",
            "b/a.md",
            "pic.png.md",
        ],
        aliases: vec![
            ("foo", None),
            ("Note", None),
            ("a/note", None),
            ("al", None),
            ("x", None),
            ("b/x", None),
        ],
        targets: vec![
            "note",
            "NOTE.md",
            "foo",
            "Foo#Part",
            "x",
            "a",
            "al",
            "a/note",
            "b/note.md",
            "a/b/note",
            "/a/foo.md",
            "/note",
            "b/x",
            "./x",
            "./note.md",
            "../x",
            "../a/x.md",
            "../note#H",
            "./b/note",
            "b/../a/x",
            "pic.png",
            "missing",
            "#anchor",
        ],
        attachments: vec![],
    };
    assert_matches_a_rebuild(&universe, 2000);
}

/// Files that are not notes come and go beside notes named like them. A link
/// is to the note when there is one, to the file when there is not, and
/// broken when there is neither, and each arrival or departure moves the
/// links that asked for that name.
#[test]
fn attachments_coming_and_going_match_a_rebuild() {
    let universe = Universe {
        paths: vec![
            "Node.js.md",
            "a/Node.js.md",
            "pic.png.md",
            "x.md",
            "a/x.md",
            "b/c/y.md",
        ],
        aliases: vec![("pic.png", None), ("Board.canvas", None)],
        targets: vec![
            "pic.png",
            "PIC.PNG",
            "a/pic.png",
            "./pic.png",
            "../pic.png",
            "/a/pic.png",
            "Board.canvas",
            "/a/Board.canvas",
            "c/Board.canvas",
            "Node.js",
            "node.js#Install",
            "a/Node.js",
            "data.json",
            "b/data.json",
            "missing.png",
            "notes.txt",
            "x",
            "y",
        ],
        attachments: vec![
            "pic.png",
            "a/pic.png",
            "Board.canvas",
            "a/Board.canvas",
            "b/c/Board.canvas",
            "Node.js",
            "b/data.json",
            "notes.txt",
        ],
    };
    assert_matches_a_rebuild(&universe, 1500);
}

// ---------------------------------------------------------------------------
// The same property from two narrower angles
// ---------------------------------------------------------------------------

const PATHS: &[&str] = &[
    "note.md",
    "Note.md",
    "a/note.md",
    "b/note.md",
    "a/b/note.md",
    "foo.md",
    "a/foo.md",
    "x.md",
    "a/x.md",
    "b/x.md",
    "a.md",
    "b/a.md",
];
const ALIASES: &[&str] = &["foo", "Note", "a/note", "al", "x", "b/x"];
const TARGETS: &[&str] = &[
    "note",
    "NOTE.md",
    "foo",
    "Foo#Part",
    "x",
    "a",
    "al",
    "a/note",
    "b/note.md",
    "a/b/note",
    "/a/foo.md",
    "b/x",
    "./x",
    "./note.md",
    "../x",
    "../a/x.md",
    "../note#H",
    "./b/note",
    "missing",
    "#anchor",
];

fn random_spec(rng: &mut XorShift) -> Spec {
    Spec {
        links: (0..rng.below(4))
            .map(|_| rng.pick(TARGETS).to_string())
            .collect(),
        aliases: (0..rng.below(3))
            .map(|_| rng.pick(ALIASES).to_string())
            .collect(),
    }
}

/// The graph's name indexes never drift: for every note and every target,
/// `resolve_from` on the live graph names the note a rebuild names, through
/// any sequence of creates, edits, alias changes and deletes with colliding
/// names.
#[test]
fn the_resolver_always_agrees_with_a_rebuild() {
    for seed in [0x9e37_79b9_7f4a_7c15u64, 0x2545_f491_4f6c_dd1d, 7] {
        let mut rng = XorShift(seed);
        let mut graph = LinkGraph::with_root(ROOT);
        let mut model = Model::default();
        for step in 0..1000 {
            let path = rng.pick(PATHS);
            let op = if rng.below(4) == 0 {
                Op::Remove(path.to_string())
            } else {
                Op::Upsert(path.to_string(), random_spec(&mut rng))
            };
            model.record(&op);
            apply(&mut graph, &op, &model);

            let fresh = model.rebuild();
            for source in model.notes.keys() {
                for target in TARGETS {
                    assert_eq!(
                        graph.resolve_from(&full(source), target),
                        fresh.resolve_from(&full(source), target),
                        "seed {seed:#x} step {step}: {source} -> {target}"
                    );
                }
            }
        }
    }
}

/// From a freshly built graph, any sequence of deletes, link edits and alias
/// drops (nothing that adds a name) keeps the graph equal to a rebuild.
#[test]
fn deletes_edits_and_alias_drops_match_a_rebuild() {
    for seed in [
        0x9e37_79b9_7f4a_7c15u64,
        0x2545_f491_4f6c_dd1d,
        7,
        99,
        12345,
    ] {
        let mut rng = XorShift(seed);
        for _round in 0..100 {
            let mut model = Model::default();
            for path in PATHS {
                if rng.below(4) != 0 {
                    model.notes.insert(path.to_string(), random_spec(&mut rng));
                }
            }
            let mut graph = model.rebuild();
            for step in 0..12 {
                let live: Vec<String> = model.notes.keys().cloned().collect();
                if live.is_empty() {
                    break;
                }
                let path = live[rng.below(live.len())].clone();
                let before = model.notes[&path].clone();
                let op = match rng.below(3) {
                    0 => Op::Remove(path.clone()),
                    // New links, the same aliases.
                    1 => Op::Upsert(
                        path.clone(),
                        Spec {
                            links: random_spec(&mut rng).links,
                            ..before
                        },
                    ),
                    // The same links, one alias fewer.
                    _ => {
                        let mut aliases = before.aliases.clone();
                        if !aliases.is_empty() {
                            aliases.remove(rng.below(aliases.len()));
                        }
                        Op::Upsert(path.clone(), Spec { aliases, ..before })
                    }
                };
                model.record(&op);
                apply(&mut graph, &op, &model);
                assert_eq!(
                    snapshot(&graph),
                    snapshot(&model.rebuild()),
                    "seed {seed:#x} step {step}: after touching {path}"
                );
            }
        }
    }
}
