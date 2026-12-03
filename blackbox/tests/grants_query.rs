//! Naming a holder in a query (CONTRACT.md, "A Grant is given to a person,
//! a Group or everyone: On the platform's API: Revoking" and "The Grants of
//! one holder"): `DELETE /v1/resources/<name>/grants?<who>` and `GET
//! /v1/admin/grants?<who>` take exactly one of `group=`, `user=`, `email=`,
//! `everyone=true`, given once, percent-decoded; none, two, one given
//! twice, a value none of its kind, or `everyone` with another value than
//! `true` is `400` `malformed`; another parameter is ignored; `not-found`
//! first; the old path form still revokes a Group; the collection's path
//! takes `GET`, `POST` and `DELETE` (`405` with `allow` saying the three).
//!
//! Red now: the collection's path takes no `DELETE`, and `GET
//! /v1/admin/grants` takes `group=` only.

use blackbox::assert_api_error;
use blackbox::holders::{Holder, grants_of_query, grants_on, revoke_query, set_ok};
use blackbox::resources::revoke;
use blackbox::scenario::{RESOURCE, Scenario};
use serde_json::json;

fn world() -> Scenario {
    let s = Scenario::start();
    s.register(RESOURCE);
    s
}

/// The queries that are not taken, by what is wrong with them.
fn not_taken() -> Vec<(&'static str, String)> {
    vec![
        ("none", String::new()),
        ("only another parameter", "note=1".to_owned()),
        ("two kinds", "group=sre&user=bob".to_owned()),
        ("a kind given twice", "group=sre&group=ops".to_owned()),
        (
            "everyone given twice",
            "everyone=true&everyone=true".to_owned(),
        ),
        ("an empty Group", "group=".to_owned()),
        ("an empty user id", "user=".to_owned()),
        ("a Group of 257 bytes", format!("group={}", "g".repeat(257))),
        ("a control character", "user=a%07b".to_owned()),
        (
            "an address without @",
            "email=nobody.example.test".to_owned(),
        ),
        ("an address with two @", "email=a@b@example.test".to_owned()),
        ("everyone false", "everyone=false".to_owned()),
        ("everyone 1", "everyone=1".to_owned()),
        ("everyone empty", "everyone=".to_owned()),
        ("everyone TRUE", "everyone=TRUE".to_owned()),
        ("a broken escape", "group=%zz".to_owned()),
    ]
}

#[test]
fn a_revoke_by_query_that_does_not_name_one_holder_once_is_400_malformed_and_changes_nothing() {
    let s = world();
    set_ok(&s.admin(), RESOURCE, &Holder::group("sre"), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::user("bob"), "read");
    let before = grants_on(&s.admin(), RESOURCE);
    for (what, query) in not_taken() {
        let answer = revoke_query(&s.admin(), RESOURCE, &query);
        assert_eq!(
            (answer.status, answer.json()["error"]["reason"].clone()),
            (400, json!("malformed")),
            "{what}: {query:?}\n{}",
            answer.describe()
        );
    }
    assert_eq!(grants_on(&s.admin(), RESOURCE), before, "nothing changed");
}

#[test]
fn the_grants_of_one_holder_by_a_query_that_does_not_name_one_holder_once_is_400_malformed() {
    let s = world();
    for (what, query) in not_taken() {
        let answer = grants_of_query(&s.admin(), &query);
        assert_eq!(
            (answer.status, answer.json()["error"]["reason"].clone()),
            (400, json!("malformed")),
            "{what}: {query:?}\n{}",
            answer.describe()
        );
    }
}

#[test]
fn each_of_the_four_is_revoked_by_its_query_and_another_parameter_is_ignored() {
    let s = world();
    for holder in [
        Holder::group("sre"),
        Holder::user("bob"),
        Holder::email("ana@example.test"),
        Holder::Everyone,
    ] {
        set_ok(&s.admin(), RESOURCE, &holder, "read");
        let query = format!("note=x&{}&other=y", holder.query());
        let answer = revoke_query(&s.admin(), RESOURCE, &query);
        assert_eq!(answer.status, 200, "{query}\n{}", answer.describe());
        let body = answer.json();
        assert_eq!(body["changed"], true, "{body}");
        assert_eq!(body["was"], "read", "{body}");
        assert_eq!(
            blackbox::holders::holder_key(&body).as_deref(),
            Some(holder.key().as_str()),
            "the answer names the holder: {body}"
        );
        assert!(
            !grants_on(&s.admin(), RESOURCE)
                .iter()
                .any(|(k, _)| *k == holder.key()),
            "{query}: revoked"
        );
    }
}

#[test]
fn a_value_is_percent_decoded_a_plus_is_a_space_and_percent_2b_is_a_plus() {
    let s = world();
    set_ok(&s.admin(), RESOURCE, &Holder::group("a+b"), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::group("a b"), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::user("x+y@corp"), "read");
    // `%2B` is a plus.
    let answer = revoke_query(&s.admin(), RESOURCE, "group=a%2Bb");
    assert_eq!(answer.json()["group"], "a+b", "{}", answer.describe());
    assert_eq!(answer.json()["changed"], true);
    // `+` is a space.
    let answer = revoke_query(&s.admin(), RESOURCE, "group=a+b");
    assert_eq!(answer.json()["group"], "a b", "{}", answer.describe());
    assert_eq!(answer.json()["changed"], true);
    // As the `group` of `GET /v1/admin/grants` is read (CONTRACT.md,
    // "Grants in full: The Grants of a Group"): `+` is a space.
    let answer = grants_of_query(&s.admin(), "user=x+y@corp");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(answer.json()["user"], "x y@corp", "{}", answer.describe());
    assert_eq!(answer.json()["grants"], json!([]), "another person");
    let decoded = grants_of_query(&s.admin(), "user=x%2By%40corp");
    assert_eq!(decoded.json()["user"], "x+y@corp", "{}", decoded.describe());
    assert_eq!(
        decoded.json()["grants"].as_array().map(Vec::len),
        Some(1),
        "{}",
        decoded.describe()
    );
}

#[test]
fn not_found_comes_first_and_the_old_path_still_revokes_a_group() {
    let s = world();
    for query in ["", "group=sre", "everyone=false", "group=a&group=b"] {
        let answer = revoke_query(&s.admin(), "no-such-resource", query);
        assert_api_error(&answer, 404, "not-found");
    }
    set_ok(&s.admin(), RESOURCE, &Holder::group("sre"), "read");
    let answer = revoke(&s.admin(), RESOURCE, "sre");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(answer.json()["changed"], true);
    assert!(grants_on(&s.admin(), RESOURCE).is_empty());
}

#[test]
fn the_collection_s_path_takes_get_post_and_delete() {
    let s = world();
    for method in ["PUT", "PATCH"] {
        let answer = s
            .admin()
            .request(&format!("/v1/resources/{RESOURCE}/grants"))
            .method(method)
            .send();
        assert_api_error(&answer, 405, "method-not-allowed");
        let mut allow: Vec<String> = answer
            .header("allow")
            .unwrap_or_default()
            .split(',')
            .map(|m| m.trim().to_ascii_uppercase())
            .filter(|m| !m.is_empty())
            .collect();
        allow.sort();
        assert_eq!(allow, ["DELETE", "GET", "POST"], "{}", answer.describe());
    }
}
