//! The runtime's own natives for kinds of operation the platform does not
//! serve are not there (CONTRACT.md, "No argument and no native of the
//! runtime lets an Application stop the program": "What Application code
//! can reach"): absent at load and in a request, nothing brings them back,
//! and what the platform serves still works.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use blackbox::{User, Vm};
use serde_json::Value;

fn report() -> (Vm, Value) {
    let vm = Vm::with_stand_in(&[("absent", "natives-absent.js")]);
    let response = vm.get_as(&User::new("alice"), "absent", "/report");
    response.expect_status(200);
    let body = response.json();
    (vm, body)
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|x| x.as_str().unwrap_or("?").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn present_in(scope: &Value) -> Vec<String> {
    scope["typeofs"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, t)| *t != "undefined")
        .map(|(n, t)| format!("{n}: {t}"))
        .collect()
}

#[test]
fn none_of_the_natives_is_there_at_load() {
    let (_vm, body) = report();
    let scope = &body["atLoad"];
    assert_eq!(
        scope["typeofs"].as_object().unwrap().len(),
        24,
        "expected all 24 names to be looked at, got {scope}"
    );
    assert_eq!(
        present_in(scope),
        Vec::<String>::new(),
        "expected `typeof` of each listed name to be \"undefined\" at load"
    );
}

#[test]
fn none_of_the_natives_is_there_in_a_request() {
    let (_vm, body) = report();
    let scope = &body["inRequest"];
    assert_eq!(
        present_in(scope),
        Vec::<String>::new(),
        "expected `typeof` of each listed name to be \"undefined\" in a request"
    );
}

#[test]
fn no_own_property_of_global_this_begins_with_a_removed_prefix() {
    let (_vm, body) = report();
    for when in ["atLoad", "inRequest", "after"] {
        assert_eq!(
            names(&body[when]["prefixed"]),
            Vec::<String>::new(),
            "expected no own property of globalThis to begin __nativeBinding (but __nativeBindingInvoke), __nativeObject, __nativeDurableObject or __nativeWebSocket ({when})"
        );
    }
}

#[test]
fn no_object_the_code_can_reach_has_one_of_them() {
    let (_vm, body) = report();
    for when in ["atLoad", "inRequest", "after"] {
        assert_eq!(
            names(&body[when]["reachable"]),
            Vec::<String>::new(),
            "expected no object reachable through own properties (four levels) to have one of the names ({when})"
        );
    }
}

#[test]
fn nothing_the_code_does_brings_one_back() {
    let (_vm, body) = report();
    for (attempt, found) in body["brought"].as_object().unwrap() {
        let found = names(found);
        assert!(
            found.is_empty(),
            "expected the attempt {attempt:?} to find none of the natives, found {found:?} (all attempts: {})",
            body["brought"]
        );
    }
}

#[test]
fn what_the_platform_serves_works_in_the_same_request() {
    let (_vm, body) = report();
    for (what, outcome) in body["works"].as_object().unwrap() {
        assert_eq!(outcome, "ok", "expected {what} to work, got {outcome}");
    }
    assert!(
        body["works"].as_object().unwrap().len() >= 10,
        "expected every feature to be tried, got {}",
        body["works"]
    );
}
