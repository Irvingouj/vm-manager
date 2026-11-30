//! The program side of one Application request.
//!
//! It owns the request, the Gateway calls, logs, transactions, bodies and
//! cancellation. The engine knows only the messages in `boundary`.

mod host;

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use hyper::header::{HeaderName, HeaderValue};
use openworkers_core::{HttpRequest, RequestBody};
use openworkers_runtime_v8::runtime::stream_manager::StreamManager;
use parking_lot::Mutex;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};

use crate::app_logs::{Collected, Phase};
use crate::boundary::{
    self, EngineAnswerBody, EngineEnd, EngineLimits, EngineMessage, EngineRequest, HeaderText,
    PrintLevel, PrintPhase, RequestBody as BoundaryBody, RequestHead, SubmitError, VersionCode,
    VersionKey,
};
use crate::engine::{EngineFailed, LocalEngine, PoolLimits};
use crate::gateway::{Gateway, Transactions};
use crate::log;
use crate::registry::{ApplicationName, Declared, Serving, Stop};
use crate::storage::bodies::{Bodies, Sending};
use crate::task::{Ended, OwnedTask};
use crate::user::User;
use host::{RequestProgram, TakenStream};

/// Whose request is in flight, for which Application. Fixed when the
/// request starts; the program speaks for it, and for nothing else.
pub struct InFlight {
    /// The request's id, as in `x-vm-request-id` and the log.
    pub request: Arc<str>,
    pub user: User,
    /// The Application's name, shared (an `Arc`) with the serving Version and
    /// with every operation of the request that keys a bound or a record by
    /// it: a copy of the registry's `Serving.application`, never read from
    /// the request. An `Arc<str>` and not an `ApplicationName` (a `String`):
    /// the gateway's bounds, the outbound turns, Storage's guards and usage
    /// key by this `Arc` and clone it for each operation; the name passed
    /// the registry's rule when the Version was put in place.
    pub application: Arc<str>,
    /// The Version running the request.
    pub version: u64,
    /// That Version's Declared access.
    pub declared: Arc<Declared>,
    /// The transactions it holds open (blackbox/CONTRACT.md,
    /// "Transactions"): they belong to it, and are rolled back when it ends.
    pub transactions: Transactions,
    /// What its context printed and did not catch, for its log entry.
    pub collected: Collected,
    /// The bodies this request holds open: their places, pumps and put tasks,
    /// and the signal of the request's end.
    pub bodies: Arc<Bodies>,
    /// The host calls not yet answered of this request.
    pub calls: Arc<crate::gateway::RequestCalls>,
    /// The request's stated `content-length`, when there was one.
    pub content_length: Option<u64>,
    /// The program-side stream manager. Gateway operations and request bodies
    /// live here; the engine has only stand-ins for streams it reads.
    pub streams: std::sync::OnceLock<Arc<StreamManager>>,
    /// Fired when an administrator disables the Application.
    pub stop: Arc<Stop>,
    /// The outbound calls of this request.
    pub fetches: crate::outbound::Turns,
    /// When the request's own time ends, set from the remaining time on the
    /// engine's clock when the program first handles a call or body request.
    pub ends: std::sync::OnceLock<tokio::time::Instant>,
}

impl std::fmt::Debug for InFlight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InFlight")
            .field("request", &self.request)
            .field("user", &self.user)
            .field("application", &self.application)
            .field("version", &self.version)
            .field("declared", &self.declared)
            .finish_non_exhaustive()
    }
}

/// What the Application answered.
#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    /// The headers the code set that are headers at all (a name or a value
    /// that is not one is gone), in the order it set them.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub body: AnswerBody,
}

/// The answer's body.
#[derive(Debug)]
pub enum AnswerBody {
    /// The whole body, at most `Limits::max_body_bytes`.
    Whole(Bytes),
    /// A body the host itself feeds, given back unread.
    Streamed {
        /// The connection's byte channel (`crate::sent` takes it): a failure
        /// is the text a reader of a failed body is told.
        chunks: mpsc::Receiver<Result<Bytes, String>>,
        /// What feeds the body and must outlive the request's code.
        held: Vec<OwnedTask>,
        /// The length the platform states, when it knows one.
        length: Option<u64>,
    },
}

/// How a request ended.
#[derive(Debug)]
pub enum Outcome {
    Answered(Answer),
    Failed,
    Busy,
    Stopped { given: bool },
}

/// How long a stopped request waits for the engine to report that it stopped.
const STOPPED_WAIT: Duration = Duration::from_millis(500);

/// The limits of the runner. Each is a bound on memory or time.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Engine threads.
    pub threads: NonZeroUsize,
    /// Requests one engine thread runs at once.
    pub requests_per_thread: usize,
    /// Requests waiting for an engine thread, per thread.
    pub queue_per_thread: usize,
    /// The longest a request may take, waitUntil work included.
    pub deadline: Duration,
    /// CPU time a request may use.
    pub cpu: Duration,
    /// The largest heap of one context.
    pub heap_max_mb: usize,
    /// The largest response body; past it the request fails.
    pub max_body_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        let threads = std::thread::available_parallelism()
            .map_or(2, NonZeroUsize::get)
            .clamp(2, 8);
        Self {
            threads: NonZeroUsize::new(threads).unwrap_or(NonZeroUsize::MIN),
            requests_per_thread: 32,
            queue_per_thread: 64,
            deadline: Duration::from_secs(30),
            cpu: Duration::from_millis(2_000),
            heap_max_mb: 64,
            max_body_bytes: 8 * 1024 * 1024,
        }
    }
}

pub struct RequestRunner {
    engine: Arc<dyn boundary::Engine>,
    limits: Limits,
    gateway: Arc<dyn Gateway>,
    program_slots: Arc<Semaphore>,
    /// The task of each request under way (bounded by `program_slots`): the
    /// ended ones are let go as another is added.
    program_tasks: Mutex<Vec<OwnedTask>>,
}

impl RequestRunner {
    /// Starts the engine threads.
    pub fn start(limits: &Limits, gateway: &Arc<dyn Gateway>) -> std::io::Result<Self> {
        let engine = LocalEngine::start(PoolLimits {
            threads: limits.threads,
            requests_per_thread: limits.requests_per_thread,
            queue_per_thread: limits.queue_per_thread,
        })?;
        let lane_capacity = limits
            .queue_per_thread
            .max(1)
            .saturating_add(limits.requests_per_thread.max(1))
            .saturating_add(1);
        let program_capacity = lane_capacity
            .saturating_mul(limits.threads.get())
            .clamp(1, Semaphore::MAX_PERMITS);
        Ok(Self {
            engine: Arc::new(engine),
            limits: limits.clone(),
            gateway: Arc::clone(gateway),
            program_slots: Arc::new(Semaphore::new(program_capacity)),
            program_tasks: Mutex::new(Vec::new()),
        })
    }

    /// Stops the engine threads. A thread still running at the limit ends by
    /// itself when its request ends.
    pub async fn stop(self, limit: Duration) -> bool {
        let now = tokio::time::Instant::now();
        let deadline = now.checked_add(limit).unwrap_or(now);
        let engine_stopped = self.engine.stop(limit).await;
        // Taken out of the lock before any wait: no guard across an await.
        let tasks = std::mem::take(&mut *self.program_tasks.lock());
        let mut tasks_stopped = true;
        for task in tasks {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            // A task still running when the time is up is aborted.
            if task.ends_within(left).await != Ended::InTime {
                tasks_stopped = false;
            }
        }
        engine_stopped && tasks_stopped
    }

    /// Runs one request to its end. `asked` says when its body is first
    /// asked for: the runtime's own signal (`StreamManager::watch_asked`),
    /// whose value is a `bool`.
    pub async fn run(
        &self,
        in_flight: Arc<InFlight>,
        serving: Arc<Serving>,
        request: HttpRequest,
        asked: watch::Sender<bool>,
    ) -> Outcome {
        if in_flight.stop.is_stopped() {
            end_request(&in_flight);
            return Outcome::Stopped { given: false };
        }
        let permit = match Arc::clone(&self.program_slots).try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                end_request(&in_flight);
                return Outcome::Busy;
            }
        };
        // A Version only serves under a name the registry made: one that is
        // not a name is a failure of the program's own, never run.
        let Ok(application) = ApplicationName::shaped(&serving.application) else {
            log_engine_failure(&serving);
            end_request(&in_flight);
            return Outcome::Failed;
        };
        let version = VersionKey {
            application,
            version: serving.version,
        };

        let streams = Arc::new(StreamManager::new());
        streams.watch_asked(asked);
        let Some((request, request_body)) = split_request(request, &streams) else {
            end_request(&in_flight);
            return Outcome::Failed;
        };
        drop(in_flight.streams.set(Arc::clone(&streams)));
        // These copies are the owned fields the engine receives; the program
        // keeps the original request identity and the rest of InFlight.
        // A process transport needs these independent, serializable values.
        let head = RequestHead {
            request: in_flight.request.to_string(),
            version: version.clone(),
            // The engine's copy of the User: its thread owns what it is told.
            user_id: in_flight.user.id.clone(),
            groups: in_flight.user.groups.clone(),
            method: request.method,
            url: request.url,
            headers: request.headers,
            has_body: !matches!(&request_body, BoundaryBody::None),
            content_length: in_flight.content_length,
            limits: EngineLimits {
                deadline: self.limits.deadline,
                cpu: self.limits.cpu,
                heap_max_mb: self.limits.heap_max_mb,
                max_body_bytes: self.limits.max_body_bytes,
            },
        };
        let engine_request = EngineRequest {
            head,
            body: request_body,
        };
        let program = Arc::new(RequestProgram::new(
            Arc::clone(&in_flight),
            Arc::clone(&self.gateway),
        ));
        let (answer, reply) = oneshot::channel();
        let engine = Arc::clone(&self.engine);
        let limits = self.limits.clone();
        let in_flight_task = Arc::clone(&in_flight);
        let serving_task = Arc::clone(&serving);
        let program_task = Arc::clone(&program);
        let end_guard = RequestEndGuard::new(Arc::clone(&in_flight_task));
        let task = OwnedTask::spawn(async move {
            let result = RequestTask {
                engine,
                limits,
                in_flight: in_flight_task,
                serving: serving_task,
                version,
                request: engine_request,
                program: program_task,
                permit,
                end_guard,
            }
            .run()
            .await;
            let _sent = answer.send(result);
        });
        self.own_program_task(task);
        reply.await.unwrap_or(Outcome::Failed)
    }

    fn own_program_task(&self, task: OwnedTask) {
        let mut tasks = self.program_tasks.lock();
        tasks.retain(|task| !task.is_finished());
        tasks.push(task);
    }
}

struct RequestTask {
    engine: Arc<dyn boundary::Engine>,
    limits: Limits,
    in_flight: Arc<InFlight>,
    serving: Arc<Serving>,
    version: VersionKey,
    request: EngineRequest,
    program: Arc<RequestProgram>,
    permit: tokio::sync::OwnedSemaphorePermit,
    end_guard: RequestEndGuard,
}

/// Ends the request's resources once: by the task that ran it, or, when that
/// task is dropped first, by its drop.
struct RequestEndGuard {
    in_flight: Arc<InFlight>,
    active: bool,
}

impl RequestEndGuard {
    fn new(in_flight: Arc<InFlight>) -> Self {
        Self {
            in_flight,
            active: true,
        }
    }

    fn finish(&mut self, response_stream: Option<u64>) {
        if self.active {
            self.active = false;
            end_request_with_response_stream(&self.in_flight, response_stream);
        }
    }

    fn end_transactions(&self) {
        self.in_flight.transactions.end();
    }
}

impl Drop for RequestEndGuard {
    fn drop(&mut self) {
        self.finish(None);
    }
}

impl RequestTask {
    async fn run(self) -> Outcome {
        let Self {
            engine,
            limits,
            in_flight,
            serving,
            version,
            request,
            program,
            permit,
            mut end_guard,
        } = self;
        if in_flight.stop.is_stopped() {
            end_guard.finish(None);
            return Outcome::Stopped { given: false };
        }
        let request_id = request.head.request.clone();
        let program_for_engine = Arc::clone(&program);
        let engine_program: Arc<dyn boundary::Program> = program_for_engine;
        let events = match engine.run(request, Arc::clone(&engine_program)).await {
            Ok(events) => events,
            Err(failure) => match failure.reason {
                SubmitError::NotLoaded => {
                    let retry_request = failure.request;
                    if in_flight.stop.is_stopped() {
                        end_guard.finish(None);
                        return Outcome::Stopped { given: false };
                    }
                    let code = VersionCode {
                        key: version,
                        code: serving.bundle.to_string(),
                    };
                    if engine.load_version(code).await.is_err() {
                        log_engine_failure(&serving);
                        end_guard.finish(None);
                        return Outcome::Failed;
                    }
                    if in_flight.stop.is_stopped() {
                        end_guard.finish(None);
                        return Outcome::Stopped { given: false };
                    }
                    match engine.run(retry_request, engine_program).await {
                        Ok(events) => events,
                        Err(failure) if failure.reason == SubmitError::Busy => {
                            end_guard.finish(None);
                            return Outcome::Busy;
                        }
                        Err(_) => {
                            if in_flight.stop.is_stopped() {
                                end_guard.finish(None);
                                return Outcome::Stopped { given: false };
                            }
                            log_engine_failure(&serving);
                            end_guard.finish(None);
                            return Outcome::Failed;
                        }
                    }
                }
                SubmitError::Busy => {
                    end_guard.finish(None);
                    return Outcome::Busy;
                }
                SubmitError::Stopped => {
                    end_guard.finish(None);
                    return Outcome::Failed;
                }
            },
        };

        let backstop = tokio::time::Instant::now()
            .checked_add(limits.deadline)
            .and_then(|deadline| deadline.checked_add(Duration::from_secs(1)))
            .unwrap_or_else(tokio::time::Instant::now);
        let mut stop_deadline = None;
        let mut given = false;
        let mut events = events;
        loop {
            let next = tokio::select! {
                biased;
                event = events.recv() => Some(event),
                () = in_flight.stop.stopped(), if stop_deadline.is_none() => {
                    engine.end(request_id.clone());
                    end_guard.end_transactions();
                    stop_deadline = Some(
                        tokio::time::Instant::now()
                            .checked_add(STOPPED_WAIT)
                            .unwrap_or_else(tokio::time::Instant::now),
                    );
                    None
                }
                () = tokio::time::sleep_until(backstop), if stop_deadline.is_none() => {
                    engine.end(request_id.clone());
                    drop(permit);
                    end_guard.finish(None);
                    return Outcome::Failed;
                }
                () = async {
                    if let Some(deadline) = stop_deadline {
                        tokio::time::sleep_until(deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    drop(permit);
                    end_guard.finish(None);
                    return Outcome::Stopped { given };
                }
            };
            let Some(event) = next else {
                continue;
            };
            let Some(event) = event else {
                drop(permit);
                end_guard.finish(None);
                return if stop_deadline.is_some() {
                    Outcome::Stopped { given }
                } else {
                    Outcome::Failed
                };
            };
            match event {
                EngineMessage::Given => {
                    given = true;
                }
                EngineMessage::Printed {
                    level,
                    message,
                    phase,
                } => record_printed(&in_flight, level, message, phase),
                EngineMessage::Uncaught { reason } => record_uncaught(&in_flight, &reason),
                EngineMessage::Ended(ended) => {
                    drop(permit);
                    if stop_deadline.is_some() {
                        let stopped_given = match ended {
                            EngineEnd::Stopped { given } => given,
                            EngineEnd::Answered(_) | EngineEnd::Failed => true,
                        };
                        end_guard.finish(None);
                        return Outcome::Stopped {
                            given: stopped_given,
                        };
                    }
                    let Concluded {
                        outcome,
                        response_stream,
                    } = outcome(ended, &in_flight, &program);
                    end_guard.finish(response_stream);
                    return outcome;
                }
            }
        }
    }
}

fn log_engine_failure(serving: &Serving) {
    log::report(&EngineFailed {
        application: Some(&serving.application),
        error: None,
    });
}

log::record_type! {
    /// A line Application code printed: `request` and `user` only while the
    /// request is in flight (a line of the script's loading has neither).
    PrintedRecord<'a> = "printed", Info {
        request: Option<&'a str>,
        application: &'a str,
        user: Option<&'a str>,
        level: PrintLevel,
        message: &'a str,
    }
}

log::record_type! {
    /// An error the Application's code did not catch.
    UncaughtRecord<'a> = "uncaught", Error {
        request: &'a str,
        application: &'a str,
        user: &'a str,
        error: &'a str,
    }
}

/// The request as the runtime handed it, without its body.
struct SplitRequest {
    method: String,
    url: String,
    headers: Vec<HeaderText>,
}

/// The request's head and its body as the boundary carries them; none when
/// the body's stream cannot be made.
fn split_request(
    request: HttpRequest,
    streams: &Arc<StreamManager>,
) -> Option<(SplitRequest, BoundaryBody)> {
    let HttpRequest {
        method,
        url,
        headers,
        body,
    } = request;
    let body = match body {
        RequestBody::None => BoundaryBody::None,
        RequestBody::Bytes(bytes) => BoundaryBody::Bytes(bytes),
        RequestBody::Stream(chunks) => {
            BoundaryBody::ProgramStream(streams.pump_request_body(chunks)?)
        }
    };
    Some((
        SplitRequest {
            method: method.to_string(),
            url,
            headers: headers
                .into_iter()
                .map(|(name, value)| HeaderText { name, value })
                .collect(),
        },
        body,
    ))
}

fn record_printed(in_flight: &InFlight, level: PrintLevel, message: String, phase: PrintPhase) {
    let in_request = matches!(phase, PrintPhase::Request);
    log::report(&PrintedRecord {
        request: in_request.then_some(&*in_flight.request),
        application: &in_flight.application,
        user: in_request.then_some(in_flight.user.id.as_str()),
        level,
        message: &message,
    });
    match phase {
        PrintPhase::Request => in_flight.collected.printed(level, message, Phase::Handling),
        PrintPhase::Loading => in_flight.collected.printed(level, message, Phase::Loading),
        PrintPhase::Ended => {}
    }
}

fn record_uncaught(in_flight: &InFlight, reason: &str) {
    log::report(&UncaughtRecord {
        request: &in_flight.request,
        application: &in_flight.application,
        user: in_flight.user.id.as_str(),
        error: reason,
    });
    in_flight.collected.uncaught(reason);
}

fn end_request(in_flight: &InFlight) {
    end_request_with_response_stream(in_flight, None);
}

fn end_request_with_response_stream(in_flight: &InFlight, response_stream: Option<u64>) {
    in_flight.transactions.end();
    in_flight.bodies.end();
    if let Some(streams) = in_flight.streams.get() {
        streams.end_except(response_stream);
    }
}

/// How the engine's end is answered, and the stream of the answer's body
/// that outlives the request, when there is one.
struct Concluded {
    outcome: Outcome,
    response_stream: Option<u64>,
}

/// The headers the Application's code gave, read as names and values; one
/// that is not a header is gone.
fn code_headers(code: Vec<HeaderText>) -> Vec<(HeaderName, HeaderValue)> {
    code.into_iter()
        .filter_map(|header| {
            Some((
                HeaderName::try_from(header.name).ok()?,
                HeaderValue::try_from(header.value).ok()?,
            ))
        })
        .collect()
}

fn outcome(ended: EngineEnd, in_flight: &InFlight, program: &RequestProgram) -> Concluded {
    match ended {
        EngineEnd::Answered(answer) => {
            let (body, response_stream) = match answer.body {
                EngineAnswerBody::Whole(bytes) => (AnswerBody::Whole(bytes), None),
                EngineAnswerBody::Unread { stream } => {
                    let Some(TakenStream { chunks, pump }) = program.take_stream(stream) else {
                        return Concluded {
                            outcome: Outcome::Failed,
                            response_stream: None,
                        };
                    };
                    let mut held = vec![pump];
                    let length = if let Some(Sending { pump, length }) =
                        in_flight.bodies.take_for_sending(stream)
                    {
                        held.push(pump);
                        length
                    } else {
                        None
                    };
                    (
                        AnswerBody::Streamed {
                            chunks,
                            held,
                            length,
                        },
                        Some(stream),
                    )
                }
            };
            Concluded {
                outcome: Outcome::Answered(Answer {
                    status: answer.status,
                    headers: code_headers(answer.headers),
                    body,
                }),
                response_stream,
            }
        }
        EngineEnd::Failed => Concluded {
            outcome: Outcome::Failed,
            response_stream: None,
        },
        EngineEnd::Stopped { given } => Concluded {
            outcome: Outcome::Stopped { given },
            response_stream: None,
        },
    }
}
