//! The directory backend (ADR 0019, "The directory backend: nothing
//! escapes"): a Storage Resource is a directory beneath the installation's
//! storage root, held open from when the Resource is loaded, and every key
//! is reached from that descriptor one segment at a time, never through a
//! path string.
//!
//! - **Reaching a key.** Each folder of the key is opened with
//!   `openat(parent, segment, O_DIRECTORY | O_NOFOLLOW)` from the
//!   descriptor before it, and must be on the Resource's file system
//!   (`st_dev`); the last segment is looked at with `statat(...,
//!   AT_SYMLINK_NOFOLLOW)` and opened only when it is a regular file, with
//!   `O_NOFOLLOW | O_NONBLOCK`, then `fstat`ed again. A key has no `.`,
//!   `..` or empty segment (crate::storage::key), so nothing leads out; a
//!   link anywhere on the way is refused (`not-reachable` `link`), and one
//!   swapped in between two steps is refused at the next step. Everything
//!   is `rustix::fs`, safe Rust.
//! - **A get opens the file and answers its metadata and a
//!   [`Reader`](super::Reader)**: the file as it was when it was opened —
//!   a rename never changes what an open descriptor reads — each chunk a
//!   `pread` job on the file threads, ending after exactly `size` bytes; a
//!   file found shorter while it is read fails the read. A file larger
//!   than [`FILE_BYTES`](super::FILE_BYTES) is not opened.
//! - **A put** writes a new file in `.vibe-staging/` (`O_CREAT | O_EXCL`,
//!   mode `0640`, a random name) as its body arrives — one `pwrite` job a
//!   chunk — then, when the body has ended cleanly, sets the content type
//!   on it, `fsync`s it, makes the folders of the key that are missing
//!   (mode `0750`), renames it onto the key and `fsync`s the folders it
//!   changed. A reader sees the file before or after, never in part; a
//!   put that fails — the body failed, the bound, a full disk, a request
//!   that ended first — removes its staging file and lands nothing. A put
//!   racing a delete that removes one of its folders walks again (at most
//!   [`PUT_TRIES`] times).
//! - **A delete** unlinks the file, then removes each folder of the key
//!   that is left empty, deepest first.
//! - **A list** reads one folder at a time, keeping only the names that can
//!   be a key's segment and the [`PAGE`]+1 smallest after where the page
//!   starts (a folder's name taken as `name/`, which gives the byte order of
//!   whole keys), and walks depth-first. Links, FIFOs, devices and folders
//!   on another file system are passed over; with the delimiter, a folder
//!   is answered only when it holds a file that can be reached.
//! - **Opening.** Every opening of the directory, at start too, reaches it
//!   as a registration does: from the storage root the program was started
//!   with, one component at a time, following no link ([`Root`]'s walk).
//!   At start the directories are opened together, waited for
//!   [`START_WAIT`] in all; the opening job sets the state itself, so one
//!   answered late is in use as soon as it is. At most one opening of a
//!   Resource is under way at once.
//! - **Unavailable.** When the directory cannot be opened so, or its
//!   `.vibe-resource` is not there or names another Resource, every
//!   operation fails `unavailable`, nothing is written, the program's log
//!   says `storage-unavailable` at most once a minute (at once when the
//!   problem is another), and the directory is tried again at most every
//!   [`RETRY`], at an operation; `storage-available` once it can be used.
//! - **Still at its place.** At an operation, at most every [`RETRY`], one
//!   `stat` of the path (no link followed) tells whether it still names the
//!   directory held; when not, the one held is let go and the path opened
//!   again as above. Operations never follow the path.
//!
//! All file work runs on the program's file threads (crate::storage::files).
//!
//! [`Root`] is the storage root and the registration of a directory
//! beneath it (blackbox/CONTRACT.md, "Registering a Storage Resource").

use std::collections::BinaryHeap;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, MutexGuard};
use rustix::fs::{AtFlags, CWD, Dev, Dir, FileType, Mode, OFlags, RawMode, Stat, XattrFlags};
use rustix::io::Errno;

use super::files::Files;
use super::key::{self, KEY_BYTES, Key, SEGMENTS};
use super::{
    Backend, CHUNK, CONTENT_TYPE_ATTRIBUTE, CONTENT_TYPE_BYTES, Delimiter, FILE_BYTES, Failure,
    GivenUp, Got, Kind, ListQuery, Metadata, NotServed, OPERATION_TIME, Op, PAGE,
    PRIVATE_BINDING_HEX, PRIVATE_INSTALLATION_HEX, Page, Position, PrivateBindingId,
    PrivateInstallationId, Reading, Source, Unreachable, Until, content_type_of, etag_of,
    is_content_type,
};
use crate::answer::RefusalReason;
use crate::application_name::ApplicationName;
use crate::boundary::BodyMessage;
use crate::disk;
use crate::http_read::{Span, Taking, Verdict};
use crate::log;
use crate::random;
use crate::resource_name::ResourceName;
use bytes::{Bytes, BytesMut};
use rustix::io::{pread, pwrite};
use tokio::sync::Notify;
use tokio::sync::mpsc::error::TryRecvError;

/// The marker a Resource's directory holds, naming the Resource.
pub const MARKER: &str = ".vibe-resource";

/// Where a put writes its file before it lands.
pub const STAGING: &str = ".vibe-staging";

/// The most entries of an expired Application's private namespace one
/// removal turn visits. Past it (or past [`PRIVATE_REMOVE_TURN`]) the
/// removal is left for the next turn, keeping the name reserved.
const PRIVATE_REMOVE_ENTRIES: usize = 1024;

/// The longest one removal turn spends on an expired Application's
/// private namespaces. The file worker stops between entries and the next
/// turn continues with what is left.
const PRIVATE_REMOVE_TURN: Duration = Duration::from_secs(1);

/// How long cleanup waits for one removal turn on the file threads.
const PRIVATE_REMOVE_WAIT: Duration = Duration::from_secs(3);

/// The reserved directory beneath `.vibe-staging/` that holds private
/// namespaces and the installation's portable marker.
const PRIVATE_BASE: &str = "private-v1";

/// The portable marker inside that reserved directory, recording the
/// installation's durable identity and the binding identifier (ADR 0052).
const PRIVATE_MARKER: &str = ".vibe-installation";

/// The fixed first line of the portable marker layout.
const PRIVATE_MARKER_HEADER: &str = "vibe-private-storage-1";

/// The marker layout: a header line, the installation identity, and the
/// binding identifier, each on its own line in lower-case hex.
const PRIVATE_MARKER_BYTES: usize =
    PRIVATE_MARKER_HEADER.len() + 1 + PRIVATE_INSTALLATION_HEX + 1 + PRIVATE_BINDING_HEX + 1;

/// How long one root marker check, binding or name lookup waits on the
/// file threads.
const PRIVATE_ROOT_WAIT: Duration = Duration::from_secs(3);

/// What binding a configured storage root for expiry cleanup came to.
/// `Bound` carries the binding identifier whose marker was published or
/// adopted on the root; the row must confirm it before files are removed.
pub(crate) enum CleanupBinding {
    Bound(PrivateBindingId),
    Unused,
    Missing,
    Refused,
}

/// A configured storage root and its reserved private base, opened
/// together and pinned for one operation or cleanup turn. Every private
/// directory and marker check is reached through these descriptors,
/// never by opening the configured path again.
pub(crate) struct PrivateBase {
    root: Opened,
    base: Opened,
    source: Arc<Root>,
}

impl PrivateBase {
    fn namespace(&self, namespace: &Namespace) -> Result<Arc<Opened>, Failure> {
        if self.root.dev != self.base.dev {
            return Err(Failure::Unavailable);
        }
        private_child(&self.base, namespace.as_str()).map(Arc::new)
    }

    fn marker(&self) -> PrivateMarker {
        if self.root.dev != self.base.dev {
            return PrivateMarker::Invalid;
        }
        read_private_marker(self.base.fd.as_fd())
    }

    fn matches(&self, installation: &PrivateInstallationId, binding: &PrivateBindingId) -> bool {
        matches!(
            self.marker(),
            PrivateMarker::Valid {
                installation: own,
                binding: held,
            } if own == *installation && held == *binding
        )
    }

    fn publish_marker(
        &self,
        installation: &PrivateInstallationId,
        binding: &PrivateBindingId,
    ) -> bool {
        write_private_marker(self.base.fd.as_fd(), installation, binding)
    }

    fn staging(&self) -> Result<OwnedFd, Failure> {
        // One staging area outside all key spaces. Only the first private
        // put sweeps crash debris; empty_staging also skips every
        // concurrent put bearing this process's mark.
        if !self.source.swept.swap(true, Ordering::Relaxed) {
            empty_staging(&self.base);
        }
        staging(&self.base)
    }
}

/// How the stored private root path is opened for one operation.
#[derive(Clone, Copy)]
enum RootLookup {
    Existing,
    /// On first use, the local run's final `storage` directory may be
    /// made; an installation's configured root never is.
    LocalOnUse,
}

/// Whether opening the reserved private base may make its folders.
#[derive(Clone, Copy)]
enum ReservedBaseOpen {
    Existing,
    Create,
}

/// Whether binding is for a private operation or for expiry cleanup.
#[derive(Clone, Copy)]
enum BindMode {
    Use,
    Cleanup,
}

/// A configured root opened and bound for one first-binding attempt: the
/// pinned base and the binding identifier its marker carries.
pub(crate) struct BoundRoot {
    pub(crate) base: Arc<PrivateBase>,
    pub(crate) binding: PrivateBindingId,
}

/// What binding a configured root came to, carrying the opened base and
/// candidate identifier when it bound or adopted a marker.
enum BindResult {
    Bound(BoundRoot),
    Unused,
    Missing,
    Refused,
}

/// What opening the configured root and its reserved private base found.
enum RelativeBase {
    Present(PrivateBase),
    Unused,
    Missing,
}

/// What the portable marker at the reserved place holds.
enum PrivateMarker {
    Absent,
    Valid {
        installation: PrivateInstallationId,
        binding: PrivateBindingId,
    },
    Invalid,
}

/// How often a directory that could not be used is tried again, at most.
pub const RETRY: Duration = Duration::from_secs(10);

/// How often `storage-unavailable` is said, at most, while it lasts.
pub const SAY_AGAIN: Duration = Duration::from_secs(60);

/// How many times a put walks to its key when a delete removed a folder of
/// it meanwhile.
pub const PUT_TRIES: usize = 4;

/// The most bytes of a marker read.
const MARKER_BYTES: u64 = 4096;

/// The mode of a file a put writes, and of a folder it makes
/// ([`disk::STORAGE_FILE`], [`disk::STORAGE_FOLDER`]). The types of a mode
/// and of a filesystem's number (`st_dev`) are the system's (`RawMode`,
/// `Dev`): 32 and 64 bits on Linux, 16 and 32 on macOS, where the tool's
/// local run uses this code.
const FILE_MODE: RawMode = disk::STORAGE_FILE;
const FOLDER_MODE: RawMode = disk::STORAGE_FOLDER;

/// The directory of a Resource, opened.
#[derive(Debug)]
pub struct Opened {
    fd: OwnedFd,
    dev: Dev,
    ino: u64,
}

impl Opened {
    fn of(fd: OwnedFd) -> Result<Self, Errno> {
        let stat = rustix::fs::fstat(&fd)?;
        Ok(Self {
            fd,
            dev: stat.st_dev,
            ino: stat.st_ino,
        })
    }
}

words! {
    /// Why a Resource's directory cannot be used: the `problem` of
    /// `storage-unavailable`.
    #[derive(thiserror::Error)]
    #[error("{}", self.word())]
    Problem {
        OutsideStorageRoot => "outside-storage-root",
        Link => "link",
        Missing => "missing",
        NotADirectory => "not-a-directory",
        NotMarked => "not-marked",
        MarkedForAnother => "marked-for-another",
        NoAnswer => "no-answer",
    }
}

/// How long the program waits at start, in all, for the directories of
/// the Storage Resources to be opened (they are opened together).
pub const START_WAIT: Duration = Duration::from_secs(3);

enum State {
    /// Held open; `checked` is when its path was last seen to name it.
    Open {
        opened: Arc<Opened>,
        checked: Instant,
    },
    /// Not usable: `tried` is when it was last opened, `said` when
    /// `storage-unavailable` was last written (`None`: not yet).
    Closed {
        problem: Problem,
        tried: Instant,
        said: Option<Instant>,
    },
}

struct Inner {
    /// The Resource's name, which its marker must hold.
    name: ResourceName,
    /// The directory, as registered. Never printed. Used for nothing but
    /// opening it and looking whether it still names the one held.
    path: PathBuf,
    /// The storage root the program was started with: every opening walks
    /// from it.
    root: Option<Arc<Root>>,
    /// Locked only for a look or a change, never during file work or
    /// across an await.
    state: Mutex<State>,
    /// An opening is under way: never more than one at once.
    opening: AtomicBool,
    /// Woken, for every one waiting, when an opening has ended: whoever
    /// waits for another's opening looks again then.
    settled: Notify,
}

/// A Storage Resource on a directory.
pub struct Directory {
    inner: Arc<Inner>,
    files: Arc<Files>,
}

impl Clone for Directory {
    /// A handle on the same directory: a change of location gives new
    /// operations a new handle, and one already under way keeps this one,
    /// finishing there.
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            files: Arc::clone(&self.files),
        }
    }
}

impl std::fmt::Debug for Directory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Directory")
            .field("resource", &self.inner.name.as_str())
            .finish_non_exhaustive()
    }
}

/// The one opening of a Resource's directory under way: the flag is let go
/// when this is dropped (the job ran, or it was dropped without running).
struct Opening(Arc<Inner>);

impl Opening {
    fn take(inner: &Arc<Inner>) -> Option<Self> {
        inner
            .opening
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(Arc::clone(inner)))
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.0.opening.store(false, Ordering::Release);
        self.0.settled.notify_waiters();
    }
}

impl Directory {
    /// The Resource `name` on `path`, not opened yet: unavailable until
    /// [`Directory::opening`] has opened it. At start, and for a Resource
    /// read from the platform database.
    pub fn new(
        name: &ResourceName,
        path: &Path,
        root: Option<Arc<Root>>,
        files: &Arc<Files>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                name: name.clone(),
                path: path.to_owned(),
                root,
                state: Mutex::new(State::Closed {
                    problem: Problem::NoAnswer,
                    // A newly loaded Resource's first use looks at it (the
                    // start opens them together, but a Resource read back
                    // after a change is opened by its first operation).
                    tried: Instant::now()
                        .checked_sub(RETRY)
                        .unwrap_or_else(Instant::now),
                    said: None,
                }),
                opening: AtomicBool::new(false),
                settled: Notify::new(),
            }),
            files: Arc::clone(files),
        }
    }

    /// Opens the directory on a file thread, its staging emptied of what a
    /// crash left, and waits for it until `deadline`. The job sets the
    /// state itself, so an answer that comes later is in use as soon as it
    /// comes; one that has not come by `deadline` is `no-answer`. Owns
    /// nothing borrowed, so the openings at start run together.
    pub fn opening(
        &self,
        deadline: tokio::time::Instant,
    ) -> impl Future<Output = ()> + Send + 'static {
        let inner = Arc::clone(&self.inner);
        let files = Arc::clone(&self.files);
        async move {
            let Some(opening) = Opening::take(&inner) else {
                return;
            };
            let placed = tokio::time::timeout_at(
                deadline,
                files.run(
                    move || {
                        let Opening(inner) = &opening;
                        let opened = open(inner.root.as_deref(), &inner.path, &inner.name);
                        inner.settle(opened);
                        drop(opening);
                    },
                    None,
                ),
            )
            .await;
            let answered = match placed {
                Ok(Some(answer)) => {
                    matches!(tokio::time::timeout_at(deadline, answer).await, Ok(Ok(())))
                }
                Ok(None) | Err(_) => false,
            };
            if !answered {
                inner.no_answer();
            }
        }
    }

    /// The Resource `name`, just registered on `path`, which registration
    /// opened and marked.
    fn registered(
        name: &ResourceName,
        path: &Path,
        opened: Arc<Opened>,
        root: Option<Arc<Root>>,
        files: &Arc<Files>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                name: name.clone(),
                path: path.to_owned(),
                root,
                state: Mutex::new(State::Open {
                    opened,
                    // The first use looks whether the path still names it:
                    // a directory removed since the registration is found
                    // out then, not ten seconds later.
                    checked: Instant::now()
                        .checked_sub(RETRY)
                        .unwrap_or_else(Instant::now),
                }),
                opening: AtomicBool::new(false),
                settled: Notify::new(),
            }),
            files: Arc::clone(files),
        }
    }

    /// The directory as registered, for the check that a new one is not
    /// inside it or holding it. Never printed.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Opens the directory if it is not open, within the deadline, and
    /// answers what is held now.
    async fn ensure_open(&self, deadline: tokio::time::Instant) -> Option<Arc<Opened>> {
        if let Some(opened) = self.identity() {
            return Some(opened);
        }
        self.opening(deadline).await;
        loop {
            // Made before the looks below, so that an opening that ends
            // between them and the wait is not missed.
            let ended = self.inner.settled.notified();
            if let Some(opened) = self.identity() {
                return Some(opened);
            }
            // An opening that has ended and left the directory closed has
            // failed: there is nothing to wait for.
            if !self.inner.opening.load(Ordering::Acquire) {
                return None;
            }
            // Another opening is under way: it settles the state itself,
            // and says so when it ends.
            if tokio::time::timeout_at(deadline, ended).await.is_err() {
                // The same answer the polling loop gave at the deadline: it
                // looked at `identity()` first on every pass, the last one
                // after the deadline included, and only then at the
                // deadline, so a state set by then was answered and none
                // was `None`.
                return self.identity();
            }
        }
    }

    /// Removes the marker and an empty `.vibe-staging/` from this
    /// directory, never a file of the Resource, within `within` in all;
    /// `true` when `.vibe-resource` is gone. A `.vibe-staging/` that holds
    /// something is left and does not make it false. A directory that is
    /// not open is opened first, within the same time.
    /// The file worker keeps the hold even if the caller stops waiting.
    pub(crate) async fn clean(&self, hold: HeldPath, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        let Some(opened) = self.ensure_open(deadline).await else {
            return false;
        };
        let placed = self.files.run(
            move || {
                let _hold = hold;
                remove_made(&opened, Made::Both)
            },
            None,
        );
        let Ok(Some(answer)) = tokio::time::timeout_at(deadline, placed).await else {
            return false;
        };
        tokio::time::timeout_at(deadline, answer)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false)
    }

    /// Why the directory cannot be used as the program last found it;
    /// `None` when it was usable at the last look (one that has not been
    /// looked at yet is not usable until its opening).
    pub fn problem(&self) -> Option<Problem> {
        let state = self.inner.state.lock();
        match &*state {
            State::Open { .. } => None,
            State::Closed { problem, .. } => Some(*problem),
        }
    }

    /// The directory's identity while it is open.
    fn identity(&self) -> Option<Arc<Opened>> {
        match &*self.inner.state.lock() {
            State::Open { opened, .. } => Some(Arc::clone(opened)),
            State::Closed { .. } => None,
        }
    }

    pub(crate) fn backend(self) -> FileBackend {
        FileBackend {
            inner: Arc::new(Origin::Shared(self.inner)),
            files: self.files,
        }
    }
}

/// A single opaque segment. Application names cannot contain NUL; the
/// domain and separator distinguish both scopes and every pair of owners.
/// User ids (including slashes and long ids) are never path components.
pub(crate) struct Namespace(Arc<str>);

impl Namespace {
    pub(crate) fn new(
        application: &ApplicationName,
        owner: Option<i64>,
        user: Option<&crate::user::UserId>,
    ) -> Self {
        let identity = match (owner, user) {
            (Some(number), None) => format!("application-v2\0{number}"),
            (Some(number), Some(id)) => format!("user-v2\0{number}\0{}", id.as_str()),
            (None, None) => format!("application\0{}", application.as_str()),
            (None, Some(id)) => format!("user\0{}\0{}", application.as_str(), id.as_str()),
        };
        Self(crate::hex::sha256(identity.as_bytes()).into())
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}

/// One operation, never a process-wide table of Users. A private put pins
/// the exact directory it opened for staging through the final rename.
pub(crate) struct FileBackend {
    inner: Arc<Origin>,
    files: Arc<Files>,
}

enum Origin {
    Shared(Arc<Inner>),
    Private {
        base: Arc<PrivateBase>,
        namespace: Namespace,
        opened: OnceLock<Result<Arc<Opened>, Failure>>,
    },
}

impl Origin {
    fn opened(&self) -> Result<Arc<Opened>, Failure> {
        match self {
            Self::Shared(inner) => inner.opened(),
            Self::Private {
                base,
                namespace,
                opened,
            } => match opened.get_or_init(|| base.namespace(namespace)) {
                Ok(directory) => Ok(Arc::clone(directory)),
                Err(failure) => Err(*failure),
            },
        }
    }

    fn staging(&self) -> Result<OwnedFd, Failure> {
        match self {
            Self::Shared(inner) => {
                let opened = inner.opened()?;
                staging(&opened)
            }
            Self::Private { base, .. } => base.staging(),
        }
    }
}

impl FileBackend {
    pub(crate) fn private(
        storage: &super::Storage,
        base: &Arc<PrivateBase>,
        namespace: &Namespace,
    ) -> Self {
        Self {
            inner: Arc::new(Origin::Private {
                base: Arc::clone(base),
                namespace: Namespace(Arc::clone(&namespace.0)),
                opened: OnceLock::new(),
            }),
            files: Arc::clone(&storage.files),
        }
    }

    /// Runs `job` on a file thread with the directory opened, within
    /// `until`, as `application`'s work.
    async fn on_files<'a, T: Send + 'static>(
        &'a self,
        until: Until,
        application: &'a ApplicationName,
        job: impl FnOnce(&Opened) -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let inner = Arc::clone(&self.inner);
        let job_until = until.clone();
        let answer = self
            .files
            .run(
                move || {
                    if job_until.over() {
                        return Err(Failure::Time);
                    }
                    let opened = inner.opened()?;
                    job(&opened)
                },
                Some(application),
            )
            .await
            .ok_or(Failure::Unavailable)?;
        let deadline = tokio::time::Instant::from_std(until.deadline());
        match tokio::time::timeout_at(deadline, answer).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(Failure::Unavailable),
            Err(_) => Err(Failure::Time),
        }
    }
}

fn say_unavailable(name: &ResourceName, problem: Problem) {
    log::report(&StorageUnavailable {
        resource: name.as_str(),
        problem: problem.word(),
    });
}

/// What [`Inner::opened`] does once it has looked at the state.
enum Next {
    Use(Arc<Opened>),
    /// Look whether the path still names the directory held.
    Check(Arc<Opened>),
    Unavailable,
    Reopen,
}

impl Inner {
    /// The directory, opened: held since it was loaded, or opened again
    /// now when it could not be used and [`RETRY`] has passed. At most
    /// every [`RETRY`] it looks (one `stat`, following no link) whether the
    /// path still names the directory held; when it does not, the one held
    /// is let go and the path opened again. On a file thread.
    fn opened(self: &Arc<Self>) -> Result<Arc<Opened>, Failure> {
        let next = {
            let mut state = self.state.lock();
            match &mut *state {
                State::Open { opened, checked } if checked.elapsed() < RETRY => {
                    Next::Use(Arc::clone(opened))
                }
                // Taken by this thread: the others use the one held
                // meanwhile.
                State::Open { opened, checked } => {
                    *checked = Instant::now();
                    Next::Check(Arc::clone(opened))
                }
                State::Closed { tried, .. } if tried.elapsed() < RETRY => Next::Unavailable,
                State::Closed { .. } => Next::Reopen,
            }
        };
        match next {
            Next::Use(opened) => Ok(opened),
            Next::Check(opened) if self.still_named(&opened) => Ok(opened),
            Next::Unavailable => Err(Failure::Unavailable),
            Next::Check(_) | Next::Reopen => {
                let Some(opening) = Opening::take(self) else {
                    return Err(Failure::Unavailable);
                };
                let opened = open(self.root.as_deref(), &self.path, &self.name);
                let settled = self.settle(opened);
                drop(opening);
                settled.ok_or(Failure::Unavailable)
            }
        }
    }

    /// Whether the path still names the directory `opened`: one `stat`,
    /// not following a link in its last component.
    fn still_named(&self, opened: &Opened) -> bool {
        rustix::fs::statat(CWD, &self.path, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|stat| (stat.st_dev, stat.st_ino) == (opened.dev, opened.ino))
    }

    /// Holds what an opening found, and says it: `storage-available` when
    /// it can be used again after `storage-unavailable` was said;
    /// `storage-unavailable` at once when it could be used before or the
    /// problem is another, else at most every [`SAY_AGAIN`].
    fn settle(&self, opened: Result<Opened, Problem>) -> Option<Arc<Opened>> {
        let mut state = self.state.lock();
        let now = Instant::now();
        match opened {
            Ok(opened) => {
                let opened = Arc::new(opened);
                if let State::Closed { said: Some(_), .. } = &*state {
                    log::report(&StorageAvailable {
                        resource: self.name.as_str(),
                    });
                }
                *state = State::Open {
                    opened: Arc::clone(&opened),
                    checked: now,
                };
                Some(opened)
            }
            Err(found) => {
                let said = match &*state {
                    State::Closed {
                        problem,
                        said: Some(said),
                        ..
                    } if *problem == found && said.elapsed() < SAY_AGAIN => *said,
                    _ => {
                        say_unavailable(&self.name, found);
                        now
                    }
                };
                *state = State::Closed {
                    problem: found,
                    tried: now,
                    said: Some(said),
                };
                None
            }
        }
    }

    /// The opening at start was not answered in time: `no-answer`, said
    /// once, unless the opening has said something meanwhile.
    fn no_answer(&self) {
        let mut state = self.state.lock();
        if let State::Closed {
            problem,
            said: said @ None,
            ..
        } = &mut *state
        {
            *problem = Problem::NoAnswer;
            *said = Some(Instant::now());
            say_unavailable(&self.name, Problem::NoAnswer);
        }
    }
}

/// Opens the directory of the Resource `name` at `path`, reached from the
/// storage root `root` one component at a time following no link, as a
/// registration reaches it; checks its marker and empties its staging of
/// what a crash left (making it if it is not there).
fn open(root: Option<&Root>, path: &Path, name: &ResourceName) -> Result<Opened, Problem> {
    let root = root.ok_or(Problem::OutsideStorageRoot)?;
    let segments = path
        .to_str()
        .and_then(segments_of)
        .ok_or(Problem::OutsideStorageRoot)?;
    let beneath = root.beneath(&segments).ok_or(Problem::OutsideStorageRoot)?;
    let walked = root.walk(beneath).map_err(|e| match e {
        Walk::Reserved => Problem::OutsideStorageRoot,
        Walk::Link => Problem::Link,
        Walk::NotADirectory => Problem::NotADirectory,
        Walk::Missing => Problem::Missing,
    })?;
    let opened = walked.opened;
    match read_marker(opened.fd.as_fd()) {
        Marker::None => return Err(Problem::NotMarked),
        Marker::Names(marked) if marked != name.as_str() => return Err(Problem::MarkedForAnother),
        Marker::Names(_) => {}
    }
    empty_staging(&opened);
    Ok(opened)
}

/// What a directory's `.vibe-resource` says.
enum Marker {
    /// Not there, or not one the program wrote.
    None,
    Names(String),
}

fn read_marker(dir: BorrowedFd<'_>) -> Marker {
    let Ok(fd) = rustix::fs::openat(
        dir,
        MARKER,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    ) else {
        return Marker::None;
    };
    match rustix::fs::fstat(&fd) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => {}
        _ => return Marker::None,
    }
    let mut text = String::new();
    if std::fs::File::from(fd)
        .take(MARKER_BYTES)
        .read_to_string(&mut text)
        .is_err()
    {
        return Marker::None;
    }
    match crate::open::read_str::<MarkerFile>(&text) {
        Ok(file) => Marker::Names(file.resource),
        Err(_) => Marker::None,
    }
}

/// The marker file's shape: the Resource it names, and a note for a person.
/// Read leniently (other members are ignored), written with both.
#[derive(serde::Serialize, serde::Deserialize)]
struct MarkerFile {
    resource: String,
    #[serde(default = "marker_note", skip_deserializing)]
    written_by: &'static str,
}

/// The fixed note written into every marker.
fn marker_note() -> &'static str {
    "vibe: the platform's own file, do not edit"
}

/// The marker's contents for the Resource `name`.
fn marker_of(name: &ResourceName) -> Result<String, Refused> {
    let file = MarkerFile {
        resource: name.as_str().to_owned(),
        written_by: marker_note(),
    };
    // Text only, so not expected to fail; if it does, nothing is written.
    serde_json::to_string(&file)
        .map(|text| format!("{text}\n"))
        .map_err(|_| Refused::NotWritable)
}

/// The beginning of the name of every staging file this run of the
/// program writes: `put-<a mark made once, at the first>-`. What an
/// earlier run left has another.
///
/// `None` when the operating system gave no randomness for it: no put is
/// staged then, and nothing of an earlier run is removed. A failed draw is
/// not kept: the next call draws again, and only a mark that was made is made
/// once for the life of the program.
fn this_run() -> Option<&'static str> {
    static RUN: OnceLock<String> = OnceLock::new();
    if let Some(mark) = RUN.get() {
        return Some(mark.as_str());
    }
    let mark = format!("put-{}-", random::hex::<16>().ok()?);
    // Two calls that draw at once keep the first mark set.
    Some(RUN.get_or_init(|| mark).as_str())
}

/// Removes what is in `.vibe-staging/` that an earlier run left (a crash),
/// making it when it is not there. Done each time the directory is opened;
/// the staging files of this run's puts, which may be under way, are
/// spared (their names begin with [`this_run`]).
fn empty_staging(opened: &Opened) {
    let Some(mark) = this_run() else {
        return;
    };
    let Ok(staging) = staging(opened) else {
        return;
    };
    let Ok(dir) = Dir::read_from(&staging) else {
        return;
    };
    for entry in dir.flatten() {
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        if name.starts_with(mark.as_bytes()) {
            continue;
        }
        if entry.file_type() != FileType::Directory {
            rustix::fs::unlinkat(&staging, entry.file_name(), AtFlags::empty()).ok();
        }
    }
    rustix::fs::fsync(&staging).ok();
}

/// `.vibe-staging/`, opened (made when it is not there).
fn staging(opened: &Opened) -> Result<OwnedFd, Failure> {
    for _ in 0..2 {
        match open_folder(opened.fd.as_fd(), STAGING, opened.dev)? {
            Step::Folder(fd) => return Ok(fd),
            Step::Missing => {
                match rustix::fs::mkdirat(&opened.fd, STAGING, Mode::from_raw_mode(FOLDER_MODE)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(failure(e)),
                }
            }
            Step::File | Step::Other => return Err(Failure::Unavailable),
        }
    }
    Err(Failure::Unavailable)
}

/// What is at a folder's place on the way to a key.
enum Step {
    Folder(OwnedFd),
    Missing,
    /// A regular file.
    File,
    /// A FIFO, a socket or a device.
    Other,
}

/// `name` in `dir` opened as a folder on the file system `dev`, without
/// following a link. A link is `not-reachable` `link`, a folder on another
/// file system `other-filesystem`.
fn open_folder(dir: BorrowedFd<'_>, name: &str, dev: Dev) -> Result<Step, Failure> {
    match rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => {
            let stat = rustix::fs::fstat(&fd).map_err(failure)?;
            if stat.st_dev != dev {
                return Err(Failure::NotReachable(Unreachable::OtherFilesystem));
            }
            Ok(Step::Folder(fd))
        }
        Err(Errno::NOENT) => Ok(Step::Missing),
        Err(Errno::NOTDIR | Errno::LOOP) => {
            match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Symlink => Err(Failure::NotReachable(Unreachable::Link)),
                    FileType::RegularFile => Ok(Step::File),
                    // Swapped meanwhile: tried again by the caller's next
                    // operation.
                    FileType::Directory => Err(Failure::Unavailable),
                    _ => Ok(Step::Other),
                },
                Err(Errno::NOENT) => Ok(Step::Missing),
                Err(e) => Err(failure(e)),
            }
        }
        Err(e) => Err(failure(e)),
    }
}

/// A failure of the file system: `full` for a full disk or quota, else
/// `unavailable`.
fn failure(e: Errno) -> Failure {
    match e {
        Errno::NOSPC | Errno::DQUOT => Failure::Full,
        _ => Failure::Unavailable,
    }
}

fn is_regular(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
}

/// The folders of `key` opened from the directory, not made: `None` when
/// one is not there or is not a folder (then no file has the key). Its
/// last segment is the caller's.
fn folders_of<'k>(
    opened: &Opened,
    key: &'k Key,
) -> Result<Option<(Vec<OwnedFd>, &'k str)>, Failure> {
    let mut segments = key.segments();
    let Some(last) = segments.next_back() else {
        return Ok(None);
    };
    let mut chain: Vec<OwnedFd> = Vec::new();
    for segment in segments {
        let parent = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
        match open_folder(parent, segment, opened.dev)? {
            Step::Folder(fd) => chain.push(fd),
            Step::Missing | Step::File | Step::Other => return Ok(None),
        }
    }
    Ok(Some((chain, last)))
}

/// `name` in `dir`, when it is a regular file: opened for reading, and its
/// `fstat`. A link is `link`, anything else `not-a-file`; `None` when not
/// there. Nothing but a regular file is ever opened (so a FIFO is never
/// waited on).
fn open_file(
    dir: BorrowedFd<'_>,
    name: &str,
    dev: Dev,
) -> Result<Option<(OwnedFd, Stat)>, Failure> {
    match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => {}
            FileType::Symlink => return Err(Failure::NotReachable(Unreachable::Link)),
            _ => return Err(Failure::NotReachable(Unreachable::NotAFile)),
        },
        Err(Errno::NOENT) => return Ok(None),
        Err(e) => return Err(failure(e)),
    }
    let fd = match rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err(Failure::NotReachable(Unreachable::Link)),
        Err(e) => return Err(failure(e)),
    };
    let stat = rustix::fs::fstat(&fd).map_err(failure)?;
    if !is_regular(&stat) {
        return Err(Failure::NotReachable(Unreachable::NotAFile));
    }
    if stat.st_dev != dev {
        return Err(Failure::NotReachable(Unreachable::OtherFilesystem));
    }
    Ok(Some((fd, stat)))
}

/// The content type kept on the file `fd`, if it holds one the program
/// could have written; else the one its key's extension gives.
fn content_type(fd: BorrowedFd<'_>, key: &str) -> String {
    let mut buffer = [0_u8; CONTENT_TYPE_BYTES];
    if let Ok(n) = rustix::fs::fgetxattr(fd, CONTENT_TYPE_ATTRIBUTE, &mut buffer[..])
        && let Some(kept) = buffer.get(..n)
        && let Ok(kept) = std::str::from_utf8(kept)
        && is_content_type(kept)
    {
        return kept.to_owned();
    }
    content_type_of(key).to_owned()
}

/// The entity tag of the file `stat` describes: its inode, its modification
/// time and its size, from the `fstat` the operation already made.
fn etag(stat: &Stat) -> String {
    etag_of(
        stat.st_ino,
        stat.st_mtime,
        u32::try_from(stat.st_mtime_nsec).unwrap_or(0),
        u64::try_from(stat.st_size).unwrap_or(0),
    )
}

fn metadata(key: String, fd: BorrowedFd<'_>, stat: &Stat) -> Metadata {
    let content_type = content_type(fd, &key);
    Metadata {
        key,
        size: u64::try_from(stat.st_size).unwrap_or(0),
        content_type,
        modified: crate::calendar::Timestamp::from_unix_seconds(stat.st_mtime),
        etag: etag(stat),
    }
}

/// What a get found in the directory, decided.
enum Found {
    /// To be read: the descriptor, the metadata, and what of it.
    Read {
        file: OwnedFd,
        metadata: Metadata,
        taking: Taking,
        span: Span,
    },
    NotServed(Metadata, NotServed),
    NotSatisfiable(Metadata),
}

impl Backend for FileBackend {
    fn head<'a>(
        &'a self,
        key: Key,
        until: Until,
        application: &'a ApplicationName,
    ) -> Op<'a, Option<Metadata>> {
        Box::pin(self.on_files(until, application, move |opened| {
            let Some((chain, last)) = folders_of(opened, &key)? else {
                return Ok(None);
            };
            let parent = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
            let Some((fd, stat)) = open_file(parent, last, opened.dev)? else {
                return Ok(None);
            };
            Ok(Some(metadata(key.into_string(), fd.as_fd(), &stat)))
        }))
    }

    fn get<'a>(
        &'a self,
        key: Key,
        reading: Reading,
        until: Until,
        application: &'a ApplicationName,
    ) -> Op<'a, Option<Got>> {
        let files = Arc::clone(&self.files);
        let range_from = reading.range_from();
        Box::pin(async move {
            let found = self
                .on_files(until, application, move |opened| {
                    let Some((chain, last)) = folders_of(opened, &key)? else {
                        return Ok(None);
                    };
                    let parent = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
                    let Some((fd, stat)) = open_file(parent, last, opened.dev)? else {
                        return Ok(None);
                    };
                    let metadata = metadata(key.into_string(), fd.as_fd(), &stat);
                    if metadata.size > FILE_BYTES {
                        return Err(Failure::Bytes);
                    }
                    // Decided against the file as it is now: a read that is
                    // not to be served is answered here, and the descriptor
                    // closed with this job, never handed to a reader.
                    Ok(Some(match reading.decide(&metadata) {
                        Verdict::Read(taking) => {
                            let span = match taking {
                                Taking::Whole => Span {
                                    offset: 0,
                                    length: metadata.size,
                                },
                                Taking::Part(span) => span,
                            };
                            Found::Read {
                                file: fd,
                                metadata,
                                taking,
                                span,
                            }
                        }
                        Verdict::NotModified => Found::NotServed(metadata, NotServed::NotModified),
                        Verdict::PreconditionFailed => {
                            Found::NotServed(metadata, NotServed::PreconditionFailed)
                        }
                        Verdict::NotSatisfiable => Found::NotSatisfiable(metadata),
                    }))
                })
                .await?;
            Ok(match found {
                None => None,
                Some(Found::NotServed(metadata, why)) => Some(Got::NotServed(metadata, why)),
                Some(Found::NotSatisfiable(metadata)) => Some(Got::NotSatisfiable(metadata)),
                // The file is opened; the get has ended. The reader gives
                // the bytes asked for of the file as it was when it was
                // opened — a rename never changes what an open descriptor
                // reads — a chunk at a time.
                Some(Found::Read {
                    file: fd,
                    metadata,
                    taking,
                    span,
                }) => Some(Got::Opened(super::Opened {
                    metadata,
                    reader: Arc::new(FileReader {
                        file: Arc::new(fd),
                        start: span.offset,
                        length: span.length,
                        at: Mutex::new(0),
                        files,
                        application: application.clone(),
                    }),
                    taking,
                    span,
                    range_from,
                })),
            })
        })
    }

    fn put<'a>(
        &'a self,
        key: Key,
        body: Source,
        content_type: Option<String>,
        mut given_up: GivenUp,
        application: &'a ApplicationName,
    ) -> Op<'a, Metadata> {
        Box::pin(async move {
            // The staging file, made on a file thread.
            let staged = self.open_staging(application).await?;
            let answer = async {
                let mut written = 0_u64;
                match body {
                    Source::Whole(bytes) => {
                        // A whole body's length is known before it is read.
                        let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                        if length > FILE_BYTES {
                            return Err(Failure::Bytes);
                        }
                        if *given_up.borrow_and_update() {
                            return Err(Failure::Stopped);
                        }
                        write(&staged.file, bytes, 0, &self.files, application).await?;
                    }
                    Source::Stream { chunks, length } => {
                        // A known length is checked before a byte is read;
                        // an unknown one as the body is written.
                        if length.is_some_and(|length| length > FILE_BYTES) {
                            return Err(Failure::Bytes);
                        }
                        let mut chunks = chunks;
                        loop {
                            // No time of its own: a source that stalls is
                            // bounded by the request's end (`given_up`), and
                            // by the request body's own rules when it is the
                            // request's.
                            let chunk = tokio::select! {
                                biased;
                                _ = given_up.wait_for(|over| *over) => {
                                    // The put is given up: nothing lands,
                                    // and the staging file is removed by
                                    // this future's own end below.
                                    return Err(Failure::Stopped);
                                }
                                chunk = chunks.recv() => chunk,
                            };
                            match piece_of(chunk) {
                                Piece::Bytes(first) => {
                                    // What has already arrived is gathered,
                                    // up to one chunk's worth, before the
                                    // write: a body arriving in very small
                                    // pieces (a client's tiny frames, a
                                    // stream of a hundred bytes) costs one
                                    // write job a [`CHUNK`] rather than one
                                    // a piece. It never waits for a piece
                                    // that has not arrived: what is there
                                    // when the source has nothing ready is
                                    // written.
                                    let mut batch = first;
                                    let mut ended = false;
                                    while batch.len() < CHUNK {
                                        let next = match chunks.try_recv() {
                                            Ok(message) => Some(message),
                                            Err(TryRecvError::Disconnected) => None,
                                            Err(TryRecvError::Empty) => break,
                                        };
                                        match piece_of(next) {
                                            Piece::Bytes(more) => {
                                                // Copied into the batch for
                                                // the one write job — at most
                                                // [`CHUNK`] bytes, once, in
                                                // place of a job a piece on
                                                // the file threads (rule 2).
                                                let mut joined = BytesMut::with_capacity(
                                                    batch.len().saturating_add(more.len()),
                                                );
                                                joined.extend_from_slice(&batch);
                                                joined.extend_from_slice(&more);
                                                batch = joined.freeze();
                                            }
                                            Piece::End => {
                                                ended = true;
                                                break;
                                            }
                                            Piece::Over(failure) => return Err(failure),
                                        }
                                    }
                                    let length = u64::try_from(batch.len()).unwrap_or(u64::MAX);
                                    let at = written;
                                    written = written.checked_add(length).ok_or(Failure::Bytes)?;
                                    if written > FILE_BYTES {
                                        return Err(Failure::Bytes);
                                    }
                                    write(&staged.file, batch, at, &self.files, application)
                                        .await?;
                                    // The body ended cleanly: the landing,
                                    // its own [`OPERATION_TIME`].
                                    if ended {
                                        break;
                                    }
                                }
                                Piece::End => break,
                                // Nothing lands.
                                Piece::Over(failure) => return Err(failure),
                            }
                        }
                    }
                }
                // The landing is not taken once the put is given up; one
                // already on a file thread is told the same, and does not
                // rename (its own job removes its staging file).
                if *given_up.borrow_and_update() {
                    return Err(Failure::Stopped);
                }
                land(
                    &self.inner,
                    staged.clone(),
                    key,
                    content_type,
                    given_up.clone(),
                    &self.files,
                    application,
                )
                .await
            }
            .await;
            if answer.is_err() {
                // A put that fails lands nothing and leaves nothing in
                // staging (a write in flight on the file ends harmlessly
                // into the unlinked file). A removal that fails itself is
                // what the next load of the Resource clears
                // (blackbox/CONTRACT.md, "What is on the directory"); the
                // put's own failure is the answer either way.
                // Cleaning up the program's own staging file is platform
                // work: it takes only the program's place, never the
                // Application's share again.
                let _removed = remove(&staged, &self.files).await;
            }
            answer
        })
    }

    fn delete<'a>(
        &'a self,
        key: Key,
        until: Until,
        application: &'a ApplicationName,
    ) -> Op<'a, ()> {
        let job_until = until.clone();
        Box::pin(self.on_files(until, application, move |opened| {
            delete(opened, &key, &job_until)
        }))
    }

    fn list<'a>(
        &'a self,
        query: ListQuery,
        until: Until,
        application: &'a ApplicationName,
    ) -> Op<'a, Page> {
        let job_until = until.clone();
        Box::pin(self.on_files(until, application, move |opened| {
            list(opened, &query, &job_until)
        }))
    }
}

/// The given-up answer: `limit: time` when past the deadline, `Stopped`
/// when the host gave the operation up.
fn over(until: &Until) -> Failure {
    if std::time::Instant::now() >= until.deadline() {
        Failure::Time
    } else {
        Failure::Stopped
    }
}

/// A file in `.vibe-staging/` that a put writes into: the staging folder
/// and the file's name there (removed when the put fails), and the file
/// itself, written one `pwrite` job a chunk. Cloned cheaply for the jobs
/// that touch it.
#[derive(Clone)]
struct Staged {
    staging: Arc<OwnedFd>,
    name: String,
    file: Arc<OwnedFd>,
}

impl FileBackend {
    /// The staging file, opened on a file thread: `.vibe-staging/` (made
    /// when it is not there), a fresh name, `O_CREAT | O_EXCL`, mode
    /// `0640` whatever the program's umask.
    async fn open_staging(&self, application: &ApplicationName) -> Result<Staged, Failure> {
        let inner = Arc::clone(&self.inner);
        in_time(
            &self.files,
            move || {
                let staging = inner.staging()?;
                let (Some(mark), Ok(unique)) = (this_run(), random::hex::<16>()) else {
                    return Err(Failure::Unavailable);
                };
                let name = format!("{mark}{unique}");
                let fd = rustix::fs::openat(
                    &staging,
                    name.as_str(),
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::from_raw_mode(FILE_MODE),
                )
                .map_err(failure)?;
                // The mode whatever the program's umask.
                rustix::fs::fchmod(&fd, Mode::from_raw_mode(FILE_MODE)).map_err(failure)?;
                Ok(Staged {
                    staging: Arc::new(staging),
                    name,
                    file: Arc::new(fd),
                })
            },
            Some(application),
        )
        .await
    }
}

/// Runs `job` on a file thread as `application`'s work, its answer waited
/// for within [`OPERATION_TIME`] in all — the place among the waiting jobs
/// included (the pool's own wait is under it).
async fn in_time<T: Send + 'static>(
    files: &Files,
    job: impl FnOnce() -> Result<T, Failure> + Send + 'static,
    application: Option<&ApplicationName>,
) -> Result<T, Failure> {
    in_time_setting(files, job, application, None).await
}

/// [`in_time`] for a job that must know when it is answered `limit`
/// `time`: `timed_out` is set as the answer is `Time`, so that a job still
/// running (a landing) does not do what that answer says did not happen.
async fn in_time_until<T: Send + 'static>(
    files: &Files,
    timed_out: &Arc<AtomicBool>,
    job: impl FnOnce() -> Result<T, Failure> + Send + 'static,
    application: &ApplicationName,
) -> Result<T, Failure> {
    in_time_setting(files, job, Some(application), Some(timed_out)).await
}

/// The body of [`in_time`] and [`in_time_until`]: `timed_out`, when given,
/// is set when the job's answer did not come within its time (not when the
/// job was not placed within it: it has not started then).
async fn in_time_setting<T: Send + 'static>(
    files: &Files,
    job: impl FnOnce() -> Result<T, Failure> + Send + 'static,
    application: Option<&ApplicationName>,
    timed_out: Option<&AtomicBool>,
) -> Result<T, Failure> {
    let placed = tokio::time::timeout(OPERATION_TIME, files.run(job, application)).await;
    let answer = match placed {
        Err(_) => return Err(Failure::Time),
        Ok(None) => return Err(Failure::Unavailable),
        Ok(Some(answer)) => answer,
    };
    match tokio::time::timeout(OPERATION_TIME, answer).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(_)) => Err(Failure::Unavailable),
        Err(_) => {
            if let Some(timed_out) = timed_out {
                timed_out.store(true, Ordering::SeqCst);
            }
            Err(Failure::Time)
        }
    }
}

/// Writes `bytes` at `offset` in the staging `file`: one `pwrite` job, its
/// own [`OPERATION_TIME`]. A disk that is full fails `full`.
async fn write(
    file: &Arc<OwnedFd>,
    bytes: Bytes,
    offset: u64,
    files: &Files,
    application: &ApplicationName,
) -> Result<(), Failure> {
    let file = Arc::clone(file);
    in_time(
        files,
        move || {
            let mut written = 0_usize;
            while let Some(rest) = bytes.get(written..)
                && !rest.is_empty()
            {
                let place = offset + u64::try_from(written).unwrap_or(u64::MAX);
                match pwrite(&file, rest, place) {
                    // A write of nothing on a regular file is not a write.
                    Ok(0) => return Err(Failure::Full),
                    Ok(n) => written += n,
                    Err(Errno::INTR) => {}
                    Err(e) => return Err(failure(e)),
                }
            }
            Ok(())
        },
        Some(application),
    )
    .await
}

/// Removes the staging file `staged` names: a put that fails lands
/// nothing and leaves nothing in staging. A write still in flight on the
/// file ends harmlessly into the unlinked file.
async fn remove(staged: &Staged, files: &Files) -> Result<(), Failure> {
    let staged = staged.clone();
    in_time(
        files,
        move || {
            rustix::fs::unlinkat(&staged.staging, staged.name.as_str(), AtFlags::empty())
                .map_err(failure)
        },
        None,
    )
    .await
}

/// Lands the staged file, one job on a file thread, its own
/// [`OPERATION_TIME`]: the content type on it, `fsync`, the folders of
/// the key that are missing made, the rename onto the key, the folders
/// `fsync`ed. Answers the metadata of the file as written.
///
/// The job is told when the put is given up (`given_up`) and when the
/// landing has passed its own time (`timed_out` is set by
/// [`in_time_until`] as it answers `limit` `time`), and looks at both
/// immediately before the rename: a landing whose answer was already
/// written `failed` does not land, and removes its staging file itself —
/// the window left is the rename system call itself.
async fn land(
    inner: &Arc<Origin>,
    staged: Staged,
    key: Key,
    content_type: Option<String>,
    given_up: GivenUp,
    files: &Files,
    application: &ApplicationName,
) -> Result<Metadata, Failure> {
    let inner = Arc::clone(inner);
    let timed_out = Arc::new(AtomicBool::new(false));
    let job_timed_out = Arc::clone(&timed_out);
    in_time_until(
        files,
        &timed_out,
        move || land_now(&inner, staged, key, content_type, &given_up, &job_timed_out),
        application,
    )
    .await
}

fn land_now(
    inner: &Arc<Origin>,
    staged: Staged,
    key: Key,
    content_type: Option<String>,
    given_up: &GivenUp,
    timed_out: &AtomicBool,
) -> Result<Metadata, Failure> {
    let opened = inner.opened()?;
    let Staged {
        staging,
        name,
        file,
    } = staged;
    if let Some(content_type) = &content_type {
        rustix::fs::fsetxattr(
            &file,
            CONTENT_TYPE_ATTRIBUTE,
            content_type.as_bytes(),
            XattrFlags::empty(),
        )
        .map_err(failure)?;
    }
    rustix::fs::fsync(&file).map_err(failure)?;
    let mut segments: Vec<&str> = key.segments().collect();
    let last = segments.pop().ok_or(Failure::Unavailable)?;
    for _ in 0..PUT_TRIES {
        let (chain, made) = make_folders(&opened, &segments)?;
        let parent = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
        match rename_onto(&staging, &name, parent, last, given_up, timed_out) {
            Ok(true) => {}
            // A folder of it was removed meanwhile (a delete of its last
            // file): walked again.
            Ok(false) => {
                unmake(&opened, &chain, &segments, &made);
                continue;
            }
            Err(failed) => {
                unmake(&opened, &chain, &segments, &made);
                return Err(failed);
            }
        }
        rustix::fs::fsync(parent).map_err(failure)?;
        // Each folder made, in the folder that holds it.
        for index in made {
            if let Some(holder) = holder_of(&opened, &chain, index) {
                rustix::fs::fsync(holder).map_err(failure)?;
            }
        }
        let stat = rustix::fs::fstat(&file).map_err(failure)?;
        return Ok(Metadata {
            content_type: content_type.unwrap_or_else(|| content_type_of(key.as_str()).to_owned()),
            key: key.into_string(),
            size: u64::try_from(stat.st_size).unwrap_or(0),
            modified: crate::calendar::Timestamp::from_unix_seconds(stat.st_mtime),
            etag: etag(&stat),
        });
    }
    Err(Failure::Unavailable)
}

/// Renames the staged file onto `last` in `parent`: `true` once it
/// landed, `false` when a folder of its key was removed meanwhile.
///
/// A put given up, or a landing past its time, is looked at once more here,
/// immediately before the rename, and then the staging file is removed by
/// this same job: the only window left is the rename system call itself.
fn rename_onto(
    staging: &OwnedFd,
    name: &str,
    parent: BorrowedFd<'_>,
    last: &str,
    given_up: &GivenUp,
    timed_out: &AtomicBool,
) -> Result<bool, Failure> {
    match rustix::fs::statat(parent, last, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => {}
            FileType::Directory => return Err(Failure::KeyConflict),
            FileType::Symlink => return Err(Failure::NotReachable(Unreachable::Link)),
            _ => return Err(Failure::NotReachable(Unreachable::NotAFile)),
        },
        Err(Errno::NOENT) => {}
        Err(e) => return Err(failure(e)),
    }
    let timed_out = timed_out.load(Ordering::SeqCst);
    if timed_out || *given_up.borrow() {
        // The put does not land: nothing is left in staging, removed here,
        // in the landing's own job (the caller's answer — `failed`
        // `request-ended` or `limit` `time` — was already written).
        rustix::fs::unlinkat(staging, name, AtFlags::empty()).ok();
        return Err(if timed_out {
            Failure::Time
        } else {
            Failure::Stopped
        });
    }
    match rustix::fs::renameat(staging, name, parent, last) {
        Ok(()) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(Errno::ISDIR | Errno::NOTEMPTY | Errno::EXIST) => Err(Failure::KeyConflict),
        Err(e) => Err(failure(e)),
    }
}

/// A file opened by a get, as the host reads its body: each read one
/// `pread` job on the file threads, at the reader's own place (never the
/// descriptor's), a chunk of at most [`CHUNK`]. Reads `length` bytes from
/// `start` and no others, and ends after exactly that many; a file found
/// shorter while it is read fails, never ended as if whole.
struct FileReader {
    file: Arc<OwnedFd>,
    /// Where in the file the bytes asked for begin.
    start: u64,
    /// How many bytes were asked for.
    length: u64,
    /// How many of them were read.
    at: Mutex<u64>,
    files: Arc<Files>,
    /// Whose body this is: its reads count against its Application's
    /// share of the file jobs.
    application: ApplicationName,
}

impl super::Reader for FileReader {
    fn read(&self) -> Op<'_, super::Read> {
        let file = Arc::clone(&self.file);
        let files = Arc::clone(&self.files);
        // Taken under the lock and given back after the job answers: the
        // body's pump is the only reader, so the place is this reader's
        // alone.
        let at = *self.at.lock();
        let start = self.start;
        let length = self.length;
        Box::pin(async move {
            let room = length.saturating_sub(at);
            if room == 0 {
                // The whole file was read: its exact end.
                return Ok(super::Read::End);
            }
            let room = room.min(u64::try_from(CHUNK).unwrap_or(u64::MAX));
            let room = usize::try_from(room).unwrap_or(CHUNK);
            // One chunk, one job, its answer waited for within
            // [`OPERATION_TIME`].
            let read = in_time(
                &files,
                move || {
                    let mut buffer = vec![0_u8; room];
                    let mut filled = 0_usize;
                    while let Some(rest) = buffer.get_mut(filled..)
                        && !rest.is_empty()
                    {
                        let place = start
                            .saturating_add(at)
                            .saturating_add(u64::try_from(filled).unwrap_or(u64::MAX));
                        match pread(&file, rest, place) {
                            // The file was shortened while it was read: it
                            // fails, never ended as if whole.
                            Ok(0) => return Err(Failure::Unavailable),
                            Ok(n) => filled += n,
                            Err(Errno::INTR) => {}
                            Err(e) => return Err(failure(e)),
                        }
                    }
                    Ok(Bytes::from(buffer))
                },
                Some(&self.application),
            )
            .await;
            let step = match read {
                Ok(bytes) => {
                    // The place the next read starts from. The lock is
                    // taken again after the job, never held across the
                    // await.
                    *self.at.lock() = at + u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                    super::Read::Chunk(bytes)
                }
                // The file was found shorter while it was read, or the
                // read did not end within its time: the body fails.
                Err(_) => super::Read::Failed,
            };
            Ok(step)
        })
    }
}

/// The folder that holds the folder `index` of `chain`: the directory for
/// the first.
fn holder_of<'a>(opened: &'a Opened, chain: &'a [OwnedFd], index: usize) -> Option<BorrowedFd<'a>> {
    match index.checked_sub(1) {
        None => Some(opened.fd.as_fd()),
        Some(before) => chain.get(before).map(AsFd::as_fd),
    }
}

/// Removes the folders a put made (`made`, indexes of `segments` and of
/// `chain`) when the put failed: deepest first, each only when empty. One
/// already gone (`ENOENT`) is passed; it stops at the first that is there
/// and does not go.
fn unmake(opened: &Opened, chain: &[OwnedFd], segments: &[&str], made: &[usize]) {
    for &index in made.iter().rev() {
        let (Some(holder), Some(segment)) = (holder_of(opened, chain, index), segments.get(index))
        else {
            return;
        };
        match rustix::fs::unlinkat(holder, *segment, AtFlags::REMOVEDIR) {
            Ok(()) => {
                rustix::fs::fsync(holder).ok();
            }
            Err(Errno::NOENT) => {}
            Err(_) => return,
        }
    }
}

/// The folders `segments` opened from the directory, each one that is not
/// there made (mode `0750`); and the indexes of those made. A file in the
/// way is `key-conflict`. When it fails, the folders it made are removed.
fn make_folders(opened: &Opened, segments: &[&str]) -> Result<(Vec<OwnedFd>, Vec<usize>), Failure> {
    let mut chain: Vec<OwnedFd> = Vec::with_capacity(segments.len());
    let mut made = Vec::new();
    match make_folders_into(opened, segments, &mut chain, &mut made) {
        Ok(()) => Ok((chain, made)),
        Err(failure) => {
            unmake(opened, &chain, segments, &made);
            Err(failure)
        }
    }
}

fn make_folders_into(
    opened: &Opened,
    segments: &[&str],
    chain: &mut Vec<OwnedFd>,
    made: &mut Vec<usize>,
) -> Result<(), Failure> {
    for (index, segment) in segments.iter().enumerate() {
        let mut tries = 0;
        let fd = loop {
            let parent = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
            match open_folder(parent, segment, opened.dev)? {
                Step::Folder(fd) => break fd,
                Step::File => return Err(Failure::KeyConflict),
                Step::Other => return Err(Failure::NotReachable(Unreachable::NotAFile)),
                Step::Missing if tries < 2 => {
                    tries += 1;
                    match rustix::fs::mkdirat(parent, *segment, Mode::from_raw_mode(FOLDER_MODE)) {
                        Ok(()) => {
                            // Once: made again after a delete removed it
                            // meanwhile is the same folder of this put.
                            if made.last() != Some(&index) {
                                made.push(index);
                            }
                            // The mode whatever the program's umask, on
                            // the folder just made, reached without a link.
                            if let Step::Folder(fd) = open_folder(parent, segment, opened.dev)? {
                                rustix::fs::fchmod(&fd, Mode::from_raw_mode(FOLDER_MODE))
                                    .map_err(failure)?;
                                break fd;
                            }
                        }
                        Err(Errno::EXIST) => {}
                        Err(e) => return Err(failure(e)),
                    }
                }
                Step::Missing => return Err(Failure::Unavailable),
            }
        };
        chain.push(fd);
    }
    Ok(())
}

fn delete(opened: &Opened, key: &Key, until: &Until) -> Result<(), Failure> {
    let mut segments: Vec<&str> = key.segments().collect();
    let last = segments.pop().ok_or(Failure::Unavailable)?;
    let mut chain: Vec<OwnedFd> = Vec::with_capacity(segments.len());
    for segment in &segments {
        let parent = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
        match open_folder(parent, segment, opened.dev)? {
            Step::Folder(fd) => chain.push(fd),
            Step::Missing | Step::File | Step::Other => return Ok(()),
        }
    }
    let parent = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
    match rustix::fs::statat(parent, last, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => {}
            FileType::Symlink => return Err(Failure::NotReachable(Unreachable::Link)),
            _ => return Err(Failure::NotReachable(Unreachable::NotAFile)),
        },
        Err(Errno::NOENT) => return Ok(()),
        Err(e) => return Err(failure(e)),
    }
    if until.over() {
        return Err(over(until));
    }
    match rustix::fs::unlinkat(parent, last, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(e) => return Err(failure(e)),
    }
    rustix::fs::fsync(parent).map_err(failure)?;
    // Each folder left empty, deepest first; the first that is not empty
    // ends it. Only an empty folder is removed, and a link in its place is
    // not (`ENOTDIR`).
    for index in (0..segments.len()).rev() {
        let holder = match index.checked_sub(1) {
            None => opened.fd.as_fd(),
            Some(before) => match chain.get(before) {
                Some(fd) => fd.as_fd(),
                None => break,
            },
        };
        let Some(segment) = segments.get(index) else {
            break;
        };
        if rustix::fs::unlinkat(holder, *segment, AtFlags::REMOVEDIR).is_err() {
            break;
        }
        rustix::fs::fsync(holder).ok();
    }
    Ok(())
}

/// One name of a folder being listed: its name, and whether it is a
/// folder; ordered by its key in a list (a folder's name with `/`).
#[derive(PartialEq, Eq)]
struct Entry {
    name: String,
    kind: Kind,
}

/// The bytes a name is ordered by in a list: a folder's name with `/`.
fn order_of(name: &[u8], kind: Kind) -> impl Iterator<Item = &u8> {
    name.iter().chain((kind == Kind::Folder).then_some(&b'/'))
}

impl Entry {
    fn order(&self) -> impl Iterator<Item = &u8> {
        order_of(self.name.as_bytes(), self.kind)
    }
}

impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Entry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.order().cmp(other.order())
    }
}

/// Where a folder's listing starts: entries ordered after `order`, or at
/// it when `inclusive`.
struct From {
    order: Vec<u8>,
    inclusive: bool,
}

impl From {
    fn admits<'o>(&self, order: impl Iterator<Item = &'o u8>) -> bool {
        let at = order.copied().cmp(self.order.iter().copied());
        if self.inclusive {
            at.is_ge()
        } else {
            at.is_gt()
        }
    }
}

/// The page being made.
struct Lister<'q> {
    query: &'q ListQuery,
    until: &'q Until,
    dev: Dev,
    page: Page,
    /// The last name passed, answered or not (a folder passed whole is
    /// `kind` a folder): where the next page starts.
    passed: Option<Position>,
    /// When the list stops looking and answers what it has
    /// ([`super::LOOK_TIME`] from its start).
    looking: Instant,
    /// Something follows the page.
    more: bool,
}

/// The kind of a folder's entry: a regular file, a folder, or something
/// passed over (a link, a FIFO, a device).
fn kind_of(dir: BorrowedFd<'_>, name: &std::ffi::CStr, given: FileType) -> Option<Kind> {
    let kind = if given == FileType::Unknown {
        let stat = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        FileType::from_raw_mode(stat.st_mode)
    } else {
        given
    };
    match kind {
        FileType::RegularFile => Some(Kind::File),
        FileType::Directory => Some(Kind::Folder),
        _ => None,
    }
}

/// The `want` smallest entries of `dir` that can be a key's segment, begin
/// with `begins`, and come at or after `from`; and whether more were left.
/// Reads the folder whole once, keeping at most `want` names.
fn smallest(
    dir: BorrowedFd<'_>,
    begins: &str,
    from: Option<&From>,
    want: usize,
    until: &Until,
) -> Result<(Vec<Entry>, bool), Failure> {
    let reader = Dir::read_from(dir).map_err(failure)?;
    let mut kept: BinaryHeap<Entry> = BinaryHeap::with_capacity(want.saturating_add(1));
    let mut left = false;
    for (count, entry) in reader.enumerate() {
        if count % 1024 == 0 && until.over() {
            return Err(over(until));
        }
        let entry = entry.map_err(failure)?;
        let bytes = entry.file_name().to_bytes();
        if !bytes.starts_with(begins.as_bytes()) || !key::is_segment(bytes) {
            continue;
        }
        let Some(kind) = kind_of(dir, entry.file_name(), entry.file_type()) else {
            continue;
        };
        if from.is_some_and(|f| !f.admits(order_of(bytes, kind))) {
            continue;
        }
        if kept.len() >= want
            && kept
                .peek()
                .is_some_and(|top| order_of(bytes, kind).cmp(top.order()).is_ge())
        {
            left = true;
            continue;
        }
        let Ok(name) = String::from_utf8(bytes.to_vec()) else {
            continue;
        };
        kept.push(Entry { name, kind });
        if kept.len() > want {
            kept.pop();
            left = true;
        }
    }
    Ok((kept.into_sorted_vec(), left))
}

/// Whether every key that begins with `folder` is at or before `position`.
fn passed(position: &Position, folder: &str) -> bool {
    (position.kind == Kind::Folder && folder.starts_with(&position.last))
        || (position.last.as_bytes() > folder.as_bytes() && !position.last.starts_with(folder))
}

/// Where the listing of the folder whose keys begin with `base` starts,
/// from the position a page starts after.
fn from_of(position: Option<&Position>, base: &str) -> Option<From> {
    let rest = position?.last.strip_prefix(base)?;
    let folder = position.is_some_and(|p| p.kind == Kind::Folder);
    Some(match rest.split_once('/') {
        // The folder `seg/` answered whole.
        Some((segment, "")) if folder => From {
            order: [segment.as_bytes(), b"/"].concat(),
            inclusive: false,
        },
        // Inside the folder `seg/`: it is listed from within.
        Some((segment, _)) => From {
            order: [segment.as_bytes(), b"/"].concat(),
            inclusive: true,
        },
        // The file `seg` answered.
        None => From {
            order: rest.as_bytes().to_vec(),
            inclusive: false,
        },
    })
}

fn list(opened: &Opened, query: &ListQuery, until: &Until) -> Result<Page, Failure> {
    let mut lister = Lister {
        query,
        until,
        dev: opened.dev,
        page: Page::default(),
        passed: None,
        looking: Instant::now() + super::LOOK_TIME,
        more: false,
    };
    let (folders, begins) = query.prefix.rsplit_once('/').unwrap_or(("", &query.prefix));
    let mut chain: Vec<OwnedFd> = Vec::new();
    let mut base = String::new();
    if !folders.is_empty() {
        for segment in folders.split('/') {
            let parent = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
            match open_folder(parent, segment, opened.dev) {
                Ok(Step::Folder(fd)) => chain.push(fd),
                Ok(_) | Err(Failure::NotReachable(_)) => return Ok(Page::default()),
                Err(failure) => return Err(failure),
            }
        }
        base.push_str(folders);
        base.push('/');
    }
    let dir = chain.last().map_or(opened.fd.as_fd(), AsFd::as_fd);
    lister.visit(dir, &base, begins)?;
    let mut page = lister.page;
    page.next = if lister.more {
        lister.passed.or_else(|| query.after.clone())
    } else {
        None
    };
    Ok(page)
}

impl Lister<'_> {
    fn full(&self) -> bool {
        self.page.files.len() + self.page.folders.len() >= self.query.limit
    }

    /// `last` (a key, or a folder with `/` when `kind` is a folder) was passed.
    fn pass(&mut self, last: String, kind: Kind) {
        self.passed = Some(Position { last, kind });
    }

    /// Lists the folder `dir`, whose keys begin with `base`, its names
    /// beginning with `begins`. Answers whether the page is done. Each
    /// pass over the folder keeps the [`PAGE`]+1 smallest names left,
    /// whatever the page's `limit`, so names passed over cost no more
    /// than names answered.
    fn visit(&mut self, dir: BorrowedFd<'_>, base: &str, begins: &str) -> Result<bool, Failure> {
        let mut from = from_of(self.query.after.as_ref(), base);
        loop {
            let (entries, left) = smallest(dir, begins, from.as_ref(), PAGE + 1, self.until)?;
            for entry in &entries {
                if self.until.over() {
                    return Err(over(self.until));
                }
                // Looked long enough: what it has, with where it got to
                // (once it got somewhere).
                if self.passed.is_some() && Instant::now() >= self.looking {
                    self.more = true;
                    return Ok(true);
                }
                if self.item(dir, base, entry)? {
                    return Ok(true);
                }
            }
            match (left, entries.last()) {
                (true, Some(last)) => {
                    from = Some(From {
                        order: last.order().copied().collect(),
                        inclusive: false,
                    });
                }
                _ => return Ok(false),
            }
        }
    }

    /// One entry of a folder. Answers whether the page is done.
    fn item(&mut self, dir: BorrowedFd<'_>, base: &str, entry: &Entry) -> Result<bool, Failure> {
        if entry.kind == Kind::Folder {
            let folder = format!("{base}{}/", entry.name);
            if self
                .query
                .after
                .as_ref()
                .is_some_and(|p| passed(p, &folder))
            {
                return Ok(false);
            }
            // No key can be inside: past the bounds of a key.
            if folder.len() >= KEY_BYTES || folder.matches('/').count() >= SEGMENTS {
                self.pass(folder, Kind::Folder);
                return Ok(false);
            }
            let fd = match open_folder(dir, &entry.name, self.dev) {
                Ok(Step::Folder(fd)) => fd,
                Ok(_) | Err(Failure::NotReachable(_) | Failure::Unavailable) => {
                    self.pass(folder, Kind::Folder);
                    return Ok(false);
                }
                Err(failure) => return Err(failure),
            };
            if self.query.delimiter == Delimiter::Slash {
                if !holds_a_file(fd.as_fd(), &folder, self.dev, self.until, 0)? {
                    self.pass(folder, Kind::Folder);
                    return Ok(false);
                }
                if self.full() {
                    self.more = true;
                    return Ok(true);
                }
                self.page.folders.push(folder.clone());
                self.pass(folder, Kind::Folder);
                return Ok(false);
            }
            if self.visit(fd.as_fd(), &folder, "")? {
                return Ok(true);
            }
            self.pass(folder, Kind::Folder);
            return Ok(false);
        }
        let key = format!("{base}{}", entry.name);
        if self.query.after.as_ref().is_some_and(|p| !p.before(&key)) {
            return Ok(false);
        }
        if key::check(&key).is_err() {
            self.pass(key, Kind::File);
            return Ok(false);
        }
        if self.full() {
            self.more = true;
            return Ok(true);
        }
        match open_file(dir, &entry.name, self.dev) {
            Ok(Some((fd, stat))) => {
                self.page
                    .files
                    .push(metadata(key.clone(), fd.as_fd(), &stat));
            }
            // Gone, or no longer a file: passed over.
            Ok(None) | Err(Failure::NotReachable(_) | Failure::Unavailable) => {}
            Err(failure) => return Err(failure),
        }
        self.pass(key, Kind::File);
        Ok(false)
    }
}

/// Whether the folder `dir`, whose keys begin with `base`, holds a file
/// that can be reached and whose key is taken, at any depth.
fn holds_a_file(
    dir: BorrowedFd<'_>,
    base: &str,
    dev: Dev,
    until: &Until,
    depth: usize,
) -> Result<bool, Failure> {
    if depth >= SEGMENTS {
        return Ok(false);
    }
    let reader = Dir::read_from(dir).map_err(failure)?;
    for entry in reader {
        if until.over() {
            return Err(over(until));
        }
        let entry = entry.map_err(failure)?;
        let bytes = entry.file_name().to_bytes();
        if !key::is_segment(bytes) {
            continue;
        }
        let Ok(name) = std::str::from_utf8(bytes) else {
            continue;
        };
        match kind_of(dir, entry.file_name(), entry.file_type()) {
            Some(Kind::File) => {
                if key::check(&format!("{base}{name}")).is_ok()
                    && let Ok(Some(_)) = open_file(dir, name, dev)
                {
                    return Ok(true);
                }
            }
            Some(Kind::Folder) => {
                let inner = format!("{base}{name}/");
                if inner.len() >= KEY_BYTES {
                    continue;
                }
                if let Ok(Step::Folder(fd)) = open_folder(dir, name, dev)
                    && holds_a_file(fd.as_fd(), &inner, dev, until, depth + 1)?
                {
                    return Ok(true);
                }
            }
            None => {}
        }
    }
    Ok(false)
}

// ---------------------------------------------------------------- the root

/// Why a directory cannot be registered (blackbox/CONTRACT.md,
/// "Registering a Storage Resource"), in the table's order. No message
/// holds the directory's path. Its words are the API's refusal reasons
/// ([`Refused::reason`]), written once in `answer::RefusalReason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.message())]
pub enum Refused {
    NotConfigured,
    Outside,
    Link,
    Missing,
    NotADirectory,
    NotWritable,
    Unusable,
    InUse,
    /// The file threads had no room, or another registration held the
    /// check too long: try again.
    Busy,
}

impl Refused {
    /// The `reason` an answer gives for it.
    pub fn reason(self) -> RefusalReason {
        match self {
            Self::NotConfigured => RefusalReason::StorageNotConfigured,
            Self::Outside => RefusalReason::OutsideStorageRoot,
            Self::Link => RefusalReason::DirectoryLink,
            Self::Missing => RefusalReason::DirectoryMissing,
            Self::NotADirectory => RefusalReason::NotADirectory,
            Self::NotWritable => RefusalReason::DirectoryNotWritable,
            Self::Unusable => RefusalReason::DirectoryUnusable,
            Self::InUse => RefusalReason::DirectoryInUse,
            Self::Busy => RefusalReason::Unavailable,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::NotConfigured => {
                "this installation has no storage root: start vibe serve with --storage-root <directory> (in the Compose file, the mount of VIBE_STORAGE_DIR), then register the Resource on a directory beneath it"
            }
            Self::Outside => {
                "the directory must be an absolute path beneath the storage root (not the root itself), written without `.`, `..` or an empty segment: choose a directory of its own beneath the storage root"
            }
            Self::Link => {
                "the directory, or a folder on its way beneath the storage root, is a symbolic link: register the real directory, beneath the storage root, without a link on its way"
            }
            Self::Missing => {
                "the directory is not there: make it on the host, beneath the storage root, and give it to the program's user (mkdir, then chown 65532:65532 in the image)"
            }
            Self::NotADirectory => {
                "the path names something that is not a directory: make a directory of its own for the Resource beneath the storage root"
            }
            Self::NotWritable => {
                "the program cannot create a file in the directory: give it to the program's user on the host (chown 65532:65532 in the image) or let that user write in it"
            }
            Self::Unusable => {
                "the directory's file system does not keep extended attributes in the user. namespace, which hold each file's content type: put the directory on a file system that does (ext4, xfs, btrfs)"
            }
            Self::InUse => {
                "the directory is another Resource's, is inside one, or holds one: choose a directory of its own for this Resource"
            }
            Self::Busy => "the platform could not check the directory now: try again shortly",
        }
    }
}

/// A registration under way: its directory, until it is registered or
/// given up.
struct Claim {
    id: u64,
    segments: Vec<String>,
    opened: Option<Arc<Opened>>,
}

enum RootKind {
    Installed,
    Local,
}

/// The installation's configured storage root or the local project's root.
pub struct Root {
    kind: RootKind,
    swept: AtomicBool,
    path: PathBuf,
    segments: Vec<String>,
    /// A file worker checks and marks under this lock. Publishers add
    /// cleanup holds and release claims here. Never held across an await.
    claims: Mutex<Vec<Claim>>,
    next_claim: std::sync::atomic::AtomicU64,
}

/// How long a registration waits for the one before it to finish its
/// checks.
const CLAIM_WAIT: Duration = Duration::from_secs(5);

/// Shared by registrations, moves, their recoveries and old directories
/// awaiting cleanup. When full, a new preparation is refused `503`
/// `unavailable` ([`Refused::Busy`]), and nothing is made.
pub const CLAIMS: usize = 64;

/// The longest the checks of a registration may take.
const CHECK_TIME: Duration = Duration::from_secs(10);

/// What a check made in a directory: its marker, its staging folder, both,
/// or neither (each was there already).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Made {
    Neither,
    Marker,
    Staging,
    Both,
}

impl Made {
    /// Whether the marker was made.
    pub fn marker(self) -> bool {
        matches!(self, Self::Marker | Self::Both)
    }

    /// Whether the staging folder was made.
    pub fn staging(self) -> bool {
        matches!(self, Self::Staging | Self::Both)
    }
}

/// What a registration found and made, until it is registered or undone.
pub struct Prepared {
    /// The directory as it is kept (`<root>/<segments>`), never printed.
    directory: PathBuf,
    name: ResourceName,
    opened: Arc<Opened>,
    made: Made,
    hold: HeldPath,
}

impl Prepared {
    /// A definite refusal removes only the entries made for this change.
    /// Prefer an immediate handoff. When full, use the same bounded wait
    /// as any other file job. The single slot lets either path take the job.
    pub(crate) async fn undo(self, files: &Files) {
        let slot = Arc::new(Mutex::new(Some(self)));
        let job = |slot: Arc<Mutex<Option<Self>>>| {
            move || {
                let prepared = slot.lock().take();
                if let Some(prepared) = prepared {
                    prepared.undo_now();
                }
            }
        };
        let undone = match files.hand_off(job(Arc::clone(&slot))) {
            Some(answer) => Some(answer),
            None => files.run(job(slot), None).await,
        };
        if let Some(answer) = undone {
            tokio::time::timeout(CHECK_TIME, answer).await.ok();
        }
    }

    fn undo_now(self) {
        remove_made(&self.opened, self.made);
    }

    pub(crate) fn name(&self) -> &ResourceName {
        &self.name
    }

    pub(crate) fn path(&self) -> &Path {
        &self.directory
    }

    /// The installed backend and the original claim refer to the same
    /// opened directory, name and root.
    pub(crate) fn backend(&self, files: &Arc<Files>) -> Directory {
        Directory::registered(
            &self.name,
            &self.directory,
            Arc::clone(&self.opened),
            Some(Arc::clone(&self.hold.root)),
            files,
        )
    }

    pub(crate) fn matches(&self, directory: &Directory) -> bool {
        self.path() == directory.path()
            || directory
                .identity()
                .is_some_and(|other| (other.dev, other.ino) == (self.opened.dev, self.opened.ino))
    }
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Prepared(<hidden>)")
    }
}

/// Opens one folder beneath `parent`, without following a link and on
/// the same file system `dev`; `None` when it is simply not there.
fn open_subdir(
    parent: BorrowedFd<'_>,
    name: &str,
    dev: Dev,
) -> rustix::io::Result<Option<OwnedFd>> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match rustix::fs::openat(parent, name, flags, Mode::empty()) {
        Ok(fd) => {
            let stat = rustix::fs::fstat(&fd)?;
            if stat.st_dev != dev {
                return Err(Errno::XDEV);
            }
            Ok(Some(fd))
        }
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Opens `name` beneath `parent`, making that folder (and fsyncing its
/// parent) when it is not there. Never follows a link.
fn ensure_subdir(parent: BorrowedFd<'_>, dev: Dev, name: &str) -> rustix::io::Result<OwnedFd> {
    if let Some(fd) = open_subdir(parent, name, dev)? {
        return Ok(fd);
    }
    match rustix::fs::mkdirat(parent, name, Mode::from_raw_mode(FOLDER_MODE)) {
        Ok(()) => {
            rustix::fs::fsync(parent)?;
        }
        Err(Errno::EXIST) => {}
        Err(error) => return Err(error),
    }
    open_subdir(parent, name, dev)?.ok_or(Errno::NOENT)
}

/// What the portable marker in `base` holds: absent, a valid layout with
/// its installation identity and binding identifier, or anything else.
/// Opened without blocking first, so a FIFO or device at the marker's
/// name is refused without holding a file thread, and classified by
/// `fstat` before a byte is read.
fn read_private_marker(base: BorrowedFd<'_>) -> PrivateMarker {
    let fd = match rustix::fs::openat(
        base,
        PRIVATE_MARKER,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return PrivateMarker::Absent,
        Err(_) => return PrivateMarker::Invalid,
    };
    let Ok(stat) = rustix::fs::fstat(&fd) else {
        return PrivateMarker::Invalid;
    };
    let Ok(expected) = i64::try_from(PRIVATE_MARKER_BYTES) else {
        return PrivateMarker::Invalid;
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_size != expected {
        return PrivateMarker::Invalid;
    }
    let mut bytes = [0_u8; PRIVATE_MARKER_BYTES];
    let mut file = std::fs::File::from(fd);
    if file.read_exact(&mut bytes).is_err() {
        return PrivateMarker::Invalid;
    }
    let mut extra = [0_u8; 1];
    match file.read(&mut extra) {
        Ok(0) => {}
        _ => return PrivateMarker::Invalid,
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return PrivateMarker::Invalid;
    };
    parse_private_marker(text)
}

/// Reads the fixed marker layout: header, installation identity, binding
/// identifier, each on its own line.
fn parse_private_marker(text: &str) -> PrivateMarker {
    if text.len() != PRIVATE_MARKER_BYTES {
        return PrivateMarker::Invalid;
    }
    let mut lines = text.split('\n');
    let (Some(header), Some(installation), Some(binding), Some(tail)) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        return PrivateMarker::Invalid;
    };
    if header != PRIVATE_MARKER_HEADER || !tail.is_empty() || lines.next().is_some() {
        return PrivateMarker::Invalid;
    }
    let Some(installation) = PrivateInstallationId::parse(installation) else {
        return PrivateMarker::Invalid;
    };
    let Some(binding) = PrivateBindingId::parse(binding) else {
        return PrivateMarker::Invalid;
    };
    PrivateMarker::Valid {
        installation,
        binding,
    }
}

/// The fixed bytes of a marker naming `installation` and `binding`.
fn private_marker_text(
    installation: &PrivateInstallationId,
    binding: &PrivateBindingId,
) -> Option<String> {
    let mut text = String::with_capacity(PRIVATE_MARKER_BYTES);
    text.push_str(PRIVATE_MARKER_HEADER);
    text.push('\n');
    text.push_str(installation.as_str());
    text.push('\n');
    text.push_str(binding.as_str());
    text.push('\n');
    (text.len() == PRIVATE_MARKER_BYTES).then_some(text)
}

/// Publishes the marker naming `installation` and `binding` into `base`
/// atomically and without replacing any existing entry. A target that
/// appeared meanwhile is accepted only when it already holds the same
/// installation and binding. A crashed or failed write leaves only a
/// stale temporary that the next attempt clears.
fn write_private_marker(
    base: BorrowedFd<'_>,
    installation: &PrivateInstallationId,
    binding: &PrivateBindingId,
) -> bool {
    let Some(text) = private_marker_text(installation, binding) else {
        return false;
    };
    match disk::write_new_atomic_at(base, PRIVATE_MARKER, text.as_bytes(), Some(FILE_MODE)) {
        Ok(()) => true,
        Err(disk::WriteNew::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            matches!(
                read_private_marker(base),
                PrivateMarker::Valid {
                    installation: own,
                    binding: held,
                } if own == *installation && held == *binding
            )
        }
        Err(_) => false,
    }
}

/// Removes one namespace directory beneath the verified private base.
/// `Ok(true)` when it is gone (or was not there), `Ok(false)` when the
/// work bound ended first.
fn remove_namespace_at(
    base: &OwnedFd,
    namespace: &str,
    remaining: &mut usize,
    until: &Until,
) -> rustix::io::Result<bool> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let target = match rustix::fs::openat(base, namespace, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(true),
        Err(error) => return Err(error),
    };
    if !remove_contents(&target, SEGMENTS + 1, remaining, until)? {
        return Ok(false);
    }
    drop(target);
    match rustix::fs::unlinkat(base, namespace, AtFlags::REMOVEDIR) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(Errno::NOTDIR) => match rustix::fs::unlinkat(base, namespace, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(error) => return Err(error),
        },
        Err(error) => return Err(error),
    }
    rustix::fs::fsync(base)?;
    Ok(true)
}

/// Removes the entries inside one private namespace directory. Stops
/// between entries at the turn's deadline or entry bound, answering
/// `false` so the next turn continues with what is left. A link is
/// unlinked itself, never followed; a folder is entered without following
/// links and removed only once empty.
fn remove_contents(
    dir: &OwnedFd,
    depth: usize,
    remaining: &mut usize,
    until: &Until,
) -> rustix::io::Result<bool> {
    if depth == 0 {
        return Err(Errno::INVAL);
    }
    for entry in Dir::read_from(dir)? {
        if until.over() || *remaining == 0 {
            return Ok(false);
        }
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        *remaining = (*remaining).saturating_sub(1);
        let stat = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
            let child = match rustix::fs::openat(
                dir,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => fd,
                Err(Errno::NOENT) => continue,
                Err(error) => return Err(error),
            };
            let done = remove_contents(&child, depth - 1, remaining, until)?;
            drop(child);
            if !done {
                return Ok(false);
            }
            remove_entry(dir, name, AtFlags::REMOVEDIR)?;
        } else {
            remove_entry(dir, name, AtFlags::empty())?;
        }
    }
    rustix::fs::fsync(dir)?;
    Ok(true)
}

/// Unlinks one entry of `dir` by these flags (`REMOVEDIR` only for a
/// folder found as one); an entry already gone is passed. A folder
/// replaced by something else meanwhile is unlinked itself, never through
/// a link.
fn remove_entry(dir: &OwnedFd, name: &std::ffi::CStr, flags: AtFlags) -> rustix::io::Result<()> {
    match rustix::fs::unlinkat(dir, name, flags) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(Errno::NOTDIR) if flags == AtFlags::REMOVEDIR => {
            match rustix::fs::unlinkat(dir, name, AtFlags::empty()) {
                Ok(()) | Err(Errno::NOENT) => Ok(()),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Never remove a file or a nonempty staging directory.
fn remove_made(opened: &Opened, made: Made) -> bool {
    let removed = !made.marker()
        || matches!(
            rustix::fs::unlinkat(&opened.fd, MARKER, AtFlags::empty()),
            Ok(()) | Err(Errno::NOENT)
        );
    if made.staging() {
        rustix::fs::unlinkat(&opened.fd, STAGING, AtFlags::REMOVEDIR).ok();
    }
    rustix::fs::fsync(&opened.fd).ok();
    removed
}

/// A directory claimed by a preparation or by cleaning an old location.
pub struct HeldPath {
    root: Arc<Root>,
    id: u64,
}

impl Drop for HeldPath {
    fn drop(&mut self) {
        self.root.claims.lock().retain(|claim| claim.id != self.id);
    }
}

/// Removes both private namespaces of an Application on one opened and
/// verified base within one removal turn's entry and time bounds.
fn remove_namespaces_before(
    base: &PrivateBase,
    installation: &PrivateInstallationId,
    binding: &PrivateBindingId,
    namespaces: &[Namespace; 2],
) -> bool {
    if !base.matches(installation, binding) {
        return false;
    }
    let until = Until::new(Instant::now() + PRIVATE_REMOVE_TURN);
    let mut remaining = PRIVATE_REMOVE_ENTRIES;
    for namespace in namespaces {
        match remove_namespace_at(&base.base.fd, namespace.as_str(), &mut remaining, &until) {
            Ok(true) => {}
            Ok(false) | Err(_) => return false,
        }
    }
    true
}

impl Root {
    /// Holds the directory until the guard is dropped. A claim on its
    /// segments, so that a registration or a change of location of that
    /// directory, or one holding or inside it, is `directory-in-use`
    /// meanwhile. `None` when the path is not beneath the root or the
    /// claims are full (bounded by [`CLAIMS`]).
    pub(crate) fn hold(self: &Arc<Self>, directory: &Directory) -> Option<HeldPath> {
        let segments = segments_of(directory.path().to_str()?)?;
        // Held only for a directory beneath the root; kept as the path's
        // whole segments, which is what a check compares claims by.
        self.beneath(&segments)?;
        let mut claims = self.claims.lock();
        if claims.len() >= CLAIMS {
            return None;
        }
        let id = self
            .next_claim
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        claims.push(Claim {
            id,
            segments,
            opened: directory.identity(),
        });
        Some(HeldPath {
            root: Arc::clone(self),
            id,
        })
    }
}

/// A directory of a Resource registered before, for the check that a new
/// one is not inside it or holding it.
pub struct Taken {
    pub path: PathBuf,
    /// Its directory, while it is open.
    pub opened: Option<Arc<Opened>>,
}

impl Taken {
    fn identity(&self) -> Option<(Dev, u64)> {
        self.opened.as_ref().map(|o| (o.dev, o.ino))
    }
}

impl Directory {
    /// What [`Root::prepare`] compares a new directory with.
    pub fn taken(&self) -> Taken {
        Taken {
            path: self.inner.path.clone(),
            opened: self.identity(),
        }
    }
}

/// The segments of an absolute path written without `.`, `..` or an empty
/// segment, one `/` at its end dropped; `None` otherwise.
pub(crate) fn segments_of(text: &str) -> Option<Vec<String>> {
    let text = text.strip_suffix('/').unwrap_or(text);
    let rest = text.strip_prefix('/')?;
    if rest.is_empty() {
        return Some(Vec::new());
    }
    let segments: Vec<String> = rest.split('/').map(str::to_owned).collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || s == "." || s == ".." || s.contains('\0'))
    {
        return None;
    }
    Some(segments)
}

/// Why a walk from the root did not reach a directory.
enum Walk {
    Reserved,
    Link,
    Missing,
    NotADirectory,
}

/// A directory reached from the root: opened, the identities of the root
/// and of each folder on the way, and whether one of those folders holds a
/// marker.
struct Walked {
    opened: Opened,
    ancestors: Vec<(Dev, u64)>,
    marked_above: bool,
}

/// Why a storage root is not taken: a message for the start-up failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RootProblem {
    /// `--storage-root`'s text is not an absolute path of plain segments.
    #[error(
        "--storage-root must be an absolute path written without `.`, `..` or an empty segment (such as /var/lib/vibe/storage)"
    )]
    NotPlain,
    /// A path that is not absolute.
    #[error("the storage root must be an absolute path")]
    NotAbsolute,
    /// A path whose segment is not UTF-8.
    #[error(
        "the storage root's path is not valid UTF-8, which a Resource's directory must be named in"
    )]
    NotUtf8,
    /// A path with `.`, `..` or a prefix in it.
    #[error("the storage root must be an absolute path written without `.` or `..`")]
    Dots,
}

fn make_private(parent: &OwnedFd, segment: &str) -> Result<(), Failure> {
    match rustix::fs::mkdirat(parent, segment, Mode::from_raw_mode(FOLDER_MODE)) {
        Ok(()) => rustix::fs::fsync(parent).map_err(failure),
        Err(Errno::EXIST) => Ok(()),
        Err(error) => Err(failure(error)),
    }
}

fn private_child(parent: &Opened, segment: &str) -> Result<Opened, Failure> {
    make_private(&parent.fd, segment)?;
    match open_folder(parent.fd.as_fd(), segment, parent.dev) {
        Ok(Step::Folder(fd)) => Opened::of(fd).map_err(failure),
        Err(Failure::Full) => Err(Failure::Full),
        _ => Err(Failure::Unavailable),
    }
}

impl Root {
    /// The storage root `text`: an absolute path, else a message for the
    /// start-up failure naming `--storage-root`.
    pub fn new(text: &str) -> Result<Self, RootProblem> {
        let Some(segments) = segments_of(text) else {
            return Err(RootProblem::NotPlain);
        };
        let mut path = PathBuf::from("/");
        path.extend(&segments);
        Ok(Self {
            kind: RootKind::Installed,
            swept: AtomicBool::new(false),
            path,
            segments,
            claims: Mutex::new(Vec::new()),
            next_claim: std::sync::atomic::AtomicU64::new(1),
        })
    }

    /// The storage root `path`, as a path (never through a string that
    /// could alter it): an absolute path written without `.`, `..` or an
    /// empty segment, whose segments are UTF-8 as a Resource's directory
    /// is named on the API, else a message. For the local run's own root.
    pub fn from_path(path: &Path) -> Result<Self, RootProblem> {
        if !path.is_absolute() {
            return Err(RootProblem::NotAbsolute);
        }
        let mut segments = Vec::new();
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(segment) => match segment.to_str() {
                    Some(segment) => segments.push(segment.to_owned()),
                    None => {
                        return Err(RootProblem::NotUtf8);
                    }
                },
                // `.`, `..` and a Windows prefix are not a storage root.
                _ => {
                    return Err(RootProblem::Dots);
                }
            }
        }
        let mut root = PathBuf::from("/");
        root.extend(&segments);
        Ok(Self {
            kind: RootKind::Local,
            swept: AtomicBool::new(false),
            path: root,
            segments,
            claims: Mutex::new(Vec::new()),
            next_claim: std::sync::atomic::AtomicU64::new(1),
        })
    }

    /// Walk the configured root without following links, opening the
    /// reserved private subtree beneath it. `reserved` creates the final
    /// local `storage` folder when this is a local run, and the reserved
    /// staging and private base folders for the first private use. A
    /// missing root or reserved folder is `Missing` or `Unused`, never an
    /// error. The root and base descriptors stay open together in the
    /// returned [`PrivateBase`].
    fn open_reserved(
        self: &Arc<Self>,
        lookup: RootLookup,
        reserved_open: ReservedBaseOpen,
    ) -> rustix::io::Result<RelativeBase> {
        let Some(root) = self.open_root(lookup)? else {
            return Ok(RelativeBase::Missing);
        };
        let staging = if matches!(reserved_open, ReservedBaseOpen::Create) {
            ensure_subdir(root.fd.as_fd(), root.dev, STAGING)?
        } else {
            match open_subdir(root.fd.as_fd(), STAGING, root.dev)? {
                Some(fd) => fd,
                None => return Ok(RelativeBase::Unused),
            }
        };
        let base_fd = if matches!(reserved_open, ReservedBaseOpen::Create) {
            ensure_subdir(staging.as_fd(), root.dev, PRIVATE_BASE)?
        } else {
            match open_subdir(staging.as_fd(), PRIVATE_BASE, root.dev)? {
                Some(fd) => fd,
                None => return Ok(RelativeBase::Unused),
            }
        };
        let base = Opened::of(base_fd)?;
        Ok(RelativeBase::Present(PrivateBase {
            root,
            base,
            source: Arc::clone(self),
        }))
    }

    /// Opens and verifies the bound root and its reserved base once,
    /// checking that its portable marker names both `installation` and
    /// `binding`, and keeping those descriptors for the work that follows.
    /// Never creates anything.
    fn open_verified_sync(
        self: &Arc<Self>,
        installation: &PrivateInstallationId,
        binding: &PrivateBindingId,
    ) -> Option<Arc<PrivateBase>> {
        let RelativeBase::Present(base) = self
            .open_reserved(RootLookup::Existing, ReservedBaseOpen::Existing)
            .ok()?
        else {
            return None;
        };
        if base.matches(installation, binding) {
            Some(Arc::new(base))
        } else {
            None
        }
    }

    /// Binds the configured storage root for a first private Storage
    /// operation: when the marker is absent a fresh binding identifier is
    /// drawn and its marker published atomically; a valid marker for this
    /// installation is adopted without rewriting it. The opened root,
    /// base and candidate identifier are returned pinned for the operation
    /// only after the caller records that identifier. A missing,
    /// unreadable, mismatched or invalid marker, or no randomness, is
    /// refused and nothing existing is overwritten.
    pub(crate) async fn bind_for_use(
        self: &Arc<Self>,
        files: &Files,
        installation: &PrivateInstallationId,
        application: &ApplicationName,
    ) -> Option<BoundRoot> {
        match self
            .bind(files, installation, BindMode::Use, Some(application))
            .await
        {
            BindResult::Bound(bound) => Some(bound),
            BindResult::Unused | BindResult::Missing | BindResult::Refused => None,
        }
    }

    /// Binds the configured storage root for expiry cleanup when the
    /// installation was not bound yet, recognizing pre-marker private
    /// files. A usable root without a reserved private subtree is
    /// `Unused`, and a missing configured root path is `Missing`.
    pub(crate) async fn bind_for_cleanup(
        self: &Arc<Self>,
        files: &Files,
        installation: &PrivateInstallationId,
    ) -> CleanupBinding {
        match self
            .bind(files, installation, BindMode::Cleanup, None)
            .await
        {
            BindResult::Bound(bound) => CleanupBinding::Bound(bound.binding),
            BindResult::Unused => CleanupBinding::Unused,
            BindResult::Missing => CleanupBinding::Missing,
            BindResult::Refused => CleanupBinding::Refused,
        }
    }

    async fn bind(
        self: &Arc<Self>,
        files: &Files,
        installation: &PrivateInstallationId,
        mode: BindMode,
        application: Option<&ApplicationName>,
    ) -> BindResult {
        let root = Arc::clone(self);
        let installation = installation.clone();
        let job = move || root.bind_root_sync(&installation, mode);
        let answer = tokio::time::timeout(PRIVATE_ROOT_WAIT, async {
            let receiver = files.run(job, application).await?;
            Some(receiver.await.unwrap_or(BindResult::Refused))
        })
        .await;
        match answer {
            Ok(Some(result)) => result,
            _ => BindResult::Refused,
        }
    }

    /// Whether the configured storage root is usable and its portable
    /// marker names both `installation` and `binding`, returning that
    /// same opened base for the operation that asked. Never creates a
    /// root, reserved directory or marker.
    pub(crate) async fn open_bound_base(
        self: &Arc<Self>,
        files: &Files,
        installation: &PrivateInstallationId,
        binding: &PrivateBindingId,
        application: Option<&ApplicationName>,
    ) -> Option<Arc<PrivateBase>> {
        let root = Arc::clone(self);
        let installation = installation.clone();
        let binding = binding.clone();
        let job = move || root.open_verified_sync(&installation, &binding);
        let answer = tokio::time::timeout(PRIVATE_ROOT_WAIT, async {
            let receiver = files.run(job, application).await?;
            receiver.await.ok().flatten()
        })
        .await;
        match answer {
            Ok(Some(base)) => Some(base),
            _ => None,
        }
    }

    /// Permanently removes both private namespaces of one Application
    /// (the current id-based one and the legacy name-based one), after
    /// checking the usable configured root and its portable marker names
    /// both `installation` and `binding` on the file threads and using
    /// that same opened base for the removal. Never follows a link out of
    /// a namespace and touches no other directory beneath
    /// `.vibe-staging/private-v1/`. A missing root or a different marker
    /// is never success. `false` when a step failed or the turn's work
    /// bound ran out; the caller keeps the Application claimed and retries.
    pub(crate) async fn remove_bound_private(
        self: &Arc<Self>,
        files: &Files,
        installation: &PrivateInstallationId,
        binding: &PrivateBindingId,
        application: &ApplicationName,
        id: i64,
    ) -> bool {
        let namespaces = [
            Namespace::new(application, Some(id), None),
            Namespace::new(application, None, None),
        ];
        let root = Arc::clone(self);
        let installation = installation.clone();
        let binding = binding.clone();
        let job = move || -> bool {
            let Some(base) = root.open_verified_sync(&installation, &binding) else {
                return false;
            };
            remove_namespaces_before(&base, &installation, &binding, &namespaces)
        };
        let answer = tokio::time::timeout(PRIVATE_REMOVE_WAIT, async {
            let receiver = files.run(job, None).await?;
            receiver.await.ok()
        })
        .await;
        matches!(answer, Ok(Some(true)))
    }

    /// Opens the configured storage root without following links. `None`
    /// when a path component is simply not there; any other traversal
    /// error is an error, never an absent root.
    fn open_root(&self, lookup: RootLookup) -> rustix::io::Result<Option<Opened>> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut fd = rustix::fs::openat(CWD, "/", flags, Mode::empty())?;
        for (index, segment) in self.segments.iter().enumerate() {
            if matches!(lookup, RootLookup::LocalOnUse)
                && matches!(self.kind, RootKind::Local)
                && index + 1 == self.segments.len()
            {
                match rustix::fs::mkdirat(&fd, segment.as_str(), Mode::from_raw_mode(FOLDER_MODE)) {
                    Ok(()) => {
                        rustix::fs::fsync(&fd)?;
                    }
                    Err(Errno::EXIST) => {}
                    Err(Errno::NOENT) => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
            fd = match rustix::fs::openat(&fd, segment.as_str(), flags, Mode::empty()) {
                Ok(fd) => fd,
                Err(Errno::NOENT) => return Ok(None),
                Err(error) => return Err(error),
            };
        }
        Ok(Some(Opened::of(fd)?))
    }

    fn bind_root_sync(
        self: &Arc<Self>,
        installation: &PrivateInstallationId,
        mode: BindMode,
    ) -> BindResult {
        let (lookup, reserved) = match mode {
            BindMode::Use => (RootLookup::LocalOnUse, ReservedBaseOpen::Create),
            BindMode::Cleanup => (RootLookup::Existing, ReservedBaseOpen::Existing),
        };
        let base = match self.open_reserved(lookup, reserved) {
            Ok(RelativeBase::Present(base)) => base,
            Ok(RelativeBase::Unused) => return BindResult::Unused,
            Ok(RelativeBase::Missing) => return BindResult::Missing,
            Err(_) => return BindResult::Refused,
        };
        match base.marker() {
            PrivateMarker::Valid {
                installation: own,
                binding,
            } if &own == installation => BindResult::Bound(BoundRoot {
                base: Arc::new(base),
                binding,
            }),
            PrivateMarker::Absent => {
                let Ok(binding) = PrivateBindingId::fresh() else {
                    return BindResult::Refused;
                };
                if base.publish_marker(installation, &binding) {
                    BindResult::Bound(BoundRoot {
                        base: Arc::new(base),
                        binding,
                    })
                } else {
                    BindResult::Refused
                }
            }
            _ => BindResult::Refused,
        }
    }

    /// What is wrong with the root now, if anything: `missing` or
    /// `not-a-directory` (`storage-root-unusable`). Blocking: called at
    /// start, before the program's runtime serves.
    pub fn problem(&self) -> Option<Problem> {
        match std::fs::metadata(&self.path) {
            Ok(meta) if meta.is_dir() => None,
            Ok(_) => Some(Problem::NotADirectory),
            Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => Some(Problem::NotADirectory),
            Err(_) => Some(Problem::Missing),
        }
    }

    /// Checks `directory` for the Resource `name` in the table's order and,
    /// when it passes, writes its marker and `.vibe-staging/`: on a file
    /// thread. `taken` reads the directories of the Resources registered;
    /// it is called under the claims' lock, inside the checks, so that a
    /// registration checked second sees the first, registered (in memory)
    /// or still claimed. The claim travels with [`Prepared`] through
    /// publication or undo. A registration nobody waits for any more (its
    /// checks took more than [`CHECK_TIME`]) writes nothing, or undoes what
    /// it wrote and gives its claim back.
    pub async fn prepare(
        self: &Arc<Self>,
        files: &Files,
        name: &ResourceName,
        directory: &str,
        own: Option<&Path>,
        taken: impl Fn() -> Vec<Taken> + Send + 'static,
    ) -> Result<Prepared, Refused> {
        let root = Arc::clone(self);
        let name = name.clone();
        let directory = directory.to_owned();
        let own = own.and_then(|path| path.to_str().and_then(segments_of));
        let deadline = Instant::now() + CHECK_TIME;
        let until = Until::new(deadline);
        let mut answer = files
            .run_or_undo(
                move || root.check_and_mark(name, &directory, own.as_deref(), &taken, &until),
                move |answer| {
                    if let Ok(prepared) = answer {
                        prepared.undo_now();
                    }
                },
                None,
            )
            .await
            .ok_or(Refused::Busy)?;
        let waited =
            tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), &mut answer).await;
        match waited {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(_)) => Err(Refused::Busy),
            Err(_) => {
                // Not waited for any more: an answer sent meanwhile is
                // undone here; one sent after this is undone by the job.
                answer.close();
                if let Ok(Ok(prepared)) = answer.try_recv() {
                    prepared.undo(files).await;
                }
                Err(Refused::Busy)
            }
        }
    }

    fn check_and_mark(
        self: &Arc<Self>,
        name: ResourceName,
        directory: &str,
        own: Option<&[String]>,
        taken: &dyn Fn() -> Vec<Taken>,
        until: &Until,
    ) -> Result<Prepared, Refused> {
        let segments = segments_of(directory).ok_or(Refused::Outside)?;
        // The program's own names are never a Resource's directory, at any
        // depth.
        if segments.iter().any(|s| s == MARKER || s == STAGING) {
            return Err(Refused::Outside);
        }
        let beneath = self.beneath(&segments).ok_or(Refused::Outside)?;
        let mut path = self.path.clone();
        path.extend(beneath);
        let Walked {
            opened,
            ancestors,
            marked_above,
        } = self.walk(beneath).map_err(|e| match e {
            Walk::Reserved => Refused::Outside,
            Walk::Link => Refused::Link,
            Walk::NotADirectory => Refused::NotADirectory,
            Walk::Missing => Refused::Missing,
        })?;
        probe(&opened)?;
        let mut claims = self.claims_within(CLAIM_WAIT)?;
        if claims.len() >= CLAIMS {
            return Err(Refused::Busy);
        }
        // Read now, under the claims' lock: a registration whose claim was
        // given back is in memory by then.
        let taken = taken();
        // In use: another Resource's directory, inside one, or holding one;
        // by path, by identity, and by marker.
        let identity = (opened.dev, opened.ino);
        let in_use_by_path =
            |other: &[String]| other.starts_with(&segments) || segments.starts_with(other);
        for other in &taken {
            let other_segments = other
                .path
                .to_str()
                .and_then(segments_of)
                .unwrap_or_default();
            if own.is_some_and(|own| other_segments == own) {
                continue;
            }
            if in_use_by_path(&other_segments)
                || other
                    .identity()
                    .is_some_and(|id| id == identity || ancestors.contains(&id))
            {
                return Err(Refused::InUse);
            }
        }
        let root_identity = ancestors.first().copied().unwrap_or((0, 0));
        if taken
            .iter()
            .filter_map(|t| t.opened.as_deref())
            .any(|other| holds(&opened, other, root_identity))
        {
            return Err(Refused::InUse);
        }
        for claim in claims.iter() {
            if in_use_by_path(&claim.segments)
                || claim.opened.as_deref().is_some_and(|other| {
                    let id = (other.dev, other.ino);
                    id == identity
                        || ancestors.contains(&id)
                        || holds(&opened, other, root_identity)
                })
            {
                return Err(Refused::InUse);
            }
        }
        // A marker above is another Resource's, unless it is the Resource's
        // own directory (a move inside it, or a move of it).
        if marked_above && !own.is_some_and(|own| segments.starts_with(own)) {
            return Err(Refused::InUse);
        }
        // Nobody waits for it any more: nothing is written.
        if until.over() {
            return Err(Refused::Busy);
        }
        let made_marker = match read_marker(opened.fd.as_fd()) {
            Marker::Names(marked) if marked == name.as_str() => false,
            Marker::Names(_) => return Err(Refused::InUse),
            Marker::None => {
                if rustix::fs::statat(&opened.fd, MARKER, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
                    // Something named so that is not the program's marker.
                    return Err(Refused::InUse);
                }
                write_marker(&opened, &name)?;
                true
            }
        };
        let made_staging = match make_staging(&opened) {
            Ok(made) => made,
            Err(refused) => {
                if made_marker {
                    rustix::fs::unlinkat(&opened.fd, MARKER, AtFlags::empty()).ok();
                }
                return Err(refused);
            }
        };
        if until.over() {
            if made_marker {
                rustix::fs::unlinkat(&opened.fd, MARKER, AtFlags::empty()).ok();
            }
            if made_staging {
                rustix::fs::unlinkat(&opened.fd, STAGING, AtFlags::REMOVEDIR).ok();
            }
            return Err(Refused::Busy);
        }
        rustix::fs::fsync(&opened.fd).ok();
        let claim = self
            .next_claim
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let opened = Arc::new(opened);
        claims.push(Claim {
            id: claim,
            segments,
            opened: Some(Arc::clone(&opened)),
        });
        Ok(Prepared {
            directory: path,
            name,
            opened,
            made: match (made_marker, made_staging) {
                (false, false) => Made::Neither,
                (true, false) => Made::Marker,
                (false, true) => Made::Staging,
                (true, true) => Made::Both,
            },
            hold: HeldPath {
                root: Arc::clone(self),
                id: claim,
            },
        })
    }

    /// The segments of `segments` (an absolute path's) beneath the root,
    /// when it is beneath it and not the root itself.
    fn beneath<'s>(&self, segments: &'s [String]) -> Option<&'s [String]> {
        segments
            .strip_prefix(self.segments.as_slice())
            .filter(|rest| !rest.is_empty())
    }

    /// The directory `beneath` the root, reached from the root one
    /// component at a time, never through a link: as a registration checks
    /// it and as every opening of a Resource's directory reaches it.
    fn walk(&self, beneath: &[String]) -> Result<Walked, Walk> {
        let root = match rustix::fs::openat(
            CWD,
            &self.path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => Opened::of(fd).map_err(|_| Walk::Missing)?,
            Err(Errno::NOTDIR) => return Err(Walk::NotADirectory),
            Err(_) => return Err(Walk::Missing),
        };
        let mut current = root;
        let mut ancestors: Vec<(Dev, u64)> = vec![(current.dev, current.ino)];
        let mut marked_above = false;
        for (index, segment) in beneath.iter().enumerate() {
            match rustix::fs::statat(&current.fd, segment.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Symlink => return Err(Walk::Link),
                    FileType::Directory => {}
                    _ => return Err(Walk::NotADirectory),
                },
                Err(Errno::NOTDIR) => return Err(Walk::NotADirectory),
                Err(_) => return Err(Walk::Missing),
            }
            let fd = match rustix::fs::openat(
                &current.fd,
                segment.as_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => fd,
                Err(Errno::LOOP) => return Err(Walk::Link),
                Err(Errno::NOTDIR) => return Err(Walk::NotADirectory),
                Err(_) => return Err(Walk::Missing),
            };
            let next = Opened::of(fd).map_err(|_| Walk::Missing)?;
            // Also reject aliases of the reserved subtree on case-insensitive
            // filesystems, both at registration and when loading older rows.
            if index == 0
                && rustix::fs::statat(&current.fd, STAGING, AtFlags::SYMLINK_NOFOLLOW)
                    .is_ok_and(|s| (s.st_dev, s.st_ino) == (next.dev, next.ino))
            {
                return Err(Walk::Reserved);
            }
            current = next;
            if index + 1 < beneath.len() {
                ancestors.push((current.dev, current.ino));
                marked_above |=
                    rustix::fs::statat(&current.fd, MARKER, AtFlags::SYMLINK_NOFOLLOW).is_ok();
            }
        }
        Ok(Walked {
            opened: current,
            ancestors,
            marked_above,
        })
    }

    /// The claims, locked: waiting at most `wait` for a registration whose
    /// checks hold them.
    fn claims_within(&self, wait: Duration) -> Result<MutexGuard<'_, Vec<Claim>>, Refused> {
        // On a file thread: waiting here blocks that thread and nothing else.
        self.claims.try_lock_for(wait).ok_or(Refused::Busy)
    }
}

/// Whether the directory `opened` holds the directory `other` (another
/// Resource's, held open): walking up from `other` through `..`, at most
/// [`SEGMENTS`] levels beneath the storage root, stopping at the root
/// (`root`) or at `/`.
fn holds(opened: &Opened, other: &Opened, root: (Dev, u64)) -> bool {
    let target = (opened.dev, opened.ino);
    let Ok(mut current) = rustix::fs::openat(
        &other.fd,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return false;
    };
    let mut here = (other.dev, other.ino);
    for _ in 0..=SEGMENTS {
        if here == target {
            return true;
        }
        if here == root {
            return false;
        }
        let Ok(up) = rustix::fs::openat(
            &current,
            "..",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            return false;
        };
        let Ok(stat) = rustix::fs::fstat(&up) else {
            return false;
        };
        let above = (stat.st_dev, stat.st_ino);
        // `/`, whose `..` is itself.
        if above == here {
            return false;
        }
        here = above;
        current = up;
    }
    false
}

/// Whether the program can create a file in the directory, and whether its
/// file system keeps `user.` extended attributes: shown by making a file,
/// setting one on it, and removing it.
fn probe(opened: &Opened) -> Result<(), Refused> {
    let unique = random::hex::<16>().map_err(|_| Refused::Unusable)?;
    let name = format!(".vibe-probe-{unique}");
    let fd = rustix::fs::openat(
        &opened.fd,
        name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(disk::PRIVATE_FILE_RAW),
    )
    .map_err(|_| Refused::NotWritable)?;
    let kept = rustix::fs::fsetxattr(
        &fd,
        CONTENT_TYPE_ATTRIBUTE,
        b"application/octet-stream",
        XattrFlags::empty(),
    );
    drop(fd);
    rustix::fs::unlinkat(&opened.fd, name.as_str(), AtFlags::empty()).ok();
    match kept {
        Ok(()) => Ok(()),
        Err(_) => Err(Refused::Unusable),
    }
}

fn write_marker(opened: &Opened, name: &ResourceName) -> Result<(), Refused> {
    let text = marker_of(name)?;
    let fd = match rustix::fs::openat(
        &opened.fd,
        MARKER,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(FILE_MODE),
    ) {
        Ok(fd) => fd,
        Err(Errno::EXIST) => return Err(Refused::InUse),
        Err(_) => return Err(Refused::NotWritable),
    };
    let mut file = std::fs::File::from(fd);
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    if written.is_err() {
        drop(file);
        rustix::fs::unlinkat(&opened.fd, MARKER, AtFlags::empty()).ok();
        return Err(Refused::NotWritable);
    }
    Ok(())
}

/// Makes `.vibe-staging/` in the directory; `false` when it was there
/// already as a folder. Something else of that name (the platform's own)
/// is removed first.
fn make_staging(opened: &Opened) -> Result<bool, Refused> {
    match rustix::fs::statat(&opened.fd, STAGING, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Directory => {
            return Ok(false);
        }
        Ok(_) => {
            rustix::fs::unlinkat(&opened.fd, STAGING, AtFlags::empty())
                .map_err(|_| Refused::NotWritable)?;
        }
        Err(_) => {}
    }
    match rustix::fs::mkdirat(&opened.fd, STAGING, Mode::from_raw_mode(FOLDER_MODE)) {
        Ok(()) => Ok(true),
        Err(Errno::EXIST) => Ok(false),
        Err(_) => Err(Refused::NotWritable),
    }
}

log::record_type! {
    /// A Resource's storage directory cannot be used.
    StorageUnavailable<'a> = "storage-unavailable", Error { resource: &'a str, problem: &'a str }
}

log::record_type! {
    /// A Resource's storage directory can be used again.
    StorageAvailable<'a> = "storage-available", Info { resource: &'a str }
}

/// What a put makes of the next message of its body's source.
#[derive(Debug)]
enum Piece {
    Bytes(Bytes),
    /// The source ended cleanly.
    End,
    /// The put ends with this, nothing landed.
    Over(Failure),
}

/// The one rule of a put's body: a failure said in words ([`BodyMessage::
/// Failure`]: the code's stream errored, the request's body failed under
/// the put) is `body-failed`; a source that went away without a word
/// ([`BodyMessage::Gone`], or its channel closed before its end: its
/// request ended, its engine process did, the channel broke) is the put
/// given up (`Failure::Stopped`, which the Gateway writes as a put whose
/// request ended). Which of the two it is never depends on what the
/// program saw first.
fn piece_of(next: Option<BodyMessage>) -> Piece {
    match next {
        Some(BodyMessage::Chunk(bytes)) => Piece::Bytes(bytes),
        Some(BodyMessage::End) => Piece::End,
        Some(BodyMessage::Failure(_)) => Piece::Over(Failure::BodyFailed),
        Some(BodyMessage::Gone) | None => Piece::Over(Failure::Stopped),
    }
}

#[cfg(test)]
mod piece_tests {
    use super::{BodyMessage, Failure, Piece, piece_of};

    #[test]
    fn a_failure_in_words_is_a_failed_body_and_a_source_gone_is_a_put_given_up() {
        assert!(matches!(
            piece_of(Some(BodyMessage::Failure("boom".to_owned()))),
            Piece::Over(Failure::BodyFailed)
        ));
        assert!(matches!(
            piece_of(Some(BodyMessage::Gone)),
            Piece::Over(Failure::Stopped)
        ));
        assert!(matches!(piece_of(None), Piece::Over(Failure::Stopped)));
        assert!(matches!(piece_of(Some(BodyMessage::End)), Piece::End));
        assert!(matches!(
            piece_of(Some(BodyMessage::Chunk(bytes::Bytes::from_static(b"x")))),
            Piece::Bytes(_)
        ));
    }
}

#[cfg(test)]
mod root_tests {
    use std::os::unix::ffi::OsStrExt;

    use super::*;

    // The sentences are the literals of the code before `RootProblem`
    // existed.
    #[test]
    fn the_root_sentences_are_the_old_ones() {
        let new = |text: &str| Root::new(text).err().map(|e| e.to_string());
        for text in ["relative", "/a/../b", "/a//b", "/a/./b", ""] {
            assert_eq!(
                new(text).as_deref(),
                Some(
                    "--storage-root must be an absolute path written without `.`, `..` or an empty segment (such as /var/lib/vibe/storage)"
                ),
                "{text:?}"
            );
        }
        let from = |path: &Path| Root::from_path(path).err().map(|e| e.to_string());
        assert_eq!(
            from(Path::new("relative")).as_deref(),
            Some("the storage root must be an absolute path")
        );
        assert_eq!(
            from(Path::new("/a/../b")).as_deref(),
            Some("the storage root must be an absolute path written without `.` or `..`")
        );
        let not_utf8 = Path::new(std::ffi::OsStr::from_bytes(b"/a/\xff"));
        assert_eq!(
            from(not_utf8).as_deref(),
            Some(
                "the storage root's path is not valid UTF-8, which a Resource's directory must be named in"
            )
        );
        assert!(Root::new("/var/lib/vibe/storage").is_ok());
        assert_eq!(
            RootProblem::NotAbsolute.to_string(),
            "the storage root must be an absolute path"
        );
    }
}

#[cfg(test)]
mod old_bytes {
    use super::{MarkerFile, marker_of};
    use crate::resource_name::ResourceName;

    /// The exact bytes v0.1.4's writer made: `json!(..)` and a line end.
    const V0_1_4: &str =
        "{\"resource\":\"files\",\"written_by\":\"vibe: the platform's own file, do not edit\"}\n";

    #[test]
    fn old_bytes_of_v0_1_4_read_and_are_written_again() {
        let file: MarkerFile = crate::open::read_str(V0_1_4).expect("read");
        assert_eq!(file.resource, "files");
        assert_eq!(
            marker_of(&ResourceName::new("files").expect("a name"))
                .ok()
                .as_deref(),
            Some(V0_1_4)
        );
    }

    /// A member the marker's reader ignores must still be JSON, as it was
    /// when the marker was read as a `serde_json::Value` (v0.1.4): a marker
    /// with a number past a float, a lone surrogate or nesting past
    /// `serde_json`'s limit there names no Resource.
    #[test]
    fn a_marker_with_a_member_that_is_no_json_is_not_read() {
        let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
        for inner in ["1e400", r#""\ud800""#, deep.as_str()] {
            let text = format!(r#"{{"resource":"files","note":{inner}}}"#);
            assert!(
                crate::open::read_str::<MarkerFile>(&text).is_err(),
                "{inner}"
            );
        }
        let text = r#"{"resource":"files","note":[1e300,"é"]}"#;
        assert!(crate::open::read_str::<MarkerFile>(text).is_ok());
    }
}
