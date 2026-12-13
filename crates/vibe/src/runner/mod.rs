//! The program side of one Application request.
//!
//! It owns the request, the Gateway calls, logs, transactions, bodies and
//! cancellation. The engine knows only the messages in `boundary`.

mod host;
mod load;
#[cfg(test)]
mod race_tests;

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use hyper::header::{HeaderName, HeaderValue};
use parking_lot::Mutex;
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::app_logs::{Collected, Phase};
use crate::body_streams::BodyStreams;
use crate::boundary::{
    self, AskedSignal, Code, ConsoleLevel, Cut, EndLimit, EngineAnswerBody, EngineEnd,
    EngineLimits, EngineMessage, EngineRequest, HeaderText, LoadError, LoadWord, PoolLimits,
    PrintPhase, ProcessEnd, RequestBody as BoundaryBody, RequestHead, RequestMethod, SubmitError,
    VersionCode, VersionKey,
};
use crate::engine_processes::ProcessEngine;
use crate::gateway::{Gateway, Transactions};
use crate::limits::{Current, LimitSet};
use crate::log;
use crate::origin::{Address, Host, Scheme};
use crate::registry::{ApplicationName, Declared, Serving, Stop};
use crate::shares::{Kind, Mentions, Place, Places};
use crate::storage::bodies::{Bodies, Held};
use crate::task::{Ended, OwnedTask};
use crate::user::User;
use host::{RequestProgram, TakenStream};

/// Whose request is in flight, for which Application. Fixed when the
/// request starts; the program speaks for it, and for nothing else.
pub struct InFlight {
    pub(crate) origin: crate::jobs::Origin,
    /// The request's id, as in `x-vm-request-id` and the log.
    pub request: Arc<str>,
    pub user: User,
    /// The Application's name, the registry's `Serving.application` (its
    /// `Arc` shared, not copied), never read from the request.
    pub application: ApplicationName,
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
    /// The program's side of the request's body streams. Gateway operations
    /// and request bodies live here; the engine has only stand-ins for
    /// streams it reads.
    pub streams: std::sync::OnceLock<Arc<BodyStreams>>,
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
    /// The whole body, at most `response-size` (crate::limits).
    Whole(Bytes),
    /// A body the host itself feeds, given back unread.
    Streamed {
        /// The connection's channel (`crate::sent` takes it): its end is
        /// said (`BodyMessage::End`); a failure, a source gone or a close
        /// with no word is a body that ended early.
        chunks: mpsc::Receiver<boundary::BodyMessage>,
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
    /// The platform ended the request at a limit (blackbox/CONTRACT.md, "A
    /// request ended at a limit: what the User is answered").
    Limit(EndLimit),
    /// Answered `503` with `retry-after` of these seconds, none of its
    /// code run: the program's busy answer ([`BUSY_RETRY`]: no room in the
    /// program, in its Application's share, or in its engine process), or
    /// the wait before an engine process that fell is started again.
    RetryAfter(u64),
    Stopped {
        given: bool,
    },
}

impl Outcome {
    pub(crate) fn given(&self) -> bool {
        match self {
            Self::Answered(_) | Self::Failed | Self::Limit(_) => true,
            Self::RetryAfter(_) => false,
            Self::Stopped { given } => *given,
        }
    }

    /// A disable before the answer wins, retaining whether code ran.
    pub(crate) fn after_stop(self, stop: &Stop) -> Self {
        if stop.is_stopped() {
            Self::Stopped {
                given: self.given(),
            }
        } else {
            self
        }
    }
}

/// A Job's event comes only from its committed start in `InFlight`.
/// Only an HTTP request can supply a body or its first-read signal.
pub(crate) enum Invocation<'a> {
    Http {
        request: Incoming,
        asked: AskedSignal,
    },
    Job {
        domain: &'a str,
    },
}

/// The `retry-after` of the program's busy answer (blackbox/CONTRACT.md,
/// "Limits per request: When the program has no room for one more
/// request"): one answer, whether the program's room, the Application's
/// share or its engine process had no place.
pub const BUSY_RETRY: u64 = 1;

/// The part of the program's room one Application may hold: a half. Its
/// engine process runs 32 requests a thread at once, which a quarter (24 a
/// thread) would refuse; two Applications at their share fill the program.
const REQUESTS_SHARE_DIVISOR: usize = 2;

/// How long a stopped request waits for the engine to report that it stopped.
const STOPPED_WAIT: Duration = Duration::from_millis(500);

/// The sizes of the runner. What one request may use is not here: it is the
/// installation's limits (crate::limits), which the runner takes for each
/// request from [`crate::limits::Current`] when its code is given it.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Engine threads.
    pub threads: NonZeroUsize,
    /// Requests one engine thread runs at once.
    pub requests_per_thread: usize,
    /// Requests waiting for an engine thread, per thread.
    pub queue_per_thread: usize,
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
        }
    }
}

impl Limits {
    /// The sizes of a runner that makes one load and nothing else (`vibe
    /// check`'s `load`, under the default limits): one engine thread, which
    /// runs the one load, in the one engine process of the one Application.
    pub fn for_one_load() -> Self {
        Self {
            threads: NonZeroUsize::MIN,
            requests_per_thread: 1,
            queue_per_thread: 1,
        }
    }
}

/// What the engine is told a request (or a load) may use: the set taken
/// once, when its code is given it.
pub(crate) fn engine_limits(set: LimitSet) -> EngineLimits {
    EngineLimits {
        deadline: set.request_time(),
        cpu: set.request_cpu(),
        memory_mib: set.request_memory_mib(),
        max_body_bytes: set.response_size_bytes(),
        operations: set.request_operations(),
    }
}

pub struct RequestRunner {
    engine: Arc<dyn boundary::Engine>,
    /// The installation's limits, read once for each request.
    current: Arc<Current>,
    gateway: Arc<dyn Gateway>,
    /// The program's room: 97 requests an engine thread (a lane's queue,
    /// its running requests and one), loads included.
    program_slots: Arc<Semaphore>,
    /// One Application's share of the room for requests (a half of it),
    /// taken before the program's: loads take none.
    request_shares: Places,
    /// The task of each request under way (bounded by `program_slots`): the
    /// ended ones are let go as another is added.
    program_tasks: Mutex<Vec<OwnedTask>>,
    /// The number of the next load of a bundle (`load.rs`): its code's key.
    loads: std::sync::atomic::AtomicU64,
}

impl RequestRunner {
    /// Starts the engine processes' manager: the processes themselves are
    /// started for each Application when it has a request.
    pub fn start(
        limits: &Limits,
        current: Arc<Current>,
        gateway: &Arc<dyn Gateway>,
        mentions: Arc<Mentions>,
    ) -> std::io::Result<Self> {
        let executable = std::env::current_exe()?;
        let engine = ProcessEngine::start(
            &PoolLimits {
                threads: limits.threads,
                requests_per_thread: limits.requests_per_thread,
                queue_per_thread: limits.queue_per_thread,
            },
            executable,
        )?;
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
            current,
            gateway: Arc::clone(gateway),
            program_slots: Arc::new(Semaphore::new(program_capacity)),
            request_shares: Places::shared(
                (program_capacity / REQUESTS_SHARE_DIVISOR).max(1),
                mentions,
                Kind::Requests,
            ),
            program_tasks: Mutex::new(Vec::new()),
            loads: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Stops the engine processes. A process still there at the limit is
    /// ended with its group by the program (never left to end by itself).
    pub async fn stop(&self, limit: Duration) -> bool {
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

    /// Runs one HTTP request or committed Job attempt to its end.
    pub(crate) async fn run(
        &self,
        in_flight: Arc<InFlight>,
        serving: Arc<Serving>,
        invocation: Invocation<'_>,
    ) -> Outcome {
        if in_flight.stop.is_stopped() {
            end_request(&in_flight);
            return Outcome::Stopped { given: false };
        }
        // Its Application's share first, then the program's room: never
        // waited for. A refusal for the share writes its `share-full`.
        let Some(share) = self.request_shares.try_place(&serving.application) else {
            self.request_shares.refused(&serving.application);
            end_request(&in_flight);
            return Outcome::RetryAfter(BUSY_RETRY);
        };
        let permit = match Arc::clone(&self.program_slots).try_acquire_owned() {
            Ok(program) => Room {
                _program: program,
                _share: share,
            },
            Err(_) => {
                end_request(&in_flight);
                return Outcome::RetryAfter(BUSY_RETRY);
            }
        };
        // The name's `Arc` is shared, not copied.
        let version = VersionKey {
            application: serving.application.clone(),
            version: Code::Version(serving.version),
        };

        let streams = Arc::new(BodyStreams::new());
        let Some((request, request_body)) = split_request(invocation, &in_flight, &streams) else {
            end_request(&in_flight);
            return Outcome::Failed;
        };
        drop(in_flight.streams.set(Arc::clone(&streams)));
        // The request's limits, once: as they are now, for the whole request
        // (a change made while it runs does not reach it).
        let set = self.current.now();
        // These copies are the owned fields the engine receives; the program
        // keeps the original request identity and the rest of InFlight.
        // A process transport needs these independent, serializable values.
        let head = RequestHead {
            job: request.job,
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
            limits: engine_limits(set),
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
        let deadline = set.request_time();
        let in_flight_task = Arc::clone(&in_flight);
        let serving_task = Arc::clone(&serving);
        let program_task = Arc::clone(&program);
        let end_guard = RequestEndGuard::new(Arc::clone(&in_flight_task));
        let task = OwnedTask::spawn(async move {
            let result = RequestTask {
                engine,
                deadline,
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
        if matches!(in_flight.origin, crate::jobs::Origin::Job(_)) {
            // A foreground request may outlive its client. A Job must not
            // outlive its lease: dropping this wait aborts the program task,
            // ends transactions and tells the engine to end the request.
            let mut running =
                LoanGuard::new(Arc::clone(&self.engine), in_flight.request.to_string());
            let outcome = reply.await.unwrap_or(Outcome::Failed);
            running.running();
            drop(task);
            return outcome;
        }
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
    /// `request-time` as it was when the request was taken.
    deadline: Duration,
    in_flight: Arc<InFlight>,
    serving: Arc<Serving>,
    version: VersionKey,
    request: EngineRequest,
    program: Arc<RequestProgram>,
    permit: Room,
    end_guard: RequestEndGuard,
}

/// A request's place in the program's room and in its Application's share,
/// held until its code has ended and given back together.
struct Room {
    _program: tokio::sync::OwnedSemaphorePermit,
    _share: Place,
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

/// The engine's hold on a request that has not yet run: a request refused
/// `NotLoaded` is kept its process's claim (a loan) until its next `run`.
/// This is held by the loop that runs the request and lets the engine know
/// the request is over wherever the loop is left (a stop, a Version that did
/// not load, the limit), so that no path gives the claim back by a call of its
/// own; the loop sets it aside once the request is running (the engine's own
/// end then says it).
struct LoanGuard {
    engine: Arc<dyn boundary::Engine>,
    request: Option<String>,
}

impl LoanGuard {
    fn new(engine: Arc<dyn boundary::Engine>, request: String) -> Self {
        Self {
            engine,
            request: Some(request),
        }
    }

    fn running(&mut self) {
        self.request = None;
    }
}

impl Drop for LoanGuard {
    fn drop(&mut self) {
        if let Some(request) = self.request.take() {
            self.engine.end(request);
        }
    }
}

impl Drop for RequestEndGuard {
    fn drop(&mut self) {
        self.finish(None);
    }
}

impl RequestTask {
    async fn run(self) -> Outcome {
        // The moment the runner took the request (its task starts at once).
        let taken = tokio::time::Instant::now();
        let Self {
            engine,
            deadline,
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
        // The request's time limit counts from when the runner took it: a wait
        // for a process to start, or for a Version's code, is inside it.
        let limit = taken
            .checked_add(deadline)
            .unwrap_or_else(tokio::time::Instant::now);
        let program_for_engine = Arc::clone(&program);
        let engine_program: Arc<dyn boundary::Program> = program_for_engine;
        // The request is given to its Application's engine process; a process
        // that has not the Version says so, and the Version is given to it
        // and the request is tried again. The process may end between the
        // Version and the run (it fell, or it was ended for room): it is then
        // tried again, until the request's own limit, not a number of times
        // (every try waits on something bounded by `limit`).
        let mut request = request;
        let mut loan = LoanGuard::new(Arc::clone(&engine), request_id.clone());
        let events = loop {
            let failure = match engine.run(request, Arc::clone(&engine_program)).await {
                Ok(events) => {
                    loan.running();
                    break events;
                }
                Err(failure) => failure,
            };
            match failure.reason {
                SubmitError::NotLoaded => {
                    let retry_request = failure.request;
                    if in_flight.stop.is_stopped() {
                        end_guard.finish(None);
                        return Outcome::Stopped { given: false };
                    }
                    let code = VersionCode {
                        key: version.clone(),
                        code: serving.bundle.to_string(),
                    };
                    if let Err(error) = engine.load_version(code, limit).await {
                        end_guard.finish(None);
                        if let LoadError::RetryAfter(seconds) = error {
                            return Outcome::RetryAfter(seconds);
                        }
                        log_engine_failure(&serving, error.word(), &error.to_string());
                        return Outcome::Failed;
                    }
                    if in_flight.stop.is_stopped() {
                        end_guard.finish(None);
                        return Outcome::Stopped { given: false };
                    }
                    let remaining = limit.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        end_guard.finish(None);
                        // Loading the Version took the request's whole limit.
                        log_engine_failure(
                            &serving,
                            LoadError::TimedOut.word(),
                            &LoadError::TimedOut.to_string(),
                        );
                        return Outcome::Failed;
                    }
                    let mut retry_request = retry_request;
                    retry_request.head.limits.deadline = remaining;
                    request = retry_request;
                }
                SubmitError::Busy => {
                    end_guard.finish(None);
                    return Outcome::RetryAfter(BUSY_RETRY);
                }
                SubmitError::RetryAfter(seconds) => {
                    end_guard.finish(None);
                    return Outcome::RetryAfter(seconds);
                }
                SubmitError::Stopped => {
                    if in_flight.stop.is_stopped() {
                        end_guard.finish(None);
                        return Outcome::Stopped { given: false };
                    }
                    end_guard.finish(None);
                    return Outcome::Failed;
                }
            }
        };

        let backstop = tokio::time::Instant::now()
            .checked_add(deadline)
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
                    // The engine did not say the request's end a second past
                    // its time: it is ended at its time.
                    engine.end(request_id.clone());
                    drop(permit);
                    end_guard.finish(None);
                    return ended_at(&in_flight, EndLimit::Time);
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
                    cut,
                } => record_printed(
                    &in_flight,
                    Line {
                        level,
                        message,
                        cut,
                    },
                    phase,
                ),
                EngineMessage::Uncaught { reason, cut } => {
                    record_uncaught(&in_flight, &reason, cut);
                }
                EngineMessage::Ended(ended) => {
                    drop(permit);
                    if stop_deadline.is_some() {
                        let stopped_given = match ended {
                            EngineEnd::Stopped { given } => given,
                            EngineEnd::Answered(_)
                            | EngineEnd::Failed
                            | EngineEnd::Limit(_)
                            | EngineEnd::Loaded(_)
                            | EngineEnd::ProcessEnded(_) => true,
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

log::record_type! {
    /// The engine could not run an Application's code: a Version of the
    /// Application could not be installed or run.
    EngineFailed<'a> = "engine-failed", Error {
        #[serde(skip_serializing_if = "Option::is_none")]
        application: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// What the error was, in words, when `error` is a word of the
        /// program's (`boundary::LoadWord`).
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<&'a str>,
    }
}

fn log_engine_failure(serving: &Serving, error: LoadWord, detail: &str) {
    log::report(&EngineFailed {
        application: Some(&serving.application),
        error: Some(error.word().to_owned()),
        detail: Some(detail),
    });
}

log::record_type! {
    /// A line Application code printed: `request` and `user` only while the
    /// request is in flight (a line of the script's loading has neither).
    PrintedRecord<'a> = "printed", Info {
        request: Option<&'a str>,
        application: &'a str,
        user: Option<&'a str>,
        level: ConsoleLevel,
        /// At most `boundary::PRINTED_BYTES`, cut in the engine process.
        message: &'a str,
        /// `true` when `message` was cut; there only then.
        #[serde(skip_serializing_if = "Cut::is_whole", serialize_with = "Cut::write_true")]
        truncated: Cut,
    }
}

log::record_type! {
    /// An error the Application's code did not catch.
    UncaughtRecord<'a> = "uncaught", Error {
        /// None for a load with no request ("A Version is made only of a
        /// bundle that loads").
        request: Option<&'a str>,
        application: &'a str,
        user: &'a str,
        /// At most `boundary::UNCAUGHT_BYTES`, cut in the engine process.
        error: &'a str,
        /// `true` when `error` was cut; there only then.
        #[serde(skip_serializing_if = "Cut::is_whole", serialize_with = "Cut::write_true")]
        truncated: Cut,
    }
}

/// A request as Ingress hands it to the runner: its head as the protocol
/// carries it, and its body still on the program's side. Not the protocol's
/// `RequestHead` itself, whose other members (the request's id, its
/// Version, its User, its limits) are the runner's to fill in.
pub struct Incoming {
    pub method: RequestMethod,
    /// The address the code sees (`http://<application>.<domain>/<path>`).
    pub url: String,
    /// One header a name, repeated ones joined.
    pub headers: Vec<HeaderText>,
    pub body: IncomingBody,
}

/// The body of a request Ingress hands the runner.
pub enum IncomingBody {
    /// None (or `content-length: 0`).
    None,
    /// Read from the client as it is asked for, in pieces; Ingress says its
    /// end, and a channel that closes with no word is a body that failed.
    Stream(mpsc::Receiver<boundary::BodyMessage>),
}

/// The request as Ingress handed it, without its body.
struct SplitRequest {
    job: Option<Box<boundary::JobEvent>>,
    method: RequestMethod,
    url: String,
    headers: Vec<HeaderText>,
}

/// The request's head and its body as the boundary carries them; none when
/// the body's stream cannot be made.
fn split_request(
    invocation: Invocation<'_>,
    flight: &InFlight,
    streams: &Arc<BodyStreams>,
) -> Option<(SplitRequest, BoundaryBody)> {
    use crate::jobs::Origin;

    let request = match (invocation, &flight.origin) {
        (Invocation::Job { domain }, Origin::Job(event)) => {
            // Retain the existing engine protocol. Only the event selects
            // the Job handler. These fields have no routing authority.
            let host = format!("{}.{}", flight.application, domain);
            let url = Address {
                scheme: Scheme::Http,
                host: Host::Name(&host),
                port: None,
                path: "/",
            }
            .text();
            return Some((
                SplitRequest {
                    job: Some(Box::new(event.wire())),
                    method: RequestMethod::Post,
                    url,
                    headers: vec![HeaderText {
                        name: hyper::header::HOST.as_str().to_owned(),
                        value: host,
                    }],
                },
                BoundaryBody::None,
            ));
        }
        (Invocation::Http { request, asked }, Origin::Local | Origin::Foreground(_)) => {
            streams.watch_asked(asked);
            request
        }
        (Invocation::Http { .. }, Origin::Job(_))
        | (Invocation::Job { .. }, Origin::Local | Origin::Foreground(_)) => return None,
    };
    let Incoming {
        method,
        url,
        headers,
        body,
    } = request;
    let body = match body {
        IncomingBody::None => BoundaryBody::None,
        IncomingBody::Stream(chunks) => {
            BoundaryBody::ProgramStream(streams.pump_request_body(chunks)?)
        }
    };
    Some((
        SplitRequest {
            job: None,
            method,
            url,
            headers,
        },
        body,
    ))
}

/// A line the code printed, as its engine process sent it: cut there at
/// `boundary::PRINTED_BYTES`, and whether it was.
struct Line {
    level: ConsoleLevel,
    message: String,
    cut: Cut,
}

fn record_printed(in_flight: &InFlight, line: Line, phase: PrintPhase) {
    let Line {
        level,
        message,
        cut,
    } = line;
    let in_request = matches!(phase, PrintPhase::Request);
    log::report(&PrintedRecord {
        request: in_request.then_some(&*in_flight.request),
        application: &in_flight.application,
        user: in_request.then_some(in_flight.user.id.as_str()),
        level,
        message: &message,
        truncated: cut,
    });
    match phase {
        PrintPhase::Request => in_flight.collected.printed(level, message, Phase::Handling),
        PrintPhase::Loading => in_flight.collected.printed(level, message, Phase::Loading),
        PrintPhase::Ended => {}
    }
}

fn record_uncaught(in_flight: &InFlight, reason: &str, cut: Cut) {
    if matches!(in_flight.origin, crate::jobs::Origin::Job(_)) {
        // An unhandled rejection can embed the private event.
        return;
    }
    log::report(&UncaughtRecord {
        request: Some(&in_flight.request),
        application: &in_flight.application,
        user: in_flight.user.id.as_str(),
        error: reason,
        truncated: cut,
    });
    in_flight.collected.uncaught(reason, cut);
}

/// Ends the request's resources: its transactions, its bodies and the
/// signal every operation it left under way is given up by (also what the
/// races below the seam end a request with, `race_tests`).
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
                    let length = if let Some(Held { task, length }) =
                        in_flight.bodies.take_for_sending(stream)
                    {
                        held.push(task);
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
        EngineEnd::Limit(limit) => Concluded {
            outcome: ended_at(in_flight, limit),
            response_stream: None,
        },
        // Every request under way in an engine process that ended for its
        // memory is ended at `memory`.
        EngineEnd::ProcessEnded(ProcessEnd::Memory) => Concluded {
            outcome: ended_at(in_flight, EndLimit::Memory),
            response_stream: None,
        },
        // A load's end never answers a request.
        EngineEnd::Failed | EngineEnd::Loaded(_) | EngineEnd::ProcessEnded(ProcessEnd::Fault) => {
            Concluded {
                outcome: Outcome::Failed,
                response_stream: None,
            }
        }
        EngineEnd::Stopped { given } => Concluded {
            outcome: Outcome::Stopped { given },
            response_stream: None,
        },
    }
}

/// A request ended at `limit`: the request's own record in its Logs entry,
/// and the outcome Ingress answers with `x-vm-limit`.
fn ended_at(in_flight: &InFlight, limit: EndLimit) -> Outcome {
    in_flight.collected.limit(limit.into(), None);
    Outcome::Limit(limit)
}
