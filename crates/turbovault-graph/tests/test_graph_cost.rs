//! What the link graph costs grows with the vault, not with the square of
//! anything in it.
//!
//! The graph is built when a vault opens, so a shape of vault that costs the
//! square of its size stalls or exhausts the server every time it starts.
//! Each case below did: a note's index entries grew with the square of its
//! folder depth, a bare link to a shared name looked through every note of
//! that name, and a broken link's suggestions listed every same-named note
//! once per character of the target.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use turbovault_core::{FileMetadata, Link, LinkType, SourcePosition, VaultFile};
use turbovault_graph::{HealthAnalyzer, LinkGraph, MAX_LINK_PATH_PARTS};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: defers to the system allocator; the counters are bookkeeping only.
// `realloc` is the default (alloc, copy, dealloc), so growth is counted too.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The counters are the whole process's, so the tests take turns.
static MEASURING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Generous for a debug build on a busy machine; each case took far longer.
const BOUND: Duration = Duration::from_secs(5);

fn note(path: &str, links: &[&str]) -> VaultFile {
    let path = PathBuf::from(path);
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
            target: target.to_string(),
            display_text: None,
            position: SourcePosition::new(1, 1, i * 10, 9),
            resolved_target: None,
            is_valid: true,
        })
        .collect();
    file
}

#[test]
fn a_deep_note_costs_memory_in_proportion_to_its_path() {
    let _turn = MEASURING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // 500 one-letter folders: about the longest path macOS allows.
    let folder = format!("/vault{}", "/a".repeat(500));
    let before = LIVE.load(Ordering::Relaxed);
    let mut graph = LinkGraph::with_root("/vault");
    for i in 0..100 {
        graph
            .add_file(&note(&format!("{folder}/n{i}.md"), &[]))
            .unwrap();
    }
    let per_note = LIVE.load(Ordering::Relaxed).saturating_sub(before) / 100;
    // Indexing every trailing path held over 5 MiB a note here.
    assert!(per_note < 64 * 1024, "{per_note} bytes a note");
    drop(graph);
}

#[test]
fn a_link_still_names_a_deep_note_by_its_path_or_its_last_folders() {
    let _turn = MEASURING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let deep: Vec<String> = (0..40).map(|i| format!("f{i}")).collect();
    let path = format!("/vault/{}/Note.md", deep.join("/"));
    let mut graph = LinkGraph::with_root("/vault");
    graph.add_file(&note(&path, &[])).unwrap();

    let whole = format!("{}/Note", deep.join("/"));
    let last_folders = format!("{}/Note", deep[40 - (MAX_LINK_PATH_PARTS - 1)..].join("/"));
    let too_many = format!("{}/Note", deep[1..].join("/"));
    assert_eq!(graph.resolve(&whole), Some(&PathBuf::from(&path)));
    assert_eq!(graph.resolve(&last_folders), Some(&PathBuf::from(&path)));
    assert_eq!(graph.resolve(&too_many), None);
}

/// How long linking a note of 20,000 links to `[[index]]` takes when
/// `same_named` notes are called `index.md`, and where the links went.
fn link_to_a_shared_name(same_named: usize) -> (Duration, Vec<PathBuf>) {
    let mut graph = LinkGraph::with_root("/vault");
    for i in 0..same_named {
        graph
            .add_file(&note(&format!("/vault/f{i}/index.md"), &[]))
            .unwrap();
    }
    // Added last, and still preferred: first by path of those as deep.
    graph.add_file(&note("/vault/a/index.md", &[])).unwrap();
    let hub = note("/vault/hub.md", &vec!["index"; 20_000]);
    graph.add_file(&hub).unwrap();

    let started = Instant::now();
    graph.update_links(&hub).unwrap();
    let took = started.elapsed();
    let targets = graph
        .forward_links(&PathBuf::from("/vault/hub.md"))
        .unwrap()
        .into_iter()
        .map(|(target, _)| target)
        .collect();
    (took, targets)
}

#[test]
fn links_to_a_name_thousands_of_notes_share_resolve_in_one_step() {
    let _turn = MEASURING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (few, targets) = link_to_a_shared_name(500);
    assert_eq!(targets, [PathBuf::from("/vault/a/index.md")]);
    let (many, targets) = link_to_a_shared_name(16_000);
    assert_eq!(targets, [PathBuf::from("/vault/a/index.md")]);
    // Looking through every note of the name made this about 30 times
    // slower, and over a minute.
    assert!(
        many < few * 4 + Duration::from_millis(100),
        "{many:?} with 16,000 notes of the name, {few:?} with 500"
    );
}

#[test]
fn of_same_named_notes_in_as_many_folders_the_first_by_path_wins() {
    let _turn = MEASURING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut graph = LinkGraph::with_root("/vault");
    for folder in ["c", "a", "b"] {
        graph
            .add_file(&note(&format!("/vault/{folder}/Note.md"), &[]))
            .unwrap();
    }
    assert_eq!(
        graph.resolve("Note"),
        Some(&PathBuf::from("/vault/a/Note.md"))
    );
    graph
        .remove_file(&PathBuf::from("/vault/a/Note.md"))
        .unwrap();
    assert_eq!(
        graph.resolve("Note"),
        Some(&PathBuf::from("/vault/b/Note.md"))
    );
}

#[test]
fn a_long_broken_link_over_a_shared_name_is_suggested_for_quickly() {
    let _turn = MEASURING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut graph = LinkGraph::with_root("/vault");
    let notes: Vec<VaultFile> = (0..2_000)
        .map(|i| note(&format!("/vault/f{i}/a.md"), &[]))
        .collect();
    let target = "a".repeat(20_000);
    let hub = note("/vault/hub.md", &[target.as_str()]);
    for file in notes.iter().chain(std::iter::once(&hub)) {
        graph.add_file(file).unwrap();
    }
    for file in notes.iter().chain(std::iter::once(&hub)) {
        graph.update_links(file).unwrap();
    }

    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let started = Instant::now();
    let broken = HealthAnalyzer::new(&graph).broken_links().unwrap();
    let took = started.elapsed();
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(before);

    assert!(took < BOUND, "{took:?}");
    // The list of every match was 320 MiB here.
    assert!(peak < 16 * 1024 * 1024, "peak heap {peak} bytes");
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].suggestions, vec!["a"; 5]);
}
