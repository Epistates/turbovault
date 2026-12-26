//! Opening files a vault's own contents could have pointed somewhere else.
//!
//! A vault can arrive from anywhere: a clone, an archive, a synced folder.
//! Whatever TurboVault keeps under the vault's folder (snapshots, settings it
//! reads from `.obsidian`) may therefore have been put there by someone else,
//! and a path that looks like a small file can be a symlink to any file on
//! the machine, a pipe, or a device that never ends. These helpers open only
//! what is really a file, where it says it is.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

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
    read_limited(open_regular_file(path)?, limit)
}

/// Read all of `file`, refusing more than `limit` bytes without ever reading
/// beyond `limit + 1` of them.
fn read_limited(file: File, limit: u64) -> io::Result<Vec<u8>> {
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

/// The folders a vault keeps away from the note tools, because what is in
/// them is run or trusted: Git hooks, Obsidian plugins, TurboVault's own
/// audit trail, installed packages.
pub(crate) const PROTECTED_FOLDERS: [&str; 4] =
    [".git", ".obsidian", ".turbovault", "node_modules"];

/// Reading the files of one vault, where a note may be a symlink.
///
/// [`open_regular_file`] refuses every symlink, which is right for what
/// TurboVault keeps for itself. A vault's own notes are different: people
/// link one note to another, or a folder of notes into place, and those links
/// have always read through. They may go on doing so while they stay inside
/// the vault. A link is followed only when everything it leads to is
///
/// - a regular file,
/// - inside the vault's real folder, and
/// - not in or under a protected folder or file (`.git`, `.obsidian`,
///   `.turbovault`, `node_modules`, and whatever else the vault protects).
///
/// Anything else is refused with an error that says which. A path that is no
/// symlink opens as it does with [`open_regular_file`], so symlinks in the
/// folders leading to a note stay the business of the vault's path
/// resolution, which checks where the whole path lands before anything is
/// opened. Writes are not affected: replacing a symlinked note replaces the link and never the file
/// it points to.
#[derive(Debug, Clone)]
pub struct VaultFiles {
    root: PathBuf,
    /// Folded with [`crate::fold_file_name`], as the note tools compare names.
    protected: HashSet<String>,
}

impl VaultFiles {
    /// Files under `root`. `protected` names a link may not lead into, on top
    /// of `.git`, `.obsidian`, `.turbovault` and `node_modules`.
    pub fn new<I, S>(root: impl Into<PathBuf>, protected: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            root: root.into(),
            protected: PROTECTED_FOLDERS
                .iter()
                .map(|name| crate::fold_file_name(name))
                .chain(
                    protected
                        .into_iter()
                        .map(|name| crate::fold_file_name(name.as_ref())),
                )
                .collect(),
        }
    }

    /// Open the file at `path` for reading, only if it is a regular file in
    /// the vault: itself, or what a symlink there leads to. See the type's
    /// docs for what a link may lead to.
    ///
    /// The symlink is resolved first and the resolved path is what gets
    /// opened, without following anything at its end. The opened file is then
    /// checked to be the file the link still leads to, so a link swapped for
    /// another between the two steps is refused rather than read.
    ///
    /// This blocks. Call it from `spawn_blocking` in async code.
    pub fn open(&self, path: &Path) -> io::Result<File> {
        if !std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            return open_regular_file(path);
        }
        // A dangling link, or a loop, fails here; a dangling link is not found.
        let real = std::fs::canonicalize(path)?;
        let real_root = std::fs::canonicalize(&self.root)?;
        let inside = real.strip_prefix(&real_root).map_err(|_| {
            not_a_regular_file("it is a symbolic link to somewhere outside the vault")
        })?;
        if let Some(name) = inside.components().find_map(|component| match component {
            std::path::Component::Normal(name) => {
                let name = name.to_string_lossy();
                self.protected
                    .contains(&crate::fold_file_name(&name))
                    .then(|| name.into_owned())
            }
            _ => None,
        }) {
            return Err(not_a_regular_file(&format!(
                "it is a symbolic link into {name}, which the note tools keep out of reach"
            )));
        }
        // Looked at before the open so a pipe or a device is never opened.
        if !std::fs::metadata(&real)?.is_file() {
            return Err(not_a_regular_file(
                "it is a symbolic link to something that is not a regular file",
            ));
        }
        let file = no_follow(OpenOptions::new().read(true)).open(&real)?;
        let opened = file.metadata()?;
        if !opened.is_file() {
            return Err(not_a_regular_file(
                "it is a symbolic link to something that is not a regular file",
            ));
        }
        // Something along the way may have been swapped for a link elsewhere
        // since the path was resolved, which `open` above would have followed
        // without a word. What is open must still be what the path leads to.
        let unchanged = std::fs::canonicalize(path).is_ok_and(|now| now == real)
            && std::fs::metadata(path).is_ok_and(|now| same_file(&opened, &now));
        if !unchanged {
            return Err(not_a_regular_file(
                "the symbolic link changed while it was being opened",
            ));
        }
        Ok(file)
    }

    /// Read the file at `path` as [`Self::open`] opens it, refusing one
    /// longer than `limit` bytes. No more than `limit + 1` bytes are ever
    /// read, whatever size the file reports.
    ///
    /// This blocks. Call it from `spawn_blocking` in async code.
    pub fn read(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        read_limited(self.open(path)?, limit)
    }
}

/// Whether two files' metadata are of one file: the same device and inode on
/// Unix. Elsewhere there is no id to compare, and the paths agreeing is all
/// there is.
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (a.dev(), a.ino()) == (b.dev(), b.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        true
    }
}

/// Make `options` create a file only its owner can read and write (0600 on
/// Unix). An existing file keeps its mode. Elsewhere it changes nothing.
pub fn owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Create the folder `dir`, and any parents it is missing, so only their
/// owner can open them (0700 on Unix), then make `dir` itself owner-only if
/// it was already there. Elsewhere it creates them as usual.
///
/// For folders that hold what the server keeps about vaults, which other
/// users on the machine have no business reading. Tightening a folder that
/// was already there is best effort: a filesystem without Unix modes, or a
/// folder someone else owns, keeps the mode it has, with a warning.
pub fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    if let Err(error) = restrict_to_owner(dir) {
        tracing::warn!(
            "Could not make {} private to its owner: {error}",
            dir.display()
        );
    }
    Ok(())
}

/// Make the file or folder at `path` accessible to its owner only: 0600 for
/// a file and 0700 for a folder on Unix. Refuses symlinks so a link placed at
/// `path` cannot redirect the permission change. Elsewhere it does nothing.
pub fn restrict_to_owner(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(not_a_regular_file("refusing to chmod a symlink"));
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let opened = file.metadata()?;
        let mode = if opened.is_dir() { 0o700 } else { 0o600 };
        if opened.permissions().mode() & 0o777 != mode {
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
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

    #[cfg(unix)]
    #[test]
    fn private_folders_and_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let dir = TempDir::new().unwrap();
        let nested = dir.path().join("a/b");
        create_private_dir_all(&nested).unwrap();
        assert_eq!(mode(&nested), 0o700);
        assert_eq!(mode(&dir.path().join("a")), 0o700);

        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_private_dir_all(&open).unwrap();
        assert_eq!(mode(&open), 0o700);

        let file = nested.join("f");
        owner_only(OpenOptions::new().write(true).create_new(true))
            .open(&file)
            .unwrap();
        assert_eq!(mode(&file), 0o600);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        restrict_to_owner(&file).unwrap();
        assert_eq!(mode(&file), 0o600);
    }

    /// `/dev/zero` reports a length of zero and never ends.
    #[cfg(unix)]
    #[test]
    fn a_device_is_refused_without_reading_it() {
        let refused = read_regular_file(Path::new("/dev/zero"), 16).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
    }

    /// A vault, a folder beside it standing in for the rest of the machine,
    /// and the vault's files as the note tools read them.
    #[cfg(unix)]
    fn vault() -> (TempDir, PathBuf, PathBuf, VaultFiles) {
        let dir = TempDir::new().unwrap();
        let vault = dir.path().join("vault");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(vault.join("notes")).unwrap();
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        std::fs::create_dir_all(vault.join(".turbovault")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let files = VaultFiles::new(&vault, [".DS_Store"]);
        (dir, vault, outside, files)
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_a_note_in_the_vault_reads_through() {
        let (_dir, vault, _outside, files) = vault();
        std::fs::write(vault.join("notes/real.md"), "the note").unwrap();
        std::os::unix::fs::symlink("notes/real.md", vault.join("alias.md")).unwrap();
        std::os::unix::fs::symlink(vault.join("notes"), vault.join("folder")).unwrap();

        assert_eq!(
            files.read(&vault.join("alias.md"), 100).unwrap(),
            b"the note"
        );
        assert_eq!(
            files.read(&vault.join("folder/real.md"), 100).unwrap(),
            b"the note"
        );
        // The limit holds through a link as it does without one.
        let too_long = files.read(&vault.join("alias.md"), 3).unwrap_err();
        assert_eq!(too_long.kind(), io::ErrorKind::FileTooLarge);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_vault_is_refused_and_says_so() {
        let (_dir, vault, outside, files) = vault();
        std::fs::write(outside.join("secret.md"), "secret").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), vault.join("leak.md")).unwrap();

        let refused = files.open(&vault.join("leak.md")).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        assert!(
            refused.to_string().contains("outside the vault"),
            "{refused}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_into_a_protected_place_is_refused() {
        let (_dir, vault, _outside, files) = vault();
        std::fs::write(vault.join(".obsidian/app.json"), "{}").unwrap();
        std::fs::write(vault.join(".turbovault/log"), "log").unwrap();
        std::fs::write(vault.join("notes/.DS_Store"), "x").unwrap();
        std::os::unix::fs::symlink(".obsidian/app.json", vault.join("a.md")).unwrap();
        std::os::unix::fs::symlink(".turbovault/log", vault.join("b.md")).unwrap();
        std::os::unix::fs::symlink("notes/.DS_Store", vault.join("d.md")).unwrap();

        for link in ["a.md", "b.md", "d.md"] {
            let refused = files.open(&vault.join(link)).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{link}");
            assert!(
                refused.to_string().contains("keep out of reach"),
                "{link}: {refused}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_something_that_is_not_a_file_is_refused() {
        let (_dir, vault, _outside, files) = vault();
        std::os::unix::fs::symlink(vault.join("notes"), vault.join("folder.md")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", vault.join("zero.md")).unwrap();
        // Outside the vault too, but the device is what is wrong with it.
        for link in ["folder.md", "zero.md"] {
            let refused = files.open(&vault.join(link)).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{link}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_not_found_and_a_loop_is_refused() {
        let (_dir, vault, _outside, files) = vault();
        std::os::unix::fs::symlink("nowhere.md", vault.join("dangling.md")).unwrap();
        std::os::unix::fs::symlink("loop-b.md", vault.join("loop-a.md")).unwrap();
        std::os::unix::fs::symlink("loop-a.md", vault.join("loop-b.md")).unwrap();

        let missing = files.open(&vault.join("dangling.md")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert!(files.open(&vault.join("loop-a.md")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_plain_file_opens_as_it_always_did() {
        let (_dir, vault, _outside, files) = vault();
        std::fs::write(vault.join("plain.md"), "plain").unwrap();
        assert_eq!(files.read(&vault.join("plain.md"), 10).unwrap(), b"plain");
        assert_eq!(
            files.open(&vault.join("absent.md")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(files.open(&vault.join("notes")).is_err());
    }
}
