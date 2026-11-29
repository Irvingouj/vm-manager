//! The engine side of the request boundary.
//!
//! Each request still gets its own isolate. Code is installed by Version and
//! retained here; requests contain only the Version key and their request
//! data. The engine and the program share no state because the engine will
//! run in a process of its own (ADR 0024).

mod glue;
mod host;

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use openworkers_core::{
    BindingInfo, Event, HttpMethod, HttpRequest, HttpResponse, OperationsHandle, ResponseBody,
    RuntimeLimits, Script, TerminationReason,
};
use openworkers_runtime_v8::Worker;
use openworkers_runtime_v8::runtime::stream_manager::{DEFAULT_HIGH_WATER_MARK, StreamManager};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;

use crate::boundary::send_engine_event;
use crate::boundary::{
    self, BodyMessage, Engine as EngineInterface, EngineAnswer, EngineAnswerBody, EngineEnd,
    EngineEventReceiver, EngineEventSender, EngineFuture, EngineMessage, EngineRequest,
    RequestBody, SubmitError, SubmitFailure, VersionCode, VersionKey,
};
use host::{EVENT_SEND_TIMEOUT, EngineHostOps};

/// Fixed queues and per-request runtime limits for one engine pool.
#[derive(Clone)]
pub struct PoolLimits {
    pub threads: NonZeroUsize,
    pub requests_per_thread: usize,
    pub queue_per_thread: usize,
}

struct Job {
    request: EngineRequest,
    program: Arc<dyn boundary::Program>,
    events: EngineEventSender,
    control: Arc<RequestControl>,
    completion: Option<RequestCompletion>,
    call_bounds: Arc<RequestCallBounds>,
    stopped: watch::Receiver<bool>,
    version: VersionLease,
}

const REQUEST_CALLS: u64 = boundary::REQUEST_CALLS;
const REQUEST_BYTES: u64 = boundary::REQUEST_BYTES;

/// Counts the calls one request has not yet had answered by the program.
pub(crate) struct RequestCallBounds {
    held: Mutex<HeldCalls>,
}

#[derive(Default)]
struct HeldCalls {
    bytes: u64,
    calls: u64,
    next_reservation: u64,
    reservations: HashMap<u64, u64>,
}

impl RequestCallBounds {
    fn new() -> Self {
        Self {
            held: Mutex::new(HeldCalls::default()),
        }
    }

    /// Checks whether a size would fit without reserving it. The native asks
    /// with the text length before it copies or scans that text.
    fn check(&self, binding: &str, size: u64) -> Option<&'static str> {
        if matches!(
            binding,
            boundary::PLATFORM_BINDING | boundary::FETCH_BINDING
        ) {
            return None;
        }
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        Self::refusal(&held, size)
    }

    /// Reserves the exact size after the text is scanned and before it is
    /// parsed into the program-side value. Glue calls use their own bounds.
    fn reserve(&self, binding: &str, size: u64) -> Result<Option<u64>, &'static str> {
        if matches!(
            binding,
            boundary::PLATFORM_BINDING | boundary::FETCH_BINDING
        ) {
            return Ok(None);
        }
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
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
    fn take_hold(self: &Arc<Self>, size: u64, token: u64) -> Option<RequestCallHold> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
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
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(size) = held.reservations.remove(&token) {
            held.bytes = held.bytes.saturating_sub(size);
            held.calls = held.calls.saturating_sub(1);
        }
    }

    fn release(&self, size: u64) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.bytes = held.bytes.saturating_sub(size);
        held.calls = held.calls.saturating_sub(1);
    }
}

struct RequestCallHold {
    bounds: Arc<RequestCallBounds>,
    size: u64,
}

impl Drop for RequestCallHold {
    fn drop(&mut self) {
        self.bounds.release(self.size);
    }
}

const MOST_VERSIONS: usize = 64;
const VERSION_LOAD_WAIT: Duration = Duration::from_secs(30);

struct VersionEntry {
    script: Arc<str>,
    last_used: u64,
    in_flight: usize,
}

struct VersionTable {
    entries: HashMap<VersionKey, VersionEntry>,
    clock: u64,
    changed: watch::Sender<u64>,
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

    fn touch(&mut self, key: &VersionKey) -> bool {
        self.clock = self.clock.saturating_add(1);
        let used = self.clock;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = used;
            true
        } else {
            false
        }
    }

    fn make_room(&mut self) -> bool {
        if self.entries.len() < MOST_VERSIONS {
            return true;
        }
        let victim = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.in_flight == 0)
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| key.clone());
        victim.is_some_and(|key| self.entries.remove(&key).is_some())
    }
}

struct VersionLease {
    table: Arc<Mutex<VersionTable>>,
    key: VersionKey,
    script: Arc<str>,
}

impl Drop for VersionLease {
    fn drop(&mut self) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = table.entries.get_mut(&self.key) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }
        table
            .changed
            .send_modify(|changed| *changed = changed.saturating_add(1));
    }
}

fn reserve_version(table: &Arc<Mutex<VersionTable>>, key: &VersionKey) -> Option<VersionLease> {
    let mut versions = table.lock().unwrap_or_else(PoisonError::into_inner);
    versions.clock = versions.clock.saturating_add(1);
    let last_used = versions.clock;
    let entry = versions.entries.get_mut(key)?;
    entry.last_used = last_used;
    entry.in_flight = entry.in_flight.saturating_add(1);
    Some(VersionLease {
        table: Arc::clone(table),
        key: key.clone(),
        script: Arc::clone(&entry.script),
    })
}

const QUEUED: u8 = 0;
const GIVEN: u8 = 1;
const STOPPED_QUEUED: u8 = 2;
const STOPPED_GIVEN: u8 = 3;

struct RequestControl {
    state: AtomicU8,
    stopped: watch::Sender<bool>,
    ended: Mutex<Option<mpsc::OwnedPermit<EngineMessage>>>,
}

impl RequestControl {
    fn new(stopped: watch::Sender<bool>, ended: mpsc::OwnedPermit<EngineMessage>) -> Self {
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
        self.stopped.send_replace(true);
        if previous == QUEUED {
            self.end(EngineEnd::Stopped { given: false });
        }
    }

    fn end(&self, outcome: EngineEnd) {
        let ended = self
            .ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(permit) = ended {
            let _sender = permit.send(EngineMessage::Ended(outcome));
        }
    }
}

/// Completes and removes a request even when its queued job or serving task
/// is dropped during engine shutdown or unwinding.
struct RequestCompletion {
    request_id: String,
    requests: Arc<Mutex<HashMap<String, Arc<RequestControl>>>>,
    control: Arc<RequestControl>,
    finished: bool,
}

impl RequestCompletion {
    fn new(
        request_id: String,
        requests: Arc<Mutex<HashMap<String, Arc<RequestControl>>>>,
        control: Arc<RequestControl>,
    ) -> Self {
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
        let mut requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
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

/// The worker threads and their bounded queues.
pub struct LocalEngine {
    lanes: Mutex<Option<Vec<mpsc::Sender<Job>>>>,
    next: AtomicUsize,
    threads: Mutex<Vec<JoinHandle<()>>>,
    requests: Arc<Mutex<HashMap<String, Arc<RequestControl>>>>,
    versions: Arc<Mutex<VersionTable>>,
    version_loader: Arc<Semaphore>,
    limits: PoolLimits,
}

impl LocalEngine {
    pub fn start(limits: PoolLimits) -> std::io::Result<Self> {
        let mut lanes = Vec::with_capacity(limits.threads.get());
        let mut threads = Vec::with_capacity(limits.threads.get());
        let engine = Self {
            lanes: Mutex::new(None),
            next: AtomicUsize::new(0),
            threads: Mutex::new(Vec::new()),
            requests: Arc::new(Mutex::new(HashMap::new())),
            versions: Arc::new(Mutex::new(VersionTable::new())),
            version_loader: Arc::new(Semaphore::new(1)),
            limits,
        };
        for index in 0..engine.limits.threads.get() {
            // The queue holds at most `queue_per_thread` waiting requests.
            let (sender, receiver) = mpsc::channel(engine.limits.queue_per_thread.max(1));
            let thread_engine = Arc::new(ThreadEngine {
                limits: engine.limits.clone(),
            });
            let thread = std::thread::Builder::new()
                .name(format!("vibe-engine-{index}"))
                .spawn(move || thread_engine.run(receiver))?;
            lanes.push(sender);
            threads.push(thread);
        }
        *engine.lanes.lock().unwrap_or_else(PoisonError::into_inner) = Some(lanes);
        *engine
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = threads;
        Ok(engine)
    }
}

impl EngineInterface for LocalEngine {
    fn load_version<'a>(&'a self, code: VersionCode) -> EngineFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let deadline = tokio::time::Instant::now()
                .checked_add(VERSION_LOAD_WAIT)
                .unwrap_or_else(tokio::time::Instant::now);
            let _loader = tokio::time::timeout_at(deadline, self.version_loader.acquire())
                .await
                .map_err(|_| "the engine's Version table stayed full".to_owned())?
                .map_err(|_| "the engine stopped while loading a Version".to_owned())?;
            let mut changed = self
                .versions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .changed
                .subscribe();
            loop {
                let has_room = {
                    let mut versions = self.versions.lock().unwrap_or_else(PoisonError::into_inner);
                    if versions.touch(&code.key) {
                        return Ok(());
                    }
                    versions.make_room()
                };
                if has_room {
                    break;
                }
                tokio::time::timeout_at(deadline, changed.changed())
                    .await
                    .map_err(|_| "the engine's Version table stayed full".to_owned())?
                    .map_err(|_| "the engine stopped while loading a Version".to_owned())?;
            }

            // Build the script outside the Version-table lock. The load
            // semaphore makes room for only one pending Version at a time.
            let script: Arc<str> = Arc::from(glue::script(&code.code));
            let mut versions = self.versions.lock().unwrap_or_else(PoisonError::into_inner);
            if versions.touch(&code.key) {
                return Ok(());
            }
            if !versions.make_room() {
                return Err("the engine's Version table stayed full".to_owned());
            }
            versions.clock = versions.clock.saturating_add(1);
            let last_used = versions.clock;
            versions.entries.insert(
                code.key,
                VersionEntry {
                    script,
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
            let (stopped, stopped_rx) = watch::channel(false);
            let control = Arc::new(RequestControl::new(stopped, ended));
            let request_id = request.head.request.clone();
            self.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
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
                call_bounds: Arc::new(RequestCallBounds::new()),
                stopped: stopped_rx,
                version,
            };

            let lanes = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(lanes) = lanes.as_ref() else {
                self.requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&request_id);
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
            self.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&request_id);
            Err(SubmitFailure {
                reason: SubmitError::Busy,
                request: job.request,
            })
        })
    }

    fn end(&self, request: String) {
        let control = self
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&request)
            .cloned();
        if let Some(control) = control {
            control.stop();
        }
    }

    fn stop(&self, limit: Duration) -> EngineFuture<'_, bool> {
        Box::pin(async move {
            self.lanes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let now = tokio::time::Instant::now();
            let deadline = now.checked_add(limit).unwrap_or(now);
            loop {
                let finished = self
                    .threads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .all(JoinHandle::is_finished);
                if finished {
                    return true;
                }
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    }
}

/// One set of engine threads, shared between their request futures.
struct ThreadEngine {
    limits: PoolLimits,
}

impl ThreadEngine {
    fn run(self: Arc<Self>, mut jobs: mpsc::Receiver<Job>) {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                crate::log::record(
                    "engine-failed",
                    serde_json::json!({ "error": error.to_string() }),
                );
                while let Ok(job) = jobs.try_recv() {
                    drop(job);
                }
                return;
            }
        };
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
    }

    async fn serve_request(&self, job: Job) -> EngineEnd {
        if !job.control.give() {
            return EngineEnd::Stopped { given: false };
        }

        let deadline_ms = job.request.head.limits.deadline_ms;
        let deadline = Duration::from_millis(deadline_ms);
        let now = tokio::time::Instant::now();
        let ends = now.checked_add(deadline).unwrap_or(now);
        if !send_engine_event(&job.events, EngineMessage::Given, ends).await {
            return EngineEnd::Failed;
        }

        let script = Arc::clone(&job.version.script);

        let events = job.events.clone();
        let program = Arc::clone(&job.program);
        let mut stopped = job.stopped.clone();
        if *stopped.borrow_and_update() {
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
            let host = Arc::new(EngineHostOps::new(
                head,
                Arc::clone(&job.program),
                job.events.clone(),
                Arc::clone(&job.call_bounds),
                program_request_stream,
                ends,
            ));
            let limits = RuntimeLimits {
                heap_max_mb: head.limits.heap_max_mb,
                max_cpu_time_ms: head.limits.cpu_ms,
                max_wall_clock_time_ms: head.limits.deadline_ms,
                ..RuntimeLimits::default()
            };
            let ops: OperationsHandle = Arc::clone(&host) as OperationsHandle;
            let stream_manager = Arc::new(StreamManager::new());
            host.set_stream_manager(Arc::clone(&stream_manager));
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
                Err(reason) => {
                    host.uncaught(&describe(&reason)).await;
                    return EngineEnd::Failed;
                }
            };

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
            match (ran, answer) {
                (_, Ok(answer)) => EngineEnd::Answered(answer),
                (Err(reason), Err(_)) => {
                    host.uncaught(&describe(&reason)).await;
                    EngineEnd::Failed
                }
                (Ok(()), Err(error)) => {
                    host.uncaught(&error).await;
                    EngineEnd::Failed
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
                Err(_) => {
                    uncaught(
                        &events,
                        &format!(
                            "the request did not finish within {} ms",
                            deadline.as_millis()
                        ),
                    )
                    .await;
                    EngineEnd::Failed
                }
            }
        };
        program.end_puts().await;
        outcome
    }
}

struct RequestBodyBridge {
    program_stream: u64,
    sender: mpsc::Sender<Result<Bytes, String>>,
}

fn http_request(
    body: RequestBody,
    head: &boundary::RequestHead,
) -> Option<(HttpRequest, Option<RequestBodyBridge>)> {
    let method: HttpMethod = head.method.parse().ok()?;
    let headers = head.headers.iter().cloned().collect();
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
    let Some(mut first_read) = streams.watch_host_fed_read(local_stream) else {
        return;
    };
    if !*first_read.borrow() && first_read.wait_for(|read| *read).await.is_err() {
        return;
    }
    let mut source = program
        .take_body(bridge.program_stream, host.remaining_ms())
        .await;
    loop {
        let piece = match source.recv().await {
            Some(BodyMessage::Chunk(bytes)) => Ok(bytes),
            Some(BodyMessage::End) => break,
            Some(BodyMessage::Failure(error)) => Err(error),
            None => Err("the program body ended without its end".to_owned()),
        };
        let terminal = piece.is_err();
        if bridge.sender.send(piece).await.is_err() || terminal {
            break;
        }
    }
}

async fn uncaught(events: &EngineEventSender, reason: &str) {
    let _ = send_engine_event(
        events,
        EngineMessage::Uncaught {
            reason: reason.to_owned(),
        },
        tokio::time::Instant::now() + EVENT_SEND_TIMEOUT,
    )
    .await;
}

fn describe(reason: &TerminationReason) -> String {
    match reason {
        TerminationReason::Exception(message) => message.clone(),
        TerminationReason::CpuTimeLimit => "the request used more CPU time than it may".to_owned(),
        TerminationReason::WallClockTimeout => "the request took longer than it may".to_owned(),
        TerminationReason::MemoryLimit => "the request used more memory than it may".to_owned(),
        other => format!("the request could not run: {other:?}"),
    }
}

/// Reads an answer whole unless it is an unread stream the host fed.
async fn collect(
    stream_manager: &Arc<StreamManager>,
    host: &EngineHostOps,
    response: oneshot::Receiver<HttpResponse>,
    max_body_bytes: usize,
    request_stream: Option<u64>,
) -> Result<EngineAnswer, String> {
    let response = response
        .await
        .map_err(|_| "the Application gave no response".to_owned())?;
    let host_fed = stream_manager.host_response();
    let body = match response.body {
        ResponseBody::None => EngineAnswerBody::Whole(Bytes::new()),
        ResponseBody::Bytes(bytes) => {
            if bytes.len() > max_body_bytes {
                return Err(format!(
                    "the response body is larger than {max_body_bytes} bytes"
                ));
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
                    return Err("the unread response body has no program stream".to_owned());
                };
                drop(chunks);
                return Ok(EngineAnswer {
                    status: response.status,
                    headers: response.headers,
                    body: EngineAnswerBody::Unread { stream },
                });
            }
            let mut body = BytesMut::new();
            let mut chunks = chunks;
            while let Some(chunk) = chunks.recv().await {
                let chunk = chunk.map_err(|error| format!("the response body failed: {error}"))?;
                if body.len().saturating_add(chunk.len()) > max_body_bytes {
                    return Err(format!(
                        "the response body is larger than {max_body_bytes} bytes"
                    ));
                }
                body.extend_from_slice(&chunk);
            }
            EngineAnswerBody::Whole(body.freeze())
        }
    };
    Ok(EngineAnswer {
        status: response.status,
        headers: response.headers,
        body,
    })
}
