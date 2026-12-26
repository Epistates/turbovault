//! Link graph using petgraph for vault relationship analysis
//!
//! # Which note a link means
//!
//! A link's target is read as a path, with any `#heading` cut off, compared
//! without regard to case, to a trailing `.md` or to how accents are encoded
//! (Unicode NFC). The first of these that finds a note decides:
//!
//! 1. The note at that path from the linking note's own folder, unless the
//!    target starts with `/`. `[[README]]` and `[x](docs/setup.md)` written
//!    in `zeta/plan.md` mean `zeta/README.md` and `zeta/docs/setup.md` when
//!    those exist; `../` steps up a folder.
//! 2. The note at exactly that path from the vault root.
//! 3. A note with that name, for a target with no folder; then a note with
//!    that alias; then a note whose path ends with the target's folders and
//!    name. Of several, the one in the fewest folders wins, then the first
//!    by path.
//!
//! A target no note answers to may still name a file that is not a note (an
//! image, a PDF, a canvas). Such a link is not an edge, since the graph's
//! nodes are notes, and it is not broken either. See
//! [`LinkGraph::set_attachments`].
//!
//! # Staying right as the vault changes
//!
//! Which note a link means depends on which notes exist, so a new note, a
//! removed one or a changed alias can re-point links in notes that did not
//! change themselves. The graph keeps every link it was given, resolved or
//! not, filed under the name it asks for, and resolves again exactly the
//! links filed under a name that came or went. After any sequence of
//! [`LinkGraph::add_file`], [`LinkGraph::update_links`] and
//! [`LinkGraph::remove_file`] it holds the same edges and broken links as a
//! graph built from the same notes from scratch.

use petgraph::prelude::*;
use petgraph::unionfind::UnionFind;
use petgraph::visit::{EdgeRef, IntoEdgeReferences, NodeIndexable};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use turbovault_core::prelude::*;

/// Node index type for graph
type NodeIndex = petgraph::graph::NodeIndex;

/// Link graph for analyzing vault relationships
pub struct LinkGraph {
    /// Directed graph: nodes are file paths, edges are links. A stable graph,
    /// so removing a node or edge never renumbers another one and the index
    /// maps below stay valid without fixing up.
    graph: StableDiGraph<PathBuf, Link>,

    /// The vault's folder. A note is named by its path inside it, so a link
    /// can't resolve through the folders the vault itself sits in. `None`
    /// names each note by its whole path.
    root: Option<PathBuf>,

    /// Map from file name (stem, folded) to node indices. Several notes
    /// can share a stem (`a/Note.md` and `b/note.md`, or `Note.md` and
    /// `NOTE.md` on a case-sensitive filesystem); [`Self::preferred`] picks
    /// which one a bare link means.
    file_index: HashMap<String, Vec<NodeIndex>>,

    /// Map from aliases (folded) to node indices.
    /// Same multi-value semantics as `file_index`.
    alias_index: HashMap<String, Vec<NodeIndex>>,

    /// The aliases each node is registered under in `alias_index`, so that
    /// re-adding a note drops the aliases its frontmatter no longer lists
    /// and removing it touches only its own keys.
    node_aliases: HashMap<NodeIndex, Vec<String>>,

    /// Map from full path to node index (for quick lookups)
    path_index: HashMap<PathBuf, NodeIndex>,

    /// Map from a note's whole path inside the vault (folded, without `.md`,
    /// joined by `/`) to node indices: the note a path names exactly.
    exact_path_index: HashMap<String, Vec<NodeIndex>>,

    /// Map from every trailing part of that path (`note`, `b/note`,
    /// `a/b/note`) to node indices, for folder-qualified links like
    /// `[[b/Note]]` without a scan of `path_index`.
    path_suffix_index: HashMap<String, Vec<NodeIndex>>,

    /// Links that name nothing in the vault, grouped by source path, each
    /// note's in the order they appear in it.
    /// Used by HealthAnalyzer for broken link detection.
    unresolved_links: HashMap<PathBuf, Vec<Link>>,

    /// Links that resolve but are not edges: a note's links to itself (an
    /// edge there would distort cycles and centrality), and links to files
    /// that are not notes. They are kept because a new note can outrank
    /// what they resolve to now.
    quiet_links: HashMap<NodeIndex, Vec<Link>>,

    /// The notes holding a link, by the name the link asks for
    /// ([`Target::key`]): every edge, broken link and quiet link. A name
    /// that comes or goes re-resolves the links filed under it and no
    /// others.
    linkers: HashMap<String, HashSet<NodeIndex>>,

    /// The vault's files that are not notes, once the graph has been told
    /// ([`Self::set_attachments`]). Until then a link is taken for one to
    /// such a file by its extension.
    attachments: Option<Attachments>,
}

/// The files in a vault that are not notes.
#[derive(Default)]
struct Attachments {
    paths: HashSet<PathBuf>,
    /// How many of them each trailing part of a path names, keyed like
    /// `LinkGraph::path_suffix_index`.
    names: HashMap<String, usize>,
}

/// What a link comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// It names another note: an edge to it.
    Edge(NodeIndex),
    /// It names its own note, or a file that is not a note.
    Quiet,
    /// It names nothing in the vault.
    Broken,
}

impl LinkGraph {
    /// Create a new link graph
    pub fn new() -> Self {
        Self {
            graph: StableDiGraph::new(),
            root: None,
            file_index: HashMap::new(),
            alias_index: HashMap::new(),
            node_aliases: HashMap::new(),
            path_index: HashMap::new(),
            exact_path_index: HashMap::new(),
            path_suffix_index: HashMap::new(),
            unresolved_links: HashMap::new(),
            quiet_links: HashMap::new(),
            linkers: HashMap::new(),
            attachments: None,
        }
    }

    /// Create a link graph for the vault at `root`.
    ///
    /// Notes are added by their full paths, and each is named by its path
    /// inside `root`. With the vault at `/home/me/notes`, `[[notes/Todo]]`
    /// finds `notes/Todo.md` inside the vault and nothing else; a graph made
    /// with [`Self::new`] has no root to stop at, and would also find
    /// `/home/me/notes/Todo.md`.
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
            ..Self::new()
        }
    }

    /// Total number of unresolved links across all source files.
    pub fn unresolved_link_count(&self) -> usize {
        self.unresolved_links.values().map(|v| v.len()).sum()
    }

    /// Add a file to the graph, or bring its aliases up to date.
    ///
    /// A new note, a new alias or a dropped one changes which note some
    /// links mean, so the links that ask for one of those names are
    /// resolved again: a broken link may now have its target, and a link
    /// that resolved to another note may now mean this one.
    pub fn add_file(&mut self, file: &VaultFile) -> Result<()> {
        let (note, created) = self.node_for(&file.path);

        // add_file runs again on every write, so the aliases are replaced
        // with what the frontmatter lists now.
        let aliases = file
            .frontmatter
            .as_ref()
            .map(|fm| {
                fm.aliases()
                    .iter()
                    .map(|a| turbovault_core::fold_link_name(a))
                    .collect()
            })
            .unwrap_or_default();
        let mut names = self.set_aliases(note, aliases);
        if created {
            names.extend(self.names_of(&file.path));
        }
        self.resolve_again(&names);

        Ok(())
    }

    /// `path` inside the vault: what a link has to say to name it.
    pub(crate) fn relative<'a>(&self, path: &'a Path) -> &'a Path {
        self.root
            .as_deref()
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(path)
    }

    /// The folded names of the folders and the file in `path`, inside the
    /// vault: `Projects/2024/Plan.md` as `[projects, 2024, plan]`.
    fn name_parts(&self, path: &Path) -> Vec<String> {
        let mut parts: Vec<String> = self
            .relative(path)
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .map(turbovault_core::fold_link_name)
            .collect();
        if let Some(last) = parts.last_mut()
            && let Some(stripped) = last.strip_suffix(".md")
        {
            *last = stripped.to_string();
        }
        parts
    }

    /// The folders `path` is in, as [`Self::name_parts`] gives them: where a
    /// link written in the note at `path` is read from first.
    fn folder_of(&self, path: &Path) -> Vec<String> {
        let mut parts = self.name_parts(path);
        parts.pop();
        parts
    }

    /// Every name a link can find the note at `path` under, apart from its
    /// aliases: its stem and each trailing part of its path.
    fn names_of(&self, path: &Path) -> Vec<String> {
        let mut names = suffix_keys(&self.name_parts(path));
        names.extend(stem_key(path));
        names
    }

    /// The node for `path` and whether it is new. A new node is indexed by
    /// stem, by path and by each trailing part of its path.
    fn node_for(&mut self, path: &PathBuf) -> (NodeIndex, bool) {
        if let Some(&idx) = self.path_index.get(path) {
            return (idx, false);
        }
        let idx = self.graph.add_node(path.clone());
        self.path_index.insert(path.clone(), idx);
        if let Some(stem) = stem_key(path) {
            insert_ranked(&self.graph, &mut self.file_index, stem, idx);
        }
        let suffixes = suffix_keys(&self.name_parts(path));
        if let Some(whole) = suffixes.last() {
            insert_ranked(&self.graph, &mut self.exact_path_index, whole.clone(), idx);
        }
        for suffix in suffixes {
            insert_ranked(&self.graph, &mut self.path_suffix_index, suffix, idx);
        }
        (idx, true)
    }

    /// Register `idx` under exactly `aliases`. Returns the aliases that
    /// changed: the ones it gained and the ones it no longer has.
    fn set_aliases(&mut self, idx: NodeIndex, mut aliases: Vec<String>) -> Vec<String> {
        aliases.sort();
        aliases.dedup();
        let before = self.node_aliases.remove(&idx).unwrap_or_default();
        let mut changed = Vec::new();
        for old in &before {
            if aliases.binary_search(old).is_err() {
                remove_index(&mut self.alias_index, old, idx);
                changed.push(old.clone());
            }
        }
        for alias in &aliases {
            if before.binary_search(alias).is_err() {
                insert_ranked(&self.graph, &mut self.alias_index, alias.clone(), idx);
                changed.push(alias.clone());
            }
        }
        if !aliases.is_empty() {
            self.node_aliases.insert(idx, aliases);
        }
        changed
    }

    /// Resolve again every link that asks for one of `names`, in whichever
    /// note holds it, and move the ones that now come to something else.
    ///
    /// This is what keeps the graph equal to a rebuild: a name that came or
    /// went can change only the links filed under it in `linkers`.
    fn resolve_again(&mut self, names: &[String]) {
        if names.is_empty() || self.linkers.is_empty() {
            return;
        }
        let mut sources: Vec<NodeIndex> = names
            .iter()
            .filter_map(|name| self.linkers.get(name))
            .flatten()
            .copied()
            .collect();
        if sources.is_empty() {
            return;
        }
        sources.sort_unstable();
        sources.dedup();
        let names: HashSet<&str> = names.iter().map(String::as_str).collect();
        for source in sources {
            self.resolve_links_again(source, Some(&names));
        }
    }

    /// Resolve again the links in the note `source` that ask for one of
    /// `names` (every link, given none), wherever they stand now.
    fn resolve_links_again(&mut self, source: NodeIndex, names: Option<&HashSet<&str>>) {
        let folder = self.folder_of(&self.graph[source]);
        // What a link asking for one of the names comes to now, when that
        // is not `current`.
        let changed = |graph: &Self, link: &Link, current: Standing| {
            let target = Target::read(&link.target)?;
            if names.is_some_and(|names| !names.contains(target.key.as_str())) {
                return None;
            }
            let standing = graph.standing(source, &folder, &target);
            (standing != current).then_some(standing)
        };

        let mut moved: Vec<(Standing, Link)> = Vec::new();

        let stale: Vec<_> = self
            .graph
            .edges(source)
            .filter_map(|edge| {
                let standing = changed(self, edge.weight(), Standing::Edge(edge.target()))?;
                Some((edge.id(), standing))
            })
            .collect();
        for (edge, standing) in stale {
            if let Some(link) = self.graph.remove_edge(edge) {
                moved.push((standing, link));
            }
        }

        if let Some(broken) = self.unresolved_links.remove(&self.graph[source]) {
            let mut kept = Vec::with_capacity(broken.len());
            for link in broken {
                match changed(self, &link, Standing::Broken) {
                    Some(standing) => moved.push((standing, link)),
                    None => kept.push(link),
                }
            }
            if !kept.is_empty() {
                self.unresolved_links
                    .insert(self.graph[source].clone(), kept);
            }
        }

        if let Some(quiet) = self.quiet_links.remove(&source) {
            let mut kept = Vec::with_capacity(quiet.len());
            for link in quiet {
                match changed(self, &link, Standing::Quiet) {
                    Some(standing) => moved.push((standing, link)),
                    None => kept.push(link),
                }
            }
            if !kept.is_empty() {
                self.quiet_links.insert(source, kept);
            }
        }

        for (standing, link) in moved {
            self.put(source, standing, link);
        }
    }

    /// What `target`, written in the note `source` in `folder`, comes to.
    fn standing(&self, source: NodeIndex, folder: &[String], target: &Target) -> Standing {
        match self.resolve_target(Some(folder), target) {
            Some(note) if note == source => Standing::Quiet,
            Some(note) => Standing::Edge(note),
            None if self.names_attachment(target) => Standing::Quiet,
            None => Standing::Broken,
        }
    }

    /// Whether `target`, which no note answers to, names a file that is
    /// not a note: one in the listing when the graph has been given it,
    /// otherwise anything with an attachment's extension.
    fn names_attachment(&self, target: &Target) -> bool {
        match &self.attachments {
            Some(listing) => listing.names.contains_key(&target.key),
            None => target.attachment_extension,
        }
    }

    /// Record `link`, written in the note `source`, where `standing` says
    /// it belongs: an edge, the quiet links or the broken links.
    fn put(&mut self, source: NodeIndex, standing: Standing, mut link: Link) {
        link.is_valid = standing != Standing::Broken;
        link.resolved_target = match standing {
            Standing::Edge(note) => Some(self.graph[note].clone()),
            Standing::Quiet | Standing::Broken => None,
        };
        match standing {
            Standing::Edge(note) => {
                self.graph.add_edge(source, note, link);
            }
            Standing::Quiet => self.quiet_links.entry(source).or_default().push(link),
            Standing::Broken => {
                // In the order the note holds them, whenever each one broke.
                let broken = self
                    .unresolved_links
                    .entry(self.graph[source].clone())
                    .or_default();
                let at =
                    broken.partition_point(|held| held.position.offset <= link.position.offset);
                broken.insert(at, link);
            }
        }
    }

    /// Forget every link recorded for the note `source`: its edges, its
    /// broken links and its quiet links.
    fn forget_links(&mut self, source: NodeIndex) {
        let edges: Vec<_> = self.graph.edges(source).map(|edge| edge.id()).collect();
        // The graph is stable, so the collected edge ids stay valid while
        // the edges are removed.
        let mut links: Vec<Link> = edges
            .into_iter()
            .filter_map(|edge| self.graph.remove_edge(edge))
            .collect();
        links.extend(
            self.unresolved_links
                .remove(&self.graph[source])
                .unwrap_or_default(),
        );
        links.extend(self.quiet_links.remove(&source).unwrap_or_default());
        for link in links {
            let Some(target) = Target::read(&link.target) else {
                continue;
            };
            if let Some(sources) = self.linkers.get_mut(&target.key) {
                sources.remove(&source);
                if sources.is_empty() {
                    self.linkers.remove(&target.key);
                }
            }
        }
    }

    /// Remove a file from the graph. The links to it are resolved again, so
    /// each one falls through to another note of the same name, or shows as
    /// broken right away rather than once its own note is next parsed.
    pub fn remove_file(&mut self, path: &PathBuf) -> Result<()> {
        let Some(idx) = self.path_index.remove(path) else {
            return Ok(());
        };
        self.forget_links(idx);

        // Only the keys this node was indexed under, not a sweep of every map.
        if let Some(stem) = stem_key(path) {
            remove_index(&mut self.file_index, &stem, idx);
        }
        let suffixes = suffix_keys(&self.name_parts(path));
        if let Some(whole) = suffixes.last() {
            remove_index(&mut self.exact_path_index, whole, idx);
        }
        for suffix in &suffixes {
            remove_index(&mut self.path_suffix_index, suffix, idx);
        }
        for alias in self.node_aliases.remove(&idx).unwrap_or_default() {
            remove_index(&mut self.alias_index, &alias, idx);
        }

        // A name that goes can only change the links that resolved to it:
        // any other link already preferred something else.
        let inbound: Vec<(NodeIndex, Link)> = self
            .graph
            .edges_directed(idx, Incoming)
            .map(|edge| (edge.source(), edge.weight().clone()))
            .collect();
        self.graph.remove_node(idx);
        for (source, link) in inbound {
            let Some(target) = Target::read(&link.target) else {
                continue;
            };
            let folder = self.folder_of(&self.graph[source]);
            let standing = self.standing(source, &folder, &target);
            self.put(source, standing, link);
        }

        Ok(())
    }

    /// Replace the links recorded for a note with the ones `file` holds.
    ///
    /// Every wikilink, embed and internal Markdown link is resolved, notes
    /// first: `[[Node.js]]` is a link to the note `Node.js.md` when there is
    /// one, whatever its last four characters look like. A link to another
    /// note becomes an edge. A link to the note itself, or to a file that is
    /// not a note, is valid but no edge. A link that names nothing is
    /// broken. External URLs and same-note anchors (`[[#Heading]]`) are not
    /// links between files and are left out.
    pub fn update_links(&mut self, file: &VaultFile) -> Result<()> {
        let (source, created) = self.node_for(&file.path);
        if created {
            let names = self.names_of(&file.path);
            self.resolve_again(&names);
        }
        self.forget_links(source);

        let folder = self.folder_of(&file.path);
        for link in &file.links {
            let internal = matches!(
                link.type_,
                LinkType::WikiLink
                    | LinkType::Embed
                    | LinkType::BlockRef
                    | LinkType::HeadingRef
                    | LinkType::MarkdownLink
            );
            // A link form added later is kept out of the graph until it is
            // known to point at a file.
            if !internal {
                continue;
            }
            let Some(target) = Target::read(&link.target) else {
                continue;
            };
            let standing = self.standing(source, &folder, &target);
            self.linkers.entry(target.key).or_default().insert(source);
            self.put(source, standing, link.clone());
        }

        Ok(())
    }

    /// Tell the graph which files the vault holds besides its notes:
    /// images, PDFs, audio, canvases, bases and anything else. `files` is
    /// the whole listing, as full paths, and replaces the last one.
    ///
    /// A link that no note answers to is then judged by whether a file is
    /// there: `![[chart.png]]` and `[[Board.canvas]]` are valid when the
    /// file exists (matched by path or by name, like a note) and broken when
    /// it does not. The graph reads no files itself, so until it has been
    /// given a listing it can only go by the extension: a target ending in
    /// an attachment's extension is assumed to be there.
    ///
    /// Links whose answer changes are resolved again.
    pub fn set_attachments(&mut self, files: impl IntoIterator<Item = PathBuf>) {
        let paths: HashSet<PathBuf> = files.into_iter().collect();
        let first = self.attachments.is_none();
        let before = self.attachments.take().unwrap_or_default();
        let came_or_went: Vec<&PathBuf> = paths.symmetric_difference(&before.paths).collect();

        let mut changed_names: Vec<String> = Vec::new();
        let mut names = before.names;
        for path in came_or_went {
            let suffixes = suffix_keys(&self.name_parts(path));
            for suffix in &suffixes {
                if paths.contains(path) {
                    *names.entry(suffix.clone()).or_insert(0) += 1;
                } else if let Some(count) = names.get_mut(suffix) {
                    *count -= 1;
                    if *count == 0 {
                        names.remove(suffix);
                    }
                }
            }
            changed_names.extend(suffixes);
        }
        self.attachments = Some(Attachments { paths, names });

        if first {
            // Until now attachments were assumed from their extensions, so
            // any link that is not an edge may stand differently.
            let mut sources: Vec<NodeIndex> = self.quiet_links.keys().copied().collect();
            sources.extend(
                self.unresolved_links
                    .keys()
                    .filter_map(|path| self.path_index.get(path)),
            );
            sources.sort_unstable();
            sources.dedup();
            for source in sources {
                self.resolve_links_again(source, None);
            }
        } else {
            self.resolve_again(&changed_names);
        }
    }

    /// The paths by which `files` differs from the listing the graph holds:
    /// those in one and not in the other. `None` when the graph has not
    /// been given a listing. A caller that scans the vault often asks this
    /// rather than replacing the listing each time, and can look again at
    /// just the paths that differ.
    pub fn attachments_differing(&self, files: &HashSet<PathBuf>) -> Option<Vec<PathBuf>> {
        let listing = self.attachments.as_ref()?;
        Some(listing.paths.symmetric_difference(files).cloned().collect())
    }

    /// Add one file that is not a note to the listing, or with `present`
    /// false take it out, and resolve again the links that ask for it. For
    /// a caller that knows one file changed and need not list the vault
    /// again. Does nothing until [`Self::set_attachments`] has given the
    /// graph a listing: one file is not the whole vault.
    pub fn attachment_changed(&mut self, path: &Path, present: bool) {
        let suffixes = suffix_keys(&self.name_parts(path));
        let Some(listing) = &mut self.attachments else {
            return;
        };
        if present {
            if !listing.paths.insert(path.to_path_buf()) {
                return;
            }
            for suffix in &suffixes {
                *listing.names.entry(suffix.clone()).or_insert(0) += 1;
            }
        } else {
            if !listing.paths.remove(path) {
                return;
            }
            for suffix in &suffixes {
                if let Some(count) = listing.names.get_mut(suffix) {
                    *count -= 1;
                    if *count == 0 {
                        listing.names.remove(suffix);
                    }
                }
            }
        }
        self.resolve_again(&suffixes);
    }

    /// The note a link target resolves to, by the same rules the graph uses
    /// to draw its edges (see the [module documentation](self)), for a link
    /// with no note to read it from: the note at that path from the vault
    /// root, then by name, alias and trailing path. A caller rewriting links
    /// asks this so it touches exactly the links the graph counts, rather than
    /// re-deriving the rules and disagreeing with them on case or aliases.
    pub fn resolve(&self, target: &str) -> Option<&PathBuf> {
        let target = Target::read(target)?;
        self.resolve_target(None, &target)
            .map(|idx| &self.graph[idx])
    }

    /// [`Self::resolve`] for a link written in the note at `source`, whose
    /// own folder the target is read from first: `README.md`,
    /// `docs/setup.md`, `./x.md` and `../x/notes.md` each name the note at
    /// that path from `source`'s folder when there is one. `source` need
    /// not be a note in the graph; a canvas's path does as well.
    pub fn resolve_from(&self, source: &Path, target: &str) -> Option<&PathBuf> {
        let target = Target::read(target)?;
        self.resolve_target(Some(&self.folder_of(source)), &target)
            .map(|idx| &self.graph[idx])
    }

    /// Resolve a link target to a node index, read from `folder` (the
    /// linking note's, as [`Self::folder_of`] gives it) when there is one.
    ///
    /// Handles both Obsidian wikilink targets (`Note`, `Folder/Note`,
    /// `Note#Heading`) and OKF cross-link targets (`/tables/orders.md`,
    /// `./customers.md`), which [`Target::read`] brings to one form.
    fn resolve_target(&self, folder: Option<&[String]>, target: &Target) -> Option<NodeIndex> {
        // From the linking note's own folder. A target written from the
        // vault root is not read from anywhere else, and from a note in the
        // root this is the next rule.
        if let Some(folder) = folder
            && !target.rooted
            && target.ups <= folder.len()
            && (target.ups > 0 || !folder.is_empty())
        {
            let above = &folder[..folder.len() - target.ups];
            let beside = if above.is_empty() {
                target.key.clone()
            } else {
                format!("{}/{}", above.join("/"), target.key)
            };
            if let Some(idx) = self.note_at(&beside) {
                return Some(idx);
            }
        }

        // The note at exactly this path from the vault root.
        if let Some(idx) = self.note_at(&target.key) {
            return Some(idx);
        }

        // Single component (`Note`, `orders.md`): a note of that name.
        if target.parts == 1
            && let Some(idx) = self
                .file_index
                .get(&target.key)
                .and_then(|indices| self.preferred(indices))
        {
            return Some(idx);
        }

        // Alias match against the full target: aliases are arbitrary strings
        // and may contain `/` (an alias literally `Projects/Roadmap`), so
        // match the joined form, not just single-component targets.
        if let Some(idx) = self
            .alias_index
            .get(&target.key)
            .and_then(|indices| self.preferred(indices))
        {
            return Some(idx);
        }

        // Folder-qualified or bundle-relative links: path-suffix match.
        self.path_suffix_index
            .get(&target.key)
            .and_then(|candidates| self.preferred(candidates))
    }

    /// The note whose path inside the vault is exactly `key`.
    fn note_at(&self, key: &str) -> Option<NodeIndex> {
        self.exact_path_index
            .get(key)
            .and_then(|candidates| self.preferred(candidates))
    }

    /// Which of several notes a link that names them all means: the one in
    /// the fewest folders (the vault root's `Note.md` over `deep/Note.md`, as
    /// Obsidian's shortest-path link format assumes), then the first by path.
    /// It depends only on the paths, never on the order notes were indexed.
    ///
    /// Every index keeps a name's notes in that order ([`insert_ranked`]), so
    /// this is the first. Looking through them all instead made each of a
    /// million links to a name ten thousand notes share cost ten thousand.
    fn preferred(&self, candidates: &[NodeIndex]) -> Option<NodeIndex> {
        candidates.first().copied()
    }

    /// Every note, in the order of [`Self::all_files`], and each link from
    /// one note to another as their two positions in that list.
    pub(crate) fn link_pairs(&self) -> (Vec<&PathBuf>, Vec<(u32, u32)>) {
        let mut position = vec![u32::MAX; self.graph.node_bound()];
        let mut paths = Vec::with_capacity(self.graph.node_count());
        for idx in self.graph.node_indices() {
            position[idx.index()] = paths.len() as u32;
            paths.push(&self.graph[idx]);
        }
        let pairs = self
            .graph
            .edge_references()
            .map(|edge| {
                (
                    position[edge.source().index()],
                    position[edge.target().index()],
                )
            })
            .collect();
        (paths, pairs)
    }

    /// Get all backlinks to a file (files that link to this file)
    pub fn backlinks(&self, path: &PathBuf) -> Result<Vec<(PathBuf, Vec<Link>)>> {
        if let Some(&target_idx) = self.path_index.get(path) {
            let backlinks: Vec<_> = self
                .graph
                .edges_directed(target_idx, Incoming)
                .map(|edge| {
                    let source_idx = edge.source();
                    let source_path = self.graph[source_idx].clone();
                    (source_path, edge.weight().clone())
                })
                .fold(HashMap::new(), |mut acc, (path, link)| {
                    acc.entry(path).or_insert_with(Vec::new).push(link);
                    acc
                })
                .into_iter()
                .collect();

            Ok(backlinks)
        } else {
            Ok(vec![])
        }
    }

    /// How many notes link to `path`: the number of entries
    /// [`Self::backlinks`] would return, without cloning their links.
    pub fn backlink_source_count(&self, path: &PathBuf) -> usize {
        self.neighbours(path, Incoming).len()
    }

    /// The notes linking to `path`, each once: the paths [`Self::backlinks`]
    /// would return, without cloning their links.
    pub fn backlink_sources(&self, path: &PathBuf) -> Vec<&PathBuf> {
        self.neighbours(path, Incoming)
            .into_iter()
            .map(|idx| &self.graph[idx])
            .collect()
    }

    /// The notes `path` links to, each once: the paths [`Self::forward_links`]
    /// would return, without cloning their links.
    pub fn forward_link_targets(&self, path: &PathBuf) -> Vec<&PathBuf> {
        self.neighbours(path, Outgoing)
            .into_iter()
            .map(|idx| &self.graph[idx])
            .collect()
    }

    /// The distinct notes at the other end of `path`'s links in `direction`.
    fn neighbours(&self, path: &PathBuf, direction: petgraph::Direction) -> Vec<NodeIndex> {
        let Some(&idx) = self.path_index.get(path) else {
            return Vec::new();
        };
        let mut nodes: Vec<NodeIndex> = self.graph.neighbors_directed(idx, direction).collect();
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    }

    /// Get all forward links from a file (files this file links to)
    pub fn forward_links(&self, path: &PathBuf) -> Result<Vec<(PathBuf, Vec<Link>)>> {
        if let Some(&source_idx) = self.path_index.get(path) {
            let forward_links: Vec<_> = self
                .graph
                .edges(source_idx)
                .map(|edge| {
                    let target_idx = edge.target();
                    let target_path = self.graph[target_idx].clone();
                    (target_path, edge.weight().clone())
                })
                .fold(HashMap::new(), |mut acc, (path, link)| {
                    acc.entry(path).or_insert_with(Vec::new).push(link);
                    acc
                })
                .into_iter()
                .collect();

            Ok(forward_links)
        } else {
            Ok(vec![])
        }
    }

    /// Find all orphaned notes (no incoming or outgoing links)
    pub fn orphaned_notes(&self) -> Vec<PathBuf> {
        self.graph
            .node_indices()
            .filter(|&idx| {
                let in_degree = self.graph.edges_directed(idx, Incoming).count();
                let out_degree = self.graph.edges(idx).count();
                in_degree == 0 && out_degree == 0
            })
            .map(|idx| self.graph[idx].clone())
            .collect()
    }

    /// Find related notes within N hops (breadth-first search)
    pub fn related_notes(&self, path: &PathBuf, max_hops: usize) -> Result<Vec<PathBuf>> {
        if let Some(&start_idx) = self.path_index.get(path) {
            let mut visited = HashSet::new();
            let mut queue = VecDeque::new();
            queue.push_back((start_idx, 0));
            let mut related = Vec::new();

            visited.insert(start_idx);

            while let Some((idx, hops)) = queue.pop_front() {
                if hops > 0 {
                    related.push(self.graph[idx].clone());
                }

                if hops < max_hops {
                    // Add all neighbors
                    for neighbor_idx in self.graph.neighbors(idx) {
                        if visited.insert(neighbor_idx) {
                            queue.push_back((neighbor_idx, hops + 1));
                        }
                    }

                    // Also traverse incoming edges
                    for neighbor_idx in self.graph.edges_directed(idx, Incoming).map(|e| e.source())
                    {
                        if visited.insert(neighbor_idx) {
                            queue.push_back((neighbor_idx, hops + 1));
                        }
                    }
                }
            }

            Ok(related)
        } else {
            Ok(vec![])
        }
    }

    /// Find strongly connected components (cycles in the graph)
    pub fn cycles(&self) -> Vec<Vec<PathBuf>> {
        let sccs = petgraph::algo::kosaraju_scc(&self.graph);
        sccs.into_iter()
            .filter(|scc| scc.len() > 1) // Only return actual cycles (size > 1)
            .map(|scc| scc.iter().map(|&idx| self.graph[idx].clone()).collect())
            .collect()
    }

    /// Get statistics about the graph
    pub fn stats(&self) -> GraphStats {
        let node_count = self.graph.node_count();
        let edge_count = self.graph.edge_count();

        let orphaned_count = self.orphaned_notes().len();

        let avg_links_per_file = if node_count > 0 {
            edge_count as f64 / node_count as f64
        } else {
            0.0
        };

        GraphStats {
            total_files: node_count,
            total_links: edge_count,
            orphaned_files: orphaned_count,
            average_links_per_file: avg_links_per_file,
        }
    }

    /// Get all file paths in the graph
    pub fn all_files(&self) -> Vec<PathBuf> {
        self.graph
            .node_indices()
            .map(|idx| self.graph[idx].clone())
            .collect()
    }

    /// Every note with the number of links into it and out of it, in the
    /// same order as [`Self::all_files`]. Counting edges this way clones no
    /// links, unlike [`Self::incoming_links`] and [`Self::outgoing_links`].
    pub fn degrees(&self) -> impl Iterator<Item = (&PathBuf, usize, usize)> + '_ {
        self.graph.node_indices().map(move |idx| {
            (
                &self.graph[idx],
                self.graph.edges_directed(idx, Incoming).count(),
                self.graph.edges(idx).count(),
            )
        })
    }

    /// Get node count
    pub fn node_count(&self) -> usize {
        self.graph.node_count()
    }

    /// Get edge count
    pub fn edge_count(&self) -> usize {
        self.graph.edge_count()
    }

    /// Get incoming links to a file (just the Link objects)
    pub fn incoming_links(&self, path: &PathBuf) -> Result<Vec<Link>> {
        if let Some(&target_idx) = self.path_index.get(path) {
            let links: Vec<Link> = self
                .graph
                .edges_directed(target_idx, Incoming)
                .map(|edge| edge.weight().clone())
                .collect();
            Ok(links)
        } else {
            Ok(vec![])
        }
    }

    /// Get outgoing links from a file (just the Link objects)
    pub fn outgoing_links(&self, path: &PathBuf) -> Result<Vec<Link>> {
        if let Some(&source_idx) = self.path_index.get(path) {
            let links: Vec<Link> = self
                .graph
                .edges(source_idx)
                .map(|edge| edge.weight().clone())
                .collect();
            Ok(links)
        } else {
            Ok(vec![])
        }
    }

    /// Get all links in the graph, grouped by source file
    pub fn all_links(&self) -> HashMap<PathBuf, Vec<Link>> {
        let mut result = HashMap::new();

        for node_idx in self.graph.node_indices() {
            let source_path = self.graph[node_idx].clone();
            let links: Vec<Link> = self
                .graph
                .edges(node_idx)
                .map(|edge| edge.weight().clone())
                .collect();

            if !links.is_empty() {
                result.insert(source_path, links);
            }
        }

        result
    }

    /// Get all unresolved links, grouped by source file.
    /// Each link has `is_valid == false` and represents a wikilink or embed
    /// whose target could not be resolved to an existing vault file.
    pub fn all_unresolved_links(&self) -> &HashMap<PathBuf, Vec<Link>> {
        &self.unresolved_links
    }

    /// How many notes each connected component holds, links read in both
    /// directions: [`Self::connected_components`] without a path cloned, for
    /// a caller that only counts.
    pub(crate) fn component_sizes(&self) -> Vec<usize> {
        let mut uf = UnionFind::new(self.graph.node_bound());
        for edge in self.graph.edge_references() {
            uf.union(edge.source().index(), edge.target().index());
        }
        let mut sizes: HashMap<usize, usize> = HashMap::new();
        for idx in self.graph.node_indices() {
            *sizes.entry(uf.find(idx.index())).or_insert(0) += 1;
        }
        sizes.into_values().collect()
    }

    /// Find weakly connected components in the graph (treating edges as undirected).
    /// Uses UnionFind for O(V + E * alpha(V)) performance.
    pub fn connected_components(&self) -> Result<Vec<Vec<PathBuf>>> {
        let node_bound = self.graph.node_bound();
        if node_bound == 0 {
            return Ok(Vec::new());
        }

        let mut uf = UnionFind::new(node_bound);
        for edge in self.graph.edge_references() {
            uf.union(edge.source().index(), edge.target().index());
        }

        // Group node indices by their representative
        let mut groups: HashMap<usize, Vec<NodeIndex>> = HashMap::new();
        for idx in self.graph.node_indices() {
            let rep = uf.find(idx.index());
            groups.entry(rep).or_default().push(idx);
        }

        let result: Vec<Vec<PathBuf>> = groups
            .into_values()
            .map(|component| {
                component
                    .iter()
                    .map(|&idx| self.graph[idx].clone())
                    .collect()
            })
            .collect();

        Ok(result)
    }
}

impl Default for LinkGraph {
    fn default() -> Self {
        Self::new()
    }
}

/// A link target read as a path: `../Folder/Note.md#Part` is one step up,
/// then `folder/note`.
struct Target {
    /// Written from the vault root (`/Folder/Note`), so not read from the
    /// linking note's folder.
    rooted: bool,
    /// How many folders up from the linking note it starts (`../`).
    ups: usize,
    /// How many names it has after those steps: `folder/note` has two.
    parts: usize,
    /// Those names, folded and joined by `/`: the name the link asks for.
    /// It is the stem a one-name target matches, the alias it matches, the
    /// trailing path it matches and, from the vault root, the exact path.
    key: String,
    /// Whether it is written with an extension that says it is not a note,
    /// such as `chart.png`.
    attachment_extension: bool,
}

impl Target {
    /// `None` for a target that names no file: an external URL, a heading
    /// of the same note (`#Part`), or nothing at all.
    fn read(target: &str) -> Option<Self> {
        if turbovault_core::is_external_target(target) {
            return None;
        }
        // A `#` in a name arrives escaped as `%23`, so the first `#` starts
        // the fragment and the name's own is read back once it is split off.
        let path =
            turbovault_core::okf::unescape_link_path(target.split('#').next().unwrap_or("").trim());
        let path = path.as_ref();
        let mut ups = 0;
        let mut names: Vec<&str> = Vec::new();
        for segment in path.split(['/', '\\']) {
            match segment {
                "" | "." => {}
                ".." => {
                    if names.pop().is_none() {
                        ups += 1;
                    }
                }
                name => names.push(name),
            }
        }
        let last = names.last()?;
        let rooted = path.starts_with(['/', '\\']);
        let mut key_parts: Vec<String> = names
            .iter()
            .map(|name| turbovault_core::fold_link_name(name))
            .collect();
        if let Some(last_key) = key_parts.last_mut()
            && let Some(stripped) = last_key.strip_suffix(".md")
        {
            *last_key = stripped.to_string();
        }
        Some(Self {
            rooted,
            ups: if rooted { 0 } else { ups },
            parts: names.len(),
            attachment_extension: has_attachment_extension(last),
            key: key_parts.join("/"),
        })
    }
}

/// A file's stem as `LinkGraph::file_index` keys it (stripping `.md` only,
/// matching `name_parts` on non-`.md` attachments).
fn stem_key(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let folded = turbovault_core::fold_link_name(name);
    Some(folded.strip_suffix(".md").unwrap_or(&folded).to_string())
}

/// The most trailing parts of a path a link can name a note by, besides
/// the whole path: `[[a/b/note]]` is three.
///
/// Each trailing part is a key of its own, so indexing every one cost a note
/// `d` folders deep `d` keys of up to `d` names each: memory that grew with
/// the square of the depth, whatever the note held. Nobody qualifies a link
/// with more than a few folders, and the whole path is always a key.
pub const MAX_LINK_PATH_PARTS: usize = 16;

/// Every trailing part of a path, shortest first, up to
/// [`MAX_LINK_PATH_PARTS`] of them, then the whole path: `[a, b, note]` as
/// `note`, `b/note` and `a/b/note`. The last is always the whole path.
fn suffix_keys(parts: &[String]) -> Vec<String> {
    let mut keys: Vec<String> = (parts.len().saturating_sub(MAX_LINK_PATH_PARTS)..parts.len())
        .rev()
        .map(|from| parts[from..].join("/"))
        .collect();
    if parts.len() > MAX_LINK_PATH_PARTS {
        keys.push(parts.join("/"));
    }
    keys
}

/// Add `idx` to the notes under `key`, in the order
/// [`LinkGraph::preferred`] ranks them: fewest folders first, then by path.
fn insert_ranked(
    graph: &StableDiGraph<PathBuf, Link>,
    map: &mut HashMap<String, Vec<NodeIndex>>,
    key: String,
    idx: NodeIndex,
) {
    let rank = |node: NodeIndex| {
        let path = &graph[node];
        (path.components().count(), path)
    };
    let indices = map.entry(key).or_default();
    let new = rank(idx);
    let at = indices.partition_point(|&other| rank(other) < new);
    indices.insert(at, idx);
}

/// Remove `idx` from the entry for `key`, and the entry once it is empty.
fn remove_index(map: &mut HashMap<String, Vec<NodeIndex>>, key: &str, idx: NodeIndex) {
    if let Some(indices) = map.get_mut(key) {
        indices.retain(|&i| i != idx);
        if indices.is_empty() {
            map.remove(key);
        }
    }
}

/// Whether a file name as written in a link ends in an extension that says
/// it is not a note. `Release v1.2` and `Note` have none; `image.png`,
/// `report.pdf` and `Board.canvas` do. Only a graph that has not been told
/// which files the vault holds goes by this, and only for a target no note
/// answers to.
fn has_attachment_extension(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => is_attachment_ext(ext),
        _ => false,
    }
}

/// True if `ext` (any case) is a known non-note file extension: every
/// format Obsidian opens besides Markdown (its "Accepted file formats"),
/// and the documents, data, web assets, archives and office files people
/// keep beside their notes. `md`, `markdown`, and `txt` are intentionally
/// absent.
fn is_attachment_ext(ext: &str) -> bool {
    const ATTACHMENT_EXTS: &[&str] = &[
        // Obsidian's own formats
        "base", "canvas", //
        // images
        "png", "jpg", "jpeg", "gif", "svg", "webp", "bmp", "ico", "avif", "tiff", //
        // documents / data
        "pdf", "csv", "tsv", "json", "yaml", "yml", "xml", "parquet", "sqlite", "db", //
        // web assets
        "html", "htm", "css", "js", "mjs", "wasm", //
        // audio and video
        "mp4", "mov", "webm", "mkv", "ogv", "3gp", "mp3", "wav", "ogg", "m4a", "flac", //
        // archives
        "zip", "tar", "gz", "tgz", "7z", "rar", //
        // office
        "xlsx", "docx", "pptx", "key", "numbers", "pages",
    ];
    let lower = ext.to_ascii_lowercase();
    ATTACHMENT_EXTS.contains(&lower.as_str())
}

/// Statistics about the graph
#[derive(Debug, Clone)]
pub struct GraphStats {
    /// Notes in the graph.
    pub total_files: usize,
    /// Links between notes.
    pub total_links: usize,
    /// Notes with no links in or out.
    pub orphaned_files: usize,
    /// `total_links / total_files`, or 0 for an empty graph.
    pub average_links_per_file: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_file(path: &str, links: Vec<&str>) -> VaultFile {
        let parsed_links: Vec<Link> = links
            .into_iter()
            .enumerate()
            .map(|(i, target)| Link {
                type_: LinkType::WikiLink,
                source_file: PathBuf::from(path),
                target: target.to_string(),
                display_text: None,
                position: SourcePosition::new(0, 0, i * 10, 10),
                resolved_target: None,
                is_valid: true,
            })
            .collect();

        let mut vault_file = VaultFile::new(
            PathBuf::from(path),
            String::new(),
            FileMetadata {
                path: PathBuf::from(path),
                size: 0,
                created_at: 0.0,
                modified_at: 0.0,
                checksum: String::new(),
                is_attachment: false,
            },
        );
        vault_file.links = parsed_links;
        vault_file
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
    }

    /// The graph's edges out of `path`, as sorted target paths.
    fn edge_targets(graph: &LinkGraph, path: &str) -> Vec<String> {
        let mut targets: Vec<String> = graph
            .forward_links(&PathBuf::from(path))
            .unwrap()
            .into_iter()
            .flat_map(|(target, links)| {
                std::iter::repeat_n(target.display().to_string(), links.len())
            })
            .collect();
        targets.sort();
        targets
    }

    /// Re-parsing notes in any order leaves each note with exactly the edges
    /// its current links declare: none left over from an earlier parse.
    #[test]
    fn test_update_links_matches_declared_links_under_random_reparses() {
        const NOTES: usize = 40;
        let name = |i: usize| format!("n{i}.md");
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        let mut graph = LinkGraph::new();
        let mut declared: Vec<Vec<usize>> = vec![Vec::new(); NOTES];
        for i in 0..NOTES {
            graph.add_file(&create_test_file(&name(i), vec![])).unwrap();
        }

        for round in 0..4000 {
            let source = rng.below(NOTES);
            let count = rng.below(6);
            let targets: Vec<usize> = (0..count)
                .map(|_| rng.below(NOTES))
                .filter(|&t| t != source)
                .collect();
            let target_names: Vec<String> = targets.iter().map(|&t| format!("n{t}")).collect();
            let file = create_test_file(
                &name(source),
                target_names.iter().map(String::as_str).collect(),
            );
            graph.update_links(&file).unwrap();
            declared[source] = targets;

            let check = rng.below(NOTES);
            let mut expected: Vec<String> = declared[check].iter().map(|&t| name(t)).collect();
            expected.sort();
            assert_eq!(
                edge_targets(&graph, &name(check)),
                expected,
                "round {round}: n{check} has edges it no longer declares"
            );
        }
        let total: usize = declared.iter().map(Vec::len).sum();
        assert_eq!(graph.edge_count(), total);
    }

    /// Notes come and go, folders, aliases and all, while others link to
    /// them by name, folder path and alias. Resolving again only the links
    /// filed under a name that came or went must leave no broken link that
    /// would resolve, and the index of who links what must match the links
    /// held exactly: every edge, broken link and quiet link, and no others.
    #[test]
    fn broken_links_resolve_once_their_target_appears() {
        let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
        let path = |i: usize| format!("d{}/n{}.md", i % 3, i % 12);
        let target = |rng: &mut XorShift| match rng.below(5) {
            0 => format!("n{}", rng.below(14)),
            1 => format!("d{}/n{}", rng.below(4), rng.below(14)),
            2 => format!("alias {}", rng.below(6)),
            3 => format!("pic{}.png", rng.below(3)),
            _ => format!("N{}.md#Part", rng.below(14)),
        };
        let mut graph = LinkGraph::new();
        for round in 0..3000 {
            let note = path(rng.below(36));
            if rng.below(5) == 0 {
                graph.remove_file(&PathBuf::from(&note)).unwrap();
            } else {
                let targets: Vec<String> = (0..rng.below(5)).map(|_| target(&mut rng)).collect();
                let file = create_test_file(&note, targets.iter().map(String::as_str).collect());
                let alias = format!("alias {}", rng.below(6));
                let file = if rng.below(3) == 0 {
                    with_aliases(file, &[alias.as_str()])
                } else {
                    file
                };
                graph.add_file(&file).unwrap();
                graph.update_links(&file).unwrap();
            }

            for (source, links) in &graph.unresolved_links {
                assert!(
                    graph.path_index.contains_key(source),
                    "round {round}: {} is gone but has broken links",
                    source.display()
                );
                for link in links {
                    assert!(
                        graph.resolve_from(source, &link.target).is_none(),
                        "round {round}: {} -> {} is recorded broken but resolves",
                        source.display(),
                        link.target
                    );
                }
            }
            let mut indexed: Vec<(String, NodeIndex)> = graph
                .linkers
                .iter()
                .flat_map(|(key, sources)| sources.iter().map(|s| (key.clone(), *s)))
                .collect();
            indexed.sort();
            let mut expected: Vec<(String, NodeIndex)> = Vec::new();
            for source in graph.graph.node_indices() {
                let edges = graph.graph.edges(source).map(|edge| edge.weight());
                let broken = graph.unresolved_links.get(&graph.graph[source]);
                let quiet = graph.quiet_links.get(&source);
                for link in edges
                    .chain(broken.into_iter().flatten())
                    .chain(quiet.into_iter().flatten())
                {
                    let target = Target::read(&link.target).expect("a held link names a file");
                    expected.push((target.key, source));
                }
            }
            expected.sort();
            expected.dedup();
            assert_eq!(
                indexed, expected,
                "round {round}: the index of who links what drifted"
            );
        }
    }

    fn with_aliases(mut file: VaultFile, aliases: &[&str]) -> VaultFile {
        let mut data = std::collections::HashMap::new();
        data.insert(
            "aliases".to_string(),
            serde_json::Value::Array(
                aliases
                    .iter()
                    .map(|a| serde_json::Value::String((*a).into()))
                    .collect(),
            ),
        );
        file.frontmatter = Some(turbovault_core::Frontmatter {
            data,
            position: SourcePosition::start(),
        });
        file
    }

    fn unresolved_targets(graph: &LinkGraph, path: &str) -> Vec<String> {
        graph
            .all_unresolved_links()
            .get(&PathBuf::from(path))
            .map(|links| links.iter().map(|l| l.target.clone()).collect())
            .unwrap_or_default()
    }

    /// Deleting a note breaks the links to it at once, as Obsidian shows
    /// them, and adding it back mends them.
    #[test]
    fn test_removing_a_target_breaks_its_inbound_links() {
        let mut graph = LinkGraph::new();
        let a = create_test_file("a.md", vec!["b"]);
        graph.add_file(&a).unwrap();
        graph.add_file(&create_test_file("b.md", vec![])).unwrap();
        graph.update_links(&a).unwrap();
        assert_eq!(graph.edge_count(), 1);

        graph.remove_file(&PathBuf::from("b.md")).unwrap();
        assert_eq!(graph.edge_count(), 0);
        assert_eq!(unresolved_targets(&graph, "a.md"), ["b"]);
        assert!(!graph.all_unresolved_links()[&PathBuf::from("a.md")][0].is_valid);

        graph.add_file(&create_test_file("b.md", vec![])).unwrap();
        assert_eq!(graph.edge_count(), 1);
        assert!(graph.all_unresolved_links().is_empty());
    }

    /// When one of two same-named notes goes, links to it fall through to
    /// the other, the way they would resolve if parsed afresh.
    #[test]
    fn test_removing_one_of_two_same_named_notes_repoints_links() {
        let mut graph = LinkGraph::new();
        let linker = create_test_file("linker.md", vec!["note"]);
        graph
            .add_file(&create_test_file("note.md", vec![]))
            .unwrap();
        graph
            .add_file(&create_test_file("deep/note.md", vec![]))
            .unwrap();
        graph.add_file(&linker).unwrap();
        graph.update_links(&linker).unwrap();
        assert_eq!(edge_targets(&graph, "linker.md"), ["note.md"]);

        graph.remove_file(&PathBuf::from("note.md")).unwrap();
        assert_eq!(edge_targets(&graph, "linker.md"), ["deep/note.md"]);
        assert!(graph.all_unresolved_links().is_empty());
    }

    /// Which of several same-named notes a bare link means does not depend
    /// on the order they were indexed in: the one with the fewest folders,
    /// then the first by path.
    #[test]
    fn test_same_named_notes_resolve_independently_of_scan_order() {
        let paths = ["z/note.md", "b/Note.md", "a/note.md", "x/y/note.md"];
        for order in [[0, 1, 2, 3], [3, 2, 1, 0], [1, 3, 0, 2]] {
            let mut graph = LinkGraph::new();
            for i in order {
                graph.add_file(&create_test_file(paths[i], vec![])).unwrap();
            }
            assert_eq!(
                graph.resolve("note"),
                Some(&PathBuf::from("a/note.md")),
                "order {order:?}"
            );
        }
    }

    /// An alias dropped from a note's frontmatter stops resolving to it.
    #[test]
    fn test_dropped_alias_stops_resolving() {
        let mut graph = LinkGraph::new();
        graph
            .add_file(&with_aliases(
                create_test_file("roadmap.md", vec![]),
                &["Plan"],
            ))
            .unwrap();
        assert_eq!(graph.resolve("plan"), Some(&PathBuf::from("roadmap.md")));

        graph
            .add_file(&with_aliases(
                create_test_file("roadmap.md", vec![]),
                &["Q3"],
            ))
            .unwrap();
        assert_eq!(graph.resolve("plan"), None);
        assert_eq!(graph.resolve("q3"), Some(&PathBuf::from("roadmap.md")));
    }

    #[test]
    fn test_add_file() {
        let mut graph = LinkGraph::new();
        let file = create_test_file("note.md", vec![]);

        assert!(graph.add_file(&file).is_ok());
        assert_eq!(graph.node_count(), 1);
    }

    #[test]
    fn test_add_multiple_files() {
        let mut graph = LinkGraph::new();
        let file1 = create_test_file("note1.md", vec![]);
        let file2 = create_test_file("note2.md", vec![]);

        graph.add_file(&file1).unwrap();
        graph.add_file(&file2).unwrap();

        assert_eq!(graph.node_count(), 2);
    }

    #[test]
    fn test_update_links() {
        let mut graph = LinkGraph::new();
        let file1 = create_test_file("note1.md", vec![]);
        let file2 = create_test_file("note2.md", vec!["note1"]);

        graph.add_file(&file1).unwrap();
        graph.add_file(&file2).unwrap();
        graph.update_links(&file2).unwrap();

        assert_eq!(graph.edge_count(), 1);
    }

    #[test]
    fn test_orphaned_notes() {
        let mut graph = LinkGraph::new();
        let orphan = create_test_file("orphan.md", vec![]);
        let linked1 = create_test_file("note1.md", vec![]);
        let linked2 = create_test_file("note2.md", vec!["note1"]);

        graph.add_file(&orphan).unwrap();
        graph.add_file(&linked1).unwrap();
        graph.add_file(&linked2).unwrap();
        graph.update_links(&linked2).unwrap();

        let orphans = graph.orphaned_notes();
        assert_eq!(orphans.len(), 1);
        assert_eq!(orphans[0], PathBuf::from("orphan.md"));
    }

    #[test]
    fn test_graph_stats() {
        let mut graph = LinkGraph::new();
        let file1 = create_test_file("note1.md", vec![]);
        let file2 = create_test_file("note2.md", vec!["note1"]);

        graph.add_file(&file1).unwrap();
        graph.add_file(&file2).unwrap();
        graph.update_links(&file2).unwrap();

        let stats = graph.stats();
        assert_eq!(stats.total_files, 2);
        assert_eq!(stats.total_links, 1);
        assert_eq!(stats.orphaned_files, 0); // Both notes have links: note1 has incoming, note2 has outgoing
    }

    #[test]
    fn test_unresolved_links_tracked() {
        let mut graph = LinkGraph::new();
        let file1 = create_test_file("note1.md", vec![]);
        // note2 links to note1 (exists) and nonexistent (doesn't exist)
        let file2 = create_test_file("note2.md", vec!["note1", "nonexistent"]);

        graph.add_file(&file1).unwrap();
        graph.add_file(&file2).unwrap();
        graph.update_links(&file2).unwrap();

        // Resolved link should be in the graph
        assert_eq!(graph.edge_count(), 1);

        // Unresolved link should be tracked
        let unresolved = graph.all_unresolved_links();
        let note2_path = PathBuf::from("note2.md");
        assert!(unresolved.contains_key(&note2_path));
        assert_eq!(unresolved[&note2_path].len(), 1);
        assert_eq!(unresolved[&note2_path][0].target, "nonexistent");
        assert!(!unresolved[&note2_path][0].is_valid);
    }

    #[test]
    fn test_case_insensitive_resolution() {
        let mut graph = LinkGraph::new();
        let file1 = create_test_file("My Note.md", vec![]);
        // Link uses different case
        let file2 = create_test_file("linker.md", vec!["my note"]);

        graph.add_file(&file1).unwrap();
        graph.add_file(&file2).unwrap();
        graph.update_links(&file2).unwrap();

        // Should resolve despite case mismatch
        assert_eq!(graph.edge_count(), 1);
        assert!(graph.all_unresolved_links().is_empty());
    }

    #[test]
    fn test_unresolved_links_cleared_on_update() {
        let mut graph = LinkGraph::new();
        let file1 = create_test_file("note1.md", vec![]);
        let file2_broken = create_test_file("note2.md", vec!["nonexistent"]);

        graph.add_file(&file1).unwrap();
        graph.add_file(&file2_broken).unwrap();
        graph.update_links(&file2_broken).unwrap();

        assert_eq!(graph.all_unresolved_links().len(), 1);

        // Now update note2 to link to note1 instead
        let file2_fixed = create_test_file("note2.md", vec!["note1"]);
        graph.update_links(&file2_fixed).unwrap();

        // Unresolved links should be cleared
        assert!(graph.all_unresolved_links().is_empty());
        assert_eq!(graph.edge_count(), 1);
    }

    #[test]
    fn test_unresolved_link_resolves_when_target_is_added_later() {
        let mut graph = LinkGraph::new();
        let source = create_test_file("source.md", vec!["late-target"]);

        graph.add_file(&source).unwrap();
        graph.update_links(&source).unwrap();
        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.unresolved_link_count(), 1);

        let target = create_test_file("late-target.md", vec![]);
        graph.add_file(&target).unwrap();

        assert_eq!(graph.edge_count(), 1);
        assert_eq!(graph.unresolved_link_count(), 0);
        assert_eq!(
            graph.outgoing_links(&PathBuf::from("source.md")).unwrap()[0].target,
            "late-target"
        );
        assert_eq!(
            graph.backlinks(&PathBuf::from("late-target.md")).unwrap()[0].0,
            PathBuf::from("source.md")
        );
    }

    #[test]
    fn test_case_insensitive_collision_both_indexed() {
        // On case-sensitive filesystems, Note.md and NOTE.md can coexist.
        // Both should be in the graph and one should win for resolution
        // (see `preferred`), but neither should be silently dropped.
        let mut graph = LinkGraph::new();
        let file1 = create_test_file("Note.md", vec![]);
        let file2 = create_test_file("NOTE.md", vec![]);
        let linker = create_test_file("linker.md", vec!["note"]);

        graph.add_file(&file1).unwrap();
        graph.add_file(&file2).unwrap();
        graph.add_file(&linker).unwrap();
        graph.update_links(&linker).unwrap();

        // Both files should exist as nodes
        assert_eq!(graph.node_count(), 3);

        // Link should resolve to the first by path, whichever was added first
        assert_eq!(
            graph.resolve("note"),
            Some(&PathBuf::from("NOTE.md")),
            "uppercase sorts first"
        );
        assert_eq!(graph.edge_count(), 1);
        assert!(graph.all_unresolved_links().is_empty());
    }

    #[test]
    fn test_remove_file_with_case_collision() {
        let mut graph = LinkGraph::new();
        let file1 = create_test_file("Note.md", vec![]);
        let file2 = create_test_file("NOTE.md", vec![]);

        graph.add_file(&file1).unwrap();
        graph.add_file(&file2).unwrap();
        assert_eq!(graph.node_count(), 2);

        // Remove first file — second should still be findable
        graph.remove_file(&PathBuf::from("Note.md")).unwrap();

        let linker = create_test_file("linker.md", vec!["note"]);
        graph.add_file(&linker).unwrap();
        graph.update_links(&linker).unwrap();

        // Should resolve to NOTE.md, not to linker itself (self-loop)
        assert_eq!(graph.edge_count(), 1);
        assert!(graph.all_unresolved_links().is_empty());

        // Verify the edge target is actually NOTE.md
        let forward = graph.forward_links(&PathBuf::from("linker.md")).unwrap();
        assert_eq!(forward.len(), 1);
        assert_eq!(forward[0].0, PathBuf::from("NOTE.md"));
    }

    #[test]
    fn test_remove_node_swap_fixup_three_nodes() {
        // Regression test for index invalidation on removal. A plain petgraph
        // Graph moves its last node into a removed node's slot; the stable
        // graph does not, and the index maps must stay right either way.
        let mut graph = LinkGraph::new();
        let a = create_test_file("a.md", vec![]);
        let b = create_test_file("b.md", vec![]);
        let c = create_test_file("c.md", vec!["b"]);

        graph.add_file(&a).unwrap(); // NodeIndex(0)
        graph.add_file(&b).unwrap(); // NodeIndex(1)
        graph.add_file(&c).unwrap(); // NodeIndex(2)
        graph.update_links(&c).unwrap();

        assert_eq!(graph.edge_count(), 1);

        // Remove a.md; c.md must stay reachable through every index map.
        graph.remove_file(&PathBuf::from("a.md")).unwrap();

        assert_eq!(graph.node_count(), 2);

        // Verify c.md is still reachable and its edges are correct
        let forward = graph.forward_links(&PathBuf::from("c.md")).unwrap();
        assert_eq!(forward.len(), 1);
        assert_eq!(forward[0].0, PathBuf::from("b.md"));

        // Verify b.md backlinks still point to c.md
        let back = graph.backlinks(&PathBuf::from("b.md")).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].0, PathBuf::from("c.md"));

        // Adding a new link to c.md should still work
        let d = create_test_file("d.md", vec!["c"]);
        graph.add_file(&d).unwrap();
        graph.update_links(&d).unwrap();

        let c_back = graph.backlinks(&PathBuf::from("c.md")).unwrap();
        assert_eq!(c_back.len(), 1);
        assert_eq!(c_back[0].0, PathBuf::from("d.md"));
    }

    #[test]
    fn test_resolve_link_path_suffix_without_extension() {
        // Obsidian wikilinks like [[folder/Note]] should resolve to
        // folder/Note.md without requiring the .md extension.
        let mut graph = LinkGraph::new();
        let file = create_test_file("projects/ideas/My Note.md", vec![]);
        let linker = create_test_file("index.md", vec!["ideas/My Note"]);

        graph.add_file(&file).unwrap();
        graph.add_file(&linker).unwrap();
        graph.update_links(&linker).unwrap();

        assert_eq!(graph.edge_count(), 1);
        assert!(graph.all_unresolved_links().is_empty());
    }

    // --- connected_components tests ---

    #[test]
    fn test_connected_components_weakly_connected() {
        // A→B→C is a directed chain. Weakly connected: all 3 belong to one component.
        let mut graph = LinkGraph::new();
        let a = create_test_file("a.md", vec![]);
        let b = create_test_file("b.md", vec!["a"]);
        let c = create_test_file("c.md", vec!["b"]);

        graph.add_file(&a).unwrap();
        graph.add_file(&b).unwrap();
        graph.add_file(&c).unwrap();
        graph.update_links(&b).unwrap();
        graph.update_links(&c).unwrap();

        let components = graph.connected_components().unwrap();
        assert_eq!(
            components.len(),
            1,
            "chain A→B→C should form a single weakly-connected component"
        );
        assert_eq!(components[0].len(), 3);
    }

    #[test]
    fn test_connected_components_two_islands() {
        // A→B and C→D with no link between the pairs → 2 components.
        let mut graph = LinkGraph::new();
        let a = create_test_file("island_a1.md", vec![]);
        let b = create_test_file("island_a2.md", vec!["island_a1"]);
        let c = create_test_file("island_b1.md", vec![]);
        let d = create_test_file("island_b2.md", vec!["island_b1"]);

        graph.add_file(&a).unwrap();
        graph.add_file(&b).unwrap();
        graph.add_file(&c).unwrap();
        graph.add_file(&d).unwrap();
        graph.update_links(&b).unwrap();
        graph.update_links(&d).unwrap();

        let components = graph.connected_components().unwrap();
        assert_eq!(
            components.len(),
            2,
            "two disconnected pairs should yield 2 components"
        );
        let sizes: Vec<usize> = {
            let mut s: Vec<usize> = components.iter().map(|c| c.len()).collect();
            s.sort_unstable();
            s
        };
        assert_eq!(sizes, vec![2, 2]);
    }

    #[test]
    fn test_connected_components_empty_graph() {
        let graph = LinkGraph::new();
        let components = graph.connected_components().unwrap();
        assert!(components.is_empty(), "empty graph should return empty vec");
    }

    // --- path_suffix_index tests ---

    #[test]
    fn test_path_suffix_index_basic() {
        // Two files share the stem "note" but live in different folders.
        // [[note]] resolves via file_index (stem) — hits one of them.
        // [[2024/note]] resolves via path_suffix_index to projects/2024/note.md only.
        let mut graph = LinkGraph::new();
        let deep = create_test_file("projects/2024/note.md", vec![]);
        let daily = create_test_file("daily/note.md", vec![]);

        graph.add_file(&deep).unwrap();
        graph.add_file(&daily).unwrap();

        // [[note]] stems match both → file_index has 2 entries; first-found wins.
        // Either way the link must resolve (edge count = 1).
        let linker_stem = create_test_file("linker_stem.md", vec!["note"]);
        graph.add_file(&linker_stem).unwrap();
        graph.update_links(&linker_stem).unwrap();
        assert_eq!(
            graph.edge_count(),
            1,
            "[[note]] should resolve via file_index to one of the two files"
        );

        // Remove that edge so we can test suffix resolution cleanly.
        let linker_stem_path = PathBuf::from("linker_stem.md");
        graph.remove_file(&linker_stem_path).unwrap();

        // [[2024/note]] — path suffix ["2024", "note"] should match only projects/2024/note.md.
        let linker_suffix = create_test_file("linker_suffix.md", vec!["2024/note"]);
        graph.add_file(&linker_suffix).unwrap();
        graph.update_links(&linker_suffix).unwrap();

        assert!(
            graph.all_unresolved_links().is_empty(),
            "[[2024/note]] should resolve successfully"
        );
        let forward = graph
            .forward_links(&PathBuf::from("linker_suffix.md"))
            .unwrap();
        assert_eq!(forward.len(), 1);
        assert_eq!(forward[0].0, PathBuf::from("projects/2024/note.md"));
    }

    #[test]
    fn test_path_suffix_index_disambiguation() {
        // a/shared.md and b/shared.md share stem "shared".
        // [[shared]] matches both via file_index → first-found wins.
        // [[a/shared]] matches only a/shared.md via path_suffix_index.
        let mut graph = LinkGraph::new();
        let a = create_test_file("a/shared.md", vec![]);
        let b = create_test_file("b/shared.md", vec![]);

        graph.add_file(&a).unwrap();
        graph.add_file(&b).unwrap();

        // [[shared]] → file_index, multiple candidates, first wins → exactly 1 edge.
        let linker1 = create_test_file("linker1.md", vec!["shared"]);
        graph.add_file(&linker1).unwrap();
        graph.update_links(&linker1).unwrap();
        assert_eq!(
            graph.edge_count(),
            1,
            "[[shared]] should resolve to first-added candidate"
        );

        // Remove linker1 to test suffix resolution in isolation.
        graph.remove_file(&PathBuf::from("linker1.md")).unwrap();

        // [[a/shared]] → path_suffix_index, should match only a/shared.md.
        let linker2 = create_test_file("linker2.md", vec!["a/shared"]);
        graph.add_file(&linker2).unwrap();
        graph.update_links(&linker2).unwrap();

        assert!(
            graph.all_unresolved_links().is_empty(),
            "[[a/shared]] should resolve"
        );
        let forward = graph.forward_links(&PathBuf::from("linker2.md")).unwrap();
        assert_eq!(forward.len(), 1);
        assert_eq!(forward[0].0, PathBuf::from("a/shared.md"));
    }

    // --- HeadingRef / BlockRef edge creation tests ---

    fn create_link_with_type(path: &str, target: &str, link_type: LinkType) -> Link {
        Link {
            type_: link_type,
            source_file: PathBuf::from(path),
            target: target.to_string(),
            display_text: None,
            position: SourcePosition::new(0, 0, 0, 10),
            resolved_target: None,
            is_valid: true,
        }
    }

    fn create_test_file_with_typed_link(
        path: &str,
        target: &str,
        link_type: LinkType,
    ) -> VaultFile {
        let link = create_link_with_type(path, target, link_type);
        let mut file = VaultFile::new(
            PathBuf::from(path),
            String::new(),
            FileMetadata {
                path: PathBuf::from(path),
                size: 0,
                created_at: 0.0,
                modified_at: 0.0,
                checksum: String::new(),
                is_attachment: false,
            },
        );
        file.links = vec![link];
        file
    }

    #[test]
    fn test_heading_ref_creates_edge() {
        // [[B#heading]] — HeadingRef — should create an edge from A to B.
        let mut graph = LinkGraph::new();
        let b = create_test_file("B.md", vec![]);
        graph.add_file(&b).unwrap();

        let a = create_test_file_with_typed_link("A.md", "B#heading", LinkType::HeadingRef);
        graph.add_file(&a).unwrap();
        graph.update_links(&a).unwrap();

        assert_eq!(
            graph.edge_count(),
            1,
            "HeadingRef link should create an edge"
        );
        assert!(graph.all_unresolved_links().is_empty());

        let forward = graph.forward_links(&PathBuf::from("A.md")).unwrap();
        assert_eq!(forward.len(), 1);
        assert_eq!(forward[0].0, PathBuf::from("B.md"));
    }

    #[test]
    fn test_block_ref_creates_edge() {
        // [[B#^blockid]] — BlockRef — should create an edge from A to B.
        let mut graph = LinkGraph::new();
        let b = create_test_file("B.md", vec![]);
        graph.add_file(&b).unwrap();

        let a = create_test_file_with_typed_link("A.md", "B#^blockid", LinkType::BlockRef);
        graph.add_file(&a).unwrap();
        graph.update_links(&a).unwrap();

        assert_eq!(graph.edge_count(), 1, "BlockRef link should create an edge");
        assert!(graph.all_unresolved_links().is_empty());

        let forward = graph.forward_links(&PathBuf::from("A.md")).unwrap();
        assert_eq!(forward.len(), 1);
        assert_eq!(forward[0].0, PathBuf::from("B.md"));
    }

    #[test]
    fn test_same_document_anchor_skipped() {
        // [[#heading]] — target is "#heading", clean_target is "" after split('#').
        // update_links must skip it: no self-loop and not in unresolved_links.
        let mut graph = LinkGraph::new();
        let a = create_test_file_with_typed_link("A.md", "#heading", LinkType::HeadingRef);
        graph.add_file(&a).unwrap();
        graph.update_links(&a).unwrap();

        assert_eq!(
            graph.edge_count(),
            0,
            "same-document anchor must not create any edge"
        );
        assert!(
            graph.all_unresolved_links().is_empty(),
            "same-document anchor must not appear in unresolved_links"
        );
    }

    // --- BFS order test ---

    #[test]
    fn test_related_notes_bfs_order() {
        // A→B, A→C, B→D.
        // related_notes("A", 2) should return B and C before D (hop-1 before hop-2).
        let mut graph = LinkGraph::new();
        let a = create_test_file("A.md", vec![]);
        let b = create_test_file("B.md", vec![]);
        let c = create_test_file("C.md", vec![]);
        let d = create_test_file("D.md", vec![]);

        graph.add_file(&a).unwrap();
        graph.add_file(&b).unwrap();
        graph.add_file(&c).unwrap();
        graph.add_file(&d).unwrap();

        // A links to B and C
        let a_linked = {
            let link_b = create_link_with_type("A.md", "B", LinkType::WikiLink);
            let link_c = create_link_with_type("A.md", "C", LinkType::WikiLink);
            let mut f = VaultFile::new(
                PathBuf::from("A.md"),
                String::new(),
                FileMetadata {
                    path: PathBuf::from("A.md"),
                    size: 0,
                    created_at: 0.0,
                    modified_at: 0.0,
                    checksum: String::new(),
                    is_attachment: false,
                },
            );
            f.links = vec![link_b, link_c];
            f
        };
        graph.update_links(&a_linked).unwrap();

        // B links to D
        let b_linked = create_test_file_with_typed_link("B.md", "D", LinkType::WikiLink);
        graph.update_links(&b_linked).unwrap();

        let path_a = PathBuf::from("A.md");
        let path_b = PathBuf::from("B.md");
        let path_c = PathBuf::from("C.md");
        let path_d = PathBuf::from("D.md");

        let related = graph.related_notes(&path_a, 2).unwrap();

        // All three of B, C, D must be present
        assert!(related.contains(&path_b), "B should be related to A");
        assert!(related.contains(&path_c), "C should be related to A");
        assert!(related.contains(&path_d), "D should be related to A");

        // B and C (hop 1) must appear before D (hop 2)
        let pos_b = related.iter().position(|p| p == &path_b).unwrap();
        let pos_c = related.iter().position(|p| p == &path_c).unwrap();
        let pos_d = related.iter().position(|p| p == &path_d).unwrap();
        let hop1_max = pos_b.max(pos_c);
        assert!(
            hop1_max < pos_d,
            "B and C (hop 1) must appear before D (hop 2) in BFS order; got pos_b={}, pos_c={}, pos_d={}",
            pos_b,
            pos_c,
            pos_d
        );
    }

    // --- update_links creates file_index for nodes not previously add_file()'d ---

    #[test]
    fn test_update_links_creates_file_index_for_new_node() {
        // Call update_links() for a source file that was never add_file()'d.
        // The file should appear in the graph and be resolvable by stem.
        let mut graph = LinkGraph::new();

        // target.md is registered via add_file
        let target = create_test_file("target.md", vec![]);
        graph.add_file(&target).unwrap();

        // source.md is never add_file()'d; update_links should create its node
        // (and populate file_index so it can be resolved by others).
        let source = create_test_file("source.md", vec!["target"]);
        graph.update_links(&source).unwrap();

        // source node must exist in the graph now
        assert_eq!(graph.node_count(), 2);

        // The edge source→target must exist
        assert_eq!(graph.edge_count(), 1);
        assert!(graph.all_unresolved_links().is_empty());

        // source.md should be resolvable by stem: a third file linking to "source"
        // should create an edge, not an unresolved link.
        let third = create_test_file("third.md", vec!["source"]);
        graph.add_file(&third).unwrap();
        graph.update_links(&third).unwrap();

        // Now we should have 2 edges: source→target and third→source
        assert_eq!(graph.edge_count(), 2);
        assert!(graph.all_unresolved_links().is_empty());
    }

    /// Build a file whose links are typed (for OKF markdown-link tests).
    fn create_typed_file(path: &str, links: Vec<(LinkType, &str)>) -> VaultFile {
        let parsed_links: Vec<Link> = links
            .into_iter()
            .enumerate()
            .map(|(i, (type_, target))| Link {
                type_,
                source_file: PathBuf::from(path),
                target: target.to_string(),
                display_text: None,
                position: SourcePosition::new(0, 0, i * 10, 10),
                resolved_target: None,
                is_valid: true,
            })
            .collect();

        let mut vault_file = create_test_file(path, vec![]);
        vault_file.links = parsed_links;
        vault_file
    }

    #[test]
    fn test_okf_bundle_relative_markdown_link_resolves() {
        // OKF cross-link `[customers](/tables/customers.md)` must become an edge.
        let mut graph = LinkGraph::new();
        let customers = create_test_file("/vault/tables/customers.md", vec![]);
        let orders = create_typed_file(
            "/vault/tables/orders.md",
            vec![(LinkType::MarkdownLink, "/tables/customers.md")],
        );

        graph.add_file(&customers).unwrap();
        graph.add_file(&orders).unwrap();
        graph.update_links(&orders).unwrap();

        assert_eq!(graph.edge_count(), 1);
        assert!(graph.all_unresolved_links().is_empty());
    }

    #[test]
    fn test_okf_relative_markdown_link_with_heading_resolves() {
        // `[schema](./customers.md#schema)` classifies as HeadingRef and resolves.
        let mut graph = LinkGraph::new();
        let customers = create_test_file("/vault/tables/customers.md", vec![]);
        let orders = create_typed_file(
            "/vault/tables/orders.md",
            vec![(LinkType::HeadingRef, "./customers.md#schema")],
        );

        graph.add_file(&customers).unwrap();
        graph.add_file(&orders).unwrap();
        graph.update_links(&orders).unwrap();

        assert_eq!(graph.edge_count(), 1);
        assert!(graph.all_unresolved_links().is_empty());
    }

    #[test]
    fn test_markdown_link_to_non_md_is_not_a_graph_edge() {
        // Links to images/attachments/external resources must not pollute the
        // note graph or broken-link reports.
        let mut graph = LinkGraph::new();
        let note = create_typed_file(
            "/vault/note.md",
            vec![
                (LinkType::MarkdownLink, "/assets/diagram.png"),
                (LinkType::ExternalLink, "https://example.com"),
            ],
        );

        graph.add_file(&note).unwrap();
        graph.update_links(&note).unwrap();

        assert_eq!(graph.edge_count(), 0);
        assert!(graph.all_unresolved_links().is_empty());
    }

    #[test]
    fn test_markdown_self_link_is_not_a_self_loop() {
        // A note linking to itself (common in OKF index/log docs) must not
        // produce a graph self-loop.
        let mut graph = LinkGraph::new();
        let orders = create_typed_file(
            "/vault/tables/orders.md",
            vec![(LinkType::MarkdownLink, "/tables/orders.md")],
        );
        graph.add_file(&orders).unwrap();
        graph.update_links(&orders).unwrap();

        assert_eq!(graph.edge_count(), 0);
        assert!(graph.all_unresolved_links().is_empty());
    }

    #[test]
    fn test_multi_segment_alias_resolves() {
        // An alias containing '/' (a legal frontmatter alias) must still resolve
        // via a wikilink — regression guard for the resolve_link rewrite.
        let mut graph = LinkGraph::new();

        let mut target = create_test_file("/vault/team/roadmap.md", vec![]);
        let mut data = std::collections::HashMap::new();
        data.insert(
            "aliases".to_string(),
            serde_json::Value::Array(vec![serde_json::Value::String("Projects/Roadmap".into())]),
        );
        target.frontmatter = Some(turbovault_core::Frontmatter {
            data,
            position: SourcePosition::start(),
        });

        let linker = create_typed_file(
            "/vault/notes/plan.md",
            vec![(LinkType::WikiLink, "Projects/Roadmap")],
        );

        graph.add_file(&target).unwrap();
        graph.add_file(&linker).unwrap();
        graph.update_links(&linker).unwrap();

        assert_eq!(
            graph.edge_count(),
            1,
            "slash-containing alias should resolve"
        );
        assert!(graph.all_unresolved_links().is_empty());
    }

    #[test]
    fn test_attachment_heading_ref_is_not_a_broken_link() {
        // A markdown link to a non-note resource with a fragment classifies as
        // HeadingRef; it must NOT be treated as a note edge or a broken link.
        let mut graph = LinkGraph::new();
        let note = create_typed_file(
            "/vault/note.md",
            vec![
                (LinkType::HeadingRef, "report.pdf#page=2"),
                (LinkType::HeadingRef, "assets/diagram.svg#layer1"),
            ],
        );
        graph.add_file(&note).unwrap();
        graph.update_links(&note).unwrap();

        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.unresolved_link_count(), 0);
    }

    #[test]
    fn test_image_embed_is_not_a_broken_link() {
        // `![[chart.png]]` embeds an attachment, not a note — it must not be
        // tracked as a broken note link.
        let mut graph = LinkGraph::new();
        let note = create_typed_file("/vault/note.md", vec![(LinkType::Embed, "chart.png")]);
        graph.add_file(&note).unwrap();
        graph.update_links(&note).unwrap();

        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.unresolved_link_count(), 0);
    }

    #[test]
    fn test_dotted_note_name_wikilink_resolves() {
        // A note whose name contains a dot (`Release v1.2.md`) must still
        // resolve via a wikilink — the extension heuristic must not reject it.
        let mut graph = LinkGraph::new();
        let target = create_test_file("/vault/Release v1.2.md", vec![]);
        let linker = create_typed_file(
            "/vault/notes/plan.md",
            vec![(LinkType::WikiLink, "Release v1.2")],
        );

        graph.add_file(&target).unwrap();
        graph.add_file(&linker).unwrap();
        graph.update_links(&linker).unwrap();

        assert_eq!(graph.edge_count(), 1, "dotted note name should resolve");
        assert!(graph.all_unresolved_links().is_empty());
    }

    #[test]
    fn test_okf_broken_cross_link_tracked() {
        // A `.md` markdown link with no target file is a genuine broken link.
        let mut graph = LinkGraph::new();
        let note = create_typed_file(
            "/vault/note.md",
            vec![(LinkType::MarkdownLink, "/tables/missing.md")],
        );

        graph.add_file(&note).unwrap();
        graph.update_links(&note).unwrap();

        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.unresolved_link_count(), 1);
    }
}
