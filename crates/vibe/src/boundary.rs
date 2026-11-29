//! The messages shared by the program and an Application's engine.
//!
//! Plain message data has serde support so it can be carried over a socket.
//! Bodies cross as bounded byte streams; the two sides share no request
//! state because the engine runs in a process of its own (ADR 0024).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

pub const APPLICATION_BINDING: &str = "VM";
pub const PLATFORM_BINDING: &str = "__vm_platform";
pub const FETCH_BINDING: &str = "__vm_fetch";
pub const NO_REQUEST_REASON: &str = "no-request";
pub const NO_REQUEST_FIX: &str = "no request in flight: call the platform while handling a request, not at the top level of the script, and not from a timer or a reference kept after the request is over";

/// A body marker that names no stream. StreamManager never gives this number
/// out: its allocator must advance to a representable next id before it
/// returns the current one.
pub const NO_STREAM_ID: u64 = u64::MAX;

/// Maximum calls whose answers one request is waiting for.
pub const REQUEST_CALLS: u64 = 1024;
/// Maximum argument bytes whose answers one request is waiting for.
pub const REQUEST_BYTES: u64 = 16 * 1024 * 1024;
pub const WORD_CALLS: &str = "calls";
pub const WORD_BYTES: &str = "arguments";

/// The engine's bounded message queue to the program side.
pub const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Body messages always say whether the source ended or failed. Closing the
/// channel before either terminal message is a truncated body, not an end.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum BodyMessage {
    Chunk(Bytes),
    End,
    Failure(String),
}

pub type BodyReceiver = mpsc::Receiver<BodyMessage>;
pub type BodySender = mpsc::Sender<BodyMessage>;
pub type EngineEventSender = mpsc::Sender<EngineMessage>;
pub type EngineEventReceiver = mpsc::Receiver<EngineMessage>;
pub type EngineFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type ProgramFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Sends a message without keeping an engine runtime thread busy when the
/// program side is full; the receiver wakes when a message is available.
pub async fn send_engine_event(
    events: &EngineEventSender,
    event: EngineMessage,
    deadline: tokio::time::Instant,
) -> bool {
    tokio::time::timeout_at(deadline, events.send(event))
        .await
        .is_ok_and(|sent| sent.is_ok())
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VersionKey {
    pub application: String,
    pub version: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VersionCode {
    pub key: VersionKey,
    pub code: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EngineLimits {
    pub deadline_ms: u64,
    pub cpu_ms: u64,
    pub heap_max_mb: usize,
    pub max_body_bytes: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequestHead {
    pub request: String,
    pub version: VersionKey,
    pub user_id: String,
    pub groups: Vec<String>,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub has_body: bool,
    pub content_length: Option<u64>,
    pub limits: EngineLimits,
}

/// The serializable description of how the request body is supplied.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum RequestBody {
    None,
    Bytes(Bytes),
    /// The program side owns this stream; the engine pulls it on the
    /// context's first read.
    ProgramStream(u64),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EngineRequest {
    pub head: RequestHead,
    pub body: RequestBody,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum CallDecision {
    Missing,
    Refused,
    WouldRefuse(String),
    Size(u64),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BindingCall {
    pub request: String,
    /// Time left on the engine's request deadline when the binding was
    /// entered, in milliseconds. The program records it before deciding the
    /// call so deadline-bound Gateway work has the same request end.
    pub remaining_ms: u64,
    pub active: bool,
    pub binding: String,
    pub operation: String,
    pub decision: CallDecision,
    pub args: Value,
}

/// Which kind of body marker the code handed to the binding.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum BodyMarkerKind {
    /// A stream the host fed, including a body already read by the code.
    Native,
    /// A stream the code made itself.
    Pumped,
}

/// Serializable identity and ownership description for one body named by a
/// binding call. Its optional byte channel is carried separately. A native
/// body that the code read is still a native body to the Gateway; the channel
/// carries only the unread remainder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BodyDescription {
    pub local_stream: u64,
    pub program_stream: Option<u64>,
    pub marker: BodyMarkerKind,
    /// The host-fed stream ended in the guest before this call. There is no
    /// remainder to transfer; the program side releases its stream identity.
    pub finished: bool,
}

/// The program's synchronous decision about who took one call body. Sent
/// before the operation answer so a read of its engine stand-in can resume
/// without waiting for the body pump or the operation to finish.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum BodyHandoff {
    Taken,
    Released,
}

pub struct CallBody {
    pub description: BodyDescription,
    pub chunks: Option<BodyReceiver>,
    /// The Gateway's taken/released decision. Until it arrives, the engine
    /// claim keeps reads from racing the body transfer.
    pub handoff: Option<oneshot::Sender<BodyHandoff>>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum PrintPhase {
    Loading,
    Request,
    Ended,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineAnswerBody {
    Whole(Bytes),
    /// The body was a host-fed stream the Application did not read. Its
    /// program-side stream number is kept so the program can take its pump.
    Unread {
        stream: u64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EngineAnswer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: EngineAnswerBody,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineEnd {
    Answered(EngineAnswer),
    Failed,
    Stopped { given: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineMessage {
    Given,
    Printed {
        level: String,
        message: String,
        phase: PrintPhase,
    },
    Uncaught {
        reason: String,
    },
    Ended(EngineEnd),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmitError {
    Busy,
    Stopped,
    NotLoaded,
}

pub struct SubmitFailure {
    pub reason: SubmitError,
    /// Returned intact when the engine did not accept the request.
    pub request: EngineRequest,
}

/// The program's side of a request. Implementations own the request state.
pub trait Program: Send + Sync {
    fn invoke<'a>(&'a self, call: BindingCall, bodies: Vec<CallBody>) -> ProgramFuture<'a, Value>;

    fn take_body(&self, stream: u64, remaining_ms: u64) -> ProgramFuture<'_, BodyReceiver>;

    /// Cancels a program-side body whose engine stand-in ended before its
    /// transfer completed. This is one-way stream control, not a question.
    fn cancel_body(&self, stream: u64);

    /// Ends outstanding body writes after the engine context ends and before
    /// the runner is told, so stream cancellation cannot beat request end.
    /// Unread response bodies remain available for the program to transfer.
    fn end_puts(&self) -> ProgramFuture<'_, ()>;
}

/// The engine side: version code is installed separately from requests.
pub trait Engine: Send + Sync {
    fn load_version<'a>(&'a self, code: VersionCode) -> EngineFuture<'a, Result<(), String>>;

    fn run<'a>(
        &'a self,
        request: EngineRequest,
        program: Arc<dyn Program>,
    ) -> EngineFuture<'a, Result<EngineEventReceiver, SubmitFailure>>;

    /// Stops a queued request immediately as `given: false`; a running
    /// request reports whether it was given in its eventual `Ended` message.
    fn end(&self, request: String);

    fn stop(&self, limit: Duration) -> EngineFuture<'_, bool>;
}
