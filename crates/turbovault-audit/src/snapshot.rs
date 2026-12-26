//! Content-addressed snapshot storage
//!
//! Stores note content snapshots using SHA-256 hash as filename for natural deduplication.
//! If two operations produce the same content, only one copy is stored on disk.

use sha2::{Digest, Sha256};
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};
use turbovault_core::bytes_to_lower_hex;
use turbovault_core::error::Error;
use turbovault_core::safe_fs::{self, no_follow, require_real_dir};
use turbovault_core::{Result, SnapshotRetention};

/// How many new snapshots a store writes between retention passes.
const PRUNE_EVERY: usize = 32;

/// The longest a store that keeps writing goes without a retention pass.
const PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The most bytes a store or a rollback engine reads back by default: 128 MiB,
/// the least a vault's write plan budget allows. A snapshot is written under
/// that budget, so a vault with a larger `max_file_size` sets its own limit
/// ([`SnapshotStore::with_read_limit`], [`crate::RollbackEngine::with_read_limit`]).
pub const DEFAULT_READ_LIMIT: u64 = 128 * 1024 * 1024;

/// Content-addressed snapshot store
pub struct SnapshotStore {
    snapshot_dir: PathBuf,
    read_limit: u64,
    retention: SnapshotRetention,
    written: AtomicUsize,
    /// When this store last applied its retention limits; `None` until its
    /// first new snapshot, which applies them. A server runs one process per
    /// conversation, so a store that waited for its 32nd snapshot never
    /// pruned at all.
    last_prune: Mutex<Option<Instant>>,
}

impl SnapshotStore {
    /// Create a new snapshot store at the given directory. It keeps every
    /// snapshot; see [`Self::with_retention`].
    pub fn new(snapshot_dir: PathBuf) -> Self {
        Self {
            snapshot_dir,
            read_limit: DEFAULT_READ_LIMIT,
            retention: SnapshotRetention::default(),
            written: AtomicUsize::new(0),
            last_prune: Mutex::new(None),
        }
    }

    /// Delete snapshots past `retention`'s limits: when the store writes its
    /// first new snapshot, then every few new snapshots or once an hour,
    /// and whenever [`Self::prune`] is called (a server calls it when it
    /// opens a vault).
    pub fn with_retention(mut self, retention: SnapshotRetention) -> Self {
        self.retention = retention;
        self
    }

    /// Refuse to read back a snapshot longer than `limit` bytes
    /// ([`DEFAULT_READ_LIMIT`] unless set). A server passes its write plan
    /// budget, which bounds what any snapshot was written with, so a file
    /// swapped into the snapshot folder can't be read into memory whole.
    pub fn with_read_limit(mut self, limit: u64) -> Self {
        self.read_limit = limit;
        self
    }

    /// Store content and return the snapshot ID (SHA-256 hash)
    /// Naturally deduplicates: identical content produces the same hash/filename
    pub async fn store(&self, content: &str) -> Result<String> {
        self.store_bytes(content.as_bytes()).await
    }

    /// Store `content`, any bytes, and return its snapshot id: the SHA-256 of
    /// the bytes. Content stored before is stored once.
    ///
    /// The file is written to a temporary name, synced and renamed into
    /// place, so a crash or a full disk never leaves a snapshot cut short
    /// under its id. One already there is checked against its id before it
    /// is trusted, and written again if it doesn't match.
    pub async fn store_bytes(&self, content: &[u8]) -> Result<String> {
        let id = content_address(content);
        let dir = self.snapshot_dir.clone();
        let bytes = content.to_vec();
        let expected = id.clone();
        let limit = self.read_limit;
        let wrote = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
            // Neither the folder nor a snapshot in it is followed if it is a
            // symlink, so a store planted with links writes nowhere but the
            // vault.
            require_real_dir(&dir)?;
            let path = dir.join(&expected);
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() => {
                    if safe_fs::read_regular_file(&path, limit)
                        .is_ok_and(|held| content_address(&held) == expected)
                    {
                        // Mark it used now, so retention keeps it as long as
                        // it keeps being recorded.
                        if let Ok(file) =
                            no_follow(std::fs::OpenOptions::new().write(true)).open(&path)
                        {
                            let _ = file.set_modified(SystemTime::now());
                        }
                        return Ok(false);
                    }
                }
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("snapshot {expected} is not a regular file"),
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            // A temporary file renamed into place replaces what is at the
            // path, a symlink included, rather than writing through it.
            turbovault_core::write_atomic(&path, &bytes)?;
            // Owner-only: a snapshot is a copy of a note, which may be private.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            }
            Ok(true)
        })
        .await
        .map_err(|e| Error::Other(format!("snapshot write task failed: {e}")))?
        .map_err(Error::io)?;

        if wrote
            && self.prune_due()
            && let Err(error) = self.prune().await
        {
            tracing::warn!("Snapshot retention pass failed: {}", error);
        }
        Ok(id)
    }

    /// Whether the store's next new snapshot should be followed by a
    /// retention pass, counting this one.
    fn prune_due(&self) -> bool {
        if !self.retention.is_limited() {
            return false;
        }
        let written = self.written.fetch_add(1, Ordering::Relaxed) + 1;
        let last = *self
            .last_prune
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        last.is_none_or(|last| {
            written.is_multiple_of(PRUNE_EVERY) || last.elapsed() >= PRUNE_INTERVAL
        })
    }

    /// Delete the snapshots past the store's retention limits: those not
    /// used for `max_age_days`, then the least recently used beyond
    /// `max_count`. Returns how many were deleted. With no limits set it
    /// deletes nothing.
    pub async fn prune(&self) -> Result<usize> {
        if !self.retention.is_limited() {
            return Ok(0);
        }
        *self
            .last_prune
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        let dir = self.snapshot_dir.clone();
        let retention = self.retention.clone();
        tokio::task::spawn_blocking(move || {
            require_real_dir(&dir).map_err(Error::io)?;
            if let Some(parent) = dir.parent()
                && parent
                    .join("pending-audit.json")
                    .try_exists()
                    .map_err(Error::io)?
            {
                return Ok(0);
            }
            let mut snapshots = Vec::new();
            for entry in std::fs::read_dir(&dir).map_err(Error::io)? {
                let entry = entry.map_err(Error::io)?;
                let name = entry.file_name();
                if turbovault_core::is_temp_file_name(&name.to_string_lossy()) {
                    continue;
                }
                let metadata = std::fs::symlink_metadata(entry.path()).map_err(Error::io)?;
                if metadata.file_type().is_file() {
                    let used = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    snapshots.push((used, entry.path()));
                }
            }
            // Most recently used first.
            snapshots.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
            let cutoff = retention.max_age_days.and_then(|days| {
                SystemTime::now()
                    .checked_sub(Duration::from_secs(u64::from(days).saturating_mul(86_400)))
            });
            let keep = retention.max_count.unwrap_or(usize::MAX);

            let mut deleted = 0;
            for (rank, (used, path)) in snapshots.into_iter().enumerate() {
                if rank >= keep || cutoff.is_some_and(|cutoff| used < cutoff) {
                    std::fs::remove_file(&path).map_err(Error::io)?;
                    deleted += 1;
                }
            }
            Ok(deleted)
        })
        .await
        .map_err(|e| Error::Other(format!("snapshot retention task failed: {e}")))?
    }

    /// Retrieve content by snapshot ID. Errors when the snapshot isn't text;
    /// see [`Self::retrieve_bytes`].
    pub async fn retrieve(&self, id: &str) -> Result<String> {
        String::from_utf8(self.retrieve_bytes(id).await?).map_err(|_| {
            Error::Other(format!(
                "Snapshot {id} isn't UTF-8 text; read it with retrieve_bytes"
            ))
        })
    }

    /// The bytes of snapshot `id`, checked against the id: a snapshot whose
    /// bytes don't hash to it (cut short by a crash, or changed on disk) is
    /// refused rather than handed to a rollback as the note's content.
    ///
    /// `id` must be a snapshot id as [`Self::store`] returns it, 64 lowercase
    /// hex digits; anything else is refused before the store is touched. Only
    /// a regular file in the snapshot folder is read, never one a symlink
    /// points to. One longer than the store's read limit is refused with
    /// [`Error::FileTooLarge`], naming the snapshot's file.
    pub async fn retrieve_bytes(&self, id: &str) -> Result<Vec<u8>> {
        let path = self.snapshot_path(id)?;
        let dir = self.snapshot_dir.clone();
        let limit = self.read_limit;
        let read = tokio::task::spawn_blocking({
            let path = path.clone();
            move || -> io::Result<Vec<u8>> {
                require_real_dir(&dir)?;
                safe_fs::read_regular_file(&path, limit)
            }
        })
        .await
        .map_err(|e| Error::Other(format!("snapshot read task failed: {e}")))?;
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(Error::not_found(format!("Snapshot not found: {id}")));
            }
            Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
                // The read stops one byte past the limit, so ask for the size.
                let size = tokio::fs::metadata(&path)
                    .await
                    .map_or(limit.saturating_add(1), |meta| meta.len());
                return Err(Error::file_too_large(id, size, limit));
            }
            Err(error) => return Err(Error::io(error)),
        };
        if content_address(&bytes) != id {
            return Err(Error::Other(format!(
                "Snapshot {id} doesn't hold the content its id names (it was cut short or \
                 changed on disk), so it can't be restored"
            )));
        }
        Ok(bytes)
    }

    /// Check if a snapshot exists
    ///
    /// `id` has to be a snapshot id and a regular file of that name in the
    /// snapshot folder.
    pub fn exists(&self, id: &str) -> bool {
        self.snapshot_path(id).is_ok_and(|path| {
            require_real_dir(&self.snapshot_dir).is_ok()
                && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        })
    }

    /// Where the snapshot `id` is kept, once `id` is known to be one.
    fn snapshot_path(&self, id: &str) -> Result<PathBuf> {
        if is_snapshot_id(id) {
            Ok(self.snapshot_dir.join(id))
        } else {
            Err(Error::validation_error(
                "Not a snapshot id: a snapshot id is 64 lowercase hex digits",
            ))
        }
    }

    /// The content hash recorded on audit entries and compared by rollback:
    /// [`turbovault_core::compute_hash`], the same hash `read_note` reports and
    /// a Direct write's `expected_hash` is checked against.
    pub fn compute_hash(content: &str) -> String {
        turbovault_core::compute_hash(content)
    }
}

/// A snapshot's file name: SHA-256 of its exact bytes. Unlike
/// [`SnapshotStore::compute_hash`] this does not normalize, because it is an
/// address rather than a comparison: two notes that differ only in Unicode
/// normalization are different bytes, and a rollback has to restore the ones
/// that were there.
fn content_address(content: &[u8]) -> String {
    bytes_to_lower_hex(Sha256::digest(content))
}

/// Whether `id` has the form of a [`content_address`]. An id comes from the
/// audit log, which arrives with the vault and may have been written by
/// anyone, so it is a file name only once it can't be a path.
fn is_snapshot_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_store_and_retrieve() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf());

        let content = "# Hello\n\nThis is a test note.\n";
        let id = store.store(content).await.unwrap();

        assert!(!id.is_empty());
        assert!(store.exists(&id));

        let retrieved = store.retrieve(&id).await.unwrap();
        assert_eq!(retrieved, content);
    }

    /// #88: audit hashes used raw bytes while every other hash normalized, so
    /// they disagreed on any decomposed text. They agree now; the snapshot's
    /// file name still addresses the exact bytes.
    #[tokio::test]
    async fn audit_hashes_agree_with_the_write_hash_but_snapshots_keep_exact_bytes() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf());
        let composed = "caf\u{e9}";
        let decomposed = "cafe\u{301}";

        assert_eq!(
            SnapshotStore::compute_hash(decomposed),
            turbovault_core::compute_hash(composed)
        );

        let a = store.store(composed).await.unwrap();
        let b = store.store(decomposed).await.unwrap();
        assert_ne!(a, b, "different bytes need different snapshots");
        assert_eq!(store.retrieve(&b).await.unwrap(), decomposed);
    }

    #[tokio::test]
    async fn test_deduplication() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf());

        let content = "Same content";
        let id1 = store.store(content).await.unwrap();
        let id2 = store.store(content).await.unwrap();

        assert_eq!(id1, id2, "Same content should produce same ID");
    }

    #[tokio::test]
    async fn test_different_content_different_ids() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf());

        let id1 = store.store("Content A").await.unwrap();
        let id2 = store.store("Content B").await.unwrap();

        assert_ne!(id1, id2);
    }

    fn age(store: &SnapshotStore, id: &str, days: u64) {
        let file = std::fs::File::options()
            .write(true)
            .open(store.snapshot_dir.join(id))
            .unwrap();
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
        file.set_modified(then).unwrap();
    }

    #[tokio::test]
    async fn prune_keeps_the_most_recently_used_up_to_max_count() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf())
            .with_retention(SnapshotRetention::default().with_max_count(2));
        let a = store.store("a").await.unwrap();
        let b = store.store("b").await.unwrap();
        let c = store.store("c").await.unwrap();
        age(&store, &a, 3);
        age(&store, &b, 2);
        age(&store, &c, 1);

        assert_eq!(store.prune().await.unwrap(), 1);
        assert!(!store.exists(&a));
        assert!(store.exists(&b) && store.exists(&c));
    }

    /// A snapshot is read back under the store's limit: one over it is
    /// refused as too large, not read into memory, while one at the limit
    /// still comes back.
    #[tokio::test]
    async fn retrieve_refuses_a_snapshot_over_the_read_limit() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let writer = SnapshotStore::new(temp_dir.path().to_path_buf());
        let big = writer.store("0123456789 and more").await.unwrap();
        let exact = writer.store("0123456789").await.unwrap();

        let store = SnapshotStore::new(temp_dir.path().to_path_buf()).with_read_limit(10);
        let error = store.retrieve_bytes(&big).await.unwrap_err();
        assert!(
            matches!(
                &error,
                Error::FileTooLarge {
                    size: 19,
                    max: 10,
                    ..
                }
            ),
            "{error:?}"
        );
        assert!(matches!(
            store.retrieve(&big).await,
            Err(Error::FileTooLarge { .. })
        ));
        assert_eq!(store.retrieve(&exact).await.unwrap(), "0123456789");
    }

    /// A snapshot stored again counts as used again, so a note's current
    /// content outlives the age limit as long as it keeps being recorded.
    #[tokio::test]
    async fn prune_drops_snapshots_unused_past_max_age() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf())
            .with_retention(SnapshotRetention::default().with_max_age_days(7));
        let old = store.store("old").await.unwrap();
        let reused = store.store("reused").await.unwrap();
        age(&store, &old, 10);
        age(&store, &reused, 10);
        store.store("reused").await.unwrap();

        assert_eq!(store.prune().await.unwrap(), 1);
        assert!(!store.exists(&old));
        assert!(store.exists(&reused));
    }

    #[tokio::test]
    async fn prune_keeps_everything_by_default() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf());
        let id = store.store("kept").await.unwrap();
        age(&store, &id, 3650);
        assert_eq!(store.prune().await.unwrap(), 0);
        assert!(store.exists(&id));
    }

    /// A snapshot cut short under its id is refused, and storing the content
    /// again repairs it.
    #[tokio::test]
    async fn a_snapshot_that_doesnt_match_its_id_is_refused_and_rewritten() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf());
        let id = store.store("the whole note\n").await.unwrap();
        std::fs::write(temp_dir.path().join(&id), "the who").unwrap();

        assert!(store.retrieve(&id).await.is_err());
        assert_eq!(store.store("the whole note\n").await.unwrap(), id);
        assert_eq!(store.retrieve(&id).await.unwrap(), "the whole note\n");
    }

    /// Bytes that aren't text are stored and read back as they are.
    #[tokio::test]
    async fn bytes_that_arent_text_are_kept() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf());
        let latin1: &[u8] = b"caf\xe9";
        let id = store.store_bytes(latin1).await.unwrap();
        assert_eq!(store.retrieve_bytes(&id).await.unwrap(), latin1);
        assert!(store.retrieve(&id).await.is_err());
    }

    /// The first new snapshot a store writes applies the limits, so a
    /// short-lived process prunes too.
    #[tokio::test]
    async fn the_first_new_snapshot_applies_the_limits() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let old = SnapshotStore::new(temp_dir.path().to_path_buf());
        for n in 0..10 {
            old.store(&format!("old {n}")).await.unwrap();
        }
        let store = SnapshotStore::new(temp_dir.path().to_path_buf())
            .with_retention(SnapshotRetention::default().with_max_count(3));
        store.store("new").await.unwrap();
        assert_eq!(std::fs::read_dir(temp_dir.path()).unwrap().count(), 3);
    }

    #[tokio::test]
    async fn test_retrieve_nonexistent() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let store = SnapshotStore::new(temp_dir.path().to_path_buf());

        let result = store.retrieve("nonexistent_hash").await;
        assert!(result.is_err());
    }
}
