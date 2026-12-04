//! What the program holds of results at once (CONTRACT.md, "Limits per
//! request: What the program holds of results at once"): a statement's
//! result is held from its first row until its answer is handed to the
//! engine process; at most 256 MiB in the program and 64 MiB for one
//! Application (its share), counted as `statement-size` counts; a
//! statement whose next row would pass either is ended and answered
//! `unavailable`, its entry `failed` `unavailable`, `share-full` `results`
//! for the share (none for the program's bound), not in the entry's
//! `limits`; a statement in a transaction counts as one outside does (and
//! the transaction is rolled back). A result's answer is one message of at
//! most 64 MiB as JSON: past it, `limit` `bytes`, entry `failed` `bytes`,
//! and the next call is served. Measured: an Application at its whole
//! share keeps the program within 512 MiB of what it was, and back within
//! 64 MiB once its statements have ended.
//!
//! The statements run on the shared database (`Txs`: `devops` and `ro`
//! for A, each a Resource with its own read connections, so that ten
//! statements of A run at once; for the program's bound six more
//! Resources, `results_r0` to `results_r5`, over the same database). A
//! statement "that sends 7 MiB and then waits" is seven rows of 1 MiB and
//! an eighth that sleeps. The fixture (`transactions.js`, `summed`) answers
//! a count of what it got, not the rows. The program's memory is its
//! `VmRSS` in `/proc` (`blackbox::body::memory_of`, as
//! `host_call_refused_bodies.rs` reads it), sampled every 50 ms.
//!
//! One program at a time ([`locked`]), its memory (and its engine
//! processes') capped at 2 GiB. Worst case while red (no bound on results
//! today, each result written whole first): the program bound's test holds
//! 37 results of 7 MiB at once (about 260 MiB in the program, as much
//! again in four engine processes as text); the frame's test makes the
//! program write a message of 96 MiB for a result of 16 MiB of control
//! characters (the call's exchange is then broken off today).

use std::thread;
use std::time::{Duration, Instant};

use blackbox::admin;
use blackbox::body::memory_of;
use blackbox::limits::set;
use blackbox::memory_cap::locked;
use blackbox::people::wanda;
use blackbox::records::event;
use blackbox::scenario::{READERS, RESOURCE, WRITERS};
use blackbox::transactions::{APP, RO, Target, Txs, VIEWER, begin, install, outside, query_in};
use blackbox::wait;
use serde_json::{Value, json};

const MIB: usize = 1024 * 1024;

/// How long a statement that holds its result waits after its rows.
const WAITS: u32 = 8;

fn start() -> Txs {
    Txs::start_with(&admin::options().memory_cap_mib(2048))
}

/// A statement that sends `rows` rows of `row_bytes` and then waits
/// `waits` seconds in the database.
fn sending(rows: usize, row_bytes: usize, waits: u32) -> String {
    format!(
        "select case when g = {last} then (select pg_sleep({waits}))::text else repeat('x', {row_bytes}) end as s from generate_series(1, {last}) g",
        last = rows + 1
    )
}

/// `step` answered summed (`transactions.js`).
fn summed(mut step: Value) -> Value {
    step["summed"] = json!(true);
    step
}

/// Sends `statements` as requests of `application` at once (one request
/// each, so that no request holds more than one result), `gap` between
/// them; each request's response and its one answer.
fn at_once(
    t: &Txs,
    application: &str,
    statements: &[Vec<Value>],
    gap: Duration,
) -> Vec<(blackbox::Response, Value)> {
    thread::scope(|scope| {
        let handles: Vec<_> = statements
            .iter()
            .map(|steps| {
                let handle = scope.spawn(move || {
                    let response =
                        t.send(&wanda().in_groups(&[WRITERS, READERS]), application, steps);
                    let answer = response.json()["answers"]
                        .as_array()
                        .and_then(|a| a.last().cloned())
                        .unwrap_or(Value::Null);
                    (response, answer)
                });
                blackbox::wait::rounds(1, gap, |_| {});
                handle
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    })
}

fn is_unavailable(answer: &Value) -> bool {
    answer["error"]["kind"] == "unavailable"
}

/// The `share-full` records of `application` with `what` `results`.
fn share_full(t: &Txs, application: &str) -> usize {
    t.vm()
        .records()
        .iter()
        .filter(|r| {
            event(r) == "share-full" && r["application"] == application && r["what"] == "results"
        })
        .count()
}

/// Fails unless exactly one of `answered` is `unavailable` and the others
/// are seven rows of 1 MiB and the eighth; returns the unavailable one.
fn the_one_unavailable(
    answered: &[(blackbox::Response, Value)],
    context: &str,
) -> blackbox::Response {
    let unavailable: Vec<&(blackbox::Response, Value)> =
        answered.iter().filter(|(_, a)| is_unavailable(a)).collect();
    let answers: Vec<&Value> = answered.iter().map(|(_, a)| a).collect();
    assert_eq!(
        unavailable.len(),
        1,
        "{context}: exactly one statement past the share is `unavailable`, got {answers:?}"
    );
    for (_, answer) in answered.iter().filter(|(_, a)| !is_unavailable(a)) {
        assert_eq!(
            answer["ok"]["rows"], 8,
            "{context}: the others answered their rows when they ended: {answer}"
        );
    }
    unavailable[0].0.clone()
}

/// Fails unless the request `response` answers has a `query` entry
/// `failed` `unavailable` with no `limits` of it.
fn assert_entry_unavailable(t: &Txs, response: &blackbox::Response, context: &str) {
    let entries = t.entries_eventually(response, 1);
    let entry = entries
        .iter()
        .find(|e| e["operation"] == "query")
        .unwrap_or_else(|| panic!("{context}: no `query` entry: {entries:?}"));
    assert_eq!(
        (&entry["outcome"], &entry["error"]),
        (&json!("failed"), &json!("unavailable")),
        "{context}: {entry}"
    );
}

/// Ten statements of A at once, five on each of its two Resources, as
/// `steps_of` makes the steps of one.
fn ten_of_a(steps_of: impl Fn(Target<'static>) -> Vec<Value>) -> Vec<Vec<Value>> {
    (0..10)
        .map(|n| {
            let target = if n % 2 == 0 {
                Target::Shared(RESOURCE)
            } else {
                Target::Shared(RO)
            };
            steps_of(target)
        })
        .collect()
}

/// Red now: every statement is answered. Worst case while red: ten results
/// of 7 MiB held at once (70 MiB in the program).
#[test]
fn the_tenth_statement_of_7_mib_at_once_is_unavailable_while_another_application_is_served() {
    let _lock = locked();
    let t = start();
    let statement = sending(7, MIB, WAITS);
    let a = ten_of_a(|target| vec![summed(outside("query", target, &statement))]);
    let (answered, b) = thread::scope(|scope| {
        let a = scope.spawn(|| at_once(&t, APP, &a, Duration::from_millis(50)));
        // B beside it, while A holds its results: 7 MiB, no wait.
        blackbox::wait::rounds(1, Duration::from_secs(2), |_| {});
        let began = Instant::now();
        let b = t.send(
            &wanda().in_groups(&[WRITERS, READERS]),
            VIEWER,
            &[summed(outside(
                "query",
                Target::Shared(RESOURCE),
                &sending(7, MIB, 0),
            ))],
        );
        let took = began.elapsed();
        (a.join().unwrap(), (b, took))
    });
    let (b_response, b_took) = b;
    assert_eq!(
        b_response.json()["answers"][0]["ok"]["rows"],
        8,
        "B's statement of 7 MiB answered meanwhile: {}",
        b_response.describe()
    );
    assert!(
        b_took < Duration::from_secs(3),
        "B at once, took {b_took:?}"
    );
    let refused = the_one_unavailable(&answered, "outside a transaction");
    assert_entry_unavailable(&t, &refused, "outside a transaction");
    assert_eq!(share_full(&t, APP), 1, "one `share-full` `results` for A");
    // A's next is served.
    let next = t.send(
        &wanda().in_groups(&[WRITERS, READERS]),
        APP,
        &[summed(outside(
            "query",
            Target::Shared(RESOURCE),
            &sending(7, MIB, 0),
        ))],
    );
    assert_eq!(
        next.json()["answers"][0]["ok"]["rows"],
        8,
        "A's next statement served: {}",
        next.describe()
    );
}

/// Red now: every statement is answered. Worst case while red: as above.
#[test]
fn a_statement_in_a_transaction_counts_as_one_outside_does() {
    let _lock = locked();
    let t = start();
    let statement = sending(7, MIB, WAITS);
    let a = ten_of_a(|target| {
        vec![
            begin(target, "read", "t"),
            summed(query_in("t", &statement)),
        ]
    });
    let answered = at_once(&t, APP, &a, Duration::from_millis(50));
    let refused = the_one_unavailable(&answered, "in transactions");
    assert_entry_unavailable(&t, &refused, "in a transaction");
    assert_eq!(share_full(&t, APP), 1, "one `share-full` `results` for A");
}

/// Red now: the fifth Application's statement is answered. Worst case
/// while red: 37 results of 7 MiB at once (about 260 MiB in the program).
#[test]
fn four_applications_at_their_share_fill_the_program_and_a_fifth_is_unavailable() {
    let _lock = locked();
    let t = start();
    let resources: Vec<String> = (0..6).map(|n| format!("results_r{n}")).collect();
    for name in &resources {
        t.scenario.register(name);
        t.scenario.grant(name, READERS, "read");
    }
    let names: Vec<String> = (0..5).map(|n| format!("results-{n}")).collect();
    let declared: Vec<(&str, &str)> = resources.iter().map(|r| (r.as_str(), "read")).collect();
    for name in &names {
        install(t.vm(), name, &declared);
    }
    let statement = sending(7, MIB, WAITS);
    let mut at_share = Vec::new();
    for (n, _) in names.iter().take(4).enumerate() {
        let steps: Vec<Vec<Value>> = (0..9)
            .map(|k| {
                vec![summed(outside(
                    "query",
                    Target::Shared(resources[(n * 9 + k) % 6].as_str()),
                    &statement,
                ))]
            })
            .collect();
        at_share.push(steps);
    }
    let (held, fifth) = thread::scope(|scope| {
        let held: Vec<_> = names
            .iter()
            .take(4)
            .zip(&at_share)
            .map(|(name, steps)| {
                let t = &t;
                scope.spawn(move || at_once(t, name, steps, Duration::from_millis(20)))
            })
            .collect();
        blackbox::wait::rounds(1, Duration::from_secs(3), |_| {});
        let fifth = t.send(
            &wanda().in_groups(&[WRITERS, READERS]),
            &names[4],
            &[summed(outside(
                "query",
                Target::Shared(resources[0].as_str()),
                &sending(7, MIB, 0),
            ))],
        );
        let held: Vec<_> = held.into_iter().map(|h| h.join().unwrap()).collect();
        (held, fifth)
    });
    for (n, answered) in held.iter().enumerate() {
        assert!(
            answered.iter().all(|(_, a)| a["ok"]["rows"] == 8),
            "the {n}th Application's nine statements within its share are answered: {:?}",
            answered.iter().map(|(_, a)| a).collect::<Vec<_>>()
        );
    }
    let answer = &fifth.json()["answers"][0];
    assert!(
        is_unavailable(answer),
        "the fifth Application's statement past the program's 256 MiB is `unavailable`, got {answer}"
    );
    assert_entry_unavailable(&t, &fifth, "the fifth Application");
    assert_eq!(
        share_full(&t, &names[4]),
        0,
        "no `share-full` for the program's bound"
    );
}

/// The program's `VmRSS`, sampled every 50 ms while `during` runs: before,
/// the most, and what `during` gave.
fn rss_during<T>(pid: u32, during: impl FnOnce() -> T) -> (u64, u64, T) {
    let before = memory_of(pid, "VmRSS");
    let done = std::sync::atomic::AtomicBool::new(false);
    let (most, value) = thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut most = before;
            wait::forever(Duration::from_millis(50), || {
                most = most.max(memory_of(pid, "VmRSS"));
                done.load(std::sync::atomic::Ordering::Relaxed)
                    .then_some(())
            });
            most
        });
        let value = during();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        (sampler.join().unwrap(), value)
    });
    (before, most, value)
}

/// Passes now (log o3-results.log): eight results of 8 MiB at once. Worst case while red: 64
/// MiB of results held, the 512 MiB the sentence allows.
#[test]
fn an_application_at_its_whole_share_of_results_keeps_the_program_within_512_mib() {
    let _lock = locked();
    let t = start();
    // Eight rows of 1 MiB less 1 KiB: within `statement-size` 8.
    let statement = sending(8, MIB - 1024, WAITS);
    let eight: Vec<Vec<Value>> = (0..8)
        .map(|n| {
            let target = if n % 2 == 0 {
                Target::Shared(RESOURCE)
            } else {
                Target::Shared(RO)
            };
            vec![summed(outside("query", target, &statement))]
        })
        .collect();
    let pid = t.vm().pid();
    let (before, most, answered) =
        rss_during(pid, || at_once(&t, APP, &eight, Duration::from_millis(20)));
    assert!(
        answered.iter().all(|(_, a)| a["ok"]["rows"] == 9),
        "the eight answered: {:?}",
        answered.iter().map(|(_, a)| a).collect::<Vec<_>>()
    );
    let rise = most.saturating_sub(before);
    assert!(
        rise <= 512 * 1024 * 1024,
        "the program's memory no more than 512 MiB above what it was while A held its share: it rose {} MiB",
        rise / 1024 / 1024
    );
    let back = wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(200),
        || memory_of(pid, "VmRSS"),
        |now| now.saturating_sub(before) <= 64 * 1024 * 1024,
    );
    assert!(
        back.saturating_sub(before) <= 64 * 1024 * 1024,
        "after they ended, the program back within 64 MiB of what it was: {} MiB above",
        back.saturating_sub(before) / 1024 / 1024
    );
}

/// 8 MiB (less 1 KiB) of `chr(1)` in rows of 1 MiB: 48 MiB as JSON, within
/// the 64 MiB of a message. Passes now (log o3-results.log).
#[test]
fn a_result_of_8_mib_of_control_characters_is_answered_whole_with_the_defaults() {
    let _lock = locked();
    let t = start();
    let response = t.send(
        &wanda().in_groups(&[WRITERS, READERS]),
        APP,
        &[summed(outside(
            "query",
            Target::Shared(RESOURCE),
            "select repeat(chr(1), 1048576 - 128) as s from generate_series(1, 8)",
        ))],
    );
    let answer = &response.json()["answers"][0];
    assert_eq!(
        (&answer["ok"]["rows"], &answer["ok"]["chars"]),
        (&json!(8), &json!(8 * (MIB - 128))),
        "{}",
        response.describe()
    );
    assert_eq!(
        (&answer["ok"]["first"], &answer["ok"]["last"]),
        (&json!(1), &json!(1)),
        "the code reads `chr(1)` back: {answer}"
    );
}

/// With `statement-size` 16: 16 MiB (less 2 KiB) of `chr(1)`, 96 MiB as
/// JSON, past a message's 64 MiB: `limit` `bytes`, the entry `failed`
/// `bytes`, and the next call of the same request served. Red now (run
/// 2026-12-04, log o3-results.log): answered `unavailable`, not `limit`
/// `bytes` (the next call was served).
#[test]
fn a_result_whose_json_passes_64_mib_is_limit_bytes_and_the_next_call_is_served() {
    let _lock = locked();
    let t = start();
    set(t.vm(), "statement-size", 16);
    let response = t.send(
        &wanda().in_groups(&[WRITERS, READERS]),
        APP,
        &[
            summed(outside(
                "query",
                Target::Shared(RESOURCE),
                "select repeat(chr(1), 1048576 - 128) as s from generate_series(1, 16)",
            )),
            outside("query", Target::Shared(RESOURCE), "select 1 as one"),
        ],
    );
    assert_eq!(response.status, 200, "{}", response.describe());
    let answers = response.json()["answers"].clone();
    assert_eq!(
        (&answers[0]["error"]["kind"], &answers[0]["error"]["limit"]),
        (&json!("limit"), &json!("bytes")),
        "{}",
        response.describe()
    );
    assert!(
        answers[1]["ok"].is_object(),
        "the next call of the same request served: {}",
        answers[1]
    );
    let entries = t.entries_eventually(&response, 2);
    let first = entries
        .iter()
        .find(|e| e["outcome"] != "allowed")
        .unwrap_or_else(|| panic!("no entry that is not `allowed`: {entries:?}"));
    assert_eq!(
        (&first["outcome"], &first["error"]),
        (&json!("failed"), &json!("bytes")),
        "{first}"
    );
}
