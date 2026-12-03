//! Sharing and the Contributors' list with an address nobody signed in
//! with (CONTRACT.md, "A Grant is given to a person, a Group or everyone:
//! Naming a person by their address, in every list", and "The tool"), with
//! the harness's identity provider: `vibe share --email` and `POST
//! .../sharing`, `.../contributors` answer `200` with the pending entry in
//! `added` and in the lists (never `unknown-email`); it gives nothing until
//! bound; at that person's first sign-in the Application opens for them at
//! the first request and, as a Contributor, they can send a Version; the
//! `pending-email-bound` records (`list` `sharing` and `contributors`,
//! `application`); `remove` by address takes a pending entry away; the
//! bounds count it.
//!
//! Red now: `422` `unknown-email`.

use blackbox::api::version_body;
use blackbox::oidc::Person;
use blackbox::sessions::{ADA, Installation, ada, application_of_tool, post_as_tool};
use blackbox::sharing::{
    MAX_CONTRIBUTORS, TRACED, add, email, entry_named, expected, keys, remove, user,
};
use blackbox::tool::{Machine, bearer};
use blackbox::{Response, fixture_bundle};
use serde_json::{Value, json};

const APP: &str = "board";
const HEDY: &str = "00u-hedy-1914";
const HEDY_EMAIL: &str = "hedy@example.test";

fn world() -> (Installation, String) {
    let at = Installation::start_with(
        &[],
        &[
            ada(),
            Person::new(HEDY).named("Hedy Lamarr").email(HEDY_EMAIL),
        ],
        &[],
    );
    let credential = at.tool_credential_for(ADA);
    application_of_tool(&at, &credential, APP);
    (at, credential)
}

fn change(at: &Installation, credential: &str, list: &str, body: &Value) -> Response {
    post_as_tool(
        at,
        credential,
        &format!("/v1/applications/{APP}/{list}"),
        body,
    )
}

fn read(at: &Installation, credential: &str) -> Value {
    let answer = bearer(&at.vm, &format!("/v1/applications/{APP}"), credential).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()
}

#[test]
fn vibe_share_with_an_address_nobody_signed_in_with_keeps_it_pending() {
    let (at, _) = world();
    let machine = Machine::new();
    at.sign_in_tool(&machine, ADA);
    let shown = machine
        .run(&["share", APP, "--email", HEDY_EMAIL, "--json"])
        .ok_json();
    let key = format!("email:{HEDY_EMAIL}");
    assert_eq!(keys(&shown["added"]), expected(&[&key]), "{shown}");
    let entry = entry_named(&shown["visible_to"]["shared_with"], &key);
    assert_eq!(entry["pending"], true, "{shown}");
    let words = machine
        .run(&["share", APP, "--email", "other@example.test"])
        .ok_text();
    assert!(
        words.contains("other@example.test"),
        "in words, the address and that the person will open it from their first sign-in: {words}"
    );
    let show = machine.run(&["show", APP]).ok_text();
    assert!(
        show.contains(HEDY_EMAIL),
        "`vibe show` marks the pending entry: {show}"
    );
}

#[test]
fn at_the_person_s_first_sign_in_the_application_opens_for_them_at_once() {
    let (at, credential) = world();
    let shared = change(&at, &credential, "sharing", &add(&[email(HEDY_EMAIL)]));
    assert_eq!(shared.status, 200, "{}", shared.describe());
    let mut browser = at.browser_as(HEDY);
    let steps = at.sign_in(&mut browser, APP, "/");
    at.assert_landed(&steps, APP, "/");
    let after = read(&at, &credential);
    assert_eq!(
        keys(&after["shared_with"]),
        expected(&[&format!("user:{HEDY}")]),
        "bound, in its place: {after}"
    );
    at.assert_logged(
        "pending-email-bound",
        &[
            ("list", json!("sharing")),
            ("application", json!(APP)),
            ("user", json!(HEDY)),
            ("email", json!(HEDY_EMAIL)),
        ],
    );
}

#[test]
fn a_pending_contributor_sends_a_version_once_they_sign_in() {
    let (at, credential) = world();
    let answer = change(&at, &credential, "contributors", &add(&[email(HEDY_EMAIL)]));
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    let pending = keys(&body["contributors"]);
    assert!(pending.contains(&format!("email:{HEDY_EMAIL}")), "{body}");
    let hedy = at.tool_credential_for(HEDY);
    let sent = post_as_tool(
        &at,
        &hedy,
        &format!("/v1/applications/{APP}/versions"),
        &version_body(&fixture_bundle(TRACED)),
    );
    assert_eq!(
        sent.status,
        201,
        "a Contributor from their first sign-in\n{}",
        sent.describe()
    );
    at.assert_logged(
        "pending-email-bound",
        &[
            ("list", json!("contributors")),
            ("application", json!(APP)),
            ("user", json!(HEDY)),
            ("email", json!(HEDY_EMAIL)),
        ],
    );
    // The entry became Hedy's, in the address's place, and no `email:`
    // entry is left.
    let bound: Vec<String> = pending
        .iter()
        .map(|k| {
            if *k == format!("email:{HEDY_EMAIL}") {
                format!("user:{HEDY}")
            } else {
                k.clone()
            }
        })
        .collect();
    let after = read(&at, &credential);
    assert_eq!(
        keys(&after["contributors"]),
        bound,
        "bound, in its place: {after}"
    );
}

#[test]
fn a_pending_entry_gives_nothing_until_it_is_bound() {
    let (at, credential) = world();
    change(
        &at,
        &credential,
        "contributors",
        &add(&[email("nobody@example.test")]),
    )
    .expect_status(200);
    change(
        &at,
        &credential,
        "sharing",
        &add(&[email("nobody@example.test")]),
    )
    .expect_status(200);
    // Hedy, signed in with another address, is reached by neither.
    let hedy = at.tool_credential_for(HEDY);
    let sent = post_as_tool(
        &at,
        &hedy,
        &format!("/v1/applications/{APP}/versions"),
        &version_body(&fixture_bundle(TRACED)),
    );
    blackbox::assert_api_error(&sent, 403, "not-a-contributor");
    let read = read(&at, &credential);
    assert!(
        keys(&read["shared_with"]).contains(&"email:nobody@example.test".to_owned()),
        "still pending: {read}"
    );
}

#[test]
fn removing_by_address_takes_the_pending_entry_away() {
    let (at, credential) = world();
    change(
        &at,
        &credential,
        "sharing",
        &add(&[email("Nobody@Example.test")]),
    )
    .expect_status(200);
    let answer = change(
        &at,
        &credential,
        "sharing",
        &remove(&[email("nobody@example.test")]),
    );
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(
        keys(&answer.json()["removed"]),
        expected(&["email:Nobody@Example.test"]),
        "as it was first given: {}",
        answer.describe()
    );
    assert_eq!(read(&at, &credential)["shared_with"], json!([]));
}

#[test]
fn a_pending_entry_counts_towards_the_contributors_bound() {
    let (at, credential) = world();
    // Ada, 98 people by id and one pending address: 100.
    let people: Vec<Value> = (0..MAX_CONTRIBUTORS - 2)
        .map(|i| user(&format!("c-{i:03}")))
        .collect();
    change(&at, &credential, "contributors", &add(&people)).expect_status(200);
    change(
        &at,
        &credential,
        "contributors",
        &add(&[email("pending@example.test")]),
    )
    .expect_status(200);
    let over = change(&at, &credential, "contributors", &add(&[user("one-more")]));
    blackbox::assert_api_error(&over, 409, "too-many");
}

#[test]
fn a_repeat_of_a_pending_address_in_another_letter_case_keeps_it_as_it_was_kept() {
    // Passes now; pins that a repeat in another letter case is neither a
    // second entry nor kept as typed. `added` of a repeat is empty
    // ("Adding an entry that is there ... change nothing"), so the address
    // as kept is read from the lists.
    let (at, credential) = world();
    let kept = "Kept@example.test";
    for (list, member) in [("sharing", "shared_with"), ("contributors", "contributors")] {
        let first = change(&at, &credential, list, &add(&[email(kept)]));
        assert_eq!(first.status, 200, "{list}: {}", first.describe());
        let again = change(&at, &credential, list, &add(&[email("kept@example.test")]));
        assert_eq!(again.status, 200, "{list}: {}", again.describe());
        let body = again.json();
        assert_eq!(body["added"], json!([]), "{list}: nothing added: {body}");
        let pending: Vec<String> = keys(&body[member])
            .into_iter()
            .filter(|k| k.starts_with("email:"))
            .collect();
        assert_eq!(
            pending,
            [format!("email:{kept}")],
            "{list}: once, as kept: {body}"
        );
    }
}
