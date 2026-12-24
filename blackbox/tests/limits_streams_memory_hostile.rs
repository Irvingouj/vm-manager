//! While red: one million callbacks (~277 MiB in previous measurements),
//! 272 MiB of errors or 257 MiB of chunks if every copy is retained.
//! One program at a time, capped at 768 MiB.
use blackbox::body::collect;
use blackbox::engine_memory::{
    MILLION_CALLS, around, around_get, assert_same_process_serves, assert_served, start_hostile,
};
use blackbox::engine_memory::{assert_all_refused, read_twice};
use blackbox::limits::Limited;
use blackbox::memory_cap::locked;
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

#[test]
fn sixteen_streams_given_an_error_of_1_mib_seventeen_times_keep_nothing() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let mut failures = Vec::new();
    stream_ends(
        &h,
        "streams=16&times=17&mib=1&what=error",
        16 * 17,
        &mut failures,
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn an_end_after_an_end_and_a_chunk_after_an_end_are_kept_nowhere() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let mut failures = Vec::new();
    stream_ends(&h, "streams=16&times=17&what=end", 16 * 17, &mut failures);
    stream_ends(
        &h,
        "streams=16&times=257&what=chunk&chunk=65536",
        16 * 258,
        &mut failures,
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
