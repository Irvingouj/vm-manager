//! What it costs (CONTRACT.md, "Each Application's code runs in a process of
//! its own: What it costs"; ticket #100, stage 2): the first request to an
//! Application whose process is not running is answered within 2 seconds,
//! and an engine process that has answered one request and has none in flight
//! holds at most 128 MiB.
//!
//! Compare cold starts with repeated requests to one warm Application.
//! The warm samples are descriptive. Only cold requests have a time limit
//! in this contract. Nothing here is hostile. One program at a time.

use std::time::{Duration, Instant};

use blackbox::engine_process::{engine_of, resident_bytes, wait_for_started};
use blackbox::memory_cap::locked;
use blackbox::people::alice;
use blackbox::{Vm, VmOptions};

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
            .as_user(&alice())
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
    println!("cold /plain {took:?}");
    let slow: Vec<_> = took
        .iter()
        .filter(|(_, t)| *t > Duration::from_secs(2))
        .collect();
    assert!(
        slow.is_empty(),
        "expected the first request to each fresh Application to be answered within 2 seconds, these were not (all: {took:?}): {slow:?}"
    );

    // Nearest ranks for 101 sequential requests to the same engine.
    let mut warm = [Duration::ZERO; 101];
    for sample in &mut warm {
        let began = Instant::now();
        let answered = vm
            .request("cost-a", "/plain")
            .as_user(&alice())
            .timeout(Duration::from_secs(30))
            .send();
        *sample = began.elapsed();
        answered.expect_status(200);
    }
    warm.sort_unstable();
    println!("warm /plain n=101 median={:?} p95={:?}", warm[50], warm[95]);
}

#[test]
fn an_engine_process_that_answered_one_request_and_has_none_in_flight_holds_at_most_128_mib() {
    let _lock = locked();
    let vm = start(&["cost-a"]);
    vm.request("cost-a", "/plain")
        .as_user(&alice())
        .send()
        .expect_status(200);
    let pid = engine_of(&vm, "cost-a");
    // A second after the answer: a pause, not a wait for anything.
    std::thread::sleep(Duration::from_secs(1));
    let held = resident_bytes(pid).expect("the engine process's memory can be read");
    println!("idle engine resident plus swap bytes={held}");
    assert!(
        held <= 128 * 1024 * 1024,
        "expected an engine process with one answered request and none in flight to hold at most 128 MiB (resident and swap), it holds {} MiB",
        held / (1024 * 1024)
    );
}
