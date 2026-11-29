//! Reading a request body within a byte bound and a time bound.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::body::Body;

/// The largest form body the Dashboard and tool sign-in read.
pub const MAX_FORM_BYTES: usize = 4096;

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
