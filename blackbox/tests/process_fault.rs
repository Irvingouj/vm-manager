//! A fault ends the Application's requests, and nobody else's (CONTRACT.md,
//! "Each Application's code runs in a process of its own: A fault ends the
//! Application's requests, and nobody else's" and "A request ended at a
//! limit, and a stack overflow, are as before"; ticket #100, stage 2).
//!
//! Hostile: `/oom` is `new Array(2**27).fill(0)`, one allocation of 1 GiB in
//! one piece, which ends the process that makes it. With requests in flight
//! on the hostile Application (a route that waits on a timer) and on another
//! Application, the one request that falls takes with it exactly the hostile
//! Application's requests in flight; the other Application's are answered by
//! the engine process they began in; the program is the same process; the
//! next request to the hostile Application is answered by another process.
//!
//! Every test begins with a request that is not hostile and the wait for the
//! `application-process-started` record of each Application. While the
//! engine process is not built that wait fails the test, and **no hostile
//! request is sent**: nothing of this file allocates without bound while it
//! is red, and the signals are sent only to a process found as one of the
//! program's engine processes ([`blackbox::engine_process::signal_engine`]).
//! Should the record come while nothing of the engine process is true, the
//! worst case is the program holding up to the rig's 768 MiB cap for the one
//! `/oom` request (as in `natives_uncatchable.rs`), then ended by the rig.
//! One program of this file at a time.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use blackbox::engine_process::{
    self as engine, RETRY_PATIENCE, alive, ended_of, engine_of, engines, get_honouring_retry_after,
    processes_started, signal_engine, wait_for_ended,
};
use blackbox::http::Response;
use blackbox::logs::wait_for_entry;
use blackbox::{INSTALLER, User, Vm, VmOptions};
use serde_json::Value;

const APP: &str = "engine";
const OTHER: &str = "waiter";

/// What a request lost with its process says in its log entry and in the
/// program's log.
const OUT_OF_MEMORY: &str = "the Application's process ended: out of memory";
const A_FAULT: &str = "the Application's process ended: a fault";

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn locked() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn start() -> Vm {
    Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application(APP, "engine-process.js")
            .application(OTHER, "waits.js")
            .memory_cap_mib(768),
    )
}

fn user(n: usize) -> User {
    User::new(&format!("user-{n}"))
}

/// Both Applications served once, so that each has its engine process, and
/// the program's own process id.
struct Warm {
    program: u32,
    hostile: u32,
    other: u32,
}

fn warm(vm: &Vm) -> Warm {
    let plain = vm.request(APP, "/plain").as_user(&user(0)).send();
    plain.expect_status(200);
    let waited = vm.request(OTHER, "/slow?ms=0").as_user(&user(0)).send();
    waited.expect_status(200);
    let hostile = engine_of(vm, APP);
    let other = engine_of(vm, OTHER);
    assert_ne!(
        hostile, other,
        "expected each Application to have an engine process of its own"
    );
    Warm {
        program: vm.pid(),
        hostile,
        other,
    }
}

/// The request's answer and when it came.
type Answered = (Result<Response, String>, Instant);

fn timed(vm: &Vm, application: &str, path: &str, who: &User, patience: Duration) -> Answered {
    let answered = vm
        .request(application, path)
        .as_user(who)
        .timeout(patience)
        .try_send();
    (answered, Instant::now())
}

/// Waits (in poll steps) a moment for the requests just sent to be given to
/// the code, which is then holding them on timers: the Applications' engine
/// processes are already running, so it takes milliseconds.
fn let_them_begin() {
    let until = Instant::now() + Duration::from_millis(1000);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// How the engine process falls.
#[derive(Clone, Copy)]
enum Fall {
    /// One request makes an allocation the engine cannot refuse.
    OutOfMemory,
    /// The test sends this signal (name, number) to the engine process.
    Signal(&'static str, u64),
}

impl Fall {
    fn text(self) -> &'static str {
        match self {
            Self::OutOfMemory => OUT_OF_MEMORY,
            Self::Signal(..) => A_FAULT,
        }
    }
}

fn error_text_of(entry: &Value) -> String {
    entry["uncaught"].to_string()
}

fn fall(how: Fall) {
    let _lock = locked();
    let vm = start();
    let api = vm.api_as(&User::new(INSTALLER));
    let warm = warm(&vm);

    // Three requests on the hostile Application and one on the other, all
    // waiting on timers in their engine processes; then the fall.
    let (hostile, other, fell_at) = std::thread::scope(|scope| {
        let waiting: Vec<_> = (1..=3)
            .map(|n| {
                let who = user(n);
                let vm = &vm;
                scope.spawn(move || timed(vm, APP, "/wait?ms=9000", &who, Duration::from_secs(30)))
            })
            .collect();
        let beside = scope.spawn(|| {
            timed(
                &vm,
                OTHER,
                "/slow?ms=7000",
                &user(9),
                Duration::from_secs(30),
            )
        });
        let_them_begin();

        let fell_at = Instant::now();
        let mut hostile: Vec<Answered> = Vec::new();
        match how {
            Fall::OutOfMemory => {
                hostile.push(timed(&vm, APP, "/oom", &user(4), Duration::from_secs(30)));
            }
            Fall::Signal(name, _) => signal_engine(&vm, warm.hostile, name),
        }
        for handle in waiting {
            hostile.push(handle.join().expect("a request thread"));
        }
        (hostile, beside.join().expect("a request thread"), fell_at)
    });

    // Each request in flight in the hostile Application's process: the fixed
    // `500` at once, with the reason in its log entry and in the program's log.
    let lost = hostile.len();
    for (answered, at) in &hostile {
        let response = answered.as_ref().unwrap_or_else(|e| {
            panic!(
                "expected the fixed `500` for a request lost with its process, got no answer: {e}"
            )
        });
        assert_eq!(
            response.status,
            500,
            "expected the fixed `500` for a request lost with its process, got\n{}",
            response.describe()
        );
        let after = at.saturating_duration_since(fell_at);
        assert!(
            after <= Duration::from_secs(5),
            "expected a request lost with its process to be answered at once (within 5 s; its time limit is 30 s), it took {after:?}"
        );
        let (entry, _) = wait_for_entry(&api, APP, &response.request_id());
        assert!(
            error_text_of(&entry).contains(how.text()),
            "expected the log entry's `uncaught` to say {:?}, got {}",
            how.text(),
            entry["uncaught"]
        );
        let records = vm.records_of(response);
        assert!(
            records
                .uncaught()
                .iter()
                .any(|r| r["error"].to_string().contains(how.text())),
            "expected the program's log to hold an `uncaught` record saying {:?} for the request, got {:?}",
            how.text(),
            records.all
        );
    }

    // One record of the end, with what the contract says it holds.
    let ended = wait_for_ended(&vm, APP, 1, Duration::from_secs(10));
    assert_eq!(
        ended.len(),
        1,
        "expected one `{}` record for {APP:?}, got {ended:?}",
        engine::ENDED
    );
    let record = &ended[0];
    assert_eq!(
        record["process"].as_u64(),
        Some(u64::from(warm.hostile)),
        "process in {record}"
    );
    let wanted_reason = match how {
        Fall::OutOfMemory => "memory",
        Fall::Signal(..) => "fault",
    };
    assert_eq!(record["reason"], wanted_reason, "reason in {record}");
    assert_eq!(
        record["requests"].as_u64(),
        u64::try_from(lost).ok(),
        "expected `requests` to be how many were in flight in the process ({lost}), in {record}"
    );
    if let Fall::Signal(_, number) = how {
        assert_eq!(
            record["signal"].as_u64(),
            Some(number),
            "signal in {record}"
        );
    }
    let said = record["said"].as_str().unwrap_or_default();
    assert!(
        said.len() <= 4096,
        "expected `said` to be at most 4 KiB, it is {} bytes",
        said.len()
    );

    // Nobody else notices.
    let (beside, beside_at) = other;
    let beside = beside.unwrap_or_else(|e| {
        panic!(
            "expected the other Application's request in flight to be answered, got no answer: {e}"
        )
    });
    assert_eq!(
        beside.status,
        200,
        "expected the other Application's request in flight to be answered normally, got\n{}",
        beside.describe()
    );
    assert!(
        beside_at.saturating_duration_since(fell_at) >= Duration::from_secs(3),
        "the harness's own check: the other Application's request was to be in flight when the fall happened"
    );
    assert_eq!(
        vm.pid(),
        warm.program,
        "expected the program to be the same process"
    );
    assert!(alive(warm.program), "expected the program to be there");
    assert!(
        ended_of(&vm, OTHER).is_empty(),
        "expected the other Application's engine process not to end"
    );
    assert_eq!(
        processes_started(&vm, OTHER),
        vec![u64::from(warm.other)],
        "expected the other Application's request to be served by the engine process it began in, with none started"
    );
    assert!(
        engines(&vm).contains(&warm.other),
        "expected the other Application's engine process to be there"
    );

    // The next request to the hostile Application, after any wait it is
    // told to make: answered normally by another process.
    let (next, _) = get_honouring_retry_after(&vm, APP, "/plain", &user(5), RETRY_PATIENCE)
        .unwrap_or_else(|e| panic!("expected the next request to {APP:?} to be answered: {e}"));
    assert_eq!(
        next.status,
        200,
        "expected the next request to {APP:?} to be answered normally, got\n{}",
        next.describe()
    );
    let started = processes_started(&vm, APP);
    assert_eq!(
        started.len(),
        2,
        "expected another process to be started, got {started:?}"
    );
    assert_ne!(
        started[1],
        u64::from(warm.hostile),
        "expected the next request to be served by another process"
    );
    assert!(
        engine::engines(&vm).contains(&engine_of(&vm, APP)),
        "expected the new process to be a child of the program"
    );
}

/// Red now: no engine process, so the wait for the `application-process-started`
/// record at the start of the test fails (before any hostile request).
#[test]
fn an_allocation_the_engine_cannot_make_ends_the_applications_requests_in_flight_and_nobodys_else()
{
    fall(Fall::OutOfMemory);
}

/// Red now: as above.
#[test]
fn a_segmentation_fault_sent_from_outside_ends_the_applications_requests_in_flight_and_nobodys_else()
 {
    fall(Fall::Signal("SEGV", 11));
}

/// Red now: as above.
#[test]
fn a_kill_sent_from_outside_ends_the_applications_requests_in_flight_and_nobodys_else() {
    fall(Fall::Signal("KILL", 9));
}

// ---- A request ended at a limit, and a stack overflow, are as before ----

/// A request that ends at a limit ends that request only: a stream of other
/// requests on the same Application, each held a second, is answered normally
/// all the while, the process is the same before and after, and nothing
/// ended it.
fn ends_that_request_only(path: &str, patience: Duration) {
    let _lock = locked();
    let vm = start();
    let warm = warm(&vm);
    let before = processes_started(&vm, APP);
    let done = AtomicBool::new(false);

    let (hostile, beside) = std::thread::scope(|scope| {
        let hostile = scope.spawn(|| {
            let answered = timed(&vm, APP, path, &user(1), patience);
            done.store(true, Ordering::SeqCst);
            answered
        });
        let beside = scope.spawn(|| {
            let mut answers: Vec<(u16, Duration)> = Vec::new();
            let mut n = 10;
            while !done.load(Ordering::SeqCst) {
                let began = Instant::now();
                let answered = vm
                    .request(APP, "/wait?ms=1000")
                    .as_user(&user(n))
                    .timeout(patience)
                    .try_send();
                n += 1;
                match answered {
                    Ok(r) => answers.push((r.status, began.elapsed())),
                    Err(e) => panic!(
                        "expected a request beside {path} to be answered, got no answer: {e}"
                    ),
                }
            }
            answers
        });
        (
            hostile.join().expect("a request thread"),
            beside.join().expect("a request thread"),
        )
    });

    let (answered, _) = hostile;
    let response = answered.unwrap_or_else(|e| {
        panic!("expected {path} to be ended with the fixed `500`, got no answer: {e}")
    });
    assert_eq!(
        response.status,
        500,
        "expected {path} to be ended with the fixed `500`, got\n{}",
        response.describe()
    );
    assert!(
        !beside.is_empty(),
        "the harness's own check: a request beside {path} was to be in flight"
    );
    let not_ok: Vec<&(u16, Duration)> =
        beside.iter().filter(|(status, _)| *status != 200).collect();
    assert!(
        not_ok.is_empty(),
        "expected every request on the same Application beside {path} to be answered normally, these were not: {not_ok:?}"
    );
    assert_eq!(
        processes_started(&vm, APP),
        before,
        "expected the engine process to live on after {path}: the same process, none started"
    );
    assert_eq!(engine_of(&vm, APP), warm.hostile);
    assert!(
        ended_of(&vm, APP).is_empty(),
        "expected no `{}` record after {path}, got {:?}",
        engine::ENDED,
        ended_of(&vm, APP)
    );
    // And at once the next request is served, by the same process.
    let next = vm.request(APP, "/plain").as_user(&user(2)).send();
    assert_eq!(
        next.status,
        200,
        "expected the next request to be answered with no wait, got\n{}",
        next.describe()
    );
    assert_eq!(processes_started(&vm, APP), before);
}

/// Red now: no engine process (the wait for its started record fails).
#[test]
fn a_request_ended_at_the_cpu_limit_ends_that_request_only() {
    ends_that_request_only("/cpu", Duration::from_secs(60));
}

/// Red now: as above.
#[test]
fn a_request_ended_at_the_time_limit_ends_that_request_only() {
    ends_that_request_only("/never", Duration::from_secs(60));
}

/// Red now: as above.
#[test]
fn a_heap_filled_in_small_pieces_ends_that_request_only() {
    ends_that_request_only("/heap-small", Duration::from_secs(60));
}

/// Red now: as above.
#[test]
fn recursion_without_end_ends_that_request_only() {
    ends_that_request_only("/stack", Duration::from_secs(60));
}
