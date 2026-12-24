//! Stream semantics. Worst case while red: 65 queued reads or a
//! 32 MiB stream error. One program at a time under the 768 MiB watchdog.
use blackbox::engine_memory::{assert_all_refused, assert_served, read_twice, start_hostile};
use blackbox::limits::APP;
use blackbox::memory_cap::locked;
use blackbox::people::alice;
use serde_json::Value;

const MIB: usize = 1024 * 1024;

#[test]
fn cancelled_reads_keep_their_callback_places_until_delivery() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let response = h.get("/cancelled-reads");
    assert_served(&response, "cancelled reads");
    let body = response.json();
    assert_eq!(body["before"], 0, "64 callbacks still pending: {body}");
    assert_eq!(body["refused"]["name"], "RangeError", "65th read: {body}");
    assert_eq!(body["extra"], 0, "no callback for the refused read: {body}");
    assert_eq!(
        body["callbacks"], 64,
        "accepted callbacks delivered: {body}"
    );
    assert_eq!(body["done"], true, "a new read after delivery: {body}");
    h.assert_still_served();
}

#[test]
fn every_chunk_end_or_error_after_the_first_end_or_error_is_refused() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let response = h.get("/after-stream-end");
    assert_served(&response, "closing a stream twice");
    assert_eq!(response.json()["accepted"], serde_json::json!([]));
    h.assert_still_served();
}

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

/// A read of the request's body while a read of it is under way (asked in
/// the same turn, so the first cannot have been answered): the second is
/// refused, the first gets the body's bytes.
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

/// A response whose stream the code errors after a first chunk: what the
/// User and the log see is the same with an error of 10 bytes and with one
/// of 32 MiB (the text read to its 16,384 bytes), and any record of the
/// error holds at most 16,384 bytes of it.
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
