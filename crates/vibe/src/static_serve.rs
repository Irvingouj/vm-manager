//! Static files, answered by `vibe serve` (blackbox/CONTRACT.md, "Static
//! files: Serving"): a request's answer for a file of the serving Version,
//! its head decided by `crate::static_site` and its body read from the
//! platform database a piece at a time.
//!
//! The body is sent as it is read, through the machinery of a body the host
//! feeds (`crate::sent`): a task of the answer's own reads the pieces the
//! range touches, one short statement each (the connection is the pool's
//! between two pieces, each statement within the pool's time), and hands the
//! bytes to a bounded queue in chunks of at most 64 KiB; the queue's `Full`
//! makes the reader wait, so the program holds at most a piece (256 KiB) and
//! the queue's four chunks of one file at a time, whatever its size. The task
//! ends when its body is dropped (the answer sent, the client gone, the
//! connection cut, the Application disabled).

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;

use crate::boundary::BodyMessage;
use crate::http_read::Span;
use crate::registry::{ApplicationName, PIECE_BYTES, Registry};
use crate::static_site::{Digest, File, Listed, Matched, NotFound, Site, Wants};
use crate::task::OwnedTask;

/// The most a chunk of the body holds: 64 KiB, as every body the host feeds.
const CHUNK_BYTES: usize = 64 * 1024;

/// Chunks of a file waiting for the connection: the bound of the queue, whose
/// being full makes the reader of pieces wait.
const QUEUED_CHUNKS: usize = 4;

/// Said, as the reason of a body that failed, when a piece cannot be read.
const UNREADABLE: &str = "a piece of the file could not be read";

/// A body being read: the queue its chunks come on, and the task that reads
/// them, which the body owns.
#[derive(Debug)]
pub(crate) struct Streaming {
    pub chunks: mpsc::Receiver<BodyMessage>,
    _reader: OwnedTask,
}

/// The body of `file` for `span`.
pub(crate) fn body(
    registry: Arc<Registry>,
    application: ApplicationName,
    application_id: i64,
    file: File,
    span: Span,
) -> Streaming {
    let (chunks, queue) = mpsc::channel(QUEUED_CHUNKS);
    let task = OwnedTask::spawn(async move {
        let said = read_pieces(
            &registry,
            &application,
            application_id,
            &file,
            span,
            &chunks,
        )
        .await;
        // A receiver that is gone has nothing more to be told.
        let _sent = chunks.send(said).await;
    });
    Streaming {
        chunks: queue,
        _reader: task,
    }
}

/// Reads the pieces `span` touches and sends the bytes of it; what ends it
/// is the message to send last: the end, or why the body failed.
async fn read_pieces(
    registry: &Registry,
    application: &ApplicationName,
    application_id: i64,
    file: &File,
    span: Span,
    chunks: &mpsc::Sender<BodyMessage>,
) -> BodyMessage {
    let piece_bytes = u64::try_from(PIECE_BYTES).unwrap_or(u64::MAX);
    let end = span.offset.saturating_add(span.length);
    let mut at = span.offset;
    while at < end {
        let index = at / piece_bytes;
        let piece_start = index.saturating_mul(piece_bytes);
        let Ok(number) = i32::try_from(index) else {
            return BodyMessage::Failure(UNREADABLE.to_owned());
        };
        let piece = match registry
            .static_piece(application, application_id, &file.digest, number)
            .await
        {
            Ok(Some(piece)) => piece,
            Ok(None) | Err(_) => return BodyMessage::Failure(UNREADABLE.to_owned()),
        };
        let from = usize::try_from(at.saturating_sub(piece_start)).unwrap_or(usize::MAX);
        let until = usize::try_from(end.saturating_sub(piece_start))
            .unwrap_or(usize::MAX)
            .min(piece.len());
        if from >= until {
            // A piece shorter than the file says: the body is not whole.
            return BodyMessage::Failure(UNREADABLE.to_owned());
        }
        let mut sent = from;
        while sent < until {
            let next = sent.saturating_add(CHUNK_BYTES).min(until);
            let Some(window) = piece.get(sent..next) else {
                return BodyMessage::Failure(UNREADABLE.to_owned());
            };
            // A window of the piece, not a copy of it.
            let chunk: Bytes = piece.slice_ref(window);
            if chunks.send(BodyMessage::Chunk(chunk)).await.is_err() {
                return BodyMessage::Gone;
            }
            sent = next;
        }
        at = piece_start.saturating_add(u64::try_from(until).unwrap_or(u64::MAX));
    }
    BodyMessage::End
}

/// The static folder of the local run, as it is when a request is made
/// (blackbox/CONTRACT.md, "Static files: The local run"): the paths the
/// folder holds with where each is on the disk, matched as an installation
/// matches ([`Site`]), and the bytes of a file read from the disk when they
/// are sent, never held whole. The local run's request carries it as an
/// extension, [`LocalFolder`].
#[derive(Debug)]
pub struct Disk {
    site: Site,
    places: HashMap<String, PathBuf>,
}

/// A file of the folder: its path and where it is on the disk.
#[derive(Clone, Debug)]
pub struct OnDisk {
    pub path: String,
    pub place: PathBuf,
}

/// The file a request names in the folder, by reference.
#[derive(Clone, Copy, Debug)]
pub struct Located<'a> {
    pub path: &'a str,
    pub place: &'a Path,
}

/// What a request of the local run is handed to say which folder is served.
#[derive(Clone, Debug)]
pub struct LocalFolder(pub Arc<Disk>);

impl Disk {
    /// The files `files` (each by its path, with where it is on the disk),
    /// and what a path no file answers does.
    pub fn new(not_found: NotFound, files: impl IntoIterator<Item = OnDisk>) -> Self {
        let places: HashMap<String, PathBuf> = files
            .into_iter()
            .map(|OnDisk { path, place }| (path, place))
            .collect();
        // The match needs the paths only: the facts of the one file matched
        // are read from the disk at the request ([`Disk::describe`]).
        let site = Site::new(
            not_found,
            places.keys().map(|path| Listed {
                path: path.clone(),
                file: File {
                    digest: Digest::of(b""),
                    size: 0,
                },
            }),
        );
        Self { site, places }
    }

    /// The file a request's path names, by its path and where it is.
    #[must_use]
    pub fn find(&self, request_path: &str, wants: Wants) -> Option<Located<'_>> {
        let Matched { path, .. } = self.site.lookup(request_path, wants)?;
        let (path, place) = self.places.get_key_value(path)?;
        Some(Located {
            path: path.as_str(),
            place: place.as_path(),
        })
    }

    /// The digest and size of the file at `place` as it is now, read in
    /// pieces of the body's size.
    pub async fn describe(place: &Path) -> std::io::Result<File> {
        let mut reading = tokio::fs::File::open(place).await?;
        let mut hasher = Sha256::new();
        let mut piece = vec![0u8; CHUNK_BYTES];
        let mut size: u64 = 0;
        loop {
            let read = reading.read(&mut piece).await?;
            let Some(taken) = piece.get(..read).filter(|taken| !taken.is_empty()) else {
                break;
            };
            hasher.update(taken);
            size = size.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        }
        Ok(File {
            digest: Digest::of_hash(&hasher.finalize()),
            size,
        })
    }
}

/// The body of the file at `place` for `span`, read from the disk a chunk at
/// a time: the queue its chunks come on and the task that reads them, which
/// the body owns.
pub(crate) fn disk_body(place: PathBuf, span: Span) -> Streaming {
    let (chunks, queue) = mpsc::channel(QUEUED_CHUNKS);
    let task = OwnedTask::spawn(async move {
        let said = read_disk(&place, span, &chunks).await;
        // A receiver that is gone has nothing more to be told.
        let _sent = chunks.send(said).await;
    });
    Streaming {
        chunks: queue,
        _reader: task,
    }
}

async fn read_disk(place: &Path, span: Span, chunks: &mpsc::Sender<BodyMessage>) -> BodyMessage {
    let Ok(mut reading) = tokio::fs::File::open(place).await else {
        return BodyMessage::Failure(UNREADABLE.to_owned());
    };
    if reading.seek(SeekFrom::Start(span.offset)).await.is_err() {
        return BodyMessage::Failure(UNREADABLE.to_owned());
    }
    let mut left = span.length;
    while left > 0 {
        let want = usize::try_from(left).unwrap_or(usize::MAX).min(CHUNK_BYTES);
        let mut chunk = vec![0u8; want];
        let Ok(read) = reading.read(&mut chunk).await else {
            return BodyMessage::Failure(UNREADABLE.to_owned());
        };
        if read == 0 {
            // The file became shorter than it was: the body is not whole.
            return BodyMessage::Failure(UNREADABLE.to_owned());
        }
        chunk.truncate(read);
        if chunks
            .send(BodyMessage::Chunk(Bytes::from(chunk)))
            .await
            .is_err()
        {
            return BodyMessage::Gone;
        }
        left = left.saturating_sub(u64::try_from(read).unwrap_or(u64::MAX));
    }
    BodyMessage::End
}
