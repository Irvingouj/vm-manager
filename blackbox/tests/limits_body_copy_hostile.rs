//! A response's body is refused before it is copied (CONTRACT.md, "Limits
//! per request: A response's body is refused before it is copied"): under
//! `request-memory` 512 and `response-size` 1, three requests at once that
//! each make a buffer of 510 MiB, fill it and answer it whole are each
//! answered `500` with `x-vm-limit: response-size`, and their engine
//! process is the same process afterwards (no `application-process-ended`,
//! no second `application-process-started`). With the copy, the three
//! buffers and their copies pass the engine process's 2 GiB ("Each
//! Application's code runs in a process of its own") and end it,
//! `application-process-ended` with `reason` `memory`.
//!
//! The fixture is `limits.js`, `/answer-buffer?mib=510`.
//!
//! One program of this file at a time, alone, capped at 3 GiB (the
//! program and its engine processes: the engine process's own 2 GiB is
//! below it). Worst case while red: the engine process reaches its 2 GiB
//! and is ended (its cap); the program is not at stake.
//!
//! Red now (stage C is not built; run 2026-12-04, log o7-copy.log): the
//! three were each answered `500` with `x-vm-limit: memory`, and the engine
//! process was ended, `application-process-ended` `reason` `memory`,
//! `requests` 3, in 1.9 s.

use std::thread;

use blackbox::admin;
use blackbox::limits::{APP, Limited, set};
use blackbox::memory_cap::locked;
use blackbox::records::event;
use serde_json::Value;

fn process_records(h: &Limited, wanted: &str) -> Vec<Value> {
    h.vm()
        .records()
        .into_iter()
        .filter(|r| event(r) == wanted && r["application"] == APP)
        .collect()
}

#[test]
fn three_bodies_of_510_mib_past_response_size_are_refused_before_their_copy() {
    let _lock = locked();
    let h = Limited::start_with(&admin::options().memory_cap_mib(3072));
    set(h.vm(), "request-memory", 512);
    set(h.vm(), "response-size", 1);
    // The engine process is started by a first, small request.
    h.get("/spin?ms=1").expect_status(200);
    let started_before = process_records(&h, "application-process-started");
    let answers = thread::scope(|scope| {
        let handles: Vec<_> = (0..3)
            .map(|_| scope.spawn(|| h.get("/answer-buffer?mib=510")))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    let ended = process_records(&h, "application-process-ended");
    let started = process_records(&h, "application-process-started");
    println!(
        "answers {:?}; processes ended {ended:?}",
        answers
            .iter()
            .map(|a| (a.status, a.header("x-vm-limit").map(str::to_owned)))
            .collect::<Vec<_>>()
    );
    for (n, answer) in answers.iter().enumerate() {
        assert_eq!(
            (answer.status, answer.header("x-vm-limit")),
            (500, Some("response-size")),
            "request {n}: `500` `response-size`; the processes ended: {ended:?}\n{}",
            answer.describe()
        );
    }
    assert!(
        ended.is_empty(),
        "the engine process is the same afterwards, none ended: {ended:?}"
    );
    h.get("/spin?ms=1").expect_status(200);
    let started_after = process_records(&h, "application-process-started");
    assert_eq!(
        started_after.len(),
        started_before.len(),
        "no second engine process was started (before {started_before:?}, after the three {started:?}, after the next {started_after:?})"
    );
}
