//! Lazy GSU (Graph + Search Update) queue + apply (GWS.14).
//!
//! When the git substrate commits, its `CommitHook` pushes the new commit's
//! oid onto a per-vault [`ReindexQueue`]. The actual index work is deferred:
//! [`VaultManager`]'s background drainer (spawned by
//! `VaultManager::ensure_reindex_started`) and/or a "flush before relevant
//! query" call (`VaultManager::flush_reindex`) processes the queue, asking the
//! substrate for each commit's `(path, present)` diff and re-running the
//! parser → link-graph delta.
//!
//! The derived search/similarity indexes are NOT touched here. `VaultManager`
//! fires its change-listener with the collapsed `(path, present)` set after
//! each drain pass; the server-registered listener feeds those engines
//! (design R2 keeps them ABOVE the vault layer — the manager only invokes the
//! callback).
//!
//! Coherence guarantees this layer provides:
//! - Within one process, after a successful commit + drain, the link graph
//!   reflects every committed change.
//! - The drainer is idempotent (replaying a commit is a no-op modulo the
//!   timing of working-tree reads).
//! - Out-of-band changes (manual `git pull`, another process committing) are
//!   captured only via the HEAD-ref listener ([`watch_ref_changes`]); a direct
//!   working-tree edit that never advances HEAD is not seen (architecture
//!   §8.4, unchanged limitation).

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use turbovault_core::prelude::*;
use turbovault_git::{Oid, VaultRepo};

use crate::VaultManager;

/// Where a queued commit came from.
///
/// The distinction matters to the change feed, not to reindexing: a commit
/// this process made was already reported at the write site with full
/// provenance, so re-reporting it from the drain path would double-publish it.
/// A commit the ref listener noticed has no such report and is the only kind
/// the drain path should announce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitOrigin {
    /// Committed by this process through the write substrate.
    Local,
    /// Observed on the ref after the fact — another process, a `git pull`, a
    /// manual commit.
    External,
}

/// One queued commit awaiting reindex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingCommit {
    /// The commit to apply.
    pub oid: Oid,
    /// How this process learned about it.
    pub origin: CommitOrigin,
}

/// Per-vault queue of commits awaiting graph/search reindex.
///
/// Thread-safety: std `Mutex` (not tokio) — the critical sections are
/// pure data manipulation, microseconds long; no `await` inside.
///
/// `notify` is woken on every push so a background drainer (GWS.14a)
/// can react immediately instead of polling. Idle pollers can ignore it.
#[derive(Debug, Default)]
pub struct ReindexQueue {
    pending: Mutex<VecDeque<PendingCommit>>,
    /// Most recent commit fully applied to the derived indexes.
    /// `None` = nothing reindexed yet.
    cursor: Mutex<Option<Oid>>,
    /// Woken on every `push`. Background drainers (GWS.14a) await this to
    /// drain promptly without burning CPU on a tight poll loop. Flush-on-
    /// query callers don't need to await it (they just call `drain_through`
    /// directly).
    notify: Notify,
    /// Serializes whole flush passes (turbovault-9zr). Both the background
    /// drainer and a read-path flush drain + apply this queue; each pops
    /// commits BEFORE applying them to the derived indexes, so without this
    /// lock a concurrent flush could observe `pending_count() == 0` while the
    /// other flush has popped a commit but not yet applied it — and then read
    /// a stale graph. Held across an entire drain+apply pass.
    flush_lock: tokio::sync::Mutex<()>,
    /// Commits this process made, until the HEAD watcher has seen them go
    /// by. The watcher sees every move of HEAD, including the ones the
    /// commit hook already queued as [`CommitOrigin::Local`]; without this
    /// it queued them a second time as [`CommitOrigin::External`], and the
    /// change feed announced TurboVault's own writes as somebody else's.
    own: Mutex<OwnCommits>,
}

/// The most recent commits this process made, oldest first, bounded so a
/// vault whose watcher never runs can't grow it without end.
#[derive(Debug, Default)]
struct OwnCommits {
    order: VecDeque<Oid>,
    set: HashSet<Oid>,
}

impl OwnCommits {
    /// How many of this process's commits are remembered. The watcher polls
    /// every few seconds, so this only has to outlast one poll's writes.
    const LIMIT: usize = 4096;

    fn insert(&mut self, oid: Oid) {
        if self.set.insert(oid) {
            self.order.push_back(oid);
            if self.order.len() > Self::LIMIT
                && let Some(oldest) = self.order.pop_front()
            {
                self.set.remove(&oldest);
            }
        }
    }

    /// Whether `oid` was made here, forgetting it if so: each commit goes
    /// by the watcher once.
    fn take(&mut self, oid: Oid) -> bool {
        if self.set.remove(&oid) {
            self.order.retain(|other| *other != oid);
            true
        } else {
            false
        }
    }
}

impl ReindexQueue {
    /// Construct an empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue a commit. Called from the substrate's [`turbovault_git::CommitHook`].
    /// Wakes any background drainer (GWS.14a) currently parked on `notify`.
    pub fn push(&self, commit: Oid) {
        self.own
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(commit);
        self.push_with_origin(commit, CommitOrigin::Local);
    }

    /// Enqueue a commit the HEAD watcher saw arrive, unless this process
    /// made it and [`Self::push`] already queued it. Returns whether it was
    /// queued.
    pub fn push_observed(&self, commit: Oid) -> bool {
        if self
            .own
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take(commit)
        {
            return false;
        }
        self.push_external(commit);
        true
    }

    /// Enqueue a commit this process did not make, seen by the HEAD-ref
    /// listener. Distinguished from [`Self::push`] so the change feed can
    /// announce it without double-reporting our own writes.
    pub fn push_external(&self, commit: Oid) {
        self.push_with_origin(commit, CommitOrigin::External);
    }

    fn push_with_origin(&self, oid: Oid, origin: CommitOrigin) {
        self.pending
            .lock()
            .unwrap()
            .push_back(PendingCommit { oid, origin });
        self.notify.notify_one();
    }

    /// Borrow the per-queue notifier. The background drainer awaits
    /// `notify.notified()` between drain passes; flush-on-query callers
    /// don't need it.
    pub fn notify(&self) -> &Notify {
        &self.notify
    }

    /// Acquire the flush serialization lock (turbovault-9zr). A whole flush
    /// pass (pop + apply) must hold this so two flushers — the background
    /// drainer and a read-path flush — cannot interleave the pop-before-apply
    /// window and let a reader observe a half-drained graph.
    pub async fn lock_flush(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.flush_lock.lock().await
    }

    /// Number of commits awaiting reindex. Snapshot; may change immediately
    /// after the read in concurrent contexts.
    pub fn pending_count(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Most recent commit applied to the derived indexes. `None` until the
    /// drainer applies the first commit.
    pub fn cursor(&self) -> Option<Oid> {
        *self
            .cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Pop the next pending commit. Returns `None` when the queue is empty.
    pub fn pop_front(&self) -> Option<PendingCommit> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
    }

    /// Record that `commit` has been applied to the derived indexes.
    pub fn advance_cursor(&self, commit: Oid) {
        *self
            .cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(commit);
    }

    /// Drain ALL pending commits through the link graph, advancing the cursor
    /// as each one lands. Returns the concatenated `(path, present)` sets the
    /// applied commits touched, so the manager's drainer can feed its
    /// change-listener (design R7).
    ///
    /// Errors from any single commit's diff/parse are logged and SKIPPED —
    /// a malformed file or a transient libgit2 error should NOT brick the
    /// drainer for subsequent commits. The cursor still advances for the
    /// failing commit so the queue keeps draining.
    pub async fn drain_through(
        &self,
        repo: &VaultRepo,
        manager: &Arc<VaultManager>,
    ) -> Result<Vec<(String, bool, CommitOrigin)>> {
        // turbovault-9zr: hold the flush lock for the whole pass so this drain
        // can't interleave with a concurrent read-path flush (which also pops
        // before applying).
        let _flush_guard = self.lock_flush().await;
        let mut changed: Vec<(String, bool, CommitOrigin)> = Vec::new();
        while let Some(pending) = self.pop_front() {
            let commit = pending.oid;
            let parent = match repo.git_commit_first_parent(commit) {
                Ok(parent) => parent,
                Err(e) => {
                    // tlx.1: the commit is already popped. A first-parent
                    // lookup failure (e.g. the ref-watcher enqueued an oid that
                    // is no longer reachable after a GC / non-ff ref move) must
                    // NOT propagate — that would lose this work item AND brick
                    // every commit still queued behind it. Log, advance the
                    // cursor, keep draining — exactly like the apply_commit_diff
                    // error path below.
                    tracing::warn!(
                        "reindex: skipping commit {} after first-parent lookup error: {}",
                        commit,
                        e
                    );
                    self.advance_cursor(commit);
                    continue;
                }
            };
            match apply_commit_diff(repo, parent, commit, manager).await {
                Ok(applied) => changed.extend(
                    applied
                        .into_iter()
                        .map(|(path, present)| (path, present, pending.origin)),
                ),
                Err(e) => tracing::warn!("reindex: skipping commit {} after error: {}", commit, e),
            }
            self.advance_cursor(commit);
        }
        Ok(changed)
    }
}

// `git_commit_first_parent` lives on VaultRepo — we add it as a thin helper
// rather than calling `git2` directly here (preserves the rule that the
// substrate is the only crate that talks to libgit2).

/// turbovault-bou / architecture §8.4 + §8.5: HEAD-ref polling listener.
///
/// Detects **out-of-band git ref advances** — a `git pull`, `git checkout`,
/// a bare `git commit` by another process, or a sibling turbovault
/// instance writing through its own substrate — and pushes the new HEAD
/// oid onto the per-vault [`ReindexQueue`] so the next drain absorbs the
/// change. Without this listener, a multi-instance dogfood setup silently
/// desyncs the in-memory link graph from disk for every commit the other
/// instance lands.
///
/// **Does NOT detect uncommitted working-tree edits.** A direct Obsidian
/// edit (or a CC `Edit` outside MCP) changes bytes on disk without
/// advancing HEAD; the polling listener can't see it. The freshness gate
/// (`VaultManager::ensure_fresh`) is what picks those up.
///
/// Initial HEAD is snapshotted at startup, so the listener won't re-push
/// commits that landed before it started. A commit this process made is
/// already queued by the commit hook, and is skipped here
/// ([`ReindexQueue::push_observed`]), so it is never announced as an outside
/// change.
///
/// Runs forever; cancellation is via task abort — the owner stores the
/// `JoinHandle` and calls `abort()` on drop (`VaultManager` aborts it in its
/// `Drop`).
pub async fn watch_ref_changes(
    vault_path: std::path::PathBuf,
    queue: Arc<ReindexQueue>,
    interval: std::time::Duration,
) {
    let mut last_oid = read_head_oid(&vault_path).await;
    loop {
        tokio::time::sleep(interval).await;
        let current = read_head_oid(&vault_path).await;
        if current != last_oid
            && let Some(new) = current
        {
            for oid in first_parent_range_or_tip(&vault_path, last_oid, new).await {
                queue.push_observed(oid);
            }
            last_oid = Some(new);
        }
    }
}

/// Resolve the first-parent range `(stop, tip]` (oldest-first) via libgit2 in
/// `spawn_blocking` (the `VaultRepo` handle is `!Sync`). Falls back to `[tip]`
/// on a non-ff move, an error, or an empty range — the same best-effort
/// tip-only behavior the listener had before tlx.5.
async fn first_parent_range_or_tip(
    vault_path: &std::path::Path,
    stop: Option<Oid>,
    tip: Oid,
) -> Vec<Oid> {
    let path = vault_path.to_path_buf();
    let range = tokio::task::spawn_blocking(move || {
        let repo = VaultRepo::open(&path).ok()?;
        repo.first_parent_range(stop, tip).ok().flatten()
    })
    .await
    .ok()
    .flatten();
    range.filter(|r| !r.is_empty()).unwrap_or_else(|| vec![tip])
}

/// Read HEAD's oid via libgit2 inside `spawn_blocking` (libgit2 is
/// `!Sync`). Returns `None` for unborn branches or any error opening the
/// repo (transient errors are skipped — the next poll retries).
///
/// Read under the repository's commit lock, so a write of this process is
/// seen either before its ref moves or after its commit hook has queued it,
/// never in between, where it would pass for an outside commit.
async fn read_head_oid(vault_path: &std::path::Path) -> Option<Oid> {
    let path = vault_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let repo = VaultRepo::open(&path).ok()?;
        // A lock that can't be taken (a read-only repository) still leaves
        // HEAD readable.
        repo.with_commit_lock(|| Ok(repo.head_oid()))
            .unwrap_or_else(|_| repo.head_oid())
    })
    .await
    .ok()
    .flatten()
}

/// Apply one commit's diff to the link graph and return the `(path, present)`
/// set it processed. Reads the working tree for changed/added paths
/// (working-tree == HEAD invariant) and removes deleted paths from the graph.
///
/// **Does NOT touch the search/similarity indexes.** `VaultManager` fires its
/// change-listener with the returned set after the drain pass, and the
/// server-side listener updates those engines (design R2).
pub async fn apply_commit_diff(
    repo: &VaultRepo,
    parent: Option<Oid>,
    commit: Oid,
    manager: &Arc<VaultManager>,
) -> Result<Vec<(String, bool)>> {
    let changes = repo
        .diff_path_statuses(parent, commit)
        .map_err(|e| Error::other(format!("git diff failed: {}", e)))?;

    let vault_root = manager.vault_path().clone();
    let graph_handle = manager.graph_handle();

    for (rel_path, present_in_commit) in &changes {
        let full_path = vault_root.join(rel_path);

        if *present_in_commit {
            if !turbovault_core::is_note(&full_path) {
                continue;
            }
            // Re-parse from the working tree (which is HEAD post-materialize).
            // Then remove + add to clear stale edges from a prior version.
            match manager.parse_file(std::path::Path::new(rel_path)).await {
                Ok(vault_file) => {
                    let mut graph = graph_handle.write().await;
                    // remove_file is a no-op if the path is unknown — safe.
                    let _ = graph.remove_file(&full_path);
                    if let Err(e) = graph.add_file(&vault_file) {
                        tracing::warn!("reindex add_file({}) failed: {}", rel_path, e);
                    }
                    if let Err(e) = graph.update_links(&vault_file) {
                        tracing::warn!("reindex update_links({}) failed: {}", rel_path, e);
                    }
                }
                Err(e) => {
                    // Likely "file missing" because a LATER queued commit
                    // already deleted it. That commit's drain will do the
                    // graph remove. Log + skip.
                    tracing::debug!("reindex skipping {} (parse failed: {})", rel_path, e);
                }
            }
        } else {
            let mut graph = graph_handle.write().await;
            let _ = graph.remove_file(&full_path);
        }
    }
    // After the graph holds the commit, so a cache keyed on the generation
    // cannot pair the new number with the old graph.
    manager.advance_generation();
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path as StdPath;
    use tempfile::TempDir;
    use turbovault_core::ChangePlan;
    use turbovault_core::config::{ServerConfig, VaultConfig};
    use turbovault_git::CommitLocks;

    fn init_repo(dir: &StdPath) {
        let mut opts = git2::RepositoryInitOptions::new();
        opts.initial_head("main").unwrap();
        git2::Repository::init_opts(dir, &opts).unwrap();
    }

    fn test_server_config(vault_dir: &StdPath) -> ServerConfig {
        let mut cfg = ServerConfig::new();
        cfg.vaults
            .push(VaultConfig::builder("r", vault_dir).build().unwrap());
        cfg
    }

    fn setup() -> (TempDir, Arc<VaultManager>, VaultRepo, Arc<ReindexQueue>) {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        let manager = Arc::new(VaultManager::new(test_server_config(tmp.path())).unwrap());
        let queue = Arc::new(ReindexQueue::new());
        let queue_clone = Arc::clone(&queue);
        let hook: turbovault_git::CommitHook =
            Arc::new(move |_parent, commit| queue_clone.push(commit));
        let repo =
            VaultRepo::open_with_locks_and_hook(tmp.path(), Arc::new(CommitLocks::new()), hook)
                .unwrap();
        (tmp, manager, repo, queue)
    }

    #[test]
    fn queue_starts_empty_and_no_cursor() {
        let q = ReindexQueue::new();
        assert_eq!(q.pending_count(), 0);
        assert_eq!(q.cursor(), None);
        assert_eq!(q.pop_front().map(|c| c.oid), None);
    }

    #[test]
    fn push_and_pop_are_fifo() {
        let q = ReindexQueue::new();
        let a = Oid::from_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let b = Oid::from_str("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        q.push(a);
        q.push(b);
        assert_eq!(q.pending_count(), 2);
        assert_eq!(q.pop_front().map(|c| c.oid), Some(a));
        assert_eq!(q.pop_front().map(|c| c.oid), Some(b));
        assert_eq!(q.pop_front().map(|c| c.oid), None);
    }

    /// The HEAD watcher queues a commit this process made only once, from
    /// the commit hook, and never as an outside one.
    #[test]
    fn an_observed_commit_of_our_own_is_not_queued_again() {
        let q = ReindexQueue::new();
        let ours = Oid::from_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let theirs = Oid::from_str("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        q.push(ours);
        assert!(!q.push_observed(ours));
        assert!(q.push_observed(theirs));
        let queued: Vec<_> = std::iter::from_fn(|| q.pop_front()).collect();
        assert_eq!(
            queued,
            [
                PendingCommit {
                    oid: ours,
                    origin: CommitOrigin::Local
                },
                PendingCommit {
                    oid: theirs,
                    origin: CommitOrigin::External
                },
            ]
        );
        // Seen once, it is forgotten: the same id moving HEAD again later
        // (a reset back to it) is an outside move.
        assert!(q.push_observed(ours));
    }

    #[test]
    fn advance_cursor_records_last_applied() {
        let q = ReindexQueue::new();
        let c = Oid::from_str("cccccccccccccccccccccccccccccccccccccccc").unwrap();
        q.advance_cursor(c);
        assert_eq!(q.cursor(), Some(c));
    }

    #[tokio::test]
    async fn drain_applies_initial_commit_into_link_graph() {
        let (_tmp, manager, repo, queue) = setup();

        // Substrate write fires the hook, which enqueues.
        repo.commit_changeset(&ChangePlan::new("c").create("hub.md", "# Hub\n\nsee [[other]]"))
            .unwrap();
        assert_eq!(queue.pending_count(), 1);

        let changed = queue.drain_through(&repo, &manager).await.unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(queue.pending_count(), 0);

        // Graph now knows about hub.md (added) and tracks the unresolved link.
        let lg = manager.graph_handle();
        let graph = lg.read().await;
        assert_eq!(graph.node_count(), 1, "hub.md added to graph");
        assert!(
            graph.unresolved_link_count() > 0,
            "the [[other]] wikilink is recorded as unresolved"
        );
    }

    #[tokio::test]
    async fn drain_removes_deleted_files_from_graph() {
        let (_tmp, manager, repo, queue) = setup();

        repo.commit_changeset(&ChangePlan::new("c").create("ghost.md", "# Ghost"))
            .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();
        assert_eq!(manager.graph_handle().read().await.node_count(), 1);

        let ghost_blob = VaultRepo::blob_oid_of(b"# Ghost").unwrap();
        repo.commit_changeset(&ChangePlan::new("d").delete("ghost.md", ghost_blob.to_string()))
            .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();
        assert_eq!(
            manager.graph_handle().read().await.node_count(),
            0,
            "ghost.md removed after delete commit"
        );
    }

    #[tokio::test]
    async fn drain_through_handles_multi_commit_burst_in_order() {
        let (_tmp, manager, repo, queue) = setup();

        repo.commit_changeset(&ChangePlan::new("c1").create("a.md", "A"))
            .unwrap();
        repo.commit_changeset(&ChangePlan::new("c2").create("b.md", "B"))
            .unwrap();
        repo.commit_changeset(&ChangePlan::new("c3").create("c.md", "C"))
            .unwrap();
        assert_eq!(queue.pending_count(), 3);

        let changed = queue.drain_through(&repo, &manager).await.unwrap();
        assert_eq!(changed.len(), 3);
        assert_eq!(manager.graph_handle().read().await.node_count(), 3);
    }

    /// tlx.1: a commit oid the ref-watcher enqueued may no longer be reachable
    /// (GC'd / non-ff ref move), so its first-parent lookup fails. The drain
    /// must SKIP it — log, advance the cursor, keep going — not propagate the
    /// error and lose both that work item and every commit queued behind it.
    #[tokio::test]
    async fn drain_skips_commit_with_failed_first_parent_lookup() {
        let (_tmp, manager, repo, queue) = setup();

        // A bogus (unreachable) oid AHEAD of a real commit in the queue.
        let bogus = Oid::from_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        queue.push(bogus);
        let real = repo
            .commit_changeset(&ChangePlan::new("c").create("a.md", "A"))
            .unwrap();
        assert_eq!(queue.pending_count(), 2, "[bogus, real] queued");

        // Before tlx.1 this returned Err and the real commit never applied.
        // The bogus commit contributes no changes (its diff is skipped); only
        // the real commit's single change lands in the returned set.
        let changed = queue.drain_through(&repo, &manager).await.unwrap();
        assert_eq!(
            changed.len(),
            1,
            "only the real commit contributes a change; the bogus one is skipped"
        );
        assert_eq!(queue.pending_count(), 0);
        assert_eq!(
            manager.graph_handle().read().await.node_count(),
            1,
            "the real commit applied despite the bogus one ahead of it"
        );
        assert_eq!(
            queue.cursor(),
            Some(real.commit),
            "the cursor advanced past the bogus commit to the real one"
        );
    }

    /// turbovault-9zr: a single commit that adds a file AND a file linking to it
    /// (batch_execute / move shape) must produce a resolved edge after drain.
    #[tokio::test]
    async fn drain_resolves_intra_commit_link_in_one_commit() {
        let (_tmp, manager, repo, queue) = setup();

        repo.commit_changeset(
            &ChangePlan::new("batch")
                .create("one.md", "# One\n\nlinks [[two]]\n")
                .create("two.md", "# Two\n"),
        )
        .unwrap();
        assert_eq!(queue.pending_count(), 1, "one commit for the whole batch");

        queue.drain_through(&repo, &manager).await.unwrap();

        let lg = manager.graph_handle();
        let graph = lg.read().await;
        assert_eq!(graph.node_count(), 2, "both files in the graph");
        assert_eq!(
            graph.unresolved_link_count(),
            0,
            "[[two]] should resolve once both files land in one commit"
        );
        // edge_count is key-agnostic (nodes are keyed by absolute path).
        assert_eq!(graph.edge_count(), 1, "one.md -> two.md edge should exist");
    }

    /// turbovault-78w (TV-002 fail-case 1): a linker authored BEFORE its target
    /// in a SEPARATE commit must end with a resolved backlink edge once the
    /// target lands and drains — the 9zr promotion must fire across commits,
    /// not just intra-commit. This is what move_note's graph resolution relies
    /// on (an inbound link that was unresolved at author time must be a real
    /// edge by move time).
    #[tokio::test]
    async fn drain_promotes_link_authored_before_target_across_commits() {
        let (_tmp, manager, repo, queue) = setup();

        // Commit 1: linker references [[target]] — target does not exist yet.
        repo.commit_changeset(&ChangePlan::new("c1").create("linker.md", "see [[target]]\n"))
            .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();
        {
            let lg = manager.graph_handle();
            let graph = lg.read().await;
            assert_eq!(
                graph.unresolved_link_count(),
                1,
                "[[target]] parked unresolved while target absent"
            );
            assert_eq!(graph.edge_count(), 0);
        }

        // Commit 2: target.md created in a SEPARATE commit.
        repo.commit_changeset(&ChangePlan::new("c2").create("target.md", "# Target\n"))
            .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();

        let lg = manager.graph_handle();
        let graph = lg.read().await;
        assert_eq!(graph.node_count(), 2, "both files in the graph");
        assert_eq!(
            graph.unresolved_link_count(),
            0,
            "link promoted once target landed in a later commit"
        );
        assert_eq!(
            graph.edge_count(),
            1,
            "linker -> target edge after promotion"
        );
        let bl = graph
            .backlinks(&manager.vault_path().join("target.md"))
            .unwrap();
        assert_eq!(bl.len(), 1, "backlinks(target) must see the linker");
    }

    /// turbovault-78w (TV-002 fail-case 2): after a move (delete old + add new
    /// + rewrite the linker) drains, the graph must reflect the new path —
    /// backlinks(renamed) sees the linker, forward_links(linker) sees renamed,
    /// the old node is gone.
    #[tokio::test]
    async fn drain_move_keeps_backlinks_coherent() {
        let (_tmp, manager, repo, queue) = setup();

        // Establish a resolved linker -> target edge.
        repo.commit_changeset(
            &ChangePlan::new("c1")
                .create("linker.md", "see [[target]]\n")
                .create("target.md", "# T\n"),
        )
        .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();
        assert_eq!(
            manager.graph_handle().read().await.edge_count(),
            1,
            "precondition: linker -> target edge exists"
        );

        // Move target.md -> target-renamed.md and rewrite the linker, one commit
        // (the move_file_with_link_updates shape).
        repo.commit_changeset(
            &ChangePlan::new("move")
                .remove("target.md")
                .upsert("target-renamed.md", b"# T\n".to_vec())
                .upsert("linker.md", b"see [[target-renamed]]\n".to_vec()),
        )
        .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();

        let lg = manager.graph_handle();
        let graph = lg.read().await;
        assert_eq!(graph.node_count(), 2, "linker + renamed target");
        assert_eq!(graph.edge_count(), 1, "linker -> renamed edge");
        let bl = graph
            .backlinks(&manager.vault_path().join("target-renamed.md"))
            .unwrap();
        assert_eq!(bl.len(), 1, "backlinks(renamed) sees the linker");
        let fl = graph
            .forward_links(&manager.vault_path().join("linker.md"))
            .unwrap();
        assert_eq!(fl.len(), 1, "forward_links(linker) sees renamed");
        let old = graph
            .backlinks(&manager.vault_path().join("target.md"))
            .unwrap();
        assert!(old.is_empty(), "old target node gone");
    }

    #[tokio::test]
    async fn drain_advances_cursor_to_latest_applied_commit() {
        let (_tmp, manager, repo, queue) = setup();
        let r1 = repo
            .commit_changeset(&ChangePlan::new("c").create("a.md", "A"))
            .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();
        assert_eq!(queue.cursor(), Some(r1.commit));
    }

    // -------- GWS.14a: background drainer wiring --------

    #[tokio::test]
    async fn push_wakes_notify_so_background_drainer_does_not_poll() {
        // Smoke test the notify path on ReindexQueue. A real drainer is
        // started by VaultManager::ensure_reindex_started; here we verify a
        // parked notified() future fires immediately when push() runs.
        let q = Arc::new(ReindexQueue::new());
        let q2 = Arc::clone(&q);
        let woken = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let woken_clone = Arc::clone(&woken);
        let waiter = tokio::spawn(async move {
            let notified = q2.notify().notified();
            tokio::pin!(notified);
            tokio::time::timeout(std::time::Duration::from_secs(2), &mut notified)
                .await
                .expect("notify should fire before timeout");
            woken_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        // Yield so the waiter has a chance to park BEFORE we push.
        tokio::task::yield_now().await;
        let oid = Oid::from_str("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee").unwrap();
        q.push(oid);
        waiter.await.unwrap();
        assert!(woken.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn apply_commit_diff_modify_clears_stale_links_then_adds_new() {
        let (_tmp, manager, repo, queue) = setup();

        // v1 links to "alpha"
        repo.commit_changeset(&ChangePlan::new("c").create("n.md", "see [[alpha]]"))
            .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();
        let unresolved_after_v1 = manager.graph_handle().read().await.unresolved_link_count();
        assert!(unresolved_after_v1 >= 1);

        // v2 replaces link target with "beta"
        let v1_blob = VaultRepo::blob_oid_of(b"see [[alpha]]").unwrap();
        repo.commit_changeset(&ChangePlan::new("u").update(
            "n.md",
            "see [[beta]]",
            v1_blob.to_string(),
        ))
        .unwrap();
        queue.drain_through(&repo, &manager).await.unwrap();

        // turbovault-34p: assert the modify actually CLEARED the stale [[alpha]]
        // link and recorded [[beta]] — the original test asserted only
        // node_count and would have passed even if the modify reindex did
        // nothing at all.
        let lg = manager.graph_handle();
        let graph = lg.read().await;
        assert_eq!(graph.node_count(), 1);
        let n_path = manager.vault_path().join("n.md");
        let targets: Vec<String> = graph
            .all_unresolved_links()
            .get(&n_path)
            .map(|links| links.iter().map(|l| l.target.clone()).collect())
            .unwrap_or_default();
        assert!(
            targets.iter().any(|t| t == "beta"),
            "[[beta]] must be recorded after the modify: {targets:?}"
        );
        assert!(
            !targets.iter().any(|t| t == "alpha"),
            "stale [[alpha]] must be cleared after the modify: {targets:?}"
        );
    }

    // -------- turbovault-bou: HEAD-ref polling listener --------

    /// Create a commit using bare git2, bypassing the substrate. Simulates
    /// an out-of-band ref advance (manual `git pull`, another process
    /// committing). Returns the new commit's oid.
    fn make_external_commit(repo_path: &StdPath, file_name: &str, content: &str) -> Oid {
        let repo = git2::Repository::open(repo_path).unwrap();
        std::fs::write(repo_path.join(file_name), content).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(StdPath::new(file_name)).unwrap();
        let tree_oid = index.write_tree().unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(tree_oid).unwrap();
        let sig = git2::Signature::now("Ext", "ext@example").unwrap();
        let parent = repo
            .head()
            .ok()
            .and_then(|h| h.target())
            .and_then(|oid| repo.find_commit(oid).ok());
        match parent {
            Some(parent) => repo
                .commit(Some("HEAD"), &sig, &sig, content, &tree, &[&parent])
                .unwrap(),
            None => repo
                .commit(Some("HEAD"), &sig, &sig, content, &tree, &[])
                .unwrap(),
        }
    }

    /// Wait up to `timeout` for `queue.pending_count()` to reach `target`.
    /// Returns `true` on success, `false` on timeout.
    async fn wait_for_pending(
        queue: &ReindexQueue,
        target: usize,
        timeout: std::time::Duration,
    ) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            if queue.pending_count() >= target {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    /// turbovault-bou: an out-of-band commit (made directly via git2,
    /// bypassing the substrate) is detected by the listener and pushed
    /// onto the queue within the poll interval.
    #[tokio::test]
    async fn watch_ref_changes_detects_external_commit() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        // Seed an initial commit so the listener has a non-None baseline.
        make_external_commit(tmp.path(), "seed.md", "seed");
        let queue = Arc::new(ReindexQueue::new());

        let vault_path = tmp.path().to_path_buf();
        let queue_clone = Arc::clone(&queue);
        let listener = tokio::spawn(async move {
            watch_ref_changes(
                vault_path,
                queue_clone,
                std::time::Duration::from_millis(25),
            )
            .await;
        });

        // Give the listener a couple of polls to establish baseline.
        tokio::time::sleep(std::time::Duration::from_millis(75)).await;
        assert_eq!(queue.pending_count(), 0, "baseline shouldn't enqueue");

        // External commit — listener should detect on next poll.
        let new_oid = make_external_commit(tmp.path(), "ext.md", "ext-content");
        let detected = wait_for_pending(&queue, 1, std::time::Duration::from_millis(500)).await;
        assert!(detected, "listener should detect external commit");
        assert_eq!(queue.pop_front().map(|c| c.oid), Some(new_oid));

        listener.abort();
    }

    /// turbovault-bou: when no out-of-band changes happen, the listener
    /// stays silent — the queue doesn't accumulate idle pushes.
    #[tokio::test]
    async fn watch_ref_changes_idle_no_pushes() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        make_external_commit(tmp.path(), "seed.md", "seed");
        let queue = Arc::new(ReindexQueue::new());

        let vault_path = tmp.path().to_path_buf();
        let queue_clone = Arc::clone(&queue);
        let listener = tokio::spawn(async move {
            watch_ref_changes(
                vault_path,
                queue_clone,
                std::time::Duration::from_millis(25),
            )
            .await;
        });

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(queue.pending_count(), 0, "idle listener stays quiet");

        listener.abort();
    }

    /// turbovault-bou: an unborn-branch baseline (no commits yet) doesn't
    /// crash the listener. It picks up the first commit when it appears.
    #[tokio::test]
    async fn watch_ref_changes_handles_unborn_baseline() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());
        // No initial commit; HEAD is unborn at listener start.
        let queue = Arc::new(ReindexQueue::new());

        let vault_path = tmp.path().to_path_buf();
        let queue_clone = Arc::clone(&queue);
        let listener = tokio::spawn(async move {
            watch_ref_changes(
                vault_path,
                queue_clone,
                std::time::Duration::from_millis(25),
            )
            .await;
        });

        tokio::time::sleep(std::time::Duration::from_millis(75)).await;
        let first_oid = make_external_commit(tmp.path(), "first.md", "first");

        let detected = wait_for_pending(&queue, 1, std::time::Duration::from_millis(500)).await;
        assert!(detected, "listener should detect the first commit");
        assert_eq!(queue.pop_front().map(|c| c.oid), Some(first_oid));

        listener.abort();
    }
}
