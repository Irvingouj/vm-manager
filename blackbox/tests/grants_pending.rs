//! A Grant to an address nobody has signed in with (CONTRACT.md, "A Grant
//! is given to a person, a Group or everyone: Naming a person by their
//! address, in every list"), with the harness's identity provider: pending
//! in every listing and reaching nobody; at that person's first sign-in it
//! is theirs, from their first request, with the same `granted_by`,
//! `granted_at` and level, and `pending-email-bound` (`list` `grants`,
//! `resource`); a person who already holds a lower own Grant holds the
//! higher afterwards, one who holds a higher keeps it; `email_verified`
//! `false` binds nothing, and a person whose last sign-in said so is not
//! found by their address; `DELETE ...?email=` revokes the pending Grant,
//! and a known person's; two people with one address: `ambiguous-email`.
//!
//! What the person is given is observed through `your_access` and the
//! structure of the Resource (`GET /v1/resources/<name>/structure`, which
//! the Grants that reach them decide) with their tool credential.
//!
//! Red now: a Grant names a Group only.

use blackbox::assert_api_error;
use blackbox::holders::{Holder, holder_key, listed};
use blackbox::http::keys_of;
use blackbox::oidc::Person;
use blackbox::scenario::resource_body;
use blackbox::sessions::{ADA, Installation, ada_administrator, post_as_tool};
use blackbox::shared_database::SharedDatabase;
use blackbox::tool::bearer;
use serde_json::{Value, json};

const RESOURCE: &str = "ledger";
const HEDY: &str = "00u-hedy-1914";
const HEDY_EMAIL: &str = "hedy@example.test";

fn hedy() -> Person {
    Person::new(HEDY).named("Hedy Lamarr").email(HEDY_EMAIL)
}

/// An installation with these people at the provider besides Ada, a
/// Platform administrator, and [`RESOURCE`] registered; Ada's tool
/// credential and the shared database.
fn world(people: &[Person]) -> (Installation, String, SharedDatabase) {
    let mut all = vec![ada_administrator()];
    all.extend(people.iter().cloned());
    let at = Installation::start_with(&[], &all, &[]);
    let admin = at.tool_credential_for(ADA);
    let db = SharedDatabase::create();
    let answer = post_as_tool(
        &at,
        &admin,
        "/v1/resources",
        &resource_body(RESOURCE, &db, &db.reader),
    );
    assert_eq!(answer.status, 201, "{}", answer.describe());
    (at, admin, db)
}

fn give(at: &Installation, admin: &str, holder: &Holder, access: &str) -> blackbox::Response {
    post_as_tool(
        at,
        admin,
        &format!("/v1/resources/{RESOURCE}/grants"),
        &holder.body(access),
    )
}

fn grants(at: &Installation, admin: &str) -> Vec<Value> {
    let answer = bearer(&at.vm, &format!("/v1/resources/{RESOURCE}/grants"), admin).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn keys(at: &Installation, admin: &str) -> Vec<(String, String)> {
    listed(&Value::Array(grants(at, admin)))
}

/// `your_access` on [`RESOURCE`] for the holder of `credential`.
fn your_access(at: &Installation, credential: &str) -> Value {
    let answer = bearer(&at.vm, &format!("/v1/resources/{RESOURCE}"), credential).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()["your_access"].clone()
}

fn structure_status(at: &Installation, credential: &str) -> u16 {
    bearer(
        &at.vm,
        &format!("/v1/resources/{RESOURCE}/structure"),
        credential,
    )
    .send()
    .status
}

fn delete(at: &Installation, admin: &str, query: &str) -> blackbox::Response {
    bearer(
        &at.vm,
        &format!("/v1/resources/{RESOURCE}/grants?{query}"),
        admin,
    )
    .method("DELETE")
    .send()
}

#[test]
fn a_grant_to_an_address_nobody_signed_in_with_is_pending_and_reaches_nobody() {
    let (at, admin, _db) = world(&[hedy()]);
    let answer = give(&at, &admin, &Holder::email(HEDY_EMAIL), "read");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(
        keys_of(&body),
        ["access", "changed", "email", "pending", "resource", "was"],
        "{body}"
    );
    assert_eq!(body["pending"], true);
    assert_eq!(
        keys(&at, &admin),
        [(format!("email:{HEDY_EMAIL}"), "read".to_owned())]
    );
    let of = bearer(
        &at.vm,
        &format!("/v1/admin/grants?email={HEDY_EMAIL}"),
        &admin,
    )
    .send();
    assert_eq!(of.status, 200, "{}", of.describe());
    let of = of.json();
    assert_eq!(keys_of(&of), ["email", "grants", "pending"], "{of}");
    assert_eq!(of["grants"].as_array().map(Vec::len), Some(1), "{of}");
    // Someone else, signed in, is reached by nothing.
    let admin_access = your_access(&at, &admin);
    assert_eq!(
        admin_access,
        Value::Null,
        "a pending address reaches nobody"
    );
}

#[test]
fn at_the_person_s_first_sign_in_the_grant_is_theirs_from_their_first_request() {
    let (at, admin, _db) = world(&[hedy()]);
    give(&at, &admin, &Holder::email(HEDY_EMAIL), "read").expect_status(200);
    let before = grants(&at, &admin);
    let hedy_credential = at.tool_credential_for(HEDY);
    assert_eq!(
        your_access(&at, &hedy_credential),
        "read",
        "held from the first request"
    );
    assert_eq!(
        structure_status(&at, &hedy_credential),
        200,
        "the structure, by it"
    );
    let after = grants(&at, &admin);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(
        holder_key(&after[0]).as_deref(),
        Some(format!("user:{HEDY}").as_str())
    );
    for member in ["access", "granted_by", "granted_at"] {
        assert_eq!(after[0][member], before[0][member], "the same {member}");
    }
    at.assert_logged(
        "pending-email-bound",
        &[
            ("list", json!("grants")),
            ("resource", json!(RESOURCE)),
            ("user", json!(HEDY)),
            ("email", json!(HEDY_EMAIL)),
        ],
    );
    let by_user = grants_of_user(&at, &admin, HEDY);
    assert_eq!(
        by_user["grants"].as_array().map(Vec::len),
        Some(1),
        "{by_user}"
    );
    assert_eq!(by_user["email"], HEDY_EMAIL, "{by_user}");
}

fn grants_of_user(at: &Installation, admin: &str, id: &str) -> Value {
    let answer = bearer(&at.vm, &format!("/v1/admin/grants?user={id}"), admin).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()
}

#[test]
fn a_person_holding_a_lower_own_grant_holds_the_higher_and_one_holding_a_higher_keeps_it() {
    const GRACE: &str = "00u-grace-low";
    const ALAN: &str = "00u-alan-high";
    let (at, admin, _db) = world(&[
        Person::new(GRACE).email("grace.low@example.test"),
        Person::new(ALAN).email("alan.high@example.test"),
    ]);
    // Named by id before they ever signed in, and by address.
    give(&at, &admin, &Holder::user(GRACE), "structure").expect_status(200);
    give(
        &at,
        &admin,
        &Holder::email("grace.low@example.test"),
        "write",
    )
    .expect_status(200);
    give(&at, &admin, &Holder::user(ALAN), "write").expect_status(200);
    give(
        &at,
        &admin,
        &Holder::email("alan.high@example.test"),
        "read",
    )
    .expect_status(200);
    let before = grants(&at, &admin);
    let entry_of = |all: &[Value], key: &str| {
        all.iter()
            .find(|g| holder_key(g).as_deref() == Some(key))
            .cloned()
            .unwrap_or_else(|| panic!("{key} in {all:?}"))
    };
    let grace_pending = entry_of(&before, "email:grace.low@example.test");
    let alan_own = entry_of(&before, &format!("user:{ALAN}"));

    let grace = at.tool_credential_for(GRACE);
    let alan = at.tool_credential_for(ALAN);
    assert_eq!(your_access(&at, &grace), "write", "the higher of the two");
    assert_eq!(your_access(&at, &alan), "write", "kept");
    let after = grants(&at, &admin);
    assert_eq!(
        listed(&Value::Array(after.clone())),
        [
            (format!("user:{ALAN}"), "write".to_owned()),
            (format!("user:{GRACE}"), "write".to_owned()),
        ],
        "one Grant each, no pending one left, people in the order of their ids"
    );
    let grace_now = entry_of(&after, &format!("user:{GRACE}"));
    assert_eq!(grace_now["granted_by"], grace_pending["granted_by"]);
    assert_eq!(
        grace_now["granted_at"], grace_pending["granted_at"],
        "of the Grant that gave it"
    );
    let alan_now = entry_of(&after, &format!("user:{ALAN}"));
    assert_eq!(
        alan_now["granted_at"], alan_own["granted_at"],
        "their own, unchanged"
    );
}

#[test]
fn an_address_the_provider_did_not_check_binds_nothing_and_finds_nobody() {
    const UNCHECKED: &str = "00u-unchecked";
    const ADDRESS: &str = "unchecked@example.test";
    let (at, admin, _db) = world(&[Person::new(UNCHECKED).email(ADDRESS).email_verified(false)]);
    // Pending before their first sign-in; a sign-in saying `false` binds
    // nothing.
    give(&at, &admin, &Holder::email(ADDRESS), "read").expect_status(200);
    let theirs = at.tool_credential_for(UNCHECKED);
    assert_eq!(your_access(&at, &theirs), Value::Null, "bound to nobody");
    assert_eq!(
        keys(&at, &admin),
        [(format!("email:{ADDRESS}"), "read".to_owned())]
    );
    // After that sign-in, naming the address still keeps it pending: they
    // are not found by it.
    give(&at, &admin, &Holder::email(ADDRESS), "write").expect_status(200);
    assert_eq!(
        keys(&at, &admin),
        [(format!("email:{ADDRESS}"), "write".to_owned())]
    );
    let of = bearer(&at.vm, &format!("/v1/admin/grants?email={ADDRESS}"), &admin).send();
    assert_eq!(of.json()["pending"], true, "{}", of.describe());
    at.assert_logged(
        "pending-email-not-bound",
        &[
            ("user", json!(UNCHECKED)),
            ("reason", json!("not-verified")),
        ],
    );
    // A sign-in that vouches for it binds.
    at.provider.set_email_verified(UNCHECKED, Some(true));
    let vouched = at.tool_credential_for(UNCHECKED);
    assert_eq!(your_access(&at, &vouched), "write");
    assert_eq!(
        keys(&at, &admin),
        [(format!("user:{UNCHECKED}"), "write".to_owned())]
    );
}

#[test]
fn a_revoke_by_address_takes_the_pending_grant_or_the_known_person_s() {
    let (at, admin, _db) = world(&[hedy()]);
    give(&at, &admin, &Holder::email("never@example.test"), "read").expect_status(200);
    let answer = delete(&at, &admin, "email=never%40example.test");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(body["pending"], true, "{body}");
    assert_eq!(body["changed"], true, "{body}");
    assert!(keys(&at, &admin).is_empty());
    // A person known by the address: their Grant goes, answered as theirs.
    at.tool_credential_for(HEDY);
    give(&at, &admin, &Holder::user(HEDY), "read").expect_status(200);
    let answer = delete(&at, &admin, "email=HEDY%40example.test");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(answer.json()["user"], HEDY, "{}", answer.describe());
    assert!(keys(&at, &admin).is_empty());
}

#[test]
fn two_people_with_one_address_are_ambiguous_email_everywhere_it_names_one() {
    let (at, admin, _db) = world(&[
        Person::new("00u-twin-a").email("twin@example.test"),
        Person::new("00u-twin-b").email("Twin@Example.test"),
    ]);
    at.tool_credential_for("00u-twin-a");
    at.tool_credential_for("00u-twin-b");
    let answer = give(&at, &admin, &Holder::email("twin@example.test"), "read");
    assert_api_error(&answer, 409, "ambiguous-email");
    assert_eq!(
        answer.json()["error"]["entry"],
        json!({ "email": "twin@example.test" }),
        "{}",
        answer.describe()
    );
    assert_api_error(
        &delete(&at, &admin, "email=twin%40example.test"),
        409,
        "ambiguous-email",
    );
    let of = bearer(&at.vm, "/v1/admin/grants?email=twin%40example.test", &admin).send();
    assert_api_error(&of, 409, "ambiguous-email");
    assert!(keys(&at, &admin).is_empty(), "nothing changed");
    // `malformed` before it.
    let answer = post_as_tool(
        &at,
        &admin,
        &format!("/v1/resources/{RESOURCE}/grants"),
        &json!({ "email": "twin@example.test", "access": "nonsense" }),
    );
    assert_api_error(&answer, 400, "malformed");
}

#[test]
fn a_repeat_in_another_letter_case_answers_the_address_as_it_is_kept() {
    // Red now (not run before this round): the answer names the address as
    // it was typed.
    let (at, admin, _db) = world(&[]);
    let kept = "Kept@example.test";
    give(&at, &admin, &Holder::email(kept), "read").expect_status(200);
    let answer = give(&at, &admin, &Holder::email("kept@example.test"), "read");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(body["email"], kept, "the address as kept: {body}");
    assert_eq!(body["changed"], false, "{body}");
    assert_eq!(
        keys(&at, &admin),
        [(format!("email:{kept}"), "read".to_owned())],
        "one Grant, as kept"
    );
}
