//! Which note a link means, end to end: through the real vault manager, its
//! scan of the vault, and the tools that read and rewrite links.
//!
//! The rules themselves are pinned in `turbovault-graph`'s own tests. These
//! check what a caller sees: backlinks, broken links, and which notes a
//! link-aware move rewrites, on a running server as well as after a restart.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use turbovault_core::{ConfigProfile, Precondition, VaultConfig};
use turbovault_tools::{BatchTools, FileTools, GraphTools};
use turbovault_vault::VaultManager;

/// Write `files` an hour in the past, so the freshness sweep's racy-clean
/// rule (re-check anything read within 2.1 s of its mtime) plays no part.
fn write_aged(root: &Path, files: &[(&str, &str)]) {
    let then = SystemTime::now() - Duration::from_secs(3600);
    for (path, content) in files {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, content).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&full)
            .unwrap()
            .set_modified(then)
            .unwrap();
    }
}

/// A manager on the vault at `root`, as a server start makes it.
async fn open(root: &Path) -> Arc<VaultManager> {
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("test", root).build().unwrap());
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    manager
}

async fn vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().unwrap();
    write_aged(temp.path(), files);
    let manager = open(temp.path()).await;
    (temp, manager)
}

/// Vault-relative paths of the notes linking to `path`, sorted.
async fn backlinks(manager: &VaultManager, path: &str) -> Vec<String> {
    let mut sources: Vec<String> = manager
        .get_backlinks(Path::new(path))
        .await
        .unwrap()
        .iter()
        .map(|p| manager.relative_path(p))
        .collect();
    sources.sort();
    sources
}

/// The targets, as written, of every broken link in the vault, sorted.
async fn broken_targets(manager: &Arc<VaultManager>) -> Vec<String> {
    let mut out: Vec<String> = GraphTools::new(manager.clone())
        .get_broken_links()
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.target)
        .collect();
    out.sort();
    out
}

fn read(dir: &TempDir, path: &str) -> String {
    std::fs::read_to_string(dir.path().join(path)).unwrap()
}

async fn move_note(manager: &Arc<VaultManager>, from: &str, to: &str) -> Vec<String> {
    BatchTools::new(manager.clone())
        .move_file_with_link_updates(from, to, None, None, "move")
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------
// The linking note's own folder
// ---------------------------------------------------------------------------

/// A link that names a note in its own folder means that note, not a
/// same-named note elsewhere. Obsidian resolves a link from the note that
/// holds it (`getFirstLinkpathDest(linkpath, sourcePath)`), and its
/// "Relative path to file" setting writes such links with no leading `./`.
#[tokio::test]
async fn a_link_to_a_note_in_its_own_folder_means_that_note() {
    let (_dir, manager) = vault(&[
        ("alpha/README.md", "# Alpha\n"),
        ("zeta/README.md", "# Zeta\n"),
        ("zeta/plan.md", "See the [readme](README.md).\n"),
        ("zeta/notes.md", "See [[README]].\n"),
        ("alpha/docs/setup.md", "# Alpha setup\n"),
        ("zeta/docs/setup.md", "# Zeta setup\n"),
        ("zeta/index.md", "See [setup](docs/setup.md).\n"),
    ])
    .await;
    assert_eq!(
        backlinks(&manager, "zeta/README.md").await,
        ["zeta/notes.md", "zeta/plan.md"]
    );
    assert_eq!(
        backlinks(&manager, "alpha/README.md").await,
        Vec::<String>::new()
    );
    assert_eq!(
        backlinks(&manager, "zeta/docs/setup.md").await,
        ["zeta/index.md"]
    );
    assert_eq!(
        backlinks(&manager, "alpha/docs/setup.md").await,
        Vec::<String>::new()
    );
}

/// The consequence on a move: renaming alpha's README must not rewrite
/// zeta's links to its own README, which never pointed at the moved note.
#[tokio::test]
async fn moving_a_note_leaves_links_to_its_namesake_alone() {
    let plan = "See the [readme](README.md) and [[README]].\n";
    let (dir, manager) = vault(&[
        ("alpha/README.md", "# Alpha\n"),
        ("alpha/start.md", "Read the [[README]] first.\n"),
        ("zeta/README.md", "# Zeta\n"),
        ("zeta/plan.md", plan),
    ])
    .await;
    let rewritten = move_note(&manager, "alpha/README.md", "alpha/Overview.md").await;
    assert_eq!(rewritten, ["alpha/start.md"]);
    assert_eq!(read(&dir, "zeta/plan.md"), plan);
    assert_eq!(
        read(&dir, "alpha/start.md"),
        "Read the [[Overview]] first.\n"
    );
}

// ---------------------------------------------------------------------------
// A running server agrees with a restart
// ---------------------------------------------------------------------------

/// `x.md` links `[[Note]]` and the vault's only `Note` is `deep/Note.md`.
/// An agent then creates `Note.md` beside `x.md`. From then on `[[Note]]`
/// means the new note, on the running server as after a restart.
#[tokio::test]
async fn backlinks_after_a_create_match_a_restart() {
    let temp = TempDir::new().unwrap();
    write_aged(
        temp.path(),
        &[("deep/Note.md", "# Deep\n"), ("x.md", "See [[Note]].\n")],
    );
    let live = open(temp.path()).await;
    assert_eq!(backlinks(&live, "deep/Note.md").await, ["x.md"]);

    FileTools::new(live.clone())
        .write_file("Note.md", "# Root\n")
        .await
        .unwrap();

    let restarted = open(temp.path()).await;
    assert_eq!(backlinks(&restarted, "Note.md").await, ["x.md"]);
    assert_eq!(backlinks(&live, "Note.md").await, ["x.md"]);
    assert_eq!(
        backlinks(&live, "deep/Note.md").await,
        backlinks(&restarted, "deep/Note.md").await,
    );
}

/// The same vault, then a link-aware move of the new `Note.md`. The move
/// takes its list of linking notes from the graph, so a graph still holding
/// the old edge would leave `x.md` unrewritten and its `[[Note]]` silently
/// pointing at a different note.
#[tokio::test]
async fn a_move_rewrites_the_links_a_restart_would_rewrite() {
    // Control: the three notes are there when the server starts.
    let control = TempDir::new().unwrap();
    write_aged(
        control.path(),
        &[
            ("deep/Note.md", "# Deep\n"),
            ("x.md", "See [[Note]].\n"),
            ("Note.md", "# Root\n"),
        ],
    );
    let manager = open(control.path()).await;
    move_note(&manager, "Note.md", "Renamed.md").await;
    let expected = read(&control, "x.md");
    assert_eq!(expected, "See [[Renamed]].\n");

    // Live: `Note.md` is created while the server runs.
    let temp = TempDir::new().unwrap();
    write_aged(
        temp.path(),
        &[("deep/Note.md", "# Deep\n"), ("x.md", "See [[Note]].\n")],
    );
    let live = open(temp.path()).await;
    FileTools::new(live.clone())
        .write_file("Note.md", "# Root\n")
        .await
        .unwrap();
    let rewritten = move_note(&live, "Note.md", "Renamed.md").await;
    assert_eq!(
        read(&temp, "x.md"),
        expected,
        "x.md after moving Note.md to Renamed.md (rewritten: {rewritten:?})"
    );
}

// ---------------------------------------------------------------------------
// Notes named like files, and files that are not notes
// ---------------------------------------------------------------------------

/// A note titled `Node.js` (the file `Node.js.md`) is linked as
/// `[[Node.js]]`. The link is a backlink like any other and follows a move.
#[tokio::test]
async fn a_note_named_like_a_file_keeps_its_links_through_a_move() {
    let (dir, manager) = vault(&[
        ("Node.js.md", "# Node.js\n"),
        (
            "stack.md",
            "We run on [[Node.js]] and [[Node.js#Install|install it]].\n",
        ),
    ])
    .await;
    assert_eq!(backlinks(&manager, "Node.js.md").await, ["stack.md"]);
    move_note(&manager, "Node.js.md", "NodeJS.md").await;
    assert_eq!(
        read(&dir, "stack.md"),
        "We run on [[NodeJS]] and [[NodeJS#Install|install it]].\n"
    );
}

/// A link to a file that exists is not a broken link, whatever kind of file
/// it is. Obsidian's "Accepted file formats" include `.base`, `.canvas`,
/// `.3gp` audio and `.ogv` video, and its help shows `![[My canvas.canvas]]`.
/// A link to a file that is not there is broken.
#[tokio::test]
async fn a_link_to_an_existing_file_of_any_kind_is_not_broken() {
    let (_dir, manager) = vault(&[
        ("Board.canvas", "{\"nodes\":[],\"edges\":[]}"),
        ("Tasks.base", "views: []\n"),
        ("media/memo.3gp", "not really audio"),
        ("media/clip.ogv", "not really video"),
        ("media/chart.png", "not really an image"),
        ("data/report.xyz", "a format nobody has heard of"),
        (
            "index.md",
            "[[Board.canvas]] ![[Tasks.base]] ![[memo.3gp]] ![[media/clip.ogv]]\n\
             ![chart](media/chart.png) [report](data/report.xyz)\n\
             ![[gone.png]] [lost](media/lost.pdf)\n",
        ),
    ])
    .await;
    assert_eq!(
        broken_targets(&manager).await,
        ["gone.png", "media/lost.pdf"]
    );
    // None of them is a note, so none is in the graph.
    assert_eq!(manager.get_stats().await.unwrap().total_files, 1);
}

/// An attachment that arrives or goes changes no note, and the links to it
/// still follow: through the server's own writes at once, and for a change
/// made outside it on the next look at the vault.
#[tokio::test]
async fn attachment_links_follow_the_files_as_they_come_and_go() {
    let (dir, manager) = vault(&[("index.md", "![[diagram.svg]] [[Board.canvas]]\n")]).await;
    assert_eq!(
        broken_targets(&manager).await,
        ["Board.canvas", "diagram.svg"]
    );

    // Written through the server.
    FileTools::new(manager.clone())
        .write_file("boards/Board.canvas", "{\"nodes\":[],\"edges\":[]}")
        .await
        .unwrap();
    assert_eq!(broken_targets(&manager).await, ["diagram.svg"]);

    // Dropped into the vault by another program.
    std::fs::create_dir_all(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/diagram.svg"), "<svg/>").unwrap();
    manager.reconcile_now().await;
    assert_eq!(broken_targets(&manager).await, Vec::<String>::new());

    // And removed again.
    std::fs::remove_file(dir.path().join("assets/diagram.svg")).unwrap();
    manager.reconcile_now().await;
    assert_eq!(broken_targets(&manager).await, ["diagram.svg"]);
    FileTools::new(manager.clone())
        .delete_file(
            "boards/Board.canvas",
            Precondition::Blind,
            "delete the board",
        )
        .await
        .unwrap();
    assert_eq!(
        broken_targets(&manager).await,
        ["Board.canvas", "diagram.svg"]
    );
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// A file whose name is stored decomposed (NFD, as iCloud Drive and older
/// macOS volumes store accented names) is the note a link typed composed
/// (NFC, as keyboards produce it) means. The two strings render the same.
#[tokio::test]
async fn a_composed_link_reaches_a_decomposed_file_name() {
    let decomposed = "Cafe\u{301}.md";
    let (dir, manager) = vault(&[
        (decomposed, "# Cafe\n"),
        ("index.md", "See [[Caf\u{e9}]].\n"),
    ])
    .await;
    // The name as the filesystem holds it, which may not be the form it was
    // created with.
    let stored = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .find(|name| name.starts_with("Caf"))
        .unwrap();
    assert_eq!(backlinks(&manager, &stored).await, ["index.md"]);
    assert_eq!(broken_targets(&manager).await, Vec::<String>::new());
}

/// A link resolves inside the vault only. With the vault in a folder named
/// `notes`, `[[notes/Todo]]` is a link to a note the vault doesn't have.
#[tokio::test]
async fn a_link_does_not_resolve_through_the_folder_the_vault_is_in() {
    let outer = TempDir::new().unwrap();
    let root = outer.path().join("notes");
    write_aged(
        &root,
        &[
            ("Todo.md", "# Todo\n"),
            ("index.md", "[[notes/Todo]] and [[Todo]]\n"),
        ],
    );
    let manager = open(&root).await;
    assert_eq!(backlinks(&manager, "Todo.md").await, ["index.md"]);
    assert_eq!(broken_targets(&manager).await, ["notes/Todo"]);
}
