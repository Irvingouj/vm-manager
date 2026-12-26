//! Storage (ADR 0019; blackbox/CONTRACT.md, "Storage"): a Resource that is a
//! named place of files, reached through one interface whatever holds the
//! files.
//!
//! Interface:
//!
//! - [`Backend`], the five operations every backend keeps (`head`, `get`,
//!   `put`, `delete`, `list`), each on a [`Key`] the host has checked,
//!   within an [`Until`]. The first backend is a directory
//!   ([`directory::Directory`]); an S3 backend is a second implementation of
//!   this trait, not a second feature.
//! - [`key`]: the rules of a key, the same for every backend, and how a key
//!   is written in the Operation log.
//! - [`Source`] and [`Reader`]: a body as the interface carries it — a
//!   put's body is chunks as they arrive (a stream in is what S3 offers:
//!   a multipart upload), and a get answers the file's bytes as chunks
//!   (a response body), so no backend is asked to hold a file whole.
//!   [`bodies`]: the bounds on bodies open at once, 16 a request, 128 an
//!   Application and 512 the program. [`content_type_of`] and
//!   [`is_content_type`].
//! - [`cursor`]: a list's cursor, sealed so that only one this program
//!   answered for the same Resource, prefix and delimiter is taken.
//! - [`Root`] (crate::storage::directory): the installation's storage root
//!   and the registration of a directory beneath it.
//!
//! What is the host's (crate::gateway::storage) and not a backend's: the
//! arguments, who is allowed, the key's rules, the bounds of a body, the
//! Operation log, the 10 seconds of an operation.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::application_name::ApplicationName;
use crate::boundary::BodyMessage;
use crate::platform_db::{DbError, PlatformDatabase, Prepared, Transaction, column};
use bytes::Bytes;
use tokio::sync::{mpsc, watch};

pub mod bodies;
pub mod cursor;
pub mod directory;
pub mod files;
pub mod key;

pub use bodies::{Bodies, Guard, Open};
pub use directory::{Directory, Made, Root, RootProblem};
pub use files::Files;
pub use key::Key;

/// The most bytes a put's body or a get's file has: 5 GiB (5,368,709,120
/// bytes), exactly that taken. Past it, `limit` `bytes`.
pub const FILE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// A chunk of a body, fed to the code or written to the staging file: at
/// most 64 KiB (blackbox/CONTRACT.md, "Storage: Bounds"); exactly that is
/// taken.
pub const CHUNK: usize = 64 * 1024;

/// The time an operation has from the moment it is decided (head, get,
/// delete, list; a put ends with its request instead, its one writes and
/// its landing each having their own [`OPERATION_TIME`]).
pub const OPERATION_TIME: Duration = Duration::from_secs(10);

/// What the code's read of a body sees when the file it is reading
/// failed: the stream fails with these words — a file found shorter than
/// it was when it was opened is never ended as if whole.
pub const BODY_FAILED: &str =
    "the file's body failed: it is shorter than it was when it was opened, or could not be read";

/// How long a list looks before it answers what it has, with the cursor
/// of where it got to: a page may hold fewer than `limit`, even nothing.
pub const LOOK_TIME: Duration = Duration::from_secs(5);

/// The most files and folders one list answers, and how many without
/// `limit`; also how many names one pass over a folder keeps.
pub const PAGE: usize = 1000;
pub const DEFAULT_PAGE: usize = 100;

/// The most bytes of a content type given.
pub const CONTENT_TYPE_BYTES: usize = 255;

/// The content type of a file of no known kind.
pub const OCTET_STREAM: &str = "application/octet-stream";

/// A file's metadata, as every answer gives it.
#[derive(Debug)]
pub struct Metadata {
    pub key: String,
    pub size: u64,
    pub content_type: String,
    /// The time of the file's last change, to the second.
    pub modified: crate::calendar::Timestamp,
    /// The file's entity tag, a strong validator (see [`etag_of`]): at
    /// most [`ETAG_CHARACTERS`] characters of `[0-9a-f]`.
    pub etag: String,
}

/// The most characters an entity tag has.
pub const ETAG_CHARACTERS: usize = 32;

/// A file's entity tag: lowercase hex of the first 16 bytes of the SHA-256
/// of the file's inode number, its modification time (seconds and
/// nanoseconds) and its size, each a fixed-width big-endian number, in that
/// order (chosen by the agent; blackbox/CONTRACT.md, "Reading part of a
/// file, and reading on a condition"). A put lands a new file by rename, so
/// every put gives a new inode and a new tag; a file changed in place has a
/// new one once its size or its modification time changed. It is no hash of
/// the bytes.
#[must_use]
pub fn etag_of(inode: u64, changed: i64, changed_nanos: u32, size: u64) -> String {
    let mut parts = Vec::with_capacity(28);
    parts.extend_from_slice(&inode.to_be_bytes());
    parts.extend_from_slice(&changed.to_be_bytes());
    parts.extend_from_slice(&changed_nanos.to_be_bytes());
    parts.extend_from_slice(&size.to_be_bytes());
    let mut tag = crate::hex::sha256(&parts);
    tag.truncate(ETAG_CHARACTERS);
    tag
}

/// What a get is asked: the range to read and the conditions to read on, as
/// the host took them from the arguments. Decided by the backend against the
/// file it has opened ([`Reading::decide`], `crate::http_read`), so that a
/// read that is not to be served opens nothing for reading.
#[derive(Clone, Debug, Default)]
pub struct Reading {
    pub range: Option<crate::http_read::RangeAsk>,
    pub conditions: crate::http_read::Conditions,
}

/// Where the range of a read came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeFrom {
    /// A request's `Range` header, which a server may ignore: the answer
    /// then says whether the range was read (a `206`) or the whole file.
    Header,
    /// An explicit range, which is always read as asked.
    Explicit,
    /// None was asked.
    Nothing,
}

impl Reading {
    /// Where the range comes from.
    #[must_use]
    pub fn range_from(&self) -> RangeFrom {
        match &self.range {
            Some(crate::http_read::RangeAsk::Header(_)) => RangeFrom::Header,
            Some(_) => RangeFrom::Explicit,
            None => RangeFrom::Nothing,
        }
    }

    /// What is to be done with the file whose metadata is `metadata`.
    #[must_use]
    pub fn decide(&self, metadata: &Metadata) -> crate::http_read::Verdict {
        crate::http_read::decide(
            &self.conditions,
            self.range.as_ref(),
            &crate::http_read::Representation {
                size: metadata.size,
                etag: &metadata.etag,
                last_modified: metadata.modified,
            },
        )
    }
}

/// A file opened by a get, as the host reads its bytes: its metadata,
/// and a [`Reader`] the host feeds the code's stream from. The reader is
/// the file as it was when it was opened, and gives the bytes of `span`
/// only.
pub struct Opened {
    pub metadata: Metadata,
    pub reader: Arc<dyn Reader>,
    /// Whether the read is the whole file or a range of it.
    pub taking: crate::http_read::Taking,
    /// The bytes the reader gives: all of the file, or the range.
    pub span: crate::http_read::Span,
    /// Where the range asked came from.
    pub range_from: RangeFrom,
}

/// What a get came to once the file was found.
#[derive(Debug)]
pub enum Got {
    /// The file is open for reading.
    Opened(Opened),
    /// A condition did not hold: the file is not opened for reading.
    NotServed(Metadata, NotServed),
    /// The range starts past the end of the file: its metadata.
    NotSatisfiable(Metadata),
}

words! {
    /// Which condition held a read back (`not_served`).
    NotServed {
        /// `etag_does_not_match` or `uploaded_after` did not hold.
        NotModified => "not-modified",
        /// `etag_matches` or `uploaded_before` did not hold.
        PreconditionFailed => "precondition-failed",
    }
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opened")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

/// One step of reading a get's body: the next chunk, its whole end, or
/// its failure.
#[derive(Debug)]
pub enum Read {
    /// The next bytes: at most [`CHUNK`].
    Chunk(Bytes),
    /// The body's end, after exactly the length asked for.
    End,
    /// The body failed — the file was found shorter while it was read,
    /// or could not be read: the stream the code reads fails with
    /// [`BODY_FAILED`], never ended as if whole.
    Failed,
}

/// A file opened by a get, as the host reads its body: one chunk at a
/// time, each read a job on the file threads (a response body for S3
/// later, fetched as it is read). See [`Read`] for what a read answers.
pub trait Reader: Send + Sync {
    fn read(&self) -> Op<'_, Read>;
}

/// What a name passed in a list is: a key, or a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A key.
    File,
    /// A folder, written with `/` at its end.
    Folder,
}

/// Whether a list groups the keys beneath a folder as one folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delimiter {
    /// `delimiter: "/"`: a folder is answered whole.
    Slash,
    /// None given: every key is.
    Unset,
}

/// Where a list goes on from: after `last`, and when `kind` is a folder,
/// after every key that begins with `last` (a folder answered).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub last: String,
    pub kind: Kind,
}

impl Position {
    /// Whether `name` (a key, or a folder ending with `/`) comes after
    /// this position: in byte order after `last`, and not inside the
    /// folder `last` when it is one.
    pub fn before(&self, name: &str) -> bool {
        name.as_bytes() > self.last.as_bytes()
            && !(self.kind == Kind::Folder && name.starts_with(&self.last))
    }
}

/// What a list asks for: the keys that begin with `prefix`, with the
/// delimiter `/` or without, after `after`, at most `limit`.
#[derive(Debug)]
pub struct ListQuery {
    pub prefix: String,
    pub delimiter: Delimiter,
    pub after: Option<Position>,
    pub limit: usize,
}

/// One page of a list.
#[derive(Debug, Default)]
pub struct Page {
    pub files: Vec<Metadata>,
    pub folders: Vec<String>,
    /// Where the next page starts (the last name passed, answered or
    /// not); `None` only when nothing follows.
    pub next: Option<Position>,
}

words! {
    /// Why something on the way to a key cannot be reached.
    Unreachable {
        /// The key, or a folder on its way, is a symbolic link.
        Link => "link",
        /// The key is something other than a regular file.
        NotAFile => "not-a-file",
        /// A folder on its way is on another file system than the Resource's.
        OtherFilesystem => "other-filesystem",
    }
}

/// How an operation failed after it was allowed and its key taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    /// A body, or a file to get, is larger than [`FILE_BYTES`].
    #[error("a body or a file is larger than the most a file may be")]
    Bytes,
    /// The operation did not end within its time.
    #[error("the operation did not end within its time")]
    Time,
    /// A put's body failed before its end: a stream of the code's own
    /// errored, or the request's body failed while the put read it (past
    /// its bound, no byte for 10 seconds, the client gone).
    #[error("a put's body failed before its end")]
    BodyFailed,
    /// A put where a file is a folder of the key, or a folder is the key.
    #[error("a file is a folder of the key, or a folder is the key")]
    KeyConflict,
    #[error("the key is not reachable ({})", .0.word())]
    NotReachable(Unreachable),
    /// The disk or the quota is full.
    #[error("the disk or the quota is full")]
    Full,
    /// The place of files cannot be used now, any other error of it, or no
    /// room for the operation now.
    #[error("the place of files cannot be used now")]
    Unavailable,
    /// Given up: its request ended or its Application was disabled. Looked
    /// at before a put's landing step, and by the put's own body loop, and
    /// answered by a put whose body's source went away without a word
    /// (`BodyMessage::Gone`, or its channel closed before its end); a
    /// put given up while its last system calls run (the rename, the
    /// `fsync`s) may have landed, whole, as one past its time may.
    #[error("the operation was given up")]
    Stopped,
}

/// The bound of one operation: its deadline, and whether the host gave it
/// up. A backend looks at it before it changes anything, and a put once
/// more before it lands, so that an operation answered `limit: time` (or
/// stopped by a disable) changes nothing it had not changed then. A system
/// call under way is not stopped.
#[derive(Clone, Debug)]
pub struct Until {
    at: std::time::Instant,
    given_up: Arc<AtomicBool>,
}

impl Until {
    pub fn new(at: std::time::Instant) -> Self {
        Self {
            at,
            given_up: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Whether the operation is past its time or given up.
    pub fn over(&self) -> bool {
        self.given_up.load(Ordering::SeqCst) || std::time::Instant::now() >= self.at
    }

    /// The host has stopped waiting for it.
    pub fn give_up(&self) {
        self.given_up.store(true, Ordering::SeqCst);
    }

    /// The deadline, for the host's wait.
    pub fn deadline(&self) -> std::time::Instant {
        self.at
    }
}

/// What a backend's operation answers.
pub type Op<'a, T> = Pin<Box<dyn Future<Output = Result<T, Failure>> + Send + 'a>>;

/// A place of files: the five operations every backend keeps (ADR 0019,
/// "One interface, five operations, flat keys"). Keys are checked by the
/// host before they reach a backend; a backend answers only what the
/// table of failures says, and nothing of where it keeps the files.
///
/// A body crosses as chunks, never whole: a put's [`Source`] arrives as it
/// is read and the file lands only when it has ended cleanly; a get
/// answers an [`Opened`] whose [`Reader`] gives the file's bytes to the
/// host a chunk at a time. Nothing in the trait names a directory, so an
/// S3 backend keeps it (a put of unknown length a multipart upload, a
/// get a response body).
pub trait Backend: Send + Sync {
    /// The file's metadata, or `None` when no file has the key. `application`
    /// is whose operation it is: its file jobs count against its share.
    fn head<'a>(
        &'a self,
        key: Key,
        until: Until,
        application: &'a ApplicationName,
    ) -> Op<'a, Option<Metadata>>;

    /// The file opened — its metadata and a [`Reader`] of the bytes asked
    /// for (`reading`'s range, or all of them), the file as it was when it
    /// was opened — or `None`. The conditions and the range are decided
    /// against the file found ([`Reading::decide`]): a read that is not to
    /// be served opens nothing for reading ([`Got::NotServed`],
    /// [`Got::NotSatisfiable`]). A file larger than [`FILE_BYTES`] is not
    /// opened ([`Failure::Bytes`]); its `head` still answers.
    fn get<'a>(
        &'a self,
        key: Key,
        reading: Reading,
        until: Until,
        application: &'a ApplicationName,
    ) -> Op<'a, Option<Got>>;

    /// Creates the file or replaces it whole, atomically; `content_type`
    /// kept when given. The body is written to the staging file as it
    /// arrives; the file lands — fsync, rename, folders — only when the
    /// body has ended cleanly, and answers the metadata of the file as
    /// written.
    ///
    /// A put is part of its request and ends with it: `given_up` is the
    /// request's end, and a put that sees it fired ends its body itself —
    /// staging removed, nothing landed — so the caller never has to drop
    /// a put mid-flight (a write already on a file thread ends, the
    /// landing in flight may land whole, a landing not started is not
    /// taken). One write and the landing each have
    /// [`OPERATION_TIME`] of their own, and a source that stalls is
    /// bounded by `given_up`, not by a time of its own.
    fn put<'a>(
        &'a self,
        key: Key,
        body: Source,
        content_type: Option<String>,
        given_up: GivenUp,
        application: &'a ApplicationName,
    ) -> Op<'a, Metadata>;

    /// Removes the file if there is one, and every folder it leaves empty.
    fn delete<'a>(&'a self, key: Key, until: Until, application: &'a ApplicationName)
    -> Op<'a, ()>;

    /// A page of the keys beginning with the query's prefix, in the byte
    /// order of their UTF-8.
    fn list<'a>(
        &'a self,
        query: ListQuery,
        until: Until,
        application: &'a ApplicationName,
    ) -> Op<'a, Page>;
}

/// A put's body, as a backend takes it: the bytes in hand (a string as
/// UTF-8), or chunks as they arrive — the request's own body, another
/// file's, or a stream the code pumps — with the body's length when it
/// is known before it is read.
#[derive(Debug)]
pub enum Source {
    Whole(Bytes),
    Stream {
        chunks: mpsc::Receiver<BodyMessage>,
        length: Option<u64>,
    },
}

/// What ends a put when its request does: fires once, stays fired (the
/// request's end, from the backend's point of view; a disable ends the
/// request too). See [`Backend::put`].
pub type GivenUp = watch::Receiver<bool>;

/// Whether `text` can be a content type given to a put: 1 to 255 bytes of
/// printable ASCII (U+0020 to U+007E) holding a `/`.
pub fn is_content_type(text: &str) -> bool {
    (1..=CONTENT_TYPE_BYTES).contains(&text.len())
        && text.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && text.contains('/')
}

/// One row of the table of content types: the extension, what Storage says
/// of a file with it and no content type kept (`OCTET_STREAM` where Storage
/// has no row for it), and what a static file of a Version is served with
/// (blackbox/CONTRACT.md, "Storage: Keys" and "Static files: A file's
/// answer"). The one table of both: a text type says `charset=utf-8` when
/// a static file is served, and only some of them when Storage names one.
struct TypeRow {
    extension: &'static str,
    storage: &'static str,
    served: &'static str,
}

const fn row(extension: &'static str, storage: &'static str, served: &'static str) -> TypeRow {
    TypeRow {
        extension,
        storage,
        served,
    }
}

/// A row Storage has not had: Storage says `OCTET_STREAM`, as it did.
const fn served_only(extension: &'static str, served: &'static str) -> TypeRow {
    row(extension, OCTET_STREAM, served)
}

/// A row both say the same of.
const fn both(extension: &'static str, text: &'static str) -> TypeRow {
    row(extension, text, text)
}

const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

/// The media type of a page, written once.
macro_rules! html_media {
    () => {
        "text/html"
    };
}

/// The media type of a page, as an `Accept` names it.
pub const HTML_MEDIA: &str = html_media!();

/// What a page is served with, and what Storage says of one.
const HTML: &str = concat!(html_media!(), "; charset=utf-8");

const TYPES: &[TypeRow] = &[
    both("txt", "text/plain; charset=utf-8"),
    both("html", HTML),
    both("htm", HTML),
    row("css", "text/css", "text/css; charset=utf-8"),
    row("js", "text/javascript", "text/javascript; charset=utf-8"),
    served_only("mjs", "text/javascript; charset=utf-8"),
    both("json", "application/json"),
    served_only("map", "application/json"),
    served_only("webmanifest", "application/manifest+json"),
    row("csv", "text/csv", "text/csv; charset=utf-8"),
    row("md", "text/markdown", "text/markdown; charset=utf-8"),
    both("xml", "application/xml"),
    served_only("wasm", "application/wasm"),
    both("pdf", "application/pdf"),
    both("png", "image/png"),
    both("jpg", "image/jpeg"),
    both("jpeg", "image/jpeg"),
    both("gif", "image/gif"),
    both("webp", "image/webp"),
    served_only("avif", "image/avif"),
    both("svg", "image/svg+xml"),
    served_only("ico", "image/x-icon"),
    served_only("mp3", "audio/mpeg"),
    served_only("m4a", "audio/mp4"),
    served_only("wav", "audio/wav"),
    served_only("ogg", "audio/ogg"),
    served_only("mp4", "video/mp4"),
    served_only("webm", "video/webm"),
    served_only("woff", "font/woff"),
    served_only("woff2", "font/woff2"),
    served_only("ttf", "font/ttf"),
    served_only("otf", "font/otf"),
    both("zip", "application/zip"),
    both("docx", DOCX),
    both("xlsx", XLSX),
    both("pptx", PPTX),
];

/// The row of a key's last extension, in any letter case.
fn type_row(key: &str) -> Option<&'static TypeRow> {
    let name = key.rsplit('/').next().unwrap_or(key);
    let (_, extension) = name.rsplit_once('.')?;
    let extension = extension.to_ascii_lowercase();
    TYPES.iter().find(|row| row.extension == extension)
}

/// The content type of a file without one kept: by its key's last
/// extension, in any letter case; [`OCTET_STREAM`] for any other.
pub fn content_type_of(key: &str) -> &'static str {
    type_row(key).map_or(OCTET_STREAM, |row| row.storage)
}

/// The content type a static file of a Version is served with, by its
/// path's last extension, in any letter case; [`OCTET_STREAM`] for any
/// other (blackbox/CONTRACT.md, "Static files: A file's answer").
pub fn served_type_of(path: &str) -> &'static str {
    type_row(path).map_or(OCTET_STREAM, |row| row.served)
}

/// The extended attribute a file's content type is kept in.
pub const CONTENT_TYPE_ATTRIBUTE: &str = "user.vibe.content-type";

/// A Storage Resource's location as the platform database keeps it, in the
/// column of a database's connection. Never printed: its `Debug` shows
/// nothing, and no answer, log record or error holds it.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "backend", rename_all = "lowercase")]
pub enum Location {
    Directory { directory: String },
}

impl std::fmt::Debug for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Location(<hidden>)")
    }
}

/// What the program needs to reach Storage Resources: the file threads,
/// the program's places for bodies open at once, the key of cursors, and
/// the storage root (when `--storage-root` was given). One for the program.
pub struct Storage {
    pub files: Arc<Files>,
    pub open: Arc<Open>,
    pub cursors: cursor::Sealer,
    pub root: Option<Arc<Root>>,
    pub(crate) private_root: Arc<PrivateRoot>,
}

/// The number of lower-case hex digits in the installation identity a
/// private Storage root marker records.
pub(crate) const PRIVATE_INSTALLATION_HEX: usize = 64;

/// The number of lower-case hex digits in a private Storage binding
/// identifier.
pub(crate) const PRIVATE_BINDING_HEX: usize = 32;

fn is_lower_hex(text: &str, digits: usize) -> bool {
    text.len() == digits
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The installation's durable identity for binding its private Storage
/// root (ADR 0052): HMAC-SHA256 under the durable storage cursor key, as
/// 64 lower-case hex digits. It names the installation rather than a
/// path, device or inode, so a restored copy matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrivateInstallationId(String);

impl PrivateInstallationId {
    pub(crate) fn of_tag(tag: &[u8]) -> Self {
        Self(crate::hex::encode(tag))
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        is_lower_hex(text, PRIVATE_INSTALLATION_HEX).then(|| Self(text.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// One private Storage root binding's durable identifier (ADR 0052): 32
/// lower-case hex digits drawn once at the first binding and kept in the
/// one-row `private_storage_root` table and the root's marker, never a
/// path, device or inode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrivateBindingId(String);

impl PrivateBindingId {
    pub(crate) fn fresh() -> Result<Self, crate::random::NoRandomness> {
        crate::random::hex::<16>().map(Self)
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        is_lower_hex(text, PRIVATE_BINDING_HEX).then(|| Self(text.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// The configured private Storage root bound to this installation (ADR
/// 0052). The one row in `private_storage_root` carries a durable
/// per-binding identifier, and a portable marker inside the root's
/// reserved private subtree records both the installation's durable
/// identity (derived from the storage cursor key) and that binding
/// identifier explicitly, rather than a path, device or inode, so a
/// restored copy matches and a missing or substituted root does not.
/// Binding is lazy: first-binding attempts take one narrow nonblocking
/// transaction advisory reservation before observing or publishing a
/// candidate; the holder publishes a missing marker or adopts one valid
/// for this installation, then records its identifier in the one row.
/// Once that row exists only a root whose existing marker matches both
/// values is used, and no marker is newly published.
pub struct PrivateRoot {
    database: Arc<PlatformDatabase>,
    root: Option<Arc<Root>>,
    files: Arc<Files>,
    installation: PrivateInstallationId,
}

impl std::fmt::Debug for PrivateRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivateRoot(<hidden>)")
    }
}

/// The dedicated transaction advisory lock key reserving a first private
/// Storage binding: "vmprivbd". It is distinct from every other advisory
/// lock key in the program, and a bound row needs no reservation.
const PRIVATE_BINDING_LOCK: i64 = 0x766d_7072_6976_6264;

async fn reserve_first_binding(db: &impl Prepared) -> Result<bool, DbError> {
    let row = db
        .query_one(
            "SELECT pg_try_advisory_xact_lock($1) AS reserved",
            &[&PRIVATE_BINDING_LOCK],
        )
        .await
        .map_err(DbError::from)?;
    column(&row, "reserved")
}

async fn recorded_binding(db: &impl Prepared) -> Result<Option<PrivateBindingId>, DbError> {
    let Some(row) = db
        .query_opt("SELECT binding_id FROM private_storage_root LIMIT 1", &[])
        .await
        .map_err(DbError::from)?
    else {
        return Ok(None);
    };
    let text: String = column(&row, "binding_id")?;
    PrivateBindingId::parse(&text)
        .map(Some)
        .ok_or_else(|| DbError::unexpected("a private Storage binding identifier"))
}

async fn record_binding(
    db: &impl Prepared,
    id: &PrivateBindingId,
) -> Result<Option<PrivateBindingId>, DbError> {
    let row = db
        .query_opt(
            "INSERT INTO private_storage_root (one, binding_id) VALUES (true, $1)
             ON CONFLICT (one) DO NOTHING RETURNING binding_id",
            &[&id.as_str()],
        )
        .await
        .map_err(DbError::from)?;
    if let Some(row) = row {
        let text: String = column(&row, "binding_id")?;
        if let Some(parsed) = PrivateBindingId::parse(&text)
            && parsed == *id
        {
            return Ok(Some(parsed));
        }
    }
    recorded_binding(db).await
}

impl PrivateRoot {
    pub(crate) fn new(
        database: Arc<PlatformDatabase>,
        root: Option<Arc<Root>>,
        files: Arc<Files>,
        cursors: &cursor::Sealer,
    ) -> Self {
        Self {
            database,
            root,
            files,
            installation: cursors.private_storage_identity(),
        }
    }

    /// The opened and verified private base for one private Storage
    /// operation, or `None` when the configured root cannot be used now;
    /// the base's descriptors stay pinned for the whole operation. An
    /// existing binding row needs no reservation and verifies its marker
    /// directly. With no row, a transaction takes the narrow nonblocking
    /// first-binding advisory reservation before any marker or file work:
    /// if another holder has it, or a missing marker cannot be published,
    /// or the candidate insert is not confirmed with that same identifier,
    /// nothing is written and `None` is returned. The pinned base is
    /// returned only after the confirming transaction commits.
    pub(crate) async fn ready_for_operation(
        &self,
        application: &ApplicationName,
    ) -> Option<Arc<directory::PrivateBase>> {
        let root = self.root.as_ref()?;
        let recorded = self
            .database
            .pool()
            .run(async |client| recorded_binding(client).await)
            .await
            .ok()?;
        if let Some(binding) = recorded {
            return root
                .open_bound_base(&self.files, &self.installation, &binding, Some(application))
                .await;
        }
        self.database
            .pool()
            .run(async |client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                if !reserve_first_binding(&transaction).await? {
                    transaction.rollback().await.map_err(DbError::from)?;
                    return Ok(None);
                }
                if let Some(binding) = recorded_binding(&transaction).await? {
                    let base = root
                        .open_bound_base(
                            &self.files,
                            &self.installation,
                            &binding,
                            Some(application),
                        )
                        .await;
                    transaction.commit().await.map_err(DbError::from)?;
                    return Ok(base);
                }
                let Some(bound) = root
                    .bind_for_use(&self.files, &self.installation, application)
                    .await
                else {
                    transaction.rollback().await.map_err(DbError::from)?;
                    return Ok(None);
                };
                let recorded = record_binding(&transaction, &bound.binding).await?;
                if recorded.as_ref() != Some(&bound.binding) {
                    transaction.rollback().await.map_err(DbError::from)?;
                    return Ok(None);
                }
                transaction.commit().await.map_err(DbError::from)?;
                Ok(Some(bound.base))
            })
            .await
            .ok()
            .flatten()
    }

    /// Whether expiry cleanup has removed this Application's private
    /// files from a usable root whose marker matches the recorded
    /// binding (or first bound a pre-marker usable root). A bound root
    /// needs no reservation and never releases when missing, unreadable
    /// or carrying a different marker. With no row and a root, cleanup
    /// takes the narrow nonblocking first-binding advisory reservation
    /// before any marker or file work; if another holder has it, cleanup
    /// changes nothing, keeps the Application claimed and retries. The
    /// holder re-reads the row, then publishes or adopts a candidate,
    /// records it while this transaction holds the reservation, and
    /// leaves removal to the next turn bound to the recorded identifier.
    /// Only a root whose marker matches that binding removes files or
    /// releases the name, so a competing binding or a changed root keeps
    /// the Application claimed. An installation with no binding and no
    /// usable root may proceed.
    pub(crate) async fn remove_for_expiry(
        &self,
        transaction: &Transaction<'_>,
        application: &ApplicationName,
        id: i64,
    ) -> Result<bool, DbError> {
        let recorded = recorded_binding(transaction).await?;
        let Some(root) = self.root.as_ref() else {
            return Ok(recorded.is_none());
        };
        if let Some(binding) = recorded {
            return Ok(root
                .remove_bound_private(&self.files, &self.installation, &binding, application, id)
                .await);
        }
        if !reserve_first_binding(transaction).await? {
            return Ok(false);
        }
        if let Some(binding) = recorded_binding(transaction).await? {
            return Ok(root
                .remove_bound_private(&self.files, &self.installation, &binding, application, id)
                .await);
        }
        match root.bind_for_cleanup(&self.files, &self.installation).await {
            directory::CleanupBinding::Unused | directory::CleanupBinding::Missing => Ok(true),
            directory::CleanupBinding::Refused => Ok(false),
            directory::CleanupBinding::Bound(binding) => {
                let recorded = record_binding(transaction, &binding).await?;
                if recorded.as_ref() != Some(&binding) {
                    return Ok(false);
                }
                // The binding is confirmed; cleanup commits it now and
                // removes files on the next bound turn.
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_etag_is_32_lowercase_hex_characters_of_the_four_numbers() {
        let tag = etag_of(7, 1_700_000_000, 5, 1234);
        assert_eq!(tag.len(), ETAG_CHARACTERS);
        assert!(
            tag.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(tag, etag_of(7, 1_700_000_000, 5, 1234));
        // Each of the four changes it.
        for other in [
            etag_of(8, 1_700_000_000, 5, 1234),
            etag_of(7, 1_700_000_001, 5, 1234),
            etag_of(7, 1_700_000_000, 6, 1234),
            etag_of(7, 1_700_000_000, 5, 1235),
        ] {
            assert_ne!(tag, other);
        }
        // The first 16 bytes of the SHA-256 of 28 bytes, big-endian, in
        // order: the same text as hashing them by hand.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&7_u64.to_be_bytes());
        bytes.extend_from_slice(&1_700_000_000_i64.to_be_bytes());
        bytes.extend_from_slice(&5_u32.to_be_bytes());
        bytes.extend_from_slice(&1234_u64.to_be_bytes());
        assert_eq!(bytes.len(), 28);
        assert_eq!(
            tag,
            crate::hex::sha256(&bytes).get(..32).unwrap_or_default()
        );
    }
}
