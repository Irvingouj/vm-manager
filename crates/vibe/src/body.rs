//! Reading a request body within a byte bound and a time bound.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::body::Body;

/// The largest form body the Dashboard and tool sign-in read.
pub const MAX_FORM_BYTES: usize = 4096;

/// Application requests under `vibe serve` and in the local run: 5 GiB
/// and 64 KiB (5,368,774,656 bytes); exactly that is taken.
pub const MAX_REQUEST_BODY_BYTES: usize = 5 * 1024 * 1024 * 1024 + 64 * 1024;

/// Why a bounded body could not be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ReadFailure {
    #[error("the body is larger than the bound")]
    TooLarge,
    #[error("the body was not read within its time")]
    TimedOut,
    #[error("the body could not be read")]
    Unreadable,
}

/// Reads `body` up to `limit` bytes and within `timeout`.
pub async fn read<B>(body: B, limit: usize, timeout: Duration) -> Result<Bytes, ReadFailure>
where
    B: Body<Data = Bytes> + Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let read = Limited::new(body, limit).collect();
    match tokio::time::timeout(timeout, read).await {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(error)) => {
            if error.downcast_ref::<LengthLimitError>().is_some() {
                Err(ReadFailure::TooLarge)
            } else {
                Err(ReadFailure::Unreadable)
            }
        }
        Err(_) => Err(ReadFailure::TimedOut),
    }
}

/// A body read in chunks as they arrive, to a byte bound and with a time
/// bound on each wait for a chunk (not on the body: a body that keeps coming
/// may take as long as it takes). Made for a file that is stored as it is
/// received and must not be held whole (blackbox/CONTRACT.md, "Static
/// files: On the platform's API": 25 MiB, and 30 seconds to go without a
/// byte); [`read`] is the one reader of a body held whole.
pub struct Chunks<B> {
    body: B,
    limit: u64,
    stalled_after: Duration,
    read: u64,
}

impl<B> Chunks<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    /// Chunks of `body`, at most `limit` bytes in all, each waited for at
    /// most `stalled_after`.
    pub fn new(body: B, limit: u64, stalled_after: Duration) -> Self {
        Self {
            body,
            limit,
            stalled_after,
            read: 0,
        }
    }

    /// The next chunk of the body, `None` at its clean end. A body that
    /// goes past the bound is [`ReadFailure::TooLarge`]; one whose next
    /// chunk does not come in time is [`ReadFailure::TimedOut`]; one that
    /// ends with an error (the connection cut) is [`ReadFailure::Unreadable`].
    pub async fn next(&mut self) -> Result<Option<Bytes>, ReadFailure> {
        loop {
            let frame = match tokio::time::timeout(self.stalled_after, self.body.frame()).await {
                Err(_) => return Err(ReadFailure::TimedOut),
                Ok(None) => return Ok(None),
                Ok(Some(Err(_))) => return Err(ReadFailure::Unreadable),
                Ok(Some(Ok(frame))) => frame,
            };
            // A frame of trailers holds no data: wait for the next one.
            let Ok(data) = frame.into_data() else {
                continue;
            };
            let length = u64::try_from(data.len()).unwrap_or(u64::MAX);
            self.read = self.read.saturating_add(length);
            if self.read > self.limit {
                return Err(ReadFailure::TooLarge);
            }
            if !data.is_empty() {
                return Ok(Some(data));
            }
        }
    }
}
