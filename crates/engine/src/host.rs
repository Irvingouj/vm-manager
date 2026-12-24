//! The engine's native adapter. Calls and log messages leave through the
//! boundary; it has no platform request state of its own.

use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::thread;
use std::time::Duration;

use openworkers_core::{
    HttpRequest, HttpResponse, InvokeResult, LogLevel, OpFuture, OperationsHandler,
};
use openworkers_runtime_v8::runtime::call_args;
use openworkers_runtime_v8::runtime::stream_manager::{
    DEFAULT_HIGH_WATER_MARK, StreamChunk, StreamClaim, StreamId, StreamManager,
};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::call_bounds::RequestCallBounds;
use vibe_protocol::boundary::{
    self, Activity, BindingCall, BodyDescription, BodyFate, BodyHandoff, BodyMarkerKind,
    BodyMessage, CallBody, CallDecision, CallHead, ConsoleLevel, EngineEventSender, EngineMessage,
    FetchCall, HostCall, PlatformCall, PrintPhase,
};
use vibe_protocol::open::{Open, lenient};
use vibe_protocol::task::OwnedTask;
use vibe_protocol::user::UserId;

pub const EVENT_SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// When a message to the program side that is sent now stops waiting for
/// room: [`EVENT_SEND_TIMEOUT`] from now.
pub fn event_deadline() -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    now.checked_add(EVENT_SEND_TIMEOUT).unwrap_or(now)
}

pub struct EngineHostOps {
    job: Option<Box<boundary::JobEvent>>,
    request: String,
    user_id: UserId,
    groups: Vec<String>,
    program: Arc<dyn boundary::Program>,
    events: EngineEventSender,
    call_bounds: Arc<RequestCallBounds>,
    request_body_stream: Option<StreamId>,
    active: AtomicBool,
    ended: AtomicBool,
    begun: AtomicBool,
    failed: AtomicBool,
    output_failed: AtomicBool,
    ends: tokio::time::Instant,
    streams: OnceLock<Arc<StreamManager>>,
    stream_map: Arc<Mutex<HashMap<StreamId, StreamId>>>,
    /// The tasks that move a body between the two sides, ended with the
    /// request's handler.
    fillers: Mutex<Vec<OwnedTask>>,
    /// The bundle's lines in the script, to show an error the prelude
    /// reports as the bundle's (`crate::load::shown`).
    bundle: Option<crate::load::Bundle>,
}

/// Whether a call body's bytes are moved to the program side through a
/// channel, or the program takes its own stream directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transfer {
    /// The engine pumps the bytes the code's stream holds to the program.
    Chunks,
    /// Nothing moves: the program side already has the source.
    Nothing,
}

impl EngineHostOps {
    pub fn new(
        head: &boundary::RequestHead,
        program: Arc<dyn boundary::Program>,
        events: EngineEventSender,
        call_bounds: Arc<RequestCallBounds>,
        request_body_stream: Option<StreamId>,
        ends: tokio::time::Instant,
    ) -> Self {
        Self {
            // The runtime owns its handler apart from the request: the small
            // identity fields are copied in.
            request: head.request.clone(),
            // Like the User, this bounded event belongs to the handler.
            job: head.job.clone(),
            user_id: head.user_id.clone(),
            groups: head.groups.clone(),
            program,
            events,
            call_bounds,
            request_body_stream,
            active: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            begun: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            output_failed: AtomicBool::new(false),
            ends,
            streams: OnceLock::new(),
            stream_map: Arc::new(Mutex::new(HashMap::new())),
            fillers: Mutex::new(Vec::new()),
            bundle: None,
        }
    }

    /// The handler of a run of `bundle`, whose errors are shown as the
    /// bundle's.
    pub(crate) fn of_bundle(mut self, bundle: crate::load::Bundle) -> Self {
        self.bundle = Some(bundle);
        self
    }

    pub fn set_stream_manager(&self, streams: Arc<StreamManager>) {
        drop(self.streams.set(streams));
    }

    pub fn begin(&self) {
        self.active.store(true, Ordering::SeqCst);
    }

    pub fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst) || self.output_failed.load(Ordering::SeqCst)
    }

    pub(super) fn remaining(&self) -> Duration {
        remaining(self.ends)
    }

    pub fn output_failed(&self) -> bool {
        self.output_failed.load(Ordering::SeqCst)
    }

    pub async fn uncaught(&self, reason: &str) {
        // Runtime errors can include a Job's private payload. Only the
        // typed failure or Limit may cross the engine boundary.
        if self.job.is_some() {
            return;
        }
        let kept = boundary::cut_copy(reason, boundary::UNCAUGHT_BYTES);
        if !boundary::send_engine_event(
            &self.events,
            EngineMessage::Uncaught {
                reason: kept.text,
                cut: kept.cut,
            },
            event_deadline(),
        )
        .await
        {
            self.output_failed.store(true, Ordering::SeqCst);
        }
    }

    fn activity(&self) -> Activity {
        if self.active.load(Ordering::SeqCst) {
            Activity::InFlight
        } else {
            Activity::Ended
        }
    }

    fn begin_answer(&self) -> Open {
        said(&OkAnswer {
            ok: BeginOk {
                job: self.job.as_deref(),
                user: BeginUser {
                    id: self.user_id.as_str(),
                    groups: &self.groups,
                },
            },
        })
    }

    /// Looks up the program stream corresponding to an engine-side stand-in.
    /// Keep the translation for the request: a second use must reach the
    /// Gateway as the same stream the code named.
    pub fn program_stream_for(&self, local: StreamId) -> Option<StreamId> {
        self.stream_map.lock().get(&local).copied()
    }

    pub fn map_program_stream(&self, local: StreamId, program: StreamId) {
        self.stream_map.lock().insert(local, program);
    }

    fn rewrite_stream_answer(&self, binding: &str, operation: &str, mut answer: Open) -> Open {
        let is_stream_answer = (binding == boundary::APPLICATION_BINDING
            && HostCall::of(operation) == Some(HostCall::StorageGet))
            || (binding == boundary::FETCH_BINDING
                && FetchCall::of(operation) == Some(FetchCall::Fetch));
        if !is_stream_answer {
            return answer;
        }
        let Some(program_stream) = object_of::<StreamAnswer>(&answer).ok.body.stream else {
            return answer;
        };
        let Some(streams) = self.streams.get().map(Arc::clone) else {
            self.program.cancel_body(program_stream);
            return unavailable_stream_answer();
        };
        let Some(local_stream) = streams.create_stream("program-fed body".to_owned()) else {
            self.program.cancel_body(program_stream);
            // A request cannot exhaust the 64-bit stream-id space; checked
            // allocation keeps NO_STREAM_ID reserved as a non-stream value.
            return unavailable_stream_answer();
        };
        streams.mark_host_fed(local_stream);
        let Some(first_read) = streams
            .watch_host_fed_read(local_stream)
            .map(boundary::BodyAsked::of_runtime)
        else {
            streams.close_stream(local_stream);
            self.program.cancel_body(program_stream);
            return unavailable_stream_answer();
        };
        self.stream_map.lock().insert(local_stream, program_stream);
        let program = Arc::clone(&self.program);
        let ends = self.ends;
        let task = OwnedTask::spawn(fill_host_fed_stream(
            Arc::clone(&streams),
            local_stream,
            program_stream,
            program,
            first_read,
            ends,
        ));
        self.own_task(task);
        answer.replace_number(&STREAM_IN_ANSWER, local_stream);
        answer
    }

    fn prepare_binding_bodies(
        &self,
        binding: &str,
        operation: &str,
        args: &mut Open,
    ) -> Vec<CallBody> {
        let accepts_body = (binding == boundary::APPLICATION_BINDING
            && HostCall::of(operation) == Some(HostCall::StoragePut))
            || (binding == boundary::FETCH_BINDING
                && FetchCall::of(operation) == Some(FetchCall::Fetch));
        if !accepts_body {
            return Vec::new();
        }
        let Some(streams) = self.streams.get() else {
            return Vec::new();
        };
        let markers = object_of::<CallArgs>(args).body;
        let mut bodies = Vec::new();
        if let Some(local) = markers.native {
            if let Some(program_stream) = self.program_stream(streams, local) {
                let was_taken = streams.was_taken(local);
                let ended_before_handoff = streams.host_fed_ended(local)
                    && !was_taken
                    && self.request_body_stream != Some(program_stream);
                if ended_before_handoff {
                    replace_marker(args, BodyMarkerKind::Native, boundary::NO_STREAM_ID);
                    bodies.push(CallBody {
                        description: BodyDescription {
                            local_stream: local,
                            program_stream: Some(program_stream),
                            marker: BodyMarkerKind::Native,
                            finished: true,
                        },
                        chunks: None,
                        handoff: None,
                    });
                } else {
                    replace_marker(args, BodyMarkerKind::Native, program_stream);
                    match streams.host_fed_read(local) {
                        Some(false) => {
                            if let Some(claim) = streams.claim_host_fed_for_call(local) {
                                // The Gateway can take the program-side
                                // source directly. The claim holds code reads
                                // until that take or a refusal is reported.
                                bodies.push(self.deferred_call_body(
                                    streams,
                                    BodyDescription {
                                        local_stream: local,
                                        program_stream: Some(program_stream),
                                        marker: BodyMarkerKind::Native,
                                        finished: false,
                                    },
                                    Transfer::Nothing,
                                    Some(claim),
                                ));
                            }
                        }
                        Some(true) => {
                            if let Some(claim) = streams.claim_host_fed_for_call(local) {
                                let transfer = if streams.has_receiver(local) {
                                    Transfer::Chunks
                                } else {
                                    Transfer::Nothing
                                };
                                bodies.push(self.deferred_call_body(
                                    streams,
                                    BodyDescription {
                                        local_stream: local,
                                        program_stream: Some(program_stream),
                                        marker: BodyMarkerKind::Native,
                                        finished: false,
                                    },
                                    transfer,
                                    Some(claim),
                                ));
                            }
                        }
                        None => {}
                    }
                }
            } else {
                replace_marker(args, BodyMarkerKind::Native, boundary::NO_STREAM_ID);
            }
        }
        if let Some(local) = markers.pumped {
            if streams.is_guest_stream(local) {
                let body = if streams.has_receiver(local) {
                    self.deferred_call_body(
                        streams,
                        BodyDescription {
                            local_stream: local,
                            program_stream: None,
                            marker: BodyMarkerKind::Pumped,
                            finished: false,
                        },
                        Transfer::Chunks,
                        None,
                    )
                } else {
                    CallBody {
                        description: BodyDescription {
                            local_stream: local,
                            program_stream: None,
                            marker: BodyMarkerKind::Pumped,
                            finished: false,
                        },
                        chunks: None,
                        handoff: None,
                    }
                };
                bodies.push(body);
            } else {
                replace_marker(args, BodyMarkerKind::Pumped, boundary::NO_STREAM_ID);
            }
        }
        bodies
    }

    fn deferred_call_body(
        &self,
        streams: &Arc<StreamManager>,
        description: BodyDescription,
        transfer: Transfer,
        claim: Option<StreamClaim>,
    ) -> CallBody {
        let (handoff, requested) = oneshot::channel();
        let (chunks, output) = match transfer {
            Transfer::Chunks => {
                let (sender, receiver) = mpsc::channel(DEFAULT_HIGH_WATER_MARK + 1);
                (Some(receiver), Some(BodyChannelOutput::new(sender)))
            }
            Transfer::Nothing => (None, None),
        };
        let streams = Arc::clone(streams);
        let local_stream = description.local_stream;
        // A stream of the code's own named by the call is the call's from
        // the call on: until the program decides, a cancel of it does
        // nothing (vendor/VENDORED.md, patch 54); taken, it is `taken`.
        // Let go when this task ends, whatever ends it.
        let hold = (description.marker == BodyMarkerKind::Pumped)
            .then(|| CallHold::new(Arc::clone(&streams), local_stream));
        let task = OwnedTask::spawn(async move {
            let _hold = hold;
            let handoff = requested.await.ok();
            let taken = matches!(handoff, Some(BodyHandoff::Taken));
            if let Some(claim) = claim {
                if taken {
                    claim.taken();
                } else {
                    claim.release();
                }
            }
            if !taken {
                return;
            }
            let Some(mut output) = output else {
                // An unread native body is already in the program-side
                // StreamManager. Once the Gateway takes it, release only
                // the engine's unused stand-in.
                streams.close_stream(local_stream);
                return;
            };
            let Some(mut source) = streams.take_receiver(local_stream) else {
                output
                    .fail("the body's source was already taken".to_owned())
                    .await;
                return;
            };
            loop {
                match source.recv().await {
                    Some(StreamChunk::Data(bytes)) => {
                        if !output.send_data(bytes).await {
                            // The program's side let go of the body:
                            // nobody reads what is said now.
                            output.gone().await;
                            break;
                        }
                    }
                    Some(StreamChunk::Done) => {
                        output.end().await;
                        break;
                    }
                    // The code's stream errored: the one failure of the
                    // body, said in its words.
                    Some(StreamChunk::Error(error)) => {
                        output.fail(error).await;
                        break;
                    }
                    // The stream's writer was dropped without an end or an
                    // error: the runtime let go of the code's streams at the
                    // request's end (the code cannot close a stream given
                    // to a call: it is locked). The source is gone.
                    None => {
                        output.gone().await;
                        break;
                    }
                }
            }
        });
        self.own_task(task);
        CallBody {
            description,
            chunks,
            handoff: Some(handoff),
        }
    }

    fn program_stream(&self, streams: &StreamManager, local: StreamId) -> Option<StreamId> {
        let mapped_stream = self.stream_map.lock().get(&local).copied();
        mapped_stream.or_else(|| {
            (streams.request_body() == Some(local))
                .then_some(self.request_body_stream)
                .flatten()
        })
    }

    fn own_task(&self, task: OwnedTask) {
        let mut fillers = self.fillers.lock();
        fillers.retain(|task| !task.is_finished());
        fillers.push(task);
    }
}

/// A call's hold on a stream of the code's own while the program decides
/// (`StreamManager::hold_for_call`), let go when dropped.
struct CallHold {
    streams: Arc<StreamManager>,
    stream: StreamId,
}

impl CallHold {
    fn new(streams: Arc<StreamManager>, stream: StreamId) -> Self {
        streams.hold_for_call(stream);
        Self { streams, stream }
    }
}

impl Drop for CallHold {
    fn drop(&mut self) {
        self.streams.release_call_hold(self.stream);
    }
}

struct BodyChannelOutput {
    sender: boundary::BodySender,
    terminal: bool,
}

impl BodyChannelOutput {
    fn new(sender: boundary::BodySender) -> Self {
        Self {
            sender,
            terminal: false,
        }
    }

    async fn send_data(&self, bytes: bytes::Bytes) -> bool {
        if self.sender.capacity() <= 1 {
            let count = self.sender.max_capacity().saturating_sub(1);
            if count == 0 || self.sender.reserve_many(count).await.is_err() {
                return false;
            }
        }
        self.sender.send(BodyMessage::Chunk(bytes)).await.is_ok()
    }

    async fn end(&mut self) {
        self.terminal = true;
        let _send = self.sender.send(BodyMessage::End).await;
    }

    async fn fail(&mut self, error: String) {
        self.terminal = true;
        let _send = self.sender.send(BodyMessage::Failure(error)).await;
    }

    async fn gone(&mut self) {
        self.terminal = true;
        let _send = self.sender.send(BodyMessage::Gone).await;
    }
}

impl Drop for BodyChannelOutput {
    /// Dropped before its end: its task was ended with the request's
    /// handler. The source is gone; when there is no room to say so, the
    /// channel's close says the same.
    fn drop(&mut self) {
        if !self.terminal {
            let _send = self.sender.try_send(BodyMessage::Gone);
        }
    }
}

// ------------------------------------------------------ what crosses to code

/// Where an answer that gives a body names its stream: `ok.body.$stream`.
const STREAM_IN_ANSWER: [&str; 3] = ["ok", "body", "$stream"];

/// The body markers of a call's arguments, `{ body: { $native, $pumped } }`,
/// read leniently: a member that is not there, or not a whole number, is
/// none, and so is a `body` (or arguments) that is no object.
#[derive(Default, Deserialize)]
struct CallArgs {
    #[serde(default, deserialize_with = "object_or_default")]
    body: Markers,
}

/// The numbers of a body: what the code passed (`$native`, `$pumped`) or
/// what an answer gives (`$stream`).
#[derive(Default, Deserialize)]
struct Markers {
    #[serde(rename = "$native", default, deserialize_with = "lenient")]
    native: Option<u64>,
    #[serde(rename = "$pumped", default, deserialize_with = "lenient")]
    pumped: Option<u64>,
    #[serde(rename = "$stream", default, deserialize_with = "lenient")]
    stream: Option<u64>,
}

/// An answer that may give a body, `{ ok: { body: { $stream } } }`, read as
/// leniently as [`CallArgs`].
#[derive(Default, Deserialize)]
struct StreamAnswer {
    #[serde(default, deserialize_with = "object_or_default")]
    ok: StreamOk,
}

#[derive(Default, Deserialize)]
struct StreamOk {
    #[serde(default, deserialize_with = "object_or_default")]
    body: Markers,
}

/// `value` read as `T` when it is an object that reads so, else `T`'s
/// default: never a list read as a struct's members in order.
fn object_of<T: DeserializeOwned + Default>(value: &Open) -> T {
    value.to_object::<T>().unwrap_or_default()
}

/// A member read as [`object_of`] reads a value.
fn object_or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    Ok(object_of(&Open::deserialize(deserializer)?))
}

fn replace_marker(args: &mut Open, marker: BodyMarkerKind, stream: StreamId) {
    args.replace_number(&["body", marker.word()], stream);
}

/// `{ ok: .. }`.
#[derive(Serialize)]
struct OkAnswer<T> {
    ok: T,
}

/// What `begin` gives the glue: the request's User.
#[derive(Serialize)]
struct BeginOk<'a> {
    job: Option<&'a boundary::JobEvent>,
    user: BeginUser<'a>,
}

#[derive(Serialize)]
struct BeginUser<'a> {
    id: &'a str,
    groups: &'a [String],
}

/// `{ error: { kind } }`.
#[derive(Serialize)]
struct ErrorAnswer {
    error: ErrorKind,
}

#[derive(Serialize)]
struct ErrorKind {
    kind: &'static str,
}

/// `{ refused: { refusal: { reason }, fix } }`.
#[derive(Serialize)]
struct RefusedAnswer {
    refused: Refused,
}

#[derive(Serialize)]
struct Refused {
    refusal: RefusalReason,
    fix: &'static str,
}

#[derive(Serialize)]
struct RefusalReason {
    reason: &'static str,
}

/// What `uncaught` passes: the thrown value in words, when it is text.
#[derive(Default, Deserialize)]
struct UncaughtArgs {
    #[serde(default, deserialize_with = "lenient")]
    error: Option<String>,
}

/// A shape the engine answers with, held open as everything code receives
/// is. Each is a few members of text and numbers, which JSON always writes;
/// were one not written, the code would read `null`.
fn said(shape: &impl Serialize) -> Open {
    Open::from_typed(shape).unwrap_or_default()
}

fn unavailable_stream_answer() -> Open {
    said(&ErrorAnswer {
        error: ErrorKind {
            // The gateway's `FailureKind::Unavailable` (gateway/vocabulary.rs,
            // held equal by `words_held_elsewhere_are_the_enums_words`).
            kind: boundary::WORD_UNAVAILABLE,
        },
    })
}

fn no_request_answer() -> Open {
    said(&RefusedAnswer {
        refused: Refused {
            refusal: RefusalReason {
                reason: boundary::NO_REQUEST_REASON,
            },
            fix: boundary::NO_REQUEST_FIX,
        },
    })
}

/// What the runtime takes back: the one place an answer leaves the engine as
/// the `serde_json::Value` of the vendored [`OperationsHandler`].
fn to_runtime(answer: Open) -> InvokeResult {
    InvokeResult::Value(answer.into_value())
}

async fn fill_host_fed_stream(
    streams: Arc<StreamManager>,
    local_stream: StreamId,
    program_stream: StreamId,
    program: Arc<dyn boundary::Program>,
    mut first_read: boundary::BodyAsked,
    ends: tokio::time::Instant,
) {
    // The runtime only ever says `true`, so waiting for it is waiting for
    // the first change, as this was written before.
    if first_read.wait().await == boundary::Asked::Never {
        streams.close_stream(local_stream);
        return;
    }
    if !streams.has_sender(local_stream) {
        program.cancel_body(program_stream);
        return;
    }
    let mut source = program.take_body(program_stream, remaining(ends)).await;
    let mut source_ended = false;
    let mut terminal_sent = false;
    loop {
        match source.recv().await {
            // The code's read fails either way; what it is told says the
            // source went away, not that the body failed.
            None | Some(BodyMessage::Gone) => {
                terminal_sent = streams
                    .write_chunk(
                        local_stream,
                        StreamChunk::Error(boundary::SOURCE_GONE.to_owned()),
                    )
                    .await
                    .is_ok();
                break;
            }
            Some(BodyMessage::Chunk(bytes)) => {
                if streams
                    .write_chunk(local_stream, StreamChunk::Data(bytes))
                    .await
                    .is_err()
                {
                    program.cancel_body(program_stream);
                    break;
                }
            }
            Some(BodyMessage::End) => {
                source_ended = true;
                break;
            }
            Some(BodyMessage::Failure(error)) => {
                terminal_sent = streams
                    .write_chunk(local_stream, StreamChunk::Error(error))
                    .await
                    .is_ok();
                break;
            }
        }
    }
    if source_ended {
        terminal_sent = streams
            .write_chunk(local_stream, StreamChunk::Done)
            .await
            .is_ok();
    }
    // Keep the stream manager's sender until the guest has taken the terminal
    // marker. Otherwise a read holding the receiver out of the table can lose
    // it between two chunks when `close_stream` wins the race.
    if terminal_sent && let Some(sender) = streams.sender(local_stream) {
        drop(sender.reserve_many(sender.max_capacity()).await);
    }
    let consumed_without_handoff =
        streams.host_fed_ended(local_stream) && !streams.was_taken(local_stream);
    streams.finish_engine_host_fed_source(local_stream);
    if consumed_without_handoff {
        program.cancel_body(program_stream);
    }
}

/// The answer of a call the program decides: its first poll drives the call
/// and never settles it.
///
/// The vendored runtime polls a call once inside the code's call
/// (`setup_invoke`, `vendor/openworkers-runtime-v8/src/runtime/bindings/fetch.rs`)
/// and settles there what that poll finds ready. A call the program decides
/// is settled after the code's turn every time, whatever how fast its
/// exchange ran: the first poll sends it (the exchange's task is spawned and
/// its body pumps start, so a call the code does not await is made all the
/// same), what that poll finds ready is held, and the answer wakes itself to
/// be given at the next poll. What the engine answers itself, at once (a
/// `begin` when the request ended, say), is not one of these and is settled
/// inline.
enum SettledLater<'a, T> {
    /// Not polled yet.
    First(OpFuture<'a, T>),
    /// Polled, not ready yet.
    Running(OpFuture<'a, T>),
    /// Ready at the first poll, given at the next (`None` once given).
    Held(Option<T>),
}

impl<T: Unpin> Future for SettledLater<'_, T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<T> {
        let this = &mut *self;
        match this {
            Self::First(_) => {
                let Self::First(mut work) = std::mem::replace(this, Self::Held(None)) else {
                    return Poll::Pending;
                };
                match work.as_mut().poll(context) {
                    Poll::Ready(answer) => {
                        *this = Self::Held(Some(answer));
                        context.waker().wake_by_ref();
                    }
                    Poll::Pending => *this = Self::Running(work),
                }
                Poll::Pending
            }
            Self::Running(work) => work.as_mut().poll(context),
            Self::Held(answer) => answer.take().map_or(Poll::Pending, Poll::Ready),
        }
    }
}

/// Says in an answer that the program never took the body of the call: the
/// glue gives the code's stream back (`$returned`, taken off by the glue).
fn mark_handed_back(answer: Open) -> Open {
    answer.with_member("$returned", Open::TRUE)
}

/// The runtime's level of a printed line, as ours.
fn print_level(level: &LogLevel) -> ConsoleLevel {
    match level {
        LogLevel::Error => ConsoleLevel::Error,
        LogLevel::Warn => ConsoleLevel::Warn,
        LogLevel::Info => ConsoleLevel::Info,
        LogLevel::Log => ConsoleLevel::Log,
        LogLevel::Debug => ConsoleLevel::Debug,
        LogLevel::Trace => ConsoleLevel::Trace,
    }
}

impl OperationsHandler for EngineHostOps {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn handle_binding_invoke(
        &self,
        binding: &str,
        name: &str,
        args: Value,
    ) -> OpFuture<'_, InvokeResult> {
        // A synchronous turn can still be running when its budget expires.
        // Start no new work then. The request's timer ends the worker and
        // cancels its pending callbacks; there is no JS answer to deliver.
        if self.remaining().is_zero() {
            return Box::pin(std::future::pending());
        }
        let mut args = Open::from(args);
        let activity = self.activity();
        let (decision, hold) = call_decision(call_args::take(), &self.call_bounds);
        // Every call of the code's own counts while the request is in flight,
        // after the bounds of a call's arguments and of the calls not yet
        // answered (blackbox/CONTRACT.md, "One request's calls, in all"): one
        // past the request's count is answered `operations` before anything
        // else about it, unless one of those bounds answers it first.
        let (decision, hold) = if binding != boundary::PLATFORM_BINDING && activity.is_in_flight() {
            match (self.call_bounds.count_made(), decision) {
                (Some(word), CallDecision::Size(_) | CallDecision::Missing) => {
                    (CallDecision::WouldRefuse(word.to_owned()), None)
                }
                (_, decision) => (decision, hold),
            }
        } else {
            (decision, hold)
        };
        let platform_call = (binding == boundary::PLATFORM_BINDING)
            .then(|| PlatformCall::of(name))
            .flatten();
        if platform_call == Some(PlatformCall::Begin) {
            if activity.has_ended() {
                return Box::pin(std::future::ready(to_runtime(no_request_answer())));
            }
            if !self.begun.swap(true, Ordering::SeqCst) {
                return Box::pin(std::future::ready(to_runtime(self.begin_answer())));
            }
        }

        if platform_call == Some(PlatformCall::Uncaught) {
            if activity.has_ended() {
                return Box::pin(std::future::ready(to_runtime(no_request_answer())));
            }
            self.failed.store(true, Ordering::SeqCst);
            // Mark the failure synchronously, before the glue completes
            // the runtime's response. A Job supplies no exception details.
            if self.job.is_some() {
                return Box::pin(std::future::ready(to_runtime(said(&OkAnswer { ok: () }))));
            }
            let reason = object_of::<UncaughtArgs>(&args)
                .error
                .map(|error| match self.bundle {
                    Some(bundle) => crate::load::shown(&error, bundle),
                    None => error,
                })
                .unwrap_or_else(|| "a thrown value that cannot be shown".to_owned());
            let host = self;
            return Box::pin(async move {
                host.uncaught(&reason).await;
                to_runtime(said(&OkAnswer { ok: () }))
            });
        }
        let binding_bodies = match activity {
            Activity::InFlight => self.prepare_binding_bodies(binding, name, &mut args),
            Activity::Ended => Vec::new(),
        };
        // The message owns a request id and call names across the boundary;
        // the handler keeps its own request id for other calls. Keep local
        // binding and operation copies across the await to rewrite the answer.
        let call = BindingCall {
            head: CallHead {
                request: self.request.clone(),
                remaining: self.remaining(),
                active: activity,
                binding: binding.to_owned(),
                operation: name.to_owned(),
                decision,
            },
            args,
            permit: None,
        };
        let binding = binding.to_owned();
        let operation = name.to_owned();
        // The bodies the code's own streams are pumped into, by their index
        // among the call's: what became of each is the program's to say, in
        // its answer.
        let pumped: Vec<usize> = binding_bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| matches!(body.description.marker, BodyMarkerKind::Pumped))
            .map(|(index, _)| index)
            .collect();
        // Settled after the code's turn, every time, though its work starts
        // inside the call ([`SettledLater`]).
        Box::pin(async move {
            if self.remaining().is_zero() {
                return std::future::pending().await;
            }
            let exchange = self.program.invoke_said(call, binding_bodies);
            let said = SettledLater::First(exchange).await.answer;
            // A timed-out exchange can return unavailable, and even a
            // first-poll answer can be held until after expiry. Neither
            // may resume the handler or start a stream at that point.
            if self.remaining().is_zero() {
                return std::future::pending().await;
            }
            let handed_back = pumped
                .iter()
                .any(|index| said.fate(*index) == BodyFate::HandedBack);
            let mut answer = said.answer;
            if handed_back {
                answer = mark_handed_back(answer);
            }
            // The engine's request-call bound counts pending answers, not
            // Gateway work that continues feeding or writing a body. On
            // `main`, a Storage file's body pump could keep its call's place
            // after the answer (bounded by the 16 open files per request);
            // the former Gateway guard held that request share through work
            // completion. Here the request-side call ends at its answer.
            drop(hold);
            to_runtime(self.rewrite_stream_answer(&binding, &operation, answer))
        })
    }

    fn handle_fetch(&self, _request: HttpRequest) -> OpFuture<'_, Result<HttpResponse, String>> {
        Box::pin(std::future::ready(Err(
            "outbound fetch is not available to Applications on this platform".to_owned(),
        )))
    }

    fn handle_log(&self, level: LogLevel, mut message: String) {
        let phase = if self.activity().is_in_flight() {
            PrintPhase::Request
        } else if !self.ended.load(Ordering::SeqCst) {
            PrintPhase::Loading
        } else {
            PrintPhase::Ended
        };
        // Cut here, before the message is made: a line of 32 MiB costs the
        // program a message of 64 KiB (the console's glue read no more of
        // it than that and one: vendor/VENDORED.md, patch 59).
        let cut = boundary::cut_line(&mut message, boundary::PRINTED_BYTES);
        let mut event = EngineMessage::Printed {
            level: print_level(&level),
            message,
            phase,
            cut,
        };
        loop {
            match self.events.try_send(event) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.output_failed.store(true, Ordering::SeqCst);
                    return;
                }
                Err(mpsc::error::TrySendError::Full(back)) => {
                    // The request's own deadline: this callback is
                    // synchronous and cannot wait on a timer.
                    if tokio::time::Instant::now() >= self.ends {
                        self.output_failed.store(true, Ordering::SeqCst);
                        return;
                    }
                    event = back;
                    // Park between bounded retries until the program drains
                    // the queue or the request's own deadline ends.
                    thread::park_timeout(Duration::from_millis(1));
                }
            }
        }
    }
}

/// The time left until `ends`: none once it is past.
pub(super) fn remaining(ends: tokio::time::Instant) -> Duration {
    ends.saturating_duration_since(tokio::time::Instant::now())
}

fn call_decision(
    call: Option<call_args::Call>,
    call_bounds: &Arc<RequestCallBounds>,
) -> (CallDecision, Option<crate::call_bounds::RequestCallHold>) {
    match call {
        Some(call_args::Call::Refused) => (CallDecision::Refused, None),
        Some(call_args::Call::WouldRefuse(word)) => {
            (CallDecision::WouldRefuse(word.to_owned()), None)
        }
        Some(call_args::Call::Size { size, reservation }) => (
            CallDecision::Size(size),
            reservation.and_then(|token| call_bounds.take_hold(size, token)),
        ),
        None => (CallDecision::Missing, None),
    }
}

#[cfg(test)]
mod tests {
    //! The counting scan of the call's own bound (vendor/VENDORED.md,
    //! patch 17), which the engine reads a call's arguments with
    //! (`call_args::take`),
    //! is pinned against a walk of the parsed `Value`.
    use openworkers_runtime_v8::runtime::call_args::{BYTES_A_VALUE, VALUES, count_values};
    use serde_json::{Value, json};

    /// The values of `value`, as the contract counts them: each string,
    /// number, boolean, `null`, array and object, and each key.
    fn walk(value: &Value) -> u64 {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 1,
            Value::Array(items) => 1 + items.iter().map(walk).sum::<u64>(),
            Value::Object(fields) => {
                1 + fields.iter().map(|(_, field)| 1 + walk(field)).sum::<u64>()
            }
        }
    }

    fn assert_counted(value: &Value) {
        let text = serde_json::to_string(value).unwrap_or_default();
        assert_eq!(count_values(&text), walk(value), "scan of {text}");
    }

    #[test]
    fn the_scan_counts_what_the_walk_counts() {
        assert_counted(&json!({ "resource": "devops", "sql": "select 1" }));
        assert_eq!(walk(&json!({ "resource": "devops", "sql": "select 1" })), 5);
        assert_counted(&json!([
            "a[1]{b},c",
            "before \" inside",
            "backslash \\\" after",
            "[{},]",
        ]));
        assert_counted(&json!([[], {}, [[], {}], { "a": [] }]));
        assert_counted(&json!([
            1e10,
            -2.5E+3,
            0.5e-1,
            0,
            -0.0,
            true,
            false,
            null,
            "",
            "é",
            "\u{1F600}",
            "\u{FFFD}",
        ]));
        assert_counted(&json!({
            "k\"y": 1,
            "k\\y": 2,
            "k,y": 3,
            "é": 4,
            "": 5
        }));
        assert_eq!(count_values(""), 0);
    }

    #[test]
    fn the_scan_never_recurses_however_deep_the_text() {
        let depth = 200_000;
        let mut text = String::with_capacity(2 * depth);
        for _ in 0..depth {
            text.push('[');
        }
        for _ in 0..depth {
            text.push(']');
        }
        assert_eq!(
            count_values(&text),
            u64::try_from(depth).unwrap_or(u64::MAX),
        );
    }

    #[test]
    fn the_bounds_are_the_contracts_numbers() {
        assert_eq!(BYTES_A_VALUE * VALUES, 8_388_608);
    }
}

#[cfg(test)]
mod settled_later_tests {
    //! When a call the program decides is settled does not depend on how
    //! fast its exchange ran: the runtime's one poll inside the code's call
    //! (the vendored `setup_invoke`) never finds it ready, even when its work
    //! is done, and that poll starts its work.
    use std::future::Future;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Wake, Waker};

    use super::SettledLater;

    #[test]
    fn an_answer_whose_work_is_done_is_not_ready_at_the_first_poll() {
        let mut context = Context::from_waker(Waker::noop());
        let mut answer = SettledLater::First(Box::pin(std::future::ready(7_u32)));
        assert!(
            std::pin::Pin::new(&mut answer)
                .poll(&mut context)
                .is_pending()
        );
        assert!(
            std::pin::Pin::new(&mut answer)
                .poll(&mut context)
                .is_ready()
        );
    }

    /// Counts the wakes it is given.
    struct Wakes(AtomicUsize);

    impl Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn an_answer_ready_at_the_first_poll_wakes_itself_to_be_given_at_the_next() {
        let wakes = Arc::new(Wakes(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wakes));
        let mut context = Context::from_waker(&waker);
        let mut answer = SettledLater::First(Box::pin(std::future::ready(7_u32)));
        assert!(
            std::pin::Pin::new(&mut answer)
                .poll(&mut context)
                .is_pending()
        );
        assert_eq!(wakes.0.load(Ordering::SeqCst), 1);
        assert_eq!(
            std::pin::Pin::new(&mut answer).poll(&mut context),
            std::task::Poll::Ready(7)
        );
    }

    #[test]
    fn the_work_of_an_answer_starts_at_the_first_poll() {
        // What a call the code does not await needs: its exchange begun
        // inside the call, though its answer is given later.
        let mut context = Context::from_waker(Waker::noop());
        let started = Arc::new(AtomicUsize::new(0));
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let counted = Arc::clone(&started);
        let mut answer = SettledLater::First(Box::pin(async move {
            counted.fetch_add(1, Ordering::SeqCst);
            drop(finished.await);
            7_u32
        }));
        assert_eq!(started.load(Ordering::SeqCst), 0);
        assert!(
            std::pin::Pin::new(&mut answer)
                .poll(&mut context)
                .is_pending()
        );
        assert_eq!(
            started.load(Ordering::SeqCst),
            1,
            "started at the first poll"
        );
        assert!(
            std::pin::Pin::new(&mut answer)
                .poll(&mut context)
                .is_pending()
        );
        assert!(finish.send(()).is_ok());
        assert!(
            std::pin::Pin::new(&mut answer)
                .poll(&mut context)
                .is_ready()
        );
        assert_eq!(started.load(Ordering::SeqCst), 1);
    }
}
