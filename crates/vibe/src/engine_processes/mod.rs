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

mod invoke;
mod memory;
mod recovery;
mod requests;
pub(crate) mod spawn;
#[cfg(test)]
mod start_tests;
mod transfer;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use parking_lot::Mutex;
use std::time::Duration;

use bytes::Bytes;
use h2::client::SendRequest;
use hyper::StatusCode;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};

use crate::application_name::ApplicationName;
use crate::boundary::EngineApplication;
use crate::boundary::{
    Engine as EngineInterface, EngineEventReceiver, EngineFuture, EngineRequest, LoadError,
    PoolLimits, Program, SubmitError, SubmitFailure, VersionCode,
};
use crate::log;
use crate::task::OwnedTask;

use self::spawn::{Channel, Child, Exit, ProgramSpawner, SpawnError, Spawned, Spawner};
use vibe_protocol::wire::{self, Control, EngineConfig, ExchangeError, Message, Route};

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

// ---- An engine process ---------------------------------------------------------

struct EngineProcess {
    application: EngineApplication,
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
    requests: requests::Table,
    parsers: Arc<invoke::Parsers>,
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
    /// One task per channel and one for the sign of life.
    tasks: Mutex<Vec<OwnedTask>>,
    ends: Mutex<JoinSet<()>>,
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
        if !self.is_ending() {
            tasks.push(task);
        }
    }

    /// Best effort. Allow one active table's worth of end messages. A full
    /// set drops further notifications, as does a channel that has ended.
    fn end_request(&self, request: String) {
        let Some(mut sender) = self.client() else {
            return;
        };
        let mut ends = self.ends.lock();
        while ends.try_join_next().is_some() {}
        if self.is_ending() || ends.len() >= requests::MAX_ACTIVE_REQUESTS {
            return;
        }
        ends.spawn(async move {
            let deadline = Instant::now() + END_MESSAGE_WAIT;
            let end = Message::control(Control::End { request });
            let _answered = wire::ask(&mut sender, Route::End, [end], deadline).await;
        });
    }

    /// Lets go of every task of the process (they end with their owner).
    fn drop_tasks(&self) {
        let tasks = std::mem::take(&mut *self.tasks.lock());
        drop(tasks);
        self.ends.lock().abort_all();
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

#[derive(Default)]
struct State {
    entries: HashMap<EngineApplication, Entry>,
    /// Every process that exists, from its start until its end is recorded.
    live: HashMap<u64, Arc<EngineProcess>>,
    restarts: recovery::Restarts,
    stopping: bool,
}

impl State {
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
    forks: Mutex<JoinSet<()>>,
    parsers: Arc<invoke::Parsers>,
    sweeper: Mutex<Option<OwnedTask>>,
    next_process: AtomicU64,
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
    fn wire(&self, application: &EngineApplication) -> EngineConfig {
        EngineConfig {
            application: EngineApplication::clone(application),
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
        application: &EngineApplication,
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
                        if let Some(remaining) = state.restarts.wait(application) {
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
                                EngineApplication::clone(application),
                                Entry::Starting(receiver.clone()),
                            );
                            let manager = Arc::clone(self);
                            let application = EngineApplication::clone(application);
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

    /// A blocking fork owns the child until the starter takes it. The set
    /// is shared across retries, so a stalled fork still occupies a place.
    async fn spawn(&self, application: &ApplicationName) -> Result<Spawned, SpawnError> {
        let (send, receive) = oneshot::channel();
        {
            let mut forks = self.forks.lock();
            while forks.try_join_next().is_some() {}
            if forks.len() >= PROCESS_LIMIT {
                return Err(SpawnError::Resources);
            }
            let spawner = Arc::clone(&self.spawner);
            let name = ApplicationName::clone(application);
            #[expect(
                clippy::disallowed_methods,
                reason = "owner: engine manager forks; bound: PROCESS_LIMIT until child handoff or disposal"
            )]
            let _worker = forks.spawn_blocking(move || {
                if !send.is_closed() {
                    // An abandoned result drops the child and ends it.
                    let _delivered = send.send(spawner.spawn(&name));
                }
            });
        }
        timeout(FIRST_WORD_WAIT, receive)
            .await
            .map_err(|_| SpawnError::Other)?
            .map_err(|_| SpawnError::Other)?
    }

    /// Starts the Application's process and waits for its first word.
    async fn start_process(self: &Arc<Self>, application: &EngineApplication) -> StartResult {
        let spawned = match self.spawn(&application.name).await {
            Ok(spawned) => spawned,
            Err(error) => {
                log::report(&ProcessNotStarted {
                    application: &application.name,
                    error: error.word(),
                });
                return self.start_failed(application);
            }
        };
        let Some(Adopted {
            process,
            requests,
            operations,
        }) = self.adopt(application, spawned)
        else {
            return StartResult::Stopped;
        };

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
                        (false, Some(state.restarts.note_fall_of(&process)))
                    } else {
                        state.entries.insert(
                            EngineApplication::clone(application),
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
    fn start_failed(&self, application: &EngineApplication) -> StartResult {
        let mut state = self.lock();
        state.entries.remove(application);
        if state.stopping {
            return StartResult::Stopped;
        }
        StartResult::RetryAfter(state.restarts.note_early_fall(application))
    }

    /// A start whose process fell: an early fall, counted once with the
    /// watcher's own count of the same end.
    fn start_failed_of(&self, process: &EngineProcess) -> StartResult {
        let mut state = self.lock();
        state.entries.remove(&process.application);
        if state.stopping {
            return StartResult::Stopped;
        }
        StartResult::RetryAfter(state.restarts.note_fall_of(process))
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
        self.lock().restarts.after_fall(&process.application)
    }

    /// Makes the process of a child that exists, and its watcher.
    fn adopt(
        self: &Arc<Self>,
        application: &EngineApplication,
        spawned: Spawned,
    ) -> Option<Adopted> {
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
            application: EngineApplication::clone(application),
            pid,
            started_at: now,
            hello: AtomicBool::new(false),
            fall_counted: AtomicBool::new(false),
            served: AtomicBool::new(false),
            observed: Mutex::new(None),
            requests: requests::Table::default(),
            parsers: Arc::clone(&self.parsers),
            sender: Mutex::new(None),
            commands,
            exited,
            finished,
            claims: AtomicUsize::new(0),
            last_activity: Mutex::new(now),
            ending: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
            ends: Mutex::new(JoinSet::new()),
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
        // Publish the watcher with the child under the same lock that
        // prevents a late starter from escaping shutdown.
        let mut state = self.lock();
        if state.stopping {
            state.entries.remove(application);
            return None;
        }
        log::report(&ProcessStarted {
            application: &application.name,
            process: pid,
        });
        state.live.insert(id, Arc::clone(&process));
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
        Some(Adopted {
            process,
            requests,
            operations,
        })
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
        let lost = process.requests.end_all(end);
        // What the program saw, when it is what ended the process.
        let observed = process.observed.lock().take();
        if end == End::Fault
            && requested == Some(End::Fault)
            && let Some(observed) = observed
        {
            log::report(&EngineFault {
                application: &process.application.name,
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
            application: &process.application.name,
            process: process.pid,
            reason: end,
            requests: lost,
            code,
            signal,
            said,
        });

        let mut state = self.lock();
        state.live.retain(|_, live| !Arc::ptr_eq(live, process));
        let held = matches!(
            state.entries.get(&process.application),
            Some(Entry::Running(current)) if Arc::ptr_eq(current, process)
        );
        if held {
            state.entries.remove(&process.application);
        }
        state.restarts.ended(process, end);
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
    fn take_loan(&self, request: &str, application: &EngineApplication) -> Option<Lease> {
        let mut loans = self.loans.lock();
        if &loans.get(request)?.lease.process.application != application {
            return None;
        }
        let loan = loans.remove(request)?;
        (!left(loan.until).is_zero() && !loan.lease.process.is_ending()).then_some(loan.lease)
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
        self.forks.lock().abort_all();
        self.loans.lock().clear();
        let live = std::mem::take(&mut self.lock().live);
        for process in live.into_values() {
            process.end(End::Stopping);
            process.requests.end_all(End::Stopping);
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
    process.own(OwnedTask::spawn(invoke::serve_operations(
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
            forks: Mutex::new(JoinSet::new()),
            parsers: Arc::default(),
            sweeper: Mutex::new(None),
            next_process: AtomicU64::new(0),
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
            match requests::load_version(&process, code, deadline).await {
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
            self.manager
                .submit(&request, program)
                .await
                .map_err(|reason| SubmitFailure { reason, request })
        })
    }

    fn end(&self, request: String) {
        self.manager.loans.lock().remove(&request);
        let process = {
            let state = self.manager.lock();
            state.entries.values().find_map(|entry| match entry {
                Entry::Running(process) if process.requests.find(&request).is_some() => {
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

/// The deadline of a request that has `remaining` left, by this process's
/// clock.
fn request_deadline(remaining: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(remaining).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::{SaidTail, retry_seconds};
    use std::time::Duration;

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
