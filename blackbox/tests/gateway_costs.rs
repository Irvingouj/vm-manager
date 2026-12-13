//! One HTTP request per operation, against the same running Application,
//! User, statement and Resource, on both sides of a Grant revocation.
//! The warm timings include delivery of the answer. They are observations,
//! with no speed threshold. Audit reads happen outside the timed series.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use blackbox::expect::assert_refused;
use blackbox::people::alice;
use blackbox::records::{event, request_of, user_of};
use blackbox::resources::revoke;
use blackbox::scenario::{
    CONTACT, Expected, READERS, RESOURCE, Scenario, ask, assert_entry, assert_refusal, assert_rows,
    op,
};
use blackbox::{fixture_bundle, logs, wait};
use serde_json::json;

#[test]
fn one_accounted_query_per_request_before_and_after_revocation() {
    const SAMPLES: usize = 101;
    let s = Scenario::ready();
    let user = alice().in_groups(&[READERS]);
    let args = ask("select 1 as n");
    let mut requests = BTreeMap::new();
    for allowed in [true, false] {
        if !allowed {
            revoke(&s.admin(), RESOURCE, READERS).expect_status(200);
        }
        let mut warm = Vec::with_capacity(SAMPLES);
        for n in 0..=SAMPLES {
            let began = Instant::now();
            let (response, answer) = s.query(&user, "board", &args);
            let elapsed = began.elapsed();
            if n != 0 {
                warm.push(elapsed);
            }
            assert!(requests.insert(response.request_id(), allowed).is_none());
            if allowed {
                assert_rows(&answer, &["n"], &json!([[1]]), "before revocation");
            } else {
                assert_refusal(
                    &answer,
                    "no-grant",
                    &json!({"resource": RESOURCE, "user": user.id, "needed": "read",
                        "held": null, "through": null, "contact": CONTACT}),
                    "after revocation",
                );
            }
        }
        warm.sort_unstable();
        let outcome = if allowed { "allowed" } else { "no-grant" };
        println!(
            "Gateway query {outcome} warm n={SAMPLES} median={:?} p95={:?}",
            warm[SAMPLES / 2],
            warm[SAMPLES * 95 / 100]
        );
    }

    let entries = wait::poll_until(
        logs::ENTRY_WAIT,
        Duration::from_millis(100),
        || logs::page(&s.admin(), "board", "?limit=1000").entries,
        |entries| entries.len() >= requests.len(),
    );
    let mut seen = BTreeSet::new();
    for entry in &entries {
        let id = entry["request"].as_str().unwrap();
        assert!(requests.contains_key(id) && seen.insert(id), "{entry}");
        assert_eq!(entry["user"], user.id);
        assert_eq!(entry["version"], 1);
        assert_eq!(entry["status"], 200);
        assert_eq!(entry["uncaught"], json!([]));
    }
    assert_eq!(seen.len(), requests.len());
    for entry in s.log() {
        let id = entry["request"].as_str().unwrap();
        let expected = if requests.remove(id).expect("one entry per request") {
            Expected {
                rows: Some(1),
                ..Expected::allowed(id, &user.id, "board")
            }
        } else {
            Expected::refused(id, &user.id, "board", "no-grant")
        };
        assert_entry(&entry, &expected, "one query");
    }
    assert!(requests.is_empty(), "missing entries for {requests:?}");
}

#[test]
fn no_request_takes_priority_over_an_unknown_spelling() {
    let s = Scenario::start();
    let unknown = "qUeRy";
    let bundle =
        fixture_bundle("calls-at-load.js").replace("\"whoami\"", &format!("\"{unknown}\""));
    s.vm.install("load-check", &bundle);
    let response = s.vm.get_as(&alice(), "load-check", "/");
    response.expect_status(200);
    assert_refused(
        &response.json()["atLoad"]["answered"],
        "no-request",
        "at load",
    );
    let record = s.vm.wait_for_record("the unknown call at load", |r| {
        event(r) == "host-call" && r["application"] == "load-check" && r["operation"] == unknown
    });
    assert!(request_of(&record).is_none() && user_of(&record).is_none());
    assert_eq!(record["reason"], "no-request");

    s.install("invoke", "operations.js", &[]);
    let (response, answer) = s.one(&alice(), "invoke", &op(unknown, &json!({})));
    assert_refused(&answer, "unknown-operation", "during the request");
    let records = s.vm.records_of(&response);
    let calls = records.host_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["operation"], unknown);
    assert_eq!(calls[0]["reason"], "unknown-operation");
    assert!(s.log().is_empty());
}
