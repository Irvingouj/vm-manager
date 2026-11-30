//! How the platform's API reads a request (CONTRACT.md, "The platform's
//! API: How a request is read"; "JSON, wherever the program writes or reads
//! it"; ADR 0030): a body is an object with the members its request names
//! and no other (`400` `malformed`, nothing changed); a request that takes
//! no body takes an empty one or `{}` and nothing else; a query with a
//! broken `%` escape anywhere, one nobody names included, is `400`
//! `malformed`; a parameter a path names, given twice, is `400`
//! `malformed`; one it does not name is ignored, given twice too.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use blackbox::admin::{self, LIST, OPERATION_LOG, administrator};
use blackbox::api::marked_bundle;
use blackbox::scenario::{RESOURCE, Scenario};
use blackbox::sharing::{add, user};
use blackbox::{User, Vm, assert_api_error};
use serde_json::json;

fn alice() -> User {
    User::new("alice")
}

/// A program with the stand-in sign-in and a Platform administrators'
/// Group; alice owns `board`, with one Version.
fn start() -> Vm {
    let vm = admin::start();
    vm.api_as(&alice())
        .create_with_bundle("board", &marked_bundle("one"));
    vm
}

/// Every path of the API that reads a query, and who reads it.
fn paths_with_parameters() -> Vec<(User, &'static str)> {
    vec![
        (alice(), "/v1/applications/board/versions"),
        (alice(), "/v1/applications/board/logs"),
        (administrator(), OPERATION_LOG),
        (administrator(), LIST),
        (administrator(), "/v1/admin/resources"),
    ]
}

#[test]
fn a_broken_escape_anywhere_in_the_query_is_malformed_a_parameter_nobody_names_included() {
    let vm = start();
    for (who, path) in paths_with_parameters() {
        for query in [
            "x=%zz",
            "x=%",
            "x=%4",
            "x=%4g",
            "x=1&y=%zz",
            "%zz=1",
            "%",
            // Not UTF-8.
            "x=%ff",
            "x=%c3",
            "%ff=1",
            // A named parameter, written well, beside the broken one.
            "limit=1&x=%zz",
        ] {
            let answer = vm.api_as(&who).get(&format!("{path}?{query}"));
            assert!(
                answer.status == 400,
                "expected `400 malformed` for {path}?{query}, got\n{}",
                answer.describe()
            );
            assert_api_error(&answer, 400, "malformed");
        }
    }
}

#[test]
fn a_parameter_nobody_names_is_ignored_whatever_it_holds_and_given_twice_too() {
    let vm = start();
    for (who, path) in paths_with_parameters() {
        for query in [
            "x=1",
            "x=%41",
            "x=1&x=2",
            "x=%41&x=%42",
            "%41=1",
            "y",
            "y&y",
            "x=",
            "x=a+b",
            "=1",
        ] {
            let answer = vm.api_as(&who).get(&format!("{path}?{query}"));
            assert!(
                answer.status == 200,
                "expected `200` for {path}?{query} (a parameter nobody names is ignored), got\n{}",
                answer.describe()
            );
        }
    }
}

#[test]
fn a_parameter_a_path_names_given_twice_is_malformed_even_with_the_same_value() {
    let vm = start();
    for (who, path, query) in [
        (
            alice(),
            "/v1/applications/board/versions",
            "limit=1&limit=1",
        ),
        (
            alice(),
            "/v1/applications/board/versions",
            "limit=1&limit=2",
        ),
        (alice(), "/v1/applications/board/logs", "limit=1&limit=2"),
        (alice(), "/v1/applications/board/logs", "after=0&after=0"),
        (
            alice(),
            "/v1/applications/board/logs",
            "request=a&request=a",
        ),
        (administrator(), OPERATION_LOG, "limit=1&limit=2"),
        (administrator(), OPERATION_LOG, "user=a&user=a"),
        (
            administrator(),
            OPERATION_LOG,
            "outcome=allowed&outcome=refused",
        ),
        (administrator(), LIST, "limit=1&limit=1"),
        (administrator(), LIST, "after=a&after=b"),
        (administrator(), "/v1/admin/resources", "after=a&after=b"),
        // Between others.
        (
            administrator(),
            OPERATION_LOG,
            "limit=1&x=1&user=a&y=2&user=b",
        ),
    ] {
        let answer = vm.api_as(&who).get(&format!("{path}?{query}"));
        assert!(
            answer.status == 400,
            "expected `400 malformed` for {path}?{query}, got\n{}",
            answer.describe()
        );
        assert_api_error(&answer, 400, "malformed");
    }
    // Each, once, is taken.
    for (who, path, query) in [
        (alice(), "/v1/applications/board/versions", "limit=1"),
        (alice(), "/v1/applications/board/logs", "limit=1&after=0"),
        (administrator(), OPERATION_LOG, "limit=1&user=a"),
        (administrator(), LIST, "limit=1"),
    ] {
        let answer = vm.api_as(&who).get(&format!("{path}?{query}"));
        assert!(
            answer.status == 200,
            "expected `200` for {path}?{query}, got\n{}",
            answer.describe()
        );
    }
}

#[test]
fn a_path_that_has_no_parameters_does_not_look_at_a_query() {
    let vm = start();
    for path in ["/v1/me", "/v1/applications", "/v1/applications/board"] {
        let answer = vm.api_as(&alice()).get(&format!("{path}?x=%zz&y=1&y=2"));
        assert!(
            answer.status == 200,
            "expected `200` for {path} with a query it does not read, got\n{}",
            answer.describe()
        );
    }
}

#[test]
fn a_request_that_takes_no_body_takes_an_empty_one_or_braces_and_nothing_else() {
    let vm = start();
    let api = vm.api_as(&alice());
    // Empty, only white space, and `{}`: taken.
    for body in ["", " ", "\n\t ", "{}", " { } "] {
        let answer = api.post_raw("/v1/tool-credentials", body);
        assert!(
            answer.status == 201,
            "expected `201` for the body {body:?}, got\n{}",
            answer.describe()
        );
    }
    // A member, or a body that is not an object: `400 malformed`.
    for body in [
        r#"{"x":1}"#,
        r#"{"label":"mine"}"#,
        r#"{"x":null}"#,
        "[]",
        "null",
        "1",
        "\"x\"",
        "{",
        "{} {}",
    ] {
        assert_api_error(
            &api.post_raw("/v1/tool-credentials", body),
            400,
            "malformed",
        );
    }
}

#[test]
fn a_member_a_request_does_not_have_is_refused_on_sharing_and_changes_nothing() {
    let vm = start();
    let api = vm.api_as(&alice());
    let before = api.application("board");
    for path in ["sharing", "contributors"] {
        let target = format!("/v1/applications/board/{path}");
        // Beside a good `add`.
        let mut body = add(&[user("bob")]);
        body["note"] = json!("because");
        assert_api_error(&api.post(&target, &body), 400, "malformed");
        // In an entry.
        assert_api_error(
            &api.post(
                &target,
                &json!({ "add": [ { "user": "bob", "note": "because" } ] }),
            ),
            400,
            "malformed",
        );
        // Without it, taken.
        api.post(&target, &add(&[user("bob")])).expect_status(200);
        api.post(&target, &json!({ "remove": [ { "user": "bob" } ] }))
            .expect_status(200);
    }
    assert_eq!(api.application("board"), before);
}

#[test]
fn a_grant_with_a_member_it_does_not_have_is_refused_and_gives_nothing() {
    let s = Scenario::ready();
    let api = s.admin();
    let before = api.list_grants(RESOURCE).json();
    let target = format!("/v1/resources/{RESOURCE}/grants");
    for body in [
        json!({ "group": "sre", "access": "read", "granted_by": "someone" }),
        json!({ "group": "sre", "access": "read", "note": null }),
    ] {
        assert_api_error(&api.post(&target, &body), 400, "malformed");
        assert_eq!(api.list_grants(RESOURCE).json(), before, "{body}");
    }
    api.post(&target, &json!({ "group": "sre", "access": "read" }))
        .expect_status(200);
    assert_ne!(api.list_grants(RESOURCE).json(), before);
}
