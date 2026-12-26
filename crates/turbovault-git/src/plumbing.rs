//! Object-DB plumbing (GWS.2): build trees in an **isolated index** and create
//! commit objects, with **no working-tree interaction**.
//!
//! The substrate stages from the batch's own bytes (not the working tree) into
//! an ephemeral `git2::Index` that is never bound to `.git/index`, seeds it from
//! a parent tree, applies the changeset's changes, and writes the tree +
//! commit to the object DB. Advancing a ref (CAS) and materializing the working
//! tree are separate, later steps (GWS.3, GWS.5).

use crate::error::{Error, Result};
use crate::repo::VaultRepo;
use git2::{Commit, Index, IndexEntry, IndexTime, Oid, Signature};
use std::path::Path;
use tracing::instrument;

/// A single change to apply to a tree. Moves are modeled at the op-mapping layer
/// (GWS.8) as `Remove(old)` + `Upsert(new)`.
#[derive(Debug, Clone)]
pub enum TreeChange {
    /// Add a new file or overwrite an existing one with `content`.
    Upsert {
        /// The file's path in the tree.
        path: String,
        /// Its new content.
        content: Vec<u8>,
    },
    /// Remove a file from the tree.
    Remove {
        /// The file's path in the tree.
        path: String,
    },
}

impl TreeChange {
    /// The vault-relative path this change targets.
    pub fn path(&self) -> &str {
        match self {
            TreeChange::Upsert { path, .. } | TreeChange::Remove { path } => path,
        }
    }
}

impl VaultRepo {
    /// Build a tree from `base` (a parent commit's tree oid, or `None` for an
    /// empty base) applying `changes` in an **isolated in-memory index**. Blobs
    /// and the resulting tree are written to the object DB. The shared
    /// `.git/index` is never touched. Returns the new tree oid.
    #[instrument(
        skip(self, changes),
        fields(base = ?base, n_changes = changes.len()),
        name = "git_build_tree"
    )]
    pub fn build_tree(&self, base: Option<Oid>, changes: &[TreeChange]) -> Result<Oid> {
        let repo = self.git();
        let mut index = Index::new()?;
        if let Some(base_oid) = base {
            let tree = repo.find_tree(base_oid)?;
            index.read_tree(&tree)?;
        }
        for change in changes {
            match change {
                TreeChange::Upsert { path, content } => {
                    let blob = self.clean_blob(path, content)?;
                    // A file that is executable stays executable; anything
                    // else is written as a plain file.
                    let mode = match index.get_path(Path::new(path), 0) {
                        Some(existing) if existing.mode == EXECUTABLE => EXECUTABLE,
                        _ => 0o100_644,
                    };
                    index.add(&IndexEntry {
                        ctime: IndexTime::new(0, 0),
                        mtime: IndexTime::new(0, 0),
                        dev: 0,
                        ino: 0,
                        mode,
                        uid: 0,
                        gid: 0,
                        file_size: content.len() as u32,
                        id: blob,
                        flags: 0,
                        flags_extended: 0,
                        path: path.as_bytes().to_vec(),
                    })?;
                }
                TreeChange::Remove { path } => match index.remove_path(Path::new(path)) {
                    Ok(()) => {}
                    Err(e) if e.code() == git2::ErrorCode::NotFound => {}
                    Err(e) => return Err(e.into()),
                },
            }
        }
        Ok(index.write_tree_to(repo)?)
    }

    /// Write `content` as the blob Git would store for `path`: through the
    /// clean filters its attributes and config ask for (`text`/`eol`,
    /// `core.autocrlf`, `ident`), as `git add` does. A note written with
    /// CRLF in a checkout that converts line endings is stored with LF, so
    /// `git status` agrees with the commit.
    pub(crate) fn clean_blob(&self, path: &str, content: &[u8]) -> Result<Oid> {
        let repo = self.git();
        if !may_be_filtered(content) {
            return Ok(repo.blob(content)?);
        }
        let mut writer = repo.blob_writer(Some(Path::new(path)))?;
        std::io::Write::write_all(&mut writer, content)?;
        Ok(writer.commit()?)
    }

    /// The blob id Git would store for `content` at `path`
    /// ([`Self::clean_blob`]): the HEAD blob, for a working file `git status`
    /// calls unchanged, whatever its line endings on disk.
    pub(crate) fn content_token(&self, path: &str, content: &[u8]) -> Result<Oid> {
        if !may_be_filtered(content) {
            return Self::blob_oid_of(content);
        }
        self.clean_blob(path, content)
    }

    /// Refuse a change at or inside a submodule of `base` (a tree oid). A
    /// submodule is one tree entry, a gitlink pinning a commit of another
    /// repository; writing a file under it made the commit hold a plain
    /// folder there instead, and dropped the submodule from the vault.
    pub(crate) fn refuse_submodule_paths(&self, base: Option<Oid>, paths: &[String]) -> Result<()> {
        let Some(base) = base else {
            return Ok(());
        };
        let tree = self.git().find_tree(base)?;
        for path in paths {
            let mut prefix = String::new();
            for component in path.split('/') {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(component);
                let is_gitlink = tree
                    .get_path(Path::new(&prefix))
                    .is_ok_and(|entry| entry.filemode() == GITLINK);
                if is_gitlink {
                    return Err(Error::Core(turbovault_core::Error::validation_error(
                        format!(
                            "can't write '{path}': '{prefix}' is a Git submodule, a repository of \
                         its own, and TurboVault writes only the vault's own files"
                        ),
                    )));
                }
            }
        }
        Ok(())
    }

    /// Create a commit object from `tree` and `parents` **without moving any
    /// ref** (this is `commit-tree`, not `commit`). The ref advance is a separate
    /// CAS step (GWS.3). Returns the new commit oid.
    #[instrument(
        skip_all,
        fields(tree = %tree, n_parents = parents.len()),
        name = "git_commit_tree"
    )]
    pub fn commit_tree(&self, tree: Oid, parents: &[Oid], message: &str) -> Result<Oid> {
        let sig = self.author_signature()?;
        self.commit_tree_by(tree, parents, message, &sig)
    }

    /// [`Self::commit_tree`] with `author` as the commit's author, and
    /// TurboVault ([`Self::author_signature`]) as its committer.
    pub(crate) fn commit_tree_by(
        &self,
        tree: Oid,
        parents: &[Oid],
        message: &str,
        author: &Signature<'_>,
    ) -> Result<Oid> {
        let repo = self.git();
        let sig = self.author_signature()?;
        let tree = repo.find_tree(tree)?;
        let parent_commits: Vec<Commit> = parents
            .iter()
            .map(|oid| repo.find_commit(*oid))
            .collect::<std::result::Result<_, _>>()?;
        let parent_refs: Vec<&Commit> = parent_commits.iter().collect();
        Ok(repo.commit(None, author, &sig, message, &tree, &parent_refs)?)
    }

    /// The blob oid at `path` in `tree`, or `None` if absent. This is the value
    /// a changeset reads as its CAS pre-image (GWS.4) and what materialization
    /// resolves to working-tree bytes (GWS.5).
    pub fn blob_oid_at(&self, tree: Oid, path: &str) -> Result<Option<Oid>> {
        let tree = self.git().find_tree(tree)?;
        match tree.get_path(Path::new(path)) {
            Ok(entry) => Ok(Some(entry.id())),
            Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(e) => Err(Error::Git(e)),
        }
    }

    /// Read a blob's bytes by oid.
    pub fn read_blob(&self, oid: Oid) -> Result<Vec<u8>> {
        Ok(self.git().find_blob(oid)?.content().to_vec())
    }

    /// Author/committer signature: the configured author
    /// ([`VaultRepo::with_author`]), else `TurboVault <turbovault@localhost>`,
    /// so machine-authored commits are told apart from a person's in
    /// `git log` and `git blame`. The operator's own `user.name` is never
    /// used: it made the agent's commits look like theirs.
    pub(crate) fn author_signature(&self) -> Result<Signature<'static>> {
        let (name, email) = match &self.author {
            Some((name, email)) => (name.as_str(), email.as_str()),
            None => ("TurboVault", "turbovault@localhost"),
        };
        Ok(Signature::now(name, email)?)
    }

    /// The signature of a person's own change: the repository's `user.name`
    /// and `user.email`, as `git commit` would use, since the content is
    /// theirs. Without them, the vault's `git.author`, then TurboVault's.
    pub(crate) fn person_signature(&self) -> Result<Signature<'static>> {
        match self.git().signature() {
            Ok(signature) => Ok(signature.to_owned()),
            Err(_) => self.author_signature(),
        }
    }
}

/// The file mode of an executable file.
const EXECUTABLE: u32 = 0o100_755;

/// The file mode of a submodule's entry, a gitlink.
const GITLINK: i32 = 0o160_000;

/// Whether a clean filter could change `content`. The filters libgit2 runs
/// are the line-ending conversion, which only removes carriage returns, and
/// `ident`, which only collapses `$Id: ...$`; content with neither is stored
/// as is, and hashing it needs no attribute lookup and no object write.
fn may_be_filtered(content: &[u8]) -> bool {
    content.contains(&b'\r') || content.windows(3).any(|window| window == b"$Id")
}

#[cfg(test)]
mod tests {
    use super::*;
    use git2::Repository;
    use tempfile::TempDir;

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

    #[test]
    fn build_tree_from_empty_base() {
        let (_tmp, vr) = open_unborn();
        let t = vr.build_tree(None, &[upsert("a.md", "alpha")]).unwrap();
        let oid = vr.blob_oid_at(t, "a.md").unwrap().expect("a.md present");
        assert_eq!(vr.read_blob(oid).unwrap(), b"alpha");
        assert!(vr.blob_oid_at(t, "missing.md").unwrap().is_none());
    }

    #[test]
    fn build_tree_seeds_from_base_and_adds() {
        let (_tmp, vr) = open_unborn();
        let t1 = vr.build_tree(None, &[upsert("a.md", "alpha")]).unwrap();
        let t2 = vr.build_tree(Some(t1), &[upsert("b.md", "beta")]).unwrap();
        // a.md preserved, b.md added.
        assert!(vr.blob_oid_at(t2, "a.md").unwrap().is_some());
        let b = vr.blob_oid_at(t2, "b.md").unwrap().unwrap();
        assert_eq!(vr.read_blob(b).unwrap(), b"beta");
    }

    #[test]
    fn upsert_overwrites_existing() {
        let (_tmp, vr) = open_unborn();
        let t1 = vr.build_tree(None, &[upsert("a.md", "v1")]).unwrap();
        let t2 = vr.build_tree(Some(t1), &[upsert("a.md", "v2")]).unwrap();
        let oid = vr.blob_oid_at(t2, "a.md").unwrap().unwrap();
        assert_eq!(vr.read_blob(oid).unwrap(), b"v2");
    }

    #[test]
    fn remove_drops_path() {
        let (_tmp, vr) = open_unborn();
        let t1 = vr
            .build_tree(None, &[upsert("a.md", "alpha"), upsert("b.md", "beta")])
            .unwrap();
        let t2 = vr
            .build_tree(
                Some(t1),
                &[TreeChange::Remove {
                    path: "a.md".to_string(),
                }],
            )
            .unwrap();
        assert!(
            vr.blob_oid_at(t2, "a.md").unwrap().is_none(),
            "a.md removed"
        );
        assert!(vr.blob_oid_at(t2, "b.md").unwrap().is_some(), "b.md kept");
    }

    /// Writing a file that is executable keeps it executable.
    #[test]
    fn upsert_keeps_an_executable_mode() {
        let (_tmp, vr) = open_unborn();
        let repo = vr.git();
        let mut builder = repo.treebuilder(None).unwrap();
        builder
            .insert("run.sh", repo.blob(b"echo 1").unwrap(), 0o100_755)
            .unwrap();
        let base = builder.write().unwrap();
        let tree = vr
            .build_tree(
                Some(base),
                &[upsert("run.sh", "echo 2"), upsert("new.md", "x")],
            )
            .unwrap();
        let tree = repo.find_tree(tree).unwrap();
        assert_eq!(
            tree.get_path(Path::new("run.sh")).unwrap().filemode(),
            0o100_755
        );
        assert_eq!(
            tree.get_path(Path::new("new.md")).unwrap().filemode(),
            0o100_644
        );
    }

    #[test]
    fn commit_tree_creates_object_without_moving_ref() {
        let (_tmp, vr) = open_unborn();
        let t1 = vr.build_tree(None, &[upsert("a.md", "alpha")]).unwrap();
        let c1 = vr.commit_tree(t1, &[], "init").unwrap();

        // The branch is still unborn: commit_tree built an object but moved no ref.
        assert!(vr.is_unborn(), "commit_tree must NOT advance any ref");
        assert_eq!(vr.head_oid(), None);

        // Parent linkage + tree content round-trip.
        let t2 = vr.build_tree(Some(t1), &[upsert("b.md", "beta")]).unwrap();
        let c2 = vr.commit_tree(t2, &[c1], "add b").unwrap();
        let commit2 = vr.git().find_commit(c2).unwrap();
        assert_eq!(commit2.parent_count(), 1);
        assert_eq!(commit2.parent_id(0).unwrap(), c1);
        let b = vr.blob_oid_at(commit2.tree_id(), "b.md").unwrap().unwrap();
        assert_eq!(vr.read_blob(b).unwrap(), b"beta");
    }
}
