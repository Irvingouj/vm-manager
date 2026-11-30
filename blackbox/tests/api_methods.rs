//! The methods of the platform's API (CONTRACT.md, "The platform's API":
//! the `405` row; ADR 0030): a method a path does not have is `405`
//! `method-not-allowed` with an `allow` header that lists the methods the
//! path has, and `HEAD` and `OPTIONS` are such methods on every path (the
//! API never answers `HEAD` as `GET`); no other answer of the API has an
//! `allow` header.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::BTreeSet;

use blackbox::admin::{self, administrator};
use blackbox::api::marked_bundle;
use blackbox::{Response, User, Vm, assert_api_error};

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

/// The methods an answer's `allow` header lists, in capitals.
fn allowed(response: &Response) -> BTreeSet<String> {
    response
        .header("allow")
        .unwrap_or_default()
        .split(',')
        .map(|m| m.trim().to_ascii_uppercase())
        .filter(|m| !m.is_empty())
        .collect()
}

fn set(methods: &[&str]) -> BTreeSet<String> {
    methods.iter().map(|m| (*m).to_owned()).collect()
}

#[test]
fn a_method_a_path_does_not_have_is_405_and_allow_lists_the_ones_it_has() {
    let vm = start();
    // (who, method, path, the methods the path has)
    let admin_user = administrator();
    let owner = alice();
    let cases: Vec<(&User, &str, &str, BTreeSet<String>)> = vec![
        (&owner, "POST", "/v1/me", set(&["GET"])),
        (&owner, "DELETE", "/v1/me", set(&["GET"])),
        (&owner, "DELETE", "/v1/applications", set(&["GET", "POST"])),
        (&owner, "PUT", "/v1/applications/board", set(&["GET"])),
        (
            &owner,
            "DELETE",
            "/v1/applications/board/versions",
            set(&["GET", "POST"]),
        ),
        (
            &owner,
            "GET",
            "/v1/applications/board/go-back",
            set(&["POST"]),
        ),
        (
            &admin_user,
            "GET",
            "/v1/applications/board/disable",
            set(&["POST"]),
        ),
        (&owner, "PUT", "/v1/applications/board/logs", set(&["GET"])),
        (&owner, "GET", "/v1/tool-credentials", set(&["POST"])),
        (
            &owner,
            "POST",
            "/v1/tool-credentials/current",
            set(&["DELETE"]),
        ),
        (&admin_user, "POST", "/v1/oidc", set(&["GET", "PUT"])),
        (
            &admin_user,
            "DELETE",
            "/v1/resources",
            set(&["GET", "POST"]),
        ),
        (&admin_user, "POST", "/v1/operation-log", set(&["GET"])),
        (&owner, "POST", "/v1/outbound-hosts", set(&["GET"])),
        (
            &admin_user,
            "GET",
            "/v1/outbound-hosts/example.com",
            set(&["PUT", "DELETE"]),
        ),
    ];
    for (user, method, path, wanted) in cases {
        let answer = vm.api_as(user).request(path).method(method).send();
        let context = format!("{method} {path}");
        assert_api_error(&answer, 405, "method-not-allowed");
        let listed = allowed(&answer);
        assert_eq!(
            listed,
            wanted,
            "{context}: expected `allow` to list the methods the path has\n{}",
            answer.describe()
        );
        assert!(
            !listed.contains(method) && !listed.contains("HEAD") && !listed.contains("OPTIONS"),
            "{context}: expected `allow` to name neither the refused method nor HEAD nor OPTIONS, got {listed:?}"
        );
    }
}

#[test]
fn head_and_options_are_405_on_the_api_and_are_not_answered_as_get() {
    let vm = start();
    for path in [
        "/v1/me",
        "/v1/applications",
        "/v1/applications/board",
        "/v1/applications/board/versions",
        "/v1/applications/board/logs",
    ] {
        for method in ["HEAD", "OPTIONS"] {
            let answer = vm.api_as(&alice()).request(path).method(method).send();
            let context = format!("{method} {path}");
            assert_eq!(
                answer.status,
                405,
                "{context}: expected `405`, not an answer of `GET`\n{}",
                answer.describe()
            );
            let listed = allowed(&answer);
            assert!(
                listed.contains("GET") && !listed.contains("HEAD") && !listed.contains("OPTIONS"),
                "{context}: expected `allow` to list GET and neither HEAD nor OPTIONS, got {listed:?}"
            );
        }
    }
    // `/v1/resources` has `GET` for every User and `POST` for administrators
    // only, and every other method is the administrators' (as before the
    // move to axum): a User who is not one is `403` first, for `HEAD` and
    // `OPTIONS` as for `POST`; an administrator is told `405`.
    for method in ["HEAD", "OPTIONS", "POST", "DELETE"] {
        let answer = vm
            .api_as(&alice())
            .request("/v1/resources")
            .method(method)
            .send();
        assert_api_error_or_empty_403(&answer, method);
    }
    for method in ["HEAD", "OPTIONS", "DELETE"] {
        let answer = vm
            .api_as(&administrator())
            .request("/v1/resources")
            .method(method)
            .send();
        assert_eq!(answer.status, 405, "{method}: {}", answer.describe());
        let listed = allowed(&answer);
        assert_eq!(listed, set(&["GET", "POST"]), "{method}");
    }
    // A `GET` of the same paths is answered, and an answer that is not a
    // `405` has no `allow`.
    for path in ["/v1/me", "/v1/applications", "/v1/applications/board"] {
        let answer = vm.api_as(&alice()).get(path);
        answer.expect_status(200);
        assert!(
            answer.header("allow").is_none(),
            "expected no `allow` on an answer that is not a 405\n{}",
            answer.describe()
        );
    }
    let missing = vm.api_as(&alice()).get("/v1/no-such-path");
    assert_api_error(&missing, 404, "not-found");
    assert!(missing.header("allow").is_none(), "{}", missing.describe());
}

#[test]
fn head_is_refused_after_who_is_calling_as_any_other_method_is() {
    let vm = start();
    // Not signed in: `401`, as for any method.
    for method in ["HEAD", "OPTIONS", "DELETE"] {
        let answer = vm.api_request("/v1/me").method(method).send();
        assert_eq!(answer.status, 401, "{method}: {}", answer.describe());
    }
    // An administrators' path: `403` for someone who is not one, whatever
    // the method, `HEAD` included.
    for method in ["HEAD", "OPTIONS", "POST"] {
        let answer = vm
            .api_as(&alice())
            .request("/v1/operation-log")
            .method(method)
            .send();
        assert_eq!(answer.status, 403, "{method}: {}", answer.describe());
    }
}

/// `403` for who is not a Platform administrator; a `HEAD` answer has no body
/// to read a reason from.
fn assert_api_error_or_empty_403(answer: &Response, method: &str) {
    assert_eq!(answer.status, 403, "{method}: {}", answer.describe());
    if method != "HEAD" {
        assert_api_error(answer, 403, "not-an-administrator");
    }
}
