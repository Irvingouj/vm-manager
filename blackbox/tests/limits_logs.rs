//! `limits` in an entry of the Application's logs (CONTRACT.md, "Limits per
//! request": "What the logs say"): `[]` for a request that reached none;
//! one record for each limit and operation, in the order first reached,
//! with `times`; `operation` null for the request's own end and for a
//! bound of the request's calls, also when the call's name was made up;
//! `vibe logs` in words says each record.
//!
//! An `unavailable` answer (an Application's share full) is not in
//! `limits`; a limit reached by what a request left behind is in no entry.
//! The 33-records bound is not tested: fewer than 33 pairs of a limit and
//! an operation can be reached from outside (see the report).
//!
//! Red now: an entry has no `limits`.

use blackbox::admin::every_entry;
use blackbox::limits::{APP, Limited, set};
use blackbox::logs::wait_for_entry;
use blackbox::people::installer;
use blackbox::tool::signed_in_as;
use std::time::Duration;

use blackbox::host_call::{Calls, MIB, assert_unavailable, sized, sleeper, times};
use blackbox::records::event;
use blackbox::{User, wait};
use serde_json::json;

#[test]
fn a_request_that_reached_no_limit_has_limits_empty() {
    let h = Limited::start();
    let answer = h.get("/spin?ms=1");
    answer.expect_status(200);
    let (entry, _) = wait_for_entry(&h.vm().api_as(&installer()), APP, &answer.request_id());
    assert_eq!(entry["limits"], json!([]), "{entry}");
}

#[test]
fn rows_then_operations_then_cpu_are_three_records_in_that_order_with_their_times() {
    let h = Limited::start();
    set(h.vm(), "statement-rows", 1);
    set(h.vm(), "request-operations", 6);
    let answer = h.get("/mix");
    answer.expect_status(500);
    let (entry, _) = wait_for_entry(&h.vm().api_as(&installer()), APP, &answer.request_id());
    assert_eq!(
        entry["limits"],
        json!([
            { "limit": "rows", "operation": "query", "times": 3 },
            { "limit": "operations", "operation": null, "times": 41 },
            { "limit": "cpu", "operation": null, "times": 1 },
        ]),
        "{entry}"
    );
    assert_eq!(entry["truncated"], false, "{entry}");
    // `vibe logs` in words: a line for each record.
    let machine = signed_in_as(h.vm(), &installer());
    let words = machine.run(&["logs", APP]).ok_text();
    for wanted in ["rows", "operations", "cpu", "41"] {
        assert!(words.contains(wanted), "{wanted:?} in the words:\n{words}");
    }
    let line_of = |word: &str| words.lines().filter(|l| l.contains(word)).count();
    assert!(line_of("41") >= 1 && line_of("query") >= 1, "{words}");
}

#[test]
fn an_arguments_bound_of_a_made_up_name_has_a_null_operation() {
    let h = Limited::start();
    let answer = h.get("/big-args?op=made-up-operation");
    answer.expect_status(200);
    let (entry, _) = wait_for_entry(&h.vm().api_as(&installer()), APP, &answer.request_id());
    assert_eq!(
        entry["limits"],
        json!([{ "limit": "arguments", "operation": null, "times": 1 }]),
        "{entry}"
    );
    assert!(!entry.to_string().contains("made-up-operation"), "{entry}");
}

/// Red now: the request's statement is answered `limit` `rows` after the
/// request ended, and the entry has no `limits` (nor the `set`).
#[test]
fn a_limit_reached_by_what_a_request_left_behind_is_in_no_entry() {
    let h = Limited::start();
    set(h.vm(), "statement-rows", 5);
    let sql = blackbox::dev::percent_encode("select generate_series(1, 6) from pg_sleep(2)");
    let answer = h.get(&format!("/leave?sql={sql}"));
    answer.expect_status(200);
    // The statement is answered after the request's `200` (it is not cut
    // when its request ends, in this stage): its own Operation log entry,
    // `rows`, says it was. What the code prints after its request ended may
    // never run, so no printed line is waited for.
    let id = answer.request_id();
    wait::until(
        "the left-behind statement's Operation log entry",
        Duration::from_secs(30),
        Duration::from_millis(100),
        || {
            let (entries, _) = every_entry(h.vm(), &format!("application={APP}"), 1000);
            entries
                .iter()
                .any(|e| e["request"] == id.as_str() && e["error"] == "rows")
                .then_some(())
        },
    );
    let (entry, _) = wait_for_entry(&h.vm().api_as(&installer()), APP, &answer.request_id());
    assert_eq!(entry["limits"], json!([]), "{entry}");
}

/// Red now: an entry has no `limits`. Passes the part before it now (as
/// `share_call_arguments.rs`): A holds 60 MiB of its 64 MiB in calls that
/// wait, and a call of 4 MiB and a byte is `unavailable`.
#[test]
fn an_unavailable_answer_of_a_full_share_is_not_in_limits() {
    let h = Calls::start();
    let body = json!({
        "held": [times(sleeper(8, 4 * MIB), 3), sleeper(8, 3 * MIB)],
        "awaitHeld": true,
        "settleMs": 100,
    });
    let before = h.own.vm.records().len();
    std::thread::scope(|scope| {
        let holders: Vec<_> = (0..4)
            .map(|i| {
                let (body, h) = (&body, &h);
                scope.spawn(move || {
                    h.post_to(
                        blackbox::host_call::APP,
                        &User::new(&format!("holder-{i}")),
                        "/hold",
                        body,
                    )
                })
            })
            .collect();
        wait::eventually_every(Duration::from_secs(20), Duration::from_millis(20), || {
            h.own
                .vm
                .records()
                .iter()
                .skip(before)
                .filter(|r| event(r) == "host-call" && r["operation"] == "query")
                .count()
                >= 16
        });
        let (response, refused) =
            h.seq_on(blackbox::host_call::APP, &[sized("nonesuch", 4 * MIB + 1)]);
        assert_unavailable(&refused[0], "a call past A's share");
        let (entry, _) = wait_for_entry(
            &h.own.vm.api_as(&installer()),
            blackbox::host_call::APP,
            &response.request_id(),
        );
        assert_eq!(entry["limits"], json!([]), "{entry}");
        for holder in holders {
            holder.join().unwrap();
        }
    });
}
