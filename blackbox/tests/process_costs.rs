//! What it costs (CONTRACT.md, "Each Application's code runs in a process of
//! its own: What it costs"; ticket #100, stage 2): the first request to an
//! Application whose process is not running is answered within 2 seconds,
//! and an engine process that has answered one request and has none in flight
//! holds at most 128 MiB.
//!
//! Only the fresh Application is timed: a request after an early fall waits
//! the wait of "An Application that falls again and again", which is not the
//! cost of a start. Nothing here is hostile. One program of this file at a
//! time. Red now: the time passes today (the code runs in the program), and
//! each test fails at the wait for the Application's
//! `application-process-started` record, which nothing writes yet. Each takes
//! a few seconds when green.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use blackbox::engine_process::{engine_of, resident_bytes, wait_for_started};
use blackbox::{User, Vm, VmOptions};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn locked() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn start(names: &[&str]) -> Vm {
    let options = names.iter().fold(
        VmOptions::new().stand_in_sign_in().memory_cap_mib(768),
        |options, name| options.application(name, "engine-process.js"),
    );
    Vm::start(&options)
}

#[test]
fn the_first_request_to_an_application_whose_process_is_not_running_is_answered_within_2_seconds() {
    let _lock = locked();
    let names = ["cost-a", "cost-b", "cost-c"];
    let vm = start(&names);
    let mut took = Vec::new();
    for name in names {
        let began = Instant::now();
        let answered = vm
            .request(name, "/plain")
            .as_user(&User::new("alice"))
            .timeout(Duration::from_secs(30))
            .send();
        took.push((name, began.elapsed()));
        answered.expect_status(200);
        assert_eq!(
            wait_for_started(&vm, name, 1).len(),
            1,
            "expected the first request to {name:?} to start its engine process"
        );
    }
    let slow: Vec<_> = took
        .iter()
        .filter(|(_, t)| *t > Duration::from_secs(2))
        .collect();
    assert!(
        slow.is_empty(),
        "expected the first request to each fresh Application to be answered within 2 seconds, these were not (all: {took:?}): {slow:?}"
    );
}

#[test]
fn an_engine_process_that_answered_one_request_and_has_none_in_flight_holds_at_most_128_mib() {
    let _lock = locked();
    let vm = start(&["cost-a"]);
    vm.request("cost-a", "/plain")
        .as_user(&User::new("alice"))
        .send()
        .expect_status(200);
    let pid = engine_of(&vm, "cost-a");
    // A second after the answer, in poll steps.
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    let held = resident_bytes(pid).expect("the engine process's memory can be read");
    assert!(
        held <= 128 * 1024 * 1024,
        "expected an engine process with one answered request and none in flight to hold at most 128 MiB (resident and swap), it holds {} MiB",
        held / (1024 * 1024)
    );
}
