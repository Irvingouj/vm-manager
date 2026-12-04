//! What a request and the program hold at once of host calls not yet
//! answered (CONTRACT.md, "A host call's arguments are bounded": "The
//! bounds"): 16 MiB and 1,024 calls for one request, 256 MiB for the
//! program. A call that would pass a bound is answered at once, never
//! waited for; calls made together all count until each is answered, also
//! those the host refuses at once; a call counts until it is answered and then
//! no longer.
//!
//! Calls that wait are queries of the Application's own database that sleep
//! (`select pg_sleep(..)`) with a parameter of the code's own making.
//!
//! Pins that hold before the ticket too: `a_request_may_make_...` (twenty
//! calls of 8 MiB one after another), `calls_made_together_up_to_the_bound_...`
//! and `refused_calls_made_one_after_another_...`.
//! The rest is red until the bounds are there.

use std::time::Duration;

use blackbox::clock::unix_millis;
use blackbox::host_call::{
    CALL_BOUND, Calls, MIB, REQUEST_BOUND, REQUEST_CALLS, assert_limit, assert_taken,
    assert_unavailable, at, call, plain, query_of, quick, short, sized, sleeper, times, unknown,
};
use blackbox::people::alice;
use blackbox::records::{event, request_of};
use blackbox::scenario::lines;
use blackbox::wait;
use serde_json::{Value, json};

/// How long the calls that wait sleep in the database: long enough for a
/// loaded machine to make the calls that must come back at once, well
/// below the 10 seconds a statement may run.
const SLEEP: u32 = 6;

/// The refused call has to come back this long before the first sleeper.
const AT_ONCE_BY: i64 = 2_000;

/// Fails unless every held call of `body` (`heldNow`) was still waiting
/// after the settling time: the test's own precondition.
fn assert_all_waiting(body: &Value, what: &str) {
    let settled: Vec<&Value> = body["heldNow"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| !r.is_null())
        .collect();
    assert!(
        settled.is_empty(),
        "the test's own precondition: {what} must still be waiting when the next call is made, but {} had been answered, the first {}",
        settled.len(),
        short(settled[0])
    );
}

/// The first `at` of these results, in ms since the request began.
fn first_at(results: &[Value], started: &Value) -> i64 {
    results.iter().map(|r| at(r, started)).min().unwrap_or(0)
}

#[test]
fn a_call_that_would_pass_16_mib_not_yet_answered_is_limit_arguments_at_once_and_served_when_they_end()
 {
    let h = Calls::start();
    let (response, body) = h.post(
        "/hold",
        &json!({
            "held": [times(sleeper(SLEEP, 4 * MIB), 4)],
            "extra": [
                // Arguments not given are of size 0: they fit at the bound.
                call("whoami", json!({ "undefined": true })),
                sized("nonesuch", 4 * MIB),
                unknown(plain(&json!(1))),
            ],
            "awaitHeld": true,
            "after": [quick(4 * MIB), quick(4 * MIB)],
        }),
    );
    assert_all_waiting(&body, "the four calls of 4 MiB that sleep");
    let started = &body["startedAt"];
    let extra = h.results(&body, "extra");
    let held = h.results(&body, "heldAll");
    let after = h.results(&body, "after");
    for (n, result) in held.iter().enumerate() {
        assert_eq!(
            result["bytes"],
            json!(4 * MIB),
            "the fixture's own check, held call {n}: {}",
            short(result)
        );
        assert!(
            result["answer"]["ok"].is_object(),
            "expected the four calls that fit in 16 MiB to be served, call {n} got {}",
            short(result)
        );
    }
    assert_taken(
        &extra[0],
        "whoami",
        "a call with no arguments at 16 MiB held",
    );
    assert_limit(
        &extra[1],
        "arguments",
        "a call of 4 MiB with 16 MiB of calls not yet answered",
    );
    assert_limit(
        &extra[2],
        "arguments",
        "a call of 32 bytes (one value) with 16 MiB of calls not yet answered",
    );
    let limit_at = at(&extra[1], started);
    let sleepers_at = first_at(&held, started);
    assert!(
        limit_at + AT_ONCE_BY < sleepers_at,
        "expected the call past 16 MiB to be answered at once, not waited for: it came back {limit_at} ms into the request, the first sleeper {sleepers_at} ms"
    );
    // When the sleepers have ended the same calls are served again.
    for (n, result) in after.iter().enumerate() {
        assert_taken(
            result,
            "query",
            &format!("a call of 4 MiB once the sleepers have ended, call {n}"),
        );
    }
    // The refusals made no entry; the four sleepers and the two after did.
    let entries = h.own.entries_of(&response);
    assert_eq!(
        entries.len(),
        4 + 2,
        "expected an Operation log entry for the four sleepers and the two calls after them, none for the two refused, got\n{}",
        lines(&entries)
    );
    assert_eq!(
        h.refused_records(&response)
            .iter()
            .filter(|r| r["reason"] == "limit")
            .count(),
        2,
        "expected two `host-call` records `refused` with reason `limit`"
    );
}

#[test]
fn the_16_mib_of_a_request_are_counted_to_the_byte() {
    let h = Calls::start();
    // 16 MiB less 32 bytes held: a call of 32 bytes (the least a call with
    // an argument is) fits exactly; with 31 held, one byte of it does not.
    for (held_less, fits) in [(32_usize, true), (31, false)] {
        let (_, body) = h.post(
            "/hold",
            &json!({
                "held": [
                    times(sleeper(SLEEP, 4 * MIB), 3),
                    sleeper(SLEEP, 4 * MIB - held_less),
                ],
                "extra": [unknown(plain(&json!(1)))],
                "awaitHeld": false,
            }),
        );
        assert_all_waiting(&body, "the four calls that sleep");
        let extra = h.results(&body, "extra");
        let context = format!(
            "a call of 32 bytes with {} bytes of calls not yet answered",
            REQUEST_BOUND - held_less
        );
        if fits {
            assert_taken(
                &extra[0],
                "nonesuch",
                &format!("{context} (exactly 16 MiB)"),
            );
        } else {
            assert_limit(
                &extra[0],
                "arguments",
                &format!("{context} (one byte over)"),
            );
        }
    }
}

#[test]
fn a_call_past_the_1024_calls_not_yet_answered_of_a_request_is_limit_calls_at_once() {
    let h = Calls::start();
    let marker = json!({ "own": true, "as": "user", "sql": "select 7 as marker" });
    let (response, body) = h.post(
        "/hold",
        &json!({
            "held": [times(query_of(&format!("select pg_sleep({SLEEP}) as s, length($1::text) as n"), 512, false), REQUEST_CALLS)],
            "extra": [
                times(unknown(plain(&json!(1))), 2),
                call("query", plain(&marker)),
                times(unknown(plain(&json!(1))), 2),
            ],
            "settleMs": 200,
            "awaitHeld": false,
        }),
    );
    assert_all_waiting(&body, "the 1,024 calls that sleep");
    let extra = h.results(&body, "extra");
    assert_eq!(extra.len(), 5);
    for (n, result) in extra.iter().enumerate() {
        assert_limit(
            result,
            "calls",
            &format!(
                "call {} of a request with 1,024 calls not yet answered",
                REQUEST_CALLS + 1 + n
            ),
        );
    }
    let entries = h.own.entries_of(&response);
    assert!(
        entries
            .iter()
            .all(|e| !e["statement"].as_str().unwrap_or("").contains("marker")),
        "expected no Operation log entry for a call refused `limit` `calls`, got\n{}",
        lines(&entries[entries.len().saturating_sub(5)..])
    );
    let refused = h.refused_records(&response);
    assert_eq!(
        refused.iter().filter(|r| r["reason"] == "limit").count(),
        5,
        "expected five `host-call` records `refused` with reason `limit`, got {} refused: {refused:?}",
        refused.len()
    );
    // The calls of a request that ended no longer count: the next request
    // is served as if nothing had been held.
    let (_, results) = h.seq(&[sized("nonesuch", 1024), sized("nonesuch", 4 * MIB)]);
    assert_taken(&results[0], "nonesuch", "a call of the next request");
    assert_taken(
        &results[1],
        "nonesuch",
        "a call of 4 MiB of the next request",
    );
}

/// The answer the host gives at once to the call `n` of the mixes below:
/// calls `0..unknown` are of an operation it does not know, the rest are
/// malformed (a `query` with arguments that are a number).
fn assert_answered_by_the_host(results: &[Value], unknown: usize, from: usize, to: usize) {
    for (n, result) in results.iter().enumerate().take(to).skip(from) {
        let answer = &result["answer"];
        let ok = if n < unknown {
            answer["refused"]["refusal"]["reason"] == "unknown-operation"
        } else {
            answer["error"]["kind"] == "malformed"
        };
        assert!(
            ok,
            "expected call {} (of {}) answered as the host answers it, not `limit`, got {}",
            n + 1,
            results.len(),
            short(result)
        );
    }
}

/// Red now: not known (the old test of this file, 5,000 and 2,000 calls
/// made together, none `limit`, passed before the engine had a process of its
/// own; with it, 1,024 calls are exactly the bound, so this one is expected to
/// pass).
///
/// 1,024 calls made together (512 of an operation the host does not know, 512
/// malformed) are exactly a request's 1,024 calls not yet answered: every one
/// is answered as the host answers it, none is `limit`.
#[test]
fn calls_made_together_up_to_the_bound_are_answered_as_the_host_answers_them_none_limit() {
    let h = Calls::start();
    let (response, body) = h.post(
        "/together",
        &json!({ "calls": [
            times(unknown(plain(&json!({ "a": 1 }))), 512),
            times(call("query", plain(&json!(5))), 512),
        ] }),
    );
    response.expect_status(200);
    let results = h.results(&body, "results");
    assert_eq!(results.len(), REQUEST_CALLS);
    assert_answered_by_the_host(&results, 512, 0, REQUEST_CALLS);
}

/// Red now: not known (the driving session's run of 2026-11-30: the old test
/// failed at call 1,024 of 7,000 with `limit` `calls`, so this may pass
/// already).
///
/// 7,000 calls made together (700 unknown, 324 malformed, then 3,000 unknown
/// and 2,976 malformed): the first 1,024 made are answered as the host
/// answers them. The fixture's `/together` makes every call in one
/// synchronous `map`, before any promise can settle, so no call can have been
/// answered meanwhile: every call from the 1,025th on must be `limit` `calls`,
/// and that is asserted for all 5,976 of them. The request is answered `200`.
#[test]
fn calls_made_together_past_the_bound_are_limit_calls_from_the_1025th_on() {
    let h = Calls::start();
    let (response, body) = h.post(
        "/together",
        &json!({ "calls": [
            times(unknown(plain(&json!({ "a": 1 }))), 700),
            times(call("query", plain(&json!(5))), 324),
            times(unknown(plain(&json!({ "a": 1 }))), 3000),
            times(call("query", plain(&json!(5))), 2976),
        ] }),
    );
    response.expect_status(200);
    let results = h.results(&body, "results");
    assert_eq!(results.len(), 7000);
    assert_answered_by_the_host(&results, 700, 0, REQUEST_CALLS);
    for (n, result) in results.iter().enumerate().skip(REQUEST_CALLS) {
        assert_limit(
            result,
            "calls",
            &format!(
                "call {} of 7,000 made together, past the 1,024 not yet answered",
                n + 1
            ),
        );
    }
}

/// Red now: not known; passes if the host answers a refused call before the
/// next is made (the contract says calls one after another never pass the
/// bound). 3,000 sequential round trips through the engine process must
/// also fit the request's CPU limit; if they do not, the failure says so as
/// a status other than `200`.
///
/// 3,000 calls of an operation the host does not know, each awaited before
/// the next: all answered as the host answers them, none `limit`.
#[test]
fn refused_calls_made_one_after_another_are_never_limit_however_many() {
    let h = Calls::start();
    let (response, results) = h.seq(&[times(unknown(plain(&json!({ "a": 1 }))), 3000)]);
    response.expect_status(200);
    assert_eq!(results.len(), 3000);
    for (n, result) in results.iter().enumerate() {
        assert_taken(
            result,
            "nonesuch",
            &format!("call {} of 3,000 made one after another", n + 1),
        );
    }
}

#[test]
fn a_request_may_make_any_number_of_calls_of_8_mib_one_after_another() {
    let h = Calls::start();
    let (_, results) = h.seq(&[times(quick(CALL_BOUND), 20)]);
    assert_eq!(results.len(), 20);
    for (n, result) in results.iter().enumerate() {
        assert_taken(
            result,
            "query",
            &format!(
                "call {} of 8 MiB, each made after the one before was answered",
                n + 1
            ),
        );
    }
}

/// The Applications that hold, four of them (each at 63 MiB of its 64 MiB
/// share), and the fifth that probes: the program's bound is reached
/// because four Applications fill it, as one Application stops at its
/// share ("An Application's share of what the program holds").
const HOLDING: [&str; 4] = [blackbox::host_call::APP, "caller-2", "caller-3", "caller-4"];
const PROBING: &str = "caller-5";

/// The sleepers a holder request makes: 4 calls, 15.75 MiB in all (under
/// the request's 16 MiB). Four holders of an Application hold 63 MiB, four
/// Applications 252 MiB, which leaves 4 MiB of the program's 256 MiB.
const HOLD_SLEEP: u32 = 8;

fn holder_body() -> Value {
    json!({
        "held": [
            times(sleeper(HOLD_SLEEP, 4 * MIB), 3),
            sleeper(HOLD_SLEEP, 4 * MIB - 256 * 1024),
        ],
        "awaitHeld": true,
        "settleMs": 100,
    })
}

/// The program-wide scenario: sixteen requests (four for each of four
/// Applications) hold 252 MiB of calls that wait; a fifth Application's
/// call is the probe; probes of 4 MiB exactly are taken, one byte more is `unavailable`;
/// after the holders end the large call is served. The same answers whatever
/// happened to the program before.
fn program_scenario(h: &Calls) {
    let body = holder_body();
    let before = h.own.vm.records().len();
    let (holders, probed_to, probe_results, probe_response) = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let body = &body;
                let h = &h;
                scope.spawn(move || {
                    let user = blackbox::User::new(&format!("holder-{i}"));
                    h.post_to(HOLDING[i / 4], &user, "/hold", body).1
                })
            })
            .collect();
        // Wait until the program has decided all 64 calls of the holders
        // (each has its `host-call` record), then make the probes.
        wait::eventually_every(Duration::from_secs(20), Duration::from_millis(20), || {
            let decided = h
                .own
                .vm
                .records()
                .iter()
                .skip(before)
                .filter(|r| event(r) == "host-call" && r["operation"] == "query")
                .count();
            decided >= 64
        });
        let (response, results) = h.seq_on(
            PROBING,
            &[
                // Small: fits. 4 MiB exactly: fits (252 + 4 = 256). One byte
                // more: does not. An unknown operation too, and `whoami`.
                sized("nonesuch", 1024),
                sized("nonesuch", 4 * MIB),
                sized("nonesuch", 4 * MIB + 1),
                sized("nonesuch", CALL_BOUND),
                call("whoami", json!({ "undefined": true })),
            ],
        );
        let to = unix_millis();
        let holders: Vec<Value> = handles.into_iter().map(|t| t.join().unwrap()).collect();
        (holders, to, results, response)
    });
    for (n, holder) in holders.iter().enumerate() {
        for result in h.results(holder, "heldAll") {
            assert!(
                result["at"].as_i64().unwrap_or(0) > probed_to,
                "the test's own precondition: the calls of holder {n} were to be waiting while the probes were made (until {probed_to}), one was answered at {}: {}",
                result["at"],
                short(&result)
            );
        }
    }
    assert_taken(
        &probe_results[0],
        "nonesuch",
        "a small call with 252 MiB of the program's held",
    );
    assert_taken(
        &probe_results[1],
        "nonesuch",
        "a call of 4 MiB with 252 MiB held: exactly the 256 MiB",
    );
    assert_unavailable(
        &probe_results[2],
        "a call of 4 MiB and one byte with 252 MiB held: it would pass the program's 256 MiB",
    );
    assert_unavailable(
        &probe_results[3],
        "a call of 8 MiB of an unknown operation with 252 MiB held",
    );
    assert_taken(
        &probe_results[4],
        "whoami",
        "a call with no arguments (size 0) with 252 MiB held",
    );
    let refused = h.refused_records(&probe_response);
    assert_eq!(
        refused
            .iter()
            .filter(|r| r["reason"] == "unavailable")
            .count(),
        2,
        "expected two `host-call` records `refused` with reason `unavailable`, got {refused:?}"
    );
    // The program's bound is full, no Application's share: no `share-full`.
    assert!(
        h.own
            .vm
            .records()
            .iter()
            .skip(before)
            .all(|r| event(r) != "share-full"),
        "expected no `share-full` record for a refusal because the program's bound is full"
    );
    // The holders ended: the call that was refused is served, and an Operation
    // log entry is made for a call of a known operation that is.
    let (response, results) = h.seq_on(
        PROBING,
        &[sized("nonesuch", 4 * MIB + 1), quick(CALL_BOUND)],
    );
    assert_taken(
        &results[0],
        "nonesuch",
        "the call of 4 MiB and a byte once the holders ended",
    );
    assert_taken(
        &results[1],
        "query",
        "a query of 8 MiB once the holders ended",
    );
    assert_eq!(h.own.entries_of(&response).len(), 1);
}

#[test]
fn a_call_that_would_pass_the_256_mib_of_the_program_is_unavailable_at_once_until_the_holders_end()
{
    let h = Calls::start_with(&[HOLDING[1], HOLDING[2], HOLDING[3], PROBING]);
    program_scenario(&h);
}

/// How long the calls left behind would sleep in the database: far past
/// the 3 seconds after its request's end within which a statement left
/// behind is given up ("Limits per request: When a request ends, what it
/// left under way is ended").
const SLEEP_LEFT: u32 = 20;

/// The 3 seconds of that sentence, with room for a loaded machine.
const GIVEN_UP_WITHIN: Duration = Duration::from_secs(6);

fn wait_until_the_sleepers_are_gone(h: &Calls) {
    for application in HOLDING.iter().chain([&PROBING]) {
        wait_until_the_sleepers_of_are_gone(h, application);
    }
}

fn wait_until_the_sleepers_of_are_gone(h: &Calls, application: &str) {
    let own_database = h.own.own_database(application);
    let sql = own_database.superuser();
    let running = || {
        sql.value(&format!(
            "select count(*) from pg_stat_activity where datname = '{}' and query like '%pg_sleep({SLEEP_LEFT})%' and pid <> pg_backend_pid()",
            own_database.name
        ))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(1)
    };
    let gone = wait::eventually_every(GIVEN_UP_WITHIN, Duration::from_millis(100), || {
        running() == 0
    });
    assert!(
        gone,
        "{application}: the sleeping statements the requests left behind ({SLEEP_LEFT} s each) were to be given up within 3 seconds of their request's end; {} still run",
        running()
    );
}

/// Twenty requests one after another, four for each of the five
/// Applications (red until stage B of "Limits per request": a statement
/// outside a transaction left behind runs on today) (63 MiB each: within an Application's share, 315 MiB in
/// the program: more than its 256 MiB if they were not given back), each
/// starting calls that wait with
/// close to 16 MiB of arguments (15.75 MiB) and answering at once without
/// awaiting them: the calls are left behind. With `tx`, inside a
/// transaction the request leaves open.
fn leave_calls_behind(h: &Calls, tx: bool) {
    let body = json!({
        "tx": tx,
        "held": [
            times(sleeper(SLEEP_LEFT, 4 * MIB), 3),
            sleeper(SLEEP_LEFT, 4 * MIB - 256 * 1024),
        ],
    });
    let applications: Vec<&str> = HOLDING.iter().copied().chain([PROBING]).collect();
    let mut last = None;
    for n in 0..20 {
        let (response, answer) = h.post_to(applications[n % 5], &alice(), "/abandon", &body);
        assert_eq!(
            answer["abandoned"],
            json!(true),
            "request {n} (tx {tx}): expected the request to start its calls and answer at once, got {}",
            short(&answer)
        );
        last = Some(response);
    }
    wait_until_the_sleepers_are_gone(h);
    // Outside a transaction, the four statements of the last request were
    // given up: each entry `failed` with `request-ended` (in a transaction
    // they wait for one another, and only the one running is cut).
    if tx {
        return;
    }
    let last = last.unwrap();
    let ended = wait::poll_until(
        GIVEN_UP_WITHIN,
        Duration::from_millis(100),
        || {
            h.own
                .entries_of(&last)
                .into_iter()
                .filter(|e| e["operation"] == "query" && e["error"] == "request-ended")
                .count()
        },
        |n| *n >= 4,
    );
    assert_eq!(
        ended,
        4,
        "tx {tx}: the four left behind are `request-ended`: {:?}",
        h.own.entries_of(&last)
    );
}

#[test]
fn calls_left_behind_by_requests_that_ended_are_given_back() {
    let h = Calls::start_with(&[HOLDING[1], HOLDING[2], HOLDING[3], PROBING]);
    leave_calls_behind(&h, false);
    program_scenario(&h);
}

#[test]
fn calls_left_behind_in_an_open_transaction_by_requests_that_ended_are_given_back() {
    let h = Calls::start_with(&[HOLDING[1], HOLDING[2], HOLDING[3], PROBING]);
    leave_calls_behind(&h, true);
    program_scenario(&h);
}

#[test]
fn a_call_made_with_no_request_in_flight_past_a_bound_is_limit_not_no_request() {
    // "Decided before anything else about the call: ... with or without a
    // request in flight." A call at the top level while the code loads:
    // within the bound it is refused `no-request`; past it, `limit`, and the
    // program's log has a `host-call` record refused `limit`, with no
    // request and no User. Each load makes its own records ("A Version is
    // made only of a bundle that loads": "the records those refusals make
    // are made as at any load"): the load at the Version sent makes one
    // `no-request` and two `limit`, before any request; the load to serve
    // the request makes the same again. Counted exactly at each step.
    let vm = blackbox::Vm::with_stand_in(&[("host-call-at-load", "host-call-at-load.js")]);
    let at_load = |vm: &blackbox::Vm, reason: &str| -> usize {
        vm.records()
            .iter()
            .filter(|r| {
                event(r) == "host-call"
                    && request_of(r).is_none()
                    && r["outcome"] == "refused"
                    && r["reason"] == reason
            })
            .count()
    };
    let described = |vm: &blackbox::Vm| -> String {
        vm.records()
            .iter()
            .filter(|r| event(r) == "host-call")
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let counted = |vm: &blackbox::Vm, loads: usize, when: &str| {
        // The log is read on a thread of the rig's own: wait for the
        // records, then hold the count exact.
        blackbox::wait::poll_until(
            Duration::from_secs(5),
            Duration::from_millis(50),
            || (at_load(vm, "no-request"), at_load(vm, "limit")),
            |(no_request, limit)| *no_request >= loads && *limit >= 2 * loads,
        );
        assert_eq!(
            (at_load(vm, "no-request"), at_load(vm, "limit")),
            (loads, 2 * loads),
            "{when}: expected {loads} `host-call` record(s) refused `no-request` and {} refused `limit`, each with no request; the records were\n{}",
            2 * loads,
            described(vm)
        );
    };
    counted(
        &vm,
        1,
        "after the Version was sent (its load), before any request",
    );
    let response = vm.get_as(&alice(), "host-call-at-load", "/");
    response.expect_status(200);
    let body = response.json();
    assert_eq!(
        body["within"]["answered"]["refused"]["refusal"]["reason"].as_str(),
        Some("no-request"),
        "control: a call of 1 KiB with no request in flight is refused `no-request`, got {}",
        short(&body)
    );
    for what in ["over", "many"] {
        assert_eq!(
            (
                body[what]["answered"]["error"]["kind"].as_str(),
                body[what]["answered"]["error"]["limit"].as_str()
            ),
            (Some("limit"), Some("arguments")),
            "expected the call `{what}` (8 MiB and a byte, or 262,145 values) at load to be answered {{ error: {{ kind: \"limit\", limit: \"arguments\" }} }}, got {}",
            short(&body)
        );
    }
    counted(&vm, 2, "after the request (the load to serve it)");
}
