//! Each request stream hands its response sender to the handler owner.
//!
//! ```
//! fn receive(mut sender: h2::server::SendResponse<bytes::Bytes>) {
//!     let mut handlers = vibe_protocol::wire::Handlers::requests();
//!     handlers.accept(sender, |_sender| async {});
//! }
//! ```
//!
//! A caller cannot bypass admission by spawning directly on the task set.
//!
//! ```compile_fail,E0616
//! fn receive(mut sender: h2::server::SendResponse<bytes::Bytes>) {
//!     let mut handlers = vibe_protocol::wire::Handlers::requests();
//!     handlers.tasks.spawn(async {});
//! }
//! ```
//!
//! The bounded wire format shared by the program and the engine process.
//!
//! Each channel is an HTTP/2 connection and each exchange one stream of it.
//! A message is `[u32 length of the head][the head][the bytes]`: the head is
//! a small typed JSON message ([`Frame`]) that says, among its fields, how
//! many bytes follow it; the bytes (a body's piece, a Version's code, a
//! call's arguments, an answer's body) are written as they are, never as JSON
//! text (ADR 0024, "A body never crosses whole"). A message is sent in DATA
//! frames of at most [`DATA_PIECE`] bytes, and the last of them ends the
//! stream when the message is the last of its exchange.
//!
//! An exchange is done in one way on each side: the asker with [`ask`] (or
//! [`open`], [`Sink::put`] and [`answer`] where its question is long), the
//! answerer with [`read_end`] and [`respond`] (or [`begin`] and
//! [`Sink::put`] where its answer is long). The answer may come before the
//! question has ended, rightly (a refusal, a call whose body is not wanted):
//! a write that fails because the stream is no longer open is therefore not
//! a failure of the channel. The asker stops writing and reads the answer,
//! and what the answer says decides.

use std::borrow::Cow;
use std::future::poll_fn;
use std::time::Duration;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use h2::client::{ResponseFuture, SendRequest};
use h2::server::SendResponse;
use h2::{RecvStream, SendStream};
use hyper::{Request, Response, StatusCode, Version};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

use crate::application_name::ApplicationName;
use crate::boundary::{
    BodyDescription, BodyHandoff, BodyMessage, CallAnswer, CallHead, EngineAnswer,
    EngineAnswerBody, EngineEnd, EngineMessage, EngineRequest, HeaderText, LoadError, RequestBody,
    RequestHead, VersionKey,
};

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_CONTROL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_BODY_CHUNK: usize = 64 * 1024;
pub const MAX_BODIES_PER_CALL: usize = 16;
pub const MAX_INLINE_BODY: usize = 64 * 1024 * 1024;

/// How long after its limit a request's events are still read, for the engine
/// process to say how it ended. Said once, for both sides: the program waits
/// for a request's events until its limit and this much more, and the engine
/// process, told the limit in the request's head, ends the stream of events
/// at the same moment (nothing here is a wait of its own).
pub const LIMIT_GRACE: Duration = Duration::from_secs(2);
/// How long a Version's code is waited for lives in `crate::boundary`
/// ([`VERSION_LOAD_WAIT`]), the module both sides are above: the engine
/// process takes no longer than it to load a Version, and the program asks
/// for no longer than the request that needs the Version has.
pub use crate::boundary::VERSION_LOAD_WAIT;

/// What one stream may have in flight to its reader, on each channel. This is
/// the bound on what one body that nobody reads holds (ADR 0024, "a window per
/// exchange").
pub(crate) const STREAM_WINDOW: u32 = 64 * 1024;
/// What one channel may have in flight to its readers, over all its streams:
/// the largest window HTTP/2 allows (2^31 - 1), so that the streams together
/// cannot use it up and a small message (an answer, a `Go`, a `Handoff`, the
/// end of a request) is never made to wait for another exchange's reader.
///
/// Why this is safe for memory: what a channel holds unread is the sum of its
/// streams' windows that have a reader that is not reading, and only a stream
/// that carries a body can have one (everything else is read as it arrives).
/// On the operations channel those are the bodies of the contract's bounds:
/// at most 128 file bodies and 64 outbound calls an Application (a process is
/// one Application), 192 streams of 64 KiB, 12 MiB. On the requests channel
/// they are the events of the requests in flight in the process (at most
/// [`MAX_ACTIVE_REQUESTS`](super) and, with the process's own threads, a few
/// hundred), 64 KiB each. The window is a ceiling that is never reached, not
/// a buffer: the memory is the streams' windows, not this number. (A window
/// of 1 MiB was used up by sixteen unread bodies of 64 KiB.)
pub(crate) const CONNECTION_WINDOW: u32 = i32::MAX.unsigned_abs();
/// The size of one DATA frame the program and the engine process send: HTTP/2's
/// default largest frame, so that a message goes out in as few frames as the
/// protocol allows (a message is one frame up to this size).
const DATA_PIECE: usize = 16 * 1024;
/// The smallest payload h2 counts as a whole DATA frame (`DEFAULT_DATA_FRAME_OVERHEAD_THRESHOLD`
/// in h2 0.4.21, `proto/mod.rs`): a frame with less costs the connection the
/// difference, until the reader takes it.
const H2_FRAME_OVERHEAD: usize = 256;
/// What h2 allows of the framing overhead of DATA frames received and not yet
/// read, on each channel (`Builder::data_frame_budget`): the largest the
/// window's reasoning below gives, so that it is never what stops a message.
///
/// Why this number: h2 charges a frame of `n < 256` payload bytes `256 - n`
/// when it is received and gives it back when the reader takes it
/// (`counts.rs`, `record_data_frame` / `release_data_frame`; a frame that ends
/// its stream is not charged). A frame holds at least one byte, so a frame
/// costs less than 256 times what it carries, and what is received and not
/// read is at most the connection window: the window shrinks by every byte
/// received and grows only when the reader releases capacity (which
/// `FrameReader` does as it takes a frame). So the charge held at any moment
/// is below 256 times [`CONNECTION_WINDOW`], and a budget of exactly that
/// cannot be used up while flow control holds (the product is 2^39 and
/// more: a `usize` on the 64-bit targets, and a build for a smaller one
/// fails to compile). h2's default (25,600) is used
/// up by a few hundred one-line prints the reader has not taken yet. Empty
/// DATA frames that do not end a stream are counted another way and never
/// given back (`MAX_RECV_EMPTY_DATA_FRAMES`, 100 over the connection's life):
/// nothing here sends one.
pub(crate) const DATA_FRAME_BUDGET: usize = H2_FRAME_OVERHEAD * (CONNECTION_WINDOW as usize);

/// How many streams that were opened and then reset by the peer before this
/// end accepted them h2 keeps in its accept queue before it closes the
/// connection (`too_many_resets`; its default is 20). An engine process whose
/// request ends drops every call it still has open at once, and the accepting
/// end may not have taken them yet: 300 calls of one request are enough to pass
/// the default. The peer is the platform's own engine process, so this is a
/// bound on memory (a stream waiting in the queue is a few hundred bytes) and
/// not a defence: four times the streams a channel allows at once.
const PENDING_ACCEPT_RESETS: usize = 4096;

/// How many streams the program may have open on the requests channel at
/// once: one for each request in flight in an engine process (at most 1,024:
/// `MAX_ACTIVE_REQUESTS`) and as many again for what is asked of the process
/// while they are, so that the end of a request is never made to wait for
/// another's (chosen by the agent).
const REQUEST_STREAMS: u32 = 2 * 1024;

/// The most streams the operations channel allows, whatever the process's
/// threads (chosen by the agent: a stream waiting is a few hundred bytes, and
/// this is a bound on memory, not a defence).
const MOST_OPERATION_STREAMS: u32 = 1 << 20;

/// How many streams the engine process may have open on the operations
/// channel at once. A call is an exchange, and it holds its stream until it is
/// answered: the contract counts every call of a request until it is
/// answered, those the program refuses at once included (a refusal, an
/// operation it does not know), because no call is answered at the moment it
/// is made (blackbox/CONTRACT.md, "A host call's arguments are bounded"). A
/// request may therefore have [`REQUEST_CALLS`](crate::boundary::REQUEST_CALLS)
/// calls open, and the number below is room for twice that for each request
/// the process runs at once: the other half is for the questions that are not
/// calls (a body asked for, a cancel, the end of the puts), which are small
/// and answered at once, so that none of them is made to wait for a stream.
fn operation_streams(config: &EngineConfig) -> u32 {
    let requests = config.threads.saturating_mul(config.requests_per_thread);
    let streams = requests
        .saturating_mul(2)
        .saturating_mul(usize::try_from(crate::boundary::REQUEST_CALLS).unwrap_or(usize::MAX));
    u32::try_from(streams)
        .unwrap_or(u32::MAX)
        .clamp(REQUEST_STREAMS, MOST_OPERATION_STREAMS)
}

/// A stream reset frees the HTTP/2 place immediately. Its handler keeps
/// a place here until it finishes, including any cleanup after the reset.
pub struct Handlers {
    tasks: JoinSet<()>,
    limit: usize,
}

impl Handlers {
    pub fn requests() -> Self {
        Self::new(REQUEST_STREAMS)
    }

    pub fn operations(config: &EngineConfig) -> Self {
        Self::new(operation_streams(config))
    }

    fn new(limit: u32) -> Self {
        Self {
            tasks: JoinSet::new(),
            limit: usize::try_from(limit).unwrap_or(usize::MAX),
        }
    }

    /// Never wait for capacity here. Pending work may need the same
    /// connection driven before it can finish.
    pub fn accept<F>(
        &mut self,
        mut sender: SendResponse<Bytes>,
        make: impl FnOnce(SendResponse<Bytes>) -> F,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        if self.tasks.len() >= self.limit {
            while self.tasks.try_join_next().is_some() {}
            if self.tasks.len() >= self.limit {
                let _sent = send_status(&mut sender, StatusCode::SERVICE_UNAVAILABLE);
                return;
            }
        }
        self.tasks.spawn(make(sender));
    }

    /// Reap one completed handler alongside accepting the next stream.
    /// No tasks disables this branch of the caller's select.
    pub async fn reap(&mut self) -> Option<()> {
        self.tasks.join_next().await.map(|_| ())
    }

    pub async fn shutdown(mut self) {
        self.tasks.shutdown().await;
    }
}

/// The program's end of the requests channel, and the engine process's end of
/// the operations channel. The streams of both are opened by their own side:
/// what the other end may open (pushes) is nothing.
pub fn client_builder() -> h2::client::Builder {
    let mut builder = h2::client::Builder::new();
    builder
        .initial_window_size(STREAM_WINDOW)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .data_frame_budget(DATA_FRAME_BUDGET);
    builder
}

/// The engine process's end of the requests channel.
pub fn requests_server_builder() -> h2::server::Builder {
    server_builder(REQUEST_STREAMS)
}

/// The program's end of the operations channel.
pub fn operations_server_builder(config: &EngineConfig) -> h2::server::Builder {
    server_builder(operation_streams(config))
}

fn server_builder(streams: u32) -> h2::server::Builder {
    let mut builder = h2::server::Builder::new();
    builder
        .max_concurrent_streams(streams)
        .initial_window_size(STREAM_WINDOW)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .data_frame_budget(DATA_FRAME_BUDGET)
        .max_pending_accept_reset_streams(PENDING_ACCEPT_RESETS);
    builder
}

/// Why a message did not cross a channel.
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("timed out")]
    TimedOut,
    #[error("{0}")]
    Channel(#[from] h2::Error),
    #[error("the stream ended in a partial message")]
    Partial,
    #[error("a message passed its size bound")]
    PastBound,
    #[error("a message is malformed")]
    Malformed,
    #[error("a message could not be encoded: {0}")]
    Encode(#[source] serde_json::Error),
    #[error("the stream ended before its message")]
    NoMessage,
    #[error("the stream has more than its one message")]
    ExtraMessage,
}

/// An exchange that did not come to its end. Its text says the channel once:
/// [`WireError`]'s own never does.
#[derive(Debug, thiserror::Error)]
pub enum ExchangeError {
    #[error("the channel timed out")]
    TimedOut,
    #[error("the channel failed: {0}")]
    Wire(WireError),
    #[error("there is no channel to the engine process")]
    NoChannel,
    #[error("the other end refused: {0}")]
    Refused(StatusCode),
    #[error("the other end's reply was malformed")]
    Malformed,
}

/// A Version's code could not be loaded because its exchange failed: what
/// the program answers the request with.
impl From<ExchangeError> for LoadError {
    fn from(error: ExchangeError) -> Self {
        match error {
            ExchangeError::TimedOut => Self::TimedOut,
            ExchangeError::Wire(error) => Self::ChannelFailed(error.to_string()),
            ExchangeError::NoChannel => Self::ChannelFailed(ExchangeError::NoChannel.to_string()),
            ExchangeError::Refused(status) => Self::Refused(status.as_u16()),
            ExchangeError::Malformed => Self::Malformed,
        }
    }
}

impl From<WireError> for ExchangeError {
    fn from(error: WireError) -> Self {
        match error {
            WireError::TimedOut => Self::TimedOut,
            other => Self::Wire(other),
        }
    }
}

impl From<h2::Error> for ExchangeError {
    fn from(error: h2::Error) -> Self {
        Self::Wire(WireError::Channel(error))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineConfig {
    pub application: ApplicationName,
    pub threads: usize,
    pub requests_per_thread: usize,
    pub queue_per_thread: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireRequest {
    pub head: RequestHead,
    pub body: WireRequestBody,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum WireRequestBody {
    None,
    Inline { length: usize },
    ProgramStream(u64),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireBody {
    pub description: BodyDescription,
    pub carries_chunks: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Control {
    Hello {
        version: u16,
    },
    /// The Version's code follows as the message's bytes, UTF-8.
    LoadVersion {
        key: VersionKey,
    },
    Run(WireRequest),
    End {
        request: String,
    },
    /// A call, before its arguments: the engine process asks to send them
    /// (the decision says how large they are) and the program answers
    /// [`Reply::Go`], or answers the call itself.
    Invoke {
        call: CallHead,
        bodies: Vec<WireBody>,
    },
    TakeBody {
        request: String,
        stream: u64,
        /// The time the request has left, as the engine process's clock says.
        remaining: Duration,
    },
    CancelBody {
        request: String,
        stream: u64,
    },
    EndPuts {
        request: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Hello(EngineConfig),
    Handoff {
        index: usize,
        handoff: BodyHandoff,
    },
    /// A call's answer (a JSON value of no fixed shape, the program's) and
    /// what the call did with each body it named.
    Answer(CallAnswer),
    Acknowledged,
    /// The program takes the call: send its arguments.
    Go,
}

/// A body's message as the head says it; a chunk's bytes follow the head.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum BodyHead {
    Chunk,
    End,
    Failure(String),
    Gone,
}

/// A body message taken apart: the head that goes in the frame, and the
/// chunk's bytes that follow it.
pub struct BodyParts {
    pub head: BodyHead,
    pub bytes: Bytes,
}

impl BodyHead {
    /// The head and the bytes of a body message.
    pub fn split(message: BodyMessage) -> BodyParts {
        match message {
            BodyMessage::Chunk(bytes) => BodyParts {
                head: Self::Chunk,
                bytes,
            },
            BodyMessage::End => BodyParts {
                head: Self::End,
                bytes: Bytes::new(),
            },
            BodyMessage::Failure(reason) => BodyParts {
                head: Self::Failure(reason),
                bytes: Bytes::new(),
            },
            BodyMessage::Gone => BodyParts {
                head: Self::Gone,
                bytes: Bytes::new(),
            },
        }
    }

    pub fn join(self, bytes: Bytes) -> Result<BodyMessage, WireError> {
        match self {
            Self::Chunk => Ok(BodyMessage::Chunk(bytes)),
            Self::End if bytes.is_empty() => Ok(BodyMessage::End),
            Self::Failure(reason) if bytes.is_empty() => Ok(BodyMessage::Failure(reason)),
            Self::Gone if bytes.is_empty() => Ok(BodyMessage::Gone),
            Self::End | Self::Failure(_) | Self::Gone => Err(WireError::Malformed),
        }
    }
}

/// What a request's engine says: the engine's messages, an answer's body
/// apart as bytes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    /// A message with no bytes in it.
    Said(EngineMessage),
    /// The request ended with an answer whose whole body, `length` bytes,
    /// follows in pieces ([`Frame::BodyBytes`]), as a request's body made
    /// whole does: a body of `response-size` at its most and the head never
    /// have to fit one message (blackbox/CONTRACT.md, "A response within
    /// `response-size` is served whole").
    AnsweredWhole {
        status: u16,
        headers: Vec<HeaderText>,
        length: usize,
    },
    /// How many host calls the request made while it was in flight, said
    /// just before the message that ends it: the program knows from it that no
    /// more heads of the request are on their way once it has read that many.
    /// Not a message of the engine: the program's side of the exchange reads
    /// it ([`Event::calls`]) and gives it to no one.
    Calls(u64),
}

/// An engine message as it is written: its head, and the body made whole
/// that follows it in pieces (empty for every message but an answer).
pub struct EventParts {
    pub head: Message,
    pub body: Bytes,
}

impl Event {
    pub fn split(message: EngineMessage) -> EventParts {
        match message {
            EngineMessage::Ended(EngineEnd::Answered(EngineAnswer {
                status,
                headers,
                body: EngineAnswerBody::Whole(body),
            })) => EventParts {
                head: Message::bare(Frame::Event(Self::AnsweredWhole {
                    status,
                    headers,
                    length: body.len(),
                })),
                body,
            },
            other => EventParts {
                head: Message::bare(Frame::Event(Self::Said(other))),
                body: Bytes::new(),
            },
        }
    }

    /// The number of calls this says the request made, if it says one.
    pub fn calls(&self) -> Option<u64> {
        match self {
            Self::Calls(calls) => Some(*calls),
            Self::Said(_) | Self::AnsweredWhole { .. } => None,
        }
    }

    /// How many bytes of a body made whole follow this in pieces, if any do.
    pub fn body_length(&self) -> Option<usize> {
        match self {
            Self::AnsweredWhole { length, .. } => Some(*length),
            Self::Said(_) | Self::Calls(_) => None,
        }
    }

    /// The engine's message, with the body [`read_pieces`] read when
    /// [`Event::body_length`] said one follows.
    pub fn join(self, bytes: Bytes) -> Result<EngineMessage, WireError> {
        match self {
            Self::Calls(_) => Err(WireError::Malformed),
            Self::AnsweredWhole {
                status,
                headers,
                length,
            } => {
                if bytes.len() != length {
                    return Err(WireError::Malformed);
                }
                Ok(EngineMessage::Ended(EngineEnd::Answered(EngineAnswer {
                    status,
                    headers,
                    body: EngineAnswerBody::Whole(bytes),
                })))
            }
            Self::Said(EngineMessage::Ended(EngineEnd::Answered(EngineAnswer {
                body: EngineAnswerBody::Whole(_),
                ..
            }))) => Err(WireError::Malformed),
            Self::Said(message) if bytes.is_empty() => Ok(message),
            Self::Said(_) => Err(WireError::Malformed),
        }
    }
}

/// The head of a message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Frame {
    Control(Control),
    Reply(Reply),
    Event(Event),
    /// A piece of a body that crosses made whole, as the message's bytes:
    /// a request's body (program to engine process) or an answer's (engine
    /// process to program). Written by [`pieces`], read by [`read_pieces`].
    BodyBytes,
    /// A body the code feeds, upstream of a call: the body's index and its
    /// message.
    Body {
        index: usize,
        message: BodyHead,
    },
    /// A body the program feeds, downstream.
    BodyMessage(BodyHead),
    /// A call's arguments: the JSON text, as the message's bytes.
    Arguments,
}

impl Frame {
    /// Whether the head is followed by bytes. Every kind is named, so that a
    /// new one has to say.
    fn carries_bytes(&self) -> bool {
        match self {
            Self::Control(Control::LoadVersion { .. })
            | Self::BodyBytes
            | Self::Arguments
            | Self::Body {
                message: BodyHead::Chunk,
                ..
            }
            | Self::BodyMessage(BodyHead::Chunk) => true,
            Self::Control(
                Control::Hello { .. }
                | Control::Run(_)
                | Control::End { .. }
                | Control::Invoke { .. }
                | Control::TakeBody { .. }
                | Control::CancelBody { .. }
                | Control::EndPuts { .. },
            )
            | Self::Reply(_)
            | Self::Event(Event::Said(_) | Event::Calls(_) | Event::AnsweredWhole { .. })
            | Self::Body { .. }
            | Self::BodyMessage(_) => false,
        }
    }
}

/// A head and the bytes that follow it.
#[derive(Debug)]
pub struct Message {
    pub frame: Frame,
    pub bytes: Bytes,
}

impl Message {
    pub fn bare(frame: Frame) -> Self {
        Self {
            frame,
            bytes: Bytes::new(),
        }
    }

    pub fn with(frame: Frame, bytes: Bytes) -> Self {
        Self { frame, bytes }
    }

    pub fn control(control: Control) -> Self {
        Self::bare(Frame::Control(control))
    }

    pub fn reply(reply: Reply) -> Self {
        Self::bare(Frame::Reply(reply))
    }
}

/// What is written ahead of a message's bytes: how many follow.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Head<'a> {
    bytes: usize,
    frame: Cow<'a, Frame>,
}

/// The reader of one stream's messages.
pub struct FrameReader {
    buffered: BytesMut,
    maximum: usize,
    ended: bool,
    /// A head that was read, and how many bytes it says follow.
    awaiting: Option<(Frame, usize)>,
}

impl FrameReader {
    pub fn new(maximum: usize) -> Self {
        Self {
            buffered: BytesMut::new(),
            maximum,
            ended: false,
            awaiting: None,
        }
    }

    /// The stream's next message, or `None` when it ended between two.
    pub async fn next(&mut self, stream: &mut RecvStream) -> Result<Option<Message>, WireError> {
        loop {
            if let Some(message) = self.take_message()? {
                return Ok(Some(message));
            }
            if self.ended {
                if self.buffered.is_empty() && self.awaiting.is_none() {
                    return Ok(None);
                }
                return Err(WireError::Partial);
            }

            let Some(data) = stream.data().await else {
                self.ended = true;
                continue;
            };
            let data = data?;
            let amount = data.len();
            let buffered_limit = self.maximum.saturating_add(4).saturating_add(16 * 1024);
            if self.buffered.len().saturating_add(amount) > buffered_limit {
                return Err(WireError::PastBound);
            }
            self.buffered.extend_from_slice(&data);
            stream.flow_control().release_capacity(amount)?;
        }
    }

    /// The one message of a small question, after having read the stream to
    /// its end: an answer is given only to a question that was read to its
    /// end.
    pub async fn only(&mut self, stream: &mut RecvStream) -> Result<Message, WireError> {
        let message = self.next(stream).await?.ok_or(WireError::NoMessage)?;
        if self.next(stream).await?.is_some() {
            return Err(WireError::ExtraMessage);
        }
        Ok(message)
    }

    fn take_message(&mut self) -> Result<Option<Message>, WireError> {
        if self.awaiting.is_none() {
            let Some(prefix) = self.buffered.get(..4) else {
                return Ok(None);
            };
            let prefix: [u8; 4] = prefix.try_into().map_err(|_| WireError::Malformed)?;
            let length =
                usize::try_from(u32::from_be_bytes(prefix)).map_err(|_| WireError::PastBound)?;
            if length > self.maximum {
                return Err(WireError::PastBound);
            }
            let Some(text) = self.buffered.get(4..4_usize.saturating_add(length)) else {
                return Ok(None);
            };
            let head: Head<'static> = crate::open::read(text).map_err(|_| WireError::Malformed)?;
            if length.saturating_add(head.bytes) > self.maximum {
                return Err(WireError::PastBound);
            }
            self.buffered.advance(4_usize.saturating_add(length));
            self.awaiting = Some((head.frame.into_owned(), head.bytes));
        }
        let Some((_, length)) = &self.awaiting else {
            return Ok(None);
        };
        if self.buffered.len() < *length {
            return Ok(None);
        }
        let Some((frame, length)) = self.awaiting.take() else {
            return Ok(None);
        };
        // The bytes are split off the buffer, not copied.
        let bytes = self.buffered.split_to(length).freeze();
        if !bytes.is_empty() && !frame.carries_bytes() {
            return Err(WireError::Malformed);
        }
        Ok(Some(Message { frame, bytes }))
    }
}

/// Whether a message is the last of its exchange's side: the last one's last
/// DATA frame ends the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// More messages follow on the stream.
    More,
    /// The last message: it ends the stream.
    Last,
}

/// What a write came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Written {
    /// All of the message is written.
    Done,
    /// The stream is no longer open: the other end answered, or let go of
    /// the exchange. Nothing more is written to it; what the other end
    /// said decides.
    Closed,
}

/// The writing end of one stream of an exchange.
pub struct Sink {
    stream: SendStream<Bytes>,
    closed: Option<h2::Error>,
    over: bool,
}

/// Whether an error of a stream's own is that the stream is gone, and not a
/// failure of the whole connection.
fn is_stream_gone(error: &h2::Error) -> bool {
    !(error.is_io() || error.is_go_away())
}

impl Sink {
    pub fn new(stream: SendStream<Bytes>) -> Self {
        Self {
            stream,
            closed: None,
            over: false,
        }
    }

    /// Whether anything more can be written: not after a write found the
    /// stream closed, nor after the message that ended it.
    pub fn is_open(&self) -> bool {
        self.closed.is_none() && !self.over
    }

    /// The error that found the stream closed, for a text that says it.
    pub fn take_closed(&mut self) -> Option<h2::Error> {
        self.closed.take()
    }

    /// Sends `message`. `part` says whether it is the last of the
    /// exchange's side: its last DATA frame ends the stream.
    pub async fn put(
        &mut self,
        message: &Message,
        part: Part,
        deadline: Instant,
    ) -> Result<Written, WireError> {
        if !self.is_open() {
            return Ok(Written::Closed);
        }
        let head = encode_head(message)?;
        let result = self.write(head, &message.bytes, part, deadline).await;
        match result {
            Ok(()) => {
                self.over = part == Part::Last;
                Ok(Written::Done)
            }
            Err(WireError::Channel(error)) if is_stream_gone(&error) => {
                self.closed = Some(error);
                Ok(Written::Closed)
            }
            Err(error) => Err(error),
        }
    }

    /// Ends the stream with an empty frame, for a side that did not know its
    /// last message was the last. An error is of no matter: the stream is
    /// gone or the exchange is over.
    pub fn end(&mut self) {
        if self.is_open() {
            self.over = true;
            if let Err(error) = self.stream.send_data(Bytes::new(), true) {
                self.closed = Some(error);
            }
        }
    }

    /// Resets the stream: the exchange is given up.
    pub fn reset(&mut self, reason: h2::Reason) {
        self.over = true;
        self.stream.send_reset(reason);
    }

    /// Writes the head and then the bytes in pieces of [`DATA_PIECE`], the
    /// last of the last part ending the stream when `part` is the last. A piece goes out
    /// only when the stream has room for all of it, so that a window that
    /// opens in drips does not turn a message into small frames, and no
    /// frame is empty (an empty frame that does not end a stream is counted
    /// by the peer and never given back).
    async fn write(
        &mut self,
        head: Bytes,
        bytes: &Bytes,
        part: Part,
        deadline: Instant,
    ) -> Result<(), WireError> {
        // A message that fits one frame is one frame: its few bytes are
        // copied after the head to be sent together.
        let parts = if head.len().saturating_add(bytes.len()) <= DATA_PIECE {
            let mut joined = BytesMut::with_capacity(head.len().saturating_add(bytes.len()));
            joined.extend_from_slice(&head);
            joined.extend_from_slice(bytes);
            [joined.freeze(), Bytes::new()]
        } else {
            // `Bytes::clone` shares the bytes, it does not copy them.
            [head, Bytes::clone(bytes)]
        };
        let ends_stream = part == Part::Last;
        let mut parts = parts.into_iter().filter(|part| !part.is_empty()).peekable();
        while let Some(mut part) = parts.next() {
            let final_part = parts.peek().is_none();
            while !part.is_empty() {
                let size = part.len().min(DATA_PIECE);
                self.stream.reserve_capacity(size);
                while self.stream.capacity() < size {
                    let capacity =
                        timeout_at(deadline, poll_fn(|cx| self.stream.poll_capacity(cx)))
                            .await
                            .map_err(|_| WireError::TimedOut)?;
                    match capacity {
                        Some(granted) => {
                            granted?;
                        }
                        // The stream is gone: no capacity will come.
                        None => {
                            return Err(WireError::Channel(h2::Error::from(h2::Reason::NO_ERROR)));
                        }
                    }
                }
                let piece = part.split_to(size);
                let ends = ends_stream && final_part && part.is_empty();
                self.stream.send_data(piece, ends)?;
            }
        }
        Ok(())
    }
}

/// A writer that takes at most `left` bytes and refuses the byte past
/// them: what writes a message's head, so that a head past the frame's
/// bound is never written whole first (blackbox/CONTRACT.md, "Limits per
/// request: What the program holds of results at once"), and what counts
/// whether a value's JSON fits ([`json_fits`]).
struct Bounded<W> {
    inner: W,
    left: usize,
    /// Set when a write would have passed the bound.
    past: Past,
}

/// Whether a [`Bounded`] writer refused a byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Past {
    No,
    Yes,
}

impl<W: std::io::Write> std::io::Write for Bounded<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.left {
            self.past = Past::Yes;
            return Err(std::io::Error::other("past the frame's bound"));
        }
        self.left -= bytes.len();
        self.inner.write_all(bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Whether `value` written as JSON takes at most `bound` bytes: written to
/// nowhere, the writing stopped at the byte past the bound. What the
/// program asks of an answer before it is decided (a result whose answer
/// would pass the frame's bound is answered `limit` `bytes`).
pub fn json_fits(value: &impl Serialize, bound: usize) -> bool {
    let mut counter = Bounded {
        inner: std::io::sink(),
        left: bound,
        past: Past::No,
    };
    serde_json::to_writer(&mut counter, value).is_ok() && counter.past == Past::No
}

/// A body made whole as the messages that carry it: pieces of at most
/// [`MAX_BODY_CHUNK`], none empty. The pieces share the body's bytes:
/// `Bytes` is counted, not copied.
pub fn pieces(body: &Bytes) -> impl Iterator<Item = Message> {
    let mut rest = Bytes::clone(body);
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let piece = rest.split_to(rest.len().min(MAX_BODY_CHUNK));
        Some(Message::with(Frame::BodyBytes, piece))
    })
}

/// Reads a body made whole of `length` bytes from the [`pieces`] that carry
/// it: each a [`Frame::BodyBytes`] of at most [`MAX_BODY_CHUNK`], none empty,
/// together exactly `length`. The caller has bounded `length` and bounds the
/// wait.
pub async fn read_pieces(
    reader: &mut FrameReader,
    stream: &mut RecvStream,
    length: usize,
) -> Result<Bytes, WireError> {
    let mut body = BytesMut::with_capacity(length);
    while body.len() < length {
        let Message {
            frame: Frame::BodyBytes,
            bytes: piece,
        } = reader.next(stream).await?.ok_or(WireError::Partial)?
        else {
            return Err(WireError::Malformed);
        };
        if piece.is_empty()
            || piece.len() > MAX_BODY_CHUNK
            || body.len().saturating_add(piece.len()) > length
        {
            return Err(WireError::Malformed);
        }
        body.extend_from_slice(&piece);
    }
    Ok(body.freeze())
}

/// Writes an engine message: its head, then the pieces of the body made
/// whole it carries (an answer's), the last of them ending the stream when
/// `part` is the last. The one way an engine message is written.
pub async fn put_event(
    sink: &mut Sink,
    message: EngineMessage,
    part: Part,
    deadline: Instant,
) -> Result<Written, WireError> {
    let EventParts { head, body } = Event::split(message);
    let head_part = if body.is_empty() { part } else { Part::More };
    if sink.put(&head, head_part, deadline).await? == Written::Closed {
        return Ok(Written::Closed);
    }
    let mut pieces = pieces(&body).peekable();
    while let Some(piece) = pieces.next() {
        let piece_part = if pieces.peek().is_none() {
            part
        } else {
            Part::More
        };
        if sink.put(&piece, piece_part, deadline).await? == Written::Closed {
            return Ok(Written::Closed);
        }
    }
    Ok(Written::Done)
}

/// The length prefix and the head of `message`, in one buffer: the head is
/// written by a [`Bounded`] writer, so a head past the frame's bound is
/// refused at its byte past it, never written whole.
fn encode_head(message: &Message) -> Result<Bytes, WireError> {
    let head = Head {
        bytes: message.bytes.len(),
        frame: Cow::Borrowed(&message.frame),
    };
    let mut buffer = BytesMut::with_capacity(256);
    buffer.put_u32(0);
    let mut writer = Bounded {
        inner: (&mut buffer).writer(),
        left: MAX_FRAME_BYTES.saturating_sub(message.bytes.len()),
        past: Past::No,
    };
    let written = serde_json::to_writer(&mut writer, &head);
    if writer.past == Past::Yes {
        return Err(WireError::PastBound);
    }
    written.map_err(WireError::Encode)?;
    let length = buffer.len().saturating_sub(4);
    if length.saturating_add(message.bytes.len()) > MAX_FRAME_BYTES {
        return Err(WireError::PastBound);
    }
    let length = u32::try_from(length).map_err(|_| WireError::PastBound)?;
    let prefix = buffer.get_mut(..4).ok_or(WireError::Malformed)?;
    prefix.copy_from_slice(&length.to_be_bytes());
    Ok(buffer.freeze())
}

// ---- The asker --------------------------------------------------------------------------

fn request(route: Route) -> Result<Request<()>, ExchangeError> {
    // The channel is the process's own: the authority is a name of no
    // network, and the path is the exchange's.
    let uri = hyper::Uri::builder()
        .scheme(hyper::http::uri::Scheme::HTTP)
        .authority("vibe")
        .path_and_query(route.word())
        .build()
        .map_err(|_| ExchangeError::Malformed)?;
    Request::builder()
        .method(hyper::Method::POST)
        .uri(uri)
        .version(Version::HTTP_2)
        .body(())
        .map_err(|_| ExchangeError::Malformed)
}

words! {
    /// What an exchange asks for, by its path: read once from the request's
    /// head (`Route::of`) and matched, not compared again as text. A path
    /// nothing asks is `None`.
    Route {
        /// The engine process's first word (operations channel).
        Hello => "/hello",
        /// A Version's code (requests channel).
        Version => "/version",
        /// A request to run (requests channel).
        Run => "/run",
        /// The end of a request (requests channel).
        End => "/end",
        /// A host call (operations channel).
        Invoke => "/invoke",
        /// A body the program feeds (operations channel).
        TakeBody => "/take-body",
        /// A body that is not wanted any more (operations channel).
        CancelBody => "/cancel-body",
        /// The puts of a request are to be ended (operations channel).
        EndPuts => "/end-puts",
    }
}

/// An exchange opened: its writing end, and the future of its answer.
pub struct Opened {
    pub sink: Sink,
    pub response: ResponseFuture,
}

/// Opens an exchange: its writing end and the future of its answer.
pub async fn open(
    sender: &mut SendRequest<Bytes>,
    route: Route,
    deadline: Instant,
) -> Result<Opened, ExchangeError> {
    let request = request(route)?;
    let mut ready = timeout_at(deadline, sender.clone().ready())
        .await
        .map_err(|_| ExchangeError::TimedOut)??;
    let (response, stream) = ready.send_request(request, false)?;
    Ok(Opened {
        sink: Sink::new(stream),
        response,
    })
}

/// The answer's head. A write of the question that found the stream closed
/// is what is said only when there is no answer either.
pub async fn answer(
    response: ResponseFuture,
    sink: &mut Sink,
    deadline: Instant,
) -> Result<Response<RecvStream>, ExchangeError> {
    match timeout_at(deadline, response).await {
        Err(_) => Err(ExchangeError::TimedOut),
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => Err(match sink.take_closed() {
            Some(closed) => ExchangeError::from(closed),
            None => ExchangeError::from(error),
        }),
    }
}

/// An exchange: `messages` as the question (the last ends it), and the
/// answer's head. One way for every exchange of a channel.
pub async fn ask(
    sender: &mut SendRequest<Bytes>,
    route: Route,
    messages: impl IntoIterator<Item = Message>,
    deadline: Instant,
) -> Result<Response<RecvStream>, ExchangeError> {
    let Opened { mut sink, response } = open(sender, route, deadline).await?;
    let mut messages = messages.into_iter().peekable();
    while let Some(message) = messages.next() {
        let part = if messages.peek().is_none() {
            Part::Last
        } else {
            Part::More
        };
        if sink.put(&message, part, deadline).await? == Written::Closed {
            break;
        }
    }
    sink.end();
    answer(response, &mut sink, deadline).await
}

/// An exchange of one message each way: the question, and the one message of
/// an answer that is `200`, read to its end.
pub async fn ask_one(
    sender: &mut SendRequest<Bytes>,
    route: Route,
    question: Message,
    maximum: usize,
    deadline: Instant,
) -> Result<Message, ExchangeError> {
    let response = ask(sender, route, [question], deadline).await?;
    if response.status() != StatusCode::OK {
        return Err(ExchangeError::Refused(response.status()));
    }
    let mut stream = response.into_body();
    timeout_at(deadline, FrameReader::new(maximum).only(&mut stream))
        .await
        .map_err(|_| ExchangeError::TimedOut)?
        .map_err(ExchangeError::from)
}

// ---- The answerer -----------------------------------------------------------------------

/// That a question has no more messages: its stream ended, within `wait`.
pub async fn read_end(
    reader: &mut FrameReader,
    stream: &mut RecvStream,
    wait: Duration,
) -> Result<(), WireError> {
    let next = tokio::time::timeout(wait, reader.next(stream))
        .await
        .map_err(|_| WireError::TimedOut)??;
    match next {
        None => Ok(()),
        Some(_) => Err(WireError::ExtraMessage),
    }
}

pub(crate) fn status_response(status: StatusCode) -> Response<()> {
    let mut response = Response::new(());
    *response.status_mut() = status;
    *response.version_mut() = Version::HTTP_2;
    response
}

/// An answer that is a status alone, ending the stream.
pub fn send_status(sender: &mut SendResponse<Bytes>, status: StatusCode) -> Result<(), h2::Error> {
    sender
        .send_response(status_response(status), true)
        .map(|_| ())
}

/// An answer of `503` with `retry-after`, `wait` in whole seconds.
pub fn send_retry_after(sender: &mut SendResponse<Bytes>, wait: Duration) {
    let mut response = status_response(StatusCode::SERVICE_UNAVAILABLE);
    retry_after_in(response.headers_mut(), wait);
    let _sent = sender.send_response(response, true);
}

/// A `503` that knows how long the wait is (an Application's engine process
/// that is being started again): `retry-after` in whole seconds, a part of a
/// second counted as a whole one (a wait is never said shorter than it is).
/// The one writer of it: the engine process's refusal here, and the
/// program's own answer (`ingress`).
pub fn retry_after_in(headers: &mut hyper::HeaderMap, wait: Duration) {
    let seconds = wait
        .as_secs()
        .saturating_add(u64::from(wait.subsec_nanos() > 0));
    headers.insert(
        hyper::header::RETRY_AFTER,
        hyper::header::HeaderValue::from(seconds),
    );
}

/// Begins an answer that is a stream of messages: its writing end.
pub fn begin(sender: &mut SendResponse<Bytes>) -> Result<Sink, WireError> {
    Ok(Sink::new(
        sender.send_response(status_response(StatusCode::OK), false)?,
    ))
}

/// An answer of one message.
pub async fn respond(
    sender: &mut SendResponse<Bytes>,
    message: Message,
    deadline: Instant,
) -> Result<Written, WireError> {
    begin(sender)?.put(&message, Part::Last, deadline).await
}

pub fn request_head(request: &EngineRequest) -> WireRequest {
    let body = match &request.body {
        RequestBody::None => WireRequestBody::None,
        RequestBody::Bytes(bytes) => WireRequestBody::Inline {
            length: bytes.len(),
        },
        RequestBody::ProgramStream(stream) => WireRequestBody::ProgramStream(*stream),
    };
    WireRequest {
        // The request is kept whole, to be given back if the process does not
        // take it: its head, a few hundred bytes, is copied into the message.
        head: request.head.clone(),
        body,
    }
}

// ---- Order ----------------------------------------------------------------------------------

/// The order in which calls are made, kept where tasks that run side by side
/// would lose it. A call's place among the request's open bodies is the
/// order the code made its calls in (blackbox/CONTRACT.md, "Storage
/// streaming"), and each call is handled by a task of its own: a [`Line`]
/// gives each a [`Turn`] in the order the turns are joined (one thread joins,
/// one after another), and a task goes on past its first step only when the
/// turn before it has passed. A turn that is dropped passes: nothing waits for
/// a task that ended, and nothing waits past the wait it is given.
#[derive(Debug, Default)]
pub struct Line {
    last: parking_lot::Mutex<Option<oneshot::Receiver<()>>>,
}

impl Line {
    /// The next turn: after every turn joined before it.
    pub fn join(&self) -> Turn {
        let (done, after) = oneshot::channel();
        let before = self.last.lock().replace(after);
        Turn {
            before,
            done: Some(done),
        }
    }
}

/// One place in a [`Line`].
#[derive(Debug)]
pub struct Turn {
    before: Option<oneshot::Receiver<()>>,
    done: Option<oneshot::Sender<()>>,
}

impl Turn {
    /// Waits until the turn before this one has passed, or `deadline`.
    pub async fn wait(&mut self, deadline: Instant) {
        if let Some(before) = self.before.take() {
            let _passed = timeout_at(deadline, before).await;
        }
    }

    /// This turn is over: the one after it may go on.
    pub fn pass(&mut self) {
        self.done = None;
    }
}

#[cfg(test)]
mod body_head_tests {
    use super::{BodyHead, BodyMessage, Bytes};

    #[test]
    fn a_source_gone_crosses_as_itself_never_as_a_failure() {
        let parts = BodyHead::split(BodyMessage::Gone);
        assert!(matches!(parts.head, BodyHead::Gone));
        assert!(matches!(
            parts.head.join(parts.bytes),
            Ok(BodyMessage::Gone)
        ));
        assert!(BodyHead::Gone.join(Bytes::from_static(b"x")).is_err());
        let parts = BodyHead::split(BodyMessage::Failure("boom".to_owned()));
        assert!(matches!(
            parts.head.join(parts.bytes),
            Ok(BodyMessage::Failure(reason)) if reason == "boom"
        ));
    }
}
