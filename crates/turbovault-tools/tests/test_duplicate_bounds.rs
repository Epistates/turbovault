//! `find_duplicates` keeps the closest candidate pairs, not every pair.
//!
//! Every pair of notes within the threshold was collected before the limit
//! was looked at: in a vault of alike notes that is every pair, 24 bytes
//! each, so 4,000 copies of a meeting template held 190 MB for one call.
//! The search keeps the closest pairs, a bounded number per worker.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::{DuplicateTools, SimilarityEngine};
use turbovault_vault::VaultManager;

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: defers to the system allocator; the counters are bookkeeping only.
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
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            let grown = new_size - layout.size();
            let live = LIVE.fetch_add(grown, Ordering::Relaxed) + grown;
            PEAK.fetch_max(live, Ordering::Relaxed);
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// `notes` copies of one note, and as many notes unlike it and each other.
/// The others give the copies' words weight: TF-IDF weighs a word every
/// note has at nothing, so copies alone are alike in nothing it measures.
async fn alike_vault(notes: usize) -> (TempDir, Arc<VaultManager>) {
    let dir = TempDir::new().unwrap();
    for i in 0..notes {
        std::fs::write(
            dir.path().join(format!("n{i}.md")),
            "# Meeting notes\n\nSame text in every copy.\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(format!("other{i}.md")),
            format!("# Topic {i}\n\nword{i} detail{i} remark{i}\n"),
        )
        .unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config.vaults = vec![VaultConfig::builder("v", dir.path()).build().unwrap()];
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (dir, manager)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn alike_notes_cost_bounded_memory() {
    let (_dir, manager) = alike_vault(4_000).await;
    let tools = DuplicateTools::new(Arc::clone(&manager));
    let engine = SimilarityEngine::new(Arc::clone(&manager)).await.unwrap();

    for threshold in [0.8, 0.0, -1.0] {
        let before = LIVE.load(Ordering::Relaxed);
        PEAK.store(before, Ordering::Relaxed);
        let groups = tools.find_duplicates_with(&engine, threshold, 20);
        let peak = PEAK.load(Ordering::Relaxed).saturating_sub(before);
        assert_eq!(groups.len(), 20, "threshold {threshold}");
        // Eight million pairs were 190 MB. The closest twenty thousand, in
        // one heap per worker while they are found, are far less.
        assert!(
            peak < 32 * 1024 * 1024,
            "threshold {threshold}: peak heap {} MiB",
            peak >> 20
        );
    }
}

#[tokio::test]
async fn the_closest_pairs_still_come_first() {
    let dir = TempDir::new().unwrap();
    let base = "# Plan\n\nalpha beta gamma delta epsilon zeta eta theta iota kappa\n";
    std::fs::write(dir.path().join("a.md"), base).unwrap();
    std::fs::write(dir.path().join("b.md"), base).unwrap();
    std::fs::write(
        dir.path().join("c.md"),
        "# Other\n\nlambda mu nu xi omicron pi rho sigma tau upsilon\n",
    )
    .unwrap();
    let mut config = ConfigProfile::Development.create_config();
    config.vaults = vec![VaultConfig::builder("v", dir.path()).build().unwrap()];
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    let engine = SimilarityEngine::new(Arc::clone(&manager)).await.unwrap();
    let groups = DuplicateTools::new(manager).find_duplicates_with(&engine, 0.9, 20);
    assert_eq!(groups.len(), 1, "{groups:?}");
    let paths: Vec<&str> = groups[0]
        .notes
        .iter()
        .map(|note| note.path.as_str())
        .collect();
    assert_eq!(paths, ["a.md", "b.md"]);
}
