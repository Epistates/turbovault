//! Working-tree materialization (GWS.5): make the working tree match a commit.
//!
//! After the ref advances (GWS.3), the working tree is stale — the substrate's
//! truth is the commit graph, and the working tree is a materialized *view* of
//! HEAD. This step writes a commit's bytes for the touched paths into the
//! working tree (atomic **temp + rename** per file; removals deleted) and syncs
//! the index to the commit's tree so `git status` stays clean.
//!
//! The operation is **idempotent**: re-running it re-writes HEAD's content, so
//! it doubles as the crash/partial-failure **resync** ("advance ref, then write
//! file" is two steps; if the second is interrupted, re-materialize). The
//! per-worktree commit mutex (GWS.6) serializes concurrent materializations,
//! which contend on the shared index.

use crate::error::{Error, Result};
use crate::repo::VaultRepo;
use git2::Oid;
use std::path::Path;
use tracing::instrument;
use turbovault_core::Precondition;

/// A marker in the git directory naming a commit's parent and its paths,
/// written just before the ref moves and removed once the commit is in the
/// working tree. Finding it means a write may have landed a commit without
/// finishing that, because writing the files or the index failed (another
/// git process holding `index.lock`, a full disk) or the process stopped.
pub(crate) const RESYNC_MARKER: &str = "turbovault-resync";

/// A tree entry's blob and file mode.
type Entry = (Oid, i32);

impl VaultRepo {
    /// Record that `paths` are about to move from `parent` to a new commit.
    /// Call under the commit lock, before the ref moves.
    pub(crate) fn mark_resync(&self, parent: Option<Oid>, paths: &[String]) -> Result<()> {
        let mut body = parent.map_or_else(|| "unborn".to_string(), |oid| oid.to_string());
        for path in paths {
            body.push('\0');
            body.push_str(path);
        }
        std::fs::write(self.git().path().join(RESYNC_MARKER), body)?;
        Ok(())
    }

    fn read_resync_marker(&self) -> Result<Option<(Option<Oid>, Vec<String>)>> {
        let body = match std::fs::read_to_string(self.git().path().join(RESYNC_MARKER)) {
            Ok(body) => body,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut fields = body.split('\0');
        let parent = match fields.next() {
            Some("unborn") | None => None,
            Some(hex) => Some(Oid::from_str(hex)?),
        };
        Ok(Some((parent, fields.map(str::to_string).collect())))
    }

    /// Finish a write an earlier call or process left half done: if its
    /// commit landed, write the commit's version of each of its paths to the
    /// working tree and the index. Takes the commit lock; call it once a
    /// repository is opened, before anything reads the working tree as HEAD.
    pub fn recover_interrupted_write(&self) -> Result<()> {
        self.with_commit_lock(|| self.finish_interrupted_write())
    }

    /// [`Self::recover_interrupted_write`], for a caller already holding the
    /// commit lock.
    pub(crate) fn finish_interrupted_write(&self) -> Result<()> {
        let Some((parent, paths)) = self.read_resync_marker()? else {
            return Ok(());
        };
        let head = self.head_oid();
        if head != parent {
            self.carry_paths(parent, head, &paths).map_err(|error| {
                Error::other(format!(
                    "an earlier write's commit landed but is not in the working tree yet, \
                     and finishing it failed: {error}"
                ))
            })?;
        }
        self.clear_resync_marker()
    }

    pub(crate) fn clear_resync_marker(&self) -> Result<()> {
        match std::fs::remove_file(self.git().path().join(RESYNC_MARKER)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Bring `paths` in the working tree and index from commit `old` to
    /// commit `new`, where they still hold `old`'s version. A file or index
    /// entry holding anything else changed after the write and is the
    /// user's; it's left alone, and shows as a local change against `new`.
    fn carry_paths(&self, old: Option<Oid>, new: Option<Oid>, paths: &[String]) -> Result<()> {
        let repo = self.git();
        let workdir = repo
            .workdir()
            .ok_or_else(|| Error::other("bare repository has no working tree"))?
            .to_path_buf();
        let old_tree = old.map(|c| repo.find_commit(c)?.tree()).transpose()?;
        let new_tree = new.map(|c| repo.find_commit(c)?.tree()).transpose()?;
        let mut index = self.index_from_disk()?;

        for rel in paths {
            let old_entry = entry_at(old_tree.as_ref(), rel)?;
            let new_entry = entry_at(new_tree.as_ref(), rel)?;
            let target = checked_target(&workdir, rel)?;

            let on_disk = self.working_blob(rel, &target)?;
            let file_is_new = if on_disk == Some(new_entry.map(|e| e.0)) {
                true
            } else if on_disk == Some(old_entry.map(|e| e.0)) {
                match new_entry {
                    Some((blob, _)) => {
                        turbovault_core::write_atomic(&target, repo.find_blob(blob)?.content())?
                    }
                    None => std::fs::remove_file(&target)?,
                }
                true
            } else {
                false
            };

            let staged = index.get_path(Path::new(rel), 0).map(|entry| entry.id);
            if staged != old_entry.map(|e| e.0) && staged != new_entry.map(|e| e.0) {
                continue;
            }
            match new_entry {
                Some((blob, mode)) if !file_is_new => {
                    index.add(&unstated_entry(rel, blob, mode))?;
                }
                entry => stage(&mut index, rel, entry)?,
            }
        }
        index.write()?;
        Ok(())
    }

    /// What working-tree path `rel` (at `target`) holds: `Some(Some(blob))`
    /// for a regular file, the blob Git would store for it, `Some(None)` for
    /// nothing, and `None` for anything else (a directory or a symlink),
    /// which is never overwritten.
    fn working_blob(&self, rel: &str, target: &Path) -> Result<Option<Option<Oid>>> {
        match std::fs::symlink_metadata(target) {
            Ok(metadata) if metadata.file_type().is_file() => Ok(Some(Some(
                self.content_token(rel, &std::fs::read(target)?)?,
            ))),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Some(None)),
            Err(error) => Err(error.into()),
        }
    }

    /// The repository's index as `.git/index` holds it now.
    ///
    /// libgit2 keeps the index it loaded on the repository handle and never
    /// reads the file again by itself, so a handle kept for the life of the
    /// process would go on seeing the index as it was at its first write. A
    /// `git commit` or `git add` from another process since then would be
    /// invisible: the staged check would refuse every write after an outside
    /// commit, and writing the stale copy back would unstage what the user
    /// staged. Call under the commit lock, right before using the index.
    fn index_from_disk(&self) -> Result<git2::Index> {
        let mut index = self.git().index()?;
        index.read(true)?;
        Ok(index)
    }

    /// Refuse a commit when any touched working-tree path does not currently
    /// match the commit it is based on. This protects untracked files and
    /// unsaved/manual edits from being overwritten during materialization.
    /// Call while holding the commit lock.
    pub(crate) fn ensure_worktree_matches_commit(
        &self,
        base: Option<Oid>,
        paths: &[String],
    ) -> Result<()> {
        self.outside_edits(base, paths, &[], &[]).map(|_| ())
    }

    /// The changes made outside TurboVault, and not committed, to the
    /// working files of `paths` (a person editing a note in Obsidian, or
    /// creating one), that the write may commit first: `(path, bytes)` for
    /// each touched path whose working file differs from `base` (a commit)
    /// and whose precondition is an `ExpectBlob` naming the file's bytes as
    /// they are now, or which is in `carried`, the sources of the plan's
    /// renames, whose bytes move as they are. Either way the write is based
    /// on the person's edit and loses none of it, so the edit is committed
    /// on its own and the write lands after it.
    ///
    /// Anything else in the way refuses the write, leaving the working tree
    /// as it is: a change staged anywhere (the user's `git add` means "not
    /// yet"), a working file that differs with any other precondition, and
    /// a path that isn't a regular file. Call while holding the commit lock.
    pub(crate) fn outside_edits(
        &self,
        base: Option<Oid>,
        paths: &[String],
        preconditions: &[(String, Precondition)],
        carried: &[&str],
    ) -> Result<Vec<(String, Vec<u8>)>> {
        let repo = self.git();
        let tree = match base {
            Some(oid) => Some(repo.find_commit(oid)?.tree()?),
            None => None,
        };
        // Staged changes are where the index differs from the base tree.
        // Comparing the two reads no working-tree file, so the check costs
        // the same however many notes the vault holds (a full status would
        // stat every file, and hash any whose stat the index lacks).
        let index = self.index_from_disk()?;
        let staged = repo.diff_tree_to_index(tree.as_ref(), Some(&index), None)?;
        if staged.deltas().len() > 0 {
            return Err(Error::concurrency(
                "Git index contains staged changes; commit or unstage them before a TurboVault write",
            ));
        }
        let workdir = repo
            .workdir()
            .ok_or_else(|| Error::other("bare repository has no working tree"))?;

        let mut edits = Vec::new();
        for rel in paths {
            let expected = entry_at(tree.as_ref(), rel)?.map(|(blob, _)| blob);
            let target = workdir.join(rel);
            let bytes = match std::fs::symlink_metadata(&target) {
                // A path the commit doesn't have, opening a file stored under
                // another spelling of its name: on a filesystem that folds
                // names, `Plan.md` opens `plan.md`. That file is `plan.md`'s,
                // and this path is as absent here as it is in the commit,
                // which is what lets a note be renamed by case.
                Ok(_) if expected.is_none() && !stored_under_this_name(&target) => None,
                Ok(metadata) if metadata.file_type().is_file() => Some(std::fs::read(&target)?),
                Ok(_) => {
                    return Err(Error::other(format!(
                        "working-tree path '{rel}' is not a regular file; refusing to overwrite it"
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            // Compared as Git compares them, through the path's clean
            // filters: a note checked out with CRLF from an LF commit is
            // unchanged, as `git status` says.
            let actual = bytes
                .as_deref()
                .map(|bytes| self.content_token(rel, bytes))
                .transpose()?;
            if actual == expected {
                continue;
            }
            let Some(bytes) = bytes else {
                return Err(Error::concurrency(format!(
                    "'{rel}' was deleted outside TurboVault and the deletion isn't committed, \
                     so nothing was written. Commit or undo the deletion, then write again"
                )));
            };
            let read = Self::blob_oid_of(&bytes)?;
            let names_these_bytes = preconditions.iter().any(|(path, precondition)| {
                path == rel
                    && matches!(precondition, Precondition::ExpectBlob(hex)
                        if Oid::from_str(hex).is_ok_and(|token| token == read || Some(token) == actual))
            });
            // The vault's git.commit_outside_edits: false keeps 4.1's rule:
            // a person's uncommitted change is theirs to commit or discard.
            if !self.commit_outside_edits {
                return Err(Error::concurrency(format!(
                    "'{rel}' has changes made outside TurboVault (a person editing it, say) that \
                     aren't committed, so it wasn't written over. This vault doesn't commit them \
                     for you (git.commit_outside_edits: false): commit or discard them in the \
                     vault's folder, then write again"
                )));
            }
            if !names_these_bytes && !carried.contains(&rel.as_str()) {
                return Err(Error::concurrency(format!(
                    "'{rel}' has changes made outside TurboVault (a person editing it, say) that \
                     aren't committed, so it wasn't written over. Read it again with read_note to \
                     see them, and pass the hash it returns as expected_hash: the write then goes \
                     ahead, committing those changes first"
                )));
            }
            edits.push((rel.clone(), bytes));
        }
        Ok(edits)
    }

    /// `preconditions` with each `ExpectBlob` token taken from the working
    /// tree put in the commit's terms. A caller's token is the blob id of the
    /// bytes it read from the working file (`read_note` hashes what it
    /// returns). Where a clean filter makes an unchanged working file differ
    /// from its blob (a CRLF checkout of an LF commit), that token isn't the
    /// HEAD blob, so it is translated to the HEAD blob when the working file
    /// still holds exactly the bytes it names and Git calls it unchanged.
    /// Call under the commit lock, after the working-tree check.
    pub(crate) fn preconditions_as_committed(
        &self,
        base_tree: Option<Oid>,
        preconditions: &[(String, Precondition)],
    ) -> Result<Vec<(String, Precondition)>> {
        let repo = self.git();
        let tree = base_tree.map(|oid| repo.find_tree(oid)).transpose()?;
        let workdir = repo
            .workdir()
            .ok_or_else(|| Error::other("bare repository has no working tree"))?;
        let mut out = Vec::with_capacity(preconditions.len());
        for (path, precondition) in preconditions {
            let committed = match precondition {
                Precondition::ExpectBlob(hex) => {
                    let head = entry_at(tree.as_ref(), path)?.map(|(blob, _)| blob);
                    match (Oid::from_str(hex), head) {
                        (Ok(token), Some(head)) if token != head => {
                            let target = workdir.join(path);
                            let is_file = std::fs::symlink_metadata(&target)
                                .is_ok_and(|metadata| metadata.file_type().is_file());
                            let read = if is_file {
                                Some(std::fs::read(&target)?)
                            } else {
                                None
                            };
                            match read {
                                Some(bytes)
                                    if Self::blob_oid_of(&bytes)? == token
                                        && self.content_token(path, &bytes)? == head =>
                                {
                                    Precondition::ExpectBlob(head.to_string())
                                }
                                _ => precondition.clone(),
                            }
                        }
                        _ => precondition.clone(),
                    }
                }
                other => other.clone(),
            };
            out.push((path.clone(), committed));
        }
        Ok(out)
    }

    /// Materialize `paths` from `commit`'s tree into the working tree, and sync
    /// the index to that tree. For each path: present in the tree → write its
    /// blob atomically (temp + rename, parent dirs created); absent → remove the
    /// working-tree file if present. Idempotent (safe to re-run as a resync).
    #[instrument(
        skip(self, paths),
        fields(commit = %commit, n_paths = paths.len()),
        name = "git_materialize"
    )]
    pub fn materialize(&self, commit: Oid, paths: &[String]) -> Result<()> {
        self.materialize_written(commit, paths, &[])
    }

    /// [`Self::materialize`], writing `written`'s bytes for the paths it
    /// names instead of their blobs: the content a write was asked to put
    /// there. They differ only where a clean filter changed what was stored
    /// (CRLF content in a checkout that converts line endings), and there
    /// the file should hold what was written, as it does after a `git add`.
    pub(crate) fn materialize_written(
        &self,
        commit: Oid,
        paths: &[String],
        written: &[(&str, &[u8])],
    ) -> Result<()> {
        let repo = self.git();
        let workdir = repo
            .workdir()
            .ok_or_else(|| Error::other("bare repository has no working tree"))?
            .to_path_buf();
        let tree = repo.find_commit(commit)?.tree()?;
        // Read afresh, so the entries of paths this commit doesn't touch are
        // written back as they are on disk now, staged or not.
        let mut index = self.index_from_disk()?;

        for rel in paths {
            let target = checked_target(&workdir, rel)?;
            let entry = entry_at(Some(&tree), rel)?;
            match entry {
                Some((blob, _)) => match written.iter().find(|(path, _)| path == rel) {
                    Some((_, bytes)) => turbovault_core::write_atomic(&target, bytes)?,
                    None => {
                        turbovault_core::write_atomic(&target, repo.find_blob(blob)?.content())?
                    }
                },
                // Removed in this commit: delete the working-tree file if present.
                None if target.exists() => std::fs::remove_file(&target)?,
                None => {}
            }
            stage(&mut index, rel, entry)?;
        }

        // Only the touched paths' index entries change, so working tree ==
        // index == HEAD for them and every other entry keeps the file stat
        // that lets git skip rereading an unchanged file. Reading the whole
        // tree into the index instead dropped every entry's stat, and the
        // next status had to hash the whole vault.
        index.write()?;
        Ok(())
    }

    /// Re-materialize `paths` from the current HEAD commit (the resync entry
    /// point after a crash/partial materialization). No-op if the branch is
    /// unborn (nothing committed yet).
    pub fn resync_to_head(&self, paths: &[String]) -> Result<()> {
        match self.head_oid() {
            Some(head) => self.materialize(head, paths),
            None => Ok(()),
        }
    }
}

/// Whether `target`'s folder lists it under exactly this name, rather than
/// under another spelling the filesystem treats as the same.
fn stored_under_this_name(target: &Path) -> bool {
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return true;
    };
    match std::fs::read_dir(parent) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_name() == name),
        // Unreadable, so there is nothing to tell the two apart by.
        Err(_) => true,
    }
}

/// The blob and mode at `rel` in `tree`, if it has one.
fn entry_at(tree: Option<&git2::Tree<'_>>, rel: &str) -> Result<Option<Entry>> {
    let Some(tree) = tree else {
        return Ok(None);
    };
    match tree.get_path(Path::new(rel)) {
        Ok(entry) => Ok(Some((entry.id(), entry.filemode()))),
        Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(error) => Err(Error::Git(error)),
    }
}

/// Point the index entry for `rel` at `entry`, a working-tree file just
/// written with that content, or drop it when `entry` is `None`. The entry
/// records the file's stat, so git can tell it is unchanged without reading
/// it. Should a checkout filter (`core.autocrlf`, `.gitattributes`) make the
/// file hash differently from the blob, the blob is recorded without a stat
/// instead, so the path never shows as a staged change.
fn stage(index: &mut git2::Index, rel: &str, entry: Option<Entry>) -> Result<()> {
    let path = Path::new(rel);
    match entry {
        Some((blob, mode)) => {
            index.add_path(path)?;
            let staged = index.get_path(path, 0);
            if staged.is_none_or(|staged| staged.id != blob || staged.mode != mode as u32) {
                index.add(&unstated_entry(rel, blob, mode))?;
            }
        }
        None if index.get_path(path, 0).is_some() => index.remove_path(path)?,
        None => {}
    }
    Ok(())
}

/// An index entry for `blob` at `rel` with no recorded file stat, so git
/// compares the working file's content against it instead of trusting a
/// timestamp.
fn unstated_entry(rel: &str, blob: Oid, mode: i32) -> git2::IndexEntry {
    git2::IndexEntry {
        ctime: git2::IndexTime::new(0, 0),
        mtime: git2::IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode: mode as u32,
        uid: 0,
        gid: 0,
        file_size: 0,
        id: blob,
        flags: (rel.len().min(0xfff)) as u16,
        flags_extended: 0,
        path: rel.as_bytes().to_vec(),
    }
}

/// Where `rel` is in the working tree `workdir`, if writing there stays
/// inside it. A commit's paths and a resync marker's come from the
/// repository, which a vault folder someone else prepared can hold, so they
/// are not trusted: an absolute path, a `..` and a symlinked folder on the
/// way are refused. A symlink at the path itself is replaced, not followed.
pub(crate) fn checked_target(workdir: &Path, rel: &str) -> Result<std::path::PathBuf> {
    use std::path::Component;
    let path = Path::new(rel);
    if !path
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(Error::other(format!(
            "'{rel}' is not a path inside the working tree; nothing was written there"
        )));
    }
    let mut at = workdir.to_path_buf();
    if let Some(parent) = path.parent() {
        for component in parent.components() {
            at.push(component);
            match std::fs::symlink_metadata(&at) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(Error::other(format!(
                        "'{rel}' lies under a symlinked folder, which could lead out of the \
                         working tree; nothing was written there"
                    )));
                }
                // Not there yet: nothing further down can be a symlink.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
                Ok(_) => {}
            }
        }
    }
    Ok(workdir.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plumbing::TreeChange;
    use git2::Repository;
    use tempfile::TempDir;

    const MAIN: &str = "refs/heads/main";

    fn open_unborn() -> (TempDir, VaultRepo) {
        let tmp = TempDir::new().unwrap();
        let mut opts = git2::RepositoryInitOptions::new();
        opts.initial_head("main").unwrap();
        Repository::init_opts(tmp.path(), &opts).unwrap();
        let vr = VaultRepo::open(tmp.path()).unwrap();
        (tmp, vr)
    }

    fn upsert(path: &str, content: &str) -> TreeChange {
        TreeChange::Upsert {
            path: path.to_string(),
            content: content.as_bytes().to_vec(),
        }
    }

    /// Commit `changes` on top of current HEAD and advance main; returns the new tip.
    fn commit(vr: &VaultRepo, changes: &[TreeChange]) -> Oid {
        let tip = vr.head_oid();
        let base = tip.map(|c| vr.git().find_commit(c).unwrap().tree_id());
        let tree = vr.build_tree(base, changes).unwrap();
        let parents: Vec<Oid> = tip.into_iter().collect();
        let c = vr.commit_tree(tree, &parents, "c").unwrap();
        vr.cas_ref(MAIN, tip, c).unwrap();
        c
    }

    fn workfile(vr: &VaultRepo, rel: &str) -> std::path::PathBuf {
        vr.git().workdir().unwrap().join(rel)
    }

    /// Never recursively delete an unexpected working-tree directory.
    #[test]
    fn materialize_refuses_to_replace_directory_with_file() {
        let (_tmp, vr) = open_unborn();
        let c = commit(&vr, &[upsert("x", "i am a file")]);
        // Simulate a prior working-tree state where `x` was a non-empty dir.
        let target = workfile(&vr, "x");
        std::fs::create_dir_all(target.join("child")).unwrap();
        std::fs::write(target.join("child/leaf"), "stale").unwrap();

        assert!(vr.materialize(c, &["x".into()]).is_err());
        assert!(target.join("child/leaf").exists());
    }

    #[test]
    fn materialize_writes_upserts() {
        let (_tmp, vr) = open_unborn();
        let c = commit(&vr, &[upsert("a.md", "alpha"), upsert("dir/b.md", "beta")]);
        vr.materialize(c, &["a.md".into(), "dir/b.md".into()])
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(workfile(&vr, "a.md")).unwrap(),
            "alpha"
        );
        assert_eq!(
            std::fs::read_to_string(workfile(&vr, "dir/b.md")).unwrap(),
            "beta",
            "nested parent dirs created"
        );
    }

    #[test]
    fn materialize_removes_deletes() {
        let (_tmp, vr) = open_unborn();
        let c1 = commit(&vr, &[upsert("a.md", "alpha")]);
        vr.materialize(c1, &["a.md".into()]).unwrap();
        assert!(workfile(&vr, "a.md").exists());

        // Second commit removes a.md.
        let c2 = commit(
            &vr,
            &[TreeChange::Remove {
                path: "a.md".to_string(),
            }],
        );
        vr.materialize(c2, &["a.md".into()]).unwrap();
        assert!(
            !workfile(&vr, "a.md").exists(),
            "delete removed from working tree"
        );
    }

    #[test]
    fn materialize_syncs_index_clean_status() {
        let (_tmp, vr) = open_unborn();
        let c = commit(&vr, &[upsert("a.md", "alpha")]);
        vr.materialize(c, &["a.md".into()]).unwrap();
        // Index + working tree both match HEAD -> the path is CURRENT (clean).
        let status = vr.git().status_file(Path::new("a.md")).unwrap();
        assert_eq!(
            status,
            git2::Status::CURRENT,
            "no pending changes after materialize"
        );
    }

    /// Writing one path leaves every other index entry as it was, stat
    /// included, so git never has to reread the rest of the vault.
    #[test]
    fn materialize_keeps_untouched_index_entries() {
        let (_tmp, vr) = open_unborn();
        let c1 = commit(&vr, &[upsert("a.md", "alpha"), upsert("b.md", "beta")]);
        vr.materialize(c1, &["a.md".into(), "b.md".into()]).unwrap();
        let entry = |path: &str| {
            let mut index = vr.git().index().unwrap();
            index.read(true).unwrap();
            index.get_path(Path::new(path), 0).unwrap()
        };
        let before = entry("b.md");
        assert_ne!(
            before.mtime.seconds(),
            0,
            "a written file is staged with its stat"
        );

        let c2 = commit(&vr, &[upsert("a.md", "alpha 2")]);
        vr.materialize(c2, &["a.md".into()]).unwrap();
        let after = entry("b.md");
        assert_eq!(
            (after.mtime, after.ino, after.file_size),
            (before.mtime, before.ino, before.file_size)
        );
        assert_eq!(
            vr.git().status_file(Path::new("a.md")).unwrap(),
            git2::Status::CURRENT
        );
    }

    /// A path removed from the commit leaves the index too.
    #[test]
    fn materialize_drops_the_index_entry_of_a_removed_path() {
        let (_tmp, vr) = open_unborn();
        let c1 = commit(&vr, &[upsert("a.md", "alpha"), upsert("b.md", "beta")]);
        vr.materialize(c1, &["a.md".into(), "b.md".into()]).unwrap();
        let c2 = commit(
            &vr,
            &[TreeChange::Remove {
                path: "a.md".to_string(),
            }],
        );
        vr.materialize(c2, &["a.md".into()]).unwrap();
        let statuses = vr.git().statuses(None).unwrap();
        assert!(statuses.is_empty(), "clean after removal");
    }

    #[test]
    fn materialize_is_idempotent() {
        let (_tmp, vr) = open_unborn();
        let c = commit(&vr, &[upsert("a.md", "alpha")]);
        vr.materialize(c, &["a.md".into()]).unwrap();
        vr.materialize(c, &["a.md".into()]).unwrap(); // again
        assert_eq!(
            std::fs::read_to_string(workfile(&vr, "a.md")).unwrap(),
            "alpha"
        );
    }

    #[test]
    fn resync_restores_clobbered_working_tree() {
        let (_tmp, vr) = open_unborn();
        let _c = commit(&vr, &[upsert("a.md", "alpha")]);
        vr.resync_to_head(&["a.md".into()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(workfile(&vr, "a.md")).unwrap(),
            "alpha"
        );

        // Simulate an interrupted materialization / external clobber, then resync.
        std::fs::write(workfile(&vr, "a.md"), "CORRUPT").unwrap();
        vr.resync_to_head(&["a.md".into()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(workfile(&vr, "a.md")).unwrap(),
            "alpha",
            "resync restores HEAD content"
        );
    }

    #[test]
    fn resync_unborn_is_noop() {
        let (_tmp, vr) = open_unborn();
        vr.resync_to_head(&["whatever.md".into()])
            .expect("no-op on unborn branch");
    }
}
