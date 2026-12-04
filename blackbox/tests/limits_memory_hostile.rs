//! `request-memory`, lowered and raised, for the heap and for buffers, and
//! what the User is answered when a request is ended for memory
//! (CONTRACT.md, "Limits per request": the table, "A change holds ...",
//! "A request ended at a limit: what the User is answered", the row
//! `memory`).
//!
//! One program of this file at a time, each ended by the rig at 768 MiB.
//! Sizes just past the bound tested: 32 MiB under a limit of 16, 100 MiB
//! under 128, 24 MiB of buffers or a native's answers under 16. Worst case while red: the limit is 64 MiB whatever is set, so
//! a fill to 32 MiB is allowed and one to 100 MiB ends at 64 (neither grows
//! without bound); `/oom` (`new Array(2**27).fill(0)`, about 1 GiB asked in
//! one piece) ends its engine process, which the program and the rig's cap
//! hold as in `process_fault.rs`.

use std::thread;
use std::time::Duration;

use blackbox::VmOptions;
use blackbox::limits::{Limited, assert_ended_at, put_back, set};
use blackbox::memory_cap::locked;
use blackbox::records::event;
use blackbox::wait;

fn start() -> Limited {
    Limited::start_with(&VmOptions::new().memory_cap_mib(768))
}

/// Red now: no `/v1/limits`.
#[test]
fn request_memory_lowered_ends_a_heap_of_32_mib_and_raised_holds_100_mib() {
    let _lock = locked();
    let h = start();
    set(h.vm(), "request-memory", 16);
    assert_ended_at(&h.get("/heap?mib=32"), "memory", Some(16));
    h.assert_still_served();
    put_back(h.vm(), "request-memory");
    h.get("/heap?mib=32").expect_status(200);
    set(h.vm(), "request-memory", 128);
    let answer = h.get("/heap?mib=100");
    assert_eq!(answer.status, 200, "{}", answer.describe());
}

/// Buffers are counted apart from the heap: under 16, 24 MiB of
/// `ArrayBuffer`s the code makes end the request (`memory`, "made a buffer
/// past what its buffers may hold"); under 128, 100 MiB are kept. Worst
/// case while red: 100 MiB of buffers, under the cap.
#[test]
fn request_memory_bounds_buffers_apart_lowered_and_raised() {
    let _lock = locked();
    let h = start();
    set(h.vm(), "request-memory", 16);
    assert_ended_at(&h.get("/buffers?mib=24"), "memory", Some(16));
    h.assert_still_served();
    set(h.vm(), "request-memory", 128);
    let raised = h.get("/buffers?mib=100");
    raised.expect_status(200);
    assert_eq!(
        raised.json(),
        serde_json::json!({ "kept": 100, "threw": null }),
        "100 MiB of buffers kept under 128"
    );
}

/// A native's answer that would pass the buffers' bound throws a
/// `RangeError` the code may catch ("No argument and no native of the
/// runtime lets an Application stop the program", kept by the table's
/// `request-memory`): under 16, six times what `TextEncoder.encode`
/// answers for 4 MiB is refused to the code, and the request answers `200`.
/// Worst case while red: 24 MiB of answers kept, under the cap.
#[test]
fn a_native_s_answer_past_the_buffers_bound_is_a_range_error_to_the_code() {
    let _lock = locked();
    let h = start();
    set(h.vm(), "request-memory", 16);
    let answer = h.get("/encode?mib=4&times=6");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(body["name"], "RangeError", "{body}");
    assert!(
        body["kept"].as_u64().is_some_and(|k| k < 6),
        "not all six kept: {body}"
    );
    h.assert_still_served();
}

/// Red now: the `500`s have no `x-vm-limit`.
#[test]
fn every_request_under_way_in_a_process_that_ended_for_memory_is_answered_memory() {
    let _lock = locked();
    let h = start();
    thread::scope(|scope| {
        let beside = scope.spawn(|| h.get("/wait?ms=20000&say=beside"));
        let line = "waiting beside";
        wait::until(
            "the request beside given to the code",
            Duration::from_secs(30),
            Duration::from_millis(50),
            || {
                h.vm()
                    .records()
                    .iter()
                    .any(|r| event(r) == "printed" && r["message"] == line)
                    .then_some(())
            },
        );
        assert_ended_at(&h.get("/oom"), "memory", None);
        assert_ended_at(&beside.join().unwrap(), "memory", None);
    });
    // Past the wait after a first early fall.
    wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(200),
        || h.get("/spin?ms=1").status,
        |status| *status == 200,
    );
    h.assert_still_served();
}

/// Red now: the `500` has no `x-vm-limit`.
#[test]
fn a_heap_filled_in_small_pieces_is_memory_with_the_default() {
    let _lock = locked();
    let h = start();
    assert_ended_at(&h.get("/heap?mib=80"), "memory", Some(64));
    h.assert_still_served();
    let id = h.get("/heap?mib=80").request_id();
    let record = h.vm().wait_for_record("the request's record", |r| {
        event(r) == "request" && r["request"] == id.as_str()
    });
    assert_eq!(record["limit"], "memory", "{record}");
}
