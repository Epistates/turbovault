//! The one way TurboVault replaces a file's contents on disk.
//!
//! Every write that has to leave either the old file or the new one, never a
//! mix, goes through [`write_atomic`]: a note written by the direct backend, a
//! file materialized from a git commit, a rollback, a plugin's stored value.
//! There used to be one copy of this per caller, and each had lost something
//! different. None synced to disk, so a crash just after a reported success
//! could lose the write. None kept the replaced file's permissions. One named
//! its temp file `note.tmp` for every `note.md`, which overwrote and then
//! removed a real note of that name.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Replace the contents of `path` with `contents`, atomically and durably.
///
/// The bytes go to a uniquely named sibling first, are synced to disk, and
/// are then renamed over `path`, so a reader sees the old contents or the new
/// ones and never a torn file. The directory is synced after the rename where
/// the platform allows it, so the rename itself survives a crash. An existing
/// file keeps its permissions; a new one gets the process default, the same
/// as any other file it creates. Missing parent directories are created.
///
/// On failure the temp file is removed and `path` is untouched.
///
/// This blocks. Call it from `spawn_blocking` in async code.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = parent_of(path);
    fs::create_dir_all(parent)?;
    replace_file(parent, path, contents, false, || Ok(()))
}

/// [`write_atomic`] for a file inside `root`, a folder that has to be there
/// already.
///
/// Folders missing between `root` and the file are created; `root` itself
/// never is. A vault on a removable drive or a network share loses its folder
/// when the volume goes away, and a write that rebuilt the folder would leave
/// a new, nearly empty vault where the real one will be again. With `root`
/// missing this fails with [`io::ErrorKind::NotFound`] and creates nothing.
/// `path` must lie under `root`.
///
/// This blocks. Call it from `spawn_blocking` in async code.
pub fn write_atomic_under(root: &Path, path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = parent_of(path);
    create_dir_all_under(root, parent)?;
    replace_file(parent, path, contents, false, || Ok(()))
}

/// Publish a complete file only after the caller rechecks its preimage.
/// With create_only, publication itself fails if the name is taken.
pub fn write_guarded_under(
    root: &Path,
    path: &Path,
    contents: &[u8],
    create_only: bool,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let parent = parent_of(path);
    create_dir_all_under(root, parent)?;
    replace_file(parent, path, contents, create_only, check)
}

/// Create `dir` and any folder missing between it and `root`, but never
/// `root` itself: with `root` missing this fails with
/// [`io::ErrorKind::NotFound`] and creates nothing. `dir` must be `root` or
/// lie under it.
pub fn create_dir_all_under(root: &Path, dir: &Path) -> io::Result<()> {
    let below = dir.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not under {}", dir.display(), root.display()),
        )
    })?;
    // Reject any `..` component so a caller cannot escape `root` lexically.
    if below
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} escapes {}", dir.display(), root.display()),
        ));
    }
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("root directory {} does not exist", root.display()),
        ));
    }
    let mut current = root.to_path_buf();
    for component in below.components() {
        if matches!(component, std::path::Component::CurDir) {
            continue;
        }
        current.push(component);
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// The folder `path` is in: its parent, or the current folder for a bare
/// file name.
fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Write `contents` to a temp file in `parent`, which must exist, and rename
/// it over `path`.
fn replace_file(
    parent: &Path,
    path: &Path,
    contents: &[u8],
    create_only: bool,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let temp = parent.join(temp_name());
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let written = (|| {
        file.write_all(contents)?;
        if let Ok(existing) = fs::symlink_metadata(path)
            && !existing.file_type().is_symlink()
        {
            #[cfg(not(windows))]
            file.set_permissions(existing.permissions())?;
            #[cfg(windows)]
            {
                let mut perms = existing.permissions();
                perms.set_readonly(false);
                file.set_permissions(perms)?;
            }
        }
        file.sync_all()?;
        drop(file);
        check()?;
        if create_only {
            fs::hard_link(&temp, path)?;
            let _ = fs::remove_file(&temp);
            Ok(())
        } else {
            fs::rename(&temp, path)
        }
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }

    sync_dir(parent);
    Ok(())
}

const TEMP_PREFIX: &str = ".tvtmp-";

/// A fresh temp file name: short and fixed-length, so a target name that is
/// itself near the filesystem's 255-byte limit can still be written, and
/// hidden, so Obsidian and the note scan pass over it.
fn temp_name() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("{TEMP_PREFIX}{}", &id[..8])
}

/// Whether `name` (a file name, not a path) is one of [`write_atomic`]'s
/// temp files, such as one an interrupted write left behind.
pub fn is_temp_file_name(name: &str) -> bool {
    name.strip_prefix(TEMP_PREFIX)
        .is_some_and(|id| id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Sync a directory so a rename inside it is durable. Best effort: the write
/// has already landed, and Windows cannot open a directory to sync it.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| is_temp_file_name(name))
            .collect()
    }

    /// A name close to the 255-byte limit is legal, so it must be writable;
    /// a temp name derived from it would be longer than the limit.
    #[test]
    fn writes_a_name_near_the_length_limit() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(format!("{}.md", "n".repeat(230)));
        write_atomic(&path, b"long").unwrap();
        write_atomic(&path, b"longer").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"longer");
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn temp_names_are_recognized_and_hidden() {
        let name = temp_name();
        assert!(name.starts_with('.'), "{name}");
        assert!(name.len() <= 16, "{name}");
        assert!(is_temp_file_name(&name));
        assert!(!is_temp_file_name("note.md"));
        assert!(!is_temp_file_name(".tvtmp-notes.md"));
    }

    #[test]
    fn creates_and_replaces() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("a/b/note.md");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert!(leftovers(path.parent().unwrap()).is_empty());
    }

    /// The old rollback wrote through `note.tmp` for `note.md`, which clobbered
    /// a real file of that name and then renamed it away.
    #[test]
    fn leaves_a_sibling_with_the_temp_name_alone() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("note.tmp"), b"a real note").unwrap();
        write_atomic(&dir.path().join("note.md"), b"new").unwrap();
        assert_eq!(
            fs::read(dir.path().join("note.tmp")).unwrap(),
            b"a real note"
        );
    }

    /// Renaming over a directory fails, and the temp file must not outlive
    /// the failure.
    #[test]
    fn cleans_up_after_a_failed_rename() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("taken");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("inside"), b"x").unwrap();
        assert!(write_atomic(&path, b"new").is_err());
        assert!(
            leftovers(dir.path()).is_empty(),
            "{:?}",
            leftovers(dir.path())
        );
    }

    #[test]
    fn a_write_under_a_root_creates_the_folders_below_it() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("a/b/note.md");
        write_atomic_under(dir.path(), &path, b"one").unwrap();
        write_atomic_under(dir.path(), &path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        write_atomic_under(dir.path(), &dir.path().join("top.md"), b"top").unwrap();
        assert_eq!(fs::read(dir.path().join("top.md")).unwrap(), b"top");
    }

    /// The root is somebody's drive or share. When it is gone, a write must
    /// fail rather than start a new folder where it was.
    #[test]
    fn a_write_under_a_missing_root_creates_nothing() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("volume/vault");
        for path in [root.join("note.md"), root.join("a/b/note.md")] {
            let error = write_atomic_under(&root, &path, b"text").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        }
        assert!(!dir.path().join("volume").exists());
    }

    #[test]
    fn a_path_outside_the_root_is_refused() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("vault");
        fs::create_dir(&root).unwrap();
        let error =
            write_atomic_under(&root, &dir.path().join("other/note.md"), b"text").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(!dir.path().join("other").exists());
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_permissions_of_the_file_it_replaces() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("private.md");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
