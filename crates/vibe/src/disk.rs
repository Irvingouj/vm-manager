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
//!
//! Why not `tempfile` (rule 13; read in tempfile 3.27.0, 2026-12-01; ADR
//! 0033, "`disk` stays ours beside `tempfile`"): its `persist` and
//! `persist_noclobber` sync neither the file nor the folder
//! (`src/file/mod.rs` lines 174-177, 738-741); it opens the file with the
//! mode asked or `0o600`, under the umask, and never sets it again
//! (`src/file/imp/unix.rs` lines 13-27), where a write with no mode here
//! gets the system's default; its temporary's name comes from `fastrand`
//! (`src/util.rs` lines 45-63), not `crate::random`, and a crash's leftover
//! is never found again; and `persist_noclobber` fails where the file system
//! takes neither `RENAME_NOREPLACE` nor a hard link (`src/file/imp/unix.rs`
//! lines 94-135), where [`write_new_atomic`] makes the target with
//! `create_new`. Its temporary in the target's folder and its removal on a
//! failure are what these do too.

use std::ffi::CString;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write};
use std::os::fd::BorrowedFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, RawMode};

/// A file only its owner reads or writes: a credential, a key, a state
/// file, the control file of a running `vibe dev`.
pub const PRIVATE_FILE: u32 = 0o600;

/// A committed build input only its owner may read, write or execute.
pub const PRIVATE_EXECUTABLE: u32 = 0o700;

/// A folder only its owner enters: the kept sign-in's folder, a scratch
/// folder, the data folder of the local Postgres.
pub const PRIVATE_FOLDER: u32 = 0o700;

/// [`PRIVATE_FOLDER`] for descriptor-relative directory creation.
pub const PRIVATE_FOLDER_RAW: RawMode = 0o700;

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

/// `options` with [`PRIVATE_FILE`] as the mode a file it creates is given
/// (whatever the umask lets through): for a file that is opened rather than
/// written whole (a lock file, a log kept open and appended to), which
/// [`write_atomic`] does not serve.
pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    options.mode(PRIVATE_FILE)
}

/// `path` made, one level only (its parent must be there), with
/// [`PRIVATE_FOLDER`] as its mode. A folder that is there already is the
/// caller's to look at: `ErrorKind::AlreadyExists`, and its mode and what it
/// is (a link, a file) are not touched.
pub fn create_private_folder(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(PRIVATE_FOLDER).create(path)
}

pub(crate) async fn private_directory(path: &Path) -> io::Result<()> {
    tokio::fs::DirBuilder::new()
        .mode(PRIVATE_FOLDER)
        .create(path)
        .await
}

pub(crate) async fn private_tree(path: &Path) -> io::Result<()> {
    tokio::fs::DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER)
        .create(path)
        .await
}

/// A folder moved to `to` in one step (`from` and `to` on the same file
/// system): what a folder built beside its place becomes it by, whole or
/// not there. Where `to` is a folder that is not empty the system refuses,
/// and the caller says what that means.
pub fn move_folder(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Publish a completed checkout without replacing even an empty directory
/// that appeared while Git was running.
pub(crate) fn publish_folder(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
    Ok(())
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

/// How long a leftover of [`write_new_atomic`] (a crash's) is kept before
/// the next call removes it: far longer than a write takes.
const LEFTOVER_AGE: Duration = Duration::from_secs(60);

/// Why [`write_new_atomic`] did not write.
#[derive(Debug, thiserror::Error)]
pub enum WriteNew {
    /// No randomness for the temporary file's name.
    #[error("no randomness for a file name")]
    NoRandomness,
    /// The write failed; `ErrorKind::AlreadyExists` when anything is at the
    /// target.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// Writes `content` to `path` and never over anything: a second writer, or
/// a name that is already there, fails with `ErrorKind::AlreadyExists`
/// (any kind of entry, a dangling link too; nothing is written through
/// it). For a file that is made once and kept (a key).
///
/// What each path guarantees:
/// - **Where hard links work** (the usual): the bytes are written to a
///   temporary file beside the target, `.<name>.<random hex>.partial`,
///   made new (never one another writer made), mode set, synced, and put in
///   place with a hard link, which is one step that fails if the target
///   exists. The target is whole or not there, and no writer can link
///   another's half-written file, since each draws its own name. The
///   temporary is removed whichever way it ends. A crash leaves one at most;
///   the next call removes those of this target that are older than a
///   minute.
/// - **Where the file system refuses hard links** (some network and
///   container volumes): the target itself is made with `create_new` (so
///   anything there is refused, a link too, never followed), written and
///   synced; if that write fails part-way the target is removed. Whole or
///   not there as far as the file system lets it: a crash in the middle can
///   leave a short file, which the caller's reader refuses.
pub fn write_new_atomic(path: &Path, content: &[u8], mode: Option<u32>) -> Result<(), WriteNew> {
    write_new_with(path, content, mode, |from, to| fs::hard_link(from, to))
}

/// [`write_new_atomic`] with the step that puts the temporary file in place.
fn write_new_with(
    path: &Path,
    content: &[u8],
    mode: Option<u32>,
    place: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), WriteNew> {
    let name = path.file_name().ok_or_else(|| {
        WriteNew::Io(io::Error::new(
            ErrorKind::InvalidInput,
            "the target has no file name",
        ))
    })?;
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let prefix = format!(".{}.", name.to_string_lossy());
    remove_leftovers(folder, &prefix);
    let tag = crate::random::hex::<8>().map_err(|_| WriteNew::NoRandomness)?;
    let temporary = folder.join(format!("{prefix}{tag}.partial"));
    let written = create_with(&temporary, content, mode);
    let placed = written.and_then(|()| place(&temporary, path));
    drop(fs::remove_file(&temporary));
    match placed {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Err(error.into()),
        // The file system does not take the link: the target is made as it
        // is, whole or removed.
        Err(_) => {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            if let Some(mode) = mode {
                options.mode(mode);
            }
            let mut file = options.open(path)?;
            let filled = (|| {
                if let Some(mode) = mode {
                    file.set_permissions(Permissions::from_mode(mode))?;
                }
                file.write_all(content)?;
                file.sync_all()
            })();
            if let Err(error) = filled {
                drop(file);
                drop(fs::remove_file(path));
                return Err(error.into());
            }
        }
    }
    if let Ok(folder) = File::open(folder) {
        drop(folder.sync_all());
    }
    Ok(())
}

/// [`write_new_atomic`] for a target named in an already-open folder: the
/// same temporary naming, stale-leftover cleanup and no-replace
/// publication, all through that descriptor and never by building a path
/// again. Publication is one hard link with no replace: where the file
/// system refuses it the write fails so the caller refuses or retries, and
/// no final name is ever written directly.
pub(crate) fn write_new_atomic_at(
    folder: BorrowedFd<'_>,
    name: &str,
    content: &[u8],
    mode: Option<RawMode>,
) -> Result<(), WriteNew> {
    let prefix = format!(".{name}.");
    remove_leftovers_at(folder, &prefix);
    let tag = crate::random::hex::<8>().map_err(|_| WriteNew::NoRandomness)?;
    let temporary = format!("{prefix}{tag}.partial");
    if let Err(error) = create_new_at(folder, &temporary, content, mode) {
        return Err(error.into());
    }
    let linked = rustix::fs::linkat(folder, temporary.as_str(), folder, name, AtFlags::empty());
    // The temporary is this invocation's: remove it however the link ended.
    rustix::fs::unlinkat(folder, temporary.as_str(), AtFlags::empty()).ok();
    linked.map_err(io::Error::from)?;
    rustix::fs::fsync(folder)
        .map_err(io::Error::from)
        .map_err(WriteNew::Io)
}

/// The default mode of a file made without one, before the umask.
const NEW_FILE_MODE: RawMode = 0o666;

fn create_new_at(
    folder: BorrowedFd<'_>,
    name: &str,
    content: &[u8],
    mode: Option<RawMode>,
) -> io::Result<()> {
    let fd = rustix::fs::openat(
        folder,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(mode.unwrap_or(NEW_FILE_MODE)),
    )
    .map_err(io::Error::from)?;
    if let Some(mode) = mode
        && let Err(error) = rustix::fs::fchmod(&fd, Mode::from_raw_mode(mode))
    {
        drop(fd);
        rustix::fs::unlinkat(folder, name, AtFlags::empty()).ok();
        return Err(io::Error::from(error));
    }
    let mut file = File::from(fd);
    let filled = file.write_all(content).and_then(|()| file.sync_all());
    if let Err(error) = filled {
        drop(file);
        rustix::fs::unlinkat(folder, name, AtFlags::empty()).ok();
        return Err(error);
    }
    Ok(())
}

/// Most directory entries one leftover scan reads before leaving the rest
/// for the next call.
const LEFTOVER_SCAN_BOUND: usize = 1024;

/// Most matching leftover names one scan holds at once.
const LEFTOVER_NAMES_BOUND: usize = 64;

fn remove_leftovers_at(folder: BorrowedFd<'_>, prefix: &str) {
    let Ok(entries) = Dir::read_from(folder) else {
        return;
    };
    let mut names: Vec<CString> = Vec::new();
    for (scanned, entry) in entries.enumerate() {
        if scanned >= LEFTOVER_SCAN_BOUND || names.len() >= LEFTOVER_NAMES_BOUND {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_owned();
        let Ok(text) = std::str::from_utf8(name.as_bytes()) else {
            continue;
        };
        let Some(tag) = text
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(".partial"))
        else {
            continue;
        };
        if tag.len() != 16 || !tag.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        names.push(name);
    }
    for name in names {
        let Ok(stat) = rustix::fs::statat(folder, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW)
        else {
            continue;
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            continue;
        }
        let Some(modified) = crate::clock::unix_time_of(stat.st_mtime, stat.st_mtime_nsec) else {
            continue;
        };
        if modified.elapsed().is_ok_and(|age| age > LEFTOVER_AGE) {
            rustix::fs::unlinkat(folder, name.as_c_str(), AtFlags::empty()).ok();
        }
    }
}

/// A new file at `path`, written and synced.
fn create_with(path: &Path, content: &[u8], mode: Option<u32>) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let mut file = options.open(path)?;
    if let Some(mode) = mode {
        file.set_permissions(Permissions::from_mode(mode))?;
    }
    file.write_all(content)?;
    file.sync_all()
}

/// Removes what a crashed [`write_new_atomic`] left in `folder` under
/// `prefix` (`.<name>.<16 hex>.partial`) and older than [`LEFTOVER_AGE`]:
/// never one a live writer is at work on.
fn remove_leftovers(folder: &Path, prefix: &str) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(tag) = name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(".partial"))
        else {
            continue;
        };
        if tag.len() != 16 || !tag.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        // The file's own age, from its modification time.
        let old = entry
            .metadata()
            .ok()
            .filter(|meta| meta.is_file())
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > LEFTOVER_AGE);
        if old {
            drop(fs::remove_file(entry.path()));
        }
    }
}

/// `path` made (and what is above it) with [`PRIVATE_FOLDER`] as the mode
/// of what is made; a folder that is there is left as it is (its mode, its
/// owner, a link to a folder).
pub fn ensure_private_folder(path: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER)
        .create(path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let folder = crate::config::settings().temp_dir.join(format!(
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
    fn a_new_file_lands_whole_and_never_over_what_is_there() {
        let folder = scratch("new");
        let path = folder.join("key");
        write_new_atomic(&path, b"first", Some(PRIVATE_FILE)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert_eq!(mode_of(&path), PRIVATE_FILE);
        // Present: refused, the old bytes intact.
        let error = write_new_atomic(&path, b"second", Some(PRIVATE_FILE)).unwrap_err();
        assert!(matches!(&error, WriteNew::Io(e) if e.kind() == ErrorKind::AlreadyExists));
        assert_eq!(fs::read(&path).unwrap(), b"first");
        // A dangling link: refused, nothing written through it.
        let elsewhere = folder.join("elsewhere");
        let link = folder.join("link");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let error = write_new_atomic(&link, b"third", Some(PRIVATE_FILE)).unwrap_err();
        assert!(matches!(&error, WriteNew::Io(e) if e.kind() == ErrorKind::AlreadyExists));
        assert!(!elsewhere.exists());
        // No temporary file is left whichever way it ended.
        let names: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn where_hard_links_are_refused_the_target_is_made_as_it_is() {
        let folder = scratch("nolink");
        let path = folder.join("key");
        let refused = |_: &Path, _: &Path| Err(io::Error::from(ErrorKind::Unsupported));
        write_new_with(&path, b"first", Some(PRIVATE_FILE), refused).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert_eq!(mode_of(&path), PRIVATE_FILE);
        let error = write_new_with(&path, b"second", Some(PRIVATE_FILE), refused).unwrap_err();
        assert!(matches!(&error, WriteNew::Io(e) if e.kind() == ErrorKind::AlreadyExists));
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_crash_s_old_leftover_is_removed_and_a_young_one_is_not() {
        let folder = scratch("leftover");
        let old = folder.join(".key.0123456789abcdef.partial");
        let young = folder.join(".key.fedcba9876543210.partial");
        let other = folder.join(".other.0123456789abcdef.partial");
        for file in [&old, &young, &other] {
            fs::write(file, b"half").unwrap();
        }
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(600);
        File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        write_new_atomic(&folder.join("key"), b"k", None).unwrap();
        assert!(!old.exists());
        assert!(young.exists());
        assert!(other.exists());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn an_ensured_folder_is_private_when_made_and_left_alone_when_there() {
        let folder = scratch("ensure");
        let inner = folder.join("a").join("b");
        ensure_private_folder(&inner).unwrap();
        assert_eq!(mode_of(&inner), PRIVATE_FOLDER);
        fs::set_permissions(&inner, Permissions::from_mode(0o755)).unwrap();
        ensure_private_folder(&inner).unwrap();
        assert_eq!(mode_of(&inner), 0o755);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_private_file_and_a_private_folder_are_made_with_their_modes() {
        let folder = scratch("private");
        let file = folder.join("lock");
        private_file(OpenOptions::new().write(true).create(true))
            .open(&file)
            .unwrap();
        assert_eq!(mode_of(&file), PRIVATE_FILE);
        let inner = folder.join("inner");
        create_private_folder(&inner).unwrap();
        assert_eq!(mode_of(&inner), PRIVATE_FOLDER);
        assert_eq!(
            create_private_folder(&inner).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        let moved = folder.join("moved");
        move_folder(&inner, &moved).unwrap();
        assert!(moved.is_dir() && !inner.exists());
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
