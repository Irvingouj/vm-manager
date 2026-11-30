//! What the program holds for host calls (CONTRACT.md, "A host call's
//! arguments are bounded": "Memory"), as its resident memory (`VmRSS`,
//! sampled every 20 ms while the requests run) rises over what it was
//! after a first small request.
//!
//! - what the host keeps for a request's calls is what is counted, not a
//!   multiple of it (one string of 1 MiB given to four hundred calls that
//!   wait: at most 128 MiB, where before the ticket more than 1 GiB);
//! - a call too large is not copied (calls of 20 MiB as fast as the code
//!   can make them, in several requests at once: nothing beyond what the
//!   Applications' own memory is allowed, 64 MiB for each request in
//!   flight, and a margin of 128 MiB for the program's own buffers);
//! - many small values are not a way round (two million `0`s the same).
//!
//! The own database's pool holds a few connections and a call waits for one
//! at most 5 seconds, so what waits is held for 5 seconds or the sleep.

use blackbox::User;
use blackbox::body::memory_of;
use blackbox::host_call::{
    Calls, MIB, assert_limit, call, quick, short, sleeper, times, unmeasured,
};
use blackbox::storage::sampled;
use serde_json::{Value, json};

/// The margin over what the Applications' own memory may hold.
const MARGIN: u64 = 128 * MIB as u64;

/// What the program's memory rose by while `work` ran, in bytes, over its
/// size when `work` began.
fn rise<T>(h: &Calls, work: impl FnOnce() -> T) -> (T, u64) {
    let pid = h.own.vm.pid();
    let before = memory_of(pid, "VmRSS");
    let (outcome, peak) = sampled(pid, work);
    (outcome, peak.saturating_sub(before))
}

/// Once small first, so that what the program allocates the first time is
/// in the baseline.
fn warm(h: &Calls) {
    h.post(
        "/hold",
        &json!({ "held": [times(sleeper(1, 4096), 4)], "awaitHeld": true }),
    );
}

/// `requests` requests at once of this body, each as a User of its own.
/// Returns each response's status and JSON (null when it is none).
fn together(h: &Calls, requests: usize, body: &Value) -> Vec<(u16, Value)> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..requests)
            .map(|i| {
                scope.spawn(move || {
                    let user = User::new(&format!("hostile-{i}"));
                    let response = h.send(&user, "/hold", body);
                    (
                        response.status,
                        serde_json::from_str(&response.text()).unwrap_or(Value::Null),
                    )
                })
            })
            .collect();
        handles.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

/// One request giving one string of 1 MiB to `calls` calls that wait.
fn one_string_to(calls: usize) {
    let h = Calls::start();
    warm(&h);
    let (body, rose) = rise(&h, || {
        h.post(
            "/hold",
            &json!({
                // A query that sleeps, its parameter the same string of 1 MiB
                // (the call's whole arguments are 1 MiB).
                "held": [times(unmeasured(sleeper(6, MIB)), calls)],
                "settleMs": 2500,
                "awaitHeld": false,
            }),
        )
        .1
    });
    eprintln!(
        "MEASURED one string of 1 MiB, {calls} calls: rose {} MiB",
        rose / MIB as u64
    );
    let now = h.results(&body, "heldNow");
    let limited = now
        .iter()
        .filter(|r| r["answer"]["error"]["limit"] == "arguments")
        .count();
    assert_eq!(
        limited,
        calls - 16,
        "expected {calls} calls of 1 MiB to have 16 of them under way (16 MiB) and the other {} answered `limit` `arguments`, {limited} were; the first answered was {}",
        calls - 16,
        now.iter()
            .find(|r| !r.is_null())
            .map_or(String::from("none"), short)
    );
    for r in now.iter().filter(|r| !r.is_null()) {
        assert_limit(
            r,
            "arguments",
            "a call that was answered while the others waited",
        );
    }
    assert!(
        rose <= 128 * MIB as u64,
        "expected the program's resident memory to rise by no more than 128 MiB for one request giving one string of 1 MiB to {calls} calls that wait, it rose by {} MiB",
        rose / MIB as u64
    );
}

#[test]
fn one_string_of_1_mib_given_to_400_waiting_calls_is_kept_once_for_those_that_fit() {
    one_string_to(400);
}

#[test]
fn calls_of_20_mib_made_as_fast_as_can_be_in_several_requests_make_the_program_hold_nothing_for_them()
 {
    let h = Calls::start();
    warm(&h);
    let requests = 4;
    let (answers, rose) = rise(&h, || {
        together(
            &h,
            requests,
            &json!({
                // Each waits (a query that sleeps) with 20 MiB of its own.
                "held": [times(unmeasured(call_20_mib()), 8)],
                "settleMs": 2000,
                "awaitHeld": false,
            }),
        )
    });
    eprintln!(
        "MEASURED 20 MiB calls, {requests} requests x N: rose {} MiB, statuses {:?}",
        rose / MIB as u64,
        answers.iter().map(|a| a.0).collect::<Vec<_>>()
    );
    let allowed = (requests as u64) * 64 * MIB as u64 + MARGIN;
    assert!(
        rose <= allowed,
        "expected the program's memory to rise by no more than {} MiB ({requests} requests in flight at 64 MiB of Application heap each, and a margin of 128 MiB) for calls of 20 MiB it refuses, it rose by {} MiB",
        allowed / MIB as u64,
        rose / MIB as u64
    );
    // The program is still there and serves.
    let (_, results) = h.seq(&[call("whoami", json!({ "undefined": true }))]);
    assert!(
        results[0]["answer"]["ok"].is_object(),
        "{}",
        short(&results[0])
    );
}

/// A query that sleeps whose parameter makes its arguments 20 MiB.
fn call_20_mib() -> Value {
    sleeper(6, 20 * MIB)
}

#[test]
fn calls_of_two_million_zeros_made_as_fast_as_can_be_in_several_requests_make_the_program_hold_nothing_for_them()
 {
    let h = Calls::start();
    warm(&h);
    let requests = 4;
    let zeros = json!({ "sleepZeros": 2_000_000, "seconds": 6 });
    let (answers, rose) = rise(&h, || {
        together(
            &h,
            requests,
            &json!({
                "held": [times(unmeasured(call("query", zeros)), 2)],
                "settleMs": 2000,
                "awaitHeld": false,
            }),
        )
    });
    eprintln!(
        "MEASURED two million zeros, {requests} requests x N: rose {} MiB, statuses {:?}",
        rose / MIB as u64,
        answers.iter().map(|a| a.0).collect::<Vec<_>>()
    );
    for (status, body) in &answers {
        if *status == 200 {
            for r in h.results(body, "heldNow").iter().filter(|r| !r.is_null()) {
                assert_limit(r, "arguments", "a call of two million `0`s as parameters");
            }
        }
    }
    let allowed = (requests as u64) * 64 * MIB as u64 + MARGIN;
    assert!(
        rose <= allowed,
        "expected the program's memory to rise by no more than {} MiB for calls of two million `0`s it refuses without building them, it rose by {} MiB",
        allowed / MIB as u64,
        rose / MIB as u64
    );
}

#[test]
fn the_runtimes_own_binding_call_with_arguments_past_the_bound_ends_nothing_and_holds_nothing() {
    // `__nativeBindingInvoke(binding, operation, args, resolve, reject)`
    // called past the raw interface, a hundred times with arguments of
    // 8 MiB and a byte, under the binding of the raw interface and under
    // a name made up. The contract promises only: the request goes on
    // (it is answered), nothing runs (no Operation log entry), and the
    // program holds nothing for them. What each call answers is shown in
    // the failure message and not asserted.
    let h = Calls::start();
    warm(&h);
    for binding in ["VM", "NOSUCH"] {
        let before_log = h.log_len();
        let (answer, rose) = rise(&h, || {
            h.post(
                "/native",
                &json!({ "binding": binding, "count": 100, "bytes": 8 * MIB + 1 }),
            )
        });
        let (response, body) = answer;
        eprintln!(
            "MEASURED native binding {binding}: rose {} MiB, answers {}",
            rose / MIB as u64,
            short(&body["distinct"])
        );
        assert_eq!(
            body["count"],
            json!(100),
            "{binding}: expected the request to go on through all its hundred calls and answer, got {}",
            short(&body)
        );
        assert_eq!(
            h.log_len(),
            before_log,
            "{binding}: expected no Operation log entry"
        );
        assert!(
            h.own.entries_of(&response).is_empty(),
            "{binding}: expected nothing to have run"
        );
        assert!(
            rose <= 128 * MIB as u64,
            "{binding}: expected the program's memory to rise by no more than 128 MiB for a hundred calls of 8 MiB and a byte (what they answered: {}), it rose by {} MiB",
            short(&body["distinct"]),
            rose / MIB as u64
        );
        // The program serves on.
        let (_, results) = h.seq(&[call("whoami", json!({ "undefined": true }))]);
        assert!(
            results[0]["answer"]["ok"].is_object(),
            "{}",
            short(&results[0])
        );
    }
}

/// Red now: not known; expected to pass if the program only counts the
/// arguments it refuses and to fail if it builds a copy of them (CONTRACT.md,
/// "What the boundary does not change for a request": "A call the program
/// refuses for its size crosses as a size only ... the arguments of a call it
/// refuses never enter the program"). The test pins the promise either way.
///
/// The measured process is the program's own (`vibe serve`, `h.own.vm.pid()`),
/// not an engine process. The bound that applies to one call is the call's
/// 8 MiB (`CALL_BOUND`); the program's own 256 MiB is of calls held at once,
/// which no call refused at 8 MiB ever counts towards, and an Application's
/// 64 MiB heap cannot build one call past 256 MiB, so a call "just past the
/// bound" is the one that can be made: three calls in turn, each of 40 MiB of
/// arguments (five times the bound, under the heap), each refused as `limit`
/// `arguments`. The program's peak resident memory, sampled every 20 ms, must
/// rise by less than a quarter of 40 MiB (10 MiB) over what it was after a
/// first small request.
///
/// Worst case while red: the program holds the arguments of one call at a
/// time, 40 MiB, perhaps twice (a copy), for the length of that call, and the
/// engine process holds its own 40 MiB string: well under the cap of 1024 MiB
/// set here. One program, one request.
#[test]
fn a_call_refused_for_its_size_does_not_make_the_programs_own_process_grow_by_its_arguments() {
    const ARGUMENTS: usize = 40 * MIB;
    let h = Calls::start_capped(1024);
    warm(&h);
    let ((response, results), rose) = rise(&h, || {
        h.seq(&[
            unmeasured(quick(ARGUMENTS)),
            unmeasured(quick(ARGUMENTS)),
            unmeasured(quick(ARGUMENTS)),
        ])
    });
    eprintln!(
        "MEASURED three refused calls of 40 MiB: rose {} MiB",
        rose / MIB as u64
    );
    response.expect_status(200);
    assert_eq!(
        results.len(),
        3,
        "expected three answers, got {}",
        results.len()
    );
    for r in &results {
        assert_limit(r, "arguments", "a call of 40 MiB of arguments");
    }
    assert!(
        rose < (ARGUMENTS / 4) as u64,
        "expected the program's own process to grow by less than a quarter of the arguments' size ({} MiB) for calls it refuses for their size, its peak rose by {} MiB",
        ARGUMENTS / 4 / MIB,
        rose / MIB as u64
    );
}
