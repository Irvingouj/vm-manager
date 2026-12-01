//! No printed line is lost on the way (CONTRACT.md, "Each Application's code
//! runs in a process of its own: What the boundary does not change for a
//! request": "No line is lost on the way. Every line the code prints is a
//! `printed` record in the program's log, in the order printed, however fast
//! the code prints and however busy the program is"; ticket #100, stage 2).
//!
//! `printing.rs` holds the same promise for short lines, one request at a time
//! (5,000 lines in a loop, 5,000 spread over turns with mixed levels, two
//! requests of 2,000 at once). What it does not hold, and this file does: lines
//! of about 100 bytes (the size of a real log line, which makes the messages
//! crossing the engine process's channel 20 times the bytes of `line 4999`),
//! and 16 requests printing 5,000 such lines each at once, each request's
//! records all there and in its own order.
//!
//! Nothing here is hostile: no allocation without bound, no stuck process.
//! Worst case while red: none beyond the program the test started, which the
//! rig ends at 1,536 MiB (more than 16 requests of 5,000 lines hold).

use std::time::Duration;

use blackbox::people::alice;
use blackbox::records::RequestRecords;
use blackbox::{User, Vm, VmOptions};

const MANY: &str = "many";
const LINES: usize = 5_000;
const BYTES: usize = 100;

fn start() -> Vm {
    Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application(MANY, "prints-many.js")
            .memory_cap_mib(1536),
    )
}

/// The message of line `i` of the request named `name`, as the fixture's
/// `/long` route makes it: `<name> <i> ` padded with `x` to `BYTES` bytes.
fn line(name: &str, i: usize) -> String {
    let head = format!("{name} {i} ");
    let pad = "x".repeat(BYTES.saturating_sub(head.len()));
    format!("{head}{pad}")
}

/// Every way the `printed` records of this request are not exactly its
/// `LINES` lines, in order, as text (at most a few of each kind).
fn problems(records: &RequestRecords, name: &str) -> Vec<String> {
    let printed = records.printed();
    let mut problems = Vec::new();
    if printed.len() != LINES {
        problems.push(format!(
            "{name}: expected {LINES} `printed` records, got {}",
            printed.len()
        ));
    }
    let mut wrong = 0_usize;
    for (at, record) in printed.iter().enumerate() {
        let wanted = line(name, at);
        if record["message"].as_str() != Some(wanted.as_str()) {
            wrong += 1;
            if wrong <= 3 {
                problems.push(format!(
                    "{name}: record {at}: expected message {wanted:?}, got {}",
                    record["message"]
                ));
            }
        }
    }
    if wrong > 3 {
        problems.push(format!("{name}: ... {wrong} records in all out of place"));
    }
    problems
}

fn path(name: &str) -> String {
    format!("/long?name={name}&n={LINES}&bytes={BYTES}")
}

/// Red now: not red for the reason of an absent process (the lines are kept
/// today, in the program itself, as `printing.rs` shows for short lines); it
/// is red only if today's program loses a line of this size, which nothing of
/// it says. It pins the promise for the process that stage 2 builds, where a
/// line crosses a channel to the program: written to be run again against it.
#[test]
fn five_thousand_lines_of_a_hundred_bytes_are_five_thousand_records_in_order() {
    let vm = start();
    let answer = vm
        .request(MANY, &path("solo"))
        .as_user(&alice())
        .timeout(Duration::from_secs(60))
        .send();
    answer.expect_status(200);
    let records = vm.records_of(&answer);
    let found = problems(&records, "solo");
    assert!(found.is_empty(), "{}", found.join("\n"));
    vm.assert_log_keeps_each_request_to_itself();
}

/// Red now: as above.
///
/// Sixteen requests at once, each printing 5,000 lines of 100 bytes as fast as
/// it can: each request's records are all there, in that request's own order,
/// and none belongs to another request (a record is found by its request id,
/// and its message names its request).
#[test]
fn sixteen_requests_printing_five_thousand_lines_each_at_once_lose_none() {
    let vm = start();
    let names: Vec<String> = (0..16).map(|k| format!("r{k}")).collect();
    let answers: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(k, name)| {
                let vm = &vm;
                scope.spawn(move || {
                    vm.request(MANY, &path(name))
                        .as_user(&User::new(&format!("user-{k}")))
                        .timeout(Duration::from_secs(120))
                        .send()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a request thread"))
            .collect()
    });
    let mut found = Vec::new();
    for (name, answer) in names.iter().zip(&answers) {
        if answer.status != 200 {
            found.push(format!("{name}: expected 200, got {}", answer.describe()));
            continue;
        }
        found.extend(problems(&vm.records_of(answer), name));
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
    vm.assert_log_keeps_each_request_to_itself();
}
