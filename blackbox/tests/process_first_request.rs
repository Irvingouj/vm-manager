//! The first request to an Application whose engine process is not running
//! (CONTRACT.md, "Each Application's code runs in a process of its own": "The
//! engine process", "Started when first asked for"; "What the boundary does
//! not change for a request", "Waiting for the engine process is inside the
//! request's time limit"; ticket #100, stage 2).
//!
//! Nothing here is hostile: `/wait` waits on a timer and `/never` never
//! answers (it is ended at the request's time limit, which holds nothing but
//! a promise). Worst case while red: none beyond the program the test started
//! and its engine processes, which the rig ends when the program is dropped.
//! One program of this file at a time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Barrier, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use blackbox::engine_process::{
    self as engine, alive, engines, executable_of, parent_of, started_of, wait_for_started,
};
use blackbox::wait::{self, Probe};
use blackbox::{User, Vm, VmOptions};

const APP: &str = "engine";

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
            .memory_cap_mib(768),
    )
}

/// Red now: no `application-process-started` record is ever written, so the
/// poll for it ends with the request answered and no record (it says so and
/// fails the test at once).
///
/// The first request to an Application, whose code waits 3 seconds before it
/// answers (the contract's example is 2; 3 gives the poll room on a loaded
/// machine): while it is in flight, `application-process-started` is in the
/// program's log, and its `process` is a live process, a child of the program
/// running the program's own executable, at the moment the record is read.
#[test]
fn the_record_of_a_start_is_in_the_log_with_a_live_child_before_the_first_request_is_answered() {
    let _lock = locked();
    let vm = start();
    let answered = AtomicBool::new(false);

    std::thread::scope(|scope| {
        let request = scope.spawn(|| {
            let response = vm
                .request(APP, "/wait?ms=3000")
                .as_user(&User::new("alice"))
                .timeout(Duration::from_secs(30))
                .send();
            answered.store(true, Ordering::SeqCst);
            response
        });

        let found = wait::probe(Duration::from_secs(10), Duration::from_millis(20), || {
            // The records first, then whether the request is answered: a
            // record that is there while the request is not answered yet was
            // written before the answer.
            let started = started_of(&vm, APP);
            let was_answered = answered.load(Ordering::SeqCst);
            if let Some(record) = started.first() {
                assert!(
                    !was_answered,
                    "expected `{}` to be in the log before the first request was answered, it was answered first",
                    engine::STARTED
                );
                let pid = u32::try_from(record["process"].as_u64().unwrap_or(0))
                    .expect("`process` is a process id");
                assert!(
                    alive(pid),
                    "expected the `process` of the record ({pid}) to be a live process when the record is read"
                );
                assert_eq!(
                    parent_of(pid),
                    Some(vm.pid()),
                    "expected the process {pid} to be a child of the program when the record is read"
                );
                assert!(
                    executable_of(pid).is_some() && executable_of(pid) == executable_of(vm.pid()),
                    "expected the process {pid} to run the program's own executable"
                );
                assert!(
                    engines(&vm).contains(&pid),
                    "expected {pid} to be one of the program's engine processes, they are {:?}",
                    engines(&vm)
                );
                return Probe::Done(());
            }
            if was_answered {
                vm.fail(&format!(
                    "expected a `{}` record while the first request was in flight, the request was answered and there is none",
                    engine::STARTED
                ));
            }
            Probe::Again(())
        });
        assert!(
            found.is_ok(),
            "expected a `{}` record within 10 seconds",
            engine::STARTED
        );

        request.join().expect("a request thread").expect_status(200);
    });
    assert_eq!(started_of(&vm, APP).len(), 1);
}

/// Red now: the request that is not the first is ended at its limit as is the
/// first, today (there is no process to wait for), so the comparison holds;
/// what turns it red is the control after the first request, which waits for
/// the `application-process-started` record: no process was started for it.
///
/// A request that never answers is ended at the program's time limit, 30
/// seconds, counted from when it was sent, whether it had to wait for its
/// process to start or not. The first request (no process running) and a later
/// one (the process running) are sent the same way and the moments they are
/// answered at are compared: the first must not be later than the second by
/// more than 250 ms.
///
/// The tolerance: both are ended by a timer of the program's, so what is left
/// between them on one machine is scheduling, a few tens of milliseconds; a
/// program that began counting only once its process was up would be late by
/// the time of the start (a first request is promised within 2 seconds, and a
/// start is measured in ADR 0024 "Measured": at least some hundred
/// milliseconds on a debug build). A start faster than 250 ms is not told
/// apart from noise by this test; a test of that wrong program could not be
/// written from outside with a smaller tolerance and a fixture that is not
/// slower to be given.
#[test]
fn a_first_request_is_ended_at_its_time_limit_no_later_than_one_to_a_running_process() {
    let _lock = locked();
    let vm = start();
    let send = |who: &str| {
        let began = Instant::now();
        let response = vm
            .request(APP, "/never")
            .as_user(&User::new(who))
            .timeout(Duration::from_secs(90))
            .send();
        (response, began.elapsed())
    };

    let (first, first_took) = send("alice");
    // The control: the first request did make the program start a process.
    let started = wait_for_started(&vm, APP, 1);
    assert_eq!(
        started.len(),
        1,
        "expected the first request to have started one process, got {started:?}"
    );
    let (second, second_took) = send("bob");

    for (name, response, took) in [
        ("first", &first, first_took),
        ("second", &second, second_took),
    ] {
        assert_eq!(
            response.status,
            500,
            "expected the {name} request that never answers to be ended at the time limit with the fixed `500`, got\n{}",
            response.describe()
        );
        assert!(
            took >= Duration::from_secs(29) && took <= Duration::from_secs(36),
            "expected the {name} request to be ended at the time limit of 30 seconds (between 29 and 36 measured), it took {took:?}"
        );
    }
    assert!(
        first_took <= second_took + Duration::from_millis(250),
        "expected the first request, which waited for its process to start, to be ended no later than the one to the running process (the wait is inside the time limit, not on top of it): first {first_took:?}, second {second_took:?}"
    );
}

/// The fixture's body for `/plain`: `{ plain: true, held: <marker length> }`.
const PLAIN_BODY_HELD: u64 = 33;

/// `count` Applications, all from the plain fixture, named `first-0` ...
fn names(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("first-{i}")).collect()
}

fn start_many(names: &[String], cap_mib: u64) -> Vm {
    let options = names.iter().fold(
        VmOptions::new().stand_in_sign_in().memory_cap_mib(cap_mib),
        |options, name| options.application(name, "engine-process.js"),
    );
    Vm::start(&options)
}

/// What is wrong with the first exchange with each fresh process, as text for
/// the failure message; empty when nothing is. `answers` is each
/// Application's name with the response to its first request.
fn problems(vm: &Vm, answers: &[(String, blackbox::Response)]) -> Vec<String> {
    let mut found = Vec::new();
    for (name, response) in answers {
        let right = response.status == 200
            && response.json()["plain"] == true
            && response.json()["held"] == PLAIN_BODY_HELD;
        if !right {
            found.push(format!(
                "{name}: status {}, body starts {:?}",
                response.status,
                response.text().chars().take(100).collect::<String>()
            ));
        }
    }
    let records = vm.records();
    let said = |r: &serde_json::Value, event: &str| r["event"] == event;
    for r in &records {
        if said(r, "engine-failed") {
            found.push(format!("record engine-failed: {r}"));
        }
        if said(r, "application-process-not-started") {
            found.push(format!("record application-process-not-started: {r}"));
        }
        if said(r, engine::ENDED) && r["reason"] == "fault" {
            found.push(format!("record {} with reason fault: {r}", engine::ENDED));
        }
    }
    found
}

fn started_count(vm: &Vm) -> usize {
    vm.records()
        .iter()
        .filter(|r| r["event"] == engine::STARTED)
        .count()
}

/// Red now: sometimes. In capped runs of `process_natives_uncatchable` the
/// first request to a fresh process was answered `500` at 2 of 11 starts
/// (`engine-failed` with no reason, then `application-process-ended` with
/// reason `fault`, signal 9, requests 0); this test makes 48 such first
/// requests in one program, so it is red with high probability while the
/// fault is there.
///
/// 48 Applications: well past the 11 starts of the failing run, under the
/// limit of 64 processes (no `room` end can happen), and sequential so it is
/// the first exchange that is tested and not load. Worst case while red:
/// 48 idle engine processes of about 60 MiB each, about 3 GiB, under the
/// cap of 4096 MiB set here; the rig ends the program and its engine
/// processes when the test ends or the cap is passed.
#[test]
fn the_first_request_to_each_of_48_fresh_applications_is_answered_and_no_start_fails() {
    let _lock = locked();
    let names = names(48);
    let vm = start_many(&names, 4096);
    let mut answers = Vec::new();
    for name in &names {
        let response = vm
            .request(name, "/plain")
            .as_user(&User::new("alice"))
            .timeout(Duration::from_secs(30))
            .send();
        answers.push((name.clone(), response));
    }
    let mut found = problems(&vm, &answers);
    let started = started_count(&vm);
    if started != names.len() {
        found.push(format!(
            "expected exactly {} `{}` records, found {started}",
            names.len(),
            engine::STARTED
        ));
    }
    assert!(
        found.is_empty(),
        "expected every first request to a fresh process to be answered 200 with the fixture's body and no failed start in the log, found:\n{}",
        found.join("\n")
    );
}

/// Red now: sometimes (see the test above for the numbers). The first
/// requests to 12 Applications are sent at the same moment from 12 threads
/// (a `Barrier`): 12, not more, because the development machine has 12 cores
/// and this is about a start racing other starts, not saturation. Worst case
/// while red: 12 idle engine processes of about 60 MiB each, about 720 MiB,
/// under the cap of 2048 MiB set here; the rig ends the program and its
/// engine processes when the test ends.
#[test]
fn the_first_requests_to_12_fresh_applications_sent_at_once_are_all_answered_and_no_start_fails() {
    let _lock = locked();
    let names = names(12);
    let vm = start_many(&names, 2048);
    let barrier = Barrier::new(names.len());
    let answers: Vec<(String, blackbox::Response)> = std::thread::scope(|scope| {
        let handles: Vec<_> = names
            .iter()
            .map(|name| {
                let (vm, barrier) = (&vm, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let response = vm
                        .request(name, "/plain")
                        .as_user(&User::new("alice"))
                        .timeout(Duration::from_secs(30))
                        .send();
                    (name.clone(), response)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a request thread"))
            .collect()
    });
    let mut found = problems(&vm, &answers);
    let started = started_count(&vm);
    if started != names.len() {
        found.push(format!(
            "expected exactly {} `{}` records, found {started}",
            names.len(),
            engine::STARTED
        ));
    }
    assert!(
        found.is_empty(),
        "expected every first request, sent at the same moment, to be answered 200 with the fixture's body and no failed start in the log, found:\n{}",
        found.join("\n")
    );
}
