//! Opening files a vault's own contents could have pointed somewhere else.
//!
//! A vault can arrive from anywhere: a clone, an archive, a synced folder.
//! Whatever TurboVault keeps under the vault's folder (snapshots, settings it
//! reads from `.obsidian`) may therefore have been put there by someone else,
//! and a path that looks like a small file can be a symlink to any file on
//! the machine, a pipe, or a device that never ends. These helpers open only
//! what is really a file, where it says it is.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

/// Open `path` for reading, only if it is a regular file.
///
/// A symlink at `path` is refused rather than followed, so the file opened is
/// the one in the folder the caller chose. A pipe, socket, device or folder
/// is refused too, and the open never waits on one.
///
/// Symlinks in the folders leading to `path` are still followed: check those
/// separately when it matters where the folder really is.
///
/// This blocks. Call it from `spawn_blocking` in async code.
pub fn open_regular_file(path: &Path) -> io::Result<File> {
    // Looked at first so a symlink gets an error that says what is wrong.
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(not_a_regular_file("it is a symbolic link"));
    }
    let file = no_follow(OpenOptions::new().read(true)).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_a_regular_file("it is not a regular file"));
    }
    Ok(file)
}

/// Make `options` open the file at the path itself: a symlink there is
/// refused rather than followed (on Unix), and the open never waits for a
/// pipe's other end. Reads and writes of a regular file are unaffected.
///
/// The open still succeeds on a pipe, device or folder that is really at
/// the path; check the opened file's metadata when only a regular file will
/// do, as [`open_regular_file`] does.
pub fn no_follow(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options
}

/// Check that `path` is a folder itself rather than a symlink to one.
///
/// A folder TurboVault keeps inside a vault (`.turbovault/audit`, say) is
/// where it writes, so one that arrived as a symlink would send those writes
/// anywhere on the machine.
pub fn require_real_dir(path: &Path) -> io::Result<()> {
    let file_type = std::fs::symlink_metadata(path)?.file_type();
    if file_type.is_symlink() {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the folder is a symbolic link",
        ))
    } else if !file_type.is_dir() {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "it is not a folder",
        ))
    } else {
        Ok(())
    }
}

/// Read the regular file at `path`, refusing one longer than `limit` bytes.
///
/// The file is opened with [`open_regular_file`], and no more than
/// `limit + 1` bytes are ever read, whatever size the file reports.
///
/// This blocks. Call it from `spawn_blocking` in async code.
pub fn read_regular_file(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = open_regular_file(path)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("the file is larger than {limit} bytes"),
        ));
    }
    Ok(bytes)
}

fn not_a_regular_file(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn reads_a_regular_file_up_to_the_limit() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, b"12345").unwrap();

        assert_eq!(read_regular_file(&path, 5).unwrap(), b"12345");
        let too_long = read_regular_file(&path, 4).unwrap_err();
        assert_eq!(too_long.kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn a_missing_file_is_not_found() {
        let dir = TempDir::new().unwrap();
        let missing = open_regular_file(&dir.path().join("absent")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_folder_is_refused() {
        let dir = TempDir::new().unwrap();
        assert!(open_regular_file(dir.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused_even_to_a_regular_file() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"elsewhere").unwrap();
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let refused = open_regular_file(&link).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        assert!(refused.to_string().contains("symbolic link"), "{refused}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_folder_is_not_a_real_folder() {
        let dir = TempDir::new().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        require_real_dir(&real).unwrap();
        assert!(require_real_dir(&link).is_err());
        assert_eq!(
            require_real_dir(&dir.path().join("absent"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    /// `/dev/zero` reports a length of zero and never ends.
    #[cfg(unix)]
    #[test]
    fn a_device_is_refused_without_reading_it() {
        let refused = read_regular_file(Path::new("/dev/zero"), 16).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
    }
}
