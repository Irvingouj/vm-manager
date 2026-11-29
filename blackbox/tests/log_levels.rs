//! `VIBE_LOG` names the least level of record that is written
//! (CONTRACT.md, "The program writes its log to standard error": "Which
//! records are written"; ADR 0028). `request`, `printed` and `host-call`
//! are `info`; `set-cookie-dropped` is a warning ("something dropped"); an
//! `uncaught` is an error. Unset, every record is written; `listening` is
//! written whatever the variable says; a value that is none of the four
//! gives one `log-level-unreadable` record and every record after it.
//!
//! The warning is provoked with the Application `cookies` setting the
//! platform's `vm-session` cookie (`/set-cookie?line=...`), which the
//! program drops; the error with the Application `errors` throwing
//! (`/throw`). Both Applications print a line or are asked for one request,
//! so that `printed` has something to be absent for (`cookies` prints one
//! line per request).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::thread;
use std::time::Duration;

use blackbox::records::event;
use blackbox::resources::member_names;
use blackbox::{User, Vm, VmOptions};
use serde_json::{Value, json};

fn alice() -> User {
    User::new("alice")
}

fn options(level: Option<&str>) -> VmOptions {
    let base = VmOptions::new()
        .stand_in_sign_in()
        .application("cookies", "cookies.js")
        .application("errors", "errors.js");
    match level {
        Some(level) => base.env("VIBE_LOG", level),
        None => base,
    }
}

/// What a test does with a program: one request that prints, one that sets
/// a cookie the program drops (a warning), one that throws (an error).
/// Waits until the throw's record or its absence can be told, then returns
/// every record.
fn serve(vm: &Vm, expect_warning: bool, expect_error: bool) -> Vec<Value> {
    let printing = vm.get_as(
        &alice(),
        "cookies",
        "/set-cookie?line=vm-session%3Dforged%3B%20Path%3D%2F",
    );
    printing.expect_status(200);
    let thrown = vm.get_as(&alice(), "errors", "/throw");
    thrown.expect_status(500);
    if expect_warning {
        vm.wait_for_record("a `set-cookie-dropped` record", |r| {
            event(r) == "set-cookie-dropped"
        });
    }
    if expect_error {
        vm.wait_for_record("an `uncaught` record", |r| event(r) == "uncaught");
    }
    // A record that is not written is not made later: give a late one the
    // time to show itself.
    thread::sleep(Duration::from_millis(500));
    vm.records()
}

fn count(records: &[Value], wanted: &str) -> usize {
    records.iter().filter(|r| event(r) == wanted).count()
}

fn assert_written(records: &[Value], wanted: &str, level: &str) {
    assert!(
        count(records, wanted) >= 1,
        "expected `{wanted}` to be written with VIBE_LOG={level}, the records are {records:?}"
    );
}

fn assert_not_written(records: &[Value], wanted: &str, level: &str) {
    assert_eq!(
        count(records, wanted),
        0,
        "expected no `{wanted}` record with VIBE_LOG={level}, the records are {records:?}"
    );
}

#[test]
fn unset_every_record_is_written_and_no_unreadable_record_is() {
    let vm = Vm::start(&options(None));
    let records = serve(&vm, true, true);
    for wanted in [
        "listening",
        "request",
        "printed",
        "set-cookie-dropped",
        "uncaught",
    ] {
        assert_written(&records, wanted, "(unset)");
    }
    assert_not_written(&records, "log-level-unreadable", "(unset)");
}

#[test]
fn with_warn_info_records_are_not_written_but_a_warning_and_an_error_are() {
    let vm = Vm::start(&options(Some("warn")));
    let records = serve(&vm, true, true);
    assert_written(&records, "listening", "warn");
    for info in ["request", "printed", "host-call"] {
        assert_not_written(&records, info, "warn");
    }
    assert_written(&records, "set-cookie-dropped", "warn");
    assert_written(&records, "uncaught", "warn");
    assert_not_written(&records, "log-level-unreadable", "warn");
}

#[test]
fn with_error_a_warning_is_not_written_and_an_error_is() {
    let vm = Vm::start(&options(Some("error")));
    let records = serve(&vm, false, true);
    assert_written(&records, "listening", "error");
    for below in ["request", "printed", "host-call", "set-cookie-dropped"] {
        assert_not_written(&records, below, "error");
    }
    assert_written(&records, "uncaught", "error");
}

#[test]
fn with_info_the_request_record_is_written() {
    let vm = Vm::start(&options(Some("info")));
    let records = serve(&vm, true, true);
    for wanted in ["request", "printed", "set-cookie-dropped", "uncaught"] {
        assert_written(&records, wanted, "info");
    }
}

#[test]
fn with_debug_every_record_is_written() {
    let vm = Vm::start(&options(Some("debug")));
    let records = serve(&vm, true, true);
    for wanted in ["request", "printed", "set-cookie-dropped", "uncaught"] {
        assert_written(&records, wanted, "debug");
    }
    assert_not_written(&records, "log-level-unreadable", "debug");
}

#[test]
fn a_value_that_is_none_of_the_four_writes_one_unreadable_record_and_goes_on_writing_everything() {
    let vm = Vm::start(&options(Some("loud")));
    let records = serve(&vm, true, true);
    let unreadable: Vec<&Value> = records
        .iter()
        .filter(|r| event(r) == "log-level-unreadable")
        .collect();
    assert_eq!(
        unreadable.len(),
        1,
        "expected exactly one `log-level-unreadable` record, got {records:?}"
    );
    let record = unreadable[0];
    assert_eq!(record["given"], json!("loud"), "{record}");
    assert_eq!(record["taken"], json!("debug"), "{record}");
    assert_eq!(
        member_names(record),
        ["event", "given", "taken", "time_ms"],
        "{record}"
    );
    for wanted in [
        "listening",
        "request",
        "printed",
        "set-cookie-dropped",
        "uncaught",
    ] {
        assert_written(&records, wanted, "loud");
    }
}
