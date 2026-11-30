//! Read a note, work out its new text, and write it held to what was read.
//!
//! Appending to a note, changing its frontmatter, adding a tag and filing a
//! log entry all read the note, build new text from it and write the result.
//! A write that only asks for the note to exist says nothing about what it
//! holds, so two such calls on one note each built on the same text and the
//! second wrote over the first. Six parallel appends all answered `written`
//! and one entry survived.
//!
//! [`read_modify_write`] closes that gap for every caller the same way. When
//! the caller didn't say what the note holds, the write is held to the text
//! that was just read, and a write another change got in ahead of is worked
//! out again from the new text. When the caller did give a hash, a mismatch
//! is theirs to see, and nothing is retried.

use std::path::Path;

use turbovault_core::{Error, Precondition, Result};
use turbovault_vault::VaultManager;

/// The most times one call reads the note and tries to write it. Each failed
/// try means another writer landed a change first, so this is also how many
/// parallel calls on one note are sure to all land.
const MAX_ATTEMPTS: usize = 16;

/// What a caller's closure decided to do with the text it was shown.
pub(crate) enum Change<T> {
    /// Write `content` as the note's new text. `report` goes back to the
    /// caller if the write lands.
    Write {
        /// The whole note after the change.
        content: String,
        /// What to tell the caller about it.
        report: T,
    },
    /// The note already is what the caller asked for: nothing to write.
    Unchanged(T),
}

/// Read the note at `path`, let `change` work out its new text, and write it.
///
/// `change` is shown the note's text, or `None` when there is no note, and
/// may run more than once: each run must work from the text it is given.
///
/// `precondition` is the caller's:
/// - [`Precondition::ExpectBlob`] is checked against the text read, so a
///   stale hash is refused even when there turns out to be nothing to write.
///   The write carries it too, and a refusal is returned as it is.
/// - [`Precondition::ExpectAbsent`] goes to the write as it is.
/// - [`Precondition::ExpectExists`] answers not found for a missing note,
///   before `change` runs. Otherwise the write is held to the text read.
/// - [`Precondition::Blind`] is held to the text read as well, or to the
///   note still being absent when there was none.
///
/// Returns the report of the `change` run whose result stands.
///
/// A write held to the text read that is refused because the note changed is
/// tried again from the top, up to [`MAX_ATTEMPTS`] times. It is not tried
/// again when the note reads the same as before: then the refusal isn't about
/// the text (a Git vault refuses a path with uncommitted changes, whatever it
/// holds), and trying again would only repeat it.
pub(crate) async fn read_modify_write<T>(
    manager: &VaultManager,
    path: &Path,
    precondition: &Precondition,
    message: &str,
    mut change: impl FnMut(Option<&str>) -> Result<Change<T>>,
) -> Result<T> {
    // What the last refused attempt had read, and the refusal it got.
    let mut refused: Option<(Option<String>, Error)> = None;

    let mut attempt = 0;
    loop {
        attempt += 1;
        let existing = match manager.read_file(path).await {
            Ok(text) => Some(text),
            Err(not_found @ Error::FileNotFound { .. }) => {
                if *precondition == Precondition::ExpectExists {
                    return Err(not_found);
                }
                None
            }
            Err(error) => return Err(error),
        };
        if let Some((before, error)) = refused.take()
            && before == existing
        {
            return Err(error);
        }

        let read_hash = existing
            .as_deref()
            .map(|text| manager.hash_bytes(text.as_bytes()))
            .transpose()?;
        if let (Precondition::ExpectBlob(expected), Some(actual)) = (precondition, &read_hash)
            && expected != actual
        {
            return Err(Error::concurrency_error(format!(
                "File modified since read. Expected hash: {expected}, actual: {actual}. \
                 Re-read the file and try again."
            )));
        }

        let (content, report) = match change(existing.as_deref())? {
            Change::Unchanged(report) => return Ok(report),
            Change::Write { content, report } => (content, report),
        };

        // A precondition that names the note's content, or its absence, is
        // the caller's own claim. One that doesn't is tightened to what this
        // attempt read, and only that kind of write is worth trying again.
        let (held, held_to_read) = match (precondition, read_hash) {
            (Precondition::ExpectBlob(_) | Precondition::ExpectAbsent, _) => {
                (precondition.clone(), false)
            }
            (_, Some(hash)) => (Precondition::ExpectBlob(hash), true),
            (_, None) => (Precondition::ExpectAbsent, true),
        };

        match manager.write_file(path, &content, held, message).await {
            Ok(()) => return Ok(report),
            Err(error @ Error::ConcurrencyError { .. })
                if held_to_read && attempt < MAX_ATTEMPTS =>
            {
                tracing::debug!(
                    ?path,
                    attempt,
                    "note changed between read and write; retrying"
                );
                refused = Some((existing, error));
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;
    use turbovault_core::{ConfigProfile, VaultConfig};

    async fn vault() -> (TempDir, Arc<VaultManager>) {
        let dir = TempDir::new().unwrap();
        let mut config = ConfigProfile::Development.create_config();
        config
            .vaults
            .push(VaultConfig::builder("test", dir.path()).build().unwrap());
        let manager = VaultManager::new(config).unwrap();
        manager.initialize().await.unwrap();
        (dir, Arc::new(manager))
    }

    fn append_line(existing: Option<&str>, line: &str) -> Result<Change<()>> {
        Ok(Change::Write {
            content: format!("{}{line}\n", existing.unwrap_or_default()),
            report: (),
        })
    }

    /// Another editor saves the note between this call's read and its write.
    /// The outside edit is modelled by making it from inside the closure,
    /// which runs after the read and before the write.
    #[tokio::test]
    async fn an_outside_edit_between_the_read_and_the_write_is_kept() {
        for precondition in [Precondition::ExpectExists, Precondition::Blind] {
            let (dir, manager) = vault().await;
            let file = dir.path().join("n.md");
            std::fs::write(&file, "Body\n").unwrap();

            let mut runs = 0;
            read_modify_write(
                &manager,
                Path::new("n.md"),
                &precondition,
                "test",
                |existing| {
                    runs += 1;
                    if runs == 1 {
                        std::fs::write(&file, "Body\nA paragraph typed in Obsidian.\n").unwrap();
                    }
                    append_line(existing, "- added by the tool")
                },
            )
            .await
            .unwrap();

            assert_eq!(runs, 2, "the change is worked out again from the new text");
            assert_eq!(
                std::fs::read_to_string(&file).unwrap(),
                "Body\nA paragraph typed in Obsidian.\n- added by the tool\n"
            );
        }
    }

    /// A caller that gave a hash asked for the note as it was then. When the
    /// note has moved on, they are told, and nothing is tried again.
    #[tokio::test]
    async fn a_caller_supplied_hash_is_not_retried() {
        let (dir, manager) = vault().await;
        let file = dir.path().join("n.md");
        std::fs::write(&file, "Body\n").unwrap();
        let read_hash = manager.hash_bytes(b"Body\n").unwrap();

        let mut runs = 0;
        let result = read_modify_write(
            &manager,
            Path::new("n.md"),
            &Precondition::ExpectBlob(read_hash),
            "test",
            |existing| {
                runs += 1;
                std::fs::write(&file, "Body\nAn outside edit.\n").unwrap();
                append_line(existing, "- added by the tool")
            },
        )
        .await;

        assert!(
            matches!(result, Err(Error::ConcurrencyError { .. })),
            "expected a conflict"
        );
        assert_eq!(runs, 1);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "Body\nAn outside edit.\n"
        );
    }

    /// A stale hash is a conflict even when the call would change nothing:
    /// "nothing to change" was worked out from text the caller hasn't seen.
    #[tokio::test]
    async fn a_stale_hash_is_refused_before_the_change_is_worked_out() {
        let (dir, manager) = vault().await;
        std::fs::write(dir.path().join("n.md"), "Body\n").unwrap();
        let stale = manager.hash_bytes(b"Older body\n").unwrap();

        let result = read_modify_write(
            &manager,
            Path::new("n.md"),
            &Precondition::ExpectBlob(stale),
            "test",
            |_| -> Result<Change<()>> { panic!("the change must not be worked out") },
        )
        .await;
        assert!(matches!(result, Err(Error::ConcurrencyError { .. })));
    }

    #[tokio::test]
    async fn nothing_to_change_writes_nothing() {
        let (dir, manager) = vault().await;
        let file = dir.path().join("n.md");
        std::fs::write(&file, "Body\n").unwrap();
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();

        let report = read_modify_write(
            &manager,
            Path::new("n.md"),
            &Precondition::ExpectExists,
            "test",
            |_| Ok(Change::Unchanged("as it was")),
        )
        .await
        .unwrap();

        assert_eq!(report, "as it was");
        assert_eq!(
            std::fs::metadata(&file).unwrap().modified().unwrap(),
            modified
        );
    }

    /// `ExpectExists` on a missing note is not found, and the closure never
    /// runs. `Blind` creates the note, held to it still being absent.
    #[tokio::test]
    async fn a_missing_note_is_not_found_or_created_by_the_precondition() {
        let (dir, manager) = vault().await;

        let result = read_modify_write(
            &manager,
            Path::new("ghost.md"),
            &Precondition::ExpectExists,
            "test",
            |_| -> Result<Change<()>> { panic!("the change must not be worked out") },
        )
        .await;
        assert!(matches!(result, Err(Error::FileNotFound { .. })));
        assert!(!dir.path().join("ghost.md").exists());

        read_modify_write(
            &manager,
            Path::new("new.md"),
            &Precondition::Blind,
            "test",
            |existing| {
                assert!(existing.is_none());
                append_line(existing, "first line")
            },
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("new.md")).unwrap(),
            "first line\n"
        );
    }

    /// A note that appears between a `Blind` call's read and its write is
    /// built on, not replaced.
    #[tokio::test]
    async fn a_note_created_between_the_read_and_the_write_is_kept() {
        let (dir, manager) = vault().await;
        let file = dir.path().join("log.md");

        let mut runs = 0;
        read_modify_write(
            &manager,
            Path::new("log.md"),
            &Precondition::Blind,
            "test",
            |existing| {
                runs += 1;
                if runs == 1 {
                    std::fs::write(&file, "- written by someone else\n").unwrap();
                }
                append_line(existing, "- added by the tool")
            },
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "- written by someone else\n- added by the tool\n"
        );
    }

    /// A note that keeps changing under the call gives up with the conflict
    /// instead of looping forever.
    #[tokio::test]
    async fn retries_are_bounded() {
        let (dir, manager) = vault().await;
        let file = dir.path().join("n.md");
        std::fs::write(&file, "0\n").unwrap();

        let mut runs = 0;
        let result = read_modify_write(
            &manager,
            Path::new("n.md"),
            &Precondition::ExpectExists,
            "test",
            |existing| {
                runs += 1;
                std::fs::write(&file, format!("{runs}\n")).unwrap();
                append_line(existing, "- added by the tool")
            },
        )
        .await;

        assert!(matches!(result, Err(Error::ConcurrencyError { .. })));
        assert_eq!(runs, MAX_ATTEMPTS);
        assert!(
            !std::fs::read_to_string(&file)
                .unwrap()
                .contains("added by the tool")
        );
    }
}
