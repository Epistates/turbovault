//! Moving and renaming notes through `BatchTools`: what happens to the note,
//! to the links that point at it and to its own links, on both backends.

use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::config::WriteBackend;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::{BatchOperation, BatchTools, GraphTools, MetadataTools};
use turbovault_vault::VaultManager;

/// A vault holding `files`, on `backend`. A Git vault starts with one commit
/// of them.
async fn vault_on(backend: WriteBackend, files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let temp_dir = TempDir::new().unwrap();
    let root = temp_dir.path();
    for (path, content) in files {
        let full = root.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content).unwrap();
    }
    if backend == WriteBackend::Git {
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main").unwrap();
        let repo = git2::Repository::init_opts(root, &options).unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let author = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &author, &author, "seed", &tree, &[])
            .unwrap();
    }

    let mut config = ConfigProfile::Development.create_config();
    config.vaults.push(
        VaultConfig::builder("test", root)
            .write_backend(backend)
            .build()
            .unwrap(),
    );
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (temp_dir, Arc::new(manager))
}

async fn vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    vault_on(WriteBackend::Direct, files).await
}

fn read(dir: &TempDir, path: &str) -> String {
    std::fs::read_to_string(dir.path().join(path)).unwrap()
}

/// The names in the vault's root folder that end in `.md`, as stored, sorted.
fn notes_in_root(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.to_lowercase().ends_with(".md"))
        .collect();
    names.sort();
    names
}

/// The vault-relative paths of the notes in the cache, sorted.
async fn cached_notes(manager: &VaultManager) -> Vec<String> {
    let mut paths: Vec<String> = manager
        .cached_notes()
        .await
        .iter()
        .map(|note| manager.relative_path(&note.path))
        .collect();
    paths.sort();
    paths
}

/// Whether the filesystem under `dir` finds a name whatever its case, as the
/// default macOS and Windows ones do.
fn folds_case(dir: &TempDir) -> bool {
    std::fs::write(dir.path().join("CaseProbe.tmp"), b"x").unwrap();
    let folds = dir.path().join("caseprobe.tmp").exists();
    std::fs::remove_file(dir.path().join("CaseProbe.tmp")).unwrap();
    folds
}

/// The names in the tree of a Git vault's HEAD commit.
fn names_in_head(dir: &TempDir) -> Vec<String> {
    let repo = git2::Repository::open(dir.path()).unwrap();
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    tree.iter()
        .filter_map(|entry| entry.name().ok().map(str::to_string))
        .collect()
}

const PLAN: &str = "# Plan\n\nThe only copy of this note.\n";

// ==================== A move onto itself, and a rename by case ====================

/// A move whose destination is its source used to be planned as "write the
/// destination, then remove the source", which deleted the note. It is
/// refused, whatever the destination guard, and the note stays.
#[tokio::test]
async fn a_move_onto_itself_is_refused_and_keeps_the_note() {
    for backend in [WriteBackend::Direct, WriteBackend::Git] {
        let (dir, manager) = vault_on(backend, &[("a.md", PLAN)]).await;
        let tools = BatchTools::new(manager);

        for dest_guard in [None, Some("blind")] {
            let error = tools
                .move_file_with_link_updates("a.md", "a.md", None, dest_guard, "move")
                .await
                .unwrap_err();
            assert!(
                matches!(error, turbovault_core::Error::ValidationError { .. }),
                "{backend:?}: {error}"
            );
            assert!(error.to_string().contains("a.md"), "{error}");
        }
        assert_eq!(read(&dir, "a.md"), PLAN, "{backend:?}");
        if backend == WriteBackend::Git {
            assert_eq!(names_in_head(&dir), ["a.md"]);
        }
    }
}

/// On a filesystem that folds names, `plan.md` to `Plan.md` is a rename of
/// one file. It needs no destination guard lifted (nothing is replaced), the
/// note keeps its content, and the links to it take the new spelling.
#[tokio::test]
async fn a_case_only_rename_renames_the_note() {
    let (dir, manager) = vault(&[("plan.md", PLAN), ("index.md", "See [[plan]].\n")]).await;
    if !folds_case(&dir) {
        return;
    }

    let updated = BatchTools::new(manager.clone())
        .move_file_with_link_updates("plan.md", "Plan.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(notes_in_root(&dir), ["Plan.md", "index.md"]);
    assert_eq!(read(&dir, "Plan.md"), PLAN);
    assert_eq!(updated, ["index.md"]);
    assert_eq!(read(&dir, "index.md"), "See [[Plan]].\n");
    assert_eq!(cached_notes(&manager).await, ["Plan.md", "index.md"]);
    assert_eq!(
        manager.get_backlinks(Path::new("Plan.md")).await.unwrap(),
        [dir.path().join("index.md")]
    );
}

/// The same rename with the destination guard lifted, which is what a caller
/// refused by the old default reached for, and which then deleted the note.
#[tokio::test]
async fn a_case_only_rename_with_a_blind_destination_keeps_the_note() {
    let (dir, manager) = vault(&[("plan.md", PLAN)]).await;
    if !folds_case(&dir) {
        return;
    }

    BatchTools::new(manager)
        .move_file_with_link_updates("plan.md", "Plan.md", None, Some("blind"), "move")
        .await
        .unwrap();

    assert_eq!(notes_in_root(&dir), ["Plan.md"]);
    assert_eq!(read(&dir, "Plan.md"), PLAN);
}

/// A batch `MoveNote` by case alone, link-aware and rename-only.
#[tokio::test]
async fn a_batch_case_only_rename_renames_the_note() {
    for update_backlinks in [None, Some(false)] {
        let (dir, manager) = vault(&[("plan.md", PLAN)]).await;
        if !folds_case(&dir) {
            return;
        }

        let result = BatchTools::new(manager)
            .batch_execute(
                vec![BatchOperation::MoveNote {
                    from: "plan.md".into(),
                    to: "Plan.md".into(),
                    expected_hash: None,
                    dest_expected_hash: None,
                    update_backlinks,
                }],
                "batch",
            )
            .await
            .unwrap();

        assert!(result.success, "{:?}", result.errors);
        assert_eq!(notes_in_root(&dir), ["Plan.md"]);
        assert_eq!(read(&dir, "Plan.md"), PLAN);
    }
}

/// On a Git vault the rename is one commit that drops the old name and adds
/// the new one, and the working tree is left clean under the new name. It
/// used to be refused as two changes to one path.
#[tokio::test]
async fn a_case_only_rename_on_a_git_vault_is_one_commit() {
    let (dir, manager) = vault_on(
        WriteBackend::Git,
        &[("plan.md", PLAN), ("index.md", "See [[plan]].\n")],
    )
    .await;
    if !folds_case(&dir) {
        return;
    }

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("plan.md", "Plan.md", None, None, "rename plan")
        .await
        .unwrap();

    assert_eq!(notes_in_root(&dir), ["Plan.md", "index.md"]);
    assert_eq!(read(&dir, "Plan.md"), PLAN);
    assert_eq!(read(&dir, "index.md"), "See [[Plan]].\n");
    let mut committed = names_in_head(&dir);
    committed.sort();
    assert_eq!(committed, ["Plan.md", "index.md"]);

    let repo = git2::Repository::open(dir.path()).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(head.message().ok(), Some("rename plan"));
    assert_eq!(head.parent_count(), 1, "the rename is one commit");
    let mut options = git2::StatusOptions::new();
    options.include_untracked(true);
    let dirty: Vec<String> = repo
        .statuses(Some(&mut options))
        .unwrap()
        .iter()
        .filter_map(|entry| entry.path().ok().map(str::to_string))
        .collect();
    assert!(dirty.is_empty(), "the working tree is not clean: {dirty:?}");

    // The renamed note takes a write like any other.
    manager
        .write_file(
            Path::new("Plan.md"),
            "# Plan\n\nRevised.\n",
            turbovault_core::Precondition::ExpectExists,
            "revise",
        )
        .await
        .unwrap();
    assert_eq!(read(&dir, "Plan.md"), "# Plan\n\nRevised.\n");
}

// ==================== A note named another way ====================

const LINKED: &[(&str, &str)] = &[
    ("notes/old.md", "# Old\n"),
    ("index.md", "See [[old]] and [the note](notes/old.md).\n"),
];

/// The link graph keys a note by the path the scan read from disk. A move
/// that looked the note up by the path as the caller wrote it found no
/// backlinks for any other spelling, moved the note and rewrote nothing.
#[tokio::test]
async fn a_move_by_a_dot_dot_path_rewrites_links() {
    let (dir, manager) = vault(LINKED).await;

    let updated = BatchTools::new(manager)
        .move_file_with_link_updates("notes/../notes/old.md", "notes/new.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(updated, ["index.md"]);
    assert_eq!(
        read(&dir, "index.md"),
        "See [[new]] and [the note](notes/new.md).\n"
    );
    assert!(dir.path().join("notes/new.md").exists());
}

/// The same on a filesystem that folds names, where `Notes/Old.md` is
/// `notes/old.md` to every other tool.
#[tokio::test]
async fn a_move_by_another_case_rewrites_links() {
    let (dir, manager) = vault(LINKED).await;
    if !folds_case(&dir) {
        return;
    }

    let updated = BatchTools::new(manager)
        .move_file_with_link_updates("Notes/Old.md", "notes/new.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(updated, ["index.md"]);
    assert_eq!(
        read(&dir, "index.md"),
        "See [[new]] and [the note](notes/new.md).\n"
    );
    assert!(!dir.path().join("notes/old.md").exists());
}

// ==================== Links in properties ====================

/// The keys of the note's front matter as the parser reads it, sorted.
async fn property_keys(manager: &VaultManager, path: &str) -> Vec<String> {
    let mut keys: Vec<String> = manager
        .parse_file(Path::new(path))
        .await
        .unwrap()
        .frontmatter
        .map(|frontmatter| frontmatter.data.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

/// TurboVault writes a link property single-quoted. Renaming its target to a
/// name with an apostrophe used to end that string early, and the linking
/// note lost every property and tag it had.
#[tokio::test]
async fn renaming_to_a_name_with_an_apostrophe_keeps_properties_valid() {
    let (dir, manager) = vault(&[
        ("Parent.md", "# Parent\n"),
        ("child.md", "---\ntags: [project]\n---\n# Child\n"),
    ])
    .await;
    let mut set = serde_json::Map::new();
    set.insert("up".into(), serde_json::json!("[[Parent]]"));
    MetadataTools::new(manager.clone())
        .update_frontmatter(
            "child.md",
            set,
            true,
            turbovault_core::Precondition::Blind,
            "set up",
        )
        .await
        .unwrap();
    assert_eq!(property_keys(&manager, "child.md").await, ["tags", "up"]);

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("Parent.md", "Parent's notes.md", None, None, "rename")
        .await
        .unwrap();

    let after = read(&dir, "child.md");
    assert!(after.contains("[[Parent''s notes]]"), "{after}");
    assert_eq!(
        property_keys(&manager, "child.md").await,
        ["tags", "up"],
        "{after}"
    );
}

/// The same with the quoting Obsidian writes, `"[[Parent]]"`, and a name
/// holding a double quote.
#[tokio::test]
async fn renaming_to_a_name_with_a_double_quote_keeps_properties_valid() {
    let (dir, manager) = vault(&[
        ("Parent.md", "# Parent\n"),
        (
            "child.md",
            "---\ntags: [project]\nup: \"[[Parent]]\"\n---\n# Child\n",
        ),
    ])
    .await;

    let moved = BatchTools::new(manager.clone())
        .move_file_with_link_updates("Parent.md", "The \"big\" plan.md", None, None, "rename")
        .await;
    // A filesystem that can't hold `"` in a name refuses the move, which is
    // fine: there is nothing to check then.
    if moved.is_err() {
        return;
    }

    let after = read(&dir, "child.md");
    assert!(after.contains(r#"up: "[[The \"big\" plan]]""#), "{after}");
    assert_eq!(
        property_keys(&manager, "child.md").await,
        ["tags", "up"],
        "{after}"
    );
}

// ==================== Names a link can't carry ====================

/// Vault-relative paths of the notes linking to `path`, sorted.
async fn backlinks(manager: &VaultManager, path: &str) -> Vec<String> {
    let mut sources: Vec<String> = manager
        .get_backlinks(Path::new(path))
        .await
        .unwrap()
        .iter()
        .map(|source| manager.relative_path(source))
        .collect();
    sources.sort();
    sources
}

/// `[[C# Notes]]` is the note `C` at the heading ` Notes`. A move to such a
/// name used to re-point every link to the note at another note, or at none.
/// It is refused, with the note and the links to it as they were.
#[tokio::test]
async fn a_move_to_a_name_no_link_can_carry_is_refused() {
    const INDEX: &str = "See [[old]] and [[old|shown]].\n";
    let (dir, manager) = vault(&[
        ("old.md", "# Old\n"),
        ("C.md", "# C\n"),
        ("index.md", INDEX),
    ])
    .await;
    let tools = BatchTools::new(manager.clone());

    for name in [
        "C# Notes.md",
        "a^b.md",
        "a|b.md",
        "[draft].md",
        "50%% off.md",
    ] {
        let error = tools
            .move_file_with_link_updates("old.md", name, None, None, "move")
            .await
            .unwrap_err();
        assert!(
            matches!(error, turbovault_core::Error::ValidationError { .. }),
            "{name}: {error}"
        );
        assert!(error.to_string().contains("Obsidian"), "{error}");

        let batch = tools
            .batch_execute(
                vec![BatchOperation::MoveNote {
                    from: "old.md".into(),
                    to: name.into(),
                    expected_hash: None,
                    dest_expected_hash: None,
                    update_backlinks: Some(false),
                }],
                "batch",
            )
            .await
            .unwrap();
        assert!(!batch.success, "{name}");
    }

    assert_eq!(read(&dir, "old.md"), "# Old\n");
    assert_eq!(read(&dir, "index.md"), INDEX);
    assert_eq!(backlinks(&manager, "old.md").await, ["index.md"]);
    assert!(backlinks(&manager, "C.md").await.is_empty());
}

/// A note that already has such a name can still change folder: its name
/// stays what it was, so no link gets worse.
#[tokio::test]
async fn a_note_with_a_name_no_wikilink_can_carry_can_still_change_folder() {
    let (dir, manager) = vault(&[
        ("C# Notes.md", "# C sharp\n"),
        ("index.md", "See [notes](/C%23%20Notes.md).\n"),
    ])
    .await;

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("C# Notes.md", "lang/C# Notes.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(
        read(&dir, "index.md"),
        "See [notes](/lang/C%23%20Notes.md).\n"
    );
    assert_eq!(backlinks(&manager, "lang/C# Notes.md").await, ["index.md"]);
}

/// A Markdown link reaches a note with `#` in its name by writing it `%23`.
/// The destination was percent-decoded whole and then cut at the first `#`,
/// so the link TurboVault itself writes for `C# Notes.md` read back as a
/// link to `C.md`.
#[tokio::test]
async fn a_percent_encoded_hash_is_part_of_the_note_name() {
    let (_dir, manager) = vault(&[
        ("C# Notes.md", "# C sharp\n\n## Part\n"),
        ("C.md", "# C\n"),
        (
            "index.md",
            "See [notes](C%23%20Notes.md) and [a part](C%23%20Notes.md#Part).\n",
        ),
    ])
    .await;

    assert_eq!(backlinks(&manager, "C# Notes.md").await, ["index.md"]);
    assert!(backlinks(&manager, "C.md").await.is_empty());
}

// ==================== A name another note answers to ====================

/// Every broken link in the vault, as `(note it is in, target as written)`.
async fn broken_links(manager: &Arc<VaultManager>) -> Vec<(String, String)> {
    let mut broken: Vec<(String, String)> = GraphTools::new(manager.clone())
        .get_broken_links()
        .await
        .unwrap()
        .into_iter()
        .map(|link| {
            let source = manager.relative_path(Path::new(&link.source_file));
            (source, link.target)
        })
        .collect();
    broken.sort();
    broken
}

/// A link by name alone is rewritten to the new name alone only if that
/// still reaches the moved note. Here the new name is taken in another
/// folder, and `[[README]]` would have pointed at that other note.
#[tokio::test]
async fn a_rewritten_link_still_points_at_the_moved_note() {
    let (dir, manager) = vault(&[
        ("Projects/A/README.md", "# A\n"),
        ("Projects/B/notes.md", "# B\n"),
        (
            "index.md",
            "See [[notes]], [[notes#Part|a part]] and [n](notes.md).\n",
        ),
    ])
    .await;
    assert_eq!(
        backlinks(&manager, "Projects/B/notes.md").await,
        ["index.md"]
    );

    BatchTools::new(manager.clone())
        .move_file_with_link_updates(
            "Projects/B/notes.md",
            "Projects/B/README.md",
            None,
            None,
            "move",
        )
        .await
        .unwrap();

    let index = read(&dir, "index.md");
    assert_eq!(
        backlinks(&manager, "Projects/B/README.md").await,
        ["index.md"],
        "{index}"
    );
    assert!(
        backlinks(&manager, "Projects/A/README.md").await.is_empty(),
        "{index}"
    );
    assert!(broken_links(&manager).await.is_empty(), "{index}");
}

/// The same when the note keeps its name and changes folder: `[[x]]` meant
/// `a/x.md`, and once that is deeper in the vault than its namesake the
/// name alone would mean the namesake.
#[tokio::test]
async fn a_link_by_name_follows_a_note_moved_past_its_namesake() {
    let (dir, manager) = vault(&[
        ("a/x.md", "# The one linked\n"),
        ("c/d/x.md", "# Its namesake\n"),
        ("index.md", "See [[x]].\n"),
    ])
    .await;
    assert_eq!(backlinks(&manager, "a/x.md").await, ["index.md"]);

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("a/x.md", "b/e/f/x.md", None, None, "move")
        .await
        .unwrap();

    let index = read(&dir, "index.md");
    assert_eq!(
        backlinks(&manager, "b/e/f/x.md").await,
        ["index.md"],
        "{index}"
    );
    assert!(backlinks(&manager, "c/d/x.md").await.is_empty(), "{index}");
}

/// A name that is the note's alone stays a name: nothing is gained by a
/// path, and Obsidian wouldn't write one.
#[tokio::test]
async fn a_link_by_name_stays_a_name_when_the_name_is_the_notes_alone() {
    let (dir, manager) = vault(&[
        ("wiki/old.md", "# Old\n"),
        ("index.md", "See [[old]] and [o](old.md).\n"),
    ])
    .await;

    BatchTools::new(manager)
        .move_file_with_link_updates("wiki/old.md", "archive/2024/new.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(read(&dir, "index.md"), "See [[new]] and [o](new.md).\n");
}

// ==================== The moved note's own links ====================

/// Vault-relative paths of the notes `path` links to, sorted.
async fn forward_links(manager: &VaultManager, path: &str) -> Vec<String> {
    let mut targets: Vec<String> = manager
        .get_forward_links(Path::new(path))
        .await
        .unwrap()
        .iter()
        .map(|target| manager.relative_path(target))
        .collect();
    targets.sort();
    targets
}

/// `[[old#Part]]` and `[above](old.md#Part)` inside `old.md` name nothing
/// once the note is `new.md`. They follow the rename like any other link to
/// it.
#[tokio::test]
async fn a_moved_notes_links_to_itself_follow_it() {
    let (dir, manager) = vault(&[(
        "wiki/old.md",
        "# Old\n\n## Part\n\nSee [[old#Part]] and [above](old.md#Part).\n",
    )])
    .await;
    assert!(broken_links(&manager).await.is_empty());

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("wiki/old.md", "wiki/new.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(
        read(&dir, "wiki/new.md"),
        "# Old\n\n## Part\n\nSee [[new#Part]] and [above](new.md#Part).\n"
    );
    assert!(broken_links(&manager).await.is_empty());
}

/// A link written as a path from the note's folder is written from the new
/// folder, so it names the same file. Left as written, `./sib.md` and
/// `../top.md` named other files from the new place, or none.
#[tokio::test]
async fn a_moved_notes_relative_links_are_rebased() {
    let (dir, manager) = vault(&[
        (
            "wiki/old.md",
            "[sibling](./sib.md), [parent](../top.md), [child](sub/deep.md), [image](./img/a.png)\n",
        ),
        ("wiki/sib.md", "# sib\n"),
        ("top.md", "# top\n"),
        ("wiki/sub/deep.md", "# deep\n"),
        ("wiki/img/a.png", "not really a picture"),
    ])
    .await;
    let before = forward_links(&manager, "wiki/old.md").await;

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("wiki/old.md", "archive/2024/new.md", None, None, "move")
        .await
        .unwrap();

    let moved = read(&dir, "archive/2024/new.md");
    assert_eq!(
        moved,
        "[sibling](../../wiki/sib.md), [parent](../../top.md), [child](../../wiki/sub/deep.md), [image](../../wiki/img/a.png)\n"
    );
    // Plain path arithmetic, as any Markdown reader does it: each
    // destination names a file from the note's new folder.
    for link in turbovault_parser::parse_markdown_links(&moved) {
        let named = dir.path().join("archive/2024").join(&link.target);
        assert!(named.exists(), "{} names no file", link.target);
    }
    assert_eq!(forward_links(&manager, "archive/2024/new.md").await, before);
}

/// The link graph reads `../x/notes.md` from the folder of the note it is
/// in. Carried to another folder as written, it named another note.
#[tokio::test]
async fn a_moved_note_still_links_to_the_same_notes() {
    let (dir, manager) = vault(&[
        ("projects/x/notes.md", "# The project's notes\n"),
        ("x/notes.md", "# Some other notes\n"),
        ("projects/y/src.md", "See [the notes](../x/notes.md).\n"),
    ])
    .await;
    assert_eq!(
        forward_links(&manager, "projects/y/src.md").await,
        ["projects/x/notes.md"]
    );

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("projects/y/src.md", "archive/src.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(
        read(&dir, "archive/src.md"),
        "See [the notes](../projects/x/notes.md).\n"
    );
    assert_eq!(
        forward_links(&manager, "archive/src.md").await,
        ["projects/x/notes.md"]
    );
}

/// A link by name in the moved note means the note it meant before, even
/// when the move gives the moved note that very name in a place the name
/// alone would now resolve to.
#[tokio::test]
async fn a_moved_notes_link_by_name_keeps_meaning_the_same_note() {
    let (dir, manager) = vault(&[
        ("docs/README.md", "# Docs\n"),
        (
            "z/notes.md",
            "Start with [[README]] and [the readme](README.md).\n",
        ),
    ])
    .await;
    assert_eq!(
        forward_links(&manager, "z/notes.md").await,
        ["docs/README.md"]
    );

    BatchTools::new(manager.clone())
        .move_file_with_link_updates("z/notes.md", "README.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(
        forward_links(&manager, "README.md").await,
        ["docs/README.md"],
        "{}",
        read(&dir, "README.md")
    );
}

/// A move that rewrites the note's own links writes other bytes than it
/// removes. It is still a move, and needs the `move` operation, not `delete`.
#[tokio::test]
async fn a_move_that_rewrites_the_notes_own_links_needs_only_move_and_write() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("old.md"), "See [[old#Part]].\n").unwrap();
    let mut config = ConfigProfile::Development.create_config();
    let mut vault = VaultConfig::builder("test", dir.path()).build().unwrap();
    vault.allowed_operations = Some(["read".to_string(), "move".to_string()].into());
    config.vaults.push(vault);
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();

    BatchTools::new(Arc::new(manager))
        .move_file_with_link_updates("old.md", "new.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(read(&dir, "new.md"), "See [[new#Part]].\n");
    assert!(!dir.path().join("old.md").exists());
}

/// On a Git vault the note's own links change in the same commit as the
/// move.
#[tokio::test]
async fn a_git_move_carries_the_notes_own_links_in_one_commit() {
    let (dir, manager) = vault_on(
        WriteBackend::Git,
        &[
            ("wiki/old.md", "See [[old#Part]] and [s](./sib.md).\n"),
            ("wiki/sib.md", "# sib\n"),
        ],
    )
    .await;

    BatchTools::new(manager)
        .move_file_with_link_updates("wiki/old.md", "archive/new.md", None, None, "move old")
        .await
        .unwrap();

    assert_eq!(
        read(&dir, "archive/new.md"),
        "See [[new#Part]] and [s](../wiki/sib.md).\n"
    );
    let repo = git2::Repository::open(dir.path()).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(head.message().ok(), Some("move old"));
    assert_eq!(head.parent_count(), 1);
    let tree = head.tree().unwrap();
    let committed = tree.get_path(Path::new("archive/new.md")).unwrap();
    let blob = repo.find_blob(committed.id()).unwrap();
    assert_eq!(
        std::str::from_utf8(blob.content()).unwrap(),
        "See [[new#Part]] and [s](../wiki/sib.md).\n"
    );
    assert!(tree.get_path(Path::new("wiki/old.md")).is_err());
}

// ==================== Files that aren't notes ====================

/// Renaming an attachment or a canvas used to leave every link and embed to
/// it as written, and report success. They follow it, as links to a note do.
#[tokio::test]
async fn renaming_an_attachment_updates_the_links_to_it() {
    let (dir, manager) = vault(&[
        ("assets/diagram.svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
        ("Board.canvas", "{\"nodes\":[],\"edges\":[]}"),
        ("chart.md", "# A note, not the picture\n"),
        (
            "index.md",
            "![[diagram.svg]] ![[assets/diagram.svg|300]] ![d](assets/diagram.svg) [[Board.canvas]] [[chart]]\n",
        ),
        ("notes/deep.md", "![d](../assets/diagram.svg) and ![r][pic]\n\n[pic]: ../assets/diagram.svg\n"),
    ])
    .await;
    let tools = BatchTools::new(manager.clone());

    let updated = tools
        .move_file_with_link_updates("assets/diagram.svg", "assets/flow.svg", None, None, "move")
        .await
        .unwrap();
    assert_eq!(updated, ["index.md", "notes/deep.md"]);
    tools
        .move_file_with_link_updates("Board.canvas", "Plan.canvas", None, None, "move")
        .await
        .unwrap();

    assert_eq!(
        read(&dir, "index.md"),
        "![[flow.svg]] ![[assets/flow.svg|300]] ![d](assets/flow.svg) [[Plan.canvas]] [[chart]]\n"
    );
    assert_eq!(
        read(&dir, "notes/deep.md"),
        "![d](../assets/flow.svg) and ![r][pic]\n\n[pic]: ../assets/flow.svg\n"
    );
    assert!(dir.path().join("assets/flow.svg").exists());
    assert!(!dir.path().join("assets/diagram.svg").exists());
    assert_eq!(read(&dir, "Plan.canvas"), "{\"nodes\":[],\"edges\":[]}");
}

/// The file is renamed, not copied through the plan: it needn't be text, and
/// it keeps every byte.
#[tokio::test]
async fn an_attachment_that_is_not_text_moves_byte_for_byte() {
    let (dir, manager) = vault(&[("index.md", "![[photo.jpg]]\n")]).await;
    let bytes: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
    std::fs::write(dir.path().join("photo.jpg"), &bytes).unwrap();
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan(&[BatchOperation::MoveNote {
            from: "photo.jpg".into(),
            to: "img/photo.jpg".into(),
            expected_hash: None,
            dest_expected_hash: None,
            update_backlinks: None,
        }])
        .await
        .unwrap();
    assert!(
        plan.changes.contains(&turbovault_core::Change::Rename {
            from: "photo.jpg".into(),
            to: "img/photo.jpg".into()
        }),
        "{:?}",
        plan.changes
    );

    tools
        .move_file_with_link_updates("photo.jpg", "img/photo.jpg", None, None, "move")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("img/photo.jpg")).unwrap(),
        bytes
    );
    // The name is still the file's alone, so the embed stays a name.
    assert_eq!(read(&dir, "index.md"), "![[photo.jpg]]\n");
}

/// A batch move that leaves the links alone renames a file that isn't text
/// too, instead of failing to read it as a note.
#[tokio::test]
async fn a_batch_moves_an_attachment_without_its_links_when_asked() {
    let (dir, manager) = vault(&[("index.md", "![[photo.jpg]]\n")]).await;
    let bytes: Vec<u8> = vec![0xff, 0xd8, 0xff, 0x00, 0x80];
    std::fs::write(dir.path().join("photo.jpg"), &bytes).unwrap();

    let result = BatchTools::new(manager)
        .batch_execute(
            vec![BatchOperation::MoveNote {
                from: "photo.jpg".into(),
                to: "img/picture.jpg".into(),
                expected_hash: None,
                dest_expected_hash: None,
                update_backlinks: Some(false),
            }],
            "move",
        )
        .await
        .unwrap();

    assert!(result.success, "{:?}", result.errors);
    assert_eq!(
        std::fs::read(dir.path().join("img/picture.jpg")).unwrap(),
        bytes
    );
    assert!(!dir.path().join("photo.jpg").exists());
    assert_eq!(read(&dir, "index.md"), "![[photo.jpg]]\n");
}

/// Two attachments of one name: a link is rewritten only if it means the one
/// that moved, and a link by name alone to the other is left alone.
#[tokio::test]
async fn a_move_leaves_links_to_a_same_named_attachment_alone() {
    let (dir, manager) = vault(&[
        ("a/cover.png", "a"),
        ("b/cover.png", "b"),
        (
            "index.md",
            "![[b/cover.png]] ![](b/cover.png) ![[a/cover.png]] ![](a/cover.png)\n",
        ),
        ("b/note.md", "![](./cover.png)\n"),
        ("a/note.md", "![](./cover.png)\n"),
    ])
    .await;

    let updated = BatchTools::new(manager)
        .move_file_with_link_updates("b/cover.png", "b/front.png", None, None, "move")
        .await
        .unwrap();

    assert_eq!(updated, ["b/note.md", "index.md"]);
    assert_eq!(
        read(&dir, "index.md"),
        "![[b/front.png]] ![](b/front.png) ![[a/cover.png]] ![](a/cover.png)\n"
    );
    assert_eq!(read(&dir, "b/note.md"), "![](./front.png)\n");
    assert_eq!(read(&dir, "a/note.md"), "![](./cover.png)\n");
}

/// A canvas shows a file through a file node, and can link to one from a
/// text node. Both follow an attachment.
#[tokio::test]
async fn a_canvas_follows_a_moved_attachment() {
    let canvas = serde_json::json!({
        "nodes": [
            {"id": "1", "type": "file", "file": "assets/diagram.svg", "x": 0, "y": 0, "width": 10, "height": 10},
            {"id": "2", "type": "text", "text": "See ![[diagram.svg]].", "x": 0, "y": 20, "width": 10, "height": 10}
        ],
        "edges": []
    })
    .to_string();
    let (dir, manager) = vault(&[
        ("assets/diagram.svg", "<svg/>"),
        ("Board.canvas", canvas.as_str()),
    ])
    .await;

    let updated = BatchTools::new(manager)
        .move_file_with_link_updates("assets/diagram.svg", "img/flow.svg", None, None, "move")
        .await
        .unwrap();

    assert_eq!(updated, ["Board.canvas"]);
    let board: serde_json::Value = serde_json::from_str(&read(&dir, "Board.canvas")).unwrap();
    assert_eq!(board["nodes"][0]["file"], "img/flow.svg");
    assert_eq!(board["nodes"][1]["text"], "See ![[flow.svg]].");
}

/// On a Git vault the attachment and the links to it move in one commit.
#[tokio::test]
async fn a_git_attachment_move_is_one_commit() {
    let (dir, manager) = vault_on(
        WriteBackend::Git,
        &[
            ("assets/diagram.svg", "<svg/>"),
            ("index.md", "![[diagram.svg]]\n"),
        ],
    )
    .await;

    BatchTools::new(manager)
        .move_file_with_link_updates(
            "assets/diagram.svg",
            "assets/flow.svg",
            None,
            None,
            "rename",
        )
        .await
        .unwrap();

    assert_eq!(read(&dir, "index.md"), "![[flow.svg]]\n");
    let repo = git2::Repository::open(dir.path()).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(head.message().ok(), Some("rename"));
    assert_eq!(head.parent_count(), 1);
    let tree = head.tree().unwrap();
    assert!(tree.get_path(Path::new("assets/flow.svg")).is_ok());
    assert!(tree.get_path(Path::new("assets/diagram.svg")).is_err());
    let index = repo
        .find_blob(tree.get_path(Path::new("index.md")).unwrap().id())
        .unwrap();
    assert_eq!(index.content(), b"![[flow.svg]]\n");
}
