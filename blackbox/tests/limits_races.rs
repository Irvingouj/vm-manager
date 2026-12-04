//! The races between a request's end and what it left under way, from
//! outside, by many tries (CONTRACT.md, "Limits per request: The races
//! between a request's end and what it left under way": "From outside"):
//!
//! - a call made in the same turn as the response, a thousand times, some
//!   requests at once, with a statement that is short but not instant and
//!   with `pg_sleep(20)`: each call is one Operation log entry (`allowed`,
//!   or `failed` `request-ended`, none `unfinished` 3 seconds after the
//!   last response) or one refusal `no-request`; nothing of
//!   them runs 3 seconds after; a request that awaits a statement of its
//!   own meanwhile is answered its own rows;
//! - what the program held is given back: after 100 requests that each
//!   left 64 calls behind, a request makes 1,024 calls at once and none is
//!   `calls`, calls of 16 MiB in all at once and none is `arguments`, and
//!   256 statements of other requests at once that each end at once
//!   (`select 1 as one`), half on each database, are all answered their
//!   row (and before anything was left behind, the harness's own check
//!   that the measure works);
//! - a read of `history` left behind is given up: a key column whose type
//!   is a domain with a check that sleeps makes the read slow in the own
//!   database; it is gone 3 seconds after the response, its entry `failed`
//!   `request-ended`.
//!
//! What a `no-request` refusal leaves that a test can count: one
//! `host-call` record in the program's log ("refused `no-request` as any
//! call with no request in flight is (the program's `host-call` record says
//! so)"; "What else the log records": `request` (or null), `application`,
//! `operation`, `outcome`, `reason`). Its Operation log entry, if it has
//! one, is written beside the answer and may be dropped ("The Operation
//! log": "An entry for a refusal made with no request in flight ... may be
//! dropped when the program is saturated"), so it is not counted. The count
//! is the `host-call` records of [`APP`] with `reason` `no-request`
//! (nothing else of these tests makes a call with no request in flight)
//! and the entries that are not such a refusal.
//!
//! Not covered here: a Storage `put` and an outbound call among the 64
//! calls each request leaves behind. The rig has no Application that holds
//! a shared database, an own database, a Storage Resource and a listed
//! outbound host at once (`Txs`, `Storage` and `outbound::listed` are three
//! programs); both were given up at a request's end before this ticket
//! ("Storage", "Outbound calls").
//!
//! One program of this file at a time ([`locked`]), its memory capped at
//! 768 MiB as the hostile files do. Worst case while red: each statement
//! left behind runs on for its `statement-time` (10 s), the ones past the
//! pool's connections and the 256 database operations under way waiting
//! behind them (6,400 calls of the second test, about 10 s × 6,400 over the
//! pool), each holding a connection and its place; the requests answer at
//! once all the same, and the checks fail at their 6 s; no memory to speak
//! of (the calls are small, the 16 MiB of the one request is made in the
//! engine and sent once).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use blackbox::VmOptions;
use blackbox::admin;
use blackbox::memory_cap::locked;
use blackbox::operations_share::{self, Fill, assert_held_answered, hold_64};
use blackbox::own_database::Migration;
use blackbox::people::wanda;
use blackbox::records::event;
use blackbox::scenario::{READERS, RESOURCE, WRITERS};
use blackbox::shared_database::token;
use blackbox::transactions::{
    APP, Target, Txs, begin, fire, outside, query_in, sleep, step, together,
};
use blackbox::wait;
use serde_json::{Value, json};

/// "Within 3 seconds", with room for a loaded machine.
const GIVEN_UP_WITHIN: Duration = Duration::from_secs(6);

/// The Groups the requests are made with: wanda may write `devops`.
const GROUPS: [&str; 2] = [WRITERS, READERS];

const OWN: Target<'static> = Target::Own("application");
const SHARED: Target<'static> = Target::Shared(RESOURCE);

const MIB: usize = 1024 * 1024;

/// `0009_napping`: `nap(v)` sleeps 20 s for the value `slow-key` and is
/// true; the domain `napkey` is text that `nap` checks; `napping` is keyed
/// by it (captured, as every table a migration makes).
fn napping() -> Migration {
    Migration::new(
        "0009_napping",
        &[
            r#"CREATE FUNCTION "nap"("v" text) RETURNS boolean LANGUAGE plpgsql AS $f$
BEGIN
  IF "v" = 'slow-key' THEN PERFORM pg_sleep(20); END IF;
  RETURN true;
END $f$;"#,
            r#"CREATE DOMAIN "napkey" AS text CHECK ("nap"(VALUE));"#,
            r#"CREATE TABLE "napping" ("k" "napkey" PRIMARY KEY NOT NULL, "v" text);"#,
        ],
    )
}

fn start() -> Txs {
    Txs::start_with_migrations(&VmOptions::new().memory_cap_mib(768), &[napping()])
}

/// A statement with `name` as its column's name (an entry's `statement`
/// holds no values, the names stay), sleeping `seconds`.
fn named_sleep(name: &str, seconds: f64) -> String {
    format!("select 1 as \"{name}\" from pg_sleep({seconds})")
}

/// Fails unless nothing with `marker` runs in the database of `target`
/// within [`GIVEN_UP_WITHIN`] of `since`.
fn assert_nothing_runs(t: &Txs, target: Target<'_>, marker: &str, since: Instant, context: &str) {
    let still = wait::poll_until(
        GIVEN_UP_WITHIN.saturating_sub(since.elapsed()),
        Duration::from_millis(100),
        || t.running(target, marker),
        Vec::is_empty,
    );
    assert!(
        still.is_empty(),
        "{context}: expected nothing running {:?} after the last response, Postgres shows {} statements, the first:\n{:?}",
        since.elapsed(),
        still.len(),
        still.first()
    );
}

/// The entries of [`APP`]'s Operation log made by these requests.
fn entries_of_requests(t: &Txs, requests: &HashSet<String>) -> Vec<Value> {
    let (entries, _) = admin::every_entry(t.vm(), &format!("application={APP}"), 1000);
    entries
        .into_iter()
        .filter(|e| e["request"].as_str().is_some_and(|r| requests.contains(r)))
        .collect()
}

/// The `host-call` records of [`APP`] refused `no-request`.
fn no_request_records(t: &Txs) -> usize {
    t.vm()
        .records()
        .iter()
        .filter(|r| {
            event(r) == "host-call" && r["application"] == APP && r["reason"] == "no-request"
        })
        .count()
}

/// A thousand requests, eight at once, each making one `query` of the own
/// database in the same turn as its response (fired, not awaited, the
/// last thing before the answer), the statement sleeping `seconds`;
/// meanwhile a request that awaits a statement of its own, again and
/// again, is answered its own marker.
fn a_thousand_calls_in_the_same_turn_as_the_response(seconds: f64, context: &str) {
    let _lock = locked();
    let t = start();
    let user = wanda().in_groups(&GROUPS);
    let prefix = format!("race-{}", token());
    let done = AtomicBool::new(false);
    let (requests, awaited) = thread::scope(|scope| {
        let mine = scope.spawn(|| {
            let mut rounds = 0_usize;
            while !done.load(Ordering::Relaxed) {
                let marker = format!("mine-{}-{rounds}", token());
                let (_, answers) = t.run(
                    &user,
                    APP,
                    &[outside("query", OWN, &format!("select '{marker}' as m"))],
                );
                assert_eq!(
                    answers[0]["ok"]["rows"],
                    json!([[marker]]),
                    "{context}: the request that awaits its own statement is answered its own rows, got {}",
                    answers[0]
                );
                rounds += 1;
            }
            rounds
        });
        let lanes: Vec<_> = (0..8)
            .map(|lane| {
                let (t, user, prefix) = (&t, &user, &prefix);
                scope.spawn(move || {
                    (0..125)
                        .map(|n| {
                            let name = format!("{prefix}-{lane}-{n}");
                            let response = t.send(
                                user,
                                APP,
                                &[fire(&outside("query", OWN, &named_sleep(&name, seconds)))],
                            );
                            assert_eq!(response.status, 200, "{}", response.describe());
                            response.request_id()
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let requests: HashSet<String> = lanes
            .into_iter()
            .flat_map(|lane| lane.join().unwrap())
            .collect();
        done.store(true, Ordering::Relaxed);
        (requests, mine.join().unwrap())
    });
    let last = Instant::now();
    assert_eq!(requests.len(), 1000, "the harness's own check");
    assert!(awaited > 0, "the harness's own check: no awaited round ran");
    assert_nothing_runs(&t, OWN, &prefix, last, context);
    // None `unfinished` 3 seconds after the last response, and the
    // entries and the refusals together a thousand.
    let entries = wait::poll_until(
        GIVEN_UP_WITHIN.saturating_sub(last.elapsed()),
        Duration::from_millis(200),
        || entries_of_requests(&t, &requests),
        |entries| {
            entries.iter().all(|e| e["outcome"] != "unfinished")
                && entries.len() + no_request_records(&t) >= 1000
        },
    );
    // A `no-request` refusal is counted by its record, not by an entry.
    let entries: Vec<Value> = entries
        .into_iter()
        .filter(|e| !(e["outcome"] == "refused" && e["reason"] == "no-request"))
        .collect();
    let mut per_request: HashMap<&str, usize> = HashMap::new();
    let mut outcomes: HashMap<String, usize> = HashMap::new();
    for entry in &entries {
        *per_request
            .entry(entry["request"].as_str().unwrap_or_default())
            .or_default() += 1;
        let outcome = format!("{} {}", entry["outcome"], entry["error"]);
        *outcomes.entry(outcome).or_default() += 1;
        let given_up = entry["outcome"] == "failed" && entry["error"] == "request-ended";
        assert!(
            entry["outcome"] == "allowed" || given_up,
            "{context}: expected each entry `allowed` or `failed` `request-ended`, got {entry}"
        );
        assert_eq!(entry["operation"], "query", "{context}: {entry}");
    }
    let twice: Vec<_> = per_request.iter().filter(|(_, n)| **n > 1).collect();
    assert!(
        twice.is_empty(),
        "{context}: one call a request, so one entry at most, got {twice:?}"
    );
    let refused = no_request_records(&t);
    assert_eq!(
        entries.len() + refused,
        1000,
        "{context}: every call is one entry or one `no-request` refusal: {} entries ({outcomes:?}) and {refused} refusals",
        entries.len()
    );
}

/// Passes now (run 2026-12-04, log j5-limits_races.log).
#[test]
fn a_short_statement_made_in_the_same_turn_as_the_response_a_thousand_times() {
    a_thousand_calls_in_the_same_turn_as_the_response(0.02, "a short statement");
}

/// Passes now (run 2026-12-04, log j5-limits_races.log).
#[test]
fn a_sleep_of_20_seconds_made_in_the_same_turn_as_the_response_a_thousand_times() {
    a_thousand_calls_in_the_same_turn_as_the_response(20.0, "pg_sleep(20)");
}

/// The 64 calls one request leaves behind, sixteen of each kind the rig
/// has in one Application: a statement on the shared database, one on the
/// own database, one in a transaction of the own database (begun and
/// awaited first), and a read of `history`.
fn sixty_four_left_behind(prefix: &str, request: usize) -> Vec<Value> {
    let mut steps = vec![begin(OWN, "write", "t")];
    for i in 0..16 {
        let name = |kind: &str| format!("{prefix}-{request}-{kind}-{i}");
        steps.push(fire(&outside(
            "query",
            SHARED,
            &named_sleep(&name("shared"), 20.0),
        )));
        steps.push(fire(&outside(
            "query",
            OWN,
            &named_sleep(&name("own"), 20.0),
        )));
        steps.push(fire(&query_in("t", &named_sleep(&name("tx"), 20.0))));
        steps.push(fire(&history_of("stash", None)));
    }
    steps
}

/// A step of `history` of `public`.`table` of the own database as the
/// Application, with `key` when given (the step shape `transactions.js`
/// runs: `op` and `args`).
fn history_of(table: &str, key: Option<Value>) -> Value {
    let mut args = json!({ "own": true, "as": "application", "schema": "public", "table": table });
    if let Some(key) = key {
        args["key"] = key;
    }
    step("history", args)
}

/// Fails if any of `answers` is a limit of `word`.
fn assert_no_limit(answers: &[Value], word: &str, context: &str) {
    let limited: Vec<&Value> = answers
        .iter()
        .filter(|a| a["error"]["kind"] == "limit" && a["error"]["limit"] == word)
        .collect();
    assert!(
        limited.is_empty(),
        "{context}: none refused `{word}`, got {} of them, the first {:?}",
        limited.len(),
        limited.first()
    );
}

/// Passes now (run 2026-12-04, log j5-limits_races.log).
#[test]
fn what_100_requests_of_64_calls_left_behind_held_is_given_back() {
    let _lock = locked();
    let t = start();
    let user = wanda().in_groups(&GROUPS);
    let prefix = format!("held-{}", token());
    // The harness's own check that the measure works: with nothing left
    // behind, all 256 are answered.
    let before = two_hundred_fifty_six_at_once(&t, &user);
    assert!(
        before.shared == 128 && before.own == 128,
        "the harness's own check: with nothing left behind, 256 statements that each end at once were not all answered: {} of 128 on the shared database, {} of 128 on the own database; the first other answer: {:?}",
        before.shared,
        before.own,
        before.first_other
    );
    thread::scope(|scope| {
        for lane in 0..4 {
            let (t, user, prefix) = (&t, &user, &prefix);
            scope.spawn(move || {
                for n in 0..25 {
                    let response =
                        t.send(user, APP, &sixty_four_left_behind(prefix, lane * 25 + n));
                    assert_eq!(response.status, 200, "{}", response.describe());
                }
            });
        }
    });
    let last = Instant::now();
    assert_nothing_runs(&t, SHARED, &prefix, last, "the shared database");
    assert_nothing_runs(&t, OWN, &prefix, last, "the own database");

    // 1,024 calls at once: none is `calls`.
    let whoami = vec![step("whoami", json!({})); 1024];
    let (_, answers) = t.run(&user, APP, &[together(&whoami)]);
    let answers = answers[0].as_array().cloned().unwrap_or_default();
    assert_eq!(answers.len(), 1024, "the harness's own check");
    assert_no_limit(&answers, "calls", "1,024 calls at once");
    assert!(
        answers.iter().all(|a| a["ok"].is_object()),
        "1,024 calls at once all answered, the first that was not: {:?}",
        answers.iter().find(|a| !a["ok"].is_object())
    );

    // Calls of 16 MiB in all at once: none is `arguments`.
    let padded: Vec<Value> = (0..4)
        .map(|_| {
            let mut call = outside(
                "query",
                OWN,
                "select length($1::text) as n from pg_sleep(1)",
            );
            call["padParam"] = json!(4 * MIB - 4096);
            call
        })
        .collect();
    let (_, answers) = t.run(&user, APP, &[together(&padded)]);
    let answers = answers[0].as_array().cloned().unwrap_or_default();
    assert_no_limit(&answers, "arguments", "calls of 16 MiB in all at once");
    assert!(
        answers.iter().all(|a| a["ok"].is_object()),
        "calls of 16 MiB in all at once answered, got {:?}",
        answers
            .iter()
            .map(|a| a.to_string().chars().take(300).collect::<String>())
            .collect::<Vec<_>>()
    );

    let after = two_hundred_fifty_six_at_once(&t, &user);
    assert!(
        after.shared == 128 && after.own == 128,
        "256 statements of other requests at once that each end at once, after what the 100 requests left behind: {} of 128 on the shared database and {} of 128 on the own database were answered their row; the first other answer: {:?}",
        after.shared,
        after.own,
        after.first_other
    );
}

/// What 256 statements of other requests at once were answered: eight
/// requests of 32, half of them on each database.
struct AtOnce {
    /// How many of the 128 on the shared database were answered their row.
    shared: usize,
    /// How many of the 128 on the own database were.
    own: usize,
    /// The first answer that was not a row.
    first_other: Option<Value>,
}

fn two_hundred_fifty_six_at_once(t: &Txs, user: &blackbox::User) -> AtOnce {
    let answered: Vec<(bool, Value)> = thread::scope(|scope| {
        let requests: Vec<_> = (0..8)
            .map(|r| {
                scope.spawn(move || {
                    let on_shared = r % 2 == 0;
                    let target = if on_shared { SHARED } else { OWN };
                    let statements = vec![outside("query", target, "select 1 as one"); 32];
                    let (_, answers) = t.run(user, APP, &[together(&statements)]);
                    answers[0]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|a| (on_shared, a))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        requests
            .into_iter()
            .flat_map(|r| r.join().unwrap())
            .collect()
    });
    assert_eq!(answered.len(), 256, "the harness's own check");
    let ok = |shared: bool| {
        answered
            .iter()
            .filter(|(s, a)| *s == shared && a["ok"].is_object())
            .count()
    };
    AtOnce {
        shared: ok(true),
        own: ok(false),
        first_other: answered
            .iter()
            .map(|(_, a)| a)
            .find(|a| !a["ok"].is_object())
            .cloned(),
    }
}

/// What sleeps in `nap` now, in the own database (Postgres's
/// `wait_event` `PgSleep`), as `pid state query`.
fn napping_now(t: &Txs) -> Vec<String> {
    t.own
        .superuser()
        .batch(&format!(
            "SELECT pid || ' ' || coalesce(state, '?') || ' ' || coalesce(query, '')
               FROM pg_stat_activity
              WHERE wait_event = 'PgSleep' AND datname = '{}' AND pid <> pg_backend_pid()",
            t.own.name
        ))
        .into_iter()
        .filter_map(|row| row.into_iter().next().flatten())
        .collect()
}

/// Passes now (run 2026-12-04, log j5-limits_races.log).
#[test]
fn a_read_of_history_left_behind_is_given_up() {
    let _lock = locked();
    let t = start();
    let user = wanda().in_groups(&GROUPS);
    // The request answers 2 s after it fired the read, so that the read is
    // under way when the request ends; meanwhile the test looks for it.
    let (response, seen) = thread::scope(|scope| {
        let request = scope.spawn(|| {
            t.send(
                &user,
                APP,
                &[
                    fire(&history_of("napping", Some(json!({ "k": "slow-key" })))),
                    sleep(2000),
                ],
            )
        });
        let seen = wait::poll_until(
            Duration::from_millis(1800),
            Duration::from_millis(50),
            || napping_now(&t),
            |now| !now.is_empty(),
        );
        (request.join().unwrap(), seen)
    });
    let answered = Instant::now();
    assert_eq!(response.status, 200, "{}", response.describe());
    let entries = || {
        let id = response.request_id();
        entries_of_requests(&t, &HashSet::from([id]))
    };
    assert!(
        !seen.is_empty(),
        "the test's own precondition: the read of `history` naming the key `slow-key` was to run the domain's check, which sleeps; nothing slept in the own database while the request ran; the request's entries: {:?}",
        entries()
    );
    let still = wait::poll_until(
        GIVEN_UP_WITHIN.saturating_sub(answered.elapsed()),
        Duration::from_millis(100),
        || napping_now(&t),
        Vec::is_empty,
    );
    assert!(
        still.is_empty(),
        "expected the read gone from pg_stat_activity within 3 s of the response, after {:?}: {still:?}",
        answered.elapsed()
    );
    let entry = wait::poll_until(
        GIVEN_UP_WITHIN,
        Duration::from_millis(100),
        || entries().into_iter().find(|e| e["operation"] == "history"),
        |e| e.as_ref().is_some_and(|e| e["outcome"] != "unfinished"),
    );
    let Some(entry) = entry else {
        panic!("no entry of the read of `history`: {:?}", entries());
    };
    assert_eq!(
        (&entry["outcome"], &entry["error"]),
        (&json!("failed"), &json!("request-ended")),
        "{entry}"
    );
}

/// Sends, as [`wanda`] in both Groups, one request of `application` that
/// fires one statement on its own database and answers at once; returns
/// its response and when it was answered.
fn fire_one_and_answer(t: &Txs, application: &str) -> (blackbox::Response, Instant) {
    let response = t.send(
        &wanda().in_groups(&GROUPS),
        application,
        &[fire(&outside(
            "query",
            OWN,
            "select 1 as \"waiting-for-a-place\"",
        ))],
    );
    assert_eq!(response.status, 200, "{}", response.describe());
    (response, Instant::now())
}

/// The first record `wanted` of `application`, with `what` when given.
fn record_of(t: &Txs, wanted: &str, application: &str, what: Option<&str>) -> Option<Value> {
    t.vm().records().into_iter().find(|r| {
        event(r) == wanted && r["application"] == application && what.is_none_or(|w| r["what"] == w)
    })
}

/// Fails unless the record `wanted` of `application` is seen within 2 s of
/// `answered`, and the call has no Operation log entry (looked for until
/// 6 s after the response, past the 5 s such a wait may take).
fn assert_seen_and_no_entry(
    t: &Txs,
    response: &blackbox::Response,
    answered: Instant,
    wanted: (&str, Option<&str>),
    application: &str,
) {
    let (event_name, what) = wanted;
    let record = wait::poll_until(
        Duration::from_secs(2).saturating_sub(answered.elapsed()),
        Duration::from_millis(50),
        || record_of(t, event_name, application, what),
        Option::is_some,
    );
    let seen_after = answered.elapsed();
    let entries = wait::poll_until(
        Duration::from_secs(6).saturating_sub(answered.elapsed()),
        Duration::from_millis(200),
        || t.entries_of(response),
        |entries| !entries.is_empty(),
    );
    assert!(
        record.is_some(),
        "expected `{event_name}` {what:?} of {application} within 2 s of its response, not seen (looked again {seen_after:?} after it: {:?}); its entries: {entries:?}",
        record_of(t, event_name, application, what)
    );
    assert!(
        entries.is_empty(),
        "expected no Operation log entry of {application}'s call, got {entries:?}"
    );
}

/// "One that waits for a place of the share when its request ends stops
/// waiting at once, as for the program's places, and is as one that found
/// none: not run, no entry, `share-full`": Application A holds its 64
/// operations (8 Resources of its own, 8 statements of 8 s on each, all
/// running: [`operations_share`]); a second later one more request of A
/// fires one statement on its own database and answers at once. Its call,
/// waiting for a place of A's share, is as one that found none: `share-full`
/// `operations` of A within 2 s of the response, no entry, and no
/// `operations-busy` of A.
///
/// Worst case while red: the call waits its 5 s for a place and then has an
/// entry `failed` `request-ended`, or its record at 5 s; the 64 statements
/// hold 64 connections for 8 s; no memory to speak of.
#[test]
fn a_call_waiting_for_a_place_of_its_share_when_its_request_ends_stops_waiting_at_once() {
    let _lock = locked();
    let Fill {
        t,
        names,
        resources,
    } = operations_share::start(&VmOptions::new().memory_cap_mib(768), 1);
    let a = names[0].as_str();
    thread::scope(|scope| {
        let held = hold_64(scope, &t, a, &resources[0]);
        wait::rounds(1, Duration::from_millis(1000), |_| {});
        let (response, answered) = fire_one_and_answer(&t, a);
        assert_seen_and_no_entry(
            &t,
            &response,
            answered,
            ("share-full", Some("operations")),
            a,
        );
        assert!(
            record_of(&t, "operations-busy", a, None).is_none(),
            "no `operations-busy` of {a}: {:?}",
            record_of(&t, "operations-busy", a, None)
        );
        assert_held_answered(held, "A's 64");
    });
}

/// "A call that is still waiting when its request ends stops waiting at
/// once", for a place of the program's 256: four Applications hold their
/// 64 each ([`operations_share`]); a second and a half later a fifth's
/// request fires one statement on its own database and answers at once.
/// Its call, waiting for a place, is as one that found none:
/// `operations-busy` of the fifth within 2 s of its response, no entry.
///
/// Worst case while red: the call waits its 5 s and then has an entry
/// `failed` `request-ended`, or its record at 5 s; 256 statements hold 256
/// connections of the harness's Postgres (its `max_connections` is 500) for
/// 8 s; no memory to speak of.
#[test]
fn a_call_waiting_for_a_place_of_the_program_when_its_request_ends_stops_waiting_at_once() {
    let _lock = locked();
    let Fill {
        t,
        names,
        resources,
    } = operations_share::start(&VmOptions::new().memory_cap_mib(768), 5);
    let fifth = names[4].as_str();
    thread::scope(|scope| {
        let mut held = Vec::new();
        for n in 0..4 {
            held.extend(hold_64(scope, &t, &names[n], &resources[n]));
        }
        wait::rounds(1, Duration::from_millis(1500), |_| {});
        let (response, answered) = fire_one_and_answer(&t, fifth);
        assert_seen_and_no_entry(&t, &response, answered, ("operations-busy", None), fifth);
        assert_held_answered(held, "the four Applications' 64");
    });
}
