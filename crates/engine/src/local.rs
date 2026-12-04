//! The engine side of the request boundary: [`LocalEngine`], the worker
//! threads an engine process runs an Application's code on.
//!
//! Each request still gets its own isolate. Code is installed by Version and
//! retained here; requests contain only the Version key and their request
//! data. The engine and the program share no state because the engine will
//! run in a process of its own (ADR 0024).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use openworkers_core::{
    BindingInfo, Event, HttpMethod, HttpRequest, HttpResponse, OperationsHandle, ResponseBody,
    RuntimeLimits, Script, TerminationReason,
};
use openworkers_runtime_v8::Worker;
use openworkers_runtime_v8::runtime::stream_manager::{DEFAULT_HIGH_WATER_MARK, StreamManager};
use parking_lot::Mutex;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;

use crate::host::{EngineHostOps, event_deadline};
use vibe_protocol::boundary::send_engine_event;
use vibe_protocol::boundary::{
    self, BodyMessage, Code, EndLimit, Engine as EngineInterface, EngineAnswer, EngineAnswerBody,
    EngineEnd, EngineEventReceiver, EngineEventSender, EngineFuture, EngineMessage, EngineRequest,
    HeaderText, LoadEnd, LoadError, PoolLimits, RequestBody, SubmitError, SubmitFailure,
    VERSION_LOAD_WAIT, VendorChunk, VersionCode, VersionKey,
};
use vibe_protocol::task::OwnedTask;

/// Whether a request was told to stop: what its serving task watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    Going,
    Stopped,
}

struct Job {
    request: EngineRequest,
    program: Arc<dyn boundary::Program>,
    events: EngineEventSender,
    control: Arc<RequestControl>,
    completion: Option<RequestCompletion>,
    call_bounds: Arc<RequestCallBounds>,
    stopped: watch::Receiver<Run>,
    version: VersionLease,
}

const REQUEST_CALLS: u64 = boundary::REQUEST_CALLS;
const REQUEST_BYTES: u64 = boundary::REQUEST_BYTES;

/// Counts the calls one request has not yet had answered by the program,
/// and the calls it made in all (`request-operations`).
pub(crate) struct RequestCallBounds {
    held: Mutex<HeldCalls>,
    /// The most calls the request may make in all.
    operations: u64,
}

#[derive(Default)]
struct HeldCalls {
    bytes: u64,
    calls: u64,
    next_reservation: u64,
    reservations: HashMap<u64, u64>,
    /// The calls of the code's own made in the request, answered or not,
    /// whatever they were answered.
    made: u64,
}

impl RequestCallBounds {
    fn new(operations: u64) -> Self {
        Self {
            held: Mutex::new(HeldCalls::default()),
            operations,
        }
    }

    /// Counts one call the request's code made (blackbox/CONTRACT.md, "One
    /// request's calls, in all"): the word `operations` when it is past the
    /// request's count, as it is for every later call.
    pub(crate) fn count_made(&self) -> Option<&'static str> {
        let mut held = self.held.lock();
        held.made = held.made.saturating_add(1);
        (held.made > self.operations).then_some(boundary::WORD_OPERATIONS)
    }

    /// Checks whether a size would fit without reserving it. The native asks
    /// with the text length before it copies or scans that text. The word is
    /// the vendored native's (`call_args::Precheck`).
    fn check(&self, binding: &str, size: u64) -> Option<&'static str> {
        if matches!(
            binding,
            boundary::PLATFORM_BINDING | boundary::FETCH_BINDING
        ) {
            return None;
        }
        let held = self.held.lock();
        Self::refusal(&held, size)
    }

    /// Reserves the exact size after the text is scanned and before it is
    /// parsed into the program-side value. Glue calls use their own bounds.
    /// The shape of the answer is the vendored native's
    /// (`call_args::Reservation`): a reservation's token, none for a call
    /// that is not bounded here, or the word of the bound that refuses it.
    fn reserve(&self, binding: &str, size: u64) -> Result<Option<u64>, &'static str> {
        if matches!(
            binding,
            boundary::PLATFORM_BINDING | boundary::FETCH_BINDING
        ) {
            return Ok(None);
        }
        let mut held = self.held.lock();
        if let Some(word) = Self::refusal(&held, size) {
            return Err(word);
        }
        let token = held.next_reservation;
        let Some(next_reservation) = token.checked_add(1) else {
            return Err(boundary::WORD_CALLS);
        };
        held.next_reservation = next_reservation;
        held.bytes = held.bytes.saturating_add(size);
        held.calls = held.calls.saturating_add(1);
        held.reservations.insert(token, size);
        Ok(Some(token))
    }

    fn refusal(held: &HeldCalls, size: u64) -> Option<&'static str> {
        let calls = held.calls.saturating_add(1);
        if calls > REQUEST_CALLS {
            return Some(boundary::WORD_CALLS);
        }
        let bytes = held.bytes.saturating_add(size);
        if bytes > REQUEST_BYTES {
            return Some(boundary::WORD_BYTES);
        }
        None
    }

    /// Associates the native's unique reservation token with its host call.
    /// Calls without a token have no reservation and therefore no hold.
    pub(crate) fn take_hold(self: &Arc<Self>, size: u64, token: u64) -> Option<RequestCallHold> {
        let mut held = self.held.lock();
        if held.reservations.get(&token) != Some(&size) {
            return None;
        }
        held.reservations.remove(&token);
        Some(RequestCallHold {
            bounds: Arc::clone(self),
            size,
        })
    }

    fn cancel_reservation(&self, token: u64) {
        let mut held = self.held.lock();
        if let Some(size) = held.reservations.remove(&token) {
            held.bytes = held.bytes.saturating_sub(size);
            held.calls = held.calls.saturating_sub(1);
        }
    }

    fn release(&self, size: u64) {
        let mut held = self.held.lock();
        held.bytes = held.bytes.saturating_sub(size);
        held.calls = held.calls.saturating_sub(1);
    }
}

pub(crate) struct RequestCallHold {
    bounds: Arc<RequestCallBounds>,
    size: u64,
}

impl Drop for RequestCallHold {
    fn drop(&mut self) {
        self.bounds.release(self.size);
    }
}

const MOST_VERSIONS: usize = 64;

struct VersionEntry {
    script: Arc<str>,
    /// The code's lines in the script, for a load's places.
    bundle: crate::load::Bundle,
    last_used: u64,
    in_flight: usize,
}

struct VersionTable {
    entries: HashMap<VersionKey, VersionEntry>,
    clock: u64,
    changed: watch::Sender<u64>,
}

/// Whether a Version's code is in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Yes,
    No,
}

/// Whether the table has room for one more Version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Room {
    Made,
    Full,
}

impl VersionTable {
    fn new() -> Self {
        let (changed, _) = watch::channel(0);
        Self {
            entries: HashMap::new(),
            clock: 0,
            changed,
        }
    }

    fn touch(&mut self, key: &VersionKey) -> Held {
        self.clock = self.clock.saturating_add(1);
        let used = self.clock;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = used;
            Held::Yes
        } else {
            Held::No
        }
    }

    fn make_room(&mut self) -> Room {
        if self.entries.len() < MOST_VERSIONS {
            return Room::Made;
        }
        // The code of a load whose run never came (the program side found
        // the process busy, or its time ran out after the code was given)
        // has no lease, so nothing else removes it: an idle load's code is
        // the first to go, before any Version's, and the table's bound holds
        // it meanwhile. A load whose code goes before its run is given it
        // again, within its limit (`runner::load`).
        let idle = || {
            self.entries
                .iter()
                .filter(|(_, entry)| entry.in_flight == 0)
        };
        let victim = idle()
            .filter(|(key, _)| matches!(key.version, Code::Load(_)))
            .min_by_key(|(_, entry)| entry.last_used)
            .or_else(|| idle().min_by_key(|(_, entry)| entry.last_used))
            .map(|(key, _)| key.clone());
        if victim.is_some_and(|key| self.entries.remove(&key).is_some()) {
            Room::Made
        } else {
            Room::Full
        }
    }
}

struct VersionLease {
    table: Arc<Mutex<VersionTable>>,
    key: VersionKey,
    script: Arc<str>,
    bundle: crate::load::Bundle,
}

impl Drop for VersionLease {
    fn drop(&mut self) {
        let mut table = self.table.lock();
        if let Some(entry) = table.entries.get_mut(&self.key) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }
        // A load's code is run once: forgotten when its run ends (one whose
        // run never came is the first evicted: `VersionTable::make_room`).
        if matches!(self.key.version, Code::Load(_)) {
            table.entries.remove(&self.key);
        }
        table
            .changed
            .send_modify(|changed| *changed = changed.saturating_add(1));
    }
}

fn reserve_version(table: &Arc<Mutex<VersionTable>>, key: &VersionKey) -> Option<VersionLease> {
    let mut versions = table.lock();
    versions.clock = versions.clock.saturating_add(1);
    let last_used = versions.clock;
    let entry = versions.entries.get_mut(key)?;
    entry.last_used = last_used;
    entry.in_flight = entry.in_flight.saturating_add(1);
    Some(VersionLease {
        table: Arc::clone(table),
        key: key.clone(),
        script: Arc::clone(&entry.script),
        bundle: entry.bundle,
    })
}

const QUEUED: u8 = 0;
const GIVEN: u8 = 1;
const STOPPED_QUEUED: u8 = 2;
const STOPPED_GIVEN: u8 = 3;

struct RequestControl {
    state: AtomicU8,
    stopped: watch::Sender<Run>,
    ended: Mutex<Option<mpsc::OwnedPermit<EngineMessage>>>,
}

impl RequestControl {
    fn new(stopped: watch::Sender<Run>, ended: mpsc::OwnedPermit<EngineMessage>) -> Self {
        Self {
            state: AtomicU8::new(QUEUED),
            stopped,
            ended: Mutex::new(Some(ended)),
        }
    }

    fn give(&self) -> bool {
        self.state
            .compare_exchange(QUEUED, GIVEN, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn stop(&self) {
        let previous = loop {
            let state = self.state.load(Ordering::Acquire);
            let next = match state {
                QUEUED => STOPPED_QUEUED,
                GIVEN => STOPPED_GIVEN,
                STOPPED_QUEUED | STOPPED_GIVEN => break state,
                _ => break state,
            };
            if self
                .state
                .compare_exchange(state, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break state;
            }
        };
        self.stopped.send_replace(Run::Stopped);
        if previous == QUEUED {
            self.end(EngineEnd::Stopped { given: false });
        }
    }

    fn end(&self, outcome: EngineEnd) {
        let ended = self.ended.lock().take();
        if let Some(permit) = ended {
            let _sender = permit.send(EngineMessage::Ended(outcome));
        }
    }
}

/// The requests the engine holds, by id.
type Requests = Arc<Mutex<HashMap<String, Arc<RequestControl>>>>;

/// Completes and removes a request even when its queued job or serving task
/// is dropped during engine shutdown or unwinding.
struct RequestCompletion {
    request_id: String,
    requests: Requests,
    control: Arc<RequestControl>,
    finished: bool,
}

impl RequestCompletion {
    fn new(request_id: String, requests: Requests, control: Arc<RequestControl>) -> Self {
        Self {
            request_id,
            requests,
            control,
            finished: false,
        }
    }

    fn finish(&mut self, outcome: EngineEnd) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.control.end(outcome);
        let mut requests = self.requests.lock();
        if requests
            .get(&self.request_id)
            .is_some_and(|control| Arc::ptr_eq(control, &self.control))
        {
            requests.remove(&self.request_id);
        }
    }
}

impl Drop for RequestCompletion {
    fn drop(&mut self) {
        self.finish(EngineEnd::Failed);
    }
}

/// One engine thread: its handle, and the receiver that is closed when the
/// thread's work has ended (its sender is dropped as the thread's function
/// returns or unwinds), which `stop` waits on.
struct EngineThread {
    handle: JoinHandle<()>,
    done: oneshot::Receiver<()>,
}

/// The worker threads and their bounded queues.
pub struct LocalEngine {
    lanes: Mutex<Option<Vec<mpsc::Sender<Job>>>>,
    next: AtomicUsize,
    threads: Mutex<Vec<EngineThread>>,
    requests: Requests,
    versions: Arc<Mutex<VersionTable>>,
    version_loader: Arc<Semaphore>,
    limits: PoolLimits,
    give_back: GiveBack,
}

/// The most often the engine process gives the memory its requests freed
/// back to the system, and so the longest after a request's end before it
/// does (blackbox/CONTRACT.md, "The engine process gives back what its
/// requests freed": within 10 seconds; the number chosen by the agent).
const GIVE_BACK_EVERY: Duration = Duration::from_secs(5);

/// Gives the memory the engine threads' requests freed back to the system
/// (vendor/VENDORED.md, patch 64): after a request has ended, at most once a
/// [`GIVE_BACK_EVERY`], never while no request has ended since the last time
/// (a `Notify` keeps one permit for any number of ends). The call blocks
/// while it walks the allocator's arenas, so it runs on the runtime's
/// blocking pool, not on an engine thread nor on the thread that carries
/// the wire. The task is the engine's: it ends with it.
struct GiveBack {
    ended: Arc<tokio::sync::Notify>,
    _giving: OwnedTask,
}

impl GiveBack {
    fn start() -> Self {
        let ended = Arc::new(tokio::sync::Notify::new());
        let told = Arc::clone(&ended);
        let giving = OwnedTask::spawn(async move {
            // An interval paces it: its first tick is at once, each later
            // one a period after the one before, or at once when that is
            // past (`Delay`), so two calls are never nearer than a period.
            let mut pace = tokio::time::interval(GIVE_BACK_EVERY);
            pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                told.notified().await;
                pace.tick().await;
                let _gave = tokio::task::spawn_blocking(
                    openworkers_runtime_v8::memory::give_back_freed_memory,
                )
                .await;
            }
        });
        Self {
            ended,
            _giving: giving,
        }
    }
}

/// How long the start of the engine waits for each thread's runtime to be
/// made (chosen by the agent: it is made in microseconds; this is for a
/// machine that cannot make one).
const THREAD_START_WAIT: Duration = Duration::from_secs(5);

/// Why the engine's threads could not be started.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StartError {
    /// A thread could not be started, or its runtime could not be made.
    #[error("{0}")]
    Thread(#[from] std::io::Error),
    /// A thread did not say within [`THREAD_START_WAIT`] that its runtime
    /// was made.
    #[error("an engine thread's runtime was not made in time")]
    TimedOut,
}

impl LocalEngine {
    /// Starts the threads, and answers once each has its runtime: a thread
    /// that cannot make one is the engine's failure to start, said by the
    /// engine process as it leaves (it is not left as a lane that drops what
    /// it is given).
    pub(crate) async fn start(limits: PoolLimits) -> Result<Self, StartError> {
        let mut lanes = Vec::with_capacity(limits.threads.get());
        let mut threads = Vec::with_capacity(limits.threads.get());
        let mut started = Vec::with_capacity(limits.threads.get());
        let engine = Self {
            lanes: Mutex::new(None),
            next: AtomicUsize::new(0),
            threads: Mutex::new(Vec::new()),
            requests: Arc::new(Mutex::new(HashMap::new())),
            versions: Arc::new(Mutex::new(VersionTable::new())),
            version_loader: Arc::new(Semaphore::new(1)),
            limits,
            give_back: GiveBack::start(),
        };
        for index in 0..engine.limits.threads.get() {
            // The queue holds at most `queue_per_thread` waiting requests.
            let (sender, receiver) = mpsc::channel(engine.limits.queue_per_thread.max(1));
            let thread_engine = Arc::new(ThreadEngine {
                limits: engine.limits.clone(),
                ended: Arc::clone(&engine.give_back.ended),
            });
            let (finished, done) = oneshot::channel::<()>();
            let (ready, made) = oneshot::channel::<std::io::Result<()>>();
            let handle = std::thread::Builder::new()
                .name(format!("vibe-engine-{index}"))
                .spawn(move || {
                    // Dropped when this function returns or unwinds: `done`
                    // is then closed, and `stop` sees the thread's end.
                    let _finished = finished;
                    thread_engine.run(receiver, ready);
                })?;
            lanes.push(sender);
            threads.push(EngineThread { handle, done });
            started.push(made);
        }
        *engine.lanes.lock() = Some(lanes);
        *engine.threads.lock() = threads;
        let now = tokio::time::Instant::now();
        let deadline = now.checked_add(THREAD_START_WAIT).unwrap_or(now);
        for made in started {
            match tokio::time::timeout_at(deadline, made).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(error))) => return Err(StartError::Thread(error)),
                // The thread ended before it said: its runtime was not made.
                Ok(Err(_)) | Err(_) => return Err(StartError::TimedOut),
            }
        }
        Ok(engine)
    }
}

impl EngineInterface for LocalEngine {
    fn load_version<'a>(
        &'a self,
        code: VersionCode,
        _deadline: tokio::time::Instant,
    ) -> EngineFuture<'a, Result<(), LoadError>> {
        Box::pin(async move {
            let deadline = tokio::time::Instant::now()
                .checked_add(VERSION_LOAD_WAIT)
                .unwrap_or_else(tokio::time::Instant::now);
            let _loader = tokio::time::timeout_at(deadline, self.version_loader.acquire())
                .await
                .map_err(|_| LoadError::TableFull)?
                .map_err(|_| LoadError::Stopped)?;
            let mut changed = self.versions.lock().changed.subscribe();
            loop {
                let room = {
                    let mut versions = self.versions.lock();
                    if versions.touch(&code.key) == Held::Yes {
                        return Ok(());
                    }
                    versions.make_room()
                };
                if room == Room::Made {
                    break;
                }
                tokio::time::timeout_at(deadline, changed.changed())
                    .await
                    .map_err(|_| LoadError::TableFull)?
                    .map_err(|_| LoadError::Stopped)?;
            }

            // Build the script outside the Version-table lock. The load
            // semaphore makes room for only one pending Version at a time.
            let script: Arc<str> = Arc::from(match code.key.version {
                Code::Version(_) => crate::glue::script(&code.code),
                Code::Load(_) => crate::glue::load_script(&code.code),
            });
            let bundle = crate::load::Bundle::of(&code.code);
            let mut versions = self.versions.lock();
            if versions.touch(&code.key) == Held::Yes {
                return Ok(());
            }
            if versions.make_room() == Room::Full {
                return Err(LoadError::TableFull);
            }
            versions.clock = versions.clock.saturating_add(1);
            let last_used = versions.clock;
            versions.entries.insert(
                code.key,
                VersionEntry {
                    script,
                    bundle,
                    last_used,
                    in_flight: 0,
                },
            );
            Ok(())
        })
    }

    fn run<'a>(
        &'a self,
        request: EngineRequest,
        program: Arc<dyn boundary::Program>,
    ) -> EngineFuture<'a, Result<EngineEventReceiver, SubmitFailure>> {
        Box::pin(async move {
            let Some(version) = reserve_version(&self.versions, &request.head.version) else {
                return Err(SubmitFailure {
                    reason: SubmitError::NotLoaded,
                    request,
                });
            };
            let (events, receiver) = mpsc::channel(boundary::EVENT_CHANNEL_CAPACITY);
            let ended = match events.clone().try_reserve_owned() {
                Ok(ended) => ended,
                Err(_) => {
                    return Err(SubmitFailure {
                        reason: SubmitError::Stopped,
                        request,
                    });
                }
            };
            let (stopped, stopped_rx) = watch::channel(Run::Going);
            let control = Arc::new(RequestControl::new(stopped, ended));
            let request_id = request.head.request.clone();
            let operations = request.head.limits.operations;
            self.requests
                .lock()
                .insert(request_id.clone(), Arc::clone(&control));
            let mut job = Job {
                request,
                program,
                events,
                completion: Some(RequestCompletion::new(
                    request_id.clone(),
                    Arc::clone(&self.requests),
                    Arc::clone(&control),
                )),
                control,
                call_bounds: Arc::new(RequestCallBounds::new(operations)),
                stopped: stopped_rx,
                version,
            };

            let lanes = self.lanes.lock();
            let Some(lanes) = lanes.as_ref() else {
                self.requests.lock().remove(&request_id);
                return Err(SubmitFailure {
                    reason: SubmitError::Stopped,
                    request: job.request,
                });
            };
            let first = self.next.fetch_add(1, Ordering::Relaxed);
            for offset in 0..lanes.len() {
                let lane_index = first.wrapping_add(offset) % lanes.len();
                let Some(lane) = lanes.get(lane_index) else {
                    continue;
                };
                match lane.try_send(job) {
                    Ok(()) => return Ok(receiver),
                    Err(mpsc::error::TrySendError::Full(back))
                    | Err(mpsc::error::TrySendError::Closed(back)) => job = back,
                }
            }
            self.requests.lock().remove(&request_id);
            Err(SubmitFailure {
                reason: SubmitError::Busy,
                request: job.request,
            })
        })
    }

    fn end(&self, request: String) {
        let control = self.requests.lock().get(&request).cloned();
        if let Some(control) = control {
            control.stop();
        }
    }

    fn stop(&self, limit: Duration) -> EngineFuture<'_, bool> {
        Box::pin(async move {
            // Closing the lanes ends each thread once its running requests
            // have ended.
            self.lanes.lock().take();
            let now = tokio::time::Instant::now();
            let deadline = now.checked_add(limit).unwrap_or(now);
            // Taken out of the lock before any wait: no guard across an await.
            let threads = std::mem::take(&mut *self.threads.lock());
            let mut finished = true;
            for thread in threads {
                let EngineThread { handle, done } = thread;
                // The receiver is closed when the thread's function is done;
                // a thread still running at the deadline ends by itself when
                // its request ends, and its handle is let go.
                if tokio::time::timeout_at(deadline, done).await.is_err() {
                    finished = false;
                }
                drop(handle);
            }
            finished
        })
    }
}

/// One set of engine threads, shared between their request futures.
struct ThreadEngine {
    limits: PoolLimits,
    /// Told when a request ends ([`GiveBack`]).
    ended: Arc<tokio::sync::Notify>,
}

impl ThreadEngine {
    fn run(
        self: Arc<Self>,
        mut jobs: mpsc::Receiver<Job>,
        ready: oneshot::Sender<std::io::Result<()>>,
    ) {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                // The start of the engine is told, and fails with it.
                let _told = ready.send(Err(error));
                while let Ok(job) = jobs.try_recv() {
                    drop(job);
                }
                return;
            }
        };
        let _told = ready.send(Ok(()));
        let local = tokio::task::LocalSet::new();
        local.block_on(&runtime, async move {
            // At most `requests_per_thread` requests run at once on a thread.
            let permits = Arc::new(Semaphore::new(self.limits.requests_per_thread.max(1)));
            let mut running = JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = running.join_next(), if !running.is_empty() => {}
                    job = jobs.recv() => {
                        let Some(job) = job else { break };
                        let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
                            break;
                        };
                        let engine = Arc::clone(&self);
                        running.spawn_local(async move {
                            engine.serve(job, permit).await;
                        });
                    }
                }
            }
            while running.join_next().await.is_some() {}
        });
    }

    async fn serve(&self, mut job: Job, permit: tokio::sync::OwnedSemaphorePermit) {
        let mut completion = job.completion.take();
        let outcome = self.serve_request(job).await;
        if let Some(completion) = completion.as_mut() {
            completion.finish(outcome);
        }
        drop(permit);
        // What the request freed is given back to the system soon after.
        self.ended.notify_one();
    }

    async fn serve_request(&self, job: Job) -> EngineEnd {
        if !job.control.give() {
            return EngineEnd::Stopped { given: false };
        }

        let deadline = job.request.head.limits.deadline;
        let now = tokio::time::Instant::now();
        let ends = now.checked_add(deadline).unwrap_or(now);
        if !send_engine_event(&job.events, EngineMessage::Given, ends).await {
            return EngineEnd::Failed;
        }

        let script = Arc::clone(&job.version.script);
        let bundle = job.version.bundle;
        let load = matches!(job.version.key.version, Code::Load(_));

        let events = job.events.clone();
        let program = Arc::clone(&job.program);
        let mut stopped = job.stopped.clone();
        if *stopped.borrow_and_update() == Run::Stopped {
            return EngineEnd::Stopped { given: true };
        }
        let run = async move {
            let head = &job.request.head;
            let program_request_stream = match &job.request.body {
                RequestBody::ProgramStream(stream) => Some(*stream),
                RequestBody::None | RequestBody::Bytes(_) => None,
            };
            // The runtime owns its OperationsHandler independently of the
            // request future, so the small identity fields are copied into
            // the handler rather than borrowing through V8 callbacks.
            let host = Arc::new(
                EngineHostOps::new(
                    head,
                    Arc::clone(&job.program),
                    job.events.clone(),
                    Arc::clone(&job.call_bounds),
                    program_request_stream,
                    ends,
                )
                .of_bundle(bundle),
            );
            let limits = RuntimeLimits {
                heap_max_mb: head.limits.memory_mib,
                max_cpu_time_ms: whole_millis(head.limits.cpu),
                max_wall_clock_time_ms: whole_millis(head.limits.deadline),
                ..RuntimeLimits::default()
            };
            let ops: OperationsHandle = Arc::clone(&host) as OperationsHandle;
            let stream_manager = Arc::new(StreamManager::new());
            host.set_stream_manager(Arc::clone(&stream_manager));
            // A body the code made whole past `response-size` is refused
            // where the runtime would copy it (vendor/VENDORED.md, patch 59).
            stream_manager.set_answer_body_bound(head.limits.max_body_bytes);
            let call_bounds = Arc::clone(&job.call_bounds);
            stream_manager.set_call_precheck(Arc::new(move |binding, size| {
                call_bounds.check(binding, size)
            }));
            let call_bounds = Arc::clone(&job.call_bounds);
            stream_manager.set_call_reservation(Arc::new(move |binding, size| {
                call_bounds.reserve(binding, size)
            }));
            let call_bounds = Arc::clone(&job.call_bounds);
            stream_manager.set_call_reservation_cancel(Arc::new(move |token| {
                call_bounds.cancel_reservation(token);
            }));
            let mut worker = match Worker::new_with_served_natives_and_stream_manager(
                Script::with_bindings(
                    // Script owns its source for this request's isolate.
                    script.as_ref().to_owned(),
                    None,
                    vec![BindingInfo::invoke(boundary::APPLICATION_BINDING)],
                ),
                Some(limits),
                ops,
                Arc::clone(&stream_manager),
            )
            .await
            {
                Ok(worker) => worker,
                Err(reason) if load => {
                    host.end();
                    return EngineEnd::Loaded(LoadEnd::NotLoaded(crate::load::not_loaded(
                        &reason, bundle,
                    )));
                }
                Err(reason) => {
                    host.uncaught(&describe(&reason, bundle)).await;
                    return ended_at(&reason).map_or(EngineEnd::Failed, EngineEnd::Limit);
                }
            };
            if load {
                // The top level ran to its end and the handler was found
                // (the load's epilogue): no request is made of it.
                host.end();
                drop(worker);
                if host.output_failed() {
                    return EngineEnd::Loaded(LoadEnd::NotLoaded(
                        vibe_protocol::boundary::NotLoaded::NotFinished(
                            vibe_protocol::boundary::LoadLimit::Fault,
                        ),
                    ));
                }
                return EngineEnd::Loaded(LoadEnd::Loaded);
            }

            let (request, body_bridge) = match http_request(job.request.body, &job.request.head) {
                Some(request) => request,
                None => {
                    host.uncaught("the request method could not be read").await;
                    return EngineEnd::Failed;
                }
            };
            let request_stream = body_bridge.as_ref().map(|bridge| bridge.program_stream);
            let (event, response) = Event::fetch(request);
            host.begin();
            let (ran, answer) = {
                let run = worker.exec(event);
                let answer_future = collect(
                    &stream_manager,
                    &host,
                    response,
                    head.limits.max_body_bytes,
                    request_stream,
                );
                let bridge = fill_request_body(
                    Arc::clone(&stream_manager),
                    Arc::clone(&job.program),
                    Arc::clone(&host),
                    body_bridge,
                );
                tokio::pin!(run);
                tokio::pin!(answer_future);
                tokio::pin!(bridge);
                let mut ran = None;
                let mut answer_result = None;
                let mut bridge_finished = false;
                while ran.is_none() || answer_result.is_none() {
                    tokio::select! {
                        result = &mut run, if ran.is_none() => ran = Some(result),
                        result = &mut answer_future, if answer_result.is_none() => {
                            answer_result = Some(result)
                        },
                        () = &mut bridge, if !bridge_finished => bridge_finished = true,
                    }
                }
                (ran, answer_result)
            };
            host.end();
            drop(worker);
            if host.output_failed() {
                host.uncaught("the Application's printed lines could not be written")
                    .await;
                return EngineEnd::Failed;
            }
            if host.failed() {
                return EngineEnd::Failed;
            }
            let (Some(ran), Some(answer)) = (ran, answer) else {
                return EngineEnd::Failed;
            };
            // The runtime refused the answer's headers past their bound: a
            // limit, said by the runtime's own mark (vendor/VENDORED.md,
            // patch 56), never read out of the error's text.
            let headers_past = stream_manager.answer_headers_past();
            // The runtime refused a body made whole past `response-size`
            // before it copied it (patch 59): that limit, by its mark.
            let body_past = stream_manager.answer_body_past();
            match (ran, answer) {
                (_, Ok(answer)) => EngineEnd::Answered(answer),
                (Err(reason), Err(_)) => {
                    host.uncaught(&describe(&reason, bundle)).await;
                    match ended_at(&reason) {
                        Some(limit) => EngineEnd::Limit(limit),
                        None if body_past => EngineEnd::Limit(EndLimit::ResponseSize),
                        None if headers_past => EngineEnd::Limit(EndLimit::ResponseHeaders),
                        None => EngineEnd::Failed,
                    }
                }
                (Ok(()), Err(_)) if body_past => {
                    host.uncaught(&AnswerFailed::TooLarge(head.limits.max_body_bytes).to_string())
                        .await;
                    EngineEnd::Limit(EndLimit::ResponseSize)
                }
                (Ok(()), Err(error)) => {
                    host.uncaught(&error.to_string()).await;
                    match error {
                        AnswerFailed::TooLarge(_) => EngineEnd::Limit(EndLimit::ResponseSize),
                        _ if headers_past => EngineEnd::Limit(EndLimit::ResponseHeaders),
                        AnswerFailed::NoResponse
                        | AnswerFailed::NoProgramStream
                        | AnswerFailed::BodyFailed(_) => EngineEnd::Failed,
                    }
                }
            }
        };
        let outcome = tokio::select! {
            biased;
            _ = stopped.changed() => {
                EngineEnd::Stopped { given: true }
            }
            result = tokio::time::timeout(deadline, run) => match result {
                Ok(ended) => ended,
                Err(_) if load => EngineEnd::Loaded(LoadEnd::NotLoaded(
                    vibe_protocol::boundary::NotLoaded::NotFinished(
                        vibe_protocol::boundary::LoadLimit::Time,
                    ),
                )),
                Err(_) => {
                    uncaught(
                        &events,
                        &format!(
                            "the request did not finish within {} ms",
                            deadline.as_millis()
                        ),
                    )
                    .await;
                    EngineEnd::Limit(EndLimit::Time)
                }
            }
        };
        program.end_puts().await;
        outcome
    }
}

/// A length of time in whole milliseconds, as the runtime's limits take it.
fn whole_millis(length: Duration) -> u64 {
    u64::try_from(length.as_millis()).unwrap_or(u64::MAX)
}

struct RequestBodyBridge {
    program_stream: u64,
    /// The runtime's own body channel (`openworkers_core::RequestBody::Stream`),
    /// whose failure is a text.
    sender: mpsc::Sender<VendorChunk>,
}

fn http_request(
    body: RequestBody,
    head: &boundary::RequestHead,
) -> Option<(HttpRequest, Option<RequestBodyBridge>)> {
    let method: HttpMethod = head.method.word().parse().ok()?;
    // The runtime owns its request: the headers are copied into its map (the
    // head stays borrowed by the host's handler made before).
    let headers = head
        .headers
        .iter()
        .map(|header| (header.name.clone(), header.value.clone()))
        .collect();
    let (body, bridge) = match body {
        RequestBody::None => (openworkers_core::RequestBody::None, None),
        RequestBody::Bytes(bytes) => (openworkers_core::RequestBody::Bytes(bytes), None),
        RequestBody::ProgramStream(program_stream) => {
            let (sender, receiver) = mpsc::channel(DEFAULT_HIGH_WATER_MARK);
            (
                openworkers_core::RequestBody::Stream(receiver),
                Some(RequestBodyBridge {
                    program_stream,
                    sender,
                }),
            )
        }
    };
    Some((
        HttpRequest {
            method,
            url: head.url.clone(),
            headers,
            body,
        },
        bridge,
    ))
}

async fn fill_request_body(
    streams: Arc<StreamManager>,
    program: Arc<dyn boundary::Program>,
    host: Arc<EngineHostOps>,
    bridge: Option<RequestBodyBridge>,
) {
    let Some(bridge) = bridge else {
        return;
    };
    let mut request_body = streams.watch_request_body();
    let local_stream = loop {
        if let Some(stream) = *request_body.borrow() {
            host.map_program_stream(stream, bridge.program_stream);
            break stream;
        }
        if request_body.changed().await.is_err() {
            return;
        }
    };
    let Some(mut first_read) = streams
        .watch_host_fed_read(local_stream)
        .map(boundary::BodyAsked::of_runtime)
    else {
        return;
    };
    if first_read.wait().await == boundary::Asked::Never {
        return;
    }
    let mut source = program
        .take_body(bridge.program_stream, host.remaining())
        .await;
    loop {
        let piece = match source.recv().await {
            Some(BodyMessage::Chunk(bytes)) => Ok(bytes),
            Some(BodyMessage::End) => break,
            Some(BodyMessage::Failure(error)) => Err(error),
            None | Some(BodyMessage::Gone) => Err(boundary::SOURCE_GONE.to_owned()),
        };
        let terminal = piece.is_err();
        if bridge.sender.send(piece).await.is_err() || terminal {
            break;
        }
    }
}

async fn uncaught(events: &EngineEventSender, reason: &str) {
    let kept = boundary::cut_copy(reason, boundary::UNCAUGHT_BYTES);
    let _ = send_engine_event(
        events,
        EngineMessage::Uncaught {
            reason: kept.text,
            cut: kept.cut,
        },
        event_deadline(),
    )
    .await;
}

/// The limit the runtime ended a request at, when it ended it at one.
fn ended_at(reason: &TerminationReason) -> Option<EndLimit> {
    match reason {
        TerminationReason::CpuTimeLimit => Some(EndLimit::Cpu),
        TerminationReason::WallClockTimeout => Some(EndLimit::Time),
        TerminationReason::MemoryLimit => Some(EndLimit::Memory),
        _ => None,
    }
}

/// What a request's `uncaught` says of how the runtime ended it: a thrown
/// error shown as a load's refusal shows it (`crate::load::shown`).
fn describe(reason: &TerminationReason, bundle: crate::load::Bundle) -> String {
    match reason {
        TerminationReason::Exception(message) => crate::load::shown(message, bundle),
        TerminationReason::CpuTimeLimit => "the request used more CPU time than it may".to_owned(),
        TerminationReason::WallClockTimeout => "the request took longer than it may".to_owned(),
        TerminationReason::MemoryLimit => "the request used more memory than it may".to_owned(),
        other => format!("the request could not run: {other:?}"),
    }
}

/// Why the Application's answer could not be taken; its words are what the
/// `uncaught` record and the Application's Logs say.
#[derive(Debug, thiserror::Error)]
enum AnswerFailed {
    #[error("the Application gave no response")]
    NoResponse,
    #[error("the response body is larger than {0} bytes")]
    TooLarge(usize),
    #[error("the unread response body has no program stream")]
    NoProgramStream,
    #[error("the response body failed: {0}")]
    BodyFailed(String),
}

/// Reads an answer whole unless it is an unread stream the host fed.
async fn collect(
    stream_manager: &Arc<StreamManager>,
    host: &EngineHostOps,
    response: oneshot::Receiver<HttpResponse>,
    max_body_bytes: usize,
    request_stream: Option<u64>,
) -> Result<EngineAnswer, AnswerFailed> {
    let mut response = response.await.map_err(|_| AnswerFailed::NoResponse)?;
    // The answer's headers as the boundary carries them.
    let headers: Vec<HeaderText> = std::mem::take(&mut response.headers)
        .into_iter()
        .map(|(name, value)| HeaderText { name, value })
        .collect();
    let host_fed = stream_manager.host_response();
    let body = match response.body {
        ResponseBody::None => EngineAnswerBody::Whole(Bytes::new()),
        ResponseBody::Bytes(bytes) => {
            if bytes.len() > max_body_bytes {
                return Err(AnswerFailed::TooLarge(max_body_bytes));
            }
            EngineAnswerBody::Whole(bytes)
        }
        ResponseBody::Stream(chunks) => {
            if let Some(host_fed) = host_fed
                && !host_fed.read
            {
                let stream = if stream_manager.request_body() == Some(host_fed.id) {
                    request_stream
                } else {
                    host.program_stream_for(host_fed.id)
                };
                let Some(stream) = stream else {
                    return Err(AnswerFailed::NoProgramStream);
                };
                drop(chunks);
                return Ok(EngineAnswer {
                    status: response.status,
                    headers,
                    body: EngineAnswerBody::Unread { stream },
                });
            }
            let mut body = BytesMut::new();
            let mut chunks = chunks;
            while let Some(chunk) = chunks.recv().await {
                let chunk = chunk.map_err(AnswerFailed::BodyFailed)?;
                if body.len().saturating_add(chunk.len()) > max_body_bytes {
                    return Err(AnswerFailed::TooLarge(max_body_bytes));
                }
                body.extend_from_slice(&chunk);
            }
            EngineAnswerBody::Whole(body.freeze())
        }
    };
    Ok(EngineAnswer {
        status: response.status,
        headers,
        body,
    })
}

/// Whether the runtime was built with a V8 startup snapshot: what `vibe
/// --version` says of the engine.
#[must_use]
pub fn has_startup_snapshot() -> bool {
    openworkers_runtime_v8::platform::get_snapshot().is_some()
}

#[cfg(test)]
mod table_tests {
    use super::*;
    use vibe_protocol::application_name::ApplicationName;

    fn key(code: Code) -> VersionKey {
        VersionKey {
            application: ApplicationName::shaped("table").expect("a name"),
            version: code,
        }
    }

    fn entry(last_used: u64) -> VersionEntry {
        VersionEntry {
            script: Arc::from("x"),
            bundle: crate::load::Bundle::of("x"),
            last_used,
            in_flight: 0,
        }
    }

    #[test]
    fn a_full_table_evicts_an_idle_load_s_code_before_any_version_s() {
        let mut table = VersionTable::new();
        for n in 0..MOST_VERSIONS - 1 {
            let n = u64::try_from(n).expect("small");
            table.entries.insert(key(Code::Version(n)), entry(n));
        }
        // The newest entry, a load whose run never came.
        table.entries.insert(key(Code::Load(7)), entry(1_000));
        assert_eq!(table.make_room(), Room::Made);
        assert!(!table.entries.contains_key(&key(Code::Load(7))));
        assert!(table.entries.contains_key(&key(Code::Version(0))));
        // With no load's code, the oldest idle Version's goes.
        table
            .entries
            .insert(key(Code::Version(1_000)), entry(1_000));
        assert_eq!(table.make_room(), Room::Made);
        assert!(!table.entries.contains_key(&key(Code::Version(0))));
    }
}
