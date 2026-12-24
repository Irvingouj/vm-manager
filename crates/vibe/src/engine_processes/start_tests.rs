//! A start that fails is said (CONTRACT.md, "Each Application's code runs in a
//! process of its own: The engine process", the bullet "A start that fails is
//! said", and "An Application that falls again and again"; ADR 0024, "What the
//! program trusts" and "How it is built": tests below the black-box seam).
//!
//! No test from outside can make the program's own executable fail to start,
//! so these are unit tests of `ProcessEngine` against one seam: the
//! [`Spawner`] the implementer writes in `engine_processes/spawn.rs`, given a
//! stand-in here that counts its calls and answers as each test scripts.
//!
//! What this file needs that is not in this file (the implementer provides it,
//! and these tests do not compile until then, which is their red):
//!
//! - `crate::engine_processes::spawn` with the signatures of the brief, and
//!   `ProcessEngine::with_spawner(Arc<dyn Spawner>, &PoolLimits)`;
//! - `#[cfg(test)] pub(crate) fn crate::log::capture() -> Capture` in
//!   `log.rs`: sets the program's own layer (`Records`, which only `log.rs`
//!   can build) as the subscriber of the calling thread until the `Capture`
//!   is dropped, writing the lines into a list, and
//!   `Capture::records(&self) -> Vec<T>` reads each line written since as
//!   the test's own type of a record ([`Logged`]). The existing `captured` of `log.rs`'s own tests does the
//!   same for one closure; an async test needs it as a guard;
//! - the `test-util` feature of `tokio` in the `vibe` crate's
//!   `[dev-dependencies]`, for `start_paused`.
//!
//! Every test runs on the current-thread runtime `#[tokio::test]` makes, so
//! each task of the engine runs on the test's thread, where the capture is.
//! Time is paused: it moves only when every task is waiting on a timer, so a
//! wait of 5 seconds takes no real time and is measured exactly.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use parking_lot::Mutex;
use std::time::Duration;

use bytes::Bytes;
use hyper::{Request, StatusCode};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, DuplexStream, duplex};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};

use crate::wait::{self, Probe};

// The stand-in engine process speaks the protocol with `vibe_protocol`'s
// public items alone; what is under test is the program's side.
use vibe_protocol::application_name::ApplicationName;
use vibe_protocol::boundary::{
    BindingCall, BodyReceiver, CallBody, Code, Engine, EngineAnswer, EngineAnswerBody, EngineEnd,
    EngineEventReceiver, EngineLimits, EngineMessage, EngineRequest, LoadError, PoolLimits,
    Program, ProgramFuture, RequestBody, RequestHead, SubmitError, SubmitFailure, VersionCode,
    VersionKey,
};
use vibe_protocol::open::Open;
use vibe_protocol::wire::{
    self, Control, Frame, FrameReader, MAX_CONTROL_BYTES, MAX_FRAME_BYTES, Message, Opened,
    PROTOCOL_VERSION, Part, Reply, Route,
};

use super::ProcessEngine;
use super::spawn::{Child, Exit, SpawnError, Spawned, Spawner};

const APPLICATION: &str = "shop";

/// The operating system's id of the first process the stand-in "starts"; the
/// next gets the next number.
const FIRST_PROCESS: u32 = 40_001;

// ---- The stand-in for "start a process" ----------------------------------

/// What one call of `spawn` does.
enum Plan {
    /// `spawn` answers this error.
    Fail(SpawnError),
    /// A process that never says a word: nobody reads or writes the test's
    /// ends of the channels, and it ends only when the test lets it.
    Silent,
    /// A process that stays alive and says nothing, but one of whose channels
    /// is closed from the start: the test's end of it is dropped, so the
    /// program's end reads end-of-file (operations) or cannot be written
    /// (requests) at once. It ends only when the test lets it, or when
    /// `end()` is called on a stand-in that dies on it.
    ClosedChannel(Closed),
    /// A process whose `ended()` resolves with `exit` once `after` has
    /// passed since it was first asked, having written `said` to its
    /// standard error before, and no word on the channels.
    EndsAfter {
        after: Duration,
        exit: Exit,
        said: Vec<u8>,
    },
    /// A process that speaks as an engine process does ([`Script`]): the
    /// HTTP/2 opening, the first word, and answers to what the program asks
    /// of it, as the script says.
    Speaks(Arc<Script>),
}

/// Which channel of a [`Plan::ClosedChannel`] is closed.
#[derive(Clone, Copy)]
enum Closed {
    Requests,
    Operations,
    /// Both channels are opened as an engine process would (HTTP/2: client
    /// on operations, server on requests), then operations is closed before
    /// the first word; the requests connection stays alive and accepts
    /// nothing.
    OperationsAfterOpening,
}

/// What the stand-in's child knows, shared with the test.
struct ChildState {
    /// How many times `end()` was called.
    ends: AtomicUsize,
    /// `Some` when the process has ended, and how.
    exit: watch::Sender<Option<Exit>>,
    /// An end that comes by itself: after this long, with this.
    scripted: Option<(Duration, Exit)>,
    /// Whether `end()` makes the process end (`SIGKILL`), as a real child
    /// does. False: a process that ends only when the test says.
    dies_on_end: bool,
}

impl ChildState {
    /// The process has ended like this.
    fn finish(&self, exit: Exit) {
        self.exit.send_replace(Some(exit));
    }

    fn end_calls(&self) -> usize {
        self.ends.load(Ordering::SeqCst)
    }
}

struct StandChild {
    state: Arc<ChildState>,
}

impl Child for StandChild {
    fn end(&mut self) {
        self.state.ends.fetch_add(1, Ordering::SeqCst);
        if self.state.dies_on_end {
            self.state.finish(Exit::Signal(9));
        }
    }

    fn ended(&mut self) -> Pin<Box<dyn Future<Output = Exit> + Send + '_>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            if let Some((after, exit)) = state.scripted {
                sleep(after).await;
                state.finish(exit);
            }
            let mut seen = state.exit.subscribe();
            let ended = seen.wait_for(|exit| exit.is_some()).await.map(|r| *r);
            ended.ok().flatten().unwrap_or(Exit::Code(0))
        })
    }
}

/// The `Spawner` of the tests: counts its calls, answers from its plans (the
/// first plan to the first call, and so on; `Other` when there are none
/// left), and keeps the test's ends of every channel it made open and unread.
struct Stand {
    plans: Mutex<VecDeque<Plan>>,
    calls: Mutex<Vec<String>>,
    children: Mutex<Vec<Arc<ChildState>>>,
    held: Mutex<Vec<DuplexStream>>,
    /// The tasks of the stand-in's processes: they end with it.
    tasks: Mutex<JoinSet<()>>,
    dies_on_end: bool,
    next_process: AtomicU32,
}

impl Stand {
    fn new(plans: Vec<Plan>, dies_on_end: bool) -> Arc<Self> {
        Arc::new(Self {
            plans: Mutex::new(plans.into()),
            calls: Mutex::new(Vec::new()),
            children: Mutex::new(Vec::new()),
            held: Mutex::new(Vec::new()),
            tasks: Mutex::new(JoinSet::new()),
            dies_on_end,
            next_process: AtomicU32::new(FIRST_PROCESS),
        })
    }

    /// The Applications `spawn` was called for, in order.
    fn calls(&self) -> Vec<String> {
        self.calls.lock().clone()
    }

    /// The child of the `n`th process made (from 0).
    fn child(&self, n: usize) -> Arc<ChildState> {
        let children = self.children.lock();
        Arc::clone(children.get(n).unwrap_or_else(|| {
            panic!(
                "the stand-in made {} processes, not {}",
                children.len(),
                n + 1
            )
        }))
    }
}

impl Spawner for Stand {
    fn spawn(&self, application: &ApplicationName) -> Result<Spawned, SpawnError> {
        self.calls.lock().push(application.as_str().to_owned());
        let plan = self
            .plans
            .lock()
            .pop_front()
            .unwrap_or(Plan::Fail(SpawnError::Other));
        let closed = match &plan {
            Plan::ClosedChannel(which) => Some(*which),
            _ => None,
        };
        let script = match &plan {
            Plan::Speaks(script) => Some(Arc::clone(script)),
            _ => None,
        };
        let (scripted, said) = match plan {
            Plan::Fail(error) => return Err(error),
            Plan::Silent | Plan::ClosedChannel(_) | Plan::Speaks(_) => (None, Vec::new()),
            Plan::EndsAfter { after, exit, said } => (Some((after, exit)), said),
        };
        let process = self.next_process.fetch_add(1, Ordering::SeqCst);
        // The program's ends go to the engine; the test's ends are kept here,
        // never read and never written, so that the channels stay open.
        let (requests, held_requests) = duplex(64 * 1024);
        let (operations, held_operations) = duplex(64 * 1024);
        let (said_read, held_said) = duplex(64 * 1024);
        // A closed channel: the test's end is dropped, not held.
        let (closed_requests, closed_operations) = match closed {
            Some(Closed::Requests) => (true, false),
            Some(Closed::Operations) => (false, true),
            Some(Closed::OperationsAfterOpening) | None => (false, false),
        };
        let mut held = vec![held_said];
        let state = Arc::new(ChildState {
            ends: AtomicUsize::new(0),
            exit: watch::channel(None).0,
            scripted,
            dies_on_end: self.dies_on_end,
        });
        if let Some(script) = script {
            // The test's ends are the speaking process's own; they close
            // when the process ends, as a real process's do.
            self.tasks.lock().spawn(speak(
                script,
                held_operations,
                held_requests,
                Arc::clone(&state),
            ));
        } else if matches!(closed, Some(Closed::OperationsAfterOpening)) {
            let mut tasks = self.tasks.lock();
            open_then_close_operations(&mut tasks, held_operations);
            keep_requests_open(&mut tasks, held_requests);
        } else {
            if !closed_requests {
                held.push(held_requests);
            }
            if !closed_operations {
                held.push(held_operations);
            }
        }
        self.held.lock().extend(held);
        self.children.lock().push(Arc::clone(&state));
        Ok(Spawned {
            process,
            requests: Box::new(requests),
            operations: Box::new(operations),
            // What was written before the end, then nothing more.
            said: Box::new(std::io::Cursor::new(said).chain(said_read)),
            child: Box::new(StandChild { state }),
        })
    }
}

/// The engine process's side of operations: the HTTP/2 opening is
/// exchanged, then the client and its connection are dropped, so the
/// program's end sees the connection close without a word having been sent.
fn open_then_close_operations(tasks: &mut JoinSet<()>, io: DuplexStream) {
    tasks.spawn(async move {
        let Ok((send, mut connection)) = h2::client::handshake(io).await else {
            return;
        };
        // Drive the connection for a moment so the opening is exchanged.
        timeout(Duration::from_millis(50), &mut connection)
            .await
            .ok();
        drop(send);
        drop(connection);
    });
}

/// The engine process's side of requests: an HTTP/2 server that is kept
/// alive and driven, and accepts nothing.
fn keep_requests_open(tasks: &mut JoinSet<()>, io: DuplexStream) {
    tasks.spawn(async move {
        let Ok(mut connection) = h2::server::handshake(io).await else {
            return;
        };
        while connection.accept().await.is_some() {}
    });
}

// ---- The stand-in that speaks -----------------------------------------------
//
// An engine process as far as the program can tell, built from `wire`'s own
// types and functions so that the test and the program cannot disagree about
// the bytes. It is not a hostile peer: it answers slowly, refuses, or ends,
// as our own engine process may, and nothing else.

/// What a speaking process does with a `/run`.
enum RunPlan {
    /// `409`: the Version is not loaded.
    NotLoaded,
    /// `200` and a stream of events that stays open; `Given` is the first
    /// event and the rest is what the test sends with [`Script::say`].
    Open,
    /// The question is read and nothing is answered for this long; then as
    /// [`RunPlan::Open`].
    Slow(Duration),
    /// The question is read, the process ends like this, and nothing is
    /// answered.
    EndsProcess(Exit),
}

/// What a speaking process does with a `/version`.
enum VersionPlan {
    /// `200` with the acknowledgement.
    Acknowledge,
    /// Only this status.
    Status(StatusCode),
}

/// When, relative to the first word's answer, a speaking process ends (for
/// [`Script::exit_with_hello`]).
#[derive(Clone, Copy)]
enum Moment {
    /// The question has been sent and its answer is not yet read.
    BeforeTheAnswer,
    /// The answer has been read.
    AfterTheAnswer,
}

/// What a speaking process does, in order: the first `/run` gets the first
/// [`RunPlan`], and so on (`NotLoaded` and `Acknowledge` when none are left).
struct Script {
    runs: Mutex<VecDeque<RunPlan>>,
    versions: Mutex<VecDeque<VersionPlan>>,
    /// Ends the process like this, at this moment, around the first word.
    exit_with_hello: Option<(Exit, Moment)>,
    /// What was asked of the process, in order: `/run r1`, `/version`, ...
    seen: Mutex<Vec<String>>,
    /// The events streams that are open, by request.
    open: Mutex<HashMap<String, mpsc::Sender<EngineMessage>>>,
}

impl Script {
    fn new(runs: Vec<RunPlan>, versions: Vec<VersionPlan>) -> Self {
        Self {
            runs: Mutex::new(runs.into()),
            versions: Mutex::new(versions.into()),
            exit_with_hello: None,
            seen: Mutex::new(Vec::new()),
            open: Mutex::new(HashMap::new()),
        }
    }

    fn exiting_with_hello(mut self, exit: Exit, moment: Moment) -> Self {
        self.exit_with_hello = Some((exit, moment));
        self
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().clone()
    }

    fn note(&self, what: String) {
        self.seen.lock().push(what);
    }

    /// Waits (the clock is the test's) until the events stream of `request`
    /// is open.
    async fn opened(&self, request: &str) {
        // The stand-in's own table, looked at every 10 ms for 2 seconds.
        let opened = wait::until(
            Instant::now() + Duration::from_secs(2),
            Duration::from_millis(10),
            async || {
                if self.open.lock().contains_key(request) {
                    Probe::Done(())
                } else {
                    Probe::Again
                }
            },
        )
        .await;
        if opened.is_none() {
            panic!("expected the events stream of {request:?} to be opened by the program's `run`");
        }
    }

    /// Sends `message` on the open events stream of `request`.
    async fn say(&self, request: &str, message: EngineMessage) {
        let sender = self
            .open
            .lock()
            .get(request)
            .cloned()
            .unwrap_or_else(|| panic!("no open events stream for {request:?}"));
        sender
            .send(message)
            .await
            .expect("the events stream's task is still there");
    }
}

/// The end of a request that was answered `200` with a body.
fn answered() -> EngineMessage {
    EngineMessage::Ended(EngineEnd::Answered(EngineAnswer {
        status: 200,
        headers: Vec::new(),
        body: EngineAnswerBody::Whole(Bytes::from_static(b"ok")),
    }))
}

/// The speaking process, until it ends: then its ends of the channels close.
async fn speak(
    script: Arc<Script>,
    operations: DuplexStream,
    requests: DuplexStream,
    state: Arc<ChildState>,
) {
    let mut exited = state.exit.subscribe();
    tokio::select! {
        () = async { exited.wait_for(|exit| exit.is_some()).await.ok(); } => {}
        () = speak_on(&script, operations, requests, &state) => {}
    }
}

async fn speak_on(
    script: &Arc<Script>,
    operations: DuplexStream,
    requests: DuplexStream,
    state: &Arc<ChildState>,
) {
    let on_operations = async {
        let Ok((mut sender, mut connection)) = wire::client_builder()
            .handshake::<_, Bytes>(operations)
            .await
        else {
            return;
        };
        let hello = async {
            let deadline = Instant::now() + Duration::from_secs(5);
            let question = Message::control(Control::Hello {
                version: PROTOCOL_VERSION,
            });
            match script.exit_with_hello {
                Some((exit, Moment::BeforeTheAnswer)) => {
                    let Ok(Opened { mut sink, .. }) =
                        wire::open(&mut sender, Route::Hello, deadline).await
                    else {
                        return;
                    };
                    drop(sink.put(&question, Part::Last, deadline).await);
                    state.finish(exit);
                    std::future::pending::<()>().await;
                }
                Some((exit, Moment::AfterTheAnswer)) => {
                    drop(
                        wire::ask_one(
                            &mut sender,
                            Route::Hello,
                            question,
                            MAX_CONTROL_BYTES,
                            deadline,
                        )
                        .await,
                    );
                    state.finish(exit);
                    std::future::pending::<()>().await;
                }
                None => {
                    drop(
                        wire::ask_one(
                            &mut sender,
                            Route::Hello,
                            question,
                            MAX_CONTROL_BYTES,
                            deadline,
                        )
                        .await,
                    );
                }
            }
        };
        // The connection is driven while the first word is said, and after.
        tokio::select! {
            result = &mut connection => drop(result),
            () = hello => {
                drop((&mut connection).await);
            }
        }
    };
    let on_requests = async {
        let Ok(mut connection) = wire::requests_server_builder()
            .handshake::<_, Bytes>(requests)
            .await
        else {
            return;
        };
        let mut handlers = JoinSet::new();
        while let Some(Ok((request, respond))) = connection.accept().await {
            handlers.spawn(answer_one(
                Arc::clone(script),
                Arc::clone(state),
                request,
                respond,
            ));
        }
    };
    tokio::join!(on_operations, on_requests);
}

/// One exchange on the requests channel, answered as the script says.
async fn answer_one(
    script: Arc<Script>,
    state: Arc<ChildState>,
    request: Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<Bytes>,
) {
    let route = Route::of(request.uri().path());
    let mut stream = request.into_body();
    let deadline = Instant::now() + Duration::from_secs(60);
    let Ok(question) = FrameReader::new(MAX_FRAME_BYTES).only(&mut stream).await else {
        drop(wire::send_status(&mut respond, StatusCode::BAD_REQUEST));
        return;
    };
    match (route, question.frame) {
        (Some(Route::Version), _) => {
            script.note(Route::Version.word().to_owned());
            let plan = script
                .versions
                .lock()
                .pop_front()
                .unwrap_or(VersionPlan::Acknowledge);
            match plan {
                VersionPlan::Acknowledge => {
                    drop(
                        wire::respond(&mut respond, Message::reply(Reply::Acknowledged), deadline)
                            .await,
                    );
                }
                VersionPlan::Status(status) => drop(wire::send_status(&mut respond, status)),
            }
        }
        (Some(Route::Run), Frame::Control(Control::Run(run))) => {
            let id = run.head.request;
            script.note(format!("/run {id}"));
            let plan = script.runs.lock().pop_front().unwrap_or(RunPlan::NotLoaded);
            match plan {
                RunPlan::NotLoaded => drop(wire::send_status(&mut respond, StatusCode::CONFLICT)),
                RunPlan::Open => events_of(&script, id, respond, deadline).await,
                RunPlan::Slow(wait) => {
                    sleep(wait).await;
                    events_of(&script, id, respond, deadline).await;
                }
                RunPlan::EndsProcess(exit) => {
                    state.finish(exit);
                    std::future::pending::<()>().await;
                }
            }
        }
        (other, _) => {
            script.note(other.map_or("", Route::word).to_owned());
            drop(wire::respond(&mut respond, Message::reply(Reply::Acknowledged), deadline).await);
        }
    }
}

/// A request's events stream: `Given`, then what the test says, until the
/// request's end.
async fn events_of(
    script: &Arc<Script>,
    id: String,
    mut respond: h2::server::SendResponse<Bytes>,
    deadline: Instant,
) {
    let Ok(mut sink) = wire::begin(&mut respond) else {
        return;
    };
    let (sender, mut said) = mpsc::channel(16);
    script.open.lock().insert(id, sender);
    if wire::put_event(&mut sink, EngineMessage::Given, Part::More, deadline)
        .await
        .is_err()
    {
        return;
    }
    while let Some(message) = said.recv().await {
        let last = matches!(message, EngineMessage::Ended(_));
        let part = if last { Part::Last } else { Part::More };
        if wire::put_event(&mut sink, message, part, deadline)
            .await
            .is_err()
            || last
        {
            return;
        }
    }
}

// ---- The rest of what a request needs ------------------------------------

/// The program's side of a request, which these tests never reach: no code
/// runs, so nothing asks it anything.
struct Quiet;

impl Program for Quiet {
    fn invoke<'a>(&'a self, _call: BindingCall, _bodies: Vec<CallBody>) -> ProgramFuture<'a, Open> {
        Box::pin(async { Open::default() })
    }

    fn take_body(&self, _stream: u64, _remaining: Duration) -> ProgramFuture<'_, BodyReceiver> {
        Box::pin(async {
            let (_sender, receiver) = mpsc::channel(1);
            receiver
        })
    }

    fn cancel_body(&self, _stream: u64) {}

    fn end_puts(&self) -> ProgramFuture<'_, ()> {
        Box::pin(async {})
    }
}

fn limits() -> PoolLimits {
    PoolLimits {
        threads: NonZeroUsize::new(2).expect("two is not zero"),
        requests_per_thread: 32,
        queue_per_thread: 32,
    }
}

fn engine_with(stand: &Arc<Stand>) -> ProcessEngine {
    let stand: Arc<Stand> = Arc::clone(stand);
    let spawner: Arc<dyn Spawner> = stand;
    ProcessEngine::with_spawner(spawner, &limits())
}

fn request(id: &str) -> EngineRequest {
    EngineRequest {
        head: RequestHead {
            request: id.to_owned(),
            job: None,
            version: VersionKey {
                application: vibe_protocol::boundary::EngineApplication {
                    name: ApplicationName::from(APPLICATION),
                    id: None,
                },
                version: Code::Version(1),
            },
            user_id: vibe_protocol::user::UserId::from("alice"),
            groups: Vec::new(),
            method: crate::boundary::RequestMethod::Get,
            url: "/".to_owned(),
            headers: Vec::new(),
            has_body: false,
            content_length: None,
            limits: EngineLimits {
                deadline: Duration::from_secs(30),
                cpu: Duration::from_secs(2),
                memory_mib: 64,
                max_body_bytes: 64 * 1024 * 1024,
                operations: 10_000,
            },
        },
        body: RequestBody::None,
    }
}

/// `run` of the engine for request `id`.
fn submit<'a>(
    engine: &'a ProcessEngine,
    id: &str,
) -> vibe_protocol::boundary::EngineFuture<'a, Result<EngineEventReceiver, SubmitFailure>> {
    engine.run(request(id), Arc::new(Quiet))
}

/// The refusal in an answer; fails the test when the request was accepted.
fn refusal(answer: Result<EngineEventReceiver, SubmitFailure>) -> SubmitFailure {
    match answer {
        Ok(_) => panic!("expected the request to be refused, it was accepted"),
        Err(failure) => failure,
    }
}

/// The seconds in a `RetryAfter` refusal, which must be at least 1.
fn retry_after(failure: &SubmitFailure) -> u64 {
    match failure.reason {
        SubmitError::RetryAfter(seconds) => {
            assert!(
                seconds >= 1,
                "expected `retry-after` of at least 1 second, got {seconds}"
            );
            seconds
        }
        other => panic!("expected `RetryAfter`, got {other:?}"),
    }
}

/// A record of the program's log, as these tests read it: the members of the
/// four engine-process events they look at, each absent (or null) as `None`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Logged {
    event: String,
    application: Option<String>,
    process: Option<u64>,
    error: Option<String>,
    detail: Option<Open>,
    reason: Option<String>,
    requests: Option<u64>,
    code: Option<i64>,
    signal: Option<u64>,
    said: Option<String>,
}

impl Logged {
    fn is(&self, event: &str, process: u32) -> bool {
        self.event == event && self.process == Some(u64::from(process))
    }
}

/// The records written since `capture` began.
fn records_of(capture: &crate::log::Capture) -> Vec<Logged> {
    capture.records()
}

/// The records of the program's log of this event, in order.
fn of(records: &[Logged], event: &str) -> Vec<Logged> {
    records
        .iter()
        .filter(|r| r.event == event)
        .cloned()
        .collect()
}

/// An `engine-fault` record, and whether it stands before the
/// `application-process-ended` record of the same process.
#[derive(Debug)]
struct Fault {
    record: Logged,
    before_end: bool,
}

/// The `engine-fault` records of the program's log, with whether each stands
/// before the `application-process-ended` record of the same process.
fn faults(records: &[Logged], process: u32) -> Vec<Fault> {
    let ended_at = records
        .iter()
        .position(|r| r.is("application-process-ended", process));
    records
        .iter()
        .enumerate()
        .filter(|(_, r)| r.is("engine-fault", process))
        .map(|(i, r)| Fault {
            record: r.clone(),
            before_end: ended_at.is_some_and(|e| i < e),
        })
        .collect()
}

/// Exactly one `engine-fault` for the process, before its end, with `error`
/// one of `errors` and a `detail` that is a string.
fn assert_one_fault(records: &[Logged], process: u32, errors: &[&str]) {
    let found = faults(records, process);
    assert_eq!(
        found.len(),
        1,
        "expected one `engine-fault` for the process, got {found:?} in {records:?}"
    );
    let Fault {
        record: fault,
        before_end,
    } = &found[0];
    assert!(
        errors.iter().any(|e| fault.error.as_deref() == Some(*e)),
        "expected `error` to be one of {errors:?} in {fault:?}"
    );
    assert_eq!(fault.application.as_deref(), Some(APPLICATION));
    assert!(
        fault
            .detail
            .as_ref()
            .is_some_and(|detail| detail.to::<String>().is_ok()),
        "expected `detail` to be a string in {fault:?}"
    );
    assert!(
        before_end,
        "expected the `engine-fault` to stand before the `application-process-ended` in {records:?}"
    );
}

/// Lets the engine's tasks run, with the clock waiting 100 ms.
async fn settle() {
    sleep(Duration::from_millis(100)).await;
}

// ---- B1 -------------------------------------------------------------------

/// A `spawn` that fails with `error` is said with `word`, and the request is
/// refused with a wait and handed back as it was given.
async fn a_failed_spawn_is_said(error: SpawnError, word: &str) {
    let capture = crate::log::capture();
    let stand = Stand::new(vec![Plan::Fail(error)], true);
    let engine = engine_with(&stand);
    let sent = request("r1");
    let began = Instant::now();

    let failure = refusal(submit(&engine, "r1").await);

    assert!(
        (..Duration::from_secs(1)).contains(&began.elapsed()),
        "expected a start that fails to be answered at once, it took {:?}",
        began.elapsed()
    );
    retry_after(&failure);
    assert_eq!(
        Open::from_typed(&failure.request).expect("a request is JSON"),
        Open::from_typed(&sent).expect("a request is JSON"),
        "expected the request given back intact"
    );
    assert_eq!(stand.calls(), [APPLICATION]);
    settle().await;
    let records = records_of(&capture);
    let not_started = of(&records, "application-process-not-started");
    assert_eq!(
        not_started.len(),
        1,
        "expected one `application-process-not-started`, got {records:?}"
    );
    assert_eq!(not_started[0].application.as_deref(), Some(APPLICATION));
    assert_eq!(not_started[0].error.as_deref(), Some(word));
    assert!(
        of(&records, "application-process-started").is_empty(),
        "expected no `application-process-started`, got {records:?}"
    );
    // Passes now; pins the promise: a failed spawn has no `engine-fault`.
    assert!(
        of(&records, "engine-fault").is_empty(),
        "expected no `engine-fault` for a start that failed, got {records:?}"
    );
}

/// Red now: `engine_processes::spawn`, `ProcessEngine::with_spawner` and
/// `crate::log::capture` do not exist, so the file does not compile.
#[tokio::test(start_paused = true)]
async fn a_start_that_fails_because_the_executable_was_not_found_says_not_found() {
    a_failed_spawn_is_said(SpawnError::NotFound, "not-found").await;
}

/// Red now: as above.
#[tokio::test(start_paused = true)]
async fn a_start_that_fails_for_want_of_permission_says_permission() {
    a_failed_spawn_is_said(SpawnError::Permission, "permission").await;
}

/// Red now: as above.
#[tokio::test(start_paused = true)]
async fn a_start_that_fails_for_want_of_room_in_the_system_says_resources() {
    a_failed_spawn_is_said(SpawnError::Resources, "resources").await;
}

/// Red now: as above.
#[tokio::test(start_paused = true)]
async fn a_start_that_fails_for_another_reason_says_other() {
    a_failed_spawn_is_said(SpawnError::Other, "other").await;
}

/// Red now: as above. The word of each error is a method of the type (rule
/// 12), here asserted for all four at once.
#[test]
fn each_spawn_error_has_its_word() {
    assert_eq!(SpawnError::NotFound.word().word(), "not-found");
    assert_eq!(SpawnError::Permission.word().word(), "permission");
    assert_eq!(SpawnError::Resources.word().word(), "resources");
    assert_eq!(SpawnError::Other.word().word(), "other");
}

// ---- B2 -------------------------------------------------------------------

/// Red now: as above.
///
/// After a start that failed, a request at once and one 100 ms later are in
/// the wait: refused, and nothing is started (the spawner is called once).
/// After 300 ms (the wait is 250 ms) a request starts again.
#[tokio::test(start_paused = true)]
async fn a_request_in_the_wait_after_a_failed_start_starts_nothing_and_one_after_it_does() {
    let capture = crate::log::capture();
    let stand = Stand::new(
        vec![
            Plan::Fail(SpawnError::NotFound),
            Plan::Fail(SpawnError::NotFound),
        ],
        true,
    );
    let engine = engine_with(&stand);

    retry_after(&refusal(submit(&engine, "r1").await));
    assert_eq!(stand.calls().len(), 1);

    retry_after(&refusal(submit(&engine, "r2").await));
    assert_eq!(
        stand.calls().len(),
        1,
        "expected a request at once after a failed start to start nothing"
    );

    sleep(Duration::from_millis(100)).await;
    retry_after(&refusal(submit(&engine, "r3").await));
    assert_eq!(
        stand.calls().len(),
        1,
        "expected a request 100 ms after a failed start to start nothing"
    );

    sleep(Duration::from_millis(200)).await;
    retry_after(&refusal(submit(&engine, "r4").await));
    assert_eq!(
        stand.calls().len(),
        2,
        "expected a request 300 ms after a failed start (the wait is 250 ms) to start again"
    );

    settle().await;
    let records = records_of(&capture);
    assert_eq!(
        of(&records, "application-process-not-started").len(),
        2,
        "expected one `application-process-not-started` for each start that was tried, not for a request in the wait, got {records:?}"
    );
}

// ---- B3 -------------------------------------------------------------------

/// Red now: as above.
///
/// A process that says nothing: `run` is pending for 5 seconds and then
/// refused with a wait; the process is ended; its start and, once it has
/// ended (by `SIGKILL`), its end are in the log as a fault of no requests.
#[tokio::test(start_paused = true)]
async fn a_process_that_says_nothing_for_5_seconds_is_ended_and_the_request_refused() {
    let capture = crate::log::capture();
    let stand = Stand::new(vec![Plan::Silent], false);
    let engine = engine_with(&stand);
    let began = Instant::now();

    let mut pending = submit(&engine, "r1");
    assert!(
        timeout(Duration::from_millis(4_900), &mut pending)
            .await
            .is_err(),
        "expected `run` to be pending for the first 4.9 seconds of a start that says nothing"
    );
    let answer = timeout(Duration::from_millis(600), &mut pending)
        .await
        .expect("expected `run` to answer at 5 seconds of a start that says nothing");
    let at = began.elapsed();
    assert!(
        (Duration::from_millis(4_900)..=Duration::from_millis(5_500)).contains(&at),
        "expected the refusal at 5 seconds, it came at {at:?}"
    );
    retry_after(&refusal(answer));

    assert_eq!(stand.calls(), [APPLICATION]);
    let child = stand.child(0);
    assert!(
        child.end_calls() >= 1,
        "expected the process that said nothing to be ended"
    );

    let records = records_of(&capture);
    let started = of(&records, "application-process-started");
    assert_eq!(started.len(), 1, "expected one start in {records:?}");
    assert_eq!(started[0].application.as_deref(), Some(APPLICATION));
    assert_eq!(started[0].process, Some(u64::from(FIRST_PROCESS)));

    // The process is gone now, killed.
    child.finish(Exit::Signal(9));
    settle().await;
    let records = records_of(&capture);
    let ended = of(&records, "application-process-ended");
    assert_eq!(ended.len(), 1, "expected one end in {records:?}");
    let ended = &ended[0];
    assert_eq!(ended.application.as_deref(), Some(APPLICATION));
    assert_eq!(ended.process, Some(u64::from(FIRST_PROCESS)));
    assert_eq!(ended.reason.as_deref(), Some("fault"));
    assert_eq!(ended.requests, Some(0));
    assert_eq!(ended.signal, Some(9));
    assert!(ended.code.is_none(), "expected no `code` in {ended:?}");
    // Red now: the `engine-fault` record does not exist yet.
    assert_one_fault(&records, FIRST_PROCESS, &["silent"]);
}

// ---- B4 -------------------------------------------------------------------

/// Red now: as above.
///
/// A process that ends 100 ms after it started without a word: the request is
/// refused at about 100 ms and not at 5 seconds, and the end says the code,
/// and the last 4 KiB of what the process wrote to its standard error.
#[tokio::test(start_paused = true)]
async fn a_process_that_ends_before_its_first_word_is_a_fault_at_once_and_says_what_it_said() {
    let capture = crate::log::capture();
    // 1,024 words of six bytes: 6 KiB, each place told apart from the next.
    let wrote: Vec<u8> = (0..1_024)
        .flat_map(|n| format!("{n:05} ").into_bytes())
        .collect();
    assert_eq!(wrote.len(), 6 * 1024);
    let stand = Stand::new(
        vec![Plan::EndsAfter {
            after: Duration::from_millis(100),
            exit: Exit::Code(3),
            said: wrote.clone(),
        }],
        true,
    );
    let engine = engine_with(&stand);
    let began = Instant::now();

    let failure = refusal(submit(&engine, "r1").await);

    let at = began.elapsed();
    assert!(
        (Duration::from_millis(100)..Duration::from_secs(2)).contains(&at),
        "expected the refusal at about 100 ms (the process ended then), not at 5 seconds, it came at {at:?}"
    );
    retry_after(&failure);

    settle().await;
    let records = records_of(&capture);
    assert_eq!(
        of(&records, "application-process-started").len(),
        1,
        "expected the process to have been started, got {records:?}"
    );
    let ended = of(&records, "application-process-ended");
    assert_eq!(ended.len(), 1, "expected one end in {records:?}");
    let ended = &ended[0];
    assert_eq!(ended.application.as_deref(), Some(APPLICATION));
    assert_eq!(ended.reason.as_deref(), Some("fault"));
    assert_eq!(ended.requests, Some(0));
    assert_eq!(ended.code, Some(3));
    assert!(ended.signal.is_none(), "expected no `signal` in {ended:?}");
    // Passes now; pins the promise: a process that ended by itself has no
    // `engine-fault` record.
    assert!(
        faults(&records, FIRST_PROCESS).is_empty(),
        "expected no `engine-fault` for a process that ended by itself, got {records:?}"
    );
    let said = ended.said.as_deref().expect("`said` is text");
    let last = &wrote[wrote.len() - 4_096..];
    assert_eq!(
        said.as_bytes(),
        last,
        "expected `said` to hold the last 4,096 bytes of the 6,144 written"
    );
}

// ---- B5 -------------------------------------------------------------------

/// Red now: as above.
///
/// Three requests for one Application that arrive while its start is pending
/// wait for that one start: one call of the spawner, one start in the log,
/// and all three refused at 5 seconds.
#[tokio::test(start_paused = true)]
async fn requests_that_arrive_while_a_start_is_pending_wait_for_the_same_start() {
    let capture = crate::log::capture();
    let stand = Stand::new(vec![Plan::Silent, Plan::Silent, Plan::Silent], false);
    let engine = engine_with(&stand);
    let began = Instant::now();

    let timed = |id: &'static str| {
        let engine = &engine;
        async move {
            let answer = submit(engine, id).await;
            (answer, began.elapsed())
        }
    };
    let (first, second, third) = tokio::join!(timed("r1"), timed("r2"), timed("r3"));

    for (answer, at) in [first, second, third] {
        assert!(
            at >= Duration::from_millis(4_900) && at <= Duration::from_millis(5_500),
            "expected each of the three refused at 5 seconds, one came at {at:?}"
        );
        retry_after(&refusal(answer));
    }
    assert_eq!(
        stand.calls(),
        [APPLICATION],
        "expected the three requests to wait for one start, the spawner was called for {:?}",
        stand.calls()
    );
    let records = records_of(&capture);
    assert_eq!(
        of(&records, "application-process-started").len(),
        1,
        "expected one start for the three, got {records:?}"
    );
}

// ---- B6 -------------------------------------------------------------------

/// Red now: as above.
///
/// `stop` while a start is pending ends the process that is being started,
/// answers within its limit, and the request waiting for it is answered with
/// an error. The contract says nothing of which (`SubmitError::Busy` or
/// `Stopped`); either is accepted, `RetryAfter` is not (the program is
/// stopping, a wait is no use). After the stop nothing is started.
#[tokio::test(start_paused = true)]
async fn stop_while_a_start_is_pending_ends_it_answers_the_request_and_starts_nothing_more() {
    let _capture = crate::log::capture();
    let stand = Stand::new(vec![Plan::Silent, Plan::Silent], true);
    let engine = engine_with(&stand);
    let limit = Duration::from_secs(2);

    let (answer, stopped) = tokio::join!(submit(&engine, "r1"), async {
        sleep(Duration::from_secs(1)).await;
        let began = Instant::now();
        let stopped = engine.stop(limit).await;
        (stopped, began.elapsed())
    });

    let (_, took) = stopped;
    assert!(
        took <= limit + Duration::from_millis(500),
        "expected `stop` to return within its limit of {limit:?}, it took {took:?}"
    );
    assert!(
        stand.child(0).end_calls() >= 1,
        "expected the process being started to be ended by `stop`"
    );
    let failure = refusal(answer);
    assert!(
        matches!(failure.reason, SubmitError::Busy | SubmitError::Stopped),
        "expected the request waiting for the start to be answered `Busy` or `Stopped`, got {:?}",
        failure.reason
    );

    let after = submit(&engine, "r2").await;
    assert!(
        after.is_err(),
        "expected a request made after `stop` to be refused"
    );
    assert_eq!(
        stand.calls().len(),
        1,
        "expected a request made after `stop` to start nothing, the spawner was called for {:?}",
        stand.calls()
    );
}

// ---- B7 -------------------------------------------------------------------

/// Red now: as above.
///
/// Two early failed starts in a row double the wait. The first start fails at
/// 0 and the wait is 250 ms: a request at 300 ms starts again, and fails. The
/// wait is now 500 ms, until 800 ms: a request at 600 ms (300 ms after the
/// second) is refused and starts nothing, and one at 850 ms (550 ms after
/// it) starts again.
#[tokio::test(start_paused = true)]
async fn two_early_failed_starts_in_a_row_double_the_wait() {
    let _capture = crate::log::capture();
    let stand = Stand::new(
        vec![
            Plan::Fail(SpawnError::Other),
            Plan::Fail(SpawnError::Other),
            Plan::Fail(SpawnError::Other),
        ],
        true,
    );
    let engine = engine_with(&stand);

    retry_after(&refusal(submit(&engine, "r1").await));
    assert_eq!(stand.calls().len(), 1);

    sleep(Duration::from_millis(300)).await;
    retry_after(&refusal(submit(&engine, "r2").await));
    assert_eq!(
        stand.calls().len(),
        2,
        "expected the first wait to be 250 ms: a request at 300 ms starts again"
    );

    sleep(Duration::from_millis(300)).await;
    retry_after(&refusal(submit(&engine, "r3").await));
    assert_eq!(
        stand.calls().len(),
        2,
        "expected the second wait to be 500 ms: a request 300 ms after the second failure starts nothing"
    );

    sleep(Duration::from_millis(250)).await;
    retry_after(&refusal(submit(&engine, "r4").await));
    assert_eq!(
        stand.calls().len(),
        3,
        "expected a request 550 ms after the second failure to start again"
    );
}

// ---- B8, B9 ---------------------------------------------------------------

/// A process that is alive but one of whose channels is closed before its
/// first word is a failed start (CONTRACT.md, "A start that fails is said"):
/// the program may notice the close at once or at the 5-second first-word
/// wait, and either way the request is refused with a wait, the process is
/// ended once as a fault of no requests, a request in the wait starts
/// nothing, and one after the wait starts another process.
async fn a_closed_channel_with_a_live_process_is_a_failed_start(closed: Closed) {
    // Every `submit` here is bounded: a request that goes round a loop
    // without end is a failure with a message, where the loop yields.
    async fn bounded(engine: &ProcessEngine, id: &str) -> SubmitFailure {
        let Ok(answer) = timeout(Duration::from_secs(60), submit(engine, id)).await else {
            panic!("expected request {id} to come back within 60 s");
        };
        refusal(answer)
    }
    let capture = crate::log::capture();
    let stand = Stand::new(
        vec![
            Plan::ClosedChannel(closed),
            // The second start, after the wait: it fails at once, which is
            // all the test needs to see that a second start was tried.
            Plan::Fail(SpawnError::Other),
        ],
        true,
    );
    let engine = engine_with(&stand);
    let began = Instant::now();

    let answer = bounded(&engine, "r1").await;
    let at = began.elapsed();
    assert!(
        (..=Duration::from_millis(5_500)).contains(&at),
        "expected the refusal within the 5-second first-word wait (and a margin), it came at {at:?}"
    );
    let waited = retry_after(&answer);
    assert_eq!(stand.calls(), [APPLICATION]);

    settle().await;
    assert_eq!(
        stand.child(0).end_calls(),
        1,
        "expected `Child::end` to be called exactly once on the process whose channel closed"
    );
    let records = records_of(&capture);
    assert_eq!(
        of(&records, "application-process-started").len(),
        1,
        "expected one start in {records:?}"
    );
    let ended = of(&records, "application-process-ended");
    assert_eq!(ended.len(), 1, "expected one end in {records:?}");
    assert_eq!(ended[0].application.as_deref(), Some(APPLICATION));
    assert_eq!(ended[0].process, Some(u64::from(FIRST_PROCESS)));
    assert_eq!(ended[0].reason.as_deref(), Some("fault"));
    assert_eq!(ended[0].requests, Some(0));
    // Red now: the `engine-fault` record does not exist yet. The program may
    // notice the close as such, as a break, or only at the 5-second wait.
    assert_one_fault(
        &records,
        FIRST_PROCESS,
        &["channel-closed", "channel-failed", "silent"],
    );

    // A request in the wait is refused and starts nothing.
    retry_after(&bounded(&engine, "r2").await);
    assert_eq!(
        stand.calls().len(),
        1,
        "expected a request in the wait after the failed start to start nothing, the spawner was called for {:?}",
        stand.calls()
    );

    // After the wait it starts another process.
    sleep(Duration::from_secs(waited) + Duration::from_secs(1)).await;
    retry_after(&bounded(&engine, "r3").await);
    assert_eq!(
        stand.calls().len(),
        2,
        "expected a request after the wait of {waited} s to start a second process, the spawner was called for {:?}",
        stand.calls()
    );
}

/// Red now: expected red. Today the program may take the process as started
/// when its operations channel closes while it stays alive (read from code by
/// the driving session, not run); the request is then not refused with a
/// wait, or `Child::end` is not called, or no fault is said.
#[tokio::test(start_paused = true)]
async fn a_process_whose_operations_channel_closes_before_its_first_word_and_stays_alive_is_a_failed_start()
 {
    a_closed_channel_with_a_live_process_is_a_failed_start(Closed::Operations).await;
}

/// Red now: expected to pass or fail by the same cause as above for the
/// requests channel; the program may notice only at the 5-second wait, which
/// the test allows.
#[tokio::test(start_paused = true)]
async fn a_process_whose_requests_channel_closes_before_its_first_word_and_stays_alive_is_a_failed_start()
 {
    a_closed_channel_with_a_live_process_is_a_failed_start(Closed::Requests).await;
}

/// Red now: expected red, by a hang or a failed assertion. The suspected
/// defect is a request that goes round a loop without end once operations has
/// closed after the opening; if that loop never yields to the runtime the
/// 60-second timeouts around each `submit` cannot fire. Worst case while red:
/// the test thread spins on one core until the run is ended from outside (the
/// driving session runs it in a scope with a time limit).
#[tokio::test(start_paused = true)]
async fn a_process_that_opens_both_channels_and_then_closes_operations_before_its_first_word_is_a_failed_start()
 {
    a_closed_channel_with_a_live_process_is_a_failed_start(Closed::OperationsAfterOpening).await;
}

// ---- B11 to B14: a process that speaks --------------------------------------
//
// The tests below use [`Plan::Speaks`]: a stand-in that does what an engine
// process does on its two channels and nothing hostile, scripted by the test
// ([`Script`]). Time is paused.

fn version_code() -> VersionCode {
    VersionCode {
        key: VersionKey {
            application: vibe_protocol::boundary::EngineApplication {
                name: ApplicationName::from(APPLICATION),
                id: None,
            },
            version: Code::Version(1),
        },
        code: "globalThis.default = {};".to_owned(),
    }
}

/// `load_version` as the runner calls it, with 30 seconds to do it.
async fn load(engine: &ProcessEngine) -> Result<(), LoadError> {
    engine
        .load_version(version_code(), Instant::now() + Duration::from_secs(30))
        .await
}

/// The events a request's receiver holds until its end, at most `within`;
/// whether the end was among them.
async fn ends_within(mut events: EngineEventReceiver, within: Duration) -> bool {
    let until = Instant::now() + within;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match timeout(left, events.recv()).await {
            Ok(Some(EngineMessage::Ended(_))) => return true,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return false,
        }
    }
}

/// Neither an `engine-fault` nor an `application-process-ended` is in the
/// log: a process that is not broken is not ended.
fn assert_process_not_ended(capture: &crate::log::Capture, stand: &Arc<Stand>) {
    let records = records_of(capture);
    assert!(
        of(&records, "engine-fault").is_empty(),
        "expected no `engine-fault`, got {records:?}"
    );
    assert!(
        of(&records, "application-process-ended").is_empty(),
        "expected no `application-process-ended`, got {records:?}"
    );
    assert_eq!(
        stand.child(0).end_calls(),
        0,
        "expected `Child::end` not to be called on a process that is not broken"
    );
}

/// Red now: expected red (review finding 4a): a request that is ended at its
/// own limit while its `/run` is waited for is taken for the process not
/// answering, and the healthy process is faulted with every request in it.
/// (`exchange-failed` is for a process that does not answer; a process with
/// no sign of life for 10 s is what ends a silent one.)
///
/// One request, r1, is in flight (its events stream is open) in the process.
/// A second, r2, whose own limit is 50 ms, is given to it, and the process
/// does not answer r2's `/run` for 1 second. r2 is refused or ended within
/// its 50 ms and a margin; nothing is ended; r1 is still in flight and,
/// when the process sends r1's end, r1's receiver gets it.
#[tokio::test(start_paused = true)]
async fn a_request_ended_at_its_own_limit_ends_that_request_and_not_its_process() {
    let capture = crate::log::capture();
    let script = Arc::new(Script::new(
        vec![
            RunPlan::NotLoaded,
            RunPlan::Open,
            RunPlan::Slow(Duration::from_secs(1)),
        ],
        vec![VersionPlan::Acknowledge],
    ));
    let stand = Stand::new(vec![Plan::Speaks(Arc::clone(&script))], true);
    let engine = engine_with(&stand);

    // r1, as the runner does: refused `NotLoaded`, the Version given, run.
    assert_eq!(
        refusal(submit(&engine, "r1").await).reason,
        SubmitError::NotLoaded
    );
    load(&engine).await.expect("the Version is taken");
    let r1 = submit(&engine, "r1")
        .await
        .unwrap_or_else(|failure| panic!("expected r1 to be accepted, got {:?}", failure.reason));
    script.opened("r1").await;

    // r2, with a limit of 50 ms.
    let mut tight = request("r2");
    tight.head.limits.deadline = Duration::from_millis(50);
    let began = Instant::now();
    let answer = timeout(
        Duration::from_millis(600),
        engine.run(tight, Arc::new(Quiet)),
    )
    .await;
    let took = began.elapsed();
    assert!(
        answer.is_ok(),
        "expected r2, whose limit is 50 ms, to be refused or ended within about 50 ms and a margin of 500 ms, nothing came in {took:?}"
    );
    assert!(
        (..=Duration::from_millis(550)).contains(&took),
        "expected r2 to be refused or ended at its own limit of 50 ms (and a margin), it took {took:?}"
    );

    // The process is not ended, and not by a fault; r1 is in flight.
    sleep(Duration::from_millis(1_500)).await;
    assert_eq!(stand.calls(), [APPLICATION], "expected one process");
    assert_process_not_ended(&capture, &stand);
    script.say("r1", answered()).await;
    assert!(
        ends_within(r1, Duration::from_secs(2)).await,
        "expected r1, in flight in the same process, to get its end after r2 was ended at its own limit"
    );
    assert_process_not_ended(&capture, &stand);
    assert_eq!(
        script.seen().first().map(String::as_str),
        Some("/run r1"),
        "expected r1's `/run` to be the first thing asked of the process, got {:?}",
        script.seen()
    );
}

/// Red now: expected red (review finding 4b): a Version the process refuses
/// to take (its table full, its own wait over) is answered `500` by an
/// engine process, and the program takes the status for a broken process and
/// ends it. (`wire.rs` names no other answer for "cannot take it now": its
/// only status helpers are the plain status and `503` with `retry-after`,
/// which is the answer to a `/run` the process cannot take; `500` is what
/// an engine process answers a failed load.)
///
/// The process answers `/run` `409`, then `/version` `500`. `load_version`
/// answers an error, and the process is not ended; a later `/version` that
/// the process answers `200` works on the same process.
#[tokio::test(start_paused = true)]
async fn a_version_the_process_refuses_to_take_is_not_a_broken_process() {
    let capture = crate::log::capture();
    let script = Arc::new(Script::new(
        vec![RunPlan::NotLoaded],
        vec![
            VersionPlan::Status(StatusCode::INTERNAL_SERVER_ERROR),
            VersionPlan::Acknowledge,
        ],
    ));
    let stand = Stand::new(vec![Plan::Speaks(Arc::clone(&script))], true);
    let engine = engine_with(&stand);

    assert_eq!(
        refusal(submit(&engine, "r1").await).reason,
        SubmitError::NotLoaded
    );
    let refused = load(&engine).await;
    assert!(
        refused.is_err(),
        "expected `load_version` to answer an error for a Version the process answered `500`"
    );
    settle().await;
    assert_process_not_ended(&capture, &stand);

    load(&engine)
        .await
        .expect("expected a later Version the process takes to be taken, on the same process");
    assert_eq!(
        stand.calls(),
        [APPLICATION],
        "expected the same process to take it: the spawner is called once"
    );
    assert_eq!(script.seen(), ["/run r1", "/version", "/version"]);
    assert_process_not_ended(&capture, &stand);
}

/// One fall: the process says its first word and ends in the same moment.
/// Two of them in a row; the second wait is told from when a request first
/// starts another process, in steps of 50 ms.
///
/// `moment` is when the process ends: after its first word's answer is
/// read, or when its question is sent and the answer is not read yet.
async fn a_fall_is_counted_once(moment: Moment) {
    let plans = (0..2)
        .map(|_| {
            Plan::Speaks(Arc::new(
                Script::new(Vec::new(), Vec::new()).exiting_with_hello(Exit::Code(1), moment),
            ))
        })
        .collect();
    let stand = Stand::new(plans, true);
    let engine = engine_with(&stand);

    // The first fall: the request is refused with a wait.
    retry_after(&refusal(
        timeout(Duration::from_secs(30), submit(&engine, "first"))
            .await
            .expect("the first request comes back"),
    ));
    let mut fell = Instant::now();
    let mut waits = Vec::new();
    for (round, id) in ["second", "third"].into_iter().enumerate() {
        // Asks every 50 ms until a request starts another process.
        let before = stand.calls().len();
        let engine = &engine;
        let stand = &stand;
        let waited = wait::until(
            fell + Duration::from_secs(5),
            Duration::from_millis(50),
            async || {
                let at = Instant::now();
                let answer = timeout(Duration::from_secs(30), submit(engine, id))
                    .await
                    .expect("a request comes back");
                drop(refusal(answer));
                if stand.calls().len() > before {
                    Probe::Done(at.duration_since(fell))
                } else {
                    Probe::Again
                }
            },
        )
        .await
        .unwrap_or_else(|| {
            panic!(
                "expected another process to be started within 5 seconds of fall {}, none was",
                round + 1
            )
        });
        waits.push(waited);
        // The process that was started falls the same way.
        fell = Instant::now();
    }
    // 250 ms after the first fall, 500 ms after the second; the time of the
    // fall is read as the refusal comes (the program takes up to 100 ms to
    // see a process end), so each is up to 100 ms less than told. A fall
    // counted twice is 500 ms and 1 s.
    let [first, second] = [waits[0], waits[1]];
    assert!(
        first >= Duration::from_millis(100) && first <= Duration::from_millis(350),
        "expected the first wait to be 250 ms, another process was started {first:?} after the first fall ({moment_name}), the second {second:?} after the second",
        moment_name = match moment {
            Moment::BeforeTheAnswer => "ended before its first word's answer was read",
            Moment::AfterTheAnswer => "ended after its first word's answer was read",
        }
    );
    assert!(
        second >= Duration::from_millis(350) && second <= Duration::from_millis(600),
        "expected the second wait to be 500 ms, another process was started {second:?} after the second fall, the first {first:?} after the first"
    );
}

/// Red now: expected red, sometimes (review finding 8): when the process's
/// first word and its end are ready in the same poll, the program counts
/// the one fall twice (as a start that failed and as an end after the first
/// word), and the first wait is 500 ms and not 250 ms.
///
/// Fifty times in one test, each with a fresh engine, alternating the moment
/// the process ends around its first word's answer: the double count happens
/// only when the two are ready in the same poll, so one run may not see it.
/// Fifty is many more than the few that make a tie likely on a
/// current-thread runtime, and the test takes no real time (the clock is
/// paused).
#[tokio::test(start_paused = true)]
async fn a_fall_after_the_first_word_is_counted_once_so_the_waits_are_250_and_500_ms() {
    let _capture = crate::log::capture();
    for round in 0..50 {
        let moment = if round % 2 == 0 {
            Moment::AfterTheAnswer
        } else {
            Moment::BeforeTheAnswer
        };
        a_fall_is_counted_once(moment).await;
    }
}

/// Red now: not known; at this seam the second `run` is answered by the
/// program, and what the runner then does is not reached from here (the
/// whole is `process_room.rs`, which sends the requests the runner sends).
/// Finding 1 of the review: a request whose process is ended between being
/// given its Version and being run must be started again, never failed.
///
/// The process answers `/run` `409` and `/version` `200`, and then ends
/// (`SIGKILL`) before the second `/run` is answered. The second `run` of
/// the request is answered `NotLoaded` (so that the runner loads and runs
/// again) or with a wait, never `Stopped`; and the request, driven as the
/// runner does (load when it is told `NotLoaded`, wait when told to wait),
/// is accepted by the Application's next process, which answers `409`, takes
/// the Version and runs it to its end.
#[tokio::test(start_paused = true)]
async fn a_request_whose_process_ends_between_its_version_and_its_run_is_started_again_and_not_failed()
 {
    let _capture = crate::log::capture();
    let first = Arc::new(Script::new(
        vec![RunPlan::NotLoaded, RunPlan::EndsProcess(Exit::Signal(9))],
        vec![VersionPlan::Acknowledge],
    ));
    let second = Arc::new(Script::new(
        vec![RunPlan::NotLoaded, RunPlan::Open],
        vec![VersionPlan::Acknowledge],
    ));
    let stand = Stand::new(
        vec![
            Plan::Speaks(Arc::clone(&first)),
            Plan::Speaks(Arc::clone(&second)),
        ],
        true,
    );
    let engine = engine_with(&stand);

    assert_eq!(
        refusal(submit(&engine, "r1").await).reason,
        SubmitError::NotLoaded
    );
    load(&engine).await.expect("the Version is taken");

    // The process ends before it answers the second `/run`.
    let answer = timeout(Duration::from_secs(40), submit(&engine, "r1"))
        .await
        .expect("expected the second `run` to come back within 40 seconds");
    let mut reason = refusal(answer).reason;
    assert!(
        matches!(reason, SubmitError::NotLoaded | SubmitError::RetryAfter(_)),
        "expected the second `run` to be answered `NotLoaded` or with a wait (`RetryAfter`), never `Stopped` or `Busy`, got {reason:?}"
    );

    // As the runner does, with a bound on its tries.
    let mut events = None;
    for _ in 0..6 {
        match reason {
            SubmitError::NotLoaded => {
                load(&engine).await.expect("the Version is taken again");
            }
            SubmitError::RetryAfter(seconds) => {
                sleep(Duration::from_secs(seconds) + Duration::from_millis(100)).await;
            }
            other => panic!("expected `NotLoaded` or a wait, got {other:?}"),
        }
        match timeout(Duration::from_secs(40), submit(&engine, "r1"))
            .await
            .expect("a `run` comes back within 40 seconds")
        {
            Ok(accepted) => {
                events = Some(accepted);
                break;
            }
            Err(failure) => reason = failure.reason,
        }
    }
    let events =
        events.expect("expected the request to be accepted by the next process in the end");
    second.opened("r1").await;
    second.say("r1", answered()).await;
    assert!(
        ends_within(events, Duration::from_secs(2)).await,
        "expected the request started again to run to its end"
    );
    assert_eq!(
        stand.calls(),
        [APPLICATION, APPLICATION],
        "expected a second process for the Application, started by the request"
    );
}
