//! Reading the vault: the scan, parsing notes, building and syncing the
//! note cache and link graph, and the cached views of them.

use super::*;

/// Everything a vault scan needs, detached from the manager once at
/// construction so the walk can move to the blocking pool without borrowing it.
#[derive(Debug)]
pub(super) struct ScanSpec {
    pub(super) root: PathBuf,
    /// [`PROTECTED_COMPONENTS`] and the configured exclusions, each folded
    /// with [`fold_file_name`] as [`VaultManager::protected_component`]
    /// compares them.
    pub(super) excluded: HashSet<String>,
    /// Admitted extensions, lower-cased and *without* the leading dot, so the
    /// per-entry test is a hash lookup on the raw `Path::extension` slice in
    /// the overwhelmingly common already-lower-case case.
    pub(super) allowed_extensions: HashSet<String>,
    pub(super) max_file_size: u64,
}

impl ScanSpec {
    pub(super) fn new(config: &ServerConfig, root: PathBuf) -> Self {
        Self {
            root,
            excluded: PROTECTED_COMPONENTS
                .iter()
                .copied()
                .chain(config.excluded_paths.iter().map(String::as_str))
                .map(fold_file_name)
                .collect(),
            allowed_extensions: config
                .allowed_extensions
                .iter()
                .map(|ext| ext.trim_start_matches('.').to_lowercase())
                .collect(),
            max_file_size: config.max_file_size,
        }
    }

    /// Whether the walk passes over a file or folder called `name`: it is
    /// protected or excluded, compared the way the tools compare it.
    fn skips(&self, name: &str) -> bool {
        self.excluded.contains(&fold_file_name(name))
    }

    /// Case-insensitive, matching `sync_index`'s markdown test.
    ///
    /// The two have to agree. A note the write path caches but the scan cannot
    /// find would be reported deleted by the very next sweep, so `Note.MD`
    /// would quietly fall out of the link graph after being written.
    pub(super) fn admits_extension(&self, ext: &str) -> bool {
        self.allowed_extensions.contains(ext)
            || (ext.bytes().any(|b| b.is_ascii_uppercase())
                && self.allowed_extensions.contains(&ext.to_lowercase()))
    }

    /// Whether `path` is a file [`Self::walk`] would report: the same test,
    /// for one path.
    ///
    /// The cache must hold exactly what a walk can find. A note it holds that
    /// the walk can't (one that grew past `max_file_size`, or was written
    /// through a symlinked folder) would be reported deleted by every sweep
    /// and never settle.
    pub(super) fn admits(&self, path: &Path) -> bool {
        let admitted = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| self.admits_extension(ext));
        admitted
            && self
                .reaches(path)
                .is_some_and(|metadata| metadata.is_file() && metadata.len() <= self.max_file_size)
    }

    /// Whether `path` is a file [`Self::walk`] would list among the vault's
    /// attachments ([`Walked::into_notes_and_attachments`]): the same test, for
    /// one path.
    pub(super) fn holds_attachment(&self, path: &Path) -> bool {
        !is_note(path)
            && self.reaches(path).is_some_and(|metadata| {
                metadata.is_file() || (metadata.is_symlink() && links_to_file(path))
            })
    }

    /// What is at `path`, itself and not what it links to, when the walk
    /// would get there: inside the root, under no excluded or protected
    /// name, and through real folders only.
    fn reaches(&self, path: &Path) -> Option<std::fs::Metadata> {
        let relative = path.strip_prefix(&self.root).ok()?;
        let mut current = self.root.clone();
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            let std::path::Component::Normal(part) = component else {
                return None;
            };
            let name = part.to_str()?;
            if self.skips(name) {
                return None;
            }
            current.push(part);
            // Not followed, as in the walk.
            let metadata = std::fs::symlink_metadata(&current).ok()?;
            if components.peek().is_none() {
                return Some(metadata);
            }
            if !metadata.is_dir() {
                return None;
            }
        }
        None
    }

    /// Walk the vault and return every note the configuration admits, carrying
    /// the `(size, mtime)` the walk had to read anyway, and beside them the
    /// path of every other file it passed.
    ///
    /// Symlinks are never followed, as directories or as notes. A vault is a
    /// directory of files the operator owns, and a link inside it can point
    /// anywhere: at an ancestor, which makes the walk recurse until it exhausts
    /// memory, or outside the vault root, which would pull content into the
    /// index that `resolve_path` refuses to hand out. Skipping them keeps the
    /// walk terminating and keeps discovery inside the boundary the read and
    /// write paths already enforce. A link to a file is still listed among
    /// the other files, unless it is named like a note: the listing says
    /// only that a note can embed it, and nothing reads through it.
    ///
    /// [`PROTECTED_COMPONENTS`] is skipped alongside the configured exclusions:
    /// `.turbovault/` is TurboVault's own audit trail and snapshot store, not
    /// vault content, and walking it is pure cost on every pass.
    pub(super) fn walk(&self) -> Result<Walked> {
        let mut notes = Vec::new();
        let mut others = Vec::new();
        let mut stack = vec![self.root.clone()];

        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                // A subdirectory that vanished between being pushed and being
                // read is the vault changing underneath us, not a scan failure.
                // A missing vault root still is one.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir != self.root => continue,
                Err(e) => return Err(Error::io(e)),
            };

            for entry in entries {
                let entry = entry.map_err(Error::io)?;
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if self.skips(name) {
                    continue;
                }

                // `file_type` reads `d_type` straight off the dirent where the
                // platform supplies it, so the test costs no extra syscall, and
                // it describes the link itself rather than its target.
                let file_type = match entry.file_type() {
                    Ok(value) => value,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io(e)),
                };
                if file_type.is_dir() {
                    stack.push(path);
                    continue;
                }
                if !file_type.is_file() {
                    // Fifos, sockets and devices are nothing a note links to.
                    if file_type.is_symlink() && !is_note(&path) && links_to_file(&path) {
                        others.push(path);
                    }
                    continue;
                }

                let admitted = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| self.admits_extension(ext));
                if !admitted {
                    others.push(path);
                    continue;
                }

                let metadata = match entry.metadata() {
                    Ok(value) => value,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io(e)),
                };
                if metadata.len() > self.max_file_size {
                    others.push(path);
                    continue;
                }
                notes.push(ScannedNote {
                    path,
                    size_bytes: metadata.len(),
                    identity: FileFingerprint::identity(&metadata),
                    modified: metadata.modified().ok(),
                });
            }
        }

        Ok(Walked { notes, others })
    }
}

/// Whether the symlink at `path` leads to a file.
fn links_to_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|target| target.is_file())
}

/// What [`ScanSpec::walk`] found.
pub(super) struct Walked {
    /// The files the configuration admits (by extension, up to
    /// `max_file_size`), with the metadata the walk read.
    pub(super) notes: Vec<ScannedNote>,
    /// Every other file in the vault: an image, a PDF, a note too large to
    /// index. Paths only, since nothing reads them.
    pub(super) others: Vec<PathBuf>,
}

impl Walked {
    /// The admitted files, and the vault's files that are not notes,
    /// admitted or not: what the link graph resolves a link against once no
    /// note answers to it ([`LinkGraph::set_attachments`]).
    pub(super) fn into_notes_and_attachments(self) -> (Vec<ScannedNote>, HashSet<PathBuf>) {
        let mut attachments: HashSet<PathBuf> = self
            .others
            .into_iter()
            .filter(|path| !is_note(path))
            .collect();
        attachments.extend(
            self.notes
                .iter()
                .filter(|note| !is_note(&note.path))
                .map(|note| note.path.clone()),
        );
        (self.notes, attachments)
    }
}

/// The bytes of the file at `path`, no more than `limit` of them.
///
/// A symlink there is followed only where `files` allows it
/// ([`VaultFiles`]). That is the one rule every read of a vault's notes
/// goes by, the indexing reads and a caller's alike.
pub(super) async fn read_bounded(
    files: &VaultFiles,
    path: &Path,
    limit: u64,
) -> std::io::Result<Vec<u8>> {
    let (files, path) = (files.clone(), path.to_owned());
    tokio::task::spawn_blocking(move || files.read(&path, limit))
        .await
        .map_err(std::io::Error::other)?
}

/// Read a note and fingerprint the exact revision that was read.
///
/// The fingerprint is taken before and after the read and kept only if it did
/// not move. A write landing inside that window would otherwise be recorded as
/// "already seen", and because the sweep compares against precisely this value
/// the note would then stay stale forever rather than for one interval. When
/// the two disagree the content still stands (it is a coherent snapshot of one
/// of the two revisions) but the fingerprint is dropped, which makes the next
/// sweep look again.
///
/// `expected` is a fingerprint the caller already holds, from the scan that
/// found the file, and passing it saves the leading stat.
///
/// A file that was read but isn't UTF-8 fails with `InvalidData` and keeps
/// the observation of the bytes that weren't text, so the caller can tell
/// that revision apart from the next one.
pub(super) async fn read_note_with_fingerprint(
    files: &VaultFiles,
    path: &Path,
    expected: Option<FileFingerprint>,
    limit: u64,
) -> NoteReadResult {
    let before = match expected {
        Some(fingerprint) => Some(fingerprint),
        None => FileFingerprint::observe(path).await,
    };
    let bytes = read_bounded(files, path, limit).await?;
    let (after, times) = match FileFingerprint::observe_with_times(path).await {
        Some((fingerprint, times)) => (Some(fingerprint), times),
        None => (None, FileTimes::default()),
    };
    let read_at = SystemTime::now();
    let observed = if before == after { after } else { None }
        .map(|fingerprint| Observed::at(fingerprint, read_at));
    match String::from_utf8(bytes) {
        Ok(content) => Ok(NoteRead {
            content,
            observed,
            times,
        }),
        Err(not_text) => Err(NoteReadError {
            error: std::io::Error::new(std::io::ErrorKind::InvalidData, not_text.utf8_error()),
            observed,
        }),
    }
}

/// What [`read_note_with_fingerprint`] returns.
pub(super) type NoteReadResult = std::result::Result<NoteRead, NoteReadError>;

/// Why [`read_note_with_fingerprint`] has no text to hand back.
#[derive(Debug)]
pub(super) struct NoteReadError {
    pub(super) error: std::io::Error,
    /// What was observed of the bytes that aren't text, when that is why the
    /// read failed. `None` for every other failure, and when the file
    /// changed during the read.
    pub(super) observed: Option<Observed>,
}

impl From<std::io::Error> for NoteReadError {
    fn from(error: std::io::Error) -> Self {
        Self {
            error,
            observed: None,
        }
    }
}

/// Parse what [`read_note_with_fingerprint`] read from `path`, with the
/// file's own created and modified times, which the parser can't know.
///
/// This is the one place the vault runs the Markdown parser, and it contains
/// a panic in it: the error says why the note can't be parsed, whether the
/// parser returned that or panicked. Notes are parsed in bulk (the first
/// scan, every sync after a write, a pull or an outside edit), so a panic
/// let through here ends the task parsing all of them, and one note the
/// parser has a bug for would keep the whole vault from opening.
///
/// The parser is handed shared borrows of the vault root and the note's text
/// and builds its result from nothing else, so a panic leaves no state
/// behind it for anyone to see half-updated. That is why the closure is
/// `UnwindSafe` as it stands, with nothing asserted. A stack overflow or an
/// allocation failure aborts the process and can't be caught here or
/// anywhere; the guards against those are the parser's depth limits and
/// `max_file_size`.
pub(super) fn parse_note(
    parser: &Parser,
    path: &Path,
    read: &NoteRead,
) -> std::result::Result<VaultFile, String> {
    let content = read.content.as_str();
    let parsed = std::panic::catch_unwind(|| {
        #[cfg(test)]
        panic_on_marker(content);
        parser.parse_file(path, content)
    });
    let mut file = match parsed {
        Ok(Ok(file)) => file,
        Ok(Err(Error::ParseError { reason })) => return Err(reason),
        Ok(Err(error)) => return Err(error.to_string()),
        Err(panic) => {
            return Err(format!(
                "the Markdown parser failed on this note: {}",
                turbovault_core::panic_message(panic.as_ref())
            ));
        }
    };
    read.times.stamp(&mut file);
    Ok(file)
}

/// A note holding this text makes its parse panic, in this crate's tests
/// only. It stands in for a bug in the Markdown parser, which has no input
/// that is both known to panic it and safe to keep in the repository.
#[cfg(test)]
pub(super) const PARSER_PANIC_MARKER: &str = "<!-- test: the parser panics on this note -->";

#[cfg(test)]
fn panic_on_marker(content: &str) {
    if content.contains(PARSER_PANIC_MARKER) {
        panic!("test parser panic");
    }
}

/// A parsed note and what its read observed, ready for the index.
pub(super) type ParsedNote = (PathBuf, VaultFile, Option<Observed>);

/// Why a note that was found has nothing to put in the index.
pub(super) enum NotIndexed {
    /// On disk, but nothing the index can hold: its bytes aren't text, or
    /// the parser fails on them.
    Skipped(Skipped),
    /// Not read this time: gone since it was found, or a failure to open it
    /// that may not be there on the next pass.
    Unread,
}

/// Parse one note's read for the index: the note and what its read observed,
/// or why the index can't hold it, with a warning that names the note.
pub(super) fn index_read(
    parser: &Parser,
    path: &Path,
    read: NoteReadResult,
) -> std::result::Result<(VaultFile, Option<Observed>), NotIndexed> {
    let skipped = match read {
        Ok(read) => match parse_note(parser, path, &read) {
            Ok(vault_file) => return Ok((vault_file, read.observed)),
            Err(reason) => Skipped {
                reason,
                observed: read.observed,
            },
        },
        Err(NoteReadError { error, observed })
            if error.kind() == std::io::ErrorKind::InvalidData =>
        {
            Skipped {
                reason: format!("this note is not valid UTF-8 text: {error}"),
                observed,
            }
        }
        Err(NoteReadError { error, .. }) => {
            // A note that vanished between being found and being read is
            // the vault changing underneath us, and the next pass sees that.
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("Failed to read {}: {}", path.display(), error);
            }
            return Err(NotIndexed::Unread);
        }
    };
    tracing::warn!("Skipping {}: {}", path.display(), skipped.reason);
    Err(NotIndexed::Skipped(skipped))
}

/// Parse a chunk of initialization's reads, in parallel and in order: the
/// notes that parsed, and the ones the index has to leave out.
pub(super) fn parse_reads(
    parser: &Parser,
    reads: Vec<(PathBuf, NoteReadResult)>,
) -> (Vec<ParsedNote>, Vec<(PathBuf, Skipped)>) {
    let indexed: Vec<_> = reads
        .into_par_iter()
        .map(|(file_path, read)| {
            let indexed = index_read(parser, &file_path, read);
            (file_path, indexed)
        })
        .collect();
    let mut parsed = Vec::with_capacity(indexed.len());
    let mut skipped = Vec::new();
    for (file_path, indexed) in indexed {
        match indexed {
            Ok((vault_file, observed)) => parsed.push((file_path, vault_file, observed)),
            Err(NotIndexed::Skipped(note)) => skipped.push((file_path, note)),
            Err(NotIndexed::Unread) => {}
        }
    }
    (parsed, skipped)
}

/// The note cache and link graph for the vault at `root`, from its parsed
/// notes and the listing of its other files.
///
/// Two passes: every note is added to the graph before any link is resolved,
/// so each link is resolved once, against the whole vault.
pub(super) fn build_index(
    root: PathBuf,
    parsed: Vec<ParsedNote>,
    attachments: HashSet<PathBuf>,
) -> (HashMap<PathBuf, CacheEntry>, LinkGraph) {
    let mut cache = HashMap::with_capacity(parsed.len());
    let mut graph = LinkGraph::with_root(root);
    let mut in_order = Vec::with_capacity(parsed.len());

    for (file_path, vault_file, observed) in parsed {
        tracing::debug!(
            "Parsed {}: {} links extracted",
            file_path.display(),
            vault_file.links.len()
        );
        if let Err(e) = graph.add_file(&vault_file) {
            tracing::warn!("Graph add_file failed for {}: {}", file_path.display(), e);
        }
        let file = Arc::new(vault_file);
        in_order.push(Arc::clone(&file));
        cache.insert(file_path, CacheEntry { file, observed });
    }
    graph.set_attachments(attachments);

    for vault_file in &in_order {
        if let Err(e) = graph.update_links(vault_file) {
            tracing::warn!("Graph update_links failed: {}", e);
        }
    }
    (cache, graph)
}

/// What [`read_note_with_fingerprint`] read.
pub(super) struct NoteRead {
    pub(super) content: String,
    /// `None` when the note changed during the read, so the next sweep
    /// looks again.
    pub(super) observed: Option<Observed>,
    pub(super) times: FileTimes,
}

impl VaultManager {
    /// Initialize vault by scanning all files
    #[instrument(skip(self), name = "vault_initialize")]
    pub async fn initialize(&self) -> Result<()> {
        tracing::info!("Starting vault initialization for: {:?}", self.vault_path);

        // Scan for markdown files, keeping the metadata the scan already read:
        // it becomes each cache entry's fingerprint, so the first freshness
        // sweep after startup compares against the same observation the graph
        // was built from and reports nothing. The walk is blocking I/O, so it
        // runs on the blocking pool.
        let spec = Arc::clone(&self.scan_spec);
        let scanned = tokio::task::spawn_blocking(move || spec.walk())
            .await
            .map_err(|e| Error::other(format!("vault scan task failed: {e}")))??;
        let (scanned, attachments) = scanned.into_notes_and_attachments();
        tracing::info!("Found {} markdown files", scanned.len());

        // Notes only, matching `sync_index`. Caching an admitted-but-not-a-
        // note file here (a `.txt`, a `.canvas`) would put it somewhere no
        // applier ever updates it, so every freshness sweep would report it
        // changed again.
        //
        // The reads overlap, since each one is independent and waiting on them
        // one at a time is most of what startup costs on a large vault or a
        // slow disk. `buffered` hands them back in scan order, so the cache and
        // graph are built in the same order as before.
        //
        // Parsing is CPU work, seconds of it on a large vault, so each chunk
        // of reads is parsed in parallel on the blocking pool, and only its
        // parsed notes are kept: the whole vault's raw text is never held at
        // once.
        self.refresh_canvases(&scanned, true).await;
        let mut notes = scanned
            .into_iter()
            .filter(|note| is_note(&note.path))
            .peekable();
        let parser = Arc::new(Parser::new(self.vault_path.clone()));
        let mut parsed = Vec::new();
        let mut skipped = HashMap::new();
        while notes.peek().is_some() {
            // Bound raw input by bytes as well as file count. A single
            // configured large file always makes progress.
            let mut group = Vec::new();
            let mut bytes = 0u64;
            while let Some(next) = notes.peek() {
                if !group.is_empty()
                    && (group.len() == INITIAL_PARSE_CHUNK
                        || bytes.saturating_add(next.size_bytes) > 32 * 1024 * 1024)
                {
                    break;
                }
                bytes = bytes.saturating_add(next.size_bytes);
                group.push(notes.next().expect("peeked"));
            }
            let chunk = futures::stream::iter(group)
                .map(|note| async move {
                    let read = read_note_with_fingerprint(
                        &self.files,
                        &note.path,
                        Some(note.fingerprint()),
                        self.config.max_file_size.min(note.size_bytes),
                    )
                    .await;
                    (note.path, read)
                })
                .buffered(INITIAL_READ_CONCURRENCY)
                .collect::<Vec<_>>()
                .await;
            let parser = Arc::clone(&parser);
            let (notes, left_out) =
                tokio::task::spawn_blocking(move || parse_reads(&parser, chunk))
                    .await
                    .map_err(|e| Error::other(format!("vault parse task failed: {e}")))?;
            parsed.extend(notes);
            skipped.extend(left_out);
        }

        // Linking builds the cache and graph off to the side, on the blocking
        // pool too. Neither lock is held until they are swapped in.
        let root = self.vault_path.clone();
        let (cache, graph) =
            tokio::task::spawn_blocking(move || build_index(root, parsed, attachments))
                .await
                .map_err(|e| Error::other(format!("vault index task failed: {e}")))?;

        tracing::info!(
            "Vault initialization complete. Graph now has {} files, {} links",
            graph.node_count(),
            graph.edge_count()
        );
        if !skipped.is_empty() {
            tracing::warn!(
                "{} note(s) could not be indexed and were skipped; validate_vault lists them",
                skipped.len()
            );
        }
        let mut cache_guard = self.file_cache.write().await;
        let mut graph_guard = self.link_graph.write().await;
        *cache_guard = cache;
        *graph_guard = graph;
        *self.skipped() = skipped;

        Ok(())
    }

    /// The notes the scan finds that the index doesn't hold. Held only for a
    /// map operation, never across an await.
    pub(super) fn skipped(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Skipped>> {
        self.skipped.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The notes that are in the vault but not in its index, with the reason
    /// for each, ordered by path, after the freshness gate.
    ///
    /// A note is skipped when its bytes aren't UTF-8 or the Markdown parser
    /// fails on it. The note cache, the link graph and everything built from
    /// them (search, similarity, the graph tools) leave it out. The file is
    /// still in the vault: a scan lists it, and it can be read and written.
    /// It is tried again whenever the file changes.
    pub async fn skipped_notes(&self) -> Vec<SkippedNote> {
        self.ensure_fresh().await;
        let mut notes: Vec<SkippedNote> = self
            .skipped()
            .iter()
            .map(|(path, skipped)| SkippedNote {
                path: path.clone(),
                reason: skipped.reason.clone(),
            })
            .collect();
        notes.sort_by(|a, b| a.path.cmp(&b.path));
        notes
    }

    /// Scan for markdown files in vault
    #[cfg(test)]
    pub(super) fn scan_files(&self) -> Result<Vec<PathBuf>> {
        Ok(self
            .scan_files_with_metadata()?
            .into_iter()
            .map(|entry| entry.path)
            .collect())
    }

    /// Scan for markdown files, keeping the metadata the scan already reads.
    ///
    /// The size filter stats every candidate anyway, so returning that stat
    /// costs nothing. Consumers that maintain their own derived state — a
    /// search or vector index — can diff `(size_bytes, modified)` against what
    /// they stored and re-read only what actually changed, instead of reading
    /// every note to discover that most of them did not. It is the same
    /// comparison [`Self::ensure_fresh`] makes for the manager's own state.
    pub fn scan_vault_with_metadata(&self) -> Result<Vec<ScannedNote>> {
        self.scan_files_with_metadata()
    }

    pub(super) fn scan_files_with_metadata(&self) -> Result<Vec<ScannedNote>> {
        Ok(self.scan_spec.walk()?.notes)
    }

    /// Insert a parsed `VaultFile` into the note cache alongside the
    /// fingerprint of the revision it was parsed from.
    ///
    /// Recording the fingerprint here is what keeps the freshness sweep quiet
    /// about this process's own writes: the next scan finds exactly what this
    /// entry says it saw, so the note never enters the diff.
    pub(super) async fn insert_cache_entry(
        &self,
        path: PathBuf,
        file: VaultFile,
        observed: Option<Observed>,
    ) {
        let mut cache = self.file_cache.write().await;
        let file = Arc::new(file);
        cache.insert(path, CacheEntry { file, observed });
    }

    /// [`parse_note`] with this manager's parser, as a parse error.
    pub(super) fn parse_read(&self, path: &Path, read: &NoteRead) -> Result<VaultFile> {
        parse_note(&self.parser, path, read).map_err(Error::parse_error)
    }

    /// Bring the link graph + note cache into agreement with a substrate
    /// apply's verdict on which paths are now present (design R7 — one
    /// post-apply sync shared by `write_file`/`delete_file`/`move_file`,
    /// replacing their three near-duplicate pre-M3a graph/cache blocks).
    ///
    /// Markdown-only, mirroring pre-M3a `write_file`'s `is_markdown` guard:
    /// the link graph and note cache model *notes*, so attachments and other
    /// non-note artifacts are never graph nodes. (Pre-M3a `move_file` did
    /// not apply this guard on its insert side — any UTF-8-decodable file
    /// was cached regardless of extension; this unifies on the stricter,
    /// already-established `write_file` behavior. No existing caller relies
    /// on a non-markdown file appearing in the cache after a move.)
    ///
    /// A changed file that is not a note has no node, but a note may link
    /// or embed it, so the graph's listing of such files follows it too.
    pub(super) async fn sync_index(&self, changed: &[(String, bool)]) -> bool {
        let mut notes: Vec<(PathBuf, bool)> = Vec::new();
        let mut others: Vec<PathBuf> = Vec::new();
        for (rel_path, present) in changed {
            let full_path = self.vault_path.join(rel_path);
            if is_note(&full_path) {
                notes.push((full_path, *present));
            } else {
                others.push(full_path);
            }
        }
        if !changed.is_empty() {
            self.advance_generation();
        }
        for path in others.iter().filter(|p| is_canvas_path(p)) {
            self.sync_canvas(path).await;
        }
        self.sync_attachments_at(others).await;
        if notes.is_empty() {
            // Canvases and attachments are published; say so, as the end of
            // a note sync does.
            if !changed.is_empty() {
                self.advance_generation();
            }
            return true;
        }

        // Where each note stands on disk, read with overlapping I/O: a pull
        // or a sync that changes thousands of notes would otherwise wait on
        // each read in turn. `buffered` keeps them in the order reported.
        let spec = Arc::clone(&self.scan_spec);
        let folds_names = self.folds_names();
        let reads = futures::stream::iter(notes)
            .map(|(full_path, present)| {
                let spec = Arc::clone(&spec);
                async move {
                    let path = full_path.clone();
                    let in_scope = tokio::task::spawn_blocking(move || {
                        // A note reported gone that still opens may be the
                        // same file under a new spelling: on a filesystem
                        // that folds names, `plan.md` opens `Plan.md`. Then
                        // this name is gone, and nothing a walk would find.
                        spec.admits(&path)
                            && (present
                                || !folds_names
                                || paths::stored_spelling(&spec.root, path.clone()) == path)
                    })
                    .await
                    .unwrap_or(false);
                    let read = if present && in_scope {
                        Some(
                            read_note_with_fingerprint(
                                &self.files,
                                &full_path,
                                None,
                                self.config.max_file_size,
                            )
                            .await,
                        )
                    } else {
                        None
                    };
                    (full_path, in_scope, read)
                }
            })
            .buffered(self.read_concurrency());
        futures::pin_mut!(reads);
        let mut complete = true;
        let mut observed = Vec::new();
        let mut bytes = 0;
        while let Some(item) = reads.next().await {
            if let Some(Ok(read)) = &item.2 {
                bytes += read.content.len();
            }
            observed.push(item);
            if bytes >= 32 * 1024 * 1024 || observed.len() >= SYNC_CHUNK {
                complete &= self.publish_notes(std::mem::take(&mut observed)).await;
                bytes = 0;
            }
        }
        if !observed.is_empty() {
            complete &= self.publish_notes(observed).await;
        }
        self.advance_generation();
        complete
    }

    pub(super) fn read_concurrency(&self) -> usize {
        (64 * 1024 * 1024 / self.config.max_file_size.max(1))
            .clamp(1, INITIAL_READ_CONCURRENCY as u64) as usize
    }

    async fn publish_notes(&self, observed: Vec<(PathBuf, bool, Option<NoteReadResult>)>) -> bool {
        let mut complete = true;
        // Parsing is CPU work; it runs on the blocking pool, notes in
        // parallel, and comes back in the same order.
        let parser = Parser::new(self.vault_path.clone());
        let updates = tokio::task::spawn_blocking(move || {
            observed
                .into_par_iter()
                .map(|(full_path, in_scope, read)| {
                    let update = match read {
                        Some(read) => match index_read(&parser, &full_path, read) {
                            Ok((vault_file, observed)) => {
                                IndexUpdate::Upsert(Arc::new(vault_file), observed)
                            }
                            // Whatever the index held of this note was
                            // parsed from bytes that are no longer there.
                            Err(NotIndexed::Skipped(skipped)) => IndexUpdate::Exclude(skipped),
                            Err(NotIndexed::Unread) => IndexUpdate::Skip,
                        },
                        // Re-check disk state before evicting: `sync_index`
                        // runs after `substrate.apply()` has already released
                        // its write-lock, so a concurrent blind write that
                        // recreated this path can land between this apply's
                        // completion and this eviction. If the path exists
                        // again, this "removed" notification is stale, so skip it
                        // and let the write that recreated the path reconcile
                        // the cache via its own present=true branch, instead of
                        // clobbering a legitimately present file.
                        // ponytail: narrows the race (check-then-evict is still
                        // not atomic with the recreating write) rather than
                        // closing it outright; a full fix serializes sync_index
                        // with apply() per path, add if this ever proves
                        // observable in practice.
                        //
                        // A note that is there but out of the scan's reach
                        // (too large, behind a symlinked folder, or stored
                        // under another spelling of its name) is evicted
                        // however it was reported, so the cache never holds
                        // what a sweep can't find.
                        None if in_scope => IndexUpdate::Skip,
                        None => IndexUpdate::Remove,
                    };
                    (full_path, update)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("index sync task failed, derived state unchanged: {e}");
            complete = false;
            Vec::new()
        });

        // Applied in the order reported, a chunk per hold of the graph and of
        // the cache, so readers wait on a bounded slice of a large batch.
        let mut updates = updates.into_iter();
        loop {
            let chunk: Vec<(PathBuf, IndexUpdate)> = updates.by_ref().take(SYNC_CHUNK).collect();
            if chunk.is_empty() {
                break;
            }
            {
                let mut graph = self.link_graph.write().await;
                for (full_path, update) in &chunk {
                    match update {
                        IndexUpdate::Upsert(vault_file, _) => {
                            if let Err(e) = graph.add_file(vault_file) {
                                complete = false;
                                tracing::warn!(
                                    "Graph add_file failed for {}: {}",
                                    full_path.display(),
                                    e
                                );
                            }
                            if let Err(e) = graph.update_links(vault_file) {
                                complete = false;
                                tracing::warn!(
                                    "Graph update_links failed for {}: {}",
                                    full_path.display(),
                                    e
                                );
                            }
                        }
                        IndexUpdate::Remove | IndexUpdate::Exclude(_) => {
                            let _ = graph.remove_file(full_path);
                        }
                        IndexUpdate::Skip => complete = false,
                    }
                }
            }
            let mut excluded = Vec::new();
            let mut settled = Vec::new();
            {
                let mut cache = self.file_cache.write().await;
                for (full_path, update) in chunk {
                    match update {
                        IndexUpdate::Upsert(file, observed) => {
                            cache.insert(full_path.clone(), CacheEntry { file, observed });
                            settled.push(full_path);
                        }
                        IndexUpdate::Remove => {
                            cache.remove(&full_path);
                            settled.push(full_path);
                        }
                        IndexUpdate::Exclude(skipped) => {
                            cache.remove(&full_path);
                            excluded.push((full_path, skipped));
                        }
                        IndexUpdate::Skip => {}
                    }
                }
            }
            // A note is in the cache or among the skipped, never both, and
            // one that is gone is in neither.
            let mut skipped = self.skipped();
            for full_path in settled {
                skipped.remove(&full_path);
            }
            skipped.extend(excluded);
        }
        complete
    }

    /// Bring the link graph's listing of files that are not notes into line
    /// with what a walk just found.
    ///
    /// The first listing is taken as found. After that, each path the walk
    /// and the graph disagree on is looked at again on disk: a write
    /// through this process may have landed after the walk passed it, and
    /// its own sync has already told the graph.
    pub(super) async fn sync_attachments(&self, attachments: HashSet<PathBuf>) {
        let differing = self
            .link_graph
            .read()
            .await
            .attachments_differing(&attachments);
        match differing {
            Some(paths) => self.sync_attachments_at(paths).await,
            None => self.link_graph.write().await.set_attachments(attachments),
        }
    }

    /// Bring the link graph's listing into line for each of `paths`, files
    /// that are not notes and were just written, moved or removed: listed
    /// when the file is there now, taken out when it is not. Disk decides,
    /// as it does for a note reported gone.
    pub(super) async fn sync_attachments_at(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let spec = Arc::clone(&self.scan_spec);
        let found = tokio::task::spawn_blocking(move || {
            paths
                .into_iter()
                .map(|path| {
                    let present = spec.holds_attachment(&path);
                    (path, present)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let mut graph = self.link_graph.write().await;
        for (path, present) in found {
            graph.attachment_changed(&path, present);
        }
    }

    /// The graph handle, NOT self-flushing. The reindex/drain machinery
    /// (`flush_reindex`/`apply_commit_diff`) needs it raw: `flush_reindex`
    /// already holds the queue's flush lock while draining, so routing it
    /// through [`Self::link_graph_flushed`] would re-enter that lock and
    /// deadlock.
    pub(crate) fn graph_handle(&self) -> Arc<RwLock<LinkGraph>> {
        Arc::clone(&self.link_graph)
    }

    /// Self-flushing link-graph accessor (see `get_backlinks`): passes the
    /// freshness gate before handing back the graph handle, so every reader
    /// gets the same coherence guarantee as `get_backlinks`/`get_stats`/etc.
    /// without each call site having to remember to flush itself.
    pub async fn link_graph_flushed(&self) -> Arc<RwLock<LinkGraph>> {
        self.ensure_fresh().await;
        self.graph_handle()
    }

    /// Parse a single file and return VaultFile
    #[instrument(skip_all, name = "vault_parse_file")]
    pub async fn parse_file(&self, path: &Path) -> Result<VaultFile> {
        let full_path = self.resolve_path(path)?;
        let read =
            read_note_with_fingerprint(&self.files, &full_path, None, self.config.max_file_size)
                .await
                .map_err(|e| Error::io_at(self.relative_path(&full_path), e.error))?;
        self.parse_read(&full_path, &read)
    }

    /// Synchronize one note's on-disk state into the parsed cache and link graph.
    ///
    /// This is used after an external transactional operation, such as rollback,
    /// that creates, rewrites, or removes a note without going through the normal
    /// `write_file`/`delete_file` paths.
    pub async fn refresh_file_state(&self, path: &Path) -> Result<()> {
        let full_path = self.resolve_path(path)?;
        // Bumped on both sides of the work. The first tells a plan in flight
        // that the vault is changing. The second is the one derived caches
        // trust: the generation names state that is already published, so a
        // reader that builds from the old graph under the first number is
        // discarded when the second arrives.
        self.advance_generation();
        let result = self.publish_file_state(full_path).await;
        self.advance_generation();
        result
    }

    async fn publish_file_state(&self, full_path: PathBuf) -> Result<()> {
        if is_canvas_path(&full_path) {
            self.sync_canvas(&full_path).await;
        }
        if !is_note(&full_path) {
            // No node or cache entry, but notes may link to it.
            self.sync_attachments_at(vec![full_path]).await;
            return Ok(());
        }
        match read_note_with_fingerprint(&self.files, &full_path, None, self.config.max_file_size)
            .await
        {
            Ok(read) => {
                let vault_file = self.parse_read(&full_path, &read)?;
                {
                    let mut graph = self.link_graph.write().await;
                    graph.add_file(&vault_file)?;
                    graph.update_links(&vault_file)?;
                }
                self.insert_cache_entry(full_path, vault_file, read.observed)
                    .await;
                Ok(())
            }
            Err(error) if error.error.kind() == std::io::ErrorKind::NotFound => {
                {
                    let mut graph = self.link_graph.write().await;
                    let _ = graph.remove_file(&full_path);
                }
                self.file_cache.write().await.remove(&full_path);
                Ok(())
            }
            Err(error) => Err(Error::io(error.error)),
        }
    }

    /// Scan vault and return list of all markdown files
    #[instrument(skip(self), name = "vault_scan")]
    pub async fn scan_vault(&self) -> Result<Vec<PathBuf>> {
        let spec = Arc::clone(&self.scan_spec);
        tokio::task::spawn_blocking(move || {
            Ok(spec.walk()?.notes.into_iter().map(|n| n.path).collect())
        })
        .await
        .map_err(|e| Error::other(format!("vault scan failed: {e}")))?
    }

    /// Return clones of all `VaultFile` objects currently in the in-memory cache.
    ///
    /// The cache is populated during `initialize()` and kept up-to-date on every
    /// write/delete/move. Callers that only need parsed metadata (frontmatter, links)
    /// and can tolerate up-to-millisecond staleness should prefer this over
    /// `scan_vault()` + `parse_file()`, which issues a filesystem scan and N file
    /// reads on every call.
    ///
    /// Each note is copied in full; [`Self::cached_notes`] shares them instead.
    pub async fn all_cached_vault_files(&self) -> Vec<VaultFile> {
        let cache = self.file_cache.read().await;
        cache.values().map(|e| VaultFile::clone(&e.file)).collect()
    }

    /// Every note in the cache, shared rather than copied, without passing
    /// the freshness gate. Most readers want [`Self::notes_validated`].
    pub async fn cached_notes(&self) -> Vec<Arc<VaultFile>> {
        let cache = self.file_cache.read().await;
        cache.values().map(|e| Arc::clone(&e.file)).collect()
    }

    /// The cached note at `path` (absolute, as the cache keys it), shared,
    /// without passing the freshness gate.
    pub async fn cached_note(&self, path: &Path) -> Option<Arc<VaultFile>> {
        let cache = self.file_cache.read().await;
        cache.get(path).map(|e| Arc::clone(&e.file))
    }

    /// Every note, after the freshness gate, shared rather than copied: the
    /// same notes as [`Self::vault_files_validated`] without copying the
    /// vault on every call.
    pub async fn notes_validated(&self) -> Vec<Arc<VaultFile>> {
        self.ensure_fresh().await;
        self.cached_notes().await
    }

    /// Return every cached vault file, after bringing the cache into agreement
    /// with disk.
    ///
    /// Thin wrapper over [`Self::ensure_fresh`] plus
    /// [`Self::all_cached_vault_files`], and that is the point: it used to run
    /// its own per-call mtime sweep over the entries it already held, which
    /// meant it could never discover a note created outside this process, and
    /// meant a burst of tool calls paid for one scan each. Sharing the gate
    /// fixes both, and lines this view up with the link graph and the search
    /// index rather than letting each drift on its own schedule.
    pub async fn vault_files_validated(&self) -> Vec<VaultFile> {
        self.ensure_fresh().await;
        self.all_cached_vault_files().await
    }
}
