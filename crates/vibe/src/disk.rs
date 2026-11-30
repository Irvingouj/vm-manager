//! Files on disk: the modes the program gives its files and folders, by
//! name, and the one write that lands whole or not at all (AGENTS.md, rule
//! 22; docs/adr/0033).
//!
//! A mode is written once, here, with the reason beside it, and used by
//! name: `0o600` in a call says nothing of why. [`write_atomic`] keeps the
//! strongest promise any of the four writers it replaced made: the file
//! appears under its name complete or not at all, its bytes and the rename
//! are on disk before it returns (the file and, as far as the system lets
//! it, its folder), a crash's leftover is replaced and a failed write leaves
//! none.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use rustix::fs::RawMode;

/// A file only its owner reads or writes: a credential, a key, a state
/// file, the control file of a running `vibe dev`.
pub const PRIVATE_FILE: u32 = 0o600;

/// A folder only its owner enters: the kept sign-in's folder, a scratch
/// folder, the data folder of the local Postgres.
pub const PRIVATE_FOLDER: u32 = 0o700;

/// [`PRIVATE_FILE`] as the raw mode `rustix` takes (a probe file).
pub const PRIVATE_FILE_RAW: RawMode = 0o600;

/// A Storage file: its owner writes it, its group may read it, whatever the
/// program's umask (blackbox/CONTRACT.md, Storage).
pub const STORAGE_FILE: RawMode = 0o640;

/// A folder of a Storage Resource's directory: the same, and the group may
/// enter it.
pub const STORAGE_FOLDER: RawMode = 0o750;

/// How [`write_atomic`] writes.
#[derive(Clone, Copy, Debug)]
pub struct Atomic<'a> {
    /// The file the bytes are written to first, beside the target (the same
    /// file system, so that the rename is one step).
    pub temporary: &'a Path,
    /// The mode of the file, whatever the umask (`None`: the system's
    /// default for a new file).
    pub mode: Option<u32>,
}

/// Why a private folder was not made.
#[derive(Debug, thiserror::Error)]
pub enum PrivateFolder {
    /// The folder (and what is above it) could not be made.
    #[error("the folder cannot be made: {0}")]
    Make(io::Error),
    /// The folder was made but its mode could not be set whatever the umask.
    #[error("the folder cannot be made private: {0}")]
    Restrict(io::Error),
}

/// `path` made (and what is above it), with [`PRIVATE_FOLDER`] as its mode
/// whatever the umask: the one way the program makes a folder only its owner
/// enters.
pub fn make_private_folder(path: &Path) -> Result<(), PrivateFolder> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER)
        .create(path)
        .map_err(PrivateFolder::Make)?;
    fs::set_permissions(path, Permissions::from_mode(PRIVATE_FOLDER))
        .map_err(PrivateFolder::Restrict)
}

/// Writes `content` to `path` whole or not at all: to `how.temporary`, made
/// new (what a crash left of it is removed first), synced, renamed over
/// `path`, and the folder synced. A failure removes the temporary file.
pub fn write_atomic(path: &Path, content: &[u8], how: &Atomic<'_>) -> io::Result<()> {
    match fs::remove_file(how.temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(mode) = how.mode {
        options.mode(mode);
    }
    let written = options
        .open(how.temporary)
        .and_then(|mut file| {
            if let Some(mode) = how.mode {
                file.set_permissions(Permissions::from_mode(mode))?;
            }
            file.write_all(content)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(how.temporary, path));
    if let Err(error) = written {
        drop(fs::remove_file(how.temporary));
        return Err(error);
    }
    // The rename itself made lasting; a folder that cannot be synced leaves
    // the file written all the same.
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Ok(folder) = File::open(folder.unwrap_or_else(|| Path::new("."))) {
        drop(folder.sync_all());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "vibe-disk-{name}-{}",
            crate::random::hex::<8>().unwrap()
        ));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_file_lands_whole_with_its_mode_whatever_the_umask() {
        let folder = scratch("mode");
        let path = folder.join("kept");
        let temporary = folder.join(".kept.tmp");
        let how = Atomic {
            temporary: &temporary,
            mode: Some(PRIVATE_FILE),
        };
        write_atomic(&path, b"one", &how).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one");
        assert_eq!(mode_of(&path), PRIVATE_FILE);
        assert!(!temporary.exists());
        // Over what is there, whole.
        write_atomic(&path, b"two, longer", &how).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two, longer");
        assert_eq!(mode_of(&path), PRIVATE_FILE);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_a_crash_left_is_replaced_and_a_failure_leaves_nothing() {
        let folder = scratch("crash");
        let path = folder.join("kept");
        let temporary = folder.join(".kept.tmp");
        fs::write(&temporary, b"half of an earlier write").unwrap();
        let how = Atomic {
            temporary: &temporary,
            mode: None,
        };
        write_atomic(&path, b"whole", &how).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"whole");
        assert!(!temporary.exists());
        // The target is a folder: the rename fails, the file written is
        // removed, and the target is as it was.
        let target = folder.join("a-folder");
        fs::create_dir(&target).unwrap();
        assert!(write_atomic(&target, b"x", &how).is_err());
        assert!(!temporary.exists());
        assert!(target.is_dir());
        // No folder for the file: nothing is made.
        let lost = folder.join("missing").join("kept");
        let there = Atomic {
            temporary: &folder.join("missing").join(".kept.tmp"),
            mode: None,
        };
        assert!(write_atomic(&lost, b"x", &there).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_names_are_the_modes_they_were() {
        assert_eq!(PRIVATE_FILE, 0o600);
        assert_eq!(PRIVATE_FOLDER, 0o700);
        assert_eq!(PRIVATE_FILE_RAW, 0o600);
        assert_eq!(STORAGE_FILE, 0o640);
        assert_eq!(STORAGE_FOLDER, 0o750);
    }
}
