//! Streams (CONTRACT.md, "Limits per request: What the engine process holds
//! for a request beside its memory is bounded"): a read of a stream that is
//! not one of the request's open streams, or of one that is being read
//! already, is refused where it is asked and the host keeps nothing for it;
//! a stream ends once: after its end or its error a further chunk, end or
//! error given to it is refused and kept nowhere, and the text of its error
//! is read to at most 16,384 bytes.
//!
//! The natives are called directly, past the glue, as the contract says they
//! meet the same bound: `__nativeStreamRead(id, callback)`,
//! `__responseStreamCreate()`, `__responseStreamError(id, text)`,
//! `__responseStreamEnd(id)`, `__responseStreamWrite(id, chunk)` (the
//! fixture is `limits.js`, `/stream-*`). A request that makes a million
//! calls in one turn is given `request-cpu` 60,000 ms and `request-time`
//! 120 s (`engine_memory::MILLION_CALLS`).
//!
//! A stream used as it is meant to be is held by the existing body tests:
//! the request's body read by the code (`body_request.rs`), a response body
//! the code makes as a stream (`body_response.rs`, and `limits.js`'s
//! `/answer-pattern?kind=stream` in `limits_response_at_most.rs`), and
//! puts of the code's own streams (`storage_stream_put.rs`).
//!
//! Hostile: one program at a time (`locked`), the rig's cap 3,072 MiB on the
//! program and its engine processes. Worst case while red: the engine
//! process keeps a million callbacks, or sixteen times seventeen copies of a
//! 32 MiB error (8.5 GiB asked), until its own 2 GiB, where the program ends
//! it (`application-process-ended`, `memory`); the program is not at stake.

use blackbox::body::collect;
use blackbox::engine_memory::{
    MILLION_CALLS, around, around_get, assert_same_process_serves, assert_served, start_hostile,
};
use blackbox::limits::{APP, Limited};
use blackbox::memory_cap::locked;
use blackbox::people::alice;
use serde_json::Value;

const MIB: usize = 1024 * 1024;

/// `POST /stream-read-twice?n=<n>` with a body of 1,000 bytes.
fn read_twice(h: &Limited, n: u64) -> blackbox::Response {
    h.vm()
        .request(APP, &format!("/stream-read-twice?n={n}"))
        .method("POST")
        .as_user(&alice())
        .body(vec![b'x'; 1000])
        .timeout(blackbox::limits::REQUEST_WAIT)
        .send()
}

/// How the reads of a body were answered: refused where asked (thrown) or
/// by the callback with an error; none with bytes or an end.
fn assert_all_refused(body: &Value, n: u64, what: &str) {
    let threw = body["threw"].as_u64().unwrap_or(0);
    let errored = body["got"]["error"].as_u64().unwrap_or(0);
    assert_eq!(
        threw + errored,
        n,
        "{what}: expected each of the {n} reads refused (thrown, or its callback given an error), got {body}"
    );
    assert_eq!(body["got"]["done"], 0, "{what}: {body}");
    assert_eq!(body["got"]["value"], 0, "{what}: {body}");
}

/// Passes now; pins the promise: (runs 2026-12-04, r3, r3b) a read of a
/// stream that is not there is refused (here: three of them; today each
/// callback is given an error).
#[test]
fn a_read_of_a_stream_that_is_not_there_is_refused_where_it_is_asked() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let response = h.get("/stream-reads?n=3");
    assert_served(&response, "three reads");
    let body = response.json();
    println!("three reads: {body}");
    assert_all_refused(&body, 3, "three reads of no stream");
}

/// Red now: each of the million callbacks was given an error (none thrown),
/// served, and the engine process rose from 47 MiB to 324 MiB (277 MiB),
/// 271 MiB after (run 2026-12-04, r3b; in r3, a callback made for each read,
/// the request was ended `memory` at its heap).
#[test]
fn a_million_reads_of_a_stream_that_is_not_there_keep_nothing() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let (response, held) = around_get(&h, "/stream-reads?n=1000000");
    assert_served(&response, "a million reads");
    let body = response.json();
    println!("a million reads: {body}");
    let mut failures = Vec::new();
    collect(&mut failures, "memory", || {
        held.assert_bounded("a million reads of no stream");
    });
    collect(&mut failures, "refused", || {
        assert_all_refused(&body, 1_000_000, "a million reads of no stream");
    });
    collect(&mut failures, "the next request", || {
        assert_same_process_serves(&h, held.process);
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A read of the request's body while a read of it is under way (asked in
/// the same turn, so the first cannot have been answered): the second is
/// refused, the first gets the body's bytes.
///
/// Passes now; pins the promise: (runs 2026-12-04, r3, r3b).
#[test]
fn a_read_of_a_stream_that_is_being_read_is_refused_and_the_first_goes_on() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let response = read_twice(&h, 1);
    assert_served(&response, "two reads");
    let body = response.json();
    println!("two reads: {body}");
    assert_eq!(body["stream"], "number", "the body has a stream: {body}");
    assert!(
        body["first"]["bytes"].as_u64().is_some_and(|b| b > 0),
        "the first read has the body's bytes: {body}"
    );
    assert_all_refused(&body, 1, "the second read");
}

/// Red now: the first read had the 1,000 bytes; of the million beside it
/// 999,999 were given an error and one was given the stream's end (`done`),
/// so the reads waited behind the first; the engine process rose from 47
/// MiB to 324 MiB (277 MiB), 271 MiB after (run 2026-12-04, r3b).
#[test]
fn a_million_reads_of_a_stream_that_is_being_read_keep_nothing() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let (response, held) = around(&h, || read_twice(&h, 1_000_000));
    assert_served(&response, "a million reads beside one");
    let body = response.json();
    println!("a million reads beside one: {body}");
    let mut failures = Vec::new();
    collect(&mut failures, "memory", || {
        held.assert_bounded("a million reads of a stream being read");
    });
    collect(&mut failures, "refused", || {
        assert_all_refused(&body, 1_000_000, "a million reads beside one");
        assert!(
            body["first"]["bytes"].as_u64().is_some_and(|b| b > 0),
            "the first read has the body's bytes: {body}"
        );
    });
    collect(&mut failures, "the next request", || {
        assert_same_process_serves(&h, held.process);
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `GET /stream-ends?...` around the engine process's memory; every case
/// noted in `failures`.
fn stream_ends(h: &Limited, query: &str, calls: u64, failures: &mut Vec<String>) {
    collect(failures, query, || {
        let (response, held) = around_get(h, &format!("/stream-ends?{query}"));
        assert_served(&response, query);
        let body = response.json();
        println!("stream-ends {query}: {body}");
        held.assert_bounded(query);
        assert_eq!(
            body["streams"], 16,
            "{query}: sixteen streams of its own: {body}"
        );
        let answered = body["returned"].as_u64().unwrap_or(0) + body["threw"].as_u64().unwrap_or(0);
        assert_eq!(answered, calls, "{query}: every call made: {body}");
        assert_same_process_serves(h, held.process);
    });
}

/// Sixteen streams of the code's own, each given an error of 32 MiB
/// seventeen times through the native.
///
/// Red now: the engine process was ended at its 2 GiB
/// (`application-process-ended`, `memory`, peak 1,906 MiB from 47 MiB) and
/// the request answered `500` `x-vm-limit: memory` (run 2026-12-04, r3b; r3
/// the same at 2,043 MiB).
#[test]
fn sixteen_streams_given_an_error_of_32_mib_seventeen_times_keep_nothing() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let mut failures = Vec::new();
    stream_ends(
        &h,
        "streams=16&times=17&mib=32&what=error",
        16 * 17,
        &mut failures,
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// An end after an end (seventeen to each of sixteen streams), and a chunk
/// of 65,536 bytes after an end (a thousand to each: 1 GiB if kept).
///
/// Passes now; pins the promise: (runs 2026-12-04, r3, r3b) nothing of them
/// is kept that the engine process's memory shows.
#[test]
fn an_end_after_an_end_and_a_chunk_after_an_end_are_kept_nowhere() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let mut failures = Vec::new();
    stream_ends(&h, "streams=16&times=17&what=end", 16 * 17, &mut failures);
    stream_ends(
        &h,
        "streams=16&times=1000&what=chunk&chunk=65536",
        16 * 1001,
        &mut failures,
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A response whose stream the code errors after a first chunk: what the
/// User and the log see is the same with an error of 10 bytes and with one
/// of 32 MiB (the text read to its 16,384 bytes), and any record of the
/// error holds at most 16,384 bytes of it.
///
/// Passes now; pins the promise: (runs 2026-12-04, r3, r3b).
#[test]
fn a_response_stream_errored_with_32_mib_of_text_is_answered_as_with_10_bytes() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let short = h.get("/stream-errored?bytes=10");
    let long = h.get(&format!("/stream-errored?bytes={}", 32 * MIB));
    println!("short: {}\nlong: {}", short.describe(), long.describe());
    assert_eq!(long.status, short.status, "the same status");
    assert_eq!(
        long.header("x-vm-limit"),
        short.header("x-vm-limit"),
        "the same `x-vm-limit`"
    );
    assert_eq!(long.body(), short.body(), "the same body");
    let kinds = |response: &blackbox::Response| -> Vec<String> {
        h.vm()
            .records_of(response)
            .all
            .iter()
            .map(|r| blackbox::records::event(r).to_owned())
            .collect()
    };
    assert_eq!(kinds(&long), kinds(&short), "the same records, by event");
    for record in &h.vm().records_of(&long).all {
        let text = record.to_string();
        let es = text.matches('e').count();
        assert!(
            es <= 16_384 + 200,
            "a record holds at most 16,384 bytes of the error's text: {} bytes of `e` in a {} record",
            es,
            blackbox::records::event(record)
        );
    }
    h.assert_still_served();
}

/// A read asked after the one before it was answered is a read like any
/// other: a stream of the code's own (`one`, `two`, `three`, its end) and
/// the request's body, each read to its end by the native one read after
/// another: every chunk in order, then the end.
///
/// Passes now; pins the promise: (run 2026-12-04, s2).
#[test]
fn reads_asked_one_after_another_read_a_stream_to_its_end() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let own = h.get("/read-in-turn?kind=own");
    assert_served(&own, "a stream of its own");
    let own = own.json();
    println!("own: {own}");
    assert_eq!(
        own["texts"]
            .as_array()
            .map(|t| t.iter().filter_map(Value::as_str).collect::<String>()),
        Some("onetwothree".to_owned()),
        "every chunk in order: {own}"
    );
    assert_eq!(own["end"], "done", "then the end: {own}");
    let body = h
        .vm()
        .request(APP, "/read-in-turn?kind=body")
        .method("POST")
        .as_user(&alice())
        .body(vec![b'x'; 200_000])
        .timeout(blackbox::limits::REQUEST_WAIT)
        .send();
    assert_served(&body, "the request's body");
    let body = body.json();
    let read: usize = body["texts"]
        .as_array()
        .map(|t| t.iter().filter_map(Value::as_str).map(str::len).sum())
        .unwrap_or(0);
    println!(
        "body: {} chunks, {read} bytes, end {}",
        body["texts"].as_array().map_or(0, Vec::len),
        body["end"]
    );
    assert_eq!(read, 200_000, "the whole body");
    assert_eq!(body["end"], "done", "then the end");
}
