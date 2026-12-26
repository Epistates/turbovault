//! Keep only reference lists, not the whole canvas. Resolve against the
//! current graph so a newly added alias or closer name takes effect too.
use super::*;
use turbovault_parser::{CanvasReference, parse_canvas};

#[derive(PartialEq)]
pub(super) struct CanvasEntry {
    fingerprint: Option<FileFingerprint>,
    pub(super) references: Option<Arc<[CanvasReference]>>,
}

pub(super) fn is_canvas_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("canvas"))
}

#[derive(Default)]
pub(super) struct CanvasIndex {
    generation: u64,
    file_cards: HashMap<String, Vec<String>>,
    text: HashMap<PathBuf, Vec<String>>,
}

fn card_key(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let stripped = normalized.trim_start_matches('/').trim_start_matches("./");
    turbovault_core::fold_file_name(stripped)
}

impl CanvasIndex {
    fn incoming(&self, path: &Path, relative: &str) -> Vec<String> {
        let mut found = self.text.get(path).cloned().unwrap_or_default();
        if let Some(cards) = self.file_cards.get(&card_key(relative)) {
            found.extend_from_slice(cards);
        }
        found.sort_unstable();
        found.dedup();
        found
    }
}

impl VaultManager {
    /// Incoming canvas links in this generation. File cards use vault paths.
    /// Text links use the same folder-aware resolver as note links.
    pub async fn incoming_canvases(&self, target: &Path) -> Vec<String> {
        self.ensure_fresh().await;
        let relative = self.relative_path(target);
        let generation = self.index_generation();
        if let Some(index) = self.canvas_index.read().await.as_ref()
            && index.generation == generation
        {
            return index.incoming(target, &relative);
        }
        let references = self.canvas_references().await;
        let mut index = CanvasIndex {
            generation,
            ..Default::default()
        };
        {
            let graph = self.link_graph.read().await;
            for (source, refs) in references {
                let Some(refs) = refs else { continue };
                let canvas = self.relative_path(&source);
                for reference in refs.iter() {
                    match reference {
                        CanvasReference::File { path, .. }
                        | CanvasReference::Background { path, .. } => {
                            index
                                .file_cards
                                .entry(card_key(path))
                                .or_default()
                                .push(canvas.clone());
                        }
                        CanvasReference::Text { link, .. } => {
                            if let Some(path) = graph.resolve_from(&source, &link.target) {
                                index
                                    .text
                                    .entry(path.clone())
                                    .or_default()
                                    .push(canvas.clone());
                            }
                        }
                    }
                }
            }
        }
        let found = index.incoming(target, &relative);
        if self.index_generation() == generation {
            *self.canvas_index.write().await = Some(index);
        }
        found
    }

    pub(super) async fn sync_canvas(&self, path: &Path) {
        if !self.scan_spec.admits(path) {
            if self.canvases.write().await.remove(path).is_some() {
                self.advance_generation();
            }
            return;
        }
        let fingerprint = FileFingerprint::observe(path).await;
        let references = match self.read_file(path).await {
            Ok(raw) => tokio::task::spawn_blocking(move || {
                parse_canvas(&raw).ok().map(|c| Arc::from(c.references()))
            })
            .await
            .ok()
            .flatten(),
            Err(_) => None,
        };
        let next = CanvasEntry {
            fingerprint,
            references,
        };
        let mut cache = self.canvases.write().await;
        if cache.get(path) != Some(&next) {
            cache.insert(path.to_owned(), next);
            self.advance_generation();
        }
    }

    pub(super) async fn refresh_canvases(&self, files: &[ScannedNote], verify: bool) {
        let mut stale = Vec::new();
        {
            let mut cache = self.canvases.write().await;
            let mut seen = HashSet::new();
            for file in files.iter().filter(|n| is_canvas_path(&n.path)) {
                seen.insert(&file.path);
                if verify
                    || file.identity.is_none()
                    || cache.get(&file.path).is_none_or(|old| {
                        old.references.is_none() || old.fingerprint != Some(file.fingerprint())
                    })
                {
                    stale.push(&file.path);
                }
            }
            let before = cache.len();
            cache.retain(|path, _| seen.contains(path));
            if cache.len() != before {
                self.advance_generation();
            }
        }
        for path in stale {
            self.sync_canvas(path).await;
        }
    }

    /// Snapshot of admitted canvas paths and their parsed references.
    /// None means the canvas could not be read or parsed.
    pub async fn canvas_references(&self) -> Vec<(PathBuf, Option<Arc<[CanvasReference]>>)> {
        let mut entries: Vec<_> = self
            .canvases
            .read()
            .await
            .iter()
            .map(|(p, c)| (p.clone(), c.references.clone()))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries
    }
}
