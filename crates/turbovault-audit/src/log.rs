//! Append-only JSONL audit log for vault operations

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use turbovault_core::Result;
use turbovault_core::error::Error;
use turbovault_core::safe_fs::{no_follow, owner_only, require_real_dir, restrict_to_owner};
use uuid::Uuid;

/// Type of operation tracked in the audit log:
///
/// - `Create`: a note was created where none was.
/// - `Update`: a note's content was replaced or edited.
/// - `Delete`: a note was deleted.
/// - `Move`: a note was moved or renamed; the entry's `new_path` is where it
///   went.
/// - `Rollback`: an earlier operation was undone.
// The variants are described here: a doc comment on each would turn the
// enum's JSON Schema from a plain `enum` into a longer `oneOf`.
#[allow(missing_docs)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OperationType {
    Create,
    Update,
    Delete,
    Move,
    Rollback,
}

impl std::fmt::Display for OperationType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Create => write!(f, "CREATE"),
            Self::Update => write!(f, "UPDATE"),
            Self::Delete => write!(f, "DELETE"),
            Self::Move => write!(f, "MOVE"),
            Self::Rollback => write!(f, "ROLLBACK"),
        }
    }
}

/// A single audit log entry
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct AuditEntry {
    /// Unique id of the entry, a UUID; rollback refers to entries by it.
    pub id: String,
    /// When the operation happened, RFC 3339 in UTC.
    pub timestamp: String,
    /// What was done.
    pub operation: OperationType,
    /// Vault-relative path of the note the operation was on.
    pub path: String,
    /// Where a moved note went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_path: Option<String>,
    /// Content hash of the note before the operation, if it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_hash: Option<String>,
    /// Content hash of the note after the operation, if it still exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_hash: Option<String>,
    /// Snapshot holding the content before the operation, for rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_snapshot_id: Option<String>,
    /// Snapshot holding the content after the operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_snapshot_id: Option<String>,
    /// Anything else the operation recorded, as a JSON object.
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// The plan this entry was one change of: every entry one write, one
    /// batch or one rollback produced shares it, so `audit_log` and
    /// `rollback_note` can show and undo them together. `None` on entries
    /// recorded before plans had ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    /// Who and what the operation was done for, when known. Recorded from
    /// the [`AuditContext`] the operation ran in if the entry has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<AuditContext>,
    /// SHA-256 of the log line before this entry's (of an empty line, for
    /// the first), set when the entry is recorded. It chains the log, so
    /// [`AuditLog::verify`] finds an entry that was edited or removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_hash: Option<String>,
}

/// Who and what an operation was done for: the tool call that made it and
/// the client that asked. Run the operation inside [`AuditContext::scope`]
/// and the audit entries recorded while it runs carry the context.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct AuditContext {
    /// The MCP tool that made the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The MCP request it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The client that sent the request, when the transport identifies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The authenticated user, when the transport authenticates requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// The client session, when the transport has sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

tokio::task_local! {
    static CURRENT_CONTEXT: AuditContext;
}

impl AuditContext {
    /// Run `future` in this context: audit entries recorded on its task
    /// while it runs carry it.
    pub async fn scope<F: std::future::Future>(self, future: F) -> F::Output {
        CURRENT_CONTEXT.scope(self, future).await
    }

    /// The context of the operation running on this task, if any.
    pub fn current() -> Option<Self> {
        CURRENT_CONTEXT.try_with(Clone::clone).ok()
    }
}

impl AuditEntry {
    /// Create a new audit entry with auto-generated ID and timestamp
    pub fn new(operation: OperationType, path: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            timestamp: Utc::now().to_rfc3339(),
            operation,
            path: path.into(),
            new_path: None,
            before_hash: None,
            after_hash: None,
            before_snapshot_id: None,
            after_snapshot_id: None,
            metadata: serde_json::json!({}),
            transaction_id: None,
            context: None,
            prev_hash: None,
        }
    }

    /// Record where a moved note went.
    pub fn with_new_path(mut self, path: impl Into<String>) -> Self {
        self.new_path = Some(path.into());
        self
    }

    /// Record the note's content hash and snapshot before the operation.
    pub fn with_before(mut self, hash: impl Into<String>, snapshot_id: impl Into<String>) -> Self {
        self.before_hash = Some(hash.into());
        self.before_snapshot_id = Some(snapshot_id.into());
        self
    }

    /// Record the note's content hash and snapshot after the operation.
    pub fn with_after(mut self, hash: impl Into<String>, snapshot_id: impl Into<String>) -> Self {
        self.after_hash = Some(hash.into());
        self.after_snapshot_id = Some(snapshot_id.into());
        self
    }

    /// Record the plan the entry was one change of.
    pub fn with_transaction_id(mut self, id: impl Into<String>) -> Self {
        self.transaction_id = Some(id.into());
        self
    }

    /// Replace the entry's metadata object.
    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }
}

/// Filter for querying audit entries
#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    /// Keep entries whose path contains this text.
    pub path: Option<String>,
    /// Keep entries of this operation type.
    pub operation: Option<OperationType>,
    /// Keep entries at or after this time.
    pub since: Option<chrono::DateTime<Utc>>,
    /// Keep entries at or before this time.
    pub until: Option<chrono::DateTime<Utc>>,
    /// Most entries to return, newest first. Zero returns none.
    pub limit: usize,
}

impl AuditFilter {
    /// A filter that keeps everything, up to 50 entries.
    pub fn new() -> Self {
        Self {
            limit: 50,
            ..Default::default()
        }
    }

    /// Keep entries whose path contains `path`.
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Keep entries of one operation type.
    pub fn with_operation(mut self, op: OperationType) -> Self {
        self.operation = Some(op);
        self
    }

    /// Keep entries at or after `since`.
    pub fn with_since(mut self, since: chrono::DateTime<Utc>) -> Self {
        self.since = Some(since);
        self
    }

    /// Return at most `limit` entries.
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }
}

/// Audit trail statistics
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct AuditStats {
    /// Entries in the log.
    pub total_operations: usize,
    /// Entries per operation type, keyed by its upper-case name (`CREATE`).
    pub operations_by_type: HashMap<String, usize>,
    /// Bytes the snapshot store takes on disk.
    pub total_snapshot_size_bytes: u64,
    /// Timestamp of the first entry, if any.
    pub oldest_entry: Option<String>,
    /// Timestamp of the last entry, if any.
    pub newest_entry: Option<String>,
    /// Whether the log's hash chain is intact.
    pub chain: ChainVerification,
}

/// The result of checking an audit log's hash chain.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct ChainVerification {
    /// Lines in the log.
    pub entries: usize,
    /// Entries recorded before the log was chained, which can't be checked.
    pub unchained: usize,
    /// The 1-based line of the first entry that does not follow from the
    /// line before it: that line, or one before it, was edited or removed,
    /// or entries were added out of order. `None` when the chain is intact.
    ///
    /// A chain shows changes to everything but its last entry, which has no
    /// successor to vouch for it. The log's anchor (see [`AuditLog::with_anchor`])
    /// vouches for that one, and when the log no longer agrees with it this is
    /// set too: to the line after the last when entries are missing from the
    /// end, or to the line the anchor recorded when that line is different.
    pub broken_at: Option<usize>,
    /// What the check found, in one word.
    #[serde(default)]
    pub status: ChainStatus,
}

/// What checking an audit log found:
///
/// - `intact`: every entry follows from the one before it, and the log agrees
///   with its anchor.
/// - `unverifiable`: nothing contradicts the log, but some entries carry no
///   chain (`unchained`), so they could have been written by anyone.
/// - `broken`: an entry doesn't follow from the one before it (`broken_at`):
///   an entry was edited or removed.
/// - `truncated`: the log has fewer entries than its anchor recorded:
///   entries were removed from its end, or the log was deleted or replaced
///   by a shorter one.
/// - `replaced`: the entry the anchor recorded isn't in the log any more, so
///   the log was rewritten, however consistent it is now.
// The variants are described here: a doc comment on each would turn the
// enum's JSON Schema from a plain `enum` into a longer `oneOf`.
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ChainStatus {
    #[default]
    Intact,
    Unverifiable,
    Broken,
    Truncated,
    Replaced,
}

impl ChainVerification {
    /// Whether the log checked out: intact, every entry chained and in
    /// agreement with the anchor.
    pub fn is_intact(&self) -> bool {
        self.status == ChainStatus::Intact
    }

    /// This check, held against what `anchor` recorded about the log.
    fn against(mut self, content: &str, anchor: &Anchor) -> Self {
        let lines = content.lines().count();
        let mismatch = if lines < anchor.entries {
            Some((ChainStatus::Truncated, lines + 1))
        } else if anchor.entries > 0
            && content
                .lines()
                .nth(anchor.entries - 1)
                .is_none_or(|line| line_hash(line.as_bytes()) != anchor.last_hash)
        {
            Some((ChainStatus::Replaced, anchor.entries))
        } else {
            None
        };
        if let Some((status, line)) = mismatch {
            self.status = status;
            self.broken_at = Some(self.broken_at.map_or(line, |broken| broken.min(line)));
        }
        self
    }

    fn of(content: &str) -> Self {
        let mut verification = Self::default();
        let mut previous = "";
        let mut chained = false;
        for (index, line) in content.lines().enumerate() {
            verification.entries += 1;
            let prev_hash = serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|value| value.get("prev_hash")?.as_str().map(str::to_string));
            match prev_hash {
                Some(hash) if hash == line_hash(previous.as_bytes()) => chained = true,
                None if !chained => verification.unchained += 1,
                _ => {
                    verification.broken_at = Some(index + 1);
                    break;
                }
            }
            previous = line;
        }
        verification.status = if verification.broken_at.is_some() {
            ChainStatus::Broken
        } else if verification.unchained > 0 {
            ChainStatus::Unverifiable
        } else {
            ChainStatus::Intact
        };
        verification
    }
}

/// What a log's anchor records: how many entries the log had when this
/// server last wrote or checked it, and the hash of the last one.
///
/// The hash chain shows an entry edited or removed in the middle of the log,
/// but a log cut short, or replaced by another self-consistent chain, is
/// still a valid chain. The log arrives with the vault, so anyone who wrote
/// the vault could have done either. The anchor is kept outside the vault
/// ([`default_anchor_path`]), where the vault's contents can't reach it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Anchor {
    /// The vault whose log this is, so anchors of vaults that are gone can
    /// be removed.
    vault: PathBuf,
    /// Lines in the log.
    entries: usize,
    /// [`line_hash`] of the last line (of an empty line, for an empty log).
    last_hash: String,
}

impl Anchor {
    /// The anchor for a log holding `content`.
    fn of(vault: &Path, content: &str) -> Self {
        Self {
            vault: vault.to_path_buf(),
            entries: content.lines().count(),
            last_hash: line_hash(content.lines().last().unwrap_or("").as_bytes()),
        }
    }

    /// The anchor at `path`, or `None` when there is none. One that can't be
    /// read is reported and treated as none, so it is written afresh.
    fn read(path: &Path) -> Option<Self> {
        let bytes = match turbovault_core::safe_fs::read_regular_file(path, 64 * 1024) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                tracing::warn!("Audit anchor {} can't be read: {error}", path.display());
                return None;
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(anchor) => Some(anchor),
            Err(error) => {
                tracing::warn!("Audit anchor {} can't be read: {error}", path.display());
                None
            }
        }
    }

    /// Write the anchor to `path`, owner-only. A new one also removes the
    /// anchors beside it whose vault is gone.
    fn write(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().unwrap_or(Path::new("."));
        turbovault_core::safe_fs::create_private_dir_all(dir)?;
        let new = !path.exists();
        let json = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        turbovault_core::write_atomic(path, &json)?;
        restrict_to_owner(path)?;
        if new {
            remove_orphaned_anchors(dir, path);
        }
        Ok(())
    }
}

/// Where the server keeps the anchor of `vault`'s audit log: a file under the
/// cache root named for the vault's path, as the search index is. `None`
/// when there's no cache root (no home directory).
pub fn default_anchor_path(vault: &Path) -> Option<PathBuf> {
    let root = turbovault_core::cache::VaultCache::cache_root().ok()?;
    let key = turbovault_core::compute_hash(&vault.to_string_lossy());
    Some(root.join("audit").join(format!("{}.json", &key[..16])))
}

/// Remove the anchors in `dir` whose vault no longer exists, sparing `keep`.
/// Best effort: anything unreadable is left alone.
fn remove_orphaned_anchors(dir: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep || path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        if let Some(anchor) = Anchor::read(&path)
            && !anchor.vault.exists()
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Move the anchor at `anchor_path` on past the entry just appended, whose
/// line is `appended`. `previous` is the line it was chained to and `file`
/// the log, locked.
///
/// An anchor that no longer agrees with the log is left as it is, so the
/// next check still reports what happened rather than vouching for it.
fn advance_anchor(
    anchor_path: &Path,
    vault: &Path,
    file: &mut std::fs::File,
    previous: &[u8],
    appended: &str,
) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};

    let appended_hash = line_hash(appended.as_bytes());
    let entries = match Anchor::read(anchor_path) {
        // The usual case: the entry before this one is the one anchored.
        Some(anchor) if anchor.last_hash == line_hash(previous) => Some(anchor.entries + 1),
        // Read the log to see whether it only grew since (another server, or
        // another machine syncing the vault, appended to it), and count it.
        anchor => {
            let mut content = String::new();
            file.seek(SeekFrom::Start(0)).map_err(Error::io)?;
            file.read_to_string(&mut content).map_err(Error::io)?;
            let lines: Vec<&str> = content.lines().collect();
            let grew = anchor.is_none_or(|anchor| {
                anchor.entries == 0
                    || lines
                        .get(anchor.entries - 1)
                        .is_some_and(|line| line_hash(line.as_bytes()) == anchor.last_hash)
            });
            grew.then_some(lines.len())
        }
    };
    if let Some(entries) = entries {
        Anchor {
            vault: vault.to_path_buf(),
            entries,
            last_hash: appended_hash,
        }
        .write(anchor_path)
        .map_err(Error::io)?;
    }
    Ok(())
}

/// SHA-256 of one log line, without its newline: what the next entry's
/// `prev_hash` holds.
fn line_hash(line: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    turbovault_core::bytes_to_lower_hex(Sha256::digest(line))
}

/// Append `entry` to the log at `path`, chained to the line before it.
/// Holds an exclusive lock on the file throughout, so another process
/// appending at the same moment lands wholly before or after and the chain
/// stays one chain, and syncs the entry to disk before returning.
///
/// With an anchor (its path and the vault's), the anchor is moved on past
/// the entry under the same lock; see [`advance_anchor`].
fn append_chained(
    path: &Path,
    mut entry: AuditEntry,
    anchor: Option<(&Path, &Path)>,
) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};

    let mut file = no_follow(owner_only(
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true),
    ))
    .open(path)
    .map_err(Error::io)?;
    if !file.metadata().map_err(Error::io)?.is_file() {
        return Err(Error::Other(
            "The audit log is not a regular file".to_string(),
        ));
    }
    file.lock().map_err(Error::io)?;

    // The last line: read back from the end until the newline before it.
    let len = file.metadata().map_err(Error::io)?.len();
    let mut tail = Vec::new();
    let mut start = len;
    let ends_cleanly = loop {
        if start == 0 {
            break true;
        }
        let step = start.min(8192);
        start -= step;
        let mut chunk = vec![0; step as usize];
        file.seek(SeekFrom::Start(start)).map_err(Error::io)?;
        file.read_exact(&mut chunk).map_err(Error::io)?;
        chunk.extend_from_slice(&tail);
        tail = chunk;
        let body = tail.strip_suffix(b"\n").unwrap_or(&tail);
        if body.contains(&b'\n') || start == 0 {
            break tail.last() == Some(&b'\n') || tail.is_empty();
        }
    };
    let body = tail.strip_suffix(b"\n").unwrap_or(&tail);
    let last = match body.iter().rposition(|&b| b == b'\n') {
        Some(newline) => &body[newline + 1..],
        None => body,
    };
    entry.prev_hash = Some(line_hash(last));

    let mut json = serde_json::to_string(&entry)
        .map_err(|e| Error::Other(format!("Failed to serialize audit entry: {}", e)))?;
    json.push('\n');
    // A line cut short by a crash is closed first, so this entry starts on
    // a line of its own.
    if !ends_cleanly {
        json.insert(0, '\n');
    }
    file.write_all(json.as_bytes()).map_err(Error::io)?;
    file.sync_data().map_err(Error::io)?;
    if let Some((anchor_path, vault)) = anchor {
        let appended = json.trim_matches('\n');
        if let Err(error) = advance_anchor(anchor_path, vault, &mut file, last, appended) {
            tracing::warn!(
                "Audit anchor {} not updated: {error}",
                anchor_path.display()
            );
        }
    }
    Ok(())
}

/// Create `dir` if it is missing, and check it is a folder rather than a
/// symlink to one. A `private` folder is created owner-only (0700 on Unix),
/// and made so if it was already there: it holds copies of notes, which
/// other users on the machine may not be able to read in the vault itself.
fn real_dir(dir: &Path, private: bool) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            require_real_dir(dir)?;
            if private && let Err(error) = restrict_to_owner(dir) {
                tracing::warn!(
                    "Could not make {} private to its owner: {error}",
                    dir.display()
                );
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Check the log at `log_file` ([`AuditLog::verify`]), holding a shared lock
/// on it so no entry is appended meanwhile. This blocks.
fn check_log(log_file: &Path, anchor: Option<&Path>, vault: &Path) -> Result<ChainVerification> {
    use std::io::Read;

    let mut content = String::new();
    match turbovault_core::safe_fs::open_regular_file(log_file) {
        Ok(mut file) => {
            file.lock_shared().map_err(Error::io)?;
            file.read_to_string(&mut content).map_err(Error::io)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::io(error)),
    }
    let chain = ChainVerification::of(&content);
    let Some(anchor_path) = anchor else {
        return Ok(chain);
    };
    match Anchor::read(anchor_path) {
        Some(recorded) => Ok(chain.against(&content, &recorded)),
        None => {
            if let Err(error) = Anchor::of(vault, &content).write(anchor_path) {
                tracing::warn!(
                    "Audit anchor {} not written: {error}",
                    anchor_path.display()
                );
            }
            Ok(chain)
        }
    }
}

/// Audit log manager — append-only JSONL storage
pub struct AuditLog {
    vault_path: PathBuf,
    audit_dir: PathBuf,
    log_file: PathBuf,
    snapshot_dir: PathBuf,
    /// Where the log's anchor is kept, if it has one.
    anchor: Option<PathBuf>,
    write_lock: tokio::sync::Mutex<()>,
}

impl AuditLog {
    /// Create a new audit log for a vault, in `.turbovault/audit` under its
    /// folder.
    ///
    /// The log's folders are created as needed, and refused if any of them
    /// (`.turbovault`, `audit`, `snapshots`) is a symlink: a vault that
    /// arrived with one would otherwise have its snapshots written, and read
    /// back into notes, wherever the link points.
    pub async fn new(vault_path: &Path) -> Result<Self> {
        let audit_dir = vault_path.join(".turbovault").join("audit");
        let log_file = audit_dir.join("operations.jsonl");
        let snapshot_dir = audit_dir.join("snapshots");

        // `.turbovault` also holds the write lock other processes take, so
        // only the audit folders below it are made private.
        let dirs = [
            (vault_path.join(".turbovault"), false),
            (audit_dir.clone(), true),
            (snapshot_dir.clone(), true),
        ];
        let log = log_file.clone();
        tokio::task::spawn_blocking(move || {
            dirs.iter()
                .try_for_each(|(dir, private)| real_dir(dir, *private))?;
            // A log from before logs were created owner-only.
            if std::fs::symlink_metadata(&log).is_ok_and(|meta| meta.is_file())
                && let Err(error) = restrict_to_owner(&log)
            {
                tracing::warn!("Could not make the audit log private to its owner: {error}");
            }
            Ok::<_, std::io::Error>(())
        })
        .await
        .map_err(|e| Error::Other(format!("audit setup task failed: {e}")))?
        .map_err(|error| {
            Error::Other(format!(
                "Can't use the vault's .turbovault/audit folder: {error}"
            ))
        })?;

        Ok(Self {
            vault_path: vault_path.to_path_buf(),
            audit_dir,
            log_file,
            snapshot_dir,
            anchor: None,
            write_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Anchor the log at `path`, outside the vault: a record of how many
    /// entries it has and the hash of the last, updated on every entry
    /// recorded. [`Self::verify`] then also reports a log cut short or
    /// replaced, which its hash chain alone can't show. A log without an
    /// anchor at `path` yet gets one the next time it is recorded to or
    /// checked. [`default_anchor_path`] is where the server keeps it.
    #[must_use]
    pub fn with_anchor(mut self, path: impl Into<PathBuf>) -> Self {
        self.anchor = Some(path.into());
        self
    }

    /// Get the snapshot directory path
    pub fn snapshot_dir(&self) -> &Path {
        &self.snapshot_dir
    }

    /// Record an audit entry: append it to the JSONL log, chained to the
    /// entry before it and synced to disk. An entry with no context gets the
    /// [`AuditContext`] it was recorded in, if any.
    pub async fn record(&self, entry: &AuditEntry) -> Result<()> {
        let _guard = self.write_lock.lock().await;
        let mut entry = entry.clone();
        if entry.context.is_none() {
            entry.context = AuditContext::current();
        }
        let log_file = self.log_file.clone();
        let audit_dir = self.audit_dir.clone();
        let anchor = self.anchor.clone();
        let vault = self.vault_path.clone();
        tokio::task::spawn_blocking(move || {
            // Checked again for a folder swapped for a symlink since `new`.
            audit_dir
                .parent()
                .into_iter()
                .chain([audit_dir.as_path()])
                .try_for_each(require_real_dir)
                .map_err(|error| {
                    Error::Other(format!(
                        "Can't use the vault's .turbovault/audit folder: {error}"
                    ))
                })?;
            append_chained(
                &log_file,
                entry,
                anchor.as_deref().map(|anchor| (anchor, vault.as_path())),
            )
        })
        .await
        .map_err(|e| Error::Other(format!("audit write task failed: {e}")))?
    }

    /// Check the log's hash chain: whether any entry but the last was edited
    /// or removed since it was recorded. With an anchor
    /// ([`Self::with_anchor`]), also whether the log was cut short or
    /// replaced since this server last wrote or checked it; a log with no
    /// anchor yet is checked by its chain alone and anchored as it is now.
    pub async fn verify(&self) -> Result<ChainVerification> {
        let log_file = self.log_file.clone();
        let anchor = self.anchor.clone();
        let vault = self.vault_path.clone();
        tokio::task::spawn_blocking(move || check_log(&log_file, anchor.as_deref(), &vault))
            .await
            .map_err(|e| Error::Other(format!("audit check task failed: {e}")))?
    }

    /// The log's contents, or `None` if nothing has been recorded. Only a
    /// regular file is read, never one a symlink at the log's path points to.
    async fn read_log(&self) -> Result<Option<String>> {
        let log_file = self.log_file.clone();
        let read = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
            use std::io::Read;
            let mut content = String::new();
            turbovault_core::safe_fs::open_regular_file(&log_file)?.read_to_string(&mut content)?;
            Ok(content)
        })
        .await
        .map_err(|e| Error::Other(format!("audit read task failed: {e}")))?;
        match read {
            Ok(content) => Ok(Some(content)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io(error)),
        }
    }

    /// Query audit entries with optional filters
    pub async fn query(&self, filter: &AuditFilter) -> Result<Vec<AuditEntry>> {
        if filter.limit == 0 {
            return Ok(vec![]);
        }
        let Some(content) = self.read_log().await? else {
            return Ok(vec![]);
        };

        let mut entries: Vec<AuditEntry> = Vec::new();

        for line in content.lines().rev() {
            // Reverse order (newest first)
            if line.trim().is_empty() {
                continue;
            }

            let entry: AuditEntry = match serde_json::from_str(line) {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!("Skipping malformed audit entry: {}", e);
                    continue;
                }
            };

            // Apply filters
            if let Some(ref path_filter) = filter.path
                && !entry.path.contains(path_filter)
            {
                continue;
            }

            if let Some(ref op_filter) = filter.operation
                && &entry.operation != op_filter
            {
                continue;
            }

            if let Some(ref since) = filter.since
                && let Ok(entry_time) = chrono::DateTime::parse_from_rfc3339(&entry.timestamp)
                && entry_time < *since
            {
                continue;
            }

            if let Some(ref until) = filter.until
                && let Ok(entry_time) = chrono::DateTime::parse_from_rfc3339(&entry.timestamp)
                && entry_time > *until
            {
                continue;
            }

            entries.push(entry);

            if entries.len() >= filter.limit {
                break;
            }
        }

        Ok(entries)
    }

    /// The entries of one transaction, oldest first: what one plan
    /// recorded ([`AuditEntry::transaction_id`]).
    pub async fn transaction(&self, transaction_id: &str) -> Result<Vec<AuditEntry>> {
        let mut entries: Vec<AuditEntry> = self
            .query(&AuditFilter::new().with_limit(usize::MAX))
            .await?
            .into_iter()
            .filter(|entry| entry.transaction_id.as_deref() == Some(transaction_id))
            .collect();
        entries.reverse();
        Ok(entries)
    }

    /// Get a specific entry by ID
    pub async fn get_entry(&self, id: &str) -> Result<Option<AuditEntry>> {
        let Some(content) = self.read_log().await? else {
            return Ok(None);
        };

        for line in content.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<AuditEntry>(line)
                && entry.id == id
            {
                return Ok(Some(entry));
            }
        }

        Ok(None)
    }

    /// Compute audit statistics
    pub async fn stats(&self) -> Result<AuditStats> {
        let mut total_operations = 0usize;
        let mut operations_by_type: HashMap<String, usize> = HashMap::new();
        let mut oldest_entry: Option<String> = None;
        let mut newest_entry: Option<String> = None;
        let mut chain = ChainVerification::default();

        if let Some(content) = self.read_log().await? {
            chain = self.verify().await?;

            for line in content.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(entry) = serde_json::from_str::<AuditEntry>(line) {
                    total_operations += 1;
                    *operations_by_type
                        .entry(entry.operation.to_string())
                        .or_insert(0) += 1;

                    if oldest_entry.is_none() {
                        oldest_entry = Some(entry.timestamp.clone());
                    }
                    newest_entry = Some(entry.timestamp);
                }
            }
        }

        // Calculate snapshot storage size
        let total_snapshot_size_bytes = compute_dir_size(&self.snapshot_dir).await;

        Ok(AuditStats {
            total_operations,
            operations_by_type,
            total_snapshot_size_bytes,
            oldest_entry,
            newest_entry,
            chain,
        })
    }
}

async fn compute_dir_size(dir: &Path) -> u64 {
    let mut size = 0u64;
    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if let Ok(meta) = entry.metadata().await {
                size += meta.len();
            }
        }
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_audit_log_record_and_query() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(temp_dir.path()).await.unwrap();

        let entry = AuditEntry::new(OperationType::Create, "notes/test.md")
            .with_after("abc123".to_string(), "snap_abc123".to_string());

        log.record(&entry).await.unwrap();

        let entries = log.query(&AuditFilter::new()).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "notes/test.md");
        assert_eq!(entries[0].operation, OperationType::Create);

        let zero_limit = log.query(&AuditFilter::new().with_limit(0)).await.unwrap();
        assert!(zero_limit.is_empty());
    }

    #[tokio::test]
    async fn test_audit_filter_by_operation() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(temp_dir.path()).await.unwrap();

        log.record(&AuditEntry::new(OperationType::Create, "a.md"))
            .await
            .unwrap();
        log.record(&AuditEntry::new(OperationType::Update, "b.md"))
            .await
            .unwrap();
        log.record(&AuditEntry::new(OperationType::Delete, "c.md"))
            .await
            .unwrap();

        let filter = AuditFilter::new().with_operation(OperationType::Update);
        let entries = log.query(&filter).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "b.md");
    }

    #[tokio::test]
    async fn test_audit_get_entry() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(temp_dir.path()).await.unwrap();

        let entry = AuditEntry::new(OperationType::Create, "test.md");
        let id = entry.id.clone();
        log.record(&entry).await.unwrap();

        let found = log.get_entry(&id).await.unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, id);

        let not_found = log.get_entry("nonexistent").await.unwrap();
        assert!(not_found.is_none());
    }

    #[tokio::test]
    async fn test_audit_stats() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(temp_dir.path()).await.unwrap();

        log.record(&AuditEntry::new(OperationType::Create, "a.md"))
            .await
            .unwrap();
        log.record(&AuditEntry::new(OperationType::Update, "a.md"))
            .await
            .unwrap();

        let stats = log.stats().await.unwrap();
        assert_eq!(stats.total_operations, 2);
        assert_eq!(stats.operations_by_type.get("CREATE"), Some(&1));
        assert_eq!(stats.operations_by_type.get("UPDATE"), Some(&1));
    }

    fn log_lines(temp_dir: &tempfile::TempDir) -> Vec<String> {
        std::fs::read_to_string(temp_dir.path().join(".turbovault/audit/operations.jsonl"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn write_lines(temp_dir: &tempfile::TempDir, lines: &[String]) {
        std::fs::write(
            temp_dir.path().join(".turbovault/audit/operations.jsonl"),
            lines.join("\n") + "\n",
        )
        .unwrap();
    }

    /// Each entry names the one before it, so editing or removing an entry
    /// breaks the chain at the entry after it.
    #[tokio::test]
    async fn entries_are_chained_and_tampering_is_found() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(temp_dir.path()).await.unwrap();
        for path in ["a.md", "b.md", "c.md"] {
            log.record(&AuditEntry::new(OperationType::Create, path))
                .await
                .unwrap();
        }
        let intact = log.verify().await.unwrap();
        assert_eq!((intact.entries, intact.broken_at), (3, None));

        let lines = log_lines(&temp_dir);
        let mut edited = lines.clone();
        edited[1] = edited[1].replace("b.md", "x.md");
        write_lines(&temp_dir, &edited);
        assert_eq!(log.verify().await.unwrap().broken_at, Some(3));

        write_lines(&temp_dir, &[lines[0].clone(), lines[2].clone()]);
        assert_eq!(log.verify().await.unwrap().broken_at, Some(2));
    }

    /// Entries from before the chain existed are accepted, and the chain
    /// starts with the first entry recorded after them.
    #[tokio::test]
    async fn the_chain_starts_after_older_unchained_entries() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(temp_dir.path()).await.unwrap();
        let old = serde_json::json!({
            "id": "old", "timestamp": "2026-01-01T00:00:00Z",
            "operation": "CREATE", "path": "old.md"
        });
        write_lines(&temp_dir, &[old.to_string()]);
        log.record(&AuditEntry::new(OperationType::Update, "old.md"))
            .await
            .unwrap();
        let verified = log.verify().await.unwrap();
        assert_eq!(
            (verified.entries, verified.unchained, verified.broken_at),
            (2, 1, None)
        );
    }

    /// Two processes appending to one log extend one chain.
    #[tokio::test]
    async fn two_writers_keep_one_chain() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let first = AuditLog::new(temp_dir.path()).await.unwrap();
        let second = AuditLog::new(temp_dir.path()).await.unwrap();
        for i in 0..6 {
            let log = if i % 2 == 0 { &first } else { &second };
            log.record(&AuditEntry::new(OperationType::Create, format!("{i}.md")))
                .await
                .unwrap();
        }
        assert_eq!(first.verify().await.unwrap().broken_at, None);
    }

    /// An entry recorded while a tool call runs says which call it was.
    #[tokio::test]
    async fn entries_carry_the_running_operations_context() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(temp_dir.path()).await.unwrap();
        let context = AuditContext {
            tool: Some("write_note".into()),
            request_id: Some("req-7".into()),
            ..Default::default()
        };
        context
            .clone()
            .scope(log.record(&AuditEntry::new(OperationType::Create, "a.md")))
            .await
            .unwrap();
        log.record(&AuditEntry::new(OperationType::Create, "b.md"))
            .await
            .unwrap();

        let entries = log.query(&AuditFilter::new()).await.unwrap();
        assert_eq!(entries[1].context.as_ref(), Some(&context));
        assert_eq!(entries[0].context, None);
    }

    #[tokio::test]
    async fn test_audit_empty_log() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(temp_dir.path()).await.unwrap();

        let entries = log.query(&AuditFilter::new()).await.unwrap();
        assert!(entries.is_empty());

        let stats = log.stats().await.unwrap();
        assert_eq!(stats.total_operations, 0);
    }
}
