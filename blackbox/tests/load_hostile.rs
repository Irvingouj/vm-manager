//! A hostile bundle gains nothing by the load (CONTRACT.md, "A Version is
//! made only of a bundle that loads": "A hostile bundle gains nothing by the
//! load"; "The load has the limits a request has").
//!
//! One program of this file at a time, each ended by the rig at 768 MiB.
//! The load's heap is 64 MiB; the bundle that allocates keeps 80 MiB, just
//! past it. Worst case while red: every bundle is a Version at once (`201`)
//! and nothing is loaded, so nothing is allocated; were the load run with no
//! heap limit, the program would hold about 80 MiB more per load.

use std::thread;
use std::time::Duration;

use blackbox::api::assert_api_error;
use blackbox::load::assert_refused;
use blackbox::memory_cap::locked;
use blackbox::natives::alive;
use blackbox::people::{alice, bob};
use blackbox::{Response, Vm, VmOptions};

const OTHER: &str = "payroll";

/// The time a request to the other Application is given.
const OTHER_TIME: Duration = Duration::from_secs(15);

fn start() -> Vm {
    Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application(OTHER, "honest.js")
            .memory_cap_mib(768),
    )
}

/// Ten arrays of 2^20 numbers, 8 MiB each, all kept: 80 MiB, just past the
/// load's 64 MiB of heap.
const ALLOCATES_PAST_THE_HEAP: &str = "const kept = [];\nfor (let i = 0; i < 10; i++) kept.push(new Array(1 << 20).fill(i + 0.5));\nglobalThis.default = { fetch() { return new Response(String(kept.length)); } };\n";

fn other_is_served(vm: &Vm, context: &str) {
    let answer = vm
        .request(OTHER, "/")
        .as_user(&bob())
        .timeout(OTHER_TIME)
        .send();
    assert_eq!(answer.status, 200, "{context}: {}", answer.describe());
}

/// Sends `bundle` as a Version of a new Application `name` of alice's, on a
/// thread, while another Application is asked; then asks it again.
fn send_beside_the_other(vm: &Vm, name: &str, bundle: &str) -> Response {
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_application(name).expect_status(201);
    thread::scope(|scope| {
        let sent = scope.spawn(|| api.send_bundle_verified(name, bundle));
        thread::sleep(Duration::from_millis(200));
        other_is_served(vm, "while the load runs");
        let sent = sent.join().unwrap();
        other_is_served(vm, "after the load");
        assert!(alive(vm.pid()), "the program is alive");
        sent
    })
}

/// Red now: `201`.
#[test]
fn a_top_level_that_allocates_past_the_heap_is_load_not_finished_and_the_program_serves() {
    let _lock = locked();
    let vm = start();
    let sent = send_beside_the_other(&vm, "hoarder", ALLOCATES_PAST_THE_HEAP);
    let error = assert_refused(&sent, "load-not-finished");
    assert_eq!(error["limit"], "memory", "{error}");
}

/// Red now: `201`.
#[test]
fn endless_recursion_at_the_top_level_is_refused_and_the_program_serves() {
    let _lock = locked();
    let vm = start();
    let bundle = "function deeper(n) { return deeper(n + 1) + 1; }\ndeeper(0);\nglobalThis.default = { fetch() { return new Response(\"never\"); } };\n";
    let sent = send_beside_the_other(&vm, "recursive", bundle);
    let reason = sent.json()["error"]["reason"].as_str().map(str::to_owned);
    match reason.as_deref() {
        Some("load-threw") => drop(assert_refused(&sent, "load-threw")),
        Some("load-not-finished") => drop(assert_refused(&sent, "load-not-finished")),
        _ => panic!(
            "expected `load-threw` or `load-not-finished`, got\n{}",
            sent.describe()
        ),
    }
}

/// Red now: nine `201`s.
#[test]
fn nine_loads_that_never_end_at_once_are_all_answered_and_none_is_a_version() {
    let _lock = locked();
    let vm = start();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let names: Vec<String> = (0..9).map(|i| format!("spinner-{i}")).collect();
    for name in &names {
        api.create_application(name).expect_status(201);
    }
    let answers: Vec<Response> = thread::scope(|scope| {
        let sent: Vec<_> = names
            .iter()
            .map(|name| {
                let api = &api;
                scope.spawn(move || api.send_bundle_verified(name, "for (;;) {}\n"))
            })
            .collect();
        sent.into_iter().map(|s| s.join().unwrap()).collect()
    });
    for answer in &answers {
        match answer.status {
            422 => drop(assert_refused(answer, "load-not-finished")),
            503 => assert_api_error(answer, 503, "unavailable"),
            _ => panic!("expected `422` or `503`, got\n{}", answer.describe()),
        }
    }
    for name in &names {
        assert!(api.versions(name).is_empty(), "{name} has no Version");
    }
    assert!(alive(vm.pid()), "the program is alive");
    other_is_served(&vm, "after the nine loads");
}
