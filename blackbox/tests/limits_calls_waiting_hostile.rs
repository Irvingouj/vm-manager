//! At most 20,000 calls in a turn (about 110 MiB while red), five turns
//! in the reclamation test (about 550 MiB if all retained).
//! One program at a time under the 768 MiB watchdog.

use std::time::Duration;

use blackbox::engine_memory::{
    MIB, MILLION_CALLS, around_get, around_within, assert_served, start_hostile,
};
use blackbox::limits::Limited;
use blackbox::memory_cap::{held_by, locked};
use serde_json::Value;

const WAITING: u64 = 16_384;
const MADE: u64 = 20_000;

/// `/calls-at-once?n=20000` around the engine process; its body and the
/// count of the request's `host-call` records.
fn twenty_thousand(h: &Limited) -> (Value, usize) {
    let (response, held) = around_get(h, &format!("/calls-at-once?n={MADE}&probe"));
    assert_served(&response, "20,000 calls at once");
    let body = response.json();
    let records = h.vm().records_of(&response).host_calls().len();
    assert_eq!(body["nativeError"], "RangeError", "{body}");
    assert!(
        h.own.entries_of(&response).is_empty(),
        "no entry for the rejected query"
    );
    println!("calls at once: {body}; host-call records {records}");
    held.assert_bounded("20,000 calls at once");
    (body, records)
}

/// The first 16,384 made and answered (1,024 answered, the rest `limit`
/// `calls`: "The bounds", at most 1,024 calls not yet answered), the
/// 16,385th and every later one failed with a `RangeError`, which
/// `env.VM.invoke` (an interface an Application is handed) gives as its
/// promise's rejection, never thrown.
fn assert_the_16385th_threw(body: &Value) {
    assert_eq!(
        body["threw"], 0,
        "none thrown through `env.VM.invoke`: {body}"
    );
    assert_eq!(
        body["rejected"],
        serde_json::json!({ "RangeError": MADE - WAITING }),
        "every call past 16,384 rejected with a `RangeError`: {body}"
    );
    assert_eq!(body["rejectedAt"], WAITING, "from the 16,385th on: {body}");
    assert_eq!(body["counts"]["ok"], 1_024, "{body}");
    assert_eq!(
        body["counts"]["error:limit:calls"],
        WAITING - 1_024,
        "{body}"
    );
}

/// With `request-operations` 16,385: the first 16,384 made and each
/// answered, the 16,385th on a `RangeError`, no record for those, and a
/// call after the answers is served.
#[test]
fn the_16385th_call_waiting_throws_and_the_code_calls_again_once_answered() {
    let _lock = locked();
    let mut limits = MILLION_CALLS.to_vec();
    limits.push(("request-operations", 16_385));
    let h = start_hostile(&limits);
    let (body, records) = twenty_thousand(&h);
    assert_the_16385th_threw(&body);
    assert_eq!(body["after"], "ok", "a call after is served: {body}");
    assert_eq!(
        u64::try_from(records).unwrap_or(0),
        WAITING + 1,
        "a `host-call` record for each call made and the one after, none for those that threw"
    );
}

/// With `request-operations` at its default (10,000): the same, since the
/// 16,384 made are all within 1,024 answered and `calls` (decided before
/// `operations`); they count as the request's calls, so the call after is
/// refused `operations`.
#[test]
fn with_the_default_the_16384_made_count_and_the_call_after_is_refused_operations() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let (body, records) = twenty_thousand(&h);
    assert_the_16385th_threw(&body);
    assert_eq!(body["after"], "error:limit:operations", "{body}");
    assert_eq!(
        u64::try_from(records).unwrap_or(0),
        WAITING + 1,
        "a `host-call` record for each call made and the one after, none for those that threw"
    );
}

/// The request of 20,000 calls made together, five times one after another
/// (each to its end; they land on the engine threads as they come): each
/// served, the engine process not ended, and at most 15 seconds after the
/// last ended, back within 64 MiB of what it held before the first ("The
/// engine process gives back what its requests freed"). The 256 MiB is not
/// asked of the five together (what earlier ones freed may be the process's
/// for up to 10 seconds while the next run); their peak is printed.
#[test]
fn twenty_thousand_calls_five_times_in_a_row_leave_nothing_behind() {
    let _lock = locked();
    let mut limits = MILLION_CALLS.to_vec();
    limits.push(("request-operations", 16_385));
    let h = start_hostile(&limits);
    let process = blackbox::engine_memory::warm(&h);
    let (bodies, held) = around_within(&h, Duration::from_secs(15), || {
        (1..=5)
            .map(|round| {
                let response = h.get(&format!("/calls-at-once?n={MADE}"));
                let now = held_by(process).unwrap_or(0);
                println!(
                    "request {round}: status {}, engine process {} MiB",
                    response.status,
                    now / MIB
                );
                response
            })
            .collect::<Vec<_>>()
    });
    for (round, response) in bodies.iter().enumerate() {
        assert_served(response, &format!("request {}", round + 1));
        assert_the_16385th_threw(&response.json());
    }
    println!(
        "five in a row: peak {} MiB, {} MiB above what it held before",
        held.peak / MIB,
        held.peak.saturating_sub(held.before) / MIB
    );
    assert!(
        held.ended.is_empty(),
        "the engine process not ended; {}",
        held.describe()
    );
    assert!(
        held.after
            .is_some_and(|after| after <= held.before + 64 * MIB),
        "15 s after the last, back within 64 MiB of what it held before the first; {}",
        held.describe()
    );
}
