//! Append-only JSONL audit log for vault operations

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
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

    fn finish(mut self, mismatch: Option<(ChainStatus, usize)>) -> Self {
        self.status = if self.broken_at.is_some() {
            ChainStatus::Broken
        } else if self.unchained > 0 {
            ChainStatus::Unverifiable
        } else {
            ChainStatus::Intact
        };
        if let Some((status, line)) = mismatch {
            self.status = status;
            self.broken_at = Some(self.broken_at.map_or(line, |n| n.min(line)));
        }
        self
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
    let canonical = std::fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    let key = turbovault_core::compute_hash(&canonical.to_string_lossy());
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
    use std::io::{Seek, SeekFrom};

    let appended_hash = line_hash(appended.as_bytes());
    let entries = match Anchor::read(anchor_path) {
        // The usual case: the entry before this one is the one anchored.
        Some(anchor) if anchor.last_hash == line_hash(previous) => Some(anchor.entries + 1),
        // Read the log to see whether it only grew since (another server, or
        // another machine syncing the vault, appended to it), and count it.
        anchor => {
            file.seek(SeekFrom::Start(0)).map_err(Error::io)?;
            let mut grew = anchor.as_ref().is_none_or(|a| a.entries == 0);
            let mut count = 0;
            let mut reader = BufReader::new(file);
            let mut line = Vec::new();
            while read_bounded_line(&mut reader, &mut line, MAX_AUDIT_LINE)? {
                count += 1;
                if let Some(a) = &anchor
                    && count == a.entries
                {
                    grew = line_hash(&line) == a.last_hash;
                }
            }
            grew.then_some(count)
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

    // The last line: read back from the end in O(L) without quadratic prepends.
    let len = file.metadata().map_err(Error::io)?.len();
    let mut rev_tail = Vec::new();
    let mut start = len;
    let mut saw_trailing_byte = false;
    let mut ends_cleanly = len == 0;
    let mut found_prev_nl = false;
    while start > 0 && rev_tail.len() < MAX_AUDIT_LINE {
        let step = start.min(8192);
        start -= step;
        let mut chunk = vec![0; step as usize];
        file.seek(SeekFrom::Start(start)).map_err(Error::io)?;
        file.read_exact(&mut chunk).map_err(Error::io)?;
        for &byte in chunk.iter().rev() {
            if !saw_trailing_byte {
                saw_trailing_byte = true;
                ends_cleanly = byte == b'\n';
                if byte == b'\n' {
                    continue;
                }
            }
            if byte == b'\n' {
                found_prev_nl = true;
                break;
            }
            rev_tail.push(byte);
            if rev_tail.len() >= MAX_AUDIT_LINE {
                break;
            }
        }
        if found_prev_nl {
            break;
        }
    }
    rev_tail.reverse();
    let last = rev_tail.strip_suffix(b"\r").unwrap_or(&rev_tail);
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
    let file = match turbovault_core::safe_fs::open_regular_file(log_file) {
        Ok(file) => {
            file.lock_shared().map_err(Error::io)?;
            Some(file)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(Error::io(e)),
    };
    let recorded = anchor.and_then(Anchor::read);
    let mut chain = ChainVerification::default();
    let mut last_hash = line_hash(b"");
    let mut mismatch = None;
    let mut count = 0;
    if let Some(file) = file.as_ref() {
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        while read_bounded_line(&mut reader, &mut line, MAX_AUDIT_LINE)? {
            count += 1;
            chain.entries += 1;
            if chain.broken_at.is_none() {
                let value = serde_json::from_slice::<serde_json::Value>(&line).ok();
                match value.as_ref().and_then(|v| v.get("prev_hash")?.as_str()) {
                    Some(hash) if hash == last_hash => (),
                    None if count == chain.unchained + 1 => chain.unchained += 1,
                    _ => chain.broken_at = Some(count),
                }
            }
            last_hash = line_hash(&line);
            if let Some(a) = &recorded
                && a.entries == count
                && a.last_hash != last_hash
            {
                mismatch = Some((ChainStatus::Replaced, count));
            }
        }
    }
    if let Some(a) = recorded {
        if count < a.entries {
            mismatch = Some((ChainStatus::Truncated, count + 1));
        }
    } else if let Some(path) = anchor {
        let initial = Anchor {
            vault: vault.to_owned(),
            entries: count,
            last_hash,
        };
        if let Err(error) = initial.write(path) {
            tracing::warn!("Audit anchor not written: {error}");
        }
    }
    Ok(chain.finish(mismatch))
}

/// Visit whole lines newest first. Decode UTF-8 after joining split blocks.
fn newest_first(path: &Path, mut visit: impl FnMut(AuditEntry) -> bool) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = match turbovault_core::safe_fs::open_regular_file(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io(e)),
    };
    let mut pos = file.metadata().map_err(Error::io)?.len();
    let mut buf = vec![0; 32 * 1024];
    let mut line = Vec::new();
    let mut skipping = false;
    let mut finish = |line: &mut Vec<u8>| {
        line.reverse();
        let stop = serde_json::from_slice(line).is_ok_and(&mut visit);
        line.clear();
        stop
    };
    while pos > 0 {
        let size = pos.min(buf.len() as u64) as usize;
        pos -= size as u64;
        file.seek(SeekFrom::Start(pos)).map_err(Error::io)?;
        file.read_exact(&mut buf[..size]).map_err(Error::io)?;
        for &byte in buf[..size].iter().rev() {
            if byte == b'\n' {
                if skipping {
                    skipping = false;
                } else if finish(&mut line) {
                    return Ok(());
                }
            } else if skipping {
            } else if line.len() == MAX_AUDIT_LINE {
                // No entry is this long. Skip the damaged line rather than
                // hold all of it.
                tracing::warn!("Skipped an audit line over {MAX_AUDIT_LINE} bytes");
                line.clear();
                skipping = true;
            } else {
                line.push(byte);
            }
        }
    }
    if !skipping {
        finish(&mut line);
    }
    Ok(())
}

/// Read one newline-terminated line into `out` (stripping trailing `\n` / `\r\n`),
/// refusing lines longer than `max_bytes` so a damaged log cannot OOM the verifier.
fn read_bounded_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<bool> {
    out.clear();
    loop {
        let buf = reader.fill_buf().map_err(Error::io)?;
        if buf.is_empty() {
            if out.ends_with(b"\r") {
                out.pop();
            }
            return Ok(!out.is_empty());
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if out.len().saturating_add(pos) > max_bytes {
                return Err(Error::Other(format!(
                    "Audit log line exceeds {max_bytes} bytes"
                )));
            }
            out.extend_from_slice(&buf[..pos]);
            reader.consume(pos + 1);
            if out.ends_with(b"\r") {
                out.pop();
            }
            return Ok(true);
        }
        let len = buf.len();
        if out.len().saturating_add(len) > max_bytes {
            return Err(Error::Other(format!(
                "Audit log line exceeds {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(buf);
        reader.consume(len);
    }
}

/// The longest line [`newest_first`] reads. Entries hold hashes, paths and
/// caller metadata, never file content, so a real one is far shorter.
const MAX_AUDIT_LINE: usize = 16 << 20;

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

    async fn select(
        &self,
        limit: usize,
        mut matches: impl FnMut(&AuditEntry) -> bool + Send + 'static,
    ) -> Result<Vec<AuditEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let path = self.log_file.clone();
        tokio::task::spawn_blocking(move || {
            let mut entries = Vec::new();
            newest_first(&path, |entry| {
                if matches(&entry) {
                    entries.push(entry);
                }
                entries.len() >= limit
            })?;
            Ok(entries)
        })
        .await
        .map_err(|e| Error::other(format!("Audit query interrupted: {e}")))?
    }

    /// Query audit entries with optional filters, newest first.
    pub async fn query(&self, filter: &AuditFilter) -> Result<Vec<AuditEntry>> {
        let filter = filter.clone();
        self.select(filter.limit, move |entry| {
            // Apply filters
            if let Some(ref path_filter) = filter.path
                && !entry.path.contains(path_filter)
            {
                return false;
            }

            if let Some(ref op_filter) = filter.operation
                && &entry.operation != op_filter
            {
                return false;
            }

            if let Some(ref since) = filter.since {
                let Ok(entry_time) = chrono::DateTime::parse_from_rfc3339(&entry.timestamp) else {
                    return false;
                };
                if entry_time < *since {
                    return false;
                }
            }

            if let Some(ref until) = filter.until {
                let Ok(entry_time) = chrono::DateTime::parse_from_rfc3339(&entry.timestamp) else {
                    return false;
                };
                if entry_time > *until {
                    return false;
                }
            }

            true
        })
        .await
    }

    /// The entries of one transaction, oldest first.
    pub async fn transaction(&self, transaction_id: &str) -> Result<Vec<AuditEntry>> {
        let id = transaction_id.to_owned();
        let mut entries = self
            .select(usize::MAX, move |e| {
                e.transaction_id.as_deref() == Some(&id)
            })
            .await?;
        entries.reverse();
        Ok(entries)
    }

    /// Get a specific entry by ID.
    pub async fn get_entry(&self, id: &str) -> Result<Option<AuditEntry>> {
        let id = id.to_owned();
        Ok(self.select(1, move |e| e.id == id).await?.pop())
    }

    /// Compute audit statistics.
    pub async fn stats(&self) -> Result<AuditStats> {
        let chain = self.verify().await?;
        let path = self.log_file.clone();
        let (total_operations, operations_by_type, oldest_entry, newest_entry) =
            tokio::task::spawn_blocking(move || {
                let mut counts = HashMap::new();
                let mut total = 0;
                let mut oldest = None;
                let mut newest = None;
                newest_first(&path, |entry| {
                    total += 1;
                    *counts.entry(entry.operation.to_string()).or_insert(0) += 1;
                    newest.get_or_insert_with(|| entry.timestamp.clone());
                    oldest = Some(entry.timestamp);
                    false
                })?;
                Result::Ok((total, counts, oldest, newest))
            })
            .await
            .map_err(|e| Error::other(format!("Audit statistics interrupted: {e}")))??;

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
            if let Ok(meta) = tokio::fs::symlink_metadata(entry.path()).await
                && meta.file_type().is_file()
            {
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
    async fn reverse_query_joins_unicode_across_blocks_and_filters_before_limit() {
        let tmp = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(tmp.path()).await.unwrap();
        for path in ["first", "second", "other"] {
            let entry = AuditEntry::new(OperationType::Create, path)
                .with_metadata(serde_json::json!({"label":"📘".repeat(17000)}))
                .with_transaction_id(if path == "other" { "b" } else { "a" });
            log.record(&entry).await.unwrap();
        }
        let entries = log.transaction("a").await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "first");
        assert_eq!(entries[1].path, "second");
        assert_eq!(
            log.get_entry(&entries[1].id).await.unwrap().unwrap().path,
            "second"
        );
        assert!(log.verify().await.unwrap().is_intact());
    }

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
