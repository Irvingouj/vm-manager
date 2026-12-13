//! The races between a request's end and its calls, below the seam
//! (blackbox/CONTRACT.md, "Limits per request: The races between a request's
//! end and its calls, below the seam", and "A statement that does not end
//! when it is cancelled").
//!
//! Here, under the Request runner, and not beside `engine_processes`'s
//! `start_tests`: these reach the runner, the gateway, the executor and the
//! registry, all listed after `engine_processes` in
//! docs/architecture/module-map.md, and `structure_modules` holds a test
//! file to its module's place as any other.
//!
//! From outside the order of two moments cannot be chosen, so these tests
//! drive it by hand. What runs is the program's own: the request's end as
//! the Request runner says it (`end_request`, this module's parent's), the disable as the
//! registry fires it, the one signal every operation of a request is given
//! up by (`gateway::RequestEnd`), and the executor's pool and transaction
//! with their one path of cancel, grace and end from outside. What stands in
//! is the database alone: [`Scripted`], a server that speaks as much of
//! Postgres's protocol as the executor uses and says, on a channel, each
//! moment it sees (a statement under way, a cancel, a terminate), so that a
//! test waits for a moment, never for a time. A bound on such a wait is far
//! below any timer of the program that could have caused the moment (the
//! statement's 10 seconds), so a cancel seen within it was caused by the
//! request's end.
//!
//! The contract's section has two parts. "Below the seam" is these ten
//! tests: a statement under way at its request's end, outside and inside a
//! transaction; a statement of a request already over; a statement under
//! way at its Application's disable; one that ignores its cancel; one the
//! database does not end either; one cut at its transaction's time; the
//! pool after many requests; and, of a call still waiting at its request's
//! end, one waiting for a place of the pool and one whose connection is
//! being opened. "From outside" is `blackbox/tests/limits_races.rs`:
//! a call in the same turn as the response a thousand times, what the
//! program held given back, and a read of `history` left behind.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout};

use crate::application_name::ApplicationName;
use crate::boundary::Activity;
use crate::executor::{
    Cancelled, Label, Level, Levels, Limits, Param, Password, Pool, Source, Target, Values,
};
use crate::gateway::RequestEnd;
use crate::limits::{Current, LimitSet};
use crate::registry::{Declared, Stop};
use crate::runner::InFlight;
use crate::storage::bodies::Bodies;
use crate::user::{User, UserId};

const APPLICATION: &str = "shop";
const RESOURCE: &str = "devops";

/// What a moment may take to follow the one that causes it, at most: far
/// below the statement's 10 seconds and the transaction's cap, so that a
/// moment seen within it was not caused by any timer of the program.
const AT_ONCE: Duration = Duration::from_secs(1);

/// The moments the scripted database keeps for the test to read.
const MOMENTS: usize = 256;

/// Room past the grace and the 5 seconds of an end from outside.
const ROOM: Duration = Duration::from_secs(3);

// ---- The scripted database -------------------------------------------------

/// How the scripted database meets a cancel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnCancel {
    /// The statement ends at once: an error `57014`, then the server is
    /// ready again (and answers the program's `ROLLBACK`).
    Obeys,
    /// The statement goes on: nothing is said on its connection until it
    /// is ended from outside.
    Ignores,
}

/// How the scripted database meets `pg_terminate_backend`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnTerminate {
    /// The backend is ended (its connection closed) and the terminate
    /// answered.
    Ends,
    /// Nothing is answered: the database does not answer the program.
    Silent,
}

/// What the scripted database saw, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seen {
    /// The Application's statement reached a connection and is under way.
    Statement { backend: i32 },
    /// A cancel request for a backend.
    Cancel { backend: i32 },
    /// `pg_terminate_backend` of a backend.
    Terminate { backend: i32 },
    /// A connection accepted by a database that never answers its startup
    /// ([`Scripted::silent`]).
    Accepted,
    /// That connection closed by the program.
    Closed,
}

/// A database that speaks Postgres's protocol as far as the executor uses
/// it, as the test scripts, and says what it sees.
struct Scripted {
    port: u16,
    seen: mpsc::Receiver<Seen>,
    _server: tokio::task::JoinHandle<()>,
}

/// One message of the server's: its tag, its length and its body.
fn message(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let length = i32::try_from(body.len() + 4).unwrap();
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn ready(status: u8) -> Vec<u8> {
    message(b'Z', &[status])
}

fn command_complete(tag: &str) -> Vec<u8> {
    let mut body = tag.as_bytes().to_vec();
    body.push(0);
    message(b'C', &body)
}

fn query_canceled() -> Vec<u8> {
    let mut body = Vec::new();
    for (field, text) in [
        (b'S', "ERROR"),
        (b'C', "57014"),
        (b'M', "canceling statement"),
    ] {
        body.push(field);
        body.extend_from_slice(text.as_bytes());
        body.push(0);
    }
    body.push(0);
    message(b'E', &body)
}

/// Reads one message the client sends after its startup: tag and body.
async fn read_message(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let tag = stream.read_u8().await.ok()?;
    let length = usize::try_from(stream.read_i32().await.ok()?).ok()?;
    let mut body = vec![0; length.checked_sub(4)?];
    stream.read_exact(&mut body).await.ok()?;
    Some((tag, body))
}

impl Scripted {
    /// A database that answers the first `answered` Syncs of a connection
    /// as a transaction's begin (ready, in a transaction), and holds the
    /// one after: the Application's statement, under way.
    async fn start(answered: usize, on_cancel: OnCancel, on_terminate: OnTerminate) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Bound: far more moments than a test leaves unread; past it a
        // moment is lost and the test that waits for it fails.
        let (said, seen) = mpsc::channel(MOMENTS);
        #[expect(
            clippy::disallowed_methods,
            reason = "the scripted database's accept loop, ended when the test drops it"
        )]
        let server = tokio::spawn(async move {
            let backends = Arc::new(parking_lot::Mutex::new(Vec::<Backend>::new()));
            let mut next = 7_000_i32;
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                next += 1;
                let said = said.clone();
                let backends = Arc::clone(&backends);
                #[expect(
                    clippy::disallowed_methods,
                    reason = "one connection of the scripted database, ended with the test's runtime"
                )]
                tokio::spawn(serve(
                    stream,
                    next,
                    Script {
                        answered,
                        on_cancel,
                        on_terminate,
                    },
                    said,
                    backends,
                ));
            }
        });
        Self {
            port,
            seen,
            _server: server,
        }
    }

    /// A database that accepts a connection and never answers its startup:
    /// a connection being opened, until the connect's own 5 seconds. Says
    /// when it accepts one and when the program closes it.
    async fn silent() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (said, seen) = mpsc::channel(MOMENTS);
        #[expect(
            clippy::disallowed_methods,
            reason = "the silent database's accept loop, ended when the test drops it"
        )]
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                said.try_send(Seen::Accepted).ok();
                let said = said.clone();
                #[expect(
                    clippy::disallowed_methods,
                    reason = "one connection of the silent database, ended with the test's runtime"
                )]
                tokio::spawn(async move {
                    // Read what the client sends, answer nothing, and say
                    // when it closes.
                    let mut sink = [0_u8; 512];
                    while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
                    said.try_send(Seen::Closed).ok();
                });
            }
        });
        Self {
            port,
            seen,
            _server: server,
        }
    }

    /// Waits for the next moment, at most `within`.
    async fn next(&mut self, within: Duration) -> Option<Seen> {
        timeout(within, self.seen.recv()).await.ok().flatten()
    }

    fn target(&self) -> Target {
        Target::new(
            "127.0.0.1".into(),
            self.port,
            "db".into(),
            "role".into(),
            Password::new("password".into()),
        )
    }
}

#[derive(Clone, Copy)]
struct Script {
    answered: usize,
    on_cancel: OnCancel,
    on_terminate: OnTerminate,
}

/// A backend with a statement under way: how to tell it its cancel came,
/// and how to end it from outside.
struct Backend {
    id: i32,
    cancel: Option<oneshot::Sender<()>>,
    end: Option<oneshot::Sender<()>>,
}

async fn serve(
    mut stream: TcpStream,
    id: i32,
    script: Script,
    said: mpsc::Sender<Seen>,
    backends: Arc<parking_lot::Mutex<Vec<Backend>>>,
) {
    // The startup message has no tag.
    let Ok(length) = stream.read_i32().await else {
        return;
    };
    let mut body = vec![0; usize::try_from(length).unwrap_or(4).saturating_sub(4)];
    if stream.read_exact(&mut body).await.is_err() {
        return;
    }
    let code = body
        .get(..4)
        .map(|b| i32::from_be_bytes(b.try_into().unwrap()));
    if code == Some(80_877_102) {
        let backend = i32::from_be_bytes(body[4..8].try_into().unwrap());
        said.try_send(Seen::Cancel { backend }).ok();
        if script.on_cancel == OnCancel::Obeys
            && let Some(found) = backends.lock().iter_mut().find(|b| b.id == backend)
            && let Some(cancel) = found.cancel.take()
        {
            cancel.send(()).ok();
        }
        return;
    }
    let mut hello = message(b'R', &0_i32.to_be_bytes());
    let mut key = id.to_be_bytes().to_vec();
    key.extend_from_slice(&1234_i32.to_be_bytes());
    hello.extend(message(b'K', &key));
    hello.extend(ready(b'I'));
    if stream.write_all(&hello).await.is_err() {
        return;
    }
    let mut syncs = 0;
    loop {
        let Some((tag, body)) = read_message(&mut stream).await else {
            return;
        };
        match tag {
            b'S' if syncs < script.answered => {
                syncs += 1;
                if stream.write_all(&ready(b'T')).await.is_err() {
                    return;
                }
            }
            b'S' => {
                // The Application's statement: under way until a cancel it
                // obeys, or an end from outside.
                let (cancel_tx, cancel_rx) = oneshot::channel();
                let (end_tx, end_rx) = oneshot::channel();
                backends.lock().push(Backend {
                    id,
                    cancel: Some(cancel_tx),
                    end: Some(end_tx),
                });
                said.try_send(Seen::Statement { backend: id }).ok();
                tokio::select! {
                    _ = end_rx => return,
                    _ = cancel_rx => {
                        let mut out = query_canceled();
                        out.extend(ready(b'E'));
                        if stream.write_all(&out).await.is_err() {
                            return;
                        }
                    }
                }
            }
            b'Q' => {
                let text = String::from_utf8_lossy(&body).into_owned();
                if let Some(rest) = text.split("pg_terminate_backend(").nth(1) {
                    let backend: i32 = rest
                        .split(')')
                        .next()
                        .and_then(|n| n.trim().parse().ok())
                        .unwrap_or(-1);
                    said.try_send(Seen::Terminate { backend }).ok();
                    if script.on_terminate == OnTerminate::Silent {
                        // Never answered: the program's own bound ends it.
                        std::future::pending::<()>().await;
                    }
                    if let Some(found) = backends.lock().iter_mut().find(|b| b.id == backend)
                        && let Some(end) = found.end.take()
                    {
                        end.send(()).ok();
                    }
                    let mut out = command_complete("SELECT 1");
                    out.extend(ready(b'I'));
                    if stream.write_all(&out).await.is_err() {
                        return;
                    }
                } else {
                    // The program's own `ROLLBACK` after a cancel.
                    let mut out = command_complete("ROLLBACK");
                    out.extend(ready(b'I'));
                    if stream.write_all(&out).await.is_err() {
                        return;
                    }
                }
            }
            b'X' => return,
            _ => {}
        }
    }
}

// ---- The program's side ----------------------------------------------------

fn in_flight() -> Arc<InFlight> {
    Arc::new(InFlight {
        request: Arc::from("request-1"),
        user: User::new(UserId::new("alice").unwrap(), Vec::new()),
        origin: crate::jobs::Origin::Local,
        application: ApplicationName::new(APPLICATION).unwrap(),
        version: 1,
        declared: Arc::new(Declared::default()),
        transactions: crate::gateway::Transactions::default(),
        collected: crate::app_logs::Collected::default(),
        bodies: Arc::new(Bodies::default()),
        calls: Arc::new(crate::gateway::RequestCalls),
        content_length: None,
        streams: std::sync::OnceLock::new(),
        stop: Arc::new(Stop::default()),
        fetches: crate::outbound::Turns::default(),
        ends: std::sync::OnceLock::new(),
    })
}

fn pool(database: &Scripted, size: usize) -> Pool {
    Pool::new(
        Source::Resource(RESOURCE.into()),
        Levels::Only(Level::Read),
        database.target(),
        Limits {
            size,
            ..Limits::default()
        },
        Current::fixed(LimitSet::DEFAULTS),
    )
}

fn label(in_flight: &InFlight) -> Label<'_> {
    Label {
        user: &in_flight.user.id,
        application: &in_flight.application,
        request: &in_flight.request,
        actor: None,
    }
}

/// A `statement-terminated` record, as these tests read it.
#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Terminated {
    event: String,
    application: Option<String>,
    resource: Option<String>,
    reason: String,
    how: String,
}

fn terminated(capture: &crate::log::Capture) -> Vec<Terminated> {
    capture
        .records::<Terminated>()
        .into_iter()
        .filter(|r| r.event == "statement-terminated")
        .collect()
}

fn record(reason: &str, how: &str) -> Terminated {
    Terminated {
        event: "statement-terminated".into(),
        application: Some(APPLICATION.into()),
        resource: Some(RESOURCE.into()),
        reason: reason.into(),
        how: how.into(),
    }
}

/// Runs one statement outside a transaction on `pool`, given up by the
/// request's one signal.
async fn statement(pool: &Pool, in_flight: &InFlight) -> Result<(), Cancelled> {
    let end = RequestEnd {
        in_flight,
        activity: Activity::InFlight,
    };
    pool.run_until(
        Level::Read,
        "select pg_sleep(20)",
        &[] as &[Param],
        Values::Typed,
        label(in_flight),
        None,
        &end,
    )
    .await
    .map(drop)
}

/// Polls `future` once, so that it is queued for what it waits for;
/// answers whether it is still waiting.
async fn poll_once<F: Future + Unpin>(future: &mut F) -> bool {
    std::future::poll_fn(|cx| {
        std::task::Poll::Ready(std::pin::Pin::new(&mut *future).poll(cx).is_pending())
    })
    .await
}

/// Every future of `set`, polled together, and what each answered.
async fn all<F: Future>(set: Vec<F>) -> Vec<F::Output> {
    let mut set: Vec<std::pin::Pin<Box<F>>> = set.into_iter().map(Box::pin).collect();
    let mut answers: Vec<Option<F::Output>> = set.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut waiting = false;
        for (future, answer) in set.iter_mut().zip(answers.iter_mut()) {
            if answer.is_none() {
                match future.as_mut().poll(cx) {
                    std::task::Poll::Ready(said) => *answer = Some(said),
                    std::task::Poll::Pending => waiting = true,
                }
            }
        }
        if waiting {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    answers.into_iter().flatten().collect()
}

// ---- The tests -------------------------------------------------------------

/// "Every kind of call is given up with its request: a statement ... under
/// way when its request's end is said, is told to end at that moment (not
/// found later by a timer), and its Operation log entry is `failed`
/// `request-ended`" (the entry is the gateway's, from the reason this
/// answers). The cancel reaches the database within [`AT_ONCE`] of the end,
/// far below the statement's 10 seconds. What breaks it: a statement outside
/// a transaction that waits on the disable only (as before this stage), or
/// a request's end that is not said to `RequestEnd` (no cancel, the test
/// waits a second and fails).
#[tokio::test]
async fn a_statement_outside_a_transaction_is_cancelled_at_the_moment_its_request_ends() {
    let mut database = Scripted::start(0, OnCancel::Obeys, OnTerminate::Ends).await;
    let pool = pool(&database, 2);
    let in_flight = in_flight();
    let capture = crate::log::capture();
    let under_way = statement(&pool, &in_flight);
    let mut under_way = std::pin::pin!(under_way);
    // The statement reaches the database while its request is in flight.
    let backend = tokio::select! {
        seen = database.next(Duration::from_secs(5)) => seen,
        _ = &mut under_way => panic!("the statement ended before its request did"),
    };
    let Some(Seen::Statement { backend }) = backend else {
        panic!("the statement never reached the database: {backend:?}");
    };
    // The request's end, as the Request runner says it.
    super::end_request(&in_flight);
    let ended_at = Instant::now();
    let answer = timeout(AT_ONCE, under_way).await;
    assert_eq!(
        database.next(Duration::ZERO).await,
        Some(Seen::Cancel { backend }),
        "no cancel at the end"
    );
    assert_eq!(answer, Ok(Err(Cancelled::RequestEnded)), "the reason");
    assert!(ended_at.elapsed() < AT_ONCE);
    // A cancel the statement obeyed is no end from outside.
    assert_eq!(terminated(&capture), Vec::new());
    // The connection is not given back, and its place is.
    assert_eq!(
        pool.idle_in_tests(),
        0,
        "a cancelled connection is not reused"
    );
    assert_eq!(
        pool.free_in_tests(),
        2,
        "the pool's places are all free again"
    );
}

/// "A call that arrives after its request's end was said ... nothing of it
/// runs": a statement whose request is over before it starts never reaches
/// the database. What breaks it: a `RequestEnd` that waits for a change of
/// the signal rather than its state (a request already over would never
/// end it), or a pool that takes a connection before it looks.
#[tokio::test]
async fn a_statement_of_a_request_already_over_never_reaches_the_database() {
    let mut database = Scripted::start(0, OnCancel::Obeys, OnTerminate::Ends).await;
    let pool = pool(&database, 2);
    let in_flight = in_flight();
    super::end_request(&in_flight);
    let answer = timeout(AT_ONCE, statement(&pool, &in_flight)).await;
    assert_eq!(answer, Ok(Err(Cancelled::RequestEnded)));
    assert_eq!(database.next(Duration::from_millis(200)).await, None);
    assert_eq!(pool.free_in_tests(), 2);
}

/// The request's end and a disable are one signal with two reasons: a
/// statement under way when its Application is disabled is given up at
/// that moment, `application-disabled`. What breaks it: a `RequestEnd`
/// that names every end `request-ended`, or one that waits on the request's
/// end alone (the disable does not end the request's bodies).
#[tokio::test]
async fn a_statement_under_way_at_a_disable_is_given_up_application_disabled() {
    let mut database = Scripted::start(0, OnCancel::Obeys, OnTerminate::Ends).await;
    let pool = pool(&database, 2);
    let in_flight = in_flight();
    let mut under_way = std::pin::pin!(statement(&pool, &in_flight));
    let seen = tokio::select! {
        seen = database.next(Duration::from_secs(5)) => seen,
        _ = &mut under_way => panic!("the statement ended before the disable"),
    };
    let Some(Seen::Statement { backend }) = seen else {
        panic!("the statement never reached the database: {seen:?}");
    };
    in_flight.stop.fire_in_tests();
    let answer = timeout(AT_ONCE, under_way).await;
    assert_eq!(answer, Ok(Err(Cancelled::ApplicationDisabled)));
    assert_eq!(
        database.next(Duration::ZERO).await,
        Some(Seen::Cancel { backend })
    );
}

/// "A statement that is still running 2 seconds after its cancel is ended
/// from outside ... The connection is not used again ... the pool is as
/// large as before ... `statement-terminated` ... `reason` ... `how`
/// `ended`", made in the one place, with the Application and the Resource
/// its caller gave. What breaks it: no end from outside (no terminate is
/// seen), one before the grace (the terminate comes under 2 s after the
/// cancel), a record read from elsewhere or missing, or a stuck connection
/// given back (idle is not 0, or a permit is lost).
#[tokio::test]
async fn a_statement_that_ignores_its_cancel_is_ended_from_outside_after_the_grace() {
    let mut database = Scripted::start(0, OnCancel::Ignores, OnTerminate::Ends).await;
    let pool = pool(&database, 2);
    let in_flight = in_flight();
    let capture = crate::log::capture();
    let mut under_way = std::pin::pin!(statement(&pool, &in_flight));
    let seen = tokio::select! {
        seen = database.next(Duration::from_secs(5)) => seen,
        _ = &mut under_way => panic!("the statement ended before its request did"),
    };
    let Some(Seen::Statement { backend }) = seen else {
        panic!("the statement never reached the database: {seen:?}");
    };
    super::end_request(&in_flight);
    let ended_at = Instant::now();
    let answer = tokio::select! {
        answer = &mut under_way => answer,
        () = tokio::time::sleep(crate::executor::GRACE + ROOM) => panic!("not answered"),
    };
    assert_eq!(answer, Err(Cancelled::RequestEnded));
    // The contract's 2 seconds, not the program's constant: a grace made
    // shorter in the program fails here.
    assert!(
        ended_at.elapsed() >= Duration::from_secs(2),
        "ended from outside only after the grace of 2 s, it was after {:?}",
        ended_at.elapsed()
    );
    assert_eq!(
        database.next(Duration::ZERO).await,
        Some(Seen::Cancel { backend })
    );
    assert_eq!(
        database.next(Duration::ZERO).await,
        Some(Seen::Terminate { backend })
    );
    assert_eq!(terminated(&capture), vec![record("request-ended", "ended")]);
    assert_eq!(
        pool.idle_in_tests(),
        0,
        "the stuck connection is never reused"
    );
    assert_eq!(pool.free_in_tests(), 2, "the pool is as large as before");
}

/// "If the statement cannot be ended from outside either (the database
/// does not answer the program within 5 seconds), the connection is closed
/// from the program's side and dropped from the pool; ... `how` is
/// `dropped`." What breaks it: an end from outside with no bound of its own
/// (the answer never comes), or a record that says `ended`.
#[tokio::test]
async fn a_terminate_the_database_does_not_answer_is_dropped_within_five_seconds() {
    let mut database = Scripted::start(0, OnCancel::Ignores, OnTerminate::Silent).await;
    let pool = pool(&database, 1);
    let in_flight = in_flight();
    let capture = crate::log::capture();
    let mut under_way = std::pin::pin!(statement(&pool, &in_flight));
    let seen = tokio::select! {
        seen = database.next(Duration::from_secs(5)) => seen,
        _ = &mut under_way => panic!("the statement ended before its request did"),
    };
    assert!(matches!(seen, Some(Seen::Statement { .. })), "{seen:?}");
    super::end_request(&in_flight);
    let started = Instant::now();
    let answer = tokio::select! {
        answer = &mut under_way => answer,
        () = tokio::time::sleep(crate::executor::GRACE + crate::executor::END_FROM_OUTSIDE + ROOM) => {
            panic!("not answered")
        }
    };
    assert_eq!(answer, Err(Cancelled::RequestEnded));
    assert!(started.elapsed() >= crate::executor::GRACE + crate::executor::END_FROM_OUTSIDE);
    assert_eq!(
        terminated(&capture),
        vec![record("request-ended", "dropped")]
    );
    assert_eq!(pool.free_in_tests(), 1, "the pool keeps its one place");
}

/// "Every kind of call is given up with its request: ... a statement in a
/// transaction ... is told to end at that moment." The transaction's
/// statement waits on the same signal as one outside a transaction. What
/// breaks it: a transaction's statement that waits on something else (the
/// per-transaction signal of before this stage, dropped only when the
/// queues close), or none.
#[tokio::test]
async fn a_statement_in_a_transaction_is_cancelled_at_the_moment_its_request_ends() {
    let mut database = Scripted::start(1, OnCancel::Obeys, OnTerminate::Ends).await;
    let pool = pool(&database, 2);
    let in_flight = in_flight();
    let mut held = pool.checkout(Level::Read).await.unwrap();
    held.begin(None, label(&in_flight)).await.unwrap();
    let end = RequestEnd {
        in_flight: &in_flight,
        activity: Activity::InFlight,
    };
    let cap = Instant::now() + Duration::from_secs(10);
    let answer = {
        let mut under_way = std::pin::pin!(held.run_until(
            "select pg_sleep(20)",
            &[],
            Values::Typed,
            cap,
            None,
            &end
        ));
        let seen = tokio::select! {
            seen = database.next(Duration::from_secs(5)) => seen,
            _ = &mut under_way => panic!("the statement ended before its request did"),
        };
        let Some(Seen::Statement { backend }) = seen else {
            panic!("the statement never reached the database: {seen:?}");
        };
        super::end_request(&in_flight);
        let answer = timeout(AT_ONCE, under_way).await;
        assert_eq!(
            database.next(Duration::ZERO).await,
            Some(Seen::Cancel { backend })
        );
        answer
    };
    assert!(matches!(answer, Ok(Err(Cancelled::RequestEnded))));
    assert!(!held.is_open(), "the transaction is over");
    drop(held);
    assert_eq!(pool.free_in_tests(), 2);
}

/// "A statement is cancelled ... when its transaction reaches its 10
/// seconds": the cut at the transaction's cap is cancelled for
/// `transaction-time`, the record's reason, while the code is answered
/// `time`. What breaks it: a cut at the cap that is cancelled as `time`.
#[tokio::test]
async fn a_statement_cut_at_its_transaction_s_cap_is_ended_for_transaction_time() {
    let mut database = Scripted::start(1, OnCancel::Ignores, OnTerminate::Ends).await;
    let pool = pool(&database, 1);
    let in_flight = in_flight();
    let capture = crate::log::capture();
    let mut held = pool.checkout(Level::Read).await.unwrap();
    held.begin(None, label(&in_flight)).await.unwrap();
    // The cap comes long before the statement's own 10 seconds.
    let cap = Instant::now() + Duration::from_millis(300);
    let outcome = held
        .run("select pg_sleep(20)", &[], Values::Typed, cap)
        .await;
    assert!(
        matches!(
            outcome.result,
            Err(crate::executor::Failure::Limit(
                crate::executor::Limit::Time
            ))
        ),
        "answered `time`: {:?}",
        outcome.result
    );
    assert!(matches!(
        database.next(Duration::ZERO).await,
        Some(Seen::Statement { .. })
    ));
    assert!(matches!(
        database.next(Duration::ZERO).await,
        Some(Seen::Cancel { .. })
    ));
    assert!(matches!(
        database.next(Duration::ZERO).await,
        Some(Seen::Terminate { .. })
    ));
    assert_eq!(
        terminated(&capture),
        vec![record("transaction-time", "ended")]
    );
    drop(held);
    assert_eq!(pool.free_in_tests(), 1);
}

/// "After many requests that ended with calls under way ... every count is
/// where it was before the first", for the database operations: 100
/// requests, each with 8 statements under way on one pool of 8 places when
/// it ends (each obeys its cancel): every place is free again and no
/// connection is kept. What breaks it: a place not given
/// back on one of the ways an operation ends (a permit held past the
/// operation, a cancelled connection given back to the idle ones).
#[tokio::test]
async fn after_many_requests_ended_with_statements_under_way_every_place_is_free() {
    let mut database = Scripted::start(0, OnCancel::Obeys, OnTerminate::Ends).await;
    let pool = pool(&database, 8);
    for _ in 0..100 {
        let in_flight = in_flight();
        let mut set = Vec::new();
        for _ in 0..8 {
            set.push(statement(&pool, &in_flight));
        }
        let mut all = std::pin::pin!(all(set));
        for _ in 0..8 {
            let seen = tokio::select! {
                seen = database.next(Duration::from_secs(5)) => seen,
                _ = &mut all => panic!("a statement ended before its request did"),
            };
            assert!(matches!(seen, Some(Seen::Statement { .. })), "{seen:?}");
        }
        super::end_request(&in_flight);
        let answers = timeout(AT_ONCE, all).await.unwrap();
        assert!(answers.iter().all(|a| *a == Err(Cancelled::RequestEnded)));
        while let Some(seen) = database.next(Duration::ZERO).await {
            assert!(matches!(seen, Seen::Cancel { .. }), "{seen:?}");
        }
    }
    assert_eq!(pool.free_in_tests(), 8);
    assert_eq!(pool.idle_in_tests(), 0);
}

/// "A call that is still waiting when its request ends stops waiting at
/// once ... a connection of the pool": in a pool of one place, a statement
/// under way that ignores its cancel holds the place for its grace and its
/// end from outside (over 2 seconds); a second statement of the same
/// request, waiting for that place, leaves within [`AT_ONCE`] of the end and
/// never reaches the database, and the first is cancelled. What breaks it:
/// a wait for the place that does not watch the end (the second waits for
/// the first's end from outside, past `AT_ONCE`, then leaves).
#[tokio::test]
async fn a_statement_waiting_for_a_place_of_the_pool_leaves_at_once_at_its_request_s_end() {
    let mut database = Scripted::start(0, OnCancel::Ignores, OnTerminate::Ends).await;
    let pool = pool(&database, 1);
    let in_flight = in_flight();
    let mut first = std::pin::pin!(statement(&pool, &in_flight));
    let seen = tokio::select! {
        seen = database.next(Duration::from_secs(5)) => seen,
        _ = &mut first => panic!("the first statement ended before its request did"),
    };
    let Some(Seen::Statement { backend }) = seen else {
        panic!("the first statement never reached the database: {seen:?}");
    };
    let mut second = std::pin::pin!(statement(&pool, &in_flight));
    assert!(poll_once(&mut second).await, "the second found a place");
    super::end_request(&in_flight);
    let ended_at = Instant::now();
    let (second_answer, first_answer) = tokio::join!(
        async {
            let answer = timeout(AT_ONCE, &mut second).await;
            (answer, ended_at.elapsed())
        },
        timeout(
            crate::executor::GRACE + crate::executor::END_FROM_OUTSIDE + ROOM,
            &mut first
        ),
    );
    let (second_answer, waited) = second_answer;
    assert_eq!(
        second_answer,
        Ok(Err(Cancelled::RequestEnded)),
        "the waiting statement left after {waited:?}"
    );
    assert!(waited < AT_ONCE, "it left after {waited:?}");
    assert_eq!(first_answer, Ok(Err(Cancelled::RequestEnded)));
    assert_eq!(
        database.next(Duration::ZERO).await,
        Some(Seen::Cancel { backend }),
        "the first is cancelled"
    );
    assert_eq!(
        database.next(Duration::ZERO).await,
        Some(Seen::Terminate { backend })
    );
    assert_eq!(
        database.next(Duration::from_millis(200)).await,
        None,
        "the second never reached the database"
    );
    assert_eq!(pool.free_in_tests(), 1);
}

/// "... a connection being opened": a database that accepts the connection
/// and never answers its startup; at the request's end the statement leaves
/// within [`AT_ONCE`], not at the connect's 5 seconds, and the half-made
/// connection is closed. What breaks it: an open that does not watch the end
/// (the statement waits the connect's 5 seconds and answers `unavailable`).
#[tokio::test]
async fn a_statement_whose_connection_is_being_opened_leaves_at_once_at_its_request_s_end() {
    let mut database = Scripted::silent().await;
    let pool = pool(&database, 1);
    let in_flight = in_flight();
    let mut under_way = std::pin::pin!(statement(&pool, &in_flight));
    let seen = tokio::select! {
        seen = database.next(Duration::from_secs(5)) => seen,
        _ = &mut under_way => panic!("the statement ended before its request did"),
    };
    assert_eq!(seen, Some(Seen::Accepted));
    super::end_request(&in_flight);
    let ended_at = Instant::now();
    let answer = timeout(AT_ONCE, &mut under_way).await;
    let waited = ended_at.elapsed();
    assert_eq!(
        answer,
        Ok(Err(Cancelled::RequestEnded)),
        "answered after {waited:?}"
    );
    assert!(waited < AT_ONCE, "it left after {waited:?}");
    assert_eq!(
        database.next(AT_ONCE).await,
        Some(Seen::Closed),
        "the half-made connection is closed"
    );
    assert_eq!(pool.free_in_tests(), 1);
}
