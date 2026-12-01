//! The code cannot end a stream a call has taken (CONTRACT.md, "Storage:
//! Through the raw interface", the item "A stream given to a `put` is the
//! put's from the call on": "It holds of every function the code can reach,
//! the platform's glue's own included: none of them ends a stream that a call
//! has taken (a cancel of it does nothing and the put, or the `fetch`, goes
//! on), so that an Operation log entry says `request-ended` only of a request
//! that ended"; ticket #100).
//!
//! The code makes a stream of the platform's own kind by the runtime's
//! globals the code can reach (`__responseStreamCreate()`, the body marker
//! `{ "$pumped": id }`, `__responseStreamWrite`, `__responseStreamEnd`), as
//! `outbound_review.rs` does for `fetch` ("The body markers, by hand"), gives
//! it as the body of a `storage.put` through the raw interface (route
//! `/pumped-cancel` of `fixtures/storage-stream-put.js`) or of a `fetch` to
//! the rig's far server (route `/native-hand` of `fixtures/outbound.js`,
//! with the step `cancel`), writes two chunks, calls `__nativeStreamCancel`
//! on the stream, and then:
//!
//! - variant "end": writes a third chunk and ends the stream properly: the
//!   call went on, so the put lands whole with all three chunks (or the far
//!   server got all three), its entry is `allowed`, and no entry of the
//!   request says `request-ended`;
//! - variant "go-on": goes on and answers `200` after 500 ms without ending
//!   the stream: the route reports in its body whether the call had settled
//!   when it answered (it must not have: nothing ended it while its request
//!   was in flight), and afterwards the call, still under way when its
//!   request ended, is given up as any operation still running at its
//!   request's end is: its entry `failed` with `error` `request-ended`,
//!   which is right there, for a request that did end (the log's `time` is
//!   when an entry was written, so the order is held by the route's
//!   `settled` report and not by a time).
//!
//! Not known: whether the runtime lets the code do this at all (a bare
//! `{ "$pumped": id }` as a put's body is not named by the contract; the
//! first call may throw or be refused): then a test fails saying what the
//! route found (`steps`, the put's answer), and nothing here is a verdict on
//! the promise. Worst case while red: a put or a call that ends early with
//! the wrong cause, nothing allocates. Cap 768 MiB (program and engine
//! processes together). Time: a few seconds each; programs and far servers
//! are ended when dropped, whatever happens. One program at a time.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use blackbox::VmOptions;
use blackbox::outbound::{APP, OPEN_LOOPBACK, Origin, Outbound, Reply, Setup, segment};
use blackbox::people::{bob, wanda};
use blackbox::storage::{FILE_WRITERS, MARKETING, STREAM_PUT, Storage};
use blackbox::wait::poll_until;
use serde_json::{Value, json};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn locked() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn chunks() -> [String; 3] {
    ["A".repeat(100), "B".repeat(100), "C".repeat(100)]
}

fn all_three() -> String {
    chunks().concat()
}

fn options() -> VmOptions {
    VmOptions::new().memory_cap_mib(768)
}

/// Says `request-ended` in no entry of these.
fn assert_no_request_ended(entries: &[Value], context: &str) {
    assert!(
        entries.iter().all(|e| e["error"] != "request-ended"),
        "{context}: expected no entry to say `request-ended`, got {entries:?}"
    );
}

// ---- a put ----------------------------------------------------------------

fn pumped_put(variant: &str, key: &str) -> (Storage, blackbox::Response, Value) {
    let s = Storage::ready_streams_with(&options());
    let (response, body) = s.post(
        &wanda().in_groups(&[FILE_WRITERS]),
        STREAM_PUT,
        "/pumped-cancel",
        &json!({ "resource": MARKETING, "key": key, "variant": variant, "chunks": chunks() }),
    );
    (s, response, body)
}

#[test]
fn a_cancel_of_a_stream_a_put_has_taken_does_nothing_and_the_put_lands_whole() {
    // Not known: see the header. The put's body is the platform's own stream
    // made by hand; after two chunks the code calls the cancel global, then
    // writes the third chunk and ends the stream.
    let _lock = locked();
    let (s, response, body) = pumped_put("end", "taken/whole.bin");
    assert!(
        body["steps"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty),
        "expected the writes of the code to the stream to go through, the route found {body}"
    );
    assert!(
        body["answer"]["ok"].is_object(),
        "expected the put to go on after the cancel and land (`ok`), got {body}"
    );
    let landed = std::fs::read(s.dir(MARKETING).join("taken/whole.bin"))
        .unwrap_or_else(|e| panic!("expected the file to land: {e}; the route found {body}"));
    assert_eq!(
        landed,
        all_three().into_bytes(),
        "expected all three chunks, whole, in the file (the cancel did nothing), the route found {body}"
    );
    let entries = s.entries_eventually(&response, 1);
    assert_eq!(entries.len(), 1, "expected one entry, got {entries:?}");
    assert_eq!(entries[0]["operation"], "storage.put", "{entries:?}");
    assert_eq!(entries[0]["outcome"], "allowed", "{entries:?}");
    assert_no_request_ended(&entries, "the put after a cancel and the stream's end");
}

#[test]
fn a_cancel_of_a_stream_a_put_has_taken_leaves_the_put_under_way_until_its_request_ends() {
    // Not known: see the header. The code answers after 500 ms without
    // ending the stream.
    let _lock = locked();
    let (s, response, body) = pumped_put("go-on", "taken/going.bin");
    assert!(
        body["steps"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty),
        "expected the writes of the code to the stream to go through, the route found {body}"
    );
    assert_eq!(
        body["settledBeforeAnswer"], false,
        "expected the put to be still under way when the code answered (nothing ended it while its request was in flight), the route found {body}"
    );
    // Given up as any put still running at its request's end is.
    let entries = s.entries_eventually(&response, 1);
    assert_eq!(entries.len(), 1, "expected one entry, got {entries:?}");
    assert_eq!(entries[0]["operation"], "storage.put", "{entries:?}");
    assert_eq!(entries[0]["outcome"], "failed", "{entries:?}");
    assert_eq!(
        entries[0]["error"], "request-ended",
        "expected the put still under way at its request's end to be given up as `request-ended`, got {entries:?}"
    );
    assert!(
        !s.dir(MARKETING).join("taken/going.bin").exists(),
        "expected nothing to land for a put given up"
    );
}

// ---- a fetch ----------------------------------------------------------------

fn start_outbound() -> Outbound {
    let mut setup = Setup::new(&OPEN_LOOPBACK);
    setup.options = setup.options.clone().memory_cap_mib(768);
    setup.start(&[])
}

/// `/native-hand` with these steps; the response and the fixture's JSON.
fn hand(o: &Outbound, steps: &Value) -> (blackbox::Response, Value) {
    let response =
        o.vm.request(
            APP,
            &format!("/native-hand?steps={}", segment(&steps.to_string())),
        )
        .as_user(&bob())
        .method("POST")
        .body(b"")
        .timeout(Duration::from_secs(90))
        .send();
    assert_eq!(response.status, 200, "{}", response.describe());
    let body = response.json();
    (response, body)
}

fn fetch_steps(origin: &Origin, variant: &str) -> Value {
    let [a, b, c] = chunks();
    let mut steps = vec![
        json!({ "create": "p" }),
        json!({ "start": "c", "args": { "url": origin.url("/taken"), "method": "POST", "body": { "$pumped": "@p" } } }),
        json!({ "write": "@p", "text": a, "nowait": true }),
        json!({ "write": "@p", "text": b, "nowait": true }),
        json!({ "sleep": 200 }),
        json!({ "cancel": "@p" }),
    ];
    if variant == "end" {
        steps.push(json!({ "write": "@p", "text": c, "nowait": true }));
        steps.push(json!({ "sleep": 200 }));
        steps.push(json!({ "end": "@p" }));
        steps.push(json!({ "await": "c" }));
    } else {
        steps.push(json!({ "sleep": 500 }));
    }
    Value::Array(steps)
}

/// What the route's steps threw, other than the cancel (a cancel that throws
/// does nothing to the stream; it is told, not held against the promise).
fn threw_besides_cancel(body: &Value) -> Vec<String> {
    body["outs"]
        .as_object()
        .map(|outs| {
            outs.iter()
                .filter(|(name, _)| name.starts_with("step-threw") && *name != "step-threw-cancel")
                .map(|(name, value)| format!("{name}: {value}"))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_cancel_of_a_stream_a_fetch_has_taken_does_nothing_and_the_call_goes_on() {
    // Not known: see the header. The far server answers once it has read the
    // body, so the call completes only if the stream was not ended.
    let _lock = locked();
    let o = start_outbound();
    let origin = o.origin();
    o.allow(&origin.host());
    let (response, body) = hand(&o, &fetch_steps(&origin, "end"));
    assert_eq!(
        threw_besides_cancel(&body),
        Vec::<String>::new(),
        "expected the writes and the end to go through, the route found {body}"
    );
    assert!(
        body["outs"]["c"]["resolved"]["ok"].is_object(),
        "expected the call to go on after the cancel and be answered, got {body}"
    );
    let seen = origin.wait_requests(1, Duration::from_secs(10));
    assert_eq!(seen.len(), 1, "expected one request at the far server");
    assert!(
        seen[0].body_complete && seen[0].text() == all_three(),
        "expected the far server to get all three chunks whole, got {}",
        seen[0].describe()
    );
    let entries = fetch_entries(&o, &response);
    assert_eq!(
        entries.len(),
        1,
        "expected one `fetch` entry, got {entries:?}"
    );
    assert_eq!(entries[0]["outcome"], "allowed", "{entries:?}");
    assert_no_request_ended(&entries, "the call after a cancel and the stream's end");
}

#[test]
fn a_cancel_of_a_stream_a_fetch_has_taken_leaves_the_call_under_way_until_its_request_ends() {
    // Not known: see the header. The far server answers nothing, so the call
    // is under way until its request ends.
    let _lock = locked();
    let o = start_outbound();
    let origin = o.origin();
    o.allow(&origin.host());
    origin.always(Reply::never(Duration::from_secs(60)));
    let (response, body) = hand(&o, &fetch_steps(&origin, "go-on"));
    assert_eq!(
        threw_besides_cancel(&body),
        Vec::<String>::new(),
        "expected the writes to go through, the route found {body}"
    );
    assert!(
        body["settled"]["c"].is_null(),
        "expected the call to be still under way when the code answered (nothing ended it while its request was in flight), the route found {body}"
    );
    let entries = fetch_entries(&o, &response);
    assert_eq!(
        entries.len(),
        1,
        "expected one `fetch` entry, got {entries:?}"
    );
    assert_eq!(entries[0]["outcome"], "failed", "{entries:?}");
    assert_eq!(
        entries[0]["error"], "request-ended",
        "expected the call still under way at its request's end to be given up as `request-ended`, got {entries:?}"
    );
}

/// The `fetch` entries of the request, once none is `unfinished` (at most 5
/// seconds).
fn fetch_entries(o: &Outbound, response: &blackbox::Response) -> Vec<Value> {
    let id = response.request_id();
    poll_until(
        Duration::from_secs(5),
        Duration::from_millis(100),
        || {
            o.entries()
                .into_iter()
                .filter(|e| e["request"].as_str() == Some(id.as_str()) && e["operation"] == "fetch")
                .collect::<Vec<Value>>()
        },
        |found| !found.is_empty() && found.iter().all(|e| e["outcome"] != "unfinished"),
    )
}
