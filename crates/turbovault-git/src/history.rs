//! A Git-backed vault's history, read as its undo log.
//!
//! On a Git vault every write is a commit, so the history of the branch is
//! the record of what changed: an operation's id is a commit id, and undoing
//! one is a new commit that puts back what that commit changed. These are the
//! reads that `audit_log`, `rollback_preview`, `rollback_note` and
//! `diff_notes` need, and the plan that undoes a commit.

use crate::error::{Error, Result};
use crate::repo::VaultRepo;
use crate::restore::PathChange;
use git2::Oid;
use turbovault_core::ChangePlan;

/// One commit on the vault's branch: the change it made to the vault.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct HistoryEntry {
    /// The commit.
    pub commit: Oid,
    /// Its first parent, the branch before it; `None` for the first commit.
    pub parent: Option<Oid>,
    /// The commit message.
    pub message: String,
    /// Who authored it.
    pub author_name: String,
    /// Their email.
    pub author_email: String,
    /// When it was authored, in seconds since the Unix epoch.
    pub time: i64,
    /// What it changed: each file, and whether it was added, modified or
    /// deleted, against [`Self::parent`].
    pub files: Vec<(String, PathChange)>,
}

impl HistoryEntry {
    /// The first line of the commit message.
    pub fn summary(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
}

impl VaultRepo {
    /// The branch's commits, newest first, along the first-parent chain from
    /// HEAD (a merged fanout is one entry, its merge), keeping those `keep`
    /// accepts, up to `limit` of them. Empty on an unborn branch.
    pub fn history(
        &self,
        limit: usize,
        mut keep: impl FnMut(&HistoryEntry) -> bool,
    ) -> Result<Vec<HistoryEntry>> {
        let mut out = Vec::new();
        let mut next = self.head_oid();
        while let Some(commit) = next {
            if out.len() >= limit {
                break;
            }
            let entry = self.history_entry(commit)?;
            next = entry.parent;
            if keep(&entry) {
                out.push(entry);
            }
        }
        Ok(out)
    }

    /// The history entry for `commit`.
    pub fn history_entry(&self, commit: Oid) -> Result<HistoryEntry> {
        let found = self.git().find_commit(commit)?;
        let parent = found.parent_ids().next();
        let author = found.author();
        Ok(HistoryEntry {
            commit,
            parent,
            message: found.message().unwrap_or_default().to_string(),
            author_name: author.name().unwrap_or_default().to_string(),
            author_email: author.email().unwrap_or_default().to_string(),
            time: author.when().seconds(),
            files: self.diff_path_changes(parent, commit)?,
        })
    }

    /// The commit an operation id names: a full or abbreviated commit id of a
    /// commit on the branch (HEAD or one of its ancestors). Anything else is
    /// a not-found.
    pub fn resolve_operation(&self, id: &str) -> Result<Oid> {
        let not_found = || {
            Error::Core(turbovault_core::Error::not_found(format!(
                "no commit {id} on this vault's branch. Use audit_log to list its commits"
            )))
        };
        if id.len() < 4 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(not_found());
        }
        let repo = self.git();
        let commit = repo
            .revparse_single(id)
            .ok()
            .and_then(|object| object.peel_to_commit().ok())
            .ok_or_else(not_found)?
            .id();
        let head = self.head_oid().ok_or_else(not_found)?;
        if commit == head || repo.graph_descendant_of(head, commit)? {
            Ok(commit)
        } else {
            Err(not_found())
        }
    }

    /// Of the files `entry` changed, those that hold something else at HEAD
    /// than `entry` left: changed again by a later commit. Undoing `entry`
    /// would discard those changes.
    pub fn changed_since(&self, entry: &HistoryEntry) -> Result<Vec<String>> {
        let Some(head) = self.head_oid() else {
            return Ok(Vec::new());
        };
        let head_tree = self.git().find_commit(head)?.tree_id();
        let entry_tree = self.git().find_commit(entry.commit)?.tree_id();
        let mut changed = Vec::new();
        for (path, _) in &entry.files {
            if self.blob_oid_at(head_tree, path)? != self.blob_oid_at(entry_tree, path)? {
                changed.push(path.clone());
            }
        }
        Ok(changed)
    }

    /// A plan that undoes `entry`: puts each file it changed back as it was
    /// before it (removing one it added), held to what each holds at HEAD
    /// now, so a change racing the undo refuses it. `None` when every file is
    /// already as it was before `entry`.
    pub fn build_revert_changeset(
        &self,
        entry: &HistoryEntry,
        message: impl Into<String>,
    ) -> Result<Option<ChangePlan>> {
        let paths: Vec<String> = entry.files.iter().map(|(path, _)| path.clone()).collect();
        let target = entry
            .parent
            .map(|parent| self.git().find_commit(parent).map(|c| c.tree_id()))
            .transpose()?;
        self.restore_plan(target, &paths, message)
    }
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

    fn blob(content: &str) -> String {
        VaultRepo::blob_oid_of(content.as_bytes())
            .unwrap()
            .to_string()
    }

    #[test]
    fn history_lists_commits_newest_first_with_their_files() {
        let (_tmp, vr) = open_unborn();
        let first = vr
            .commit_changeset(&ChangePlan::new("seed").create("a.md", "1"))
            .unwrap()
            .commit;
        let second = vr
            .commit_changeset(
                &ChangePlan::new("two")
                    .update("a.md", "2", blob("1"))
                    .create("b.md", "b"),
            )
            .unwrap()
            .commit;

        let all = vr.history(10, |_| true).unwrap();
        assert_eq!(
            all.iter().map(|e| e.commit).collect::<Vec<_>>(),
            [second, first]
        );
        assert_eq!(all[0].summary(), "two");
        assert_eq!(all[0].parent, Some(first));
        let mut files = all[0].files.clone();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            files,
            [
                ("a.md".to_string(), PathChange::Modified),
                ("b.md".to_string(), PathChange::Added)
            ]
        );

        let touching_b = vr
            .history(10, |e| e.files.iter().any(|(p, _)| p == "b.md"))
            .unwrap();
        assert_eq!(touching_b.len(), 1);
        assert_eq!(vr.history(1, |_| true).unwrap().len(), 1);
    }

    #[test]
    fn an_operation_id_is_a_commit_on_the_branch() {
        let (_tmp, vr) = open_unborn();
        let commit = vr
            .commit_changeset(&ChangePlan::new("seed").create("a.md", "1"))
            .unwrap()
            .commit;
        let hex = commit.to_string();
        assert_eq!(vr.resolve_operation(&hex).unwrap(), commit);
        assert_eq!(vr.resolve_operation(&hex[..8]).unwrap(), commit);
        for bad in ["HEAD", "zz", "0123456789abcdef0123456789abcdef01234567"] {
            assert!(matches!(
                vr.resolve_operation(bad),
                Err(Error::Core(turbovault_core::Error::NotFound { .. }))
            ));
        }
    }

    #[test]
    fn a_revert_puts_back_what_a_commit_changed() {
        let (_tmp, vr) = open_unborn();
        vr.commit_changeset(&ChangePlan::new("seed").create("a.md", "1"))
            .unwrap();
        let undone = vr
            .commit_changeset(
                &ChangePlan::new("two")
                    .update("a.md", "2", blob("1"))
                    .create("b.md", "b"),
            )
            .unwrap()
            .commit;
        let entry = vr.history_entry(undone).unwrap();
        assert!(vr.changed_since(&entry).unwrap().is_empty());

        let plan = vr.build_revert_changeset(&entry, "undo").unwrap().unwrap();
        vr.commit_changeset(&plan).unwrap();
        let workdir = vr.git().workdir().unwrap().to_path_buf();
        assert_eq!(std::fs::read_to_string(workdir.join("a.md")).unwrap(), "1");
        assert!(!workdir.join("b.md").exists());
        assert!(
            vr.build_revert_changeset(&entry, "again")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_later_change_to_the_same_note_is_reported() {
        let (_tmp, vr) = open_unborn();
        let first = vr
            .commit_changeset(&ChangePlan::new("seed").create("a.md", "1"))
            .unwrap()
            .commit;
        vr.commit_changeset(&ChangePlan::new("later").update("a.md", "2", blob("1")))
            .unwrap();
        let entry = vr.history_entry(first).unwrap();
        assert_eq!(vr.changed_since(&entry).unwrap(), ["a.md"]);
    }
}
