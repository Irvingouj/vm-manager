//! A call the code made is decided, awaited or not (CONTRACT.md, "Each
//! Application's code runs in a process of its own: What the boundary does
//! not change for a request"; ticket #100, stage 2).
//!
//! `storage_stream_ends.rs`, `a_get_waiting_for_a_place_is_given_up_when_its_request_ends`,
//! failed once in seven runs: the code started a 17th `storage.get` without
//! awaiting it and answered at once, and the program's log had no
//! `host-call` record and the Operation log no entry for it. A loss one time
//! in several is shown here by repetition, so that a program that loses a
//! call one time in seven fails nearly always (40 requests lose at least one
//! with probability 1 - (6/7)^40, more than 99.7 %) and a program that never
//! does passes always.
//!
//! - N1: the 17th get, waiting for a place, not awaited, 40 times.
//! - N2: one `whoami`, not awaited, 100 times.
//! - N3: eight `whoami`, none awaited, in 50 requests.
//!
//! Each test starts one program, held by the rig to 1,024 MiB (nothing here
//! allocates: the cap is only the rig's usual guard), and sends its requests
//! one after another, each answered before the next is sent. A request is
//! answered in milliseconds, so the time bound of each test is on the waiting
//! for records: after the last answer, the log is read again and again (every
//! 100 ms, never a fixed sleep) until every request is whole or 3 seconds
//! have passed since that answer. A loss is a record that never comes, so
//! that bound, which is not shorter for an earlier request than the 3 seconds
//! of its own, finds it just as well. Every request that is not whole is
//! collected, and the test fails once at the end.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use blackbox::admin;
use blackbox::people::{administrator, alice, wanda};
use blackbox::records::{event, request_of};
use blackbox::scenario::lines;
use blackbox::storage::{FILE_READERS, FILE_WRITERS, MARKETING, Storage, place};
use blackbox::wait::eventually;
use blackbox::{Vm, VmOptions};
use serde_json::{Value, json};

/// How long after its last answer a test waits for what the program owes.
const WITHIN: Duration = Duration::from_secs(3);

/// The rig's cap for a program of this file.
const CAP_MIB: u64 = 1024;

/// The Application of N1 (`fixtures/storage-stream-ends.js`).
const ENDS: &str = "stream-ends";

/// The Application of N2 and N3 (`fixtures/calls-not-awaited.js`).
const SMALL: &str = "small-calls";

/// What N1 found of one request.
struct Sent {
    id: String,
}

/// The `host-call` records of every request, by the request's id, from one
/// read of the program's log.
fn host_calls_by_request(vm: &Vm, operation: &str) -> HashMap<String, Vec<Value>> {
    let mut by_request: HashMap<String, Vec<Value>> = HashMap::new();
    for record in vm.records() {
        if event(&record) == "host-call"
            && record["operation"] == operation
            && let Some(id) = request_of(&record)
        {
            by_request.entry(id.to_owned()).or_default().push(record);
        }
    }
    by_request
}

/// Reads again every 100 ms until `whole` says nothing is missing or `WITHIN`
/// has passed since `last_answer`; the problems of the last read, one for each
/// request that is not whole, each with the text that shows it.
fn wait_for_whole(last_answer: Instant, mut problems: impl FnMut() -> Vec<String>) -> Vec<String> {
    let mut found = Vec::new();
    let deadline = last_answer + WITHIN;
    eventually(deadline.saturating_duration_since(Instant::now()), || {
        found = problems();
        found.is_empty()
    });
    found
}

/// Fails once with the count and the first three problems in full.
fn fail_with(vm: &Vm, total: usize, what: &str, problems: &[String]) {
    if problems.is_empty() {
        return;
    }
    let first: Vec<&String> = problems.iter().take(3).collect();
    vm.fail(&format!(
        "{} of {total} requests {what}. The first {}:\n{}",
        problems.len(),
        first.len(),
        first
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join("\n---\n")
    ));
}

// ---- N1: a get waiting for a place, not awaited --------------------------

/// A program with Storage and the Application of N1, a small file placed.
fn ends() -> Storage {
    let place_of_files = blackbox::storage::Place::new("s");
    let root = place_of_files.root();
    let s = Storage::start_on(
        place_of_files,
        Some(&root),
        &VmOptions::new().memory_cap_mib(CAP_MIB),
    );
    s.register(MARKETING);
    s.grant(MARKETING, FILE_READERS, "read");
    s.grant(MARKETING, FILE_WRITERS, "write");
    s.install(
        ENDS,
        "storage-stream-ends.js",
        &[(MARKETING, "storage", "write")],
    );
    place(&s.dir(MARKETING).join("held.txt"), b"held");
    // A Resource whose directory the program could not open at its start
    // answers `unavailable` until its next try (as `Storage::ready_streams`
    // waits out): a plain get of the placed file is asked until it is read.
    let usable = eventually(Duration::from_secs(30), || {
        let answer = s
            .vm
            .request(ENDS, "/get-loop")
            .as_user(&wanda().in_groups(&[FILE_WRITERS]))
            .method("POST")
            .json(
                &json!({ "resource": MARKETING, "key": "held.txt", "count": 1, "budgetMs": 5000 }),
            )
            .timeout(Duration::from_secs(30))
            .try_send();
        matches!(answer, Ok(r) if r.status == 200 && r.json()["done"] == 1)
    });
    assert!(usable, "expected {MARKETING} to answer a get within 30 s");
    s
}

/// Red now: expected to fail only when the program loses a call on the way
/// from the engine process to the program (the stage's loss, one time in
/// seven: this test then fails nearly always); with the code running inside
/// the program (as today) it is expected to pass or to fail rarely. Worst
/// case while red: nothing stays running or open; each request has ended
/// with its answer, the program (one) is ended by the rig at the end of the
/// test or at its 1,024 MiB, whatever happens. At most 40 requests of about
/// 100 ms and 3 seconds of waiting: under 20 seconds.
#[test]
fn the_17th_get_waiting_for_a_place_and_not_awaited_is_decided_and_given_up_in_all_of_40_requests()
{
    let s = ends();
    let mut sent: Vec<Sent> = Vec::new();
    let mut last_answer = Instant::now();
    for i in 0..40 {
        let response =
            s.vm.request(ENDS, "/wait-17")
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .method("POST")
                .json(&json!({ "resource": MARKETING, "key": "held.txt", "mode": "no-await" }))
                .timeout(Duration::from_secs(30))
                .send();
        assert_eq!(response.status, 200, "request {i}: {}", response.describe());
        last_answer = Instant::now();
        sent.push(Sent {
            id: response.request_id(),
        });
    }
    let problems = wait_for_whole(last_answer, || {
        let entries = s.log();
        let calls = host_calls_by_request(&s.vm, "storage.get");
        let mut problems = Vec::new();
        for request in &sent {
            let mine: Vec<&Value> = entries
                .iter()
                .filter(|e| e["request"].as_str() == Some(request.id.as_str()))
                .collect();
            let seventeenth = mine
                .iter()
                .any(|e| e["outcome"] == "failed" && e["error"].as_str() == Some("request-ended"));
            let records = calls.get(&request.id).map_or(0, Vec::len);
            if !seventeenth || records != 17 {
                problems.push(format!(
                    "request {}: the 17th get's entry `failed` with `request-ended`: {}; `host-call` records of `storage.get`: {records} (17 expected); its Operation log entries: {mine:?}",
                    request.id,
                    if seventeenth { "there" } else { "MISSING" },
                ));
            }
        }
        problems
    });
    fail_with(&s.vm, sent.len(), "lost their 17th call", &problems);
}

// ---- N2 and N3: whoami, not awaited ---------------------------------------

/// A program with the Application of N2 and N3 (a plain Application: no
/// Resource, no own database). `whoami` is the cheapest call with a
/// `host-call` record for it: it needs no Grant, no place, no body and no
/// Resource, and it answers from the request alone, so that what could
/// be lost is the call and nothing else. It has no Operation log entry
/// ("whoami is not an operation on a Resource and has none"), so N2 and N3
/// have no entry to look for.
fn small() -> Vm {
    Vm::start(
        &admin::options()
            .memory_cap_mib(CAP_MIB)
            .application(SMALL, "calls-not-awaited.js"),
    )
}

/// Sends `requests` requests, each asking for `calls` unawaited `whoami`s,
/// one after another, then waits for every request to have `calls` allowed
/// `host-call` records; fails once with the requests that do not.
fn not_awaited(vm: &Vm, requests: usize, calls: usize) {
    let mut ids = Vec::new();
    let mut last_answer = Instant::now();
    for i in 0..requests {
        let response = vm
            .request(SMALL, "/small")
            .as_user(&alice())
            .method("POST")
            .json(&json!({ "count": calls }))
            .timeout(Duration::from_secs(30))
            .send();
        assert_eq!(response.status, 200, "request {i}: {}", response.describe());
        last_answer = Instant::now();
        ids.push(response.request_id());
    }
    let problems = wait_for_whole(last_answer, || {
        let calls_by_request = host_calls_by_request(vm, "whoami");
        let mut problems = Vec::new();
        for id in &ids {
            let records = calls_by_request.get(id).map_or(&[][..], Vec::as_slice);
            let allowed = records.iter().filter(|r| r["outcome"] == "allowed").count();
            if allowed != calls || records.len() != calls {
                problems.push(format!(
                    "request {id}: {allowed} `allowed` of {} `host-call` records of `whoami` ({calls} expected): {records:?}",
                    records.len()
                ));
            }
        }
        problems
    });
    fail_with(vm, ids.len(), "lost a call", &problems);
    let entries = vm.api_as(&administrator()).operation_log_entries();
    let for_requests: Vec<&Value> = entries
        .iter()
        .filter(|entry| {
            entry["request"]
                .as_str()
                .is_some_and(|id| ids.iter().any(|mine| mine == id))
        })
        .collect();
    assert!(
        for_requests.is_empty(),
        "expected no Operation log entries for the {} requests that only called whoami, got:\n{}",
        ids.len(),
        blackbox::records::describe(&for_requests)
    );
    assert!(
        entries.is_empty(),
        "expected no Operation log entries at all in this program of whoami calls, got:\n{}",
        lines(&entries)
    );
}

/// Red now: expected to fail only when the program loses a call on the way
/// from the engine process (a loss of one in seven calls fails it in all
/// but about 10^-7 of runs); today, with the code inside the program, it is
/// expected to pass. Worst case while red: nothing stays running; every
/// request has ended with its answer; the program (one) is ended by the rig
/// whatever happens. 100 requests of milliseconds, then at most 3 seconds.
#[test]
fn a_small_call_not_awaited_is_decided_in_all_of_100_requests() {
    let vm = small();
    not_awaited(&vm, 100, 1);
}

/// Red now: as N2: fails only when the program loses a call on the way; with
/// 8 calls in each of 50 requests (400 calls) a loss of one call in 7 is
/// seen in nearly every run. Worst case while red: nothing stays running;
/// the program (one) is ended by the rig whatever happens. 50 requests of
/// milliseconds, then at most 3 seconds.
#[test]
fn eight_calls_none_awaited_are_all_decided_in_all_of_50_requests() {
    let vm = small();
    not_awaited(&vm, 50, 8);
}
