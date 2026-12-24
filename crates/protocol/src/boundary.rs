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
use tokio::sync::{mpsc, oneshot};

use crate::application_name::ApplicationName;
use crate::open::Open;
use crate::user::UserId;

/// Fixed queues and per-request runtime limits for one engine pool: what the
/// program asks of an engine process (`wire::EngineConfig` carries them).
#[derive(Clone)]
pub struct PoolLimits {
    pub threads: std::num::NonZeroUsize,
    pub requests_per_thread: usize,
    pub queue_per_thread: usize,
}

pub const APPLICATION_BINDING: &str = "VM";
pub const PLATFORM_BINDING: &str = "__vm_platform";
pub const FETCH_BINDING: &str = "__vm_fetch";
pub const NO_REQUEST_REASON: &str = "no-request";
pub const NO_REQUEST_FIX: &str = "no request in flight: call the platform while handling a request, not at the top level of the script, and not from a timer or a reference kept after the request is over";

/// A body marker that names no stream. Neither table of body streams (the
/// program's, the runtime's `StreamManager`) gives this number out: each
/// advances to a representable next id before it returns the current one.
pub const NO_STREAM_ID: u64 = u64::MAX;

/// The code an engine process exits with when an isolate's heap reached
/// its bound: the program says the process ended for its memory. The
/// runtime's own constant, which the engine crate holds equal to this one
/// when it is built.
pub const OUT_OF_MEMORY_EXIT_CODE: i32 = 120;

/// Maximum calls whose answers one request is waiting for.
pub const REQUEST_CALLS: u64 = 1024;
/// Maximum argument bytes whose answers one request is waiting for.
pub const REQUEST_BYTES: u64 = 16 * 1024 * 1024;
pub const WORD_CALLS: &str = "calls";
pub const WORD_BYTES: &str = "arguments";
/// The word of a call past the request's count of calls in all
/// (`request-operations`).
pub const WORD_OPERATIONS: &str = "operations";
/// The kind of the failure the engine answers when it cannot give the code a
/// body an answer names.
pub const WORD_UNAVAILABLE: &str = "unavailable";

/// The engine's bounded message queue to the program side.
pub const EVENT_CHANNEL_CAPACITY: usize = 256;

/// The signal that a body was first asked for, on the side that waits for
/// it. The vendored runtime says it on a `watch` channel of `bool`
/// (`StreamManager::watch_host_fed_read` answers a receiver), as does the
/// program's table of body streams ([`AskedSignal`]), and each only ever
/// sends `true`; the `bool` is read here and nowhere else, and the program
/// waits on [`BodyAsked::wait`].
pub struct BodyAsked(tokio::sync::watch::Receiver<bool>);

/// The sending side of [`BodyAsked`], held by the program's table of body
/// streams, which gives it ([`AskedSignal::give`]).
pub struct AskedSignal(tokio::sync::watch::Sender<bool>);

/// What a wait for the body to be asked for came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// It was asked for.
    Asked,
    /// The sender was dropped first: it never will be.
    Never,
}

/// A signal not yet given ([`BodyAsked::channel`]): the side that gives it
/// and the side that waits.
pub struct AskedChannel {
    pub signal: AskedSignal,
    pub asked: BodyAsked,
}

impl BodyAsked {
    /// A signal not yet given, and the side that gives it.
    #[must_use]
    pub fn channel() -> AskedChannel {
        let (signal, asked) = tokio::sync::watch::channel(false);
        AskedChannel {
            signal: AskedSignal(signal),
            asked: Self(asked),
        }
    }

    /// The runtime's receiver of a host-fed stream's first read
    /// (`StreamManager::watch_host_fed_read`), as the program waits on it.
    #[must_use]
    pub fn of_runtime(asked: tokio::sync::watch::Receiver<bool>) -> Self {
        Self(asked)
    }

    /// Waits until the body is asked for, or the signal is dropped. No
    /// timeout of its own: its owner ends the wait (rule 7: a joined task).
    pub async fn wait(&mut self) -> Asked {
        match self.0.wait_for(|asked| *asked).await {
            Ok(_) => Asked::Asked,
            Err(_) => Asked::Never,
        }
    }
}

impl AskedSignal {
    /// Gives the signal: the body was asked for. Giving it again does
    /// nothing more.
    pub fn give(&self) {
        self.0.send_replace(true);
    }
}

words! {
    /// The methods of a request Ingress hands Application code: the seven
    /// the runtime's request takes. Any other is refused by Ingress with
    /// `405` before the code runs.
    RequestMethod {
        Get => "GET",
        Post => "POST",
        Put => "PUT",
        Delete => "DELETE",
        Patch => "PATCH",
        Head => "HEAD",
        Options => "OPTIONS",
    }
}

words! {
    /// The operations Application code names in a host call (`env.VM.<name>`),
    /// as the runner hands them to the gateway. Here, and not in the gateway,
    /// because the engine reads two of them too (a body a call takes, a body
    /// an answer gives).
    HostCall {
        Query => "query",
        Execute => "execute",
        Sql => "sql",
        History => "history",
        TxBegin => "tx.begin",
        TxCommit => "tx.commit",
        TxRollback => "tx.rollback",
        Whoami => "whoami",
        Enqueue => "enqueue",
        StorageHead => "storage.head",
        StorageGet => "storage.get",
        StoragePut => "storage.put",
        StorageDelete => "storage.delete",
        StorageList => "storage.list",
    }
}

words! {
    /// What the platform's glue (`__vm_platform`) asks the host: `begin`
    /// (the request's User, once) and `uncaught` (what the code did not
    /// catch). Anything else it names is an operation the host does not know.
    PlatformCall {
        Begin => "begin",
        Uncaught => "uncaught",
    }
}

words! {
    /// The one operation of the fetch binding (`__vm_fetch`).
    FetchCall {
        Fetch => "fetch",
    }
}

words! {
    /// The level of a line Application code printed (`console.error`, ...),
    /// as the log's `printed` record and the Application's Logs write it
    /// (`app_logs` re-exports it).
    ConsoleLevel {
        Error => "error",
        Warn => "warn",
        Info => "info",
        Log => "log",
        Debug => "debug",
        Trace => "trace",
    }
}

/// Whether the request a call was made in is still in flight: a call made
/// after it ended is answered `no-request`, its entry written with no
/// request and no User. The engine says it with each call; the gateway
/// decides by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Activity {
    /// The request is in flight.
    InFlight,
    /// The request has ended.
    Ended,
}

impl Activity {
    pub const fn is_in_flight(self) -> bool {
        matches!(self, Self::InFlight)
    }

    pub const fn has_ended(self) -> bool {
        matches!(self, Self::Ended)
    }
}

/// One header of a request or an answer as the runtime holds it: a name and
/// its value, both text. Written as the pair `[name, value]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "[String; 2]", into = "[String; 2]")]
pub struct HeaderText {
    pub name: String,
    pub value: String,
}

impl From<[String; 2]> for HeaderText {
    fn from([name, value]: [String; 2]) -> Self {
        Self { name, value }
    }
}

impl From<HeaderText> for [String; 2] {
    fn from(header: HeaderText) -> Self {
        [header.name, header.value]
    }
}

/// Body messages always say whether the source ended, failed, or went away.
/// Closing the channel before a terminal message is a source gone, as
/// [`BodyMessage::Gone`] says: never an end, and never a failure of the
/// body.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum BodyMessage {
    Chunk(Bytes),
    /// The source ended cleanly: the body is whole.
    End,
    /// The body itself failed while its request was in flight, said in
    /// words by the side that saw it: the code's stream errored, the
    /// request's body failed under its reader, a bound of the body was
    /// passed. What an operation reading it answers `body-failed`.
    Failure(String),
    /// The source went away without saying it ended or failed: its request
    /// ended (answered, failed, at its limit, the Application disabled), its
    /// engine process ended, the channel or the exchange broke, a side
    /// dropped the stream at the request's end. An operation reading it is
    /// given up, as one whose request ended is; never `body-failed`.
    Gone,
}

/// What a reader that saw the source go away without a word is told: the
/// words of [`BodyMessage::Gone`] where a text is wanted (the runtime's
/// stream, the connection).
pub const SOURCE_GONE: &str = "the body's source went away before its end";

pub type BodyReceiver = mpsc::Receiver<BodyMessage>;

/// A body that cannot be had (no table of streams, nothing under its
/// number, the exchange that would bring it broke or was refused): its
/// source is gone, which its reader is told as [`BodyMessage::Gone`], never
/// as a failure of the body.
#[must_use]
pub fn gone_body() -> BodyReceiver {
    let (sender, receiver) = mpsc::channel(1);
    // The one place of a channel just made: it is free.
    drop(sender.try_send(BodyMessage::Gone));
    receiver
}
pub type BodySender = mpsc::Sender<BodyMessage>;

/// One piece of a body as the vendored runtime streams it: its
/// `RequestBody::Stream` and `ResponseBody::Stream` take a
/// `Receiver<Result<Bytes, String>>`, the `String` being the message a
/// reader of a failed body is told. Written once, here; Ingress, the
/// engine, the runner and `sent` name it.
pub type VendorChunk = Result<Bytes, String>;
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
pub struct EngineApplication {
    pub name: ApplicationName,
    /// The registry id survives Version changes. Only local execution has
    /// no registry row. A temporary Load uses its target's identity too.
    pub id: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VersionKey {
    pub application: EngineApplication,
    pub version: Code,
}

/// Which code of an Application a [`VersionKey`] names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Code {
    /// A Version, by its number: its requests run it.
    Version(u64),
    /// A bundle sent to be made a Version, loaded once with no request
    /// (blackbox/CONTRACT.md, "A Version is made only of a bundle that
    /// loads"), by a number the program gives each load. A run of it is the
    /// load: its top level is run and the handler looked for, no handler is
    /// called, and it ends with [`EngineEnd::Loaded`]. The engine forgets it
    /// when that run ends.
    Load(u64),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VersionCode {
    pub key: VersionKey,
    pub code: String,
}

/// What one request (or one load) may use, taken by the program when the
/// code is given it (blackbox/CONTRACT.md, "Limits per request"): numbers
/// only, nothing of the program's machine.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct EngineLimits {
    /// The longest the request may take, waitUntil work included
    /// (`request-time`).
    pub deadline: Duration,
    /// The CPU time the request may use (`request-cpu`).
    pub cpu: Duration,
    /// The heap of the request's code, and apart from it its buffers
    /// (`ArrayBuffer`s, typed arrays, what a native answers), may each hold
    /// this many mebibytes (`request-memory`): the isolate's heap bound and
    /// its buffer allocator's bound are both made from it.
    pub memory_mib: usize,
    /// The largest response body the code may make (`response-size`).
    pub max_body_bytes: usize,
    /// How many calls the request's code may make to the host, in all
    /// (`request-operations`); the one past it and every later one is
    /// answered `limit` `operations`.
    pub operations: u64,
}

/// Supplied by the scheduler alone, never extracted from an HTTP request.
/// The payload stays encoded until it enters the guest.
#[derive(Clone, Serialize, Deserialize)]
pub struct JobEvent {
    pub id: crate::job::RunId,
    pub name: crate::identifier::JobName,
    pub payload_json: String,
    pub attempt: crate::job::AttemptNumber,
    pub scheduled: String,
}

impl std::fmt::Debug for JobEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobEvent")
            .field("id", &self.id.as_str())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequestHead {
    pub job: Option<Box<JobEvent>>,
    pub request: String,
    pub version: VersionKey,
    pub user_id: UserId,
    pub groups: Vec<String>,
    pub method: RequestMethod,
    pub url: String,
    pub headers: Vec<HeaderText>,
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

/// A host call before its arguments: what the program decides a call on when
/// the engine process has only said how large they are.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallHead {
    pub request: String,
    /// Time left on the engine's request deadline when the binding was
    /// entered. The program records it before deciding the call so
    /// deadline-bound Gateway work has the same request end.
    pub remaining: Duration,
    pub active: Activity,
    pub binding: String,
    pub operation: String,
    pub decision: CallDecision,
}

/// A place the program took for a call at its size, before its arguments
/// came, and holds until the call is answered. What it is is the program's
/// own (the engine's side never makes one).
pub struct Permit(Box<dyn std::any::Any + Send + Sync>);

impl Permit {
    pub fn new<T: std::any::Any + Send + Sync>(held: T) -> Self {
        Self(Box::new(held))
    }

    /// What was held, when it is a `T`.
    pub fn into_held<T: std::any::Any>(self) -> Option<T> {
        self.0.downcast::<T>().ok().map(|held| *held)
    }
}

/// What a program answers a call with, and what it holds for that answer
/// until the answer has been written to the engine process (a result's
/// place among what the program holds of results): given back when this
/// is dropped, after the write.
pub struct HeldAnswer {
    pub answer: CallAnswer,
    pub held: Option<Permit>,
}

impl HeldAnswer {
    /// An answer for which nothing is held.
    pub fn bare(answer: CallAnswer) -> Self {
        Self { answer, held: None }
    }
}

/// What the program decides a call is answered with, and what it holds
/// for it until it has been handed over.
pub struct Given {
    pub answer: Open,
    pub held: Option<Permit>,
}

impl Given {
    /// An answer for which nothing is held.
    pub fn bare(answer: Open) -> Self {
        Self { answer, held: None }
    }
}

/// What the program says to a call's head.
pub enum Admission {
    /// The program answers the call itself: its arguments are not sent.
    Answer(Open),
    /// The program takes the call: its arguments are to be sent, and the
    /// place taken for them, if the program took one, comes with them.
    Take(Option<Permit>),
}

/// A host call with its arguments.
pub struct BindingCall {
    pub head: CallHead,
    /// What Application code passed: of no fixed shape here, read by the
    /// gateway as the operation's own type.
    pub args: Open,
    /// The place [`Program::admit`] took, given back with the arguments.
    pub permit: Option<Permit>,
}

words! {
    /// Which kind of body marker the code handed to the binding: the member
    /// of a call's `body` that names the stream.
    BodyMarkerKind {
        /// A stream the host fed, including a body already read by the code.
        Native => "$native",
        /// A stream the code made itself.
        Pumped => "$pumped",
    }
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

/// What a call did with one body of the code's own it named, said by the
/// program with the call's answer (never inferred from what the engine
/// process has seen of the call so far).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BodyFate {
    /// Never asked for: the call was answered with no work done. The code's
    /// stream is given back as a call never made leaves it (the glue cancels
    /// it and lets go of its reader).
    HandedBack,
    /// The call's: it took the body, or it went on to work without it. The
    /// code's stream stays locked.
    Kept,
}

/// A call's answer and what it did with each body it named, by the body's
/// index among the call's.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallAnswer {
    /// What the code receives.
    pub answer: Open,
    /// One fate for each body of the call, in its order.
    pub bodies: Vec<BodyFate>,
}

impl CallAnswer {
    /// An answer with every one of `bodies` bodies given the same fate.
    pub fn with_every(answer: Open, bodies: usize, fate: BodyFate) -> Self {
        Self {
            answer,
            bodies: vec![fate; bodies],
        }
    }

    /// What the call did with its body at `index`; a body the answer does
    /// not speak of was never asked for.
    pub fn fate(&self, index: usize) -> BodyFate {
        self.bodies
            .get(index)
            .copied()
            .unwrap_or(BodyFate::HandedBack)
    }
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
    pub headers: Vec<HeaderText>,
    pub body: EngineAnswerBody,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineEnd {
    Answered(EngineAnswer),
    Failed,
    /// The engine ended the request at a limit (blackbox/CONTRACT.md, "A
    /// request ended at a limit: what the User is answered").
    Limit(EndLimit),
    Stopped {
        given: bool,
    },
    /// How the load of a bundle ended (the run of a [`Code::Load`]).
    Loaded(LoadEnd),
    /// The engine process ended under the run, and how (said by the
    /// program's side, which sees the process end; a request takes it as
    /// [`EngineEnd::Failed`], a load as the limit it was ended at).
    ProcessEnded(ProcessEnd),
}

/// How an engine process ended under a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessEnd {
    /// Out of memory.
    Memory,
    /// Otherwise.
    Fault,
}

/// How the load of a bundle ended.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum LoadEnd {
    /// The top level ran to its end and a request would find the handler.
    Loaded,
    NotLoaded(NotLoaded),
}

/// Why a bundle did not load (blackbox/CONTRACT.md, "A Version is made only
/// of a bundle that loads: The refusal").
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum NotLoaded {
    /// The runtime could not compile the bundle as a classic script.
    SyntaxError(Thrown),
    /// The top level threw a `ReferenceError` for a name not defined: the
    /// name, when the error's message gives it.
    NotDefined {
        thrown: Thrown,
        name: Option<String>,
    },
    /// The top level threw anything else (the handler's getters included).
    Threw(Thrown),
    /// The load was ended at a limit.
    NotFinished(LoadLimit),
    /// The top level ran to its end and a request would find no handler.
    NoHandler,
}

impl NotLoaded {
    /// The reason the refusal says (rule 12).
    pub fn reason(&self) -> LoadReason {
        match self {
            Self::SyntaxError(_) => LoadReason::SyntaxError,
            Self::NotDefined { .. } => LoadReason::NotDefined,
            Self::Threw(_) => LoadReason::Threw,
            Self::NotFinished(_) => LoadReason::NotFinished,
            Self::NoHandler => LoadReason::NoHandler,
        }
    }

    /// What was thrown, for the reasons that have it.
    pub fn thrown(&self) -> Option<&Thrown> {
        match self {
            Self::SyntaxError(thrown) | Self::Threw(thrown) | Self::NotDefined { thrown, .. } => {
                Some(thrown)
            }
            Self::NotFinished(_) | Self::NoHandler => None,
        }
    }
}

/// The longest an uncaught error's text is kept: in an entry of the
/// Application's logs and in a refused load's `error` (blackbox/CONTRACT.md:
/// 16,384 bytes, cut at a character boundary). The engine cuts a load's
/// error by it, and the program an entry's.
pub const UNCAUGHT_BYTES: usize = 16_384;

/// The longest a line the code printed is in the program's `printed` record
/// (blackbox/CONTRACT.md, "Limits per request: One line of the program's
/// log is bounded"): cut in the engine process, before the message is made.
pub const PRINTED_BYTES: usize = 65_536;

/// Whether a line's text was cut at its bound. A record of the program's
/// says it as `"truncated": true`, there only when it is `Cut`
/// ([`Cut::is_whole`], [`Cut::write_true`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cut {
    #[default]
    Whole,
    Cut,
}

impl Cut {
    /// Whether the text is whole (a record leaves `truncated` out then).
    pub fn is_whole(&self) -> bool {
        *self == Self::Whole
    }

    /// Writes a cut as `true`: the member is left out when the text is
    /// whole, so it is written only for a cut.
    pub fn write_true<S: serde::Serializer>(_: &Self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(true)
    }
}

/// Cuts `text` to at most `bound` bytes at a character's boundary: the one
/// cut of a printed line, an uncaught error and a load's error. What it cuts
/// off is given back (the text's capacity shrinks to its length), so no text
/// travels on with the allocation of the longer one it was.
pub fn cut_line(text: &mut String, bound: usize) -> Cut {
    if text.len() <= bound {
        return Cut::Whole;
    }
    text.truncate(text.floor_char_boundary(bound));
    text.shrink_to_fit();
    Cut::Cut
}

/// A text as [`cut_copy`] kept it, and whether it was cut.
pub struct Kept {
    pub text: String,
    pub cut: Cut,
}

/// [`cut_line`] of a text borrowed: only what is kept is copied.
pub fn cut_copy(text: &str, bound: usize) -> Kept {
    if text.len() <= bound {
        return Kept {
            text: text.to_owned(),
            cut: Cut::Whole,
        };
    }
    let kept = text
        .get(..text.floor_char_boundary(bound))
        .unwrap_or_default();
    Kept {
        text: kept.to_owned(),
        cut: Cut::Cut,
    }
}

/// An error of the load: its text as an Application's log shows an uncaught
/// one (the stack's lines the bundle's), at most [`UNCAUGHT_BYTES`], and
/// where in the bundle it is.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Thrown {
    pub error: String,
    /// None when the runtime cannot say.
    pub place: Option<Place>,
}

/// A place in a bundle: its line and its column, from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub line: u64,
    pub column: u64,
}

words! {
    /// Why a bundle did not load, as the refusal says it.
    LoadReason {
        SyntaxError => "load-syntax-error",
        NotDefined => "load-not-defined",
        Threw => "load-threw",
        NotFinished => "load-not-finished",
        NoHandler => "load-no-handler",
    }
}

words! {
    /// The limit a request was ended at: the word of `x-vm-limit`, of the
    /// `request` record's `limit` and of a Logs entry's record of the
    /// request's own end.
    EndLimit {
        Cpu => "cpu",
        Time => "time",
        Memory => "memory",
        ResponseSize => "response-size",
        ResponseHeaders => "response-headers",
    }
}

words! {
    /// The limit a load was ended at: `fault` when its engine process ended
    /// otherwise while it loaded.
    LoadLimit {
        Cpu => "cpu",
        Time => "time",
        Memory => "memory",
        Fault => "fault",
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineMessage {
    Given,
    Printed {
        level: ConsoleLevel,
        /// At most [`PRINTED_BYTES`], cut in the engine process.
        message: String,
        phase: PrintPhase,
        #[serde(default)]
        cut: Cut,
    },
    Uncaught {
        /// At most [`UNCAUGHT_BYTES`], cut in the engine process.
        reason: String,
        #[serde(default)]
        cut: Cut,
    },
    Ended(EngineEnd),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmitError {
    Busy,
    RetryAfter(u64),
    Stopped,
    NotLoaded,
}

/// How long a Version's code is waited for: the one wait that is made for no
/// request (a Version is loaded once and serves every request after it). The
/// engine (in the program's process or in an engine process, where `wire.rs`
/// says it takes no longer) takes no longer than this to load a Version.
pub const VERSION_LOAD_WAIT: Duration = Duration::from_secs(30);

/// Why an engine did not take a Version's code.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("the engine's Version table stayed full")]
    TableFull,
    #[error("the engine stopped while loading a Version")]
    Stopped,
    /// There is no engine process to give the code to: the wait for a start,
    /// for an end or for room did not come to a process.
    #[error("no engine process to load the Version into: {0}")]
    NoProcess(String),
    #[error("the engine process did not answer the Version in time")]
    TimedOut,
    #[error("the engine channel failed: {0}")]
    ChannelFailed(String),
    #[error("the engine process refused the Version with status {0}")]
    Refused(u16),
    #[error(
        "the engine process answered the Version with something other than its acknowledgement"
    )]
    Malformed,
    /// The engine process the code was for failed to start, or failed in its
    /// first exchange: the request is to be tried again after this many
    /// seconds, and no code ran for it.
    #[error("the Application's engine process is not available; try again in {0} seconds")]
    RetryAfter(u64),
}

words! {
    /// What the program's log says of a Version's code the engine did not
    /// take ([`LoadError::word`], rule 12).
    LoadWord {
        TableFull => "table-full",
        Stopped => "stopped",
        NoProcess => "no-process",
        TimedOut => "timed-out",
        ChannelFailed => "channel-failed",
        Refused => "refused",
        Malformed => "malformed",
        RetryAfter => "retry-after",
    }
}

impl LoadError {
    /// The word the program's log says (rule 12).
    pub fn word(&self) -> LoadWord {
        match self {
            Self::TableFull => LoadWord::TableFull,
            Self::Stopped => LoadWord::Stopped,
            Self::NoProcess(_) => LoadWord::NoProcess,
            Self::TimedOut => LoadWord::TimedOut,
            Self::ChannelFailed(_) => LoadWord::ChannelFailed,
            Self::Refused(_) => LoadWord::Refused,
            Self::Malformed => LoadWord::Malformed,
            Self::RetryAfter(_) => LoadWord::RetryAfter,
        }
    }
}

pub struct SubmitFailure {
    pub reason: SubmitError,
    /// Returned intact when the engine did not accept the request.
    pub request: EngineRequest,
}

/// The program's side of a request. Implementations own the request state.
pub trait Program: Send + Sync {
    /// Decides a call from its head alone, before its arguments are sent
    /// (ADR 0024, "Where a call's bounds are decided"): what needs no
    /// arguments is answered, and the program's own bounds on the call's
    /// size are taken. A program that decides nothing here takes every call.
    fn admit<'a>(&'a self, _head: &'a CallHead) -> ProgramFuture<'a, Admission> {
        Box::pin(std::future::ready(Admission::Take(None)))
    }

    /// One call of Application code, answered with what the code receives.
    fn invoke<'a>(&'a self, call: BindingCall, bodies: Vec<CallBody>) -> ProgramFuture<'a, Open>;

    /// One call, answered with what the code receives and what the call did
    /// with each body it named ([`BodyFate`]). A program that is in the
    /// engine's own process keeps every body it was given.
    fn invoke_said<'a>(
        &'a self,
        call: BindingCall,
        bodies: Vec<CallBody>,
    ) -> ProgramFuture<'a, HeldAnswer> {
        let count = bodies.len();
        Box::pin(async move {
            HeldAnswer::bare(CallAnswer::with_every(
                self.invoke(call, bodies).await,
                count,
                BodyFate::Kept,
            ))
        })
    }

    /// Resolves when the program has decided `calls` of the calls the request
    /// made while it was in flight (each decided once: answered at its head,
    /// or its operation decided with its `host-call` record written). A
    /// program that decides each call as it is made is done at once.
    fn calls_decided(&self, _calls: u64) -> ProgramFuture<'_, ()> {
        Box::pin(std::future::ready(()))
    }

    fn take_body(&self, stream: u64, remaining: Duration) -> ProgramFuture<'_, BodyReceiver>;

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
    /// Gives the engine a Version's code. The wait ends at `deadline`: the
    /// time limit of the request that needs it.
    fn load_version<'a>(
        &'a self,
        code: VersionCode,
        deadline: tokio::time::Instant,
    ) -> EngineFuture<'a, Result<(), LoadError>>;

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

/// What the program answers a call it does not take, or the engine process one
/// it could not put to the program: `{ "error": { "kind": "unavailable" } }`.
pub fn unavailable_answer() -> Open {
    #[derive(Serialize)]
    struct Unavailable {
        error: Kind,
    }
    #[derive(Serialize)]
    struct Kind {
        kind: &'static str,
    }
    let answer = Unavailable {
        error: Kind {
            kind: WORD_UNAVAILABLE,
        },
    };
    // A shape of two fixed members always writes; `null` would be a defect.
    Open::from_typed(&answer).unwrap_or_default()
}

#[cfg(test)]
mod gone_tests {
    use super::{BodyMessage, gone_body};

    #[tokio::test]
    async fn a_body_that_cannot_be_had_says_its_source_is_gone_and_nothing_more() {
        let mut body = gone_body();
        assert!(matches!(body.recv().await, Some(BodyMessage::Gone)));
        assert!(body.recv().await.is_none());
    }
}
