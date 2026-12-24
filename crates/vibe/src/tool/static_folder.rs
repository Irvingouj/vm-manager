//! The static folder of a project, as the tool reads it (blackbox/CONTRACT.md,
//! "Static files: What is carried, and what is refused"): the one reader that
//! `vibe check` (the sixth check, `static`), `vibe deploy` and the local run
//! all go through, so that what one refuses the others refuse in the same
//! words.
//!
//! It walks the folder beneath `directory` and lists the regular files that
//! are carried (a name that begins with `.` is not, but `.well-known` is),
//! each by its path with `/` between segments, and refuses what the contract
//! names: a link, anything that is neither a file nor a folder, a path that is
//! not UTF-8, holds a control character or a `\`, or is too long, a file
//! larger than 25 MiB, more than 2,000 files, more than 100 MiB in all.
//!
//! **Bounds.** Of the files only the first [`MAX_FILES`] and one more are
//! kept (the rest are counted), at most [`MAX_PROBLEMS`] refused paths are
//! kept (the rest are counted), a folder is read name by name and the walk is
//! held to the command's own time (the check's, the deploy's); a file is read
//! in pieces of [`PIECE`] bytes to be hashed.
//!
//! The walk is blocking and bounded as above, on the tool's one thread; a
//! file's hash and its read again before sending run on a bounded blocking
//! thread of their own, as the project's other files are read.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use rustix::fs::{CWD, FileType, Mode, OFlags};

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use super::Ending;
use super::wire::Notice;
use crate::static_serve::{Disk, LocalFolder, OnDisk};
use crate::static_site::{
    Digest, File, MAX_FILE_BYTES, MAX_FILES, MAX_TOTAL_BYTES, PathFault, path_fault,
};

/// The check that reads the folder.
pub(super) const CHECK: &str = "static";

/// The refused paths one reading names; the rest are counted.
const MAX_PROBLEMS: usize = 50;

/// What is read of a file at a time to hash it.
const PIECE: usize = 64 * 1024;

/// The one folder a Version's files may begin beneath, which the contract
/// carries even though its name begins with `.`.
const WELL_KNOWN: &[u8] = b".well-known";

words! {
    /// The rule a path of the folder is refused by (`static-file-refused`'s
    /// `rule`).
    Rule {
        /// A symbolic link, to a file or to a folder.
        Link => "link",
        /// Neither a regular file nor a folder (a pipe, a socket, a device),
        /// or a folder that cannot be read.
        NotAFile => "not-a-file",
        /// A path that is not UTF-8.
        NotUtf8 => "not-utf8",
        /// A control character or a `\`.
        Character => "character",
        /// More than 1,024 bytes.
        PathTooLong => "path-too-long",
        /// A file larger than 25 MiB.
        FileTooLarge => "file-too-large",
    }
}

/// A file of the folder that is carried.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    /// Beneath the folder, with `/` between segments.
    pub path: String,
    /// Where it is on this machine.
    pub on_disk: PathBuf,
    /// Beneath the project root, one component per path segment.
    pub beneath: PathBuf,
    /// Its size when the walk read its metadata.
    pub size: u64,
}

/// The files of a folder that holds nothing refused.
#[derive(Debug)]
pub(super) struct Folder {
    /// The project root the folder was read from.
    pub root: PathBuf,
    /// By path, bytewise.
    pub files: Vec<Entry>,
}

/// A fault of the folder: one problem of the check `static`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Problem {
    /// `directory` is not there, is not a folder, or is a link (or a part of
    /// its path inside the project is one).
    Directory { directory: String },
    /// One path is refused by a rule.
    Refused { path: String, rule: Rule },
    /// More paths were refused than are named.
    More { more: usize },
    /// More than 2,000 files.
    TooManyFiles { files: usize },
    /// More than 100 MiB in all.
    TooLarge { bytes: u64 },
}

/// The members `static-too-many-files` adds to its problem.
#[derive(Serialize)]
struct TooManyMembers {
    files: usize,
    limit: usize,
}

/// The members `static-too-large` adds to its problem.
#[derive(Serialize)]
struct TooLargeMembers {
    bytes: u64,
    limit: u64,
}

impl Problem {
    /// The word of the problem's `reason`.
    pub(super) fn reason(&self) -> &'static str {
        match self {
            Self::Directory { .. } => "static-directory",
            Self::Refused { .. } | Self::More { .. } => "static-file-refused",
            Self::TooManyFiles { .. } => "static-too-many-files",
            Self::TooLarge { .. } => "static-too-large",
        }
    }

    /// What the check says of it, with the members the contract names, each
    /// message naming the fix.
    pub(super) fn notice(&self, root: &str) -> Notice {
        let notice = Notice::new(self.reason(), self.message(root)).found_by(CHECK);
        match self {
            Self::Directory { directory } => notice.with("directory", directory),
            Self::Refused { path, rule } => notice.with("path", path).with("rule", &rule.word()),
            Self::More { more } => notice.with("more", more),
            Self::TooManyFiles { files } => notice.with_all(&TooManyMembers {
                files: *files,
                limit: MAX_FILES,
            }),
            Self::TooLarge { bytes } => notice.with_all(&TooLargeMembers {
                bytes: *bytes,
                limit: MAX_TOTAL_BYTES,
            }),
        }
    }

    /// The words of the problem, for a person; `root` is the folder's name.
    pub(super) fn message(&self, root: &str) -> String {
        match self {
            Self::Directory { directory } => format!(
                "static.directory in manifest.ts names {directory}, which is not a folder of the project (it is not there, is a file, or is a link, or a folder on its way is): make it a real folder, or correct static.directory, then run vibe check again"
            ),
            Self::Refused { path, rule } => {
                let fix = match rule {
                    Rule::Link => {
                        "it is a link, and links are not carried: replace it with the file itself, or remove it"
                    }
                    Rule::NotAFile => {
                        "it is neither a file nor a folder (or cannot be read): remove it, or make it readable"
                    }
                    Rule::NotUtf8 => "its name is not UTF-8 text: rename it with a name that is",
                    Rule::Character => {
                        "its name holds a control character or a backslash: rename it without"
                    }
                    Rule::PathTooLong => {
                        "its path is longer than 1,024 bytes: shorten the names, or move it up"
                    }
                    Rule::FileTooLarge => {
                        "it is larger than 25 MiB, the most a file may be: make it smaller, or serve it from somewhere else"
                    }
                };
                format!("{root}/{path} is refused: {fix}, then run vibe check again")
            }
            Self::More { more } => format!(
                "{more} more paths of {root} are refused, and are not named: correct the ones named, then run vibe check again to see the rest"
            ),
            Self::TooManyFiles { files } => format!(
                "{root} holds {files} files, and a Version has at most {MAX_FILES}: remove some, or serve them from somewhere else, then run vibe check again"
            ),
            Self::TooLarge { bytes } => format!(
                "the files of {root} add up to {bytes} bytes, and a Version has at most {MAX_TOTAL_BYTES} (100 MiB): remove some, or make them smaller, then run vibe check again"
            ),
        }
    }
}

impl Folder {
    /// The folder as a request of the local run is handed it.
    pub(super) fn disk(self, not_found: crate::static_site::NotFound) -> LocalFolder {
        LocalFolder(std::sync::Arc::new(Disk::new(
            not_found,
            self.files.into_iter().map(|entry| OnDisk {
                path: entry.path,
                place: entry.on_disk,
            }),
        )))
    }
}

/// The ending of a command of the local run that finds `problem` (`vibe
/// request`): the check's reason and members, exit code `1`.
pub(super) fn ending(problem: &Problem, root: &str) -> Ending {
    let notice = problem.notice(root);
    super::deploy::detailed_refusal(&notice.reason, &notice.message, notice.more)
}

/// The folder `directory` of `project` (as the Manifest wrote it, a trailing
/// `/` dropped by the tooling), read: its files, or what is refused of it.
pub(super) fn read(project: &Path, directory: &str) -> Result<Folder, Vec<Problem>> {
    let Some(root) = locate(project, directory) else {
        return Err(vec![Problem::Directory {
            directory: directory.to_owned(),
        }]);
    };
    let mut walk = Walk::default();
    walk.folder(&root, "", Path::new(directory));
    let files = walk.end()?;
    Ok(Folder {
        root: project.to_path_buf(),
        files,
    })
}

/// The folder's place when every part of its path from the project's root is
/// a real folder (not a link).
fn locate(project: &Path, directory: &str) -> Option<PathBuf> {
    let mut place = project.to_path_buf();
    for segment in directory.split('/') {
        place.push(segment);
        let kind = fs::symlink_metadata(&place).ok()?.file_type();
        if !kind.is_dir() {
            return None;
        }
    }
    Some(place)
}

/// What a walk of the folder has found so far.
#[derive(Default)]
struct Walk {
    files: Vec<Entry>,
    /// Every regular file seen, the kept ones and the others.
    found: usize,
    bytes: u64,
    refused: Vec<Problem>,
    /// Refused paths past [`MAX_PROBLEMS`].
    more: usize,
}

impl Walk {
    fn refuse(&mut self, path: String, rule: Rule) {
        if self.refused.len() < MAX_PROBLEMS {
            self.refused.push(Problem::Refused { path, rule });
        } else {
            self.more = self.more.saturating_add(1);
        }
    }

    /// The names in `place`, in byte order, each looked at and, a folder,
    /// entered. `prefix` is the path of `place` beneath the folder, with a
    /// `/` after it, or empty at the folder itself; `beneath` is `place`
    /// beneath the project root.
    fn folder(&mut self, place: &Path, prefix: &str, beneath: &Path) {
        let mut names: Vec<std::ffi::OsString> = match fs::read_dir(place) {
            Ok(entries) => entries
                .filter_map(|entry| entry.ok().map(|e| e.file_name()))
                .collect(),
            Err(_) => {
                self.refuse(prefix.trim_end_matches('/').to_owned(), Rule::NotAFile);
                return;
            }
        };
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        for name in names {
            self.name(place, prefix, beneath, &name);
        }
    }

    fn name(&mut self, place: &Path, prefix: &str, beneath: &Path, name: &OsStr) {
        let on_disk = place.join(name);
        let Ok(metadata) = fs::symlink_metadata(&on_disk) else {
            self.refuse(shown(prefix, name), Rule::NotAFile);
            return;
        };
        let kind = metadata.file_type();
        // Not carried, and not mentioned: a name that begins with `.`, but
        // the folder `.well-known`.
        if name.as_bytes().first() == Some(&b'.')
            && !(kind.is_dir() && name.as_bytes() == WELL_KNOWN)
        {
            return;
        }
        let shown = shown(prefix, name);
        if kind.is_symlink() {
            self.refuse(shown, Rule::Link);
            return;
        }
        if !kind.is_dir() && !kind.is_file() {
            self.refuse(shown, Rule::NotAFile);
            return;
        }
        let Some(text) = name.to_str() else {
            self.refuse(shown, Rule::NotUtf8);
            return;
        };
        let path = format!("{prefix}{text}");
        let fault = path_fault(&path);
        if kind.is_dir() {
            // Only a character of a folder's name is refused at the folder:
            // how long a path is, is said of its files.
            if matches!(fault, Some(PathFault::Character | PathFault::Shape)) {
                self.refuse(path, Rule::Character);
                return;
            }
            self.folder(&on_disk, &format!("{path}/"), &beneath.join(text));
            return;
        }
        match fault {
            // A name read from a folder is never empty, `.`, `..` or has a
            // `/`: `Shape` cannot come of it, and says the nearest rule.
            Some(PathFault::Character | PathFault::Shape) => {
                self.refuse(path, Rule::Character);
                return;
            }
            Some(PathFault::TooLong) => {
                self.refuse(path, Rule::PathTooLong);
                return;
            }
            None => {}
        }
        let size = metadata.len();
        self.found = self.found.saturating_add(1);
        self.bytes = self.bytes.saturating_add(size);
        if size > MAX_FILE_BYTES {
            self.refuse(path, Rule::FileTooLarge);
            return;
        }
        // One past the most is kept: enough to say that there are too many.
        if self.files.len() <= MAX_FILES {
            self.files.push(Entry {
                path,
                on_disk,
                beneath: beneath.join(text),
                size,
            });
        }
    }

    /// What the walk found: the folder, or its problems.
    fn end(self) -> Result<Vec<Entry>, Vec<Problem>> {
        let Self {
            files,
            found,
            bytes,
            mut refused,
            more,
        } = self;
        if more > 0 {
            refused.push(Problem::More { more });
        }
        if found > MAX_FILES {
            refused.push(Problem::TooManyFiles { files: found });
        }
        if bytes > MAX_TOTAL_BYTES {
            refused.push(Problem::TooLarge { bytes });
        }
        if refused.is_empty() {
            Ok(files)
        } else {
            Err(refused)
        }
    }
}

/// A path of the folder for a person: lossy where the name is not text.
fn shown(prefix: &str, name: &OsStr) -> String {
    let mut path = String::from(prefix);
    path.push_str(&String::from_utf8_lossy(name.as_bytes()));
    path
}

/// The most a file read is given before it is stopped.
pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Opens `root` as the project folder (following whatever its own path
/// names), then `beneath` one component at a time below it, never following
/// a symbolic link beneath the root. The last component is opened as a
/// regular file only.
fn open_beneath(root: &Path, beneath: &Path) -> io::Result<fs::File> {
    let mut current = rustix::fs::openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(fs::File::from)
    .map_err(reason)?;
    let mut components = beneath.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the path is not beneath the project root",
            ));
        };
        if components.peek().is_some() {
            current = rustix::fs::openat(
                &current,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map(fs::File::from)
            .map_err(reason)?;
        } else {
            let file = rustix::fs::openat(
                &current,
                name,
                OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC
                    | OFlags::NOCTTY,
                Mode::empty(),
            )
            .map(fs::File::from)
            .map_err(reason)?;
            let stat = rustix::fs::fstat(&file).map_err(reason)?;
            if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "it is not a regular file",
                ));
            }
            return Ok(file);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "the path names no file",
    ))
}

/// Why a path beneath the project root could not be opened: a link or a
/// folder on its way says so in words; anything else as the system says.
fn reason(error: rustix::io::Errno) -> io::Error {
    match error {
        rustix::io::Errno::LOOP => io::Error::new(
            io::ErrorKind::InvalidInput,
            "it or a folder on its way is a symbolic link",
        ),
        rustix::io::Errno::NOTDIR => io::Error::new(
            io::ErrorKind::InvalidInput,
            "a folder on its way is not a directory",
        ),
        other => io::Error::from(other),
    }
}

/// Runs a bounded local file read on a blocking thread of its own, not on
/// an async worker, with a time limit.
async fn off_thread<R: Send + 'static>(
    work: impl FnOnce() -> io::Result<R> + Send + 'static,
) -> io::Result<R> {
    let mut work_set = tokio::task::JoinSet::new();
    #[expect(
        clippy::disallowed_methods,
        reason = "owner: static folder read JoinSet; bound: one bounded read per static file"
    )]
    let _worker = work_set.spawn_blocking(work);
    let joined = tokio::time::timeout(READ_TIMEOUT, work_set.join_next())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the read did not end in time"))?
        .ok_or_else(|| io::Error::other("the read ended without an answer"))?;
    match joined {
        Ok(read) => read,
        Err(_) => Err(io::Error::other("the read ended without an answer")),
    }
}

/// The digest and size of the bytes at `beneath` the project root `root`,
/// read in pieces of [`PIECE`] to at most the recorded `size` plus one and
/// requiring exactly that recorded size.
pub(super) async fn hash(root: &Path, beneath: &Path, recorded: u64) -> io::Result<File> {
    let root = root.to_path_buf();
    let beneath = beneath.to_path_buf();
    // Copied: the read owns its paths on its own thread; once a file.
    off_thread(move || hash_beneath(&root, &beneath, recorded)).await
}

fn hash_beneath(root: &Path, beneath: &Path, recorded: u64) -> io::Result<File> {
    let mut reading = open_beneath(root, beneath)?.take(recorded.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut piece = vec![0u8; PIECE];
    let mut size: u64 = 0;
    loop {
        let read = reading.read(&mut piece)?;
        let Some(taken) = piece.get(..read).filter(|taken| !taken.is_empty()) else {
            break;
        };
        hasher.update(taken);
        size = size.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
    }
    if size != recorded {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("it is no longer {recorded} bytes as it was when checked"),
        ));
    }
    Ok(File {
        digest: Digest::of_hash(&hasher.finalize()),
        size,
    })
}

/// Reads the file at `beneath` the project root `root` again, without
/// following a link below the root, at most `limit` bytes, on a blocking
/// thread of its own. The caller checks the size and digest.
pub(super) async fn read_again(root: &Path, beneath: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let root = root.to_path_buf();
    let beneath = beneath.to_path_buf();
    // Copied: the read owns its paths on its own thread; once a file.
    off_thread(move || {
        let mut reading = open_beneath(&root, &beneath)?.take(limit);
        let mut bytes = Vec::new();
        reading.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
    .await
}
