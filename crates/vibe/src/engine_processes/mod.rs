//! The program's side of the engine processes: owns each Application's
//! engine process and the program's side of both HTTP/2 channels (ADR 0024).
//! The engine process's own side is the crate `vibe-engine`; what both say
//! is `vibe-protocol`; how a process is started is `spawn.rs`; its memory
//! limit is `memory.rs`.
//!
//! Who owns what. The [`Manager`] is shared by the engine and by its tasks and
//! owns the table of Applications, the idle sweeper, the tasks that start
//! processes and the memory reader. Each [`EngineProcess`] owns its watcher
//! (the one task that holds the process's [`Child`], ends it, reads its
//! standard error and records its end) and the tasks of its channels and of
//! the requests in flight in it. `Drop` of the engine ends every one of them.

mod memory;
pub(crate) mod spawn;
#[cfg(test)]
mod start_tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use parking_lot::Mutex;
use std::time::Duration;

use bytes::Bytes;
use h2::RecvStream;
use h2::client::SendRequest;
use hyper::{Request, StatusCode};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};

use crate::application_name::ApplicationName;
use crate::boundary::{
    self, Admission, BodyMessage, CallBody, Engine as EngineInterface, EngineEnd,
    EngineEventReceiver, EngineEventSender, EngineFuture, EngineMessage, EngineRequest, LoadError,
    PoolLimits, Program, SubmitError, SubmitFailure, VersionCode,
};
use crate::log;
use crate::open::Open;
use crate::task::OwnedTask;

use self::spawn::{Channel, Child, Exit, ProgramSpawner, SpawnError, Spawned, Spawner};
use vibe_protocol::wire::{
    self, BodyHead, Control, EngineConfig, ExchangeError, Frame, FrameReader, LIMIT_GRACE,
    MAX_BODIES_PER_CALL, MAX_BODY_CHUNK, MAX_CONTROL_BYTES, MAX_FRAME_BYTES, MAX_INLINE_BODY,
    Message, Part, Reply, Route, WireBody, Written, request_head,
};

/// The name of the hidden flag the program is started with as an engine
/// process: written once, here, for both its forms below.
macro_rules! engine_flag {
    () => {
        "vibe-engine"
    };
}

/// The hidden flag as `main`'s command line names it (clap's `long_flag`):
/// `main` hands the process to `vibe_engine::run` when it is given.
pub const ENGINE_FLAG: &str = engine_flag!();

/// The first argument of the program when it is started as an engine process
/// (the one home of this text: the program's `main` reads it as
/// [`ENGINE_FLAG`], and the spawner of [`spawn`] passes it).
pub const ENGINE_ARGUMENT: &str = concat!("--", engine_flag!());

/// The most engine processes at once (chosen by the agent).
const PROCESS_LIMIT: usize = 64;
/// The most requests in flight in one engine process.
const MAX_ACTIVE_REQUESTS: usize = 1024;
/// How long the end of a request waits for the calls it made to be decided,
/// at most (chosen by the agent: the engine process sends their heads before
/// it ends the request, so they come in milliseconds; this is for a process
/// that lost one, and the request's own limit is a bound too).
const LATE_CALLS_WAIT: Duration = Duration::from_secs(5);
/// A process with no request in flight for this long is ended (`idle`).
const IDLE_AFTER: Duration = Duration::from_secs(120);
/// How often the sweeper looks for an idle process.
const SWEEP_EVERY: Duration = Duration::from_secs(1);
/// A process that says no first word within this is ended as a fault.
const FIRST_WORD_WAIT: Duration = Duration::from_secs(5);
/// The program asks each engine process for a sign of life this often.
const SIGN_OF_LIFE_EVERY: Duration = Duration::from_secs(2);
/// A process that has given no sign of life for this long is ended as a fault.
const SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// What `stop` waits at most for a process's end to be recorded after ending it.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How long `end` of a request waits for the engine process to take the message.
const END_MESSAGE_WAIT: Duration = Duration::from_secs(1);
/// How long a command to a watcher is waited for.
const COMMAND_WAIT: Duration = Duration::from_secs(1);
/// How long a process whose channel ended is given to be seen to end by
/// itself before it is ended as a fault.
const EXIT_GRACE: Duration = Duration::from_millis(100);
/// What is read of standard error after the process ended, at most.
const SAID_DRAIN: Duration = Duration::from_millis(50);
/// What is kept of what the process wrote to standard error.
const SAID_BYTES: usize = 4096;
/// The wait after an early fall: 250 ms, doubling, to at most 30 seconds.
const FAULT_WAIT_MIN: Duration = Duration::from_millis(250);
const FAULT_WAIT_MAX: Duration = Duration::from_secs(30);
/// A process that lived this long ends the count of early falls.
const FAULT_STABLE: Duration = Duration::from_secs(60);
/// The most Applications whose early falls are remembered (the oldest go).
const FAULT_TABLE_LIMIT: usize = 1024;
/// The commands waiting for a watcher: an end, and the words of it.
const COMMANDS_QUEUED: usize = 8;

words! {
    /// How an engine process ended, and so what the program's log says
    /// (`reason`).
    End {
        /// No request in flight for [`IDLE_AFTER`].
        Idle => "idle",
        /// Ended to make room for another Application's process.
        Room => "room",
        /// The program is stopping.
        Stopping => "stopping",
        /// Out of memory: the engine's own, or the program's limit.
        Memory => "memory",
        /// Anything else the process did not choose.
        Fault => "fault",
    }
}

impl End {
    /// The text a request lost with the process says (`uncaught`), for the
    /// ends that are a fall.
    fn lost(self) -> Option<&'static str> {
        match self {
            Self::Memory => Some("the Application's process ended: out of memory"),
            Self::Fault => Some("the Application's process ended: a fault"),
            Self::Idle | Self::Room | Self::Stopping => None,
        }
    }
}

enum Command {
    /// End the process, for this reason; `done` says the child was told.
    End {
        why: End,
        done: Option<oneshot::Sender<()>>,
    },
}

// ---- The program's log -------------------------------------------------------

log::record_type! {
    /// An engine process exists for an Application, before it has said
    /// anything.
    ProcessStarted<'a> = "application-process-started", Info {
        application: &'a ApplicationName,
        process: u32,
    }
}

log::record_type! {
    /// No engine process could be started for an Application.
    ProcessNotStarted<'a> = "application-process-not-started", Info {
        application: &'a ApplicationName,
        error: spawn::SpawnWord,
    }
}

words! {
    /// What the program saw of a process it ended as a fault (`error`).
    FaultKind {
        /// No first word in time, or no sign of life.
        Silent => "silent",
        /// One of the two channels ended.
        ChannelClosed => "channel-closed",
        /// One of the two channels broke.
        ChannelFailed => "channel-failed",
        /// The process answered an exchange otherwise than it must, or too
        /// late.
        ExchangeFailed => "exchange-failed",
    }
}

/// The first thing the program saw that made it end a process as a fault.
struct Observation {
    kind: FaultKind,
    detail: String,
}

/// The most of a fault's detail the log keeps.
const DETAIL_CHARS: usize = 512;

log::record_type! {
    /// The program ends an engine process as a fault for something it saw
    /// itself: what it saw, before the process's end is said.
    EngineFault<'a> = "engine-fault", Info {
        application: &'a ApplicationName,
        process: u32,
        error: FaultKind,
        detail: &'a str,
    }
}

log::record_type! {
    /// An engine process ended, and how.
    ProcessEnded<'a> = "application-process-ended", Info {
        application: &'a ApplicationName,
        process: u32,
        reason: End,
        requests: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
        said: &'a str,
    }
}

/// Whether the end of a process has been recorded, and the table is up to
/// date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recorded {
    /// The process lives, or its end is being recorded.
    Pending,
    /// Nothing of the process is left to wait for.
    Done,
}

/// Whether a process has said its first word on the operations channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstWord {
    /// Not yet.
    Awaited,
    /// It has, and was answered.
    Said,
}

// ---- A request's slot in a process --------------------------------------------

/// A request in flight in an engine process. Two places in the events queue
/// are reserved for it when it is made, for the two messages that must reach
/// the runner whatever the queue holds: how the request ended, and, when the
/// process fell, why. Every other message waits for room.
struct RequestSlot {
    request: String,
    events: EngineEventSender,
    uncaught: Mutex<Option<mpsc::OwnedPermit<EngineMessage>>>,
    ended: Mutex<Option<mpsc::OwnedPermit<EngineMessage>>>,
    program: Arc<dyn Program>,
    terminal: AtomicBool,
    /// How many calls the engine process says the request made in flight
    /// (`NOT_SAID` until it says): the request's end is delivered when the
    /// program has decided that many.
    calls: AtomicU64,
    /// When the request is over for good: its limit, and a moment for the
    /// engine process to say how it ended.
    limit: Instant,
}

impl RequestSlot {
    /// The engine process has not said how many calls the request made.
    const NOT_SAID: u64 = u64::MAX;

    fn note_calls(&self, calls: u64) {
        self.calls.store(calls, Ordering::Release);
    }

    /// Waits until the program has decided the calls the engine process says
    /// the request made, or `until`.
    async fn calls_decided(&self, until: Instant) {
        let calls = self.calls.load(Ordering::Acquire);
        if calls == Self::NOT_SAID {
            return;
        }
        let _done = timeout_at(until, self.program.calls_decided(calls)).await;
    }

    fn is_terminal(&self) -> bool {
        self.terminal.load(Ordering::Acquire)
    }

    /// A message of the request, waiting for room in the queue (which the
    /// receiver takes from; the wait goes back to the engine process through
    /// the channel's window). `false` when the request is over or the runner
    /// is gone.
    async fn deliver(&self, message: EngineMessage) -> bool {
        if self.is_terminal() {
            return false;
        }
        self.events.send(message).await.is_ok()
    }

    /// The request's end, once.
    fn end(&self, message: EngineMessage) {
        if self.terminal.swap(true, Ordering::AcqRel) {
            return;
        }
        let permit = self.ended.lock().take();
        if let Some(permit) = permit {
            permit.send(message);
        }
    }

    /// The request is lost with its process, which said why.
    fn fail(&self, text: &'static str, how: crate::boundary::ProcessEnd) {
        if self.is_terminal() {
            return;
        }
        let permit = self.uncaught.lock().take();
        if let Some(permit) = permit {
            permit.send(EngineMessage::Uncaught {
                reason: text.to_owned(),
                cut: crate::boundary::Cut::Whole,
            });
        }
        self.end(EngineMessage::Ended(EngineEnd::ProcessEnded(how)));
    }
}

// ---- An engine process ---------------------------------------------------------

struct EngineProcess {
    application: ApplicationName,
    pid: u32,
    started_at: Instant,
    /// The process said its first word.
    hello: AtomicBool,
    /// The fall of this process has been counted among the Application's early
    /// falls: once, whichever of the start (it saw the process end) and the
    /// watcher (it recorded the end) gets there first.
    fall_counted: AtomicBool,
    /// The process has taken a request to run (it has served something).
    served: AtomicBool,
    /// The first thing the program saw that makes it a fault.
    observed: Mutex<Option<Observation>>,
    requests: Mutex<HashMap<String, Arc<RequestSlot>>>,
    sender: Mutex<Option<SendRequest<Bytes>>>,
    commands: mpsc::Sender<Command>,
    /// How the child ended, as soon as it did.
    exited: watch::Receiver<Option<Exit>>,
    /// The end has been recorded and the table is up to date.
    finished: watch::Receiver<Recorded>,
    /// Requests in flight, and those that have been promised the process.
    claims: AtomicUsize,
    last_activity: Mutex<Instant>,
    /// An end has been asked for (idle, room, stopping, memory, fault).
    ending: AtomicBool,
    /// The tasks of its channels and of its requests.
    tasks: Mutex<Vec<OwnedTask>>,
    watcher: Mutex<Option<OwnedTask>>,
    memory: Mutex<Option<memory::Watch>>,
}

impl EngineProcess {
    fn is_ending(&self) -> bool {
        self.ending.load(Ordering::Acquire) || self.exited.borrow().is_some()
    }

    fn claim(self: &Arc<Self>) -> Lease {
        self.claims.fetch_add(1, Ordering::AcqRel);
        Lease {
            process: Arc::clone(self),
        }
    }

    fn idle_for(&self) -> Duration {
        Instant::now().saturating_duration_since(*self.last_activity.lock())
    }

    /// Asks for the process's end. The first reason asked is the one that
    /// counts. A full queue means an end is already on its way.
    fn end(&self, why: End) {
        self.ending.store(true, Ordering::Release);
        let _queued = self.commands.try_send(Command::End { why, done: None });
    }

    /// Ends the process as a fault the program saw: says what it saw (the
    /// first sighting is the one kept), then asks for the end.
    fn fault(&self, kind: FaultKind, detail: impl AsRef<str>) {
        self.observe(kind, detail.as_ref());
        self.end(End::Fault);
    }

    /// As [`EngineProcess::fault`], and waits until the watcher has told the
    /// child.
    async fn fault_and_wait(&self, kind: FaultKind, detail: impl AsRef<str>) {
        self.observe(kind, detail.as_ref());
        self.end_and_wait(End::Fault).await;
    }

    fn observe(&self, kind: FaultKind, detail: &str) {
        let mut observed = self.observed.lock();
        if observed.is_none() {
            let detail = detail.chars().take(DETAIL_CHARS).collect();
            *observed = Some(Observation { kind, detail });
        }
    }

    /// As [`EngineProcess::end`], and waits (briefly) until the watcher has
    /// told the child.
    async fn end_and_wait(&self, why: End) {
        self.ending.store(true, Ordering::Release);
        let (done, told) = oneshot::channel();
        let queued = self
            .commands
            .try_send(Command::End {
                why,
                done: Some(done),
            })
            .is_ok();
        if queued {
            let _told = timeout(COMMAND_WAIT, told).await;
        }
    }

    fn client(&self) -> Option<SendRequest<Bytes>> {
        self.sender.lock().clone()
    }

    fn own(&self, task: OwnedTask) {
        let mut tasks = self.tasks.lock();
        tasks.retain(|task| !task.is_finished());
        tasks.push(task);
    }

    /// Tells the process that a request is over, best effort: it is a message
    /// of its own, which the process's tasks own.
    fn end_request(self: &Arc<Self>, request: String) {
        let Some(mut sender) = self.client() else {
            return;
        };
        self.own(OwnedTask::spawn(async move {
            let deadline = Instant::now() + END_MESSAGE_WAIT;
            let end = Message::control(Control::End { request });
            let _answered = wire::ask(&mut sender, Route::End, [end], deadline).await;
        }));
    }

    fn insert_request(&self, slot: Arc<RequestSlot>) -> bool {
        let mut requests = self.requests.lock();
        if requests.len() >= MAX_ACTIVE_REQUESTS
            || requests.contains_key(&slot.request)
            || self.is_ending()
        {
            return false;
        }
        // The table is keyed by the id its slot holds too: a few bytes.
        requests.insert(slot.request.clone(), slot);
        true
    }

    fn remove_request(&self, request: &str) {
        self.requests.lock().remove(request);
    }

    /// Lets go of every task of the process (they end with their owner).
    fn drop_tasks(&self) {
        let tasks = std::mem::take(&mut *self.tasks.lock());
        drop(tasks);
        drop(self.memory.lock().take());
    }

    /// The end has been recorded: nothing of the process is left to wait for.
    fn is_finished(&self) -> bool {
        *self.finished.borrow() == Recorded::Done
    }

    async fn wait_finished(&self, deadline: Instant) -> bool {
        let mut finished = self.finished.clone();
        timeout_at(
            deadline,
            finished.wait_for(|finished| *finished == Recorded::Done),
        )
        .await
        .is_ok_and(|result| result.is_ok())
    }
}

/// A request's hold on a process: the process is not idle while it lives.
struct Lease {
    process: Arc<EngineProcess>,
}

impl EngineProcess {
    /// A request let go of the process: it was active until now.
    fn released(&self) {
        *self.last_activity.lock() = Instant::now();
        self.claims.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.process.released();
    }
}

/// What the standard error of a process held last.
#[derive(Default)]
struct SaidTail(Vec<u8>);

impl SaidTail {
    fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
        if self.0.len() > SAID_BYTES {
            let surplus = self.0.len() - SAID_BYTES;
            self.0.drain(..surplus);
        }
    }

    /// The text of it, from the first whole character.
    fn text(&self) -> String {
        let start = self
            .0
            .iter()
            .position(|byte| (byte & 0xC0) != 0x80)
            .unwrap_or(self.0.len());
        String::from_utf8_lossy(self.0.get(start..).unwrap_or_default()).into_owned()
    }
}

async fn read_said(mut said: Box<dyn AsyncRead + Send + Unpin>, tail: Arc<Mutex<SaidTail>>) {
    let mut buffer = [0u8; 1024];
    loop {
        match said.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => {
                if let Some(read) = buffer.get(..read) {
                    tail.lock().push(read);
                }
            }
        }
    }
}

/// The task that holds a process's child until the child ends: it tells the
/// child to end when asked, reads standard error, and records the end.
async fn watch_child(
    manager: Arc<Manager>,
    process: Arc<EngineProcess>,
    mut child: Box<dyn Child>,
    said: Box<dyn AsyncRead + Send + Unpin>,
    mut commands: mpsc::Receiver<Command>,
    exited: watch::Sender<Option<Exit>>,
    finished: watch::Sender<Recorded>,
) {
    let tail = Arc::new(Mutex::new(SaidTail::default()));
    let reader = OwnedTask::spawn(read_said(said, Arc::clone(&tail)));
    let mut requested: Option<End> = None;
    let mut told = false;
    let mut open = true;
    let exit = 'watching: loop {
        let command = {
            let mut ended = child.ended();
            tokio::select! {
                exit = &mut ended => break exit,
                command = commands.recv(), if open => command,
            }
        };
        match command {
            Some(Command::End { why, done }) => {
                if why == End::Fault && !told {
                    // The program saw a channel end or break; a process that
                    // is ending by itself closes its channels a moment before
                    // the system says so. A moment is given for that: a
                    // process that ended by itself is not ended as a fault.
                    let mut ended = child.ended();
                    if let Ok(exit) = timeout(EXIT_GRACE, &mut ended).await {
                        break 'watching exit;
                    }
                }
                requested.get_or_insert(why);
                if !told {
                    told = true;
                    child.end();
                }
                if let Some(done) = done {
                    let _told = done.send(());
                }
            }
            None => {
                open = false;
                requested.get_or_insert(End::Stopping);
                if !told {
                    told = true;
                    child.end();
                }
            }
        }
    };
    exited.send_replace(Some(exit));
    // What is there of standard error, not what a process that holds it open
    // may still write.
    reader.wait(SAID_DRAIN).await;
    let said = tail.lock().text();
    manager.process_ended(&process, exit, requested, &said);
    finished.send_replace(Recorded::Done);
    process.drop_tasks();
}

// ---- The table of Applications ----------------------------------------------------

enum Entry {
    Starting(watch::Receiver<Option<StartResult>>),
    Running(Arc<EngineProcess>),
}

/// How a start ended, for the requests waiting for it.
#[derive(Clone, Copy)]
enum StartResult {
    /// There is a process; the requests take it from the table.
    Started,
    /// No process: try again after this.
    RetryAfter(Duration),
    /// The program is stopping.
    Stopped,
}

struct Backoff {
    failures: u8,
    until: Instant,
}

#[derive(Default)]
struct State {
    entries: HashMap<ApplicationName, Entry>,
    /// Every process that exists, from its start until its end is recorded.
    live: HashMap<u64, Arc<EngineProcess>>,
    faults: HashMap<ApplicationName, Backoff>,
    stopping: bool,
}

impl State {
    /// An early fall of `application`: the wait before it is started again.
    fn note_early_fall(&mut self, application: &ApplicationName) -> Duration {
        let now = Instant::now();
        // A fall is forgotten once its wait and the time a process must live
        // to be stable after it have passed.
        self.faults
            .retain(|_, backoff| !left(backoff.until + FAULT_STABLE).is_zero());
        if self.faults.len() >= FAULT_TABLE_LIMIT
            && let Some(oldest) = self
                .faults
                .iter()
                .min_by_key(|(_, backoff)| backoff.until)
                .map(|(name, _)| name.clone())
        {
            self.faults.remove(&oldest);
        }
        let failures = self.faults.get(application).map_or(0, |b| b.failures);
        let wait = FAULT_WAIT_MIN
            .saturating_mul(1u32 << u32::from(failures.min(7)))
            .min(FAULT_WAIT_MAX);
        self.faults.insert(
            ApplicationName::clone(application),
            Backoff {
                failures: failures.saturating_add(1).min(7),
                until: now + wait,
            },
        );
        wait
    }

    /// The early fall of `process`, counted once however many places see it
    /// (the start that saw it end, the watcher that recorded its end): the
    /// wait before the Application is started again.
    fn note_fall_of(&mut self, process: &EngineProcess) -> Duration {
        if process.fall_counted.swap(true, Ordering::AcqRel) {
            return self
                .fault_wait(&process.application)
                .unwrap_or(FAULT_WAIT_MIN);
        }
        self.note_early_fall(&process.application)
    }

    fn fault_wait(&self, application: &ApplicationName) -> Option<Duration> {
        let backoff = self.faults.get(application)?;
        let remaining = backoff.until.saturating_duration_since(Instant::now());
        (!remaining.is_zero()).then_some(remaining)
    }

    /// The idle process that has been without a request longest, asked to
    /// end for room. Decided under the lock a request takes a process under.
    fn victim(&self) -> Option<Arc<EngineProcess>> {
        let victim = self
            .entries
            .values()
            .filter_map(|entry| match entry {
                Entry::Running(process)
                    if !process.is_ending() && process.claims.load(Ordering::Acquire) == 0 =>
                {
                    Some(process)
                }
                Entry::Running(_) | Entry::Starting(_) => None,
            })
            .min_by_key(|process| *process.last_activity.lock())
            .map(Arc::clone)?;
        victim.end(End::Room);
        Some(victim)
    }

    /// A process that is being ended and holds a place.
    fn being_ended(&self) -> Option<Arc<EngineProcess>> {
        self.entries.values().find_map(|entry| match entry {
            Entry::Running(process) if process.is_ending() => Some(Arc::clone(process)),
            Entry::Running(_) | Entry::Starting(_) => None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
enum EnsureError {
    #[error("every engine process place has a request in flight")]
    Busy,
    #[error("the Application's engine process is not started again yet")]
    Wait(Duration),
    #[error("the program is stopping")]
    Stopped,
    #[error("the request's time limit passed while it waited for its engine process")]
    TimedOut,
}

impl EnsureError {
    fn submit_error(self) -> SubmitError {
        match self {
            Self::Busy => SubmitError::RetryAfter(1),
            Self::Wait(remaining) => SubmitError::RetryAfter(retry_seconds(remaining)),
            Self::Stopped | Self::TimedOut => SubmitError::Stopped,
        }
    }
}

struct Manager {
    state: Mutex<State>,
    spawner: Arc<dyn Spawner>,
    config: ProcessConfig,
    memory: Option<memory::Reader>,
    stopping: watch::Sender<bool>,
    starters: Mutex<Vec<OwnedTask>>,
    sweeper: Mutex<Option<OwnedTask>>,
    next_process: std::sync::atomic::AtomicU64,
    /// The claims of requests that were told their Version is not loaded and
    /// are on their way to give it and run again.
    loans: Mutex<HashMap<String, Loan>>,
}

/// A request's claim on its process, kept from the `run` that was answered
/// "the Version is not loaded" to the `run` that follows the loading, so that
/// the process is not idle, nor ended for room, in between: the request holds
/// one claim from its first `run` to its last (the Version's load takes its
/// own for the moment it is loaded). Bounded: [`LOANS_LIMIT`] at most, and
/// each is given up at the request's own limit.
struct Loan {
    lease: Lease,
    until: Instant,
}

/// The most claims kept between a `run` and the next: a request that is told
/// its Version is not loaded is on its way to load it, and a program takes at
/// most `PROCESS_LIMIT` processes of `MAX_ACTIVE_REQUESTS` requests each; this
/// is four times what one process's requests that are loading at once can be
/// (chosen by the agent). Past it a request keeps no claim, as before.
const LOANS_LIMIT: usize = 4096;

#[derive(Clone)]
struct ProcessConfig {
    threads: usize,
    requests_per_thread: usize,
    queue_per_thread: usize,
}

impl ProcessConfig {
    fn wire(&self, application: &ApplicationName) -> EngineConfig {
        EngineConfig {
            application: ApplicationName::clone(application),
            threads: self.threads,
            requests_per_thread: self.requests_per_thread,
            queue_per_thread: self.queue_per_thread,
        }
    }
}

impl Manager {
    fn lock(&self) -> parking_lot::MutexGuard<'_, State> {
        self.state.lock()
    }

    /// The Application's process, for one request: asks for it to be started
    /// when there is none, and waits (no longer than `deadline`) for a start,
    /// for the end of a process being ended, and for room.
    async fn ensure(
        self: &Arc<Self>,
        application: &ApplicationName,
        deadline: Instant,
    ) -> Result<Lease, EnsureError> {
        enum Wait {
            Start(watch::Receiver<Option<StartResult>>),
            End(Arc<EngineProcess>),
        }
        // Why this loop cannot come round without end: every way round it
        // either waits on something that changes (a start's result, a
        // process's end, bounded by `deadline`) or has just removed what it
        // found wrong from the table. A `Running` entry is removed by the end
        // of its process (`process_ended`, before `finished` is set) and is
        // not inserted for a process that has ended (`start_process`); one
        // that is found finished all the same is removed here.
        loop {
            if left(deadline).is_zero() {
                return Err(EnsureError::TimedOut);
            }
            let wait = {
                let mut state = self.lock();
                if state.stopping {
                    return Err(EnsureError::Stopped);
                }
                if let Some(Entry::Running(process)) = state.entries.get(application)
                    && process.is_finished()
                {
                    state.entries.remove(application);
                    continue;
                }
                match state.entries.get(application) {
                    Some(Entry::Running(process)) => {
                        if process.is_ending() {
                            Wait::End(Arc::clone(process))
                        } else {
                            // Taken under the lock the idle check is made under.
                            return Ok(process.claim());
                        }
                    }
                    Some(Entry::Starting(receiver)) => Wait::Start(receiver.clone()),
                    None => {
                        if let Some(remaining) = state.fault_wait(application) {
                            return Err(EnsureError::Wait(remaining));
                        }
                        if state.entries.len() >= PROCESS_LIMIT {
                            if let Some(process) = state.being_ended() {
                                Wait::End(process)
                            } else if let Some(victim) = state.victim() {
                                Wait::End(victim)
                            } else {
                                return Err(EnsureError::Busy);
                            }
                        } else {
                            let (done, receiver) = watch::channel(None);
                            // The name is shared, not copied (`Arc<str>`).
                            state.entries.insert(
                                ApplicationName::clone(application),
                                Entry::Starting(receiver.clone()),
                            );
                            let manager = Arc::clone(self);
                            let application = ApplicationName::clone(application);
                            let starter = OwnedTask::spawn(async move {
                                let result = manager.start_process(&application).await;
                                done.send_replace(Some(result));
                            });
                            let mut starters = self.starters.lock();
                            starters.retain(|task| !task.is_finished());
                            starters.push(starter);
                            Wait::Start(receiver)
                        }
                    }
                }
            };
            match wait {
                Wait::End(process) => {
                    if !process.wait_finished(deadline).await {
                        return Err(EnsureError::TimedOut);
                    }
                }
                Wait::Start(mut receiver) => {
                    let result = timeout_at(deadline, receiver.wait_for(|result| result.is_some()))
                        .await
                        .map_err(|_| EnsureError::TimedOut)?
                        .map(|result| *result)
                        .map_err(|_| EnsureError::Stopped)?;
                    match result {
                        Some(StartResult::RetryAfter(remaining)) => {
                            return Err(EnsureError::Wait(remaining));
                        }
                        Some(StartResult::Stopped) => return Err(EnsureError::Stopped),
                        Some(StartResult::Started) | None => {}
                    }
                }
            }
        }
    }

    /// Starts the Application's process and waits for its first word.
    async fn start_process(self: &Arc<Self>, application: &ApplicationName) -> StartResult {
        // Starting a process is a fork and an exec: it takes from a fraction
        // of a millisecond to some tens of them when many start at once
        // (measured, debug build, 62 starts), so it is not done on a worker
        // thread of the runtime. The blocking task is waited for here, and
        // when this task ends first the process it makes is ended with the
        // `Spawned` it returns (the child is killed when dropped).
        let spawner = Arc::clone(&self.spawner);
        let name = ApplicationName::clone(application);
        let spawned = match tokio::task::spawn_blocking(move || spawner.spawn(&name))
            .await
            .unwrap_or(Err(SpawnError::Other))
        {
            Ok(spawned) => spawned,
            Err(error) => {
                log::report(&ProcessNotStarted {
                    application,
                    error: error.word(),
                });
                return self.start_failed(application);
            }
        };
        log::report(&ProcessStarted {
            application,
            process: spawned.process,
        });
        let Adopted {
            process,
            requests,
            operations,
        } = self.adopt(application, spawned);

        let mut stopping = self.stopping.subscribe();
        let mut exited = process.exited.clone();
        let first_word = timeout(
            FIRST_WORD_WAIT,
            open_channels(
                Arc::clone(&process),
                requests,
                operations,
                self.config.wire(application),
            ),
        );
        enum Outcome {
            Said,
            Silent,
            Failed(OpenError),
            Ended,
            Stopping,
        }
        let outcome = tokio::select! {
            said = first_word => match said {
                Ok(Ok(())) => Outcome::Said,
                Ok(Err(error)) => Outcome::Failed(error),
                Err(_) => Outcome::Silent,
            },
            _ = exited.wait_for(Option::is_some) => Outcome::Ended,
            _ = stopping.wait_for(|stopping| *stopping) => Outcome::Stopping,
        };
        match outcome {
            Outcome::Said => {
                let (stopped, fell) = {
                    let mut state = self.lock();
                    if state.stopping {
                        state.entries.remove(application);
                        (true, None)
                    } else if process.exited.borrow().is_some() {
                        // It said its word and has ended since: the watcher
                        // may have been through the table already, so no
                        // entry is made for a process that is gone (the
                        // watcher counts its fall: once, by whichever of
                        // the two gets there first, and here before the
                        // request is answered, so that the next request
                        // finds the wait).
                        state.entries.remove(application);
                        (false, Some(state.note_fall_of(&process)))
                    } else {
                        state.entries.insert(
                            ApplicationName::clone(application),
                            Entry::Running(Arc::clone(&process)),
                        );
                        (false, None)
                    }
                };
                if stopped {
                    process.end_and_wait(End::Stopping).await;
                    return StartResult::Stopped;
                }
                if let Some(wait) = fell {
                    return StartResult::RetryAfter(wait);
                }
                StartResult::Started
            }
            Outcome::Silent => {
                process
                    .fault_and_wait(
                        FaultKind::Silent,
                        "no first word within the first-word wait",
                    )
                    .await;
                self.start_failed_of(&process)
            }
            Outcome::Failed(error) => {
                let kind = match error {
                    OpenError::Handshake(_) => FaultKind::ChannelFailed,
                    OpenError::Closed => FaultKind::ChannelClosed,
                };
                process.fault_and_wait(kind, error.to_string()).await;
                self.start_failed_of(&process)
            }
            Outcome::Ended => self.start_failed_of(&process),
            Outcome::Stopping => {
                self.lock().entries.remove(application);
                process.end_and_wait(End::Stopping).await;
                StartResult::Stopped
            }
        }
    }

    /// A start that did not give a process (none could be made): an early
    /// fall.
    fn start_failed(&self, application: &ApplicationName) -> StartResult {
        let mut state = self.lock();
        state.entries.remove(application);
        if state.stopping {
            return StartResult::Stopped;
        }
        StartResult::RetryAfter(state.note_early_fall(application))
    }

    /// A start whose process fell: an early fall, counted once with the
    /// watcher's own count of the same end.
    fn start_failed_of(&self, process: &EngineProcess) -> StartResult {
        let mut state = self.lock();
        state.entries.remove(&process.application);
        if state.stopping {
            return StartResult::Stopped;
        }
        StartResult::RetryAfter(state.note_fall_of(process))
    }

    /// How long a request is to wait before the Application's process is
    /// started again, after a process that served nothing failed in its first
    /// exchange: the process is waited for to have ended (its fall is counted
    /// when it has), and the wait is what the count says.
    async fn failed_start_wait(&self, process: &Arc<EngineProcess>, deadline: Instant) -> Duration {
        // The process is waited for until it is seen to end, at most
        // `STOP_WAIT` and never past the request's own limit.
        process
            .wait_finished(deadline.min(Instant::now() + STOP_WAIT))
            .await;
        self.lock()
            .fault_wait(&process.application)
            .unwrap_or(FAULT_WAIT_MIN)
    }

    /// Makes the process of a child that exists, and its watcher.
    fn adopt(self: &Arc<Self>, application: &ApplicationName, spawned: Spawned) -> Adopted {
        let Spawned {
            process: pid,
            requests,
            operations,
            said,
            child,
        } = spawned;
        let (commands, command_receiver) = mpsc::channel(COMMANDS_QUEUED);
        let (exited_sender, exited) = watch::channel(None);
        let (finished_sender, finished) = watch::channel(Recorded::Pending);
        let now = Instant::now();
        let process = Arc::new(EngineProcess {
            application: ApplicationName::clone(application),
            pid,
            started_at: now,
            hello: AtomicBool::new(false),
            fall_counted: AtomicBool::new(false),
            served: AtomicBool::new(false),
            observed: Mutex::new(None),
            requests: Mutex::new(HashMap::new()),
            sender: Mutex::new(None),
            commands,
            exited,
            finished,
            claims: AtomicUsize::new(0),
            last_activity: Mutex::new(now),
            ending: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
            watcher: Mutex::new(None),
            memory: Mutex::new(None),
        });
        if let Some(reader) = &self.memory {
            let weak = Arc::downgrade(&process);
            let watch = reader.watch(
                pid,
                self.config.threads,
                Arc::new(move || {
                    if let Some(process) = weak.upgrade() {
                        process.end(End::Memory);
                    }
                }),
            );
            *process.memory.lock() = Some(watch);
        }
        let id = self.next_process.fetch_add(1, Ordering::Relaxed);
        self.lock().live.insert(id, Arc::clone(&process));
        let watcher = OwnedTask::spawn(watch_child(
            Arc::clone(self),
            Arc::clone(&process),
            child,
            said,
            command_receiver,
            exited_sender,
            finished_sender,
        ));
        *process.watcher.lock() = Some(watcher);
        Adopted {
            process,
            requests,
            operations,
        }
    }

    /// A process has ended, and how: says so, answers its requests, and makes
    /// the table and the count of early falls right. Called once, by the
    /// watcher.
    fn process_ended(
        &self,
        process: &Arc<EngineProcess>,
        exit: Exit,
        requested: Option<End>,
        said: &str,
    ) {
        let out_of_memory = exit == Exit::Code(crate::boundary::OUT_OF_MEMORY_EXIT_CODE);
        let end = match requested {
            Some(End::Memory) => End::Memory,
            Some(End::Fault) | None if out_of_memory => End::Memory,
            Some(why) => why,
            None => End::Fault,
        };
        let slots = {
            let mut requests = process.requests.lock();
            requests.drain().map(|(_, slot)| slot).collect::<Vec<_>>()
        };
        let lost = slots.iter().filter(|slot| !slot.is_terminal()).count();
        for slot in slots {
            match end.lost() {
                Some(text) => slot.fail(
                    text,
                    if end == End::Memory {
                        crate::boundary::ProcessEnd::Memory
                    } else {
                        crate::boundary::ProcessEnd::Fault
                    },
                ),
                None => slot.end(EngineMessage::Ended(EngineEnd::Failed)),
            }
        }
        // What the program saw, when it is what ended the process.
        let observed = process.observed.lock().take();
        if end == End::Fault
            && requested == Some(End::Fault)
            && let Some(observed) = observed
        {
            log::report(&EngineFault {
                application: &process.application,
                process: process.pid,
                error: observed.kind,
                detail: &observed.detail,
            });
        }
        // The program ended it at the limit: the system's word is not said.
        let by_the_program = requested == Some(End::Memory);
        let (code, signal) = match exit {
            _ if by_the_program => (None, None),
            Exit::Code(code) => (Some(code), None),
            Exit::Signal(signal) => (None, Some(signal)),
        };
        log::report(&ProcessEnded {
            application: &process.application,
            process: process.pid,
            reason: end,
            requests: lost,
            code,
            signal,
            said,
        });

        // It lived long enough to be stable when no time is left before then.
        let stable = left(process.started_at + FAULT_STABLE).is_zero();
        let mut state = self.lock();
        state.live.retain(|_, live| !Arc::ptr_eq(live, process));
        let held = matches!(
            state.entries.get(&process.application),
            Some(Entry::Running(current)) if Arc::ptr_eq(current, process)
        );
        if held {
            state.entries.remove(&process.application);
        }
        if stable {
            state.faults.remove(&process.application);
        } else if end.lost().is_some() && process.hello.load(Ordering::Acquire) {
            // One that never said its first word is the start's to count;
            // one the start saw end is counted once, by whichever came first.
            state.note_fall_of(process);
        }
    }

    /// Keeps `lease` for the request `request` until its next `run` or `until`.
    fn lend(&self, request: &str, lease: Lease, until: Instant) {
        let mut loans = self.loans.lock();
        if loans.len() < LOANS_LIMIT || loans.contains_key(request) {
            // The id is a few bytes, owned by the table for as long as the
            // loan is.
            loans.insert(request.to_owned(), Loan { lease, until });
        }
    }

    /// The claim kept for `request`, when its process is still there to be
    /// run in.
    fn take_loan(&self, request: &str) -> Option<Lease> {
        let loan = self.loans.lock().remove(request)?;
        (!loan.lease.process.is_ending()).then_some(loan.lease)
    }

    /// Ends the processes that have had no request in flight for long enough,
    /// and lets go of the claims whose request is over.
    fn sweep_idle(&self) {
        // A claim given up here drops with the table's lock held: dropping
        // it takes no lock of the table.
        self.loans
            .lock()
            .retain(|_, loan| !left(loan.until).is_zero());
        let state = self.lock();
        for entry in state.entries.values() {
            if let Entry::Running(process) = entry
                && !process.is_ending()
                && process.claims.load(Ordering::Acquire) == 0
                && process.idle_for() >= IDLE_AFTER
            {
                process.end(End::Idle);
            }
        }
    }

    /// The program is stopping: no process is started or taken from now on,
    /// and the starts under way end their own.
    fn mark_stopping(&self) {
        self.lock().stopping = true;
        self.stopping.send_replace(true);
    }

    /// Lets go of every task, and so ends every process.
    fn abort_all(&self) {
        self.sweeper.lock().take();
        let starters = std::mem::take(&mut *self.starters.lock());
        drop(starters);
        self.loans.lock().clear();
        let live = std::mem::take(&mut self.lock().live);
        for process in live.into_values() {
            process.drop_tasks();
            let watcher = process.watcher.lock().take();
            drop(watcher);
        }
    }
}

/// A process made of a child that exists, and the program's ends of its two
/// channels, which the start opens.
struct Adopted {
    process: Arc<EngineProcess>,
    requests: Box<dyn Channel>,
    operations: Box<dyn Channel>,
}

/// Why the two channels did not give a first word.
#[derive(Debug, thiserror::Error)]
enum OpenError {
    #[error("a channel could not be opened: {0}")]
    Handshake(#[from] h2::Error),
    #[error("a channel ended before the first word")]
    Closed,
}

/// Opens the two channels on a process's ends and waits for its first word.
async fn open_channels(
    process: Arc<EngineProcess>,
    requests: Box<dyn Channel>,
    operations: Box<dyn Channel>,
    expected: EngineConfig,
) -> Result<(), OpenError> {
    let (sender, mut connection) = wire::client_builder()
        .handshake::<_, Bytes>(requests)
        .await?;
    let ping_pong = connection.ping_pong();
    let expected = Arc::new(expected);
    let operations_connection = wire::operations_server_builder(&expected)
        .handshake::<_, Bytes>(operations)
        .await?;
    *process.sender.lock() = Some(sender);

    let driven = Arc::clone(&process);
    process.own(OwnedTask::spawn(async move {
        // The channel ended: the process does not answer any more.
        match connection.await {
            Ok(()) => driven.fault(FaultKind::ChannelClosed, "the requests channel ended"),
            Err(error) => driven.fault(
                FaultKind::ChannelFailed,
                format!("the requests channel failed: {error}"),
            ),
        }
    }));
    let (hello_sender, mut hello) = watch::channel(FirstWord::Awaited);
    let serving = Arc::clone(&process);
    process.own(OwnedTask::spawn(serve_operations(
        operations_connection,
        serving,
        expected,
        hello_sender,
    )));
    // The first word. A process that ends first is the caller's to see; every
    // sender gone before it was said is a channel that closed, not a word.
    if hello
        .wait_for(|said| *said == FirstWord::Said)
        .await
        .is_err()
    {
        return Err(OpenError::Closed);
    }
    process.hello.store(true, Ordering::Release);
    if let Some(mut ping_pong) = ping_pong {
        let asking = Arc::clone(&process);
        process.own(OwnedTask::spawn(async move {
            let mut last_sign = Instant::now();
            // Paced: a question every `SIGN_OF_LIFE_EVERY`, one at a time.
            let mut every =
                tokio::time::interval_at(Instant::now() + SIGN_OF_LIFE_EVERY, SIGN_OF_LIFE_EVERY);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every.tick().await;
                let asked = timeout_at(
                    last_sign + SILENCE_LIMIT,
                    ping_pong.ping(h2::Ping::opaque()),
                )
                .await;
                match asked {
                    Ok(Ok(_)) => last_sign = Instant::now(),
                    Ok(Err(error)) => {
                        asking.fault(
                            FaultKind::ChannelFailed,
                            format!("a sign of life could not be asked for: {error}"),
                        );
                        return;
                    }
                    Err(_) => {
                        asking.fault(
                            FaultKind::Silent,
                            "no sign of life within the silence limit",
                        );
                        return;
                    }
                }
            }
        }));
    }
    Ok(())
}

// ---- The engine --------------------------------------------------------------------

pub(crate) struct ProcessEngine {
    manager: Arc<Manager>,
}

impl ProcessEngine {
    /// The engine, starting the program's own executable `executable` for each
    /// Application.
    pub fn start(limits: &PoolLimits, executable: std::path::PathBuf) -> std::io::Result<Self> {
        Ok(Self::with_spawner(
            Arc::new(ProgramSpawner::new(executable)),
            limits,
        ))
    }

    /// The engine with the processes started by `spawner`.
    pub(crate) fn with_spawner(spawner: Arc<dyn Spawner>, limits: &PoolLimits) -> Self {
        let (stopping, _) = watch::channel(false);
        let manager = Arc::new(Manager {
            state: Mutex::new(State::default()),
            spawner,
            config: ProcessConfig {
                threads: limits.threads.get(),
                requests_per_thread: limits.requests_per_thread,
                queue_per_thread: limits.queue_per_thread,
            },
            memory: memory::Reader::start(),
            stopping,
            starters: Mutex::new(Vec::new()),
            sweeper: Mutex::new(None),
            next_process: std::sync::atomic::AtomicU64::new(0),
            loans: Mutex::new(HashMap::new()),
        });
        let sweeping = Arc::clone(&manager);
        *manager.sweeper.lock() = Some(OwnedTask::spawn(async move {
            // Paced, not waiting for anything: a look every `SWEEP_EVERY`.
            let mut every = tokio::time::interval_at(Instant::now() + SWEEP_EVERY, SWEEP_EVERY);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every.tick().await;
                sweeping.sweep_idle();
            }
        }));
        Self { manager }
    }
}

impl EngineInterface for ProcessEngine {
    fn load_version<'a>(
        &'a self,
        code: VersionCode,
        deadline: Instant,
    ) -> EngineFuture<'a, Result<(), LoadError>> {
        Box::pin(async move {
            let lease = self
                .manager
                .ensure(&code.key.application, deadline)
                .await
                .map_err(|error| match error.submit_error() {
                    SubmitError::RetryAfter(seconds) => LoadError::RetryAfter(seconds),
                    SubmitError::Busy | SubmitError::Stopped | SubmitError::NotLoaded => {
                        LoadError::NoProcess(error.to_string())
                    }
                })?;
            let process = Arc::clone(&lease.process);
            match load_version(&process, code, deadline).await {
                Ok(()) => Ok(()),
                // The request's own limit passed while the process was asked:
                // that ends the request, not the process (a process that does
                // not answer is found by its sign of life).
                Err(ExchangeError::TimedOut) => Err(LoadError::TimedOut),
                // The process cannot take the Version now (its table stayed
                // full, it is stopping, its own wait passed), or says that it
                // failed: a wait, or a failure of this request, and the
                // process goes on.
                Err(ExchangeError::Refused(StatusCode::SERVICE_UNAVAILABLE)) => {
                    Err(LoadError::RetryAfter(1))
                }
                Err(ExchangeError::Refused(StatusCode::INTERNAL_SERVER_ERROR)) => Err(
                    LoadError::Refused(StatusCode::INTERNAL_SERVER_ERROR.as_u16()),
                ),
                Err(error) => {
                    // An answer that cannot be right (a malformed reply, a
                    // status nothing sends, a channel that failed) leaves the
                    // process in a state nobody knows.
                    process.fault(
                        FaultKind::ExchangeFailed,
                        format!("exchange /version: {error}"),
                    );
                    if process.served.load(Ordering::Acquire) {
                        return Err(LoadError::from(error));
                    }
                    // The first exchange with a process that has served
                    // nothing failed: the start failed, not the request.
                    let wait = self.manager.failed_start_wait(&process, deadline).await;
                    Err(LoadError::RetryAfter(retry_seconds(wait)))
                }
            }
        })
    }

    fn run<'a>(
        &'a self,
        request: EngineRequest,
        program: Arc<dyn Program>,
    ) -> EngineFuture<'a, Result<EngineEventReceiver, SubmitFailure>> {
        Box::pin(async move {
            let deadline = request_deadline(request.head.limits.deadline);
            // A request that was told "not loaded" and has had its Version
            // loaded since comes back to the process it kept its claim on.
            let lease = match self.manager.take_loan(&request.head.request) {
                Some(lease) => lease,
                None => match self
                    .manager
                    .ensure(&request.head.version.application, deadline)
                    .await
                {
                    Ok(lease) => lease,
                    Err(error) => {
                        return Err(SubmitFailure {
                            reason: error.submit_error(),
                            request,
                        });
                    }
                },
            };
            let process = Arc::clone(&lease.process);

            let (events, receiver) = mpsc::channel(boundary::EVENT_CHANNEL_CAPACITY);
            let (Ok(uncaught), Ok(ended)) = (
                events.clone().try_reserve_owned(),
                events.clone().try_reserve_owned(),
            ) else {
                return Err(SubmitFailure {
                    reason: SubmitError::Stopped,
                    request,
                });
            };
            // The slot owns the request's id for as long as the request is in
            // the process's table; the request is kept whole, to be given back
            // if the process does not take it. The id is a few bytes.
            let slot = Arc::new(RequestSlot {
                request: request.head.request.clone(),
                events,
                uncaught: Mutex::new(Some(uncaught)),
                ended: Mutex::new(Some(ended)),
                program,
                terminal: AtomicBool::new(false),
                calls: AtomicU64::new(RequestSlot::NOT_SAID),
                limit: deadline + LIMIT_GRACE,
            });
            if !process.insert_request(Arc::clone(&slot)) {
                return Err(SubmitFailure {
                    reason: SubmitError::Busy,
                    request,
                });
            }

            match send_run(&process, &request, deadline).await {
                Ok(stream) => {
                    process.served.store(true, Ordering::Release);
                    let receiving = Arc::clone(&process);
                    process.own(OwnedTask::spawn(receive_events(
                        receiving,
                        slot,
                        lease,
                        stream,
                        deadline + LIMIT_GRACE,
                    )));
                    Ok(receiver)
                }
                Err(RunFailure::Refused(reason)) => {
                    process.remove_request(&slot.request);
                    if reason == SubmitError::NotLoaded {
                        // The request is on its way to give the process its
                        // Version and come back: it keeps its claim.
                        self.manager.lend(&slot.request, lease, deadline);
                    }
                    Err(SubmitFailure { reason, request })
                }
                // The request's own limit passed while the process was asked:
                // that ends the request, not the process. The process may
                // yet start the request: it is told the request is over.
                Err(RunFailure::Broken(ExchangeError::TimedOut)) => {
                    process.remove_request(&slot.request);
                    process.end_request(slot.request.clone());
                    Err(SubmitFailure {
                        reason: SubmitError::Stopped,
                        request,
                    })
                }
                Err(RunFailure::Broken(error)) => {
                    process.fault(FaultKind::ExchangeFailed, format!("exchange /run: {error}"));
                    if process.served.load(Ordering::Acquire) {
                        // The process does not take the request: it ends, and
                        // the request, still in its table, is lost with it.
                        return Ok(receiver);
                    }
                    // The first request of a process that has served nothing:
                    // the start failed, and no code ran for the request.
                    process.remove_request(&slot.request);
                    let wait = self.manager.failed_start_wait(&process, deadline).await;
                    Err(SubmitFailure {
                        reason: SubmitError::RetryAfter(retry_seconds(wait)),
                        request,
                    })
                }
            }
        })
    }

    fn end(&self, request: String) {
        self.manager.loans.lock().remove(&request);
        let process = {
            let state = self.manager.lock();
            state.entries.values().find_map(|entry| match entry {
                Entry::Running(process) if process.requests.lock().contains_key(&request) => {
                    Some(Arc::clone(process))
                }
                Entry::Running(_) | Entry::Starting(_) => None,
            })
        };
        if let Some(process) = process {
            process.end_request(request);
        }
    }

    fn stop(&self, limit: Duration) -> EngineFuture<'_, bool> {
        Box::pin(async move {
            let deadline = Instant::now() + limit;
            self.manager.mark_stopping();
            drop(self.manager.sweeper.lock().take());
            // Every process there is, ended, until none is left or the limit
            // is reached. A start that is under way ends its own.
            loop {
                let live = self
                    .manager
                    .lock()
                    .live
                    .values()
                    .cloned()
                    .collect::<Vec<_>>();
                if live.is_empty() {
                    break;
                }
                for process in &live {
                    process.end(End::Stopping);
                }
                for process in &live {
                    if !process
                        .wait_finished(deadline.min(Instant::now() + STOP_WAIT))
                        .await
                    {
                        break;
                    }
                }
                if left(deadline).is_zero() {
                    break;
                }
            }
            let stopped = self.manager.lock().live.is_empty();
            self.manager.abort_all();
            stopped
        })
    }
}

impl Drop for ProcessEngine {
    fn drop(&mut self) {
        self.manager.mark_stopping();
        self.manager.abort_all();
    }
}

/// The time left before `deadline`: none once it has passed.
fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn retry_seconds(remaining: Duration) -> u64 {
    let seconds = remaining.as_secs();
    if remaining.subsec_nanos() > 0 {
        seconds.saturating_add(1).max(1)
    } else {
        seconds.max(1)
    }
}

// ---- Exchanges on the requests channel -------------------------------------------------

enum RunFailure {
    /// The process said no, for a reason the request is answered with.
    Refused(SubmitError),
    /// The exchange failed or timed out: the process is not right.
    Broken(ExchangeError),
}

impl From<ExchangeError> for RunFailure {
    fn from(error: ExchangeError) -> Self {
        Self::Broken(error)
    }
}

async fn load_version(
    process: &Arc<EngineProcess>,
    code: VersionCode,
    deadline: Instant,
) -> Result<(), ExchangeError> {
    let mut sender = process.client().ok_or(ExchangeError::NoChannel)?;
    // The Version's code is the message's bytes, moved and not copied.
    let question = Message::with(
        Frame::Control(Control::LoadVersion { key: code.key }),
        Bytes::from(code.code.into_bytes()),
    );
    let reply = wire::ask_one(
        &mut sender,
        Route::Version,
        question,
        MAX_CONTROL_BYTES,
        deadline,
    )
    .await?;
    match reply.frame {
        Frame::Reply(Reply::Acknowledged) => Ok(()),
        _ => Err(ExchangeError::Malformed),
    }
}

async fn send_run(
    process: &Arc<EngineProcess>,
    request: &EngineRequest,
    deadline: Instant,
) -> Result<RecvStream, RunFailure> {
    let mut sender = process.client().ok_or(ExchangeError::NoChannel)?;
    let mut head = request_head(request);
    // What the process is told is the time the request has left.
    head.head.limits.deadline = left(deadline);
    let mut messages = vec![Message::control(Control::Run(head))];
    if let boundary::RequestBody::Bytes(bytes) = &request.body {
        if bytes.len() > MAX_INLINE_BODY {
            return Err(RunFailure::Refused(SubmitError::Stopped));
        }
        // The pieces share the request's bytes: `Bytes` is counted, not copied.
        messages.extend(wire::pieces(bytes));
    }
    let response = wire::ask(&mut sender, Route::Run, messages, deadline).await?;
    match response.status() {
        StatusCode::OK => Ok(response.into_body()),
        StatusCode::CONFLICT => Err(RunFailure::Refused(SubmitError::NotLoaded)),
        StatusCode::SERVICE_UNAVAILABLE => {
            let retry_after = response
                .headers()
                .get(hyper::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            Err(RunFailure::Refused(match retry_after {
                Some(seconds) => SubmitError::RetryAfter(seconds),
                None => SubmitError::Busy,
            }))
        }
        status => Err(ExchangeError::Refused(status).into()),
    }
}

/// Reads a request's events from the process and gives them to the runner,
/// every one of them, waiting for room. Ends with the request.
async fn receive_events(
    process: Arc<EngineProcess>,
    slot: Arc<RequestSlot>,
    lease: Lease,
    mut stream: RecvStream,
    until: Instant,
) {
    enum Over {
        Ended,
        RunnerGone,
        Broken,
        Limit,
    }
    let mut reader = FrameReader::new(MAX_FRAME_BYTES);
    let over = loop {
        match timeout_at(until, reader.next(&mut stream)).await {
            Ok(Ok(Some(Message {
                frame: Frame::Event(event),
                bytes,
            }))) => {
                if let Some(calls) = event.calls() {
                    slot.note_calls(calls);
                    continue;
                }
                // An answer's body made whole follows its head in pieces,
                // bounded as a request's body is.
                let bytes = match event.body_length() {
                    None => bytes,
                    Some(length) if !bytes.is_empty() || length > MAX_INLINE_BODY => {
                        break Over::Broken;
                    }
                    Some(length) => {
                        match timeout_at(until, wire::read_pieces(&mut reader, &mut stream, length))
                            .await
                        {
                            Ok(Ok(body)) => body,
                            Ok(Err(_)) => break Over::Broken,
                            Err(_) => break Over::Limit,
                        }
                    }
                };
                let Ok(event) = event.join(bytes) else {
                    break Over::Broken;
                };
                if matches!(event, EngineMessage::Ended(_)) {
                    // The request's end is said when the program has decided
                    // every call the request made while it was in flight, so
                    // that each has its record before the request's own
                    // (blackbox/CONTRACT.md, "A call the code made is
                    // decided, awaited or not"). A call the code awaited is
                    // decided already; nothing is waited for then.
                    slot.calls_decided(until.min(Instant::now() + LATE_CALLS_WAIT))
                        .await;
                    slot.end(event);
                    break Over::Ended;
                }
                if !slot.deliver(event).await {
                    break Over::RunnerGone;
                }
            }
            Ok(_) => break Over::Broken,
            Err(_) => break Over::Limit,
        }
    };
    match over {
        Over::Ended | Over::RunnerGone => process.remove_request(&slot.request),
        Over::Limit => {
            slot.end(EngineMessage::Ended(EngineEnd::Failed));
            process.remove_request(&slot.request);
        }
        // The process closed the stream without saying how the request ended:
        // it is not right. It ends, and takes the request with it.
        Over::Broken => {
            if !slot.is_terminal() {
                process.fault(
                    FaultKind::ExchangeFailed,
                    "the request's events ended without saying how the request ended",
                );
            }
        }
    }
    drop(lease);
}

// ---- What the engine process asks of the program ---------------------------------------

async fn serve_operations(
    mut connection: h2::server::Connection<Box<dyn Channel>, Bytes>,
    process: Arc<EngineProcess>,
    expected: Arc<EngineConfig>,
    hello: watch::Sender<FirstWord>,
) {
    let mut handlers = JoinSet::new();
    // The order the streams were opened in, which is the order the calls
    // were made in: kept until each call is admitted.
    let line = wire::Line::default();
    loop {
        tokio::select! {
            accepted = connection.accept() => {
                let (request, sender) = match accepted {
                    Some(Ok(accepted)) => accepted,
                    Some(Err(error)) => {
                        process.fault(
                            FaultKind::ChannelFailed,
                            format!("the operations channel failed: {error}"),
                        );
                        break;
                    }
                    None => {
                        process.fault(
                            FaultKind::ChannelClosed,
                            "the operations channel ended",
                        );
                        break;
                    }
                };
                let process = Arc::clone(&process);
                let expected = Arc::clone(&expected);
                let hello = hello.clone();
                let turn = line.join();
                handlers.spawn(async move {
                    handle_operation(request, sender, process, expected, hello, turn).await;
                });
            }
            Some(_) = handlers.join_next(), if !handlers.is_empty() => {}
        }
    }
    handlers.shutdown().await;
}

async fn handle_operation(
    request: Request<RecvStream>,
    mut response_sender: h2::server::SendResponse<Bytes>,
    process: Arc<EngineProcess>,
    expected: Arc<EngineConfig>,
    hello: watch::Sender<FirstWord>,
    turn: wire::Turn,
) {
    let route = Route::of(request.uri().path());
    let mut input = request.into_body();
    let mut reader = FrameReader::new(MAX_CONTROL_BYTES);
    let first = timeout(FIRST_WORD_WAIT, reader.next(&mut input)).await;
    let Ok(Ok(Some(Message {
        frame: Frame::Control(control),
        ..
    }))) = first
    else {
        let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        return;
    };
    // Every question but a call is small: it is read to its end before it is
    // answered, so that the answer never comes before its question has ended.
    if !matches!(control, Control::Invoke { .. })
        && wire::read_end(&mut reader, &mut input, FIRST_WORD_WAIT)
            .await
            .is_err()
    {
        let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        return;
    }
    // Only a call keeps its turn: any other question passes it at once.
    let mut turn = Some(turn);
    if !matches!(control, Control::Invoke { .. }) {
        turn = None;
    }
    match control {
        Control::Hello { version } if route == Some(Route::Hello) => {
            if version != wire::PROTOCOL_VERSION {
                let _sent = wire::send_status(&mut response_sender, StatusCode::UPGRADE_REQUIRED);
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            // Said once, when the process begins: the one copy of the config.
            let reply = Message::reply(Reply::Hello(EngineConfig::clone(&expected)));
            if matches!(
                wire::respond(&mut response_sender, reply, deadline).await,
                Ok(Written::Done)
            ) {
                hello.send_replace(FirstWord::Said);
            }
        }
        Control::Invoke { call, bodies } if route == Some(Route::Invoke) => {
            if bodies.len() > MAX_BODIES_PER_CALL {
                let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
                return;
            }
            let Some(slot) = request_slot(&process, &call.request) else {
                let _sent = wire::send_status(&mut response_sender, StatusCode::NOT_FOUND);
                return;
            };
            handle_invoke(call, bodies, slot, input, reader, response_sender, turn).await;
        }
        Control::TakeBody {
            request,
            stream,
            remaining,
        } if route == Some(Route::TakeBody) => {
            let Some(slot) = request_slot(&process, &request) else {
                let _sent = wire::send_status(&mut response_sender, StatusCode::NOT_FOUND);
                return;
            };
            let deadline = request_deadline(remaining);
            let Ok(mut output) = wire::begin(&mut response_sender) else {
                return;
            };
            let mut source = slot.program.take_body(stream, remaining).await;
            loop {
                // A source that closed without a word, or the request's time
                // past, is a source gone: never a failure of the body.
                let message = match timeout_at(deadline, source.recv()).await {
                    Ok(Some(message)) => message,
                    Ok(None) | Err(_) => BodyMessage::Gone,
                };
                let terminal = !matches!(message, BodyMessage::Chunk(_));
                if let BodyMessage::Chunk(bytes) = &message
                    && bytes.len() > MAX_BODY_CHUNK
                {
                    output.reset(h2::Reason::PROTOCOL_ERROR);
                    return;
                }
                // The body's end is the last message and ends the stream.
                let wire::BodyParts { head, bytes } = BodyHead::split(message);
                let message = Message::with(Frame::BodyMessage(head), bytes);
                let part = if terminal { Part::Last } else { Part::More };
                if !matches!(
                    output.put(&message, part, deadline).await,
                    Ok(Written::Done)
                ) || terminal
                {
                    return;
                }
            }
        }
        Control::CancelBody { request, stream } if route == Some(Route::CancelBody) => {
            if let Some(slot) = request_slot(&process, &request) {
                slot.program.cancel_body(stream);
                let _written = wire::respond(
                    &mut response_sender,
                    Message::reply(Reply::Acknowledged),
                    slot.limit,
                )
                .await;
            } else {
                let _sent = wire::send_status(&mut response_sender, StatusCode::NOT_FOUND);
            }
        }
        Control::EndPuts { request } if route == Some(Route::EndPuts) => {
            if let Some(slot) = request_slot(&process, &request) {
                slot.program.end_puts().await;
                let _written = wire::respond(
                    &mut response_sender,
                    Message::reply(Reply::Acknowledged),
                    slot.limit,
                )
                .await;
            } else {
                let _sent = wire::send_status(&mut response_sender, StatusCode::NOT_FOUND);
            }
        }
        _ => {
            let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        }
    }
}

fn request_slot(process: &EngineProcess, request: &str) -> Option<Arc<RequestSlot>> {
    process
        .requests
        .lock()
        .get(request)
        .cloned()
        .filter(|slot| !slot.terminal.load(Ordering::Acquire))
}

/// A call's arguments, parsed. Arguments of more than a window are parsed
/// where they do not hold an async worker.
async fn parse_arguments(bytes: Bytes) -> Option<Open> {
    const PARSED_IN_PLACE: usize = 64 * 1024;
    if bytes.len() <= PARSED_IN_PLACE {
        return crate::open::read_any(&bytes).ok();
    }
    tokio::task::spawn_blocking(move || crate::open::read_any(&bytes).ok())
        .await
        .ok()
        .flatten()
}

/// How long the exchange of a call whose request's time is over stays open
/// for its operation's answer: a bound on a fault of the program's own, not
/// on Application code. An operation still under way at its request's end
/// is given up then (blackbox/CONTRACT.md, "Limits per request: When a
/// request ends, what it left under way is ended"): a statement is
/// cancelled, ended from outside past the grace (`executor::GRACE`, 2 s),
/// which takes at most `executor::END_FROM_OUTSIDE` (5 s); a put and an
/// outbound call end at once. Its entry is written then. This is that, with
/// room: past it the exchange is let go (the operation's own task, which
/// holds what the call holds, is the gateway's and ends by itself). Until
/// stage B of the ticket on limits per request it was 60 seconds, the
/// operation's own time.
const OPERATION_GRACE: Duration = Duration::from_secs(15);

/// Whether an invoke exchange's answer has been written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answered {
    Not,
    Yes,
}

/// What handing one body message to its consumer came to: delivered, the
/// consumer gone (the message back), or the time up.
type Delivered =
    Result<Result<(), mpsc::error::SendError<BodyMessage>>, tokio::time::error::Elapsed>;

/// One body message on its way to its consumer, within a time: the one
/// waiting at a time on an invoke exchange.
struct Delivery {
    /// The body's index among the call's.
    index: usize,
    sending: std::pin::Pin<Box<dyn std::future::Future<Output = Delivered> + Send>>,
}

impl Delivery {
    fn start(
        index: usize,
        sender: mpsc::Sender<BodyMessage>,
        message: BodyMessage,
        until: Instant,
    ) -> Self {
        Self {
            index,
            sending: Box::pin(async move { timeout_at(until, sender.send(message)).await }),
        }
    }
}

/// The program's side of one body of a call: where the pieces the engine
/// process sends go, and whether more are due.
struct BodyFeed {
    /// Where the pieces go; `None` once the body's consumer is gone, or the
    /// body has none (it carries no chunks).
    sender: Option<mpsc::Sender<BodyMessage>>,
    /// More messages of this body are due from the engine process.
    due: bool,
}

impl BodyFeed {
    /// More of this body is due, and its consumer still wants it.
    fn wanted(&self) -> bool {
        self.due
            && self
                .sender
                .as_ref()
                .is_some_and(|sender| !sender.is_closed())
    }

    /// Starts handing `message` to the body's consumer, within `until`;
    /// none when the body has no consumer any more (its message is read
    /// from the stream and dropped).
    fn deliver(&self, index: usize, message: BodyMessage, until: Instant) -> Option<Delivery> {
        // A sender is a handle on the channel, cloned for the one delivery.
        let sender = self.sender.clone()?;
        Some(Delivery::start(index, sender, message, until))
    }

    /// What a delivery came to. Delivered: a terminal message ends the
    /// body. The consumer gone, or the message not taken within the
    /// request's time: the body is done with for good (its consumer sees its
    /// source gone, and nothing after the message not taken ever reaches
    /// it); the call's other bodies go on.
    fn settle(&mut self, delivered: &Delivered) {
        match delivered {
            Ok(Ok(())) => {
                if !self.due {
                    self.sender = None;
                }
            }
            Ok(Err(_)) | Err(_) => self.sender = None,
        }
    }
}

/// One host call. Its head says how large its arguments are and the program
/// decides on that alone: it answers the call without having read the
/// arguments, or tells the engine process to send them. The answer may come
/// before the question has ended, rightly.
///
/// One rule for what the call becomes when the engine process lets go of it
/// (its request ended, or its time did): this exchange does not cut the
/// operation; the request's end gives it up where it runs (the gateway's
/// one signal of a request's end). It goes on until it answers, bounded
/// past the request's limit by [`OPERATION_GRACE`]; what is written to the engine process after it let
/// go is nothing, and bodies whose pieces are not coming are not failed, for a
/// body that stops because its request ended is not a body that failed (the
/// operation says `request-ended` itself). The operation's task is owned: it
/// ends with this handler.
async fn handle_invoke(
    head: boundary::CallHead,
    bodies: Vec<WireBody>,
    slot: Arc<RequestSlot>,
    mut input: RecvStream,
    mut reader: FrameReader,
    mut response_sender: h2::server::SendResponse<Bytes>,
    turn: Option<wire::Turn>,
) {
    let deadline = request_deadline(head.remaining);
    let sends_arguments = matches!(
        head.decision,
        boundary::CallDecision::Size(_) | boundary::CallDecision::Missing
    );
    // The call is admitted in the order it was made in: what admission takes
    // at once (a place among the request's open bodies) is taken in that
    // order, and the call after this one goes on when this one's admission
    // has taken what it takes without waiting.
    let mut turn = turn;
    if let Some(turn) = turn.as_mut() {
        turn.wait(deadline).await;
    }
    let admitted = {
        let mut admission = std::pin::pin!(slot.program.admit(&head));
        let first = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(admission.as_mut(), cx))
        })
        .await;
        drop(turn);
        match first {
            std::task::Poll::Ready(admitted) => Ok(admitted),
            std::task::Poll::Pending => timeout_at(deadline, admission).await,
        }
    };
    let permit = match admitted {
        Ok(Admission::Take(permit)) => permit,
        Ok(Admission::Answer(answer)) => {
            // Answered at its head: no body of the call was asked for.
            let answer = boundary::CallAnswer::with_every(
                answer,
                bodies.len(),
                boundary::BodyFate::HandedBack,
            );
            let _written = wire::respond(
                &mut response_sender,
                Message::reply(Reply::Answer(answer)),
                deadline,
            )
            .await;
            return;
        }
        Err(_) => {
            let _sent = wire::send_status(&mut response_sender, StatusCode::GATEWAY_TIMEOUT);
            return;
        }
    };
    let Ok(mut output) = wire::begin(&mut response_sender) else {
        return;
    };
    let mut input_ended = !sends_arguments;
    let mut args = Open::default();
    if sends_arguments {
        if !matches!(
            output
                .put(&Message::reply(Reply::Go), Part::More, deadline)
                .await,
            Ok(Written::Done)
        ) {
            return;
        }
        let arguments = match timeout_at(deadline, reader.next(&mut input)).await {
            Ok(Ok(Some(Message {
                frame: Frame::Arguments,
                bytes,
            }))) => parse_arguments(bytes).await,
            Ok(_) | Err(_) => None,
        };
        let Some(arguments) = arguments else {
            output.reset(h2::Reason::PROTOCOL_ERROR);
            return;
        };
        args = arguments;
    }

    let (reply_sender, mut replies) = mpsc::channel(MAX_BODIES_PER_CALL + 1);
    let mut handoff_tasks = JoinSet::new();
    let mut call_bodies = Vec::with_capacity(bodies.len());
    let mut feeds = Vec::with_capacity(bodies.len());

    for (index, body) in bodies.into_iter().enumerate() {
        let (handoff_sender, handoff_receiver) = oneshot::channel();
        let (chunk_sender, chunk_receiver) = mpsc::channel(17);
        feeds.push(BodyFeed {
            sender: body.carries_chunks.then_some(chunk_sender),
            due: body.carries_chunks,
        });
        call_bodies.push(CallBody {
            description: body.description,
            chunks: body.carries_chunks.then_some(chunk_receiver),
            handoff: Some(handoff_sender),
        });
        let replies = reply_sender.clone();
        handoff_tasks.spawn(async move {
            if let Ok(handoff) = handoff_receiver.await {
                let _sent = replies.send(Reply::Handoff { index, handoff }).await;
            }
        });
    }
    drop(reply_sender);

    let call = boundary::BindingCall { head, args, permit };
    let program = Arc::clone(&slot.program);
    let (answer_sender, mut answer_receiver) = oneshot::channel();
    // The operation's task: owned here, so that it ends with this handler.
    let _invoke = OwnedTask::spawn(async move {
        let answer = program.invoke_said(call, call_bodies).await;
        let _sent = answer_sender.send(answer);
    });

    let mut answer = None;
    // What the program holds for the answer (a result's place among the
    // results held), given back once the answer is written or the exchange
    // is given up: when this handler ends at the latest.
    let mut held_for_answer = None;
    let mut invoke_done = false;
    let mut answered = Answered::Not;
    let mut malformed = false;
    // The engine process let go of the exchange (its request ended, its time
    // passed, or the stream broke): nothing is written to it, nothing more is
    // read from it, and the operation goes on.
    let mut engine_gone = false;
    // The bound on this handler: the request's limit while it is under way,
    // then what the operation is given to end.
    let mut until = deadline;
    let mut past_limit = false;
    // The one body message being handed to its consumer, if any: no frame
    // is read while it waits (the consumer's room is the exchange's), and
    // the answer and the replies are not made to wait for it.
    let mut delivery: Option<Delivery> = None;
    loop {
        if engine_gone {
            // The engine process let go of the exchange: the bodies it was
            // still sending will not come. Their readers are let go now, and
            // see their sources gone (a closed channel), which an operation
            // takes as given up with its request, never as a failed body.
            delivery = None;
            for feed in &mut feeds {
                feed.sender = None;
            }
        }
        if malformed {
            break;
        }
        if invoke_done && handoff_tasks.is_empty() && answered == Answered::Not {
            if !engine_gone {
                while let Ok(reply) = replies.try_recv() {
                    match output.put(&Message::reply(reply), Part::More, until).await {
                        Ok(Written::Done) => {}
                        Ok(Written::Closed) => {
                            engine_gone = true;
                            break;
                        }
                        Err(_) => {
                            malformed = true;
                            break;
                        }
                    }
                }
            }
            if !engine_gone && !malformed {
                // The answer is the last message the program writes on the
                // exchange, said when it is known: not when the question
                // has ended (a put the host has answered with an error
                // settles the code's promise at once).
                if let Some(answer) = answer.take()
                    && output
                        .put(&Message::reply(Reply::Answer(answer)), Part::Last, until)
                        .await
                        .is_err()
                {
                    malformed = true;
                }
            }
            // Written, or not to be: what was held for it is given back.
            drop(held_for_answer.take());
            answered = Answered::Yes;
            continue;
        }
        // Answered, and every body the call sends has ended (its end, its
        // failure, its source gone), will not come, or is wanted by nobody
        // (a body the call did not take: its consumer let go before the
        // answer, and the engine process is told by the exchange's end, so
        // that the code's stream is not drained for nothing): the exchange
        // is over.
        // A body still being sent when the answer came goes on to its end
        // (blackbox/CONTRACT.md, "Outbound calls", "Time").
        if answered == Answered::Yes
            && (engine_gone
                || (delivery.is_none() && (input_ended || !feeds.iter().any(BodyFeed::wanted))))
        {
            break;
        }
        tokio::select! {
            frame = reader.next(&mut input), if !input_ended && !engine_gone && delivery.is_none() => {
                match frame {
                    Ok(Some(Message { frame: Frame::Body { index, message: head }, bytes })) => {
                        let Ok(message) = head.join(bytes) else {
                            malformed = true;
                            continue;
                        };
                        let Some(feed) = feeds.get_mut(index) else {
                            malformed = true;
                            continue;
                        };
                        if !feed.due {
                            malformed = true;
                            continue;
                        }
                        match &message {
                            BodyMessage::Chunk(bytes) if bytes.len() <= MAX_BODY_CHUNK => {}
                            BodyMessage::Chunk(_) => {
                                malformed = true;
                                continue;
                            }
                            BodyMessage::End | BodyMessage::Failure(_) | BodyMessage::Gone => {
                                feed.due = false;
                            }
                        }
                        // A body whose consumer is gone, or that was cut, is
                        // still read from the stream, to its end, and what it
                        // says is dropped.
                        delivery = feed.deliver(index, message, until);
                    }
                    Ok(Some(_)) => {
                        malformed = true;
                    }
                    Ok(None) => {
                        input_ended = true;
                        // Every body ended with its own message, or the
                        // engine process let go of the exchange.
                        if feeds.iter().any(|feed| feed.due) {
                            engine_gone = true;
                        }
                    }
                    Err(_) => {
                        input_ended = true;
                        engine_gone = true;
                    }
                }
            }
            delivered = async {
                match delivery.as_mut() {
                    Some(delivery) => delivery.sending.as_mut().await,
                    None => std::future::pending().await,
                }
            }, if delivery.is_some() => {
                let index = delivery.take().map_or(usize::MAX, |delivery| delivery.index);
                if let Some(feed) = feeds.get_mut(index) {
                    feed.settle(&delivered);
                }
            }
            result = &mut answer_receiver, if !invoke_done => {
                invoke_done = true;
                // The operation's task ended without an answer: what it did
                // with the bodies is not known, so they stay the call's.
                let boundary::HeldAnswer { answer: said, held } = result.unwrap_or_else(|_| {
                    boundary::HeldAnswer::bare(boundary::CallAnswer::with_every(
                        boundary::unavailable_answer(),
                        feeds.len(),
                        boundary::BodyFate::Kept,
                    ))
                });
                answer = Some(said);
                held_for_answer = held;
            }
            Some(reply) = replies.recv(), if !engine_gone && answered == Answered::Not => {
                match output.put(&Message::reply(reply), Part::More, until).await {
                    Ok(Written::Done) => {}
                    Ok(Written::Closed) => engine_gone = true,
                    Err(_) => malformed = true,
                }
            }
            Some(_) = handoff_tasks.join_next(), if !handoff_tasks.is_empty() => {}
            () = tokio::time::sleep_until(until) => {
                if past_limit {
                    break;
                }
                // The request's limit: the engine process has let go, and the
                // operation is given its own time to end. A message still
                // waiting for its consumer is not delivered, and its body is
                // cut (above).
                past_limit = true;
                engine_gone = true;
                until = deadline
                    .checked_add(OPERATION_GRACE)
                    .unwrap_or(deadline);
            }
        }
    }
    handoff_tasks.abort_all();
    handoff_tasks.shutdown().await;
    if malformed {
        output.reset(h2::Reason::PROTOCOL_ERROR);
    }
}

/// The deadline of a request that has `remaining` left, by this process's
/// clock.
fn request_deadline(remaining: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(remaining).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::{BodyFeed, SaidTail, retry_seconds};
    use bytes::Bytes;
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio::time::Instant;
    use vibe_protocol::boundary::BodyMessage;

    /// A body message its consumer does not take within the request's time
    /// ends that body: the consumer reads what it was given before, then
    /// its source gone, and nothing sent after the hole ever reaches it.
    #[tokio::test(start_paused = true)]
    async fn a_message_not_taken_in_time_ends_its_body_for_good() {
        let (sender, mut receiver) = mpsc::channel(1);
        let mut feed = BodyFeed {
            sender: Some(sender),
            due: true,
        };
        let until = Instant::now() + Duration::from_secs(5);
        let chunk = |text: &'static str| BodyMessage::Chunk(Bytes::from_static(text.as_bytes()));

        // The first fills the consumer's room.
        let mut first = feed.deliver(0, chunk("a"), until).expect("a consumer");
        let delivered = first.sending.as_mut().await;
        feed.settle(&delivered);
        assert!(feed.sender.is_some());

        // The second waits for room that never comes; the time passes.
        let mut second = feed.deliver(0, chunk("b"), until).expect("a consumer");
        let delivered = second.sending.as_mut().await;
        assert!(delivered.is_err(), "the time passed: {delivered:?}");
        drop(second);
        feed.settle(&delivered);

        // What comes after the hole is read from the stream and dropped.
        assert!(feed.deliver(0, chunk("c"), until).is_none());
        assert!(feed.deliver(0, BodyMessage::End, until).is_none());

        // The consumer reads the prefix, then its source gone.
        let mut read = Vec::new();
        while let Some(message) = receiver.recv().await {
            read.push(message);
        }
        assert!(
            matches!(read.as_slice(), [BodyMessage::Chunk(bytes)] if bytes.as_ref() == b"a"),
            "{read:?}"
        );
    }

    #[test]
    fn retry_after_rounds_up_to_a_whole_second() {
        assert_eq!(retry_seconds(Duration::from_millis(1)), 1);
        assert_eq!(retry_seconds(Duration::from_secs(2)), 2);
        assert_eq!(retry_seconds(Duration::from_millis(2001)), 3);
    }

    #[test]
    fn what_was_said_never_starts_in_the_middle_of_a_character() {
        let mut tail = SaidTail::default();
        tail.push("é".repeat(3000).as_bytes());
        let text = tail.text();
        assert!(text.len() <= 4096);
        assert!(text.chars().all(|character| character == 'é'));
    }
}
