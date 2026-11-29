//! What an Application prints is captured per request (CONTRACT.md: "What
//! the Application prints ... appears as `printed` records").
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use blackbox::records::{application_of, user_of};
use blackbox::{User, Vm};

#[test]
fn each_console_level_appears_as_a_printed_record_with_its_request_user_and_level() {
    let vm = Vm::with_stand_in(&[("honest", "honest.js")]);
    let answer = vm.get_as(&User::new("alice"), "honest", "/print");
    answer.expect_status(200);
    let records = vm.records_of(&answer);
    let printed = records.printed();
    for level in ["log", "info", "warn", "error", "debug"] {
        let message = format!("{level} line from alice");
        let found: Vec<_> = printed
            .iter()
            .filter(|r| r["message"] == message.as_str())
            .collect();
        assert_eq!(
            found.len(),
            1,
            "expected one `printed` record with message {message:?}, got {printed:?}"
        );
        let record = found[0];
        assert_eq!(record["level"], level, "level in {record}");
        assert_eq!(user_of(record), Some("alice"), "user in {record}");
        assert_eq!(
            application_of(record),
            Some("honest"),
            "application in {record}"
        );
    }
}

#[test]
fn printed_records_carry_the_request_and_user_that_printed_them() {
    let vm = Vm::with_stand_in(&[("honest", "honest.js")]);
    let for_alice = vm.get_as(&User::new("alice"), "honest", "/print");
    let for_bob = vm.get_as(&User::new("bob"), "honest", "/print");
    for (answer, name) in [(&for_alice, "alice"), (&for_bob, "bob")] {
        answer.expect_status(200);
        let records = vm.records_of(answer);
        let printed = records.printed();
        // The handler's own line plus one per level.
        assert_eq!(
            printed.len(),
            6,
            "expected 6 printed records for {name}, got {printed:?}"
        );
        for record in printed {
            assert_eq!(user_of(record), Some(name), "user in {record}");
            let message = record["message"].as_str().unwrap_or_default();
            assert!(
                message.starts_with("honest: handling")
                    || message.ends_with(&format!("from {name}")),
                "expected only {name}'s lines in the records of {name}'s request, got {record}"
            );
        }
    }
    vm.assert_log_keeps_each_request_to_itself();
}

// ---------------------------------------------------------------------------
// #100 stage 1: every printed line has its record, in order (CONTRACT.md,
// "What an Application is handed": "one for each call, in the order of the
// calls, however many and however fast").
//
// The request's log entry (the logs API) keeps only the first 200 lines,
// which `logs_api.rs` already tests; these tests are about the program's
// log. Worst case of each: 5,000 short lines (about 100 KiB of log), a
// handful of requests, a few seconds.

use blackbox::records::RequestRecords;
use serde_json::Value;

const MANY: &str = "many";

fn many_vm() -> Vm {
    Vm::with_stand_in(&[(MANY, "prints-many.js")])
}

/// Every case that does not hold, as text: the `printed` records of this
/// request must be exactly `expected` (message, level) in this order, and
/// all of them before its `request` record.
fn printed_problems(records: &RequestRecords, expected: &[(String, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    let printed = records.printed();
    if printed.len() != expected.len() {
        problems.push(format!(
            "expected {} `printed` records, got {}",
            expected.len(),
            printed.len()
        ));
    }
    let mut wrong = 0_usize;
    for (at, (record, (message, level))) in printed.iter().zip(expected).enumerate() {
        let same = record["message"].as_str() == Some(message.as_str())
            && record["level"].as_str() == Some(level);
        if !same {
            wrong += 1;
            if wrong <= 5 {
                problems.push(format!(
                    "record {at}: expected {level} {message:?}, got {record}"
                ));
            }
        }
    }
    if wrong > 5 {
        problems.push(format!("... and {} more records out of place", wrong - 5));
    }
    let last_printed = records
        .all
        .iter()
        .rposition(|r| r["event"] == "printed")
        .unwrap_or(0);
    let request_at = records
        .all
        .iter()
        .position(|r| r["event"] == "request")
        .unwrap_or(0);
    if last_printed > request_at {
        problems.push(format!(
            "a `printed` record (at {last_printed}) comes after the `request` record (at {request_at})"
        ));
    }
    problems
}

fn lines_of(
    prefix: &str,
    n: usize,
    level_of: impl Fn(usize) -> &'static str,
) -> Vec<(String, &'static str)> {
    (0..n)
        .map(|i| (format!("{prefix} {i}"), level_of(i)))
        .collect()
}

#[test]
fn five_thousand_prints_in_one_synchronous_loop_have_five_thousand_records_in_order() {
    let vm = many_vm();
    let answer = vm.get_as(&User::new("alice"), MANY, "/burst?n=5000");
    answer.expect_status(200);
    let records = vm.records_of(&answer);
    let problems = printed_problems(&records, &lines_of("line", 5000, |_| "log"));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    vm.assert_log_keeps_each_request_to_itself();
}

#[test]
fn five_thousand_prints_spread_over_turns_with_mixed_levels_have_a_record_each_in_order() {
    let vm = many_vm();
    let answer = vm.get_as(&User::new("alice"), MANY, "/spread?n=5000");
    answer.expect_status(200);
    let records = vm.records_of(&answer);
    let levels = ["log", "info", "warn", "error", "debug"];
    let problems = printed_problems(&records, &lines_of("line", 5000, |i| levels[i % 5]));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    vm.assert_log_keeps_each_request_to_itself();
}

#[test]
fn two_requests_printing_two_thousand_lines_each_at_once_keep_every_record_in_order() {
    let vm = many_vm();
    let (first, second) = std::thread::scope(|scope| {
        let one = scope.spawn(|| vm.get_as(&User::new("alice"), MANY, "/named?name=alpha&n=2000"));
        let two = scope.spawn(|| vm.get_as(&User::new("bob"), MANY, "/named?name=beta&n=2000"));
        (one.join().unwrap(), two.join().unwrap())
    });
    let mut problems = Vec::new();
    for (answer, name) in [(&first, "alpha"), (&second, "beta")] {
        if answer.status != 200 {
            problems.push(format!("{name}: expected 200, got {}", answer.describe()));
            continue;
        }
        let records = vm.records_of(answer);
        for problem in printed_problems(&records, &lines_of(name, 2000, |_| "log")) {
            problems.push(format!("{name}: {problem}"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    vm.assert_log_keeps_each_request_to_itself();
}

#[test]
fn three_hundred_prints_and_then_a_throw_have_three_hundred_records_then_the_uncaught_and_the_500()
{
    let vm = many_vm();
    let answer = vm.get_as(&User::new("alice"), MANY, "/print-then-throw?n=300");
    answer.expect_status(500);
    let body = answer.text();
    assert!(
        !body.contains("thrown after the prints") && !body.contains("\n    at "),
        "expected the fixed 500, which reveals nothing: {}",
        answer.describe()
    );
    let records = vm.records_of(&answer);
    let mut problems = printed_problems(&records, &lines_of("line", 300, |_| "log"));
    let uncaught: Vec<&Value> = records.uncaught();
    if uncaught.len() != 1 {
        problems.push(format!("expected one `uncaught` record, got {uncaught:?}"));
    } else {
        let position = |event: &str| records.all.iter().position(|r| r["event"] == event);
        let last_printed = records.all.iter().rposition(|r| r["event"] == "printed");
        let at_uncaught = position("uncaught");
        if last_printed.zip(at_uncaught).is_none_or(|(p, u)| p > u) {
            problems.push(format!(
                "expected every `printed` record before the `uncaught` one, got the order {:?}",
                records
                    .all
                    .iter()
                    .map(|r| r["event"].clone())
                    .take(10)
                    .collect::<Vec<_>>()
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
