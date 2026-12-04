//! What a load can reach (CONTRACT.md, "A Version is made only of a bundle
//! that loads": "The load can reach nothing a request could not, and less"):
//! a host operation and `fetch` made at the top level, each in try/catch,
//! are refused `no-request`, so the bundle loads and the Version is made; no
//! Operation log entry of the Application is `allowed`, and the outside
//! stand-in sees no call.
//!
//! Passes now; pins that the load made when a Version is sent (and the one
//! made to serve) reaches nothing: today only the load to serve runs.

use std::time::Duration;

use blackbox::admin::every_entry;
use blackbox::outbound::listed;
use blackbox::people::{alice, wanda};
use blackbox::storage::{FILE_READERS, MARKETING, Storage};
use blackbox::vm::fixture_bundle;
use blackbox::wait;
use serde_json::Value;

const APP: &str = "reaches";

/// The refusal's reason, whether the call answered a refusal (the raw host
/// interface) or rejected with one (`fetch`).
fn reason_of(report: &Value) -> Option<&str> {
    report["answered"]["refused"]["refusal"]["reason"]
        .as_str()
        .or_else(|| report["rejected"]["refused"]["refusal"]["reason"].as_str())
}

#[test]
fn a_query_and_a_storage_get_at_the_top_level_are_refused_no_request_and_the_version_is_made() {
    let s = Storage::ready();
    s.register_postgres("ledger");
    s.install(
        APP,
        "reaches-at-load.js",
        &[
            (MARKETING, "storage", "read"),
            ("ledger", "postgres", "read"),
        ],
    );
    let (_, body) = s.post(
        &wanda().in_groups(&[FILE_READERS]),
        APP,
        "/",
        &serde_json::json!({}),
    );
    for name in ["query", "storage"] {
        assert_eq!(
            reason_of(&body["atLoad"][name]),
            Some("no-request"),
            "{name} at the top level: {body}"
        );
    }
    let (entries, _) = every_entry(&s.vm, &format!("application={APP}"), 1000);
    let allowed: Vec<&Value> = entries
        .iter()
        .filter(|e| e["outcome"] == "allowed")
        .collect();
    assert!(
        allowed.is_empty(),
        "no allowed operation at load: {allowed:?}"
    );
}

#[test]
fn a_fetch_at_the_top_level_is_refused_no_request_and_the_outside_sees_nothing() {
    let (o, origin) = listed();
    let bundle = format!(
        "const LOAD_FETCH_URL = {:?};\n{}",
        origin.url("/at-load"),
        fixture_bundle("reaches-at-load.js")
    );
    o.vm.install(APP, &bundle);
    let answer = o.vm.get_as(&alice(), APP, "/");
    answer.expect_status(200);
    let body = answer.json();
    assert_eq!(
        reason_of(&body["atLoad"]["fetch"]),
        Some("no-request"),
        "{body}"
    );
    // Long enough for a call the load made to have reached the origin.
    wait::rounds(10, Duration::from_millis(100), |_| {
        origin.assert_untouched("a fetch made while loading");
    });
    let (entries, _) = every_entry(&o.vm, &format!("application={APP}"), 1000);
    let allowed: Vec<&Value> = entries
        .iter()
        .filter(|e| e["outcome"] == "allowed")
        .collect();
    assert!(allowed.is_empty(), "no allowed fetch at load: {allowed:?}");
}
