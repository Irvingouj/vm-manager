//! The memory limit of an engine process (CONTRACT.md, "Each Application's
//! code runs in a process of its own: The memory limit"; ticket #100, stage
//! 2).
//!
//! Hostile: `/wasm` makes and touches `WebAssembly.Memory` (64 MiB each) for
//! ever, which the engine does not count. Only the engine process's limit
//! (2 GiB of resident memory and swap) ends it: the request is answered the
//! fixed `500` with `reason` `memory`; sampled every 50 ms, the program and
//! its engine processes together never hold more than the program's memory
//! before plus 2 GiB plus 256 MiB, and the program's own grows by no more
//! than 256 MiB; the program serves on.
//!
//! The limit is the process's, not a request's, and what an engine process
//! takes at once (as many engine threads as the machine has cores, at least 2
//! and at most 8, each running 32 requests) is far within it: the second test
//! sends 32 times the cores (clamped 2 to 8) requests at once, each waiting
//! on a timer for 2 seconds so that all are in flight together, and samples
//! the engine process's memory while they are.
//!
//! Every program of this file is ended by the rig at 3,072 MiB (the bound is
//! 2 GiB of the engine process and 256 MiB of the program's own), one program
//! at a time. Worst case while red: **no hostile request is sent**, because
//! the test first waits for the engine process's `application-process-started`
//! record, which does not come while it is not built; if it came with the
//! limit missing, `/wasm` would fill the engine process to the rig's cap of
//! 3,072 MiB and be ended there.

use std::time::Duration;

use blackbox::engine_process::{
    self as engine, alive, ended_of, engine_of, processes_started, resident_bytes, sampled,
    serves_again_problem, wait_for_ended,
};
use blackbox::memory_cap::locked;
use blackbox::people::{alice, mallory};
use blackbox::{User, Vm, VmOptions};

const APP: &str = "engine";
const OTHER: &str = "payroll";

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// The engine process's limit, and what the contract lets the process and
/// those it started hold together.
const HELD_AT_MOST: u64 = 2 * GIB + 256 * MIB;

/// 32 requests for each of the machine's cores, cores taken as at least 2 and
/// at most 8.
fn at_once() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
    32 * cores.clamp(2, 8)
}

fn start() -> Vm {
    Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application(APP, "engine-process.js")
            .application(OTHER, "honest.js")
            .memory_cap_mib(3072),
    )
}

/// Red now: no engine process, so the wait for its `application-process-started`
/// record fails before `/wasm` is sent.
#[test]
fn code_that_fills_webassembly_memory_without_end_is_ended_at_the_limit_of_its_engine_process() {
    let _lock = locked();
    let vm = start();
    let alice = alice();
    vm.request(APP, "/plain")
        .as_user(&alice)
        .send()
        .expect_status(200);
    let process = engine_of(&vm, APP);
    let program = vm.pid();
    let program_before = resident_bytes(program).expect("the program's memory can be read");

    let (answered, held) = sampled(program, || {
        vm.request(APP, "/wasm")
            .as_user(&mallory())
            .timeout(Duration::from_secs(60))
            .try_send()
    });
    let response = answered.unwrap_or_else(|e| {
        panic!("expected /wasm to be ended with the fixed `500`, got no answer: {e}")
    });
    assert_eq!(
        response.status,
        500,
        "expected /wasm to be ended with the fixed `500`, got\n{}",
        response.describe()
    );
    // "Limits per request: Memory that stays the engine process's": each
    // request under way is answered the fixed `500` with `x-vm-limit:
    // memory`. Passes now; pins the promise: (run 2026-12-04, r7).
    assert_eq!(
        response.header("x-vm-limit"),
        Some("memory"),
        "expected /wasm's `500` to say `x-vm-limit: memory`, got\n{}",
        response.describe()
    );

    let ended = wait_for_ended(&vm, APP, 1, Duration::from_secs(10));
    let record = &ended[0];
    assert_eq!(
        record["process"].as_u64(),
        Some(u64::from(process)),
        "process in {record}"
    );
    assert_eq!(record["reason"], "memory", "reason in {record}");
    assert_eq!(record["requests"].as_u64(), Some(1), "requests in {record}");
    let records = vm.records_of(&response);
    assert!(
        records.uncaught().iter().any(|r| r["error"]
            .to_string()
            .contains("the Application's process ended: out of memory")),
        "expected the program's log to say the request's process ended: out of memory, got {:?}",
        records.all
    );

    assert!(
        held.engines_peak <= HELD_AT_MOST,
        "expected the engine process (and any it started) never to hold more than 2 GiB and 256 MiB together, sampled every 50 ms; it held {} MiB",
        held.engines_peak / MIB
    );
    assert!(
        held.total_peak <= program_before + HELD_AT_MOST,
        "expected the program and its engine processes together never to hold more than the program's memory before ({} MiB) plus 2 GiB plus 256 MiB; they held {} MiB",
        program_before / MIB,
        held.total_peak / MIB
    );
    assert!(
        held.program_peak <= program_before + 256 * MIB,
        "expected the program's own memory not to grow by more than 256 MiB; it grew from {} MiB to {} MiB",
        program_before / MIB,
        held.program_peak / MIB
    );

    // The program serves on, and the Application's next request is answered
    // (by another process, after any wait it is told to make).
    assert_eq!(
        vm.pid(),
        program,
        "expected the program to be the same process"
    );
    assert!(alive(program), "expected the program to be there");
    if let Some(problem) = serves_again_problem(&vm, APP, OTHER) {
        panic!("expected the program to serve on after the limit ended the process: {problem}");
    }
    let started = processes_started(&vm, APP);
    assert_eq!(
        started.len(),
        2,
        "expected another process to be started, got {started:?}"
    );
    assert_ne!(started[1], u64::from(process));
}

/// Red now: no engine process, so there is no `application-process-started`
/// record to wait for and the single process is never found.
#[test]
fn what_an_engine_process_takes_at_once_each_doing_little_is_all_answered() {
    let _lock = locked();
    let vm = start();
    vm.request(APP, "/plain")
        .as_user(&alice())
        .send()
        .expect_status(200);
    let process = engine_of(&vm, APP);
    let at_once = at_once();

    let (answers, held): (Vec<_>, _) = engine::sampled(vm.pid(), || {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..at_once)
                .map(|n| {
                    let vm = &vm;
                    scope.spawn(move || {
                        vm.request(APP, "/wait?ms=2000")
                            .as_user(&User::new(&format!("user-{n}")))
                            .timeout(Duration::from_secs(60))
                            .try_send()
                            .map(|r| r.status)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("a request thread"))
                .collect()
        })
    });
    let not_answered: Vec<String> = answers
        .iter()
        .enumerate()
        .filter_map(|(n, a)| match a {
            Ok(200) => None,
            Ok(status) => Some(format!("request {n}: status {status}")),
            Err(e) => Some(format!(
                "request {n}: no answer: {}",
                e.chars().take(100).collect::<String>()
            )),
        })
        .collect();
    assert!(
        not_answered.is_empty(),
        "expected all {at_once} requests at once to be answered `200` (none `503`), these were not:\n{}",
        not_answered.join("\n")
    );
    assert_eq!(
        processes_started(&vm, APP),
        vec![u64::from(process)],
        "expected one engine process to take all {at_once} requests, with none started"
    );
    assert!(
        ended_of(&vm, APP).is_empty(),
        "expected no `{}` record: {at_once} requests each doing little are far within the process's limit",
        engine::ENDED
    );
    assert!(
        held.engines_peak <= 2 * GIB,
        "expected the engine process to hold at most 2 GiB while {at_once} small requests were in flight (sampled every 50 ms), it held {} MiB",
        held.engines_peak / MIB
    );
}

/// Red now: not known; finding 5 of the review of stage 2 says the memory
/// reader assumes 8 MiB of growth a millisecond for a process with up to 8
/// engine threads, so that threads that all touch pages at once could take a
/// process past its limit before it is read. The test passes if the limit
/// holds, and then pins the promise.
///
/// **Hostile**, and the rig is set as for the test above: the program and
/// its engine processes are ended by the rig at 3,072 MiB (`start()` sets
/// `memory_cap_mib(3072)`: the contract's bound is 2 GiB and 256 MiB, 2,304
/// MiB, and the program's own memory is a few hundred MiB, so the rig's cap
/// is about 3 GiB plus what the program needs, well below the run's own
/// scope cap of 6 GiB); one program at a time (`locked()`); the one hostile
/// route is sent only after a plain request has been answered and the
/// engine process has its `application-process-started` record, so that it
/// is sent to a program that has an engine process. Worst case while red:
/// the engine process holds what 8 threads touching 64 MiB memories at once
/// can take before the rig's next look (it looks every 50 ms or less) and
/// the rig ends the program with its engine processes at 3,072 MiB; the
/// hostile requests end with them.
#[test]
fn eight_requests_filling_webassembly_memory_at_once_never_take_the_process_past_its_limit() {
    let _lock = locked();
    let vm = start();
    let alice = alice();
    vm.request(APP, "/plain")
        .as_user(&alice)
        .send()
        .expect_status(200);
    let process = engine_of(&vm, APP);
    let program = vm.pid();
    let program_before = resident_bytes(program).expect("the program's memory can be read");

    let (answers, held): (Vec<_>, _) = sampled(program, || {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|n| {
                    let vm = &vm;
                    scope.spawn(move || {
                        vm.request(APP, "/wasm")
                            .as_user(&User::new(&format!("mallory-{n}")))
                            .timeout(Duration::from_secs(60))
                            .try_send()
                            .map(|r| (r.status, r.header("x-vm-limit").map(str::to_owned)))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("a request thread"))
                .collect()
        })
    });
    let wrong: Vec<String> = answers
        .iter()
        .enumerate()
        .filter_map(|(n, a)| match a {
            Ok((500, Some(limit))) if limit == "memory" => None,
            Ok((status, limit)) => Some(format!(
                "request {n}: status {status}, x-vm-limit {limit:?}"
            )),
            Err(e) => Some(format!(
                "request {n}: no answer: {}",
                e.chars().take(100).collect::<String>()
            )),
        })
        .collect();
    // "Limits per request: Memory that stays the engine process's": every
    // request under way in the process is answered the fixed `500` with
    // `x-vm-limit: memory`. Passes now; pins the promise: (run 2026-12-04,
    // r7).
    assert!(
        wrong.is_empty(),
        "expected each of the 8 requests at once to /wasm to be answered the fixed `500` with `x-vm-limit: memory`, these were not:\n{}",
        wrong.join("\n")
    );

    let ended = wait_for_ended(&vm, APP, 1, Duration::from_secs(10));
    let record = &ended[0];
    assert_eq!(
        record["process"].as_u64(),
        Some(u64::from(process)),
        "process in {record}"
    );
    assert_eq!(record["reason"], "memory", "reason in {record}");
    assert!(
        held.engines_peak <= HELD_AT_MOST,
        "expected the engine process (and any it started) never to hold more than 2 GiB and 256 MiB together while 8 requests filled memory at once, sampled every 50 ms; it held {} MiB",
        held.engines_peak / MIB
    );
    assert!(
        held.program_peak <= program_before + 256 * MIB,
        "expected the program's own memory not to grow by more than 256 MiB; it grew from {} MiB to {} MiB",
        program_before / MIB,
        held.program_peak / MIB
    );

    // The program serves on; a plain request, after any wait it is told to
    // make, is answered `200`.
    assert_eq!(vm.pid(), program, "expected the same program process");
    assert!(alive(program), "expected the program to be there");
    if let Some(problem) = serves_again_problem(&vm, APP, OTHER) {
        panic!("expected the program to serve on after the limit ended the process: {problem}");
    }
    // The Application's next request is served in a fresh process. Passes
    // now; pins the promise: (run 2026-12-04, r7).
    let started = processes_started(&vm, APP);
    assert!(
        started
            .last()
            .is_some_and(|last| *last != u64::from(process)),
        "expected a fresh process to serve the next request, got {started:?}"
    );
}
