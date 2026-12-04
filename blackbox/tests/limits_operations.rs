//! One request's calls, in all (CONTRACT.md, "Limits per request": "One
//! request's calls, in all"): every call counts, whatever it is answered;
//! the one past `request-operations` and every later one is answered
//! `{ error: { kind: "limit", limit: "operations" } }`, has no Operation
//! log entry and a `host-call` record `refused` `limit`; the request is not
//! ended; the next request starts at nothing.
//!
//! Red now: there is no count (10,001 calls are all answered) and no
//! `/v1/limits`.

use blackbox::admin::every_entry;
use blackbox::dev::percent_encode;
use blackbox::limits::{APP, Limited, set};
use blackbox::records::{event, request_of};
use serde_json::{Value, json};

fn calls(
    h: &Limited,
    n: usize,
    round: usize,
    op: &str,
    args: &Value,
) -> (blackbox::Response, Value) {
    let answer = h.get(&format!(
        "/calls?n={n}&round={round}&op={}&args={}",
        percent_encode(op),
        percent_encode(&args.to_string())
    ));
    assert_eq!(
        answer.status,
        200,
        "the request is not ended\n{}",
        answer.describe()
    );
    let counts = answer.json()["counts"].clone();
    (answer, counts)
}

const OPERATIONS: &str = "error:limit:operations";

#[test]
fn with_the_default_the_10001st_call_and_the_next_are_operations_and_the_next_request_starts_at_nothing()
 {
    let h = Limited::start();
    let (_, counts) = calls(&h, 10_002, 1000, "whoami", &json!({}));
    assert_eq!(
        counts,
        json!({ "ok": 10_000, OPERATIONS: 2 }),
        "10,000 answered as themselves, the 10,001st and the next `operations`"
    );
    let (_, counts) = calls(&h, 5, 1000, "whoami", &json!({}));
    assert_eq!(
        counts,
        json!({ "ok": 5 }),
        "the next request starts at nothing"
    );
}

#[test]
fn a_lowered_limit_answers_the_sixth_and_refused_calls_count() {
    let h = Limited::start();
    set(h.vm(), "request-operations", 5);
    let (answer, counts) = calls(&h, 7, 1000, "whoami", &json!({}));
    assert_eq!(counts, json!({ "ok": 5, OPERATIONS: 2 }));
    assert_eq!(
        answer.json()["last"],
        json!({ "error": { "kind": "limit", "limit": "operations" } })
    );
    // Calls the host refuses count: an operation it does not know, and a
    // malformed one.
    for (op, args) in [("no-such-operation", json!({})), ("query", json!(5))] {
        let (_, counts) = calls(&h, 7, 1000, op, &args);
        assert_eq!(counts[OPERATIONS], 2, "{op}: {counts}");
        let others: u64 = counts
            .as_object()
            .map(|o| {
                o.iter()
                    .filter(|(k, _)| *k != OPERATIONS)
                    .filter_map(|(_, v)| v.as_u64())
                    .sum()
            })
            .unwrap_or_default();
        assert_eq!(others, 5, "{op}: five answered as themselves: {counts}");
    }
}

/// A call past the 1,024 not yet answered is answered `calls` (that bound
/// is decided first) and counts towards `request-operations`: with the
/// limit at 1,100, 1,100 calls made at once (some of them `calls`) use it
/// up, and a later call made alone is `operations`.
#[test]
fn a_call_past_the_1024_at_once_is_calls_and_counts() {
    let h = Limited::start();
    set(h.vm(), "request-operations", 1100);
    let answer = h.get("/calls?n=1100&round=1100&then=1");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    // How many are answered before the loop has made them all depends on
    // the machine's speed; at most 1,024 are `ok`, the rest `calls`.
    let ok = body["counts"]["ok"].as_u64().unwrap_or(0);
    let past = body["counts"]["error:limit:calls"].as_u64().unwrap_or(0);
    assert!(
        past > 0 && ok + past == 1100,
        "answered as themselves or `calls`, some `calls`: {body}"
    );
    assert_eq!(
        body["after"],
        json!({ OPERATIONS: 1 }),
        "the refused calls counted: {body}"
    );
}

#[test]
fn a_call_refused_for_operations_has_no_operation_log_entry_and_a_refused_limit_record() {
    let h = Limited::start();
    set(h.vm(), "request-operations", 2);
    let args = json!({ "own": true, "as": "application", "sql": "select 1" });
    let (answer, counts) = calls(&h, 3, 1000, "query", &args);
    assert_eq!(counts, json!({ "ok": 2, OPERATIONS: 1 }));
    let id = answer.request_id();
    let (entries, _) = every_entry(h.vm(), &format!("application={APP}"), 1000);
    let of_request: Vec<&Value> = entries
        .iter()
        .filter(|e| e["request"] == id.as_str())
        .collect();
    assert_eq!(
        of_request.len(),
        2,
        "two entries, none for the refused call: {of_request:?}"
    );
    h.vm().records_of(&answer);
    let refused: Vec<Value> = h
        .vm()
        .records()
        .into_iter()
        .filter(|r| {
            event(r) == "host-call"
                && request_of(r) == Some(id.as_str())
                && r["outcome"] == "refused"
                && r["reason"] == "limit"
        })
        .collect();
    assert_eq!(refused.len(), 1, "{refused:?}");
}
