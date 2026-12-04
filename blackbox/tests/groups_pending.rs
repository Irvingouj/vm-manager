//! A Group of the platform's members named by address, with the harness's
//! identity provider (CONTRACT.md, "Groups of the platform: A Group of the
//! platform", "What changes in earlier sections": "Naming a person by their
//! address, in every list"): an address nobody signed in with is kept
//! pending and is a member of nothing until it is bound; at the sign-in
//! that brings it the person is a member from their first request, in the
//! entry's place, and the log has `pending-email-bound` with `list`
//! `group-members` and `group`; an address the provider says it did not
//! check binds nothing; two people with one address are `409`
//! `ambiguous-email`; removing by address takes the pending entry away.
//!
//! Red now: the program has no `/v1/groups`.

use blackbox::administrators::{entry_named, keys};
use blackbox::assert_api_error;
use blackbox::connection::shown;
use blackbox::groups::{PATH, members_path};
use blackbox::oidc::Person;
use blackbox::sessions::{
    ADA, GRACE, Installation, ada_administrator, grace, me_as_tool, post_as_tool,
};
use blackbox::sharing::expected;
use blackbox::tool::bearer;
use serde_json::{Value, json};

const CREW: &str = "crew";
const HEDY: &str = "00u-hedy-1914";
const HEDY_EMAIL: &str = "hedy@example.test";
const UNCHECKED: &str = "00u-unchecked";
const UNCHECKED_EMAIL: &str = "unchecked@example.test";
const SHARED_ONE: &str = "00u-shared-1";
const SHARED_TWO: &str = "00u-shared-2";
const SHARED_EMAIL: &str = "shared@example.test";

/// The program beside a provider with Ada (a Platform administrator),
/// Grace, Hedy, someone whose address the provider did not check, and two
/// people with one address; [`CREW`] made; Ada's tool credential.
fn world() -> (Installation, String) {
    let at = Installation::start_with(
        &[],
        &[
            ada_administrator(),
            grace(),
            Person::new(HEDY).named("Hedy Lamarr").email(HEDY_EMAIL),
            Person::new(UNCHECKED)
                .email(UNCHECKED_EMAIL)
                .email_verified(false),
            Person::new(SHARED_ONE).email(SHARED_EMAIL),
            Person::new(SHARED_TWO).email(SHARED_EMAIL),
        ],
        &["--session-renewal", "86400"],
    );
    let admin = at.tool_credential_for(ADA);
    let made = post_as_tool(&at, &admin, PATH, &json!({ "name": CREW }));
    assert_eq!(made.status, 201, "{}", shown(&made, &[]));
    (at, admin)
}

/// `POST /v1/groups/crew/members` with Ada's credential.
fn change(at: &Installation, admin: &str, body: &Value) -> blackbox::Response {
    post_as_tool(at, admin, &members_path(CREW), body)
}

/// The Group as `GET /v1/groups/crew` answers Ada.
fn crew(at: &Installation, admin: &str) -> Value {
    let answer = bearer(&at.vm, &blackbox::groups::group_path(CREW), admin).send();
    assert_eq!(answer.status, 200, "{}", shown(&answer, &[]));
    answer.json()
}

#[test]
fn a_pending_member_is_a_member_of_nothing_until_bound_then_from_the_first_request() {
    let (at, admin) = world();
    let added = change(
        &at,
        &admin,
        &json!({ "add": [{ "user": GRACE }, { "email": HEDY_EMAIL }] }),
    );
    assert_eq!(added.status, 200, "{}", shown(&added, &[]));
    let added = added.json();
    let key = format!("email:{HEDY_EMAIL}");
    assert_eq!(
        keys(&added["added"]),
        expected(&[&format!("user:{GRACE}"), &key]),
        "{added}"
    );
    assert_eq!(entry_named(&added["members"], &key)["pending"], true);
    // Grace, signed in with another address, is a member as herself only.
    let grace = at.tool_credential_for(GRACE);
    assert_eq!(me_as_tool(&at, &grace)["platform_groups"], json!([CREW]));
    let hedy = at.tool_credential_for(HEDY);
    assert_eq!(
        me_as_tool(&at, &hedy)["platform_groups"],
        json!([CREW]),
        "from the first request after the sign-in that brought the address"
    );
    assert_eq!(
        keys(&crew(&at, &admin)["members"]),
        expected(&[&format!("user:{GRACE}"), &format!("user:{HEDY}")]),
        "bound, in its place"
    );
    // Red now (`source` added this round): the record names the Group with
    // no `source` (CONTRACT.md, "A Group has a source": every record but
    // the four `group-*` ones).
    at.assert_logged(
        "pending-email-bound",
        &[
            ("list", json!("group-members")),
            ("group", json!(CREW)),
            ("source", json!("platform")),
            ("user", json!(HEDY)),
            ("email", json!(HEDY_EMAIL)),
        ],
    );
}

#[test]
fn an_address_the_provider_did_not_check_binds_nothing() {
    let (at, admin) = world();
    change(
        &at,
        &admin,
        &json!({ "add": [{ "email": UNCHECKED_EMAIL }] }),
    )
    .expect_status(200);
    let unchecked = at.tool_credential_for(UNCHECKED);
    assert_eq!(
        me_as_tool(&at, &unchecked)["platform_groups"],
        json!([]),
        "`email_verified` false binds nothing"
    );
    assert_eq!(
        keys(&crew(&at, &admin)["members"]),
        expected(&[&format!("email:{UNCHECKED_EMAIL}")]),
        "still pending"
    );
    assert!(
        at.logged("pending-email-bound").is_empty(),
        "{:?}",
        at.logged("pending-email-bound")
    );
    // CONTRACT.md, "Naming a person by their address, in every list":
    // `pending-email-not-bound` (reason `not-verified`) once a sign-in, its
    // `list` the one list the address is pending in, a Group of the
    // platform's members (`group-members`, the word of `pending-email-bound`).
    at.assert_logged(
        "pending-email-not-bound",
        &[
            ("list", json!("group-members")),
            ("user", json!(UNCHECKED)),
            ("email", json!(UNCHECKED_EMAIL)),
            ("reason", json!("not-verified")),
        ],
    );
    let records = at.logged("pending-email-not-bound");
    assert_eq!(records.len(), 1, "once a sign-in: {records:?}");
}

#[test]
fn two_people_with_one_address_are_ambiguous_email() {
    let (at, admin) = world();
    at.tool_credential_for(SHARED_ONE);
    at.tool_credential_for(SHARED_TWO);
    let before = crew(&at, &admin);
    let answer = change(&at, &admin, &json!({ "add": [{ "email": SHARED_EMAIL }] }));
    assert_api_error(&answer, 409, "ambiguous-email");
    assert_eq!(
        answer.json()["error"]["entry"],
        json!({ "email": SHARED_EMAIL }),
        "{}",
        shown(&answer, &[])
    );
    assert_eq!(crew(&at, &admin), before, "nothing changed");
}

#[test]
fn removing_by_address_takes_the_pending_entry_away() {
    let (at, admin) = world();
    change(
        &at,
        &admin,
        &json!({ "add": [{ "email": "Nobody@Example.test" }] }),
    )
    .expect_status(200);
    let answer = change(
        &at,
        &admin,
        &json!({ "remove": [{ "email": "nobody@example.test" }] }),
    );
    assert_eq!(answer.status, 200, "{}", shown(&answer, &[]));
    assert_eq!(
        keys(&answer.json()["removed"]),
        expected(&["email:Nobody@Example.test"]),
        "as it was first given"
    );
    assert_eq!(crew(&at, &admin)["members"], json!([]));
}
