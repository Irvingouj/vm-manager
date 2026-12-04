//! What a request left under way is ended when it ends (CONTRACT.md,
//! "Limits per request: When a request ends, what it left under way is
//! ended"): a statement outside a transaction (`query`, `execute`, `sql`)
//! the code fired and did not await is gone from
//! the database's own list of what runs (`pg_stat_activity`, read by the
//! harness's superuser) within 3 seconds of the response, their Operation
//! log entry `failed` with `error` `request-ended`, a write not kept; a
//! request ended at `request-time` leaves nothing either; what the program
//! held for 300 such statements is given back. A statement the code awaits
//! is not touched.
//!
//! Red now (stage B is not built): a statement outside a transaction left
//! behind runs on until its own `statement-time` (10 s). Green now: the
//! statement the code awaits.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::Response;
use blackbox::admin;
use blackbox::limits::{assert_ended_at, set};
use blackbox::people::wanda;
use blackbox::scenario::{READERS, RESOURCE, WRITERS, lines};
use blackbox::transactions::{APP, Target, Txs, fire, outside, sleep, slow_select};
use blackbox::wait;
use serde_json::{Value, json};

/// "Within 3 seconds of the request's end", with room for a loaded
/// machine (not the 10 seconds a statement ran on before).
const GIVEN_UP_WITHIN: Duration = Duration::from_secs(6);

/// The two kinds of database a statement runs on.
const WHERE: [Target<'static>; 2] = [Target::Shared(RESOURCE), Target::Own("application")];

/// The Groups the requests are made with: wanda may write `devops`.
const GROUPS: [&str; 2] = [WRITERS, READERS];

/// Fails unless nothing with `marker` runs in the database of `target`
/// within [`GIVEN_UP_WITHIN`] of `answered`.
fn assert_gone(t: &Txs, target: Target<'_>, marker: &str, answered: Instant, context: &str) {
    let left = GIVEN_UP_WITHIN.saturating_sub(answered.elapsed());
    let still = wait::poll_until(
        left,
        Duration::from_millis(100),
        || t.running(target, marker),
        Vec::is_empty,
    );
    assert!(
        still.is_empty(),
        "{context}: expected the statement gone from pg_stat_activity within 3 s of the response, after {:?} Postgres shows:\n{still:#?}",
        answered.elapsed()
    );
}

/// The Operation log entry of the one statement of the request `response`
/// answers, once it is completed (not `unfinished`); fails unless it is
/// `failed` with `request-ended`. An entry's `statement` holds no values,
/// so the marker (a constant in the statement's text) is not in it: the
/// entry is found as the request's own, and each request here makes one
/// statement, a read or a write that sleeps (`pg_sleep` is a name, kept).
fn assert_request_ended(t: &Txs, response: &Response, context: &str) {
    let entry = wait::poll_until(
        GIVEN_UP_WITHIN,
        Duration::from_millis(100),
        || {
            t.entries_of(response).into_iter().find(|e| {
                e["statement"]
                    .as_str()
                    .is_some_and(|s| s.contains("pg_sleep"))
            })
        },
        |found| {
            found
                .as_ref()
                .is_some_and(|e| e["outcome"] != "pending" && e["outcome"] != "unfinished")
        },
    );
    let Some(entry) = entry else {
        panic!(
            "{context}: no entry of the statement, the request's entries:\n{}",
            lines(&t.entries_of(response))
        );
    };
    assert_eq!(
        (&entry["outcome"], &entry["error"]),
        (&json!("failed"), &json!("request-ended")),
        "{context}: {entry}"
    );
}

/// Sends `steps` (which leave something behind) and returns the answer
/// and when it arrived.
fn sent(t: &Txs, steps: &[Value]) -> (Response, Instant) {
    let response = t.send(&wanda().in_groups(&GROUPS), APP, steps);
    let answered = Instant::now();
    assert_eq!(response.status, 200, "{}", response.describe());
    (response, answered)
}

/// A write of a row holding `marker` that sleeps 20 s first.
fn slow_insert(target: Target<'_>, marker: &str) -> String {
    match target {
        Target::Shared(_) => {
            format!("insert into notes (body) select '{marker}' from pg_sleep(20)")
        }
        Target::Own(_) => {
            format!("insert into things (title) select '{marker}' from pg_sleep(20)")
        }
    }
}

#[test]
fn a_statement_outside_a_transaction_left_behind_is_given_up_within_3_seconds() {
    let t = Txs::start();
    for target in WHERE {
        for (operation, write) in [
            ("query", false),
            ("execute", true),
            ("sql", false),
            ("sql", true),
        ] {
            let marker = format!("left-{}", blackbox::shared_database::token());
            let context = format!(
                "{operation} ({}) on {}",
                if write { "a write" } else { "a read" },
                target.describe()
            );
            let statement = if write {
                slow_insert(target, &marker)
            } else {
                slow_select(20.0, &marker)
            };
            let (response, answered) = sent(
                &t,
                &[fire(&outside(operation, target, &statement)), sleep(500)],
            );
            assert_gone(&t, target, &marker, answered, &context);
            assert_request_ended(&t, &response, &context);
            if write {
                assert_eq!(
                    t.rows_with(target, &marker),
                    0,
                    "{context}: the write left behind is not kept"
                );
            }
        }
    }
}

/// Passes now; pins that a statement the code awaits is not given up.
#[test]
fn a_statement_the_code_awaits_is_answered() {
    let t = Txs::start();
    for target in WHERE {
        let marker = format!("awaited-{}", blackbox::shared_database::token());
        let (_, answers) = t.run(
            &wanda().in_groups(&GROUPS),
            APP,
            &[outside("query", target, &slow_select(2.0, &marker))],
        );
        assert!(
            answers[0]["ok"].is_object(),
            "{}: {}",
            target.describe(),
            answers[0]
        );
    }
}

#[test]
fn a_request_ended_at_request_time_leaves_no_statement_behind() {
    let t = Txs::start_with(&admin::options());
    set(t.vm(), "request-time", 2);
    for target in WHERE {
        let marker = format!("timed-{}", blackbox::shared_database::token());
        let context = target.describe();
        let started = Instant::now();
        let response = t.send(
            &wanda().in_groups(&GROUPS),
            APP,
            &[outside("query", target, &slow_select(20.0, &marker))],
        );
        let answered = Instant::now();
        assert_ended_at(&response, "time", Some(2));
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "{context}: ended at about 2 s, took {:?}",
            started.elapsed()
        );
        assert_gone(&t, target, &marker, answered, &context);
        assert_request_ended(&t, &response, &context);
    }
}

/// Requests that, together, leave more statements behind than the 256
/// database operations under way. Worst case while red: each sleep runs
/// its 10 s of `statement-time` on one of the pool's connections, the
/// last ones queued behind the others (about 300 × 10 s over the pool's
/// connections); the requests answer at once all the same; no memory to
/// speak of. The final check then fails at 6 s.
#[test]
fn what_300_requests_left_behind_is_given_back() {
    let t = Txs::start();
    let target = Target::Own("application");
    let prefix = format!("many-{}", blackbox::shared_database::token());
    thread::scope(|scope| {
        for lane in 0..10 {
            let (t, prefix) = (&t, &prefix);
            scope.spawn(move || {
                for n in 0..30 {
                    let marker = format!("{prefix}-{lane}-{n}");
                    sent(
                        t,
                        &[
                            fire(&outside("query", target, &slow_select(20.0, &marker))),
                            sleep(100),
                        ],
                    );
                }
            });
        }
    });
    let answered = Instant::now();
    assert_gone(&t, target, &prefix, answered, "300 requests");
    let started = Instant::now();
    let (_, answers) = t.run(
        &wanda().in_groups(&GROUPS),
        APP,
        &[outside("query", target, "select 1 as one")],
    );
    assert!(answers[0]["ok"].is_object(), "{}", answers[0]);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "an ordinary query answered at once, took {:?}",
        started.elapsed()
    );
}
