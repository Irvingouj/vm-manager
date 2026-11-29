//! An Application that falls again and again (CONTRACT.md, "Each
//! Application's code runs in a process of its own: An Application that falls
//! again and again"; ticket #100, stage 2).
//!
//! Hostile: `/oom` is `new Array(2**27).fill(0)`, which ends the process that
//! makes it. An engine process that ends by a fault less than 60 seconds
//! after it started is not started again at once: the wait is 250 ms after
//! the first such fall and doubles with each one, to at most 30 s; a request
//! in the wait is `503` with `retry-after` and starts nothing; at most 8
//! processes are started in 20 s; a process that lived 60 s ends the count.
//!
//! Every test begins with a request that is not hostile and the wait for the
//! `application-process-started` record. While the engine process is not
//! built that fails the test, and **no hostile request is sent**: nothing of
//! this file allocates without bound while it is red. One program of this
//! file at a time, ended by the rig at 768 MiB; worst case if the records
//! came and the fall did not: the one `/oom` request in the program itself,
//! which holds up to the 768 MiB cap before the rig ends it.
//!
//! Times when green: the first and second tests about 15 seconds each, the
//! third 25 seconds, **the last over a minute and a quarter** (it lets a
//! process live 60 seconds).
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
    self as engine, Stamp, ended_of, engine_of, processes_started, wait_for_ended, with_stamps,
};
use blackbox::logs::page;
use blackbox::records::{is_from_application_code, request_of};
use blackbox::{INSTALLER, User, Vm, VmOptions};

const APP: &str = "engine";
const HEALTHY: &str = "payroll";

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
            .application(HEALTHY, "honest.js")
            .memory_cap_mib(768),
    )
}

fn alice() -> User {
    User::new("alice")
}

/// The Application with its first process started (not hostile), as the
/// start of every test.
fn warm(vm: &Vm) {
    vm.request(APP, "/plain")
        .as_user(&alice())
        .send()
        .expect_status(200);
    engine_of(vm, APP);
}

/// One `/oom`: the fixed `500` and the process gone.
fn fall(vm: &Vm) {
    let answered = vm
        .request(APP, "/oom")
        .as_user(&alice())
        .timeout(Duration::from_secs(30))
        .try_send();
    match answered {
        Ok(r) => assert_eq!(
            r.status,
            500,
            "expected the fixed `500`, got\n{}",
            r.describe()
        ),
        Err(e) => panic!("expected the fixed `500` for /oom, got no answer: {e}"),
    }
}

/// Sends `/plain` every 50 ms until it is answered `200` (any `503` meanwhile
/// is the wait), at most `within`; how many `503`s came first.
fn probe_until_served(vm: &Vm, within: Duration) -> u32 {
    let until = Instant::now() + within;
    let mut refused = 0;
    loop {
        let r = vm
            .request(APP, "/plain")
            .as_user(&alice())
            .timeout(Duration::from_secs(30))
            .try_send();
        match r {
            Ok(r) if r.status == 200 => return refused,
            Ok(r) if r.status == 503 => refused += 1,
            Ok(r) => panic!(
                "expected `200` or `503` while waiting, got\n{}",
                r.describe()
            ),
            Err(e) => panic!("expected an answer while waiting, got none: {e}"),
        }
        assert!(
            Instant::now() < until,
            "expected {APP:?} to be served again within {within:?}; it was still answered `503`"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// How long after each `application-process-ended` the next
/// `application-process-started` was seen.
fn waits_of(stamps: &[Stamp]) -> Vec<Duration> {
    let mut waits = Vec::new();
    let mut ended: Option<Instant> = None;
    for stamp in stamps {
        if stamp.started {
            if let Some(ended_at) = ended.take() {
                waits.push(stamp.at.saturating_duration_since(ended_at));
            }
        } else {
            ended = Some(stamp.at);
        }
    }
    waits
}

/// Red now: no engine process, so the wait for the started record fails.
#[test]
fn a_request_in_the_wait_after_an_early_fall_is_refused_at_once_and_starts_nothing() {
    let _lock = locked();
    let vm = start();
    let api = vm.api_as(&User::new(INSTALLER));
    warm(&vm);
    let first = processes_started(&vm, APP);

    fall(&vm);
    wait_for_ended(&vm, APP, 1, Duration::from_secs(10));
    let asked = Instant::now();
    let refused = vm.request(APP, "/plain").as_user(&alice()).send();
    let took = asked.elapsed();
    assert_eq!(
        refused.status,
        503,
        "expected a request in the wait after an early fall (250 ms) to be answered `503`, got\n{}",
        refused.describe()
    );
    let seconds = refused
        .header("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok());
    assert!(
        seconds.is_some_and(|s| s >= 1),
        "expected `retry-after` in whole seconds, at least 1, got {:?}",
        refused.header("retry-after")
    );
    assert!(
        took < Duration::from_secs(1),
        "expected the `503` at once (under 1 s), it took {took:?}"
    );
    assert_eq!(
        processes_started(&vm, APP),
        first,
        "expected a request in the wait to start nothing"
    );

    // No code ran for it: no entry, no record of the code's.
    let id = refused.request_id();
    let from_code: Vec<_> = vm
        .records()
        .into_iter()
        .filter(|r| request_of(r) == Some(id.as_str()) && is_from_application_code(r))
        .collect();
    assert!(
        from_code.is_empty(),
        "expected no `printed`, `uncaught` or `host-call` record for a request in the wait, got {from_code:?}"
    );
    let entries = page(&api, APP, &format!("?request={id}")).entries;
    assert!(
        entries.is_empty(),
        "expected no log entry for a request in the wait, got {entries:?}"
    );
    assert_eq!(
        ended_of(&vm, APP).len(),
        1,
        "expected one process ended and none more"
    );

    // And after the wait it is served by a new process.
    probe_until_served(&vm, Duration::from_secs(40));
    assert_eq!(processes_started(&vm, APP).len(), 2);
}

/// Red now: as above.
///
/// Each fall ends a process that lived seconds; the next request after the
/// wait (probed every 50 ms) starts another and `/oom` ends it at once. The
/// wait is read as the time from the record of the end to the record of the
/// next start (both stamped by the test every 10 ms): at least what the
/// contract says (250 ms, doubling) and less than twice it plus a second.
#[test]
fn the_wait_after_each_early_fall_doubles() {
    let _lock = locked();
    let vm = start();
    warm(&vm);
    let nominal = [250u64, 500, 1000, 2000];

    let ((), stamps) = with_stamps(&vm, APP, || {
        for _ in 0..nominal.len() {
            fall(&vm);
            probe_until_served(&vm, Duration::from_secs(40));
        }
    });
    let waits = waits_of(&stamps);
    assert_eq!(
        waits.len(),
        nominal.len(),
        "expected {} falls each followed by a start, saw the stamps {stamps:?}",
        nominal.len()
    );
    for (n, (wait, ms)) in waits.iter().zip(nominal).enumerate() {
        let least = Duration::from_millis(ms).saturating_sub(Duration::from_millis(60));
        let most = Duration::from_millis(2 * ms) + Duration::from_secs(1);
        assert!(
            *wait >= least && *wait < most,
            "expected the wait after fall {} to be at least {ms} ms and under {most:?}; it was {wait:?} (all waits {waits:?})",
            n + 1
        );
    }
}

/// Red now: as above.
///
/// For 20 seconds `/oom` is sent as fast as it is answered (a `500` or a
/// `503`); beside it a healthy Application is asked every 100 ms. At most 8
/// processes are started, and every request to the healthy one is answered
/// `200` within 2 seconds.
#[test]
fn an_application_whose_every_request_ends_its_process_starts_at_most_8_in_20_seconds() {
    let _lock = locked();
    let vm = start();
    warm(&vm);
    let done = AtomicBool::new(false);

    let (storm, healthy) = std::thread::scope(|scope| {
        let storm = scope.spawn(|| {
            let (mut fell, mut refused, mut other) = (0u32, 0u32, Vec::new());
            let until = Instant::now() + Duration::from_secs(20);
            while Instant::now() < until {
                let r = vm
                    .request(APP, "/oom")
                    .as_user(&alice())
                    .timeout(Duration::from_secs(30))
                    .try_send();
                match r {
                    Ok(r) if r.status == 500 => fell += 1,
                    Ok(r) if r.status == 503 => refused += 1,
                    Ok(r) => other.push(r.status.to_string()),
                    Err(e) => other.push(format!("no answer: {e}")),
                }
            }
            done.store(true, Ordering::SeqCst);
            (fell, refused, other)
        });
        let healthy = scope.spawn(|| {
            let mut answers: Vec<(u16, Duration)> = Vec::new();
            let mut failed: Vec<String> = Vec::new();
            while !done.load(Ordering::SeqCst) {
                let began = Instant::now();
                let r = vm
                    .request(HEALTHY, "/hello")
                    .as_user(&User::new("bob"))
                    .timeout(Duration::from_secs(10))
                    .try_send();
                match r {
                    Ok(r) => answers.push((r.status, began.elapsed())),
                    Err(e) => failed.push(e),
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            (answers, failed)
        });
        (
            storm.join().expect("a thread"),
            healthy.join().expect("a thread"),
        )
    });

    let (fell, refused, other) = storm;
    assert!(
        other.is_empty(),
        "expected only `500` and `503` for /oom, also got {other:?}"
    );
    assert!(
        fell >= 3,
        "the harness's own check: the storm made only {fell} processes fall"
    );
    let started = processes_started(&vm, APP).len();
    assert!(
        started <= 8,
        "expected at most 8 processes started in 20 seconds ({fell} requests fell, {refused} were refused `503`), {started} were started"
    );
    let (answers, failed) = healthy;
    assert!(
        failed.is_empty(),
        "expected every request to the healthy Application to be answered, got {failed:?}"
    );
    assert!(!answers.is_empty());
    let slow: Vec<&(u16, Duration)> = answers
        .iter()
        .filter(|(status, took)| *status != 200 || *took > Duration::from_secs(2))
        .collect();
    assert!(
        slow.is_empty(),
        "expected every request to the healthy Application beside the storm to be answered `200` within 2 s, these were not: {slow:?}"
    );
}

/// Red now: as above.
///
/// **Takes over a minute** (the process lives 60 seconds; about 75 s in all).
/// A process that lived 60 seconds and then falls is started again by the
/// next request with no `503`; and the count has ended: an early fall after
/// it waits 250 ms again, not the 500 ms a second early fall in a row would.
#[test]
fn a_process_that_lived_60_seconds_is_started_again_with_no_wait() {
    let _lock = locked();
    let vm = start();
    warm(&vm);

    // An early fall first, so that there is a count to end.
    fall(&vm);
    probe_until_served(&vm, Duration::from_secs(40));
    let lived_from = Instant::now();

    // It lives 60 seconds (and a margin), asked now and then so that it does
    // not stop as idle. (Idle is 2 minutes.)
    while lived_from.elapsed() < Duration::from_secs(62) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let ((), stamps) = with_stamps(&vm, APP, || {
        fall(&vm);
        // At once: no `503`, a new process.
        let next = vm.request(APP, "/plain").as_user(&alice()).send();
        assert_eq!(
            next.status,
            200,
            "expected the request after a fall of a process that lived 60 seconds to be answered with no wait, got\n{}",
            next.describe()
        );
        // The count ended: this early fall waits 250 ms, not 500.
        fall(&vm);
        probe_until_served(&vm, Duration::from_secs(40));
    });
    let waits = waits_of(&stamps);
    assert_eq!(
        waits.len(),
        2,
        "expected two falls each followed by a start, saw {stamps:?}"
    );
    assert!(
        waits[0] < Duration::from_millis(250),
        "expected no wait after the fall of a process that lived 60 seconds, the next start came {:?} after it",
        waits[0]
    );
    assert!(
        waits[1] < Duration::from_millis(480),
        "expected an early fall after the count ended to wait 250 ms (not the 500 ms of a second early fall in a row), it waited {:?}",
        waits[1]
    );
    assert!(
        waits[1] >= Duration::from_millis(190),
        "expected the wait to be about 250 ms, it was {:?}",
        waits[1]
    );
    assert_eq!(engine::ended_of(&vm, APP).len(), 3);
}
