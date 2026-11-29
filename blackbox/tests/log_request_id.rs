//! Every record made while a request is served carries its `request`
//! (CONTRACT.md, "What the log records per request": "Every record made
//! while a request is served carries its `request`"; ADR 0028): a Grant
//! set or revoked through the API and a Resource registered have a member
//! `request` equal to the `x-vm-request-id` of the answer that caused
//! them; two requests give two ids, each on its own record; a record made
//! outside any request (`listening`) has no `request` member.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use blackbox::resources::{records_waited, revoke};
use blackbox::scenario::{RESOURCE, Scenario, resource_body};
use serde_json::Value;

/// The one record of `event` for this `group` (or, with none, the only
/// one), failing the test with the whole list otherwise.
fn the_record(s: &Scenario, event: &str, group: Option<&str>, count: usize) -> Value {
    let records = records_waited(&s.vm, event, count);
    let found: Vec<&Value> = records
        .iter()
        .filter(|r| group.is_none_or(|g| r["group"] == g))
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected one `{event}` record (group {group:?}), got {records:?}"
    );
    found[0].clone()
}

fn assert_carries(record: &Value, answer_id: &str, what: &str) {
    assert_eq!(
        record["request"].as_str(),
        Some(answer_id),
        "{what}: expected the record's `request` to equal the answer's x-vm-request-id {answer_id:?}, got {record}"
    );
}

#[test]
fn a_resource_registered_carries_the_request_of_the_answer_that_made_it() {
    let s = Scenario::start();
    let answer = s
        .admin()
        .create_resource(&resource_body(RESOURCE, &s.db, &s.db.reader));
    answer.expect_status(201);
    let record = the_record(&s, "resource-registered", None, 1);
    assert_carries(&record, &answer.request_id(), "resource-registered");
}

#[test]
fn a_grant_set_and_a_grant_revoked_carry_the_request_of_the_answer_that_made_them() {
    let s = Scenario::start();
    s.register(RESOURCE);
    let set = s.admin().grant(RESOURCE, "sre", "read");
    set.expect_status(200);
    let set_record = the_record(&s, "grant-set", Some("sre"), 1);
    assert_carries(&set_record, &set.request_id(), "grant-set");

    let revoked = revoke(&s.admin(), RESOURCE, "sre");
    revoked.expect_status(200);
    let revoked_record = the_record(&s, "grant-revoked", Some("sre"), 1);
    assert_carries(&revoked_record, &revoked.request_id(), "grant-revoked");

    assert_ne!(
        set.request_id(),
        revoked.request_id(),
        "two requests, two ids"
    );
    assert_ne!(
        set_record["request"], revoked_record["request"],
        "each request's id is on its own record"
    );
}

#[test]
fn two_grants_set_by_two_requests_each_carry_their_own_id() {
    let s = Scenario::start();
    s.register(RESOURCE);
    let first = s.admin().grant(RESOURCE, "ops", "read");
    let second = s.admin().grant(RESOURCE, "sre", "write");
    first.expect_status(200);
    second.expect_status(200);
    assert_ne!(first.request_id(), second.request_id());
    let records = records_waited(&s.vm, "grant-set", 2);
    assert_eq!(records.len(), 2, "two Grants set: {records:?}");
    let of = |group: &str| {
        records
            .iter()
            .find(|r| r["group"] == group)
            .unwrap_or_else(|| panic!("expected a `grant-set` for {group:?}, got {records:?}"))
    };
    assert_carries(of("ops"), &first.request_id(), "first grant-set");
    assert_carries(of("sre"), &second.request_id(), "second grant-set");
}

#[test]
fn a_record_made_outside_any_request_has_no_request_member() {
    let s = Scenario::start();
    let listening = s.vm.listening();
    assert_eq!(listening["event"], "listening", "{listening}");
    assert!(
        listening.get("request").is_none(),
        "expected `listening` to have no `request` member, got {listening}"
    );
}
