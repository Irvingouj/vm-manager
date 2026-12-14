//! An operation the program is carrying out for a request is ended as one of
//! a request that ended is, when the request is lost with its engine process
//! (CONTRACT.md, "The engine process: A fault ends the Application's
//! requests, and nobody else's", the item "Each request in flight in it":
//! "an operation of it that the program was carrying out is ended as one of
//! a request that ended is"; "Storage streaming": a put still running when
//! its request ends is given up, its Operation log entry `failed` with
//! `error` `request-ended`, nothing lands; "Transactions: What the host does
//! on its own": a statement still running is cancelled, its entry `failed`
//! with `error` `request-ended`; ticket #100).
//!
//! Each round: a request that holds a few operations of the program in
//! flight and then waits; once the program's log shows the `host-call`
//! record of each (and, for a statement, once Postgres shows it running),
//! the Application's engine process is sent `SIGKILL`. The request is
//! answered with the fixed `500`, each operation's entry is `failed` with
//! `request-ended` (never `body-failed`, which would say the body's source
//! was lost with the process, and never missing), nothing landed or the
//! transaction was rolled back, and the program's log says the process
//! ended as a `fault`.
//!
//! **The early-fall wait** ("An Application that falls again and again":
//! after an early fall of its process an Application's next start waits 250
//! ms, then 500 ms, doubling to 30 s) is kept clear of by giving every round
//! an Application of its own, made for the round (the same fixture, another
//! name): its first request starts its first process, so no round waits and
//! none depends on how long the earlier ones lived.
//!
//! Every round is collected: a failing round does not end the test, and the
//! test fails once, at the end, with how many rounds failed and the first
//! three in full. One program a test, the tests one after the other.

use std::time::{Duration, Instant};

use blackbox::engine_process::{self as engine, ended_of, engines, processes_started, signal};
use blackbox::http::Response;
use blackbox::memory_cap::locked;
use blackbox::outbound::{OPEN_LOOPBACK, Outbound, Reply, Setup};
use blackbox::people::{alice, bob, wanda};
use blackbox::records::{application_of, event, user_of};
use blackbox::scenario::every_round_passed;
use blackbox::scenario::{READERS, RESOURCE, WRITERS, lines};
use blackbox::shared_database::token;
use blackbox::storage::{FILE_WRITERS, MARKETING, Storage, entries_by_request, staging_sizes};
use blackbox::transactions::{
    self as tx, Target, Txs, begin, execute_in, fire, in_transaction, insert_marker, query_in,
    sleep, slow_select, wait_for_none,
};
use blackbox::wait::{left, poll_until};
use blackbox::{Vm, VmOptions, fixture_bundle};
use serde_json::{Value, json};

/// The cap of the program and its engine processes together, as
/// `process_fault.rs` sets it.
const MEMORY_CAP_MIB: u64 = 768;

/// How long the request holds its operations open: far past what a round
/// needs, so that only the kill ends it (the program's own end of the
/// request is the fixed `500`).
const HOLD_MS: u64 = 20_000;

/// What a request is given before the test gives up on its answer.
const REQUEST_PATIENCE: Duration = Duration::from_secs(30);

/// The request is answered this long after the kill, at most.
const ANSWERED_WITHIN: Duration = Duration::from_secs(3);

/// The entries, the rollback and the process's end are there this long
/// after the kill, at most.
const SETTLED_WITHIN: Duration = Duration::from_secs(5);

/// How long the operations are given to be begun, before the kill.
const BEGUN_WITHIN: Duration = Duration::from_secs(15);

fn options() -> VmOptions {
    VmOptions::new().memory_cap_mib(MEMORY_CAP_MIB)
}

/// A request in the thread beside the test: its answer and when it came.
type Answered = (Result<Response, String>, Instant);

/// The `host-call` records of `application` for these operations.
fn host_calls(vm: &Vm, application: &str, operations: &[&str]) -> Vec<Value> {
    vm.records()
        .into_iter()
        .filter(|r| {
            event(r) == "host-call"
                && application_of(r) == Some(application)
                && r["operation"]
                    .as_str()
                    .is_some_and(|o| operations.contains(&o))
        })
        .collect()
}

/// The one engine process the Application has been given, when it is one of
/// the program's engine processes.
fn the_process(vm: &Vm, application: &str) -> Result<u32, String> {
    let started = processes_started(vm, application);
    let [process] = started.as_slice() else {
        return Err(format!(
            "expected one `{}` record for {application:?}, got {started:?}",
            engine::STARTED
        ));
    };
    let pid = u32::try_from(*process)
        .map_err(|e| format!("expected `process` to be a process id, got {process}: {e}"))?;
    if engines(vm).contains(&pid) {
        Ok(pid)
    } else {
        Err(format!(
            "expected process {pid} to be one of the program's engine processes {:?}",
            engines(vm)
        ))
    }
}

/// The request's answer: the fixed `500`, within [`ANSWERED_WITHIN`] of the
/// kill; the response for the log's sake.
fn the_fixed_500(answered: Answered, killed_at: Instant) -> Result<Response, String> {
    let (answer, at) = answered;
    let response = answer.map_err(|e| {
        format!(
            "expected the fixed `500` for the request lost with its process, got no answer: {e}"
        )
    })?;
    if response.status != 500 {
        return Err(format!(
            "expected the fixed `500` for the request lost with its process, got\n{}",
            response.describe()
        ));
    }
    let after = at.saturating_duration_since(killed_at);
    if after > ANSWERED_WITHIN {
        return Err(format!(
            "expected the request to be answered within {ANSWERED_WITHIN:?} of the kill, it took {after:?}"
        ));
    }
    Ok(response)
}

/// The one record of the process's end, as a `fault` of the process killed.
fn ended_as_a_fault(
    vm: &Vm,
    application: &str,
    pid: u32,
    killed_at: Instant,
) -> Result<(), String> {
    let ended = poll_until(
        left(killed_at + SETTLED_WITHIN),
        Duration::from_millis(50),
        || ended_of(vm, application),
        |found| !found.is_empty(),
    );
    let [record] = ended.as_slice() else {
        return Err(format!(
            "expected one `{}` record for {application:?} within {SETTLED_WITHIN:?} of the kill, got {ended:?}",
            engine::ENDED
        ));
    };
    if record["process"].as_u64() != Some(u64::from(pid)) || record["reason"] != "fault" {
        return Err(format!(
            "expected `{}` of process {pid} with `reason` `fault`, got {record}",
            engine::ENDED
        ));
    }
    Ok(())
}

// ---- F1: puts being carried out ------------------------------------------

/// Four puts, none of them awaited, of streams of the code's own that never
/// yield; the request holds them open.
const PUTS: usize = 4;

fn a_put_round(s: &Storage, round: usize) -> Result<(), String> {
    let application = format!("puts-fault-{round}");
    let prefix = format!("fault-{round}");
    s.install(
        &application,
        "storage-stream-put.js",
        &[(MARKETING, "storage", "write")],
    );
    let writer = wanda().in_groups(&[FILE_WRITERS]);
    let vm = &s.vm;

    let mut trouble: Vec<String> = Vec::new();
    let (answered, killed_at, pid) = std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            let answer = vm
                .request(&application, "/own-stream-puts-held")
                .as_user(&writer)
                .method("POST")
                .json(&json!({
                    "resource": MARKETING,
                    "keyPrefix": prefix,
                    "count": PUTS,
                    "holdMs": HOLD_MS,
                }))
                .timeout(REQUEST_PATIENCE)
                .try_send();
            (answer, Instant::now())
        });
        let seen = poll_until(
            BEGUN_WITHIN,
            Duration::from_millis(20),
            || host_calls(vm, &application, &["storage.put"]),
            |found| found.len() >= PUTS,
        );
        if seen.len() < PUTS {
            trouble.push(format!(
                "expected {PUTS} `host-call` records of `storage.put` within {BEGUN_WITHIN:?}, got {}",
                seen.len()
            ));
        }
        // The process is ended whatever was seen, so that the request does
        // not outlast the round; a process that is not found is left to the
        // request's own end (at most HOLD_MS) and the program's.
        let found = the_process(vm, &application);
        let pid = match found {
            Ok(pid) => {
                signal(pid, "KILL");
                Some(pid)
            }
            Err(e) => {
                trouble.push(e);
                None
            }
        };
        let killed_at = Instant::now();
        (
            sender
                .join()
                .unwrap_or_else(|_| (Err("the request thread panicked".to_owned()), killed_at)),
            killed_at,
            pid,
        )
    });
    if !trouble.is_empty() {
        return Err(trouble.join("\n"));
    }
    let pid = pid.ok_or_else(|| "no engine process was found".to_owned())?;

    let response = the_fixed_500(answered, killed_at)?;
    let id = response.request_id();

    // Within 5 seconds of the kill: four entries of that request, each a
    // put given up as one of a request that ended is.
    let entries = poll_until(
        left(killed_at + SETTLED_WITHIN),
        Duration::from_millis(100),
        || entries_by_request(s, &id),
        |found| found.len() >= PUTS && found.iter().all(|e| e["outcome"] != "unfinished"),
    );
    let right = entries.len() == PUTS
        && entries.iter().all(|e| {
            e["operation"] == "storage.put"
                && e["outcome"] == "failed"
                && e["error"] == "request-ended"
        });
    if !right {
        return Err(format!(
            "expected {PUTS} entries of the request {id}, each `storage.put` `failed` with `error` `request-ended`, within {SETTLED_WITHIN:?} of the kill, got {}:\n{}",
            entries.len(),
            lines(&entries)
        ));
    }

    // Nothing landed, and nothing is left in the staging folder.
    let landed = s.dir(MARKETING).join(&prefix);
    if landed.exists() {
        return Err(format!(
            "expected nothing to land under {prefix:?}, found {}",
            landed.display()
        ));
    }
    let staged = poll_until(
        left(killed_at + SETTLED_WITHIN),
        Duration::from_millis(100),
        || staging_sizes(&s.dir(MARKETING)),
        Vec::is_empty,
    );
    if !staged.is_empty() {
        return Err(format!(
            "expected nothing left in `.vibe-staging/` within {SETTLED_WITHIN:?} of the kill, got files of {staged:?} bytes"
        ));
    }

    ended_as_a_fault(vm, &application, pid, killed_at)
}

#[test]
fn puts_being_carried_out_when_their_engine_process_is_killed_end_as_those_of_a_request_that_ended()
{
    // Red now: the cause the program gives an operation lost with the
    // process is not known to be `request-ended` (a put whose body's source
    // went away with the process may say `body-failed`, or its entry may
    // never come). Worst case while red: each round holds four puts of
    // streams that never yield, none of which reads or allocates; the
    // request is held 20 s at most and the program is left to the rig's
    // cap of 768 MiB (program and engine processes together). Time: about
    // 10 rounds of a few seconds, under three minutes; each round's engine
    // process is killed by the test, and the program and what is left of its
    // processes are ended by the rig when the test ends, whatever happens.
    let _lock = locked();
    let s = Storage::ready_streams_with(&options());
    let rounds = 10;
    let failures: Vec<String> = (0..rounds)
        .filter_map(|round| {
            a_put_round(&s, round)
                .err()
                .map(|e| format!("round {round}: {e}"))
        })
        .collect();
    every_round_passed(
        "puts carried out when the process is killed",
        rounds,
        &failures,
    );
}

// ---- F2: a statement running ---------------------------------------------

fn a_statement_round(t: &Txs, round: usize) -> Result<(), String> {
    let application = format!("tx-fault-{round}");
    tx::install(t.vm(), &application, &[(RESOURCE, "write")]);
    let target = Target::Shared(RESOURCE);
    let user = wanda().in_groups(&[WRITERS, READERS]);
    let vm = t.vm();
    let kept = format!("kept-{}", token());
    let slow = format!("slow-{}", token());
    let steps = [
        begin(target, "write", "t"),
        execute_in("t", &insert_marker(target, &kept)),
        fire(&query_in("t", &slow_select(30.0, &slow))),
        sleep(HOLD_MS),
    ];
    let (database, roles) = t.logins_of(target);
    let superuser = t.superuser_of(target);

    let mut trouble: Vec<String> = Vec::new();
    let (answered, killed_at, pid) = std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            let answer = vm
                .request(&application, "/")
                .as_user(&user)
                .method("POST")
                .json(&json!({ "steps": steps }))
                .timeout(REQUEST_PATIENCE)
                .try_send();
            (answer, Instant::now())
        });
        // The statement's `host-call` record, then the statement running in
        // Postgres (so that it is a statement running that is lost).
        let seen = poll_until(
            BEGUN_WITHIN,
            Duration::from_millis(20),
            || host_calls(vm, &application, &["query"]),
            |found| !found.is_empty(),
        );
        if seen.is_empty() {
            trouble.push(format!(
                "expected the `host-call` record of the statement within {BEGUN_WITHIN:?}, got none"
            ));
        }
        let running = poll_until(
            BEGUN_WITHIN,
            Duration::from_millis(50),
            || in_transaction(&superuser, &database, &roles),
            |found| {
                found
                    .iter()
                    .any(|s| s.contains(&slow) && s.contains(" active "))
            },
        );
        if !running.iter().any(|s| s.contains(&slow)) {
            trouble.push(format!(
                "expected Postgres to show the statement running within {BEGUN_WITHIN:?}, it shows {running:?}"
            ));
        }
        let pid = match the_process(vm, &application) {
            Ok(pid) => {
                signal(pid, "KILL");
                Some(pid)
            }
            Err(e) => {
                trouble.push(e);
                None
            }
        };
        let killed_at = Instant::now();
        (
            sender
                .join()
                .unwrap_or_else(|_| (Err("the request thread panicked".to_owned()), killed_at)),
            killed_at,
            pid,
        )
    });
    if !trouble.is_empty() {
        return Err(trouble.join("\n"));
    }
    let pid = pid.ok_or_else(|| "no engine process was found".to_owned())?;

    let response = the_fixed_500(answered, killed_at)?;

    // The statement's entry: ended as a statement of a request that ended,
    // within 5 seconds of the kill and not after its 30 seconds.
    let entries = poll_until(
        left(killed_at + SETTLED_WITHIN),
        Duration::from_millis(100),
        || t.entries_of(&response),
        |found| {
            found
                .iter()
                .any(|e| e["operation"] == "query" && e["outcome"] != "unfinished")
                && found
                    .iter()
                    .any(|e| e["operation"] == "rollback" && e["outcome"] != "unfinished")
        },
    );
    // The request makes exactly one `query` (the sleeping statement); the
    // entry's `statement` has the marker as a bind parameter, so it is
    // found by its `operation`.
    let statement: Vec<&Value> = entries
        .iter()
        .filter(|e| e["operation"] == "query")
        .collect();
    match statement.as_slice() {
        [one] if one["outcome"] == "failed" && one["error"] == "request-ended" => {}
        _ => {
            return Err(format!(
                "expected one entry of the statement, `failed` with `error` `request-ended`, within {SETTLED_WITHIN:?} of the kill, got {} matching:\n{}",
                statement.len(),
                lines(&entries)
            ));
        }
    }

    // The transaction is rolled back: nothing in a transaction in Postgres,
    // nothing of what it wrote, and the host's own rollback entry.
    let still = wait_for_none(left(killed_at + SETTLED_WITHIN), || {
        in_transaction(&superuser, &database, &roles)
    });
    if !still.is_empty() {
        return Err(format!(
            "expected no session of the transaction's login left in a transaction within {SETTLED_WITHIN:?} of the kill, Postgres shows:\n{still:#?}"
        ));
    }
    let rows = t.rows_with(target, &kept);
    if rows != 0 {
        return Err(format!(
            "expected the row the transaction wrote to be rolled back, {rows} found"
        ));
    }
    let rolled_back = entries
        .iter()
        .any(|e| e["operation"] == "rollback" && e["error"] == "request-ended");
    if !rolled_back {
        return Err(format!(
            "expected the host's `rollback` entry with `error` `request-ended`, got:\n{}",
            lines(&entries)
        ));
    }

    ended_as_a_fault(vm, &application, pid, killed_at)
}

#[test]
fn a_statement_running_when_its_engine_process_is_killed_ends_as_one_of_a_request_that_ended() {
    // Not known: whether this holds every time (the first run's rounds all
    // showed the right entries but the test did not reach its later checks).
    // What it asks: the cause the program gives a statement lost with the
    // process is not known to be `request-ended` (the entry may never come,
    // or come after the statement's own 30 s, or say another cause), nor
    // that the transaction is rolled back at once. Worst case while red:
    // one `pg_sleep(30)` in the shared database's connection per round, the
    // request held 20 s at most; nothing allocates. Memory cap 768 MiB for
    // the program and its engine processes. Time: 5 rounds of a few
    // seconds. Each round's engine process is killed by the test, and the
    // program, its processes and the databases are ended by the rig when
    // the test ends, whatever happens.
    let _lock = locked();
    let t = Txs::start_with(&options());
    let rounds = 5;
    let failures: Vec<String> = (0..rounds)
        .filter_map(|round| {
            a_statement_round(&t, round)
                .err()
                .map(|e| format!("round {round}: {e}"))
        })
        .collect();
    every_round_passed(
        "a statement running when the process is killed",
        rounds,
        &failures,
    );
}

// ---- F3: an outbound call under way --------------------------------------

/// The entry of the request's `fetch`, when the Operation log has one that
/// is no longer `unfinished`, waiting until `deadline`.
fn fetch_entry(vm: &Vm, application: &str, request: &str, deadline: Instant) -> Option<Value> {
    poll_until(
        left(deadline),
        Duration::from_millis(100),
        || {
            blackbox::admin::every_entry(vm, &format!("application={application}"), 1000)
                .0
                .into_iter()
                .find(|e| {
                    e["request"].as_str() == Some(request)
                        && e["operation"] == "fetch"
                        && e["outcome"] != "unfinished"
                })
        },
        Option::is_some,
    )
}

/// What an entry says of how its call ended, for comparing and for the
/// failure.
fn ending_of(entry: &Value) -> Value {
    json!({
        "operation": entry["operation"],
        "outcome": entry["outcome"],
        "error": entry["error"],
    })
}

fn a_call_round(o: &Outbound, round: usize) -> Result<(), String> {
    let application = format!("call-fault-{round}");
    o.vm.install(&application, &fixture_bundle("outbound.js"));
    let vm = &o.vm;
    // A far server for each of the two requests: it answers nothing and
    // holds the call open; the call is under way until the request ends.
    let far = || {
        let origin = o.origin();
        o.allow(&origin.host());
        origin.always(Reply::never(Duration::from_secs(60)));
        origin
    };

    // (a) The request ends by itself with the call under way: the route
    // answers at once, not awaiting the call (the quickest way the fixture
    // offers; no kill).
    let origin_a = far();
    let by_itself = vm
        .request(&application, "/call-held")
        .as_user(&bob())
        .method("POST")
        .json(&json!({ "url": origin_a.url("/up"), "holdMs": 0 }))
        .timeout(REQUEST_PATIENCE)
        .try_send()
        .map_err(|e| format!("(a) expected the request to be answered, got no answer: {e}"))?;
    if by_itself.status != 200 {
        return Err(format!(
            "(a) expected `200` for the request that ends by itself, got\n{}",
            by_itself.describe()
        ));
    }
    let entry_a = fetch_entry(
        vm,
        &application,
        &by_itself.request_id(),
        Instant::now() + SETTLED_WITHIN,
    )
    .ok_or_else(|| {
        format!(
            "(a) expected an entry of `fetch` for the request that ended by itself within {SETTLED_WITHIN:?}, got none"
        )
    })?;

    // (b) The same route, held open, ended by `SIGKILL` of the engine
    // process once the call's `host-call` record is there and the far
    // server has taken the connection.
    let origin_b = far();
    let holder = alice();
    let mut trouble: Vec<String> = Vec::new();
    let (answered, killed_at, pid) = std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            let answer = vm
                .request(&application, "/call-held")
                .as_user(&holder)
                .method("POST")
                .json(&json!({ "url": origin_b.url("/up"), "holdMs": HOLD_MS }))
                .timeout(REQUEST_PATIENCE)
                .try_send();
            (answer, Instant::now())
        });
        let seen = poll_until(
            BEGUN_WITHIN,
            Duration::from_millis(20),
            || {
                vm.records()
                    .into_iter()
                    .filter(|r| {
                        event(r) == "host-call"
                            && application_of(r) == Some(application.as_str())
                            && user_of(r) == Some(holder.id.as_str())
                            && r["operation"] == "fetch"
                    })
                    .count()
            },
            |count| *count >= 1,
        );
        if seen == 0 {
            trouble.push(format!(
                "expected the `host-call` record of the `fetch` within {BEGUN_WITHIN:?}, got none"
            ));
        }
        let arrived = poll_until(
            BEGUN_WITHIN,
            Duration::from_millis(50),
            || origin_b.accepted(),
            |accepted| *accepted >= 1,
        );
        if arrived == 0 {
            trouble.push(format!(
                "expected the far server to take the call's connection within {BEGUN_WITHIN:?}, it took none"
            ));
        }
        let pid = match the_process(vm, &application) {
            Ok(pid) => {
                signal(pid, "KILL");
                Some(pid)
            }
            Err(e) => {
                trouble.push(e);
                None
            }
        };
        let killed_at = Instant::now();
        (
            sender
                .join()
                .unwrap_or_else(|_| (Err("the request thread panicked".to_owned()), killed_at)),
            killed_at,
            pid,
        )
    });
    if !trouble.is_empty() {
        return Err(trouble.join("\n"));
    }
    let pid = pid.ok_or_else(|| "no engine process was found".to_owned())?;
    let response = the_fixed_500(answered, killed_at)?;

    let entry_b = fetch_entry(
        vm,
        &application,
        &response.request_id(),
        killed_at + SETTLED_WITHIN,
    )
    .ok_or_else(|| {
        format!(
            "(b) expected an entry of `fetch` within {SETTLED_WITHIN:?} of the kill, got none; (a) says {}",
            ending_of(&entry_a)
        )
    })?;
    let (a, b) = (ending_of(&entry_a), ending_of(&entry_b));
    if a != b || entry_b["error"] == "body-failed" {
        return Err(format!(
            "expected the call lost with its process to end as the call of a request that ended by itself, and never `body-failed`:\n(a) {entry_a}\n(b) {entry_b}"
        ));
    }

    ended_as_a_fault(vm, &application, pid, killed_at)
}

#[test]
fn an_outbound_call_under_way_when_its_engine_process_is_killed_ends_as_that_of_a_request_that_ended()
 {
    // Not known: what words the entry of a call given up at its request's
    // end has (the contract says only "Everything ends with the request"),
    // so each round compares the call of a request that ends by itself
    // (`/call-held` answering at once, the call under way) with the same
    // route held 20 s and ended by `SIGKILL` of its engine process, once
    // the `fetch`'s `host-call` record is there and the far server has the
    // connection; they must agree and (b) must not be `body-failed`. Worst
    // case while red: the far server holds each call 60 s, the request 20 s
    // at most, and nothing allocates; memory cap 768 MiB for the program and
    // its engine processes. 5 rounds of a few seconds, each its own
    // Application and so its own process (no early-fall wait). Each round's
    // process is killed by the test; the far servers, the program and its
    // processes are ended when they are dropped, whatever happens.
    let _lock = locked();
    let mut setup = Setup::new(&OPEN_LOOPBACK);
    setup.options = setup.options.clone().memory_cap_mib(MEMORY_CAP_MIB);
    let o = setup.start(&[]);
    let rounds = 5;
    let failures: Vec<String> = (0..rounds)
        .filter_map(|round| {
            a_call_round(&o, round)
                .err()
                .map(|e| format!("round {round}: {e}"))
        })
        .collect();
    every_round_passed(
        "a call under way when the process is killed",
        rounds,
        &failures,
    );
}

// ---- T1: the engine process ends for its own code's memory ---------------
//
// "This holds however the process ends, its end for the memory its own code
// took included: 5 seconds after the process's end no entry of a request that
// was in flight in it is `unfinished`." The process is not killed by the
// test: the request's own code ends it, with `new Array(2**27).fill(0)` (one
// allocation of 1 GiB in one piece, which the engine ends its process for
// long before the process's 2 GiB, as `process_fault.rs`'s `/oom` does), 300
// ms after it started its operations (the code cannot see the program's log;
// the test checks afterwards that the `host-call` records stand before the
// process's end in the log). Worst case while red: the one 1 GiB allocation
// of a round, which the engine ends its process for, or at worst the program
// and its processes held by the rig's cap of 768 MiB; the operations are
// puts of streams that never yield and a statement that sleeps 30 s.

/// Waits for the `application-process-ended` record of `application`; its
/// moment is the one this is seen at (the entries are looked for within 5
/// seconds of it, the polling's 50 ms more at most).
fn the_end_for_memory(vm: &Vm, application: &str, pid: Option<u32>) -> Result<Instant, String> {
    let ended = poll_until(
        BEGUN_WITHIN,
        Duration::from_millis(50),
        || ended_of(vm, application),
        |found| !found.is_empty(),
    );
    let seen_at = Instant::now();
    let [record] = ended.as_slice() else {
        return Err(format!(
            "expected one `{}` record for {application:?} within {BEGUN_WITHIN:?}, got {ended:?}",
            engine::ENDED
        ));
    };
    if record["reason"] != "memory" {
        return Err(format!(
            "expected `reason` `memory` for a process ended for its own code's memory, got {record}"
        ));
    }
    if let Some(pid) = pid
        && record["process"].as_u64() != Some(u64::from(pid))
    {
        return Err(format!("expected the process {pid}, got {record}"));
    }
    Ok(seen_at)
}

/// Whether each of the application's `host-call` records of these
/// operations stands before its `application-process-ended` record in the
/// log, and there are at least `count`.
fn calls_before_the_end(
    vm: &Vm,
    application: &str,
    operations: &[&str],
    count: usize,
) -> Result<(), String> {
    let records = vm.records();
    let ended_at = records
        .iter()
        .position(|r| event(r) == engine::ENDED && application_of(r) == Some(application))
        .ok_or_else(|| "no end of the process in the log".to_owned())?;
    let before = records
        .iter()
        .take(ended_at)
        .filter(|r| {
            event(r) == "host-call"
                && application_of(r) == Some(application)
                && r["operation"]
                    .as_str()
                    .is_some_and(|o| operations.contains(&o))
        })
        .count();
    if before < count {
        return Err(format!(
            "expected {count} `host-call` records of {operations:?} before the process's end in the log, found {before}"
        ));
    }
    Ok(())
}

fn a_memory_put_round(s: &Storage, round: usize) -> Result<(), String> {
    let application = format!("puts-memory-{round}");
    let prefix = format!("memory-{round}");
    s.install(
        &application,
        "storage-stream-put.js",
        &[(MARKETING, "storage", "write")],
    );
    let writer = wanda().in_groups(&[FILE_WRITERS]);
    let vm = &s.vm;
    let (answer, seen_at) = std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            vm.request(&application, "/own-stream-puts-oom")
                .as_user(&writer)
                .method("POST")
                .json(&json!({ "resource": MARKETING, "keyPrefix": prefix, "count": PUTS }))
                .timeout(REQUEST_PATIENCE)
                .try_send()
        });
        let pid = processes_started(vm, &application)
            .first()
            .and_then(|p| u32::try_from(*p).ok());
        let seen_at = the_end_for_memory(vm, &application, pid);
        (
            sender
                .join()
                .unwrap_or_else(|_| Err("the request thread panicked".to_owned())),
            seen_at,
        )
    });
    let seen_at = seen_at?;
    let response = answer.map_err(|e| format!("expected the fixed `500`, got no answer: {e}"))?;
    if response.status != 500 {
        return Err(format!(
            "expected the fixed `500` for the request lost with its process, got\n{}",
            response.describe()
        ));
    }
    calls_before_the_end(vm, &application, &["storage.put"], PUTS)?;
    let id = response.request_id();
    let entries = poll_until(
        left(seen_at + SETTLED_WITHIN),
        Duration::from_millis(100),
        || entries_by_request(s, &id),
        |found| found.len() >= PUTS && found.iter().all(|e| e["outcome"] != "unfinished"),
    );
    let right = entries.len() == PUTS
        && entries.iter().all(|e| {
            e["operation"] == "storage.put"
                && e["outcome"] == "failed"
                && e["error"] == "request-ended"
        });
    if !right {
        return Err(format!(
            "expected {PUTS} entries of the request {id}, each `storage.put` `failed` with `error` `request-ended`, none `unfinished`, within {SETTLED_WITHIN:?} of the process's end, got {}:\n{}",
            entries.len(),
            lines(&entries)
        ));
    }
    if s.dir(MARKETING).join(&prefix).exists() {
        return Err(format!("expected nothing to land under {prefix:?}"));
    }
    Ok(())
}

#[test]
fn puts_being_carried_out_when_their_code_ends_its_engine_process_for_memory_are_not_left_unfinished()
 {
    // Red now: an entry of a request lost with a process that ended for
    // memory may be left `unfinished` (the program does not look at that end
    // as it does at a signal's), or say another cause. 10 rounds, a fresh
    // Application and process each (no early-fall wait: it is a first fall
    // for each); the request's own code ends the process, the test sends no
    // signal. Worst case: see the section's header; cap 768 MiB; the program
    // and its processes are ended by the rig when the test ends, whatever
    // happens.
    let _lock = locked();
    let s = Storage::ready_streams_with(&options());
    let rounds = 10;
    let failures: Vec<String> = (0..rounds)
        .filter_map(|round| {
            a_memory_put_round(&s, round)
                .err()
                .map(|e| format!("round {round}: {e}"))
        })
        .collect();
    every_round_passed(
        "puts carried out when the code ends its process",
        rounds,
        &failures,
    );
}

fn a_memory_statement_round(t: &Txs, round: usize) -> Result<(), String> {
    let application = format!("tx-memory-{round}");
    tx::install(t.vm(), &application, &[(RESOURCE, "write")]);
    let target = Target::Shared(RESOURCE);
    let user = wanda().in_groups(&[WRITERS, READERS]);
    let vm = t.vm();
    let kept = format!("kept-{}", token());
    let slow = format!("slow-{}", token());
    let steps = [
        begin(target, "write", "t"),
        execute_in("t", &insert_marker(target, &kept)),
        fire(&query_in("t", &slow_select(30.0, &slow))),
        sleep(300),
        json!({ "oom": true }),
    ];
    let (database, roles) = t.logins_of(target);
    let superuser = t.superuser_of(target);
    let (answer, seen_at) = std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            vm.request(&application, "/")
                .as_user(&user)
                .method("POST")
                .json(&json!({ "steps": steps }))
                .timeout(REQUEST_PATIENCE)
                .try_send()
        });
        let pid = poll_until(
            BEGUN_WITHIN,
            Duration::from_millis(20),
            || processes_started(vm, &application).first().copied(),
            Option::is_some,
        )
        .and_then(|p| u32::try_from(p).ok());
        let seen_at = the_end_for_memory(vm, &application, pid);
        (
            sender
                .join()
                .unwrap_or_else(|_| Err("the request thread panicked".to_owned())),
            seen_at,
        )
    });
    let seen_at = seen_at?;
    let response = answer.map_err(|e| format!("expected the fixed `500`, got no answer: {e}"))?;
    if response.status != 500 {
        return Err(format!(
            "expected the fixed `500` for the request lost with its process, got\n{}",
            response.describe()
        ));
    }
    calls_before_the_end(vm, &application, &["query"], 1)?;
    let entries = poll_until(
        left(seen_at + SETTLED_WITHIN),
        Duration::from_millis(100),
        || t.entries_of(&response),
        |found| {
            found.iter().any(|e| e["operation"] == "rollback")
                && found.iter().all(|e| e["outcome"] != "unfinished")
        },
    );
    if let Some(open) = entries.iter().find(|e| e["outcome"] == "unfinished") {
        return Err(format!(
            "expected no entry `unfinished` {SETTLED_WITHIN:?} after the process's end, got {open}:\n{}",
            lines(&entries)
        ));
    }
    let statements: Vec<&Value> = entries
        .iter()
        .filter(|e| e["operation"] == "query")
        .collect();
    match statements.as_slice() {
        [one] if one["outcome"] == "failed" && one["error"] == "request-ended" => {}
        _ => {
            return Err(format!(
                "expected one `query` entry (the sleeping statement), `failed` with `error` `request-ended`, got {} :\n{}",
                statements.len(),
                lines(&entries)
            ));
        }
    }
    if !entries
        .iter()
        .any(|e| e["operation"] == "rollback" && e["error"] == "request-ended")
    {
        return Err(format!(
            "expected the host's `rollback` entry with `error` `request-ended`, got:\n{}",
            lines(&entries)
        ));
    }
    let still = wait_for_none(left(seen_at + SETTLED_WITHIN), || {
        in_transaction(&superuser, &database, &roles)
    });
    if !still.is_empty() {
        return Err(format!(
            "expected no session of the transaction's login left in a transaction within {SETTLED_WITHIN:?} of the process's end, Postgres shows:\n{still:#?}"
        ));
    }
    let rows = t.rows_with(target, &kept);
    if rows != 0 {
        return Err(format!(
            "expected the row the transaction wrote to be rolled back, {rows} found"
        ));
    }
    Ok(())
}

#[test]
fn a_statement_running_when_its_code_ends_its_engine_process_for_memory_is_not_left_unfinished() {
    // Red now: as the puts' test above, for a statement running in a
    // transaction (`pg_sleep(30)` in the shared database, which must be
    // stopped and rolled back within 5 seconds of the process's end, not
    // after its 30). 5 rounds, a fresh Application each; the request's own
    // code ends the process 300 ms after the statement was started. Worst
    // case: one `pg_sleep(30)` a round and the allocation of the section's
    // header; cap 768 MiB; ended by the rig when the test ends.
    let _lock = locked();
    let t = Txs::start_with(&options());
    let rounds = 5;
    let failures: Vec<String> = (0..rounds)
        .filter_map(|round| {
            a_memory_statement_round(&t, round)
                .err()
                .map(|e| format!("round {round}: {e}"))
        })
        .collect();
    every_round_passed(
        "a statement running when the code ends its process",
        rounds,
        &failures,
    );
}

/// Hold the old operations' final log writes until two Users have work
/// in the replacement process. Even while red, only four requests have
/// two calls of 8 MiB outstanding (the Application's 64 MiB share), each
/// statement sleeps at most eight seconds and the program has the usual cap.
#[test]
fn late_cancellation_of_full_argument_reservations_leaves_the_replacement_serving_its_users() {
    use blackbox::expect::assert_whoami;
    use blackbox::host_call::{APP, CALL_BOUND, Calls, assert_taken, call, quick, sleeper, times};
    use blackbox::people::{ann, carol, dana};
    use blackbox::wait::eventually_every;

    let _lock = locked();
    let h = Calls::start_capped(MEMORY_CAP_MIB);
    let vm = &h.own.vm;
    let old = engine::engine_of(vm, APP);
    let sleepers = json!({"calls":[times(sleeper(8, CALL_BOUND), 2)]});
    let who = call("whoami", json!({"undefined":true}));
    let fresh = json!({"held":[who], "settleMs":1000, "awaitHeld":true,
                       "after":[quick(CALL_BOUND), who]});
    let poll = Duration::from_millis(20);
    let (lost, served) = std::thread::scope(|scope| {
        let old_work = [alice(), bob(), carol(), dana()].map(|user| {
            scope.spawn(|| {
                let response = h.send(&user, "/together", &sleepers);
                (user, response)
            })
        });
        assert!(eventually_every(BEGUN_WITHIN, poll, || {
            h.own
                .log()
                .iter()
                .filter(|e| e["operation"] == "query" && e["outcome"] == "unfinished")
                .count()
                == 8
        }));
        // Only this test's platform database. Do not wait on a
        // connection left idle if a sender fails while the lock is held.
        let log = blackbox::admin::platform_sql(vm);
        log.batch("BEGIN; SET LOCAL lock_timeout='2s'; SET LOCAL idle_in_transaction_session_timeout='7s'");
        assert_eq!(
            log.batch("SELECT 1 FROM operation_log WHERE operation = 'query' FOR UPDATE")
                .len(),
            8
        );
        engine::signal_engine(vm, old, "KILL");
        let ended = engine::wait_for_ended(vm, APP, 1, ANSWERED_WITHIN);
        assert_eq!(ended[0]["requests"], old_work.len());
        let (probe, _) =
            engine::get_honouring_retry_after(vm, APP, "/", &ann(), SETTLED_WITHIN).unwrap();
        probe.expect_status(200);
        let new_work = [ann(), wanda()].map(|user| {
            scope.spawn(|| {
                let response = h.send(&user, "/hold", &fresh);
                (user, response)
            })
        });
        let overlapping = eventually_every(Duration::from_secs(2), poll, || {
            let calls = host_calls(vm, APP, &["whoami"]);
            [ann(), wanda()]
                .iter()
                .all(|u| calls.iter().any(|r| r["user"] == u.id))
                && new_work.iter().all(|request| !request.is_finished())
                && log
                    .value(
                        "SELECT 1 FROM pg_stat_activity WHERE datname = current_database()
                    AND pg_backend_pid() = ANY(pg_blocking_pids(pid)) LIMIT 1",
                    )
                    .is_some()
        });
        log.batch("ROLLBACK");
        assert!(
            overlapping,
            "old operations should be settling while the replacement serves"
        );
        (
            old_work.map(|t| t.join().unwrap()),
            new_work.map(|t| t.join().unwrap()),
        )
    });
    for (user, response) in lost {
        assert_eq!(response.status, 500);
        let entries = h.own.entries_of(&response);
        assert_eq!(entries.len(), 2);
        for entry in entries {
            assert_eq!(entry["user"], user.id);
            assert_eq!(entry["outcome"], "failed");
            assert_eq!(entry["error"], "request-ended");
        }
    }
    for (user, response) in served {
        let body = response.expect_status(200).json();
        for result in [&body["heldAll"][0], &body["after"][1]] {
            assert_whoami(
                &result["answer"],
                &user,
                APP,
                1,
                &response.request_id(),
                "replacement",
            );
        }
        assert_taken(
            &body["after"][0],
            "query",
            "large arguments after interruption",
        );
        let entries = h.own.entries_of(&response);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["user"], user.id);
        assert_eq!(entries[0]["outcome"], "allowed");
    }
    let started = processes_started(vm, APP);
    assert_eq!(started.len(), 2);
    assert_ne!(started[0], started[1]);
    assert_eq!(u64::from(engine::engine_of(vm, APP)), started[1]);
}
