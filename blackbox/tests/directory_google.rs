//! Google Workspace is asked with the company's key (CONTRACT.md, "Asking
//! the directory for a person's Groups: How each directory is asked"),
//! against the rig's Google stand-in, which verifies the JWT with the
//! public half of the test's key: `RS256`, `iss` the key's `client_email`,
//! the scope, `aud` the key's `token_uri`, `exp` at most 60 seconds after
//! `iat`, `sub` the `subject` when there is one; the token is kept for a
//! second person and asked again 60 seconds before it ends; `userKey` is
//! the ID token's `email` (its `sub` without one); pages followed; Groups by
//! `id`; a Grant to that id reaches the person.
//!
//! Red now: no connection takes `directory`, so nothing is asked.

use std::time::{Duration, Instant};

use blackbox::directory::{
    DirGroup, Reply, google_world, grant_to_group, groups_of, register, state_of, your_access,
};
use blackbox::oidc::Person;
use blackbox::sessions::{ADA, wait_past};

/// A person of a Google company: an address, no Groups claim.
fn googler(sub: &str) -> Person {
    Person::new(sub)
        .named(sub)
        .email(&format!("{sub}@example.test"))
        .groups_claim(None)
}

#[test]
fn a_person_s_groups_are_asked_with_a_token_for_a_jwt_signed_with_the_key() {
    // Red now: nothing is asked; `ann` signs in `absent` with no Groups.
    let (at, google, key) = google_world(&[googler("ann")], None, &[]);
    google.reply(
        "ann@example.test",
        Reply::paged(
            &[
                DirGroup::google("01abc", "Finance", "finance@example.test"),
                DirGroup::google("02def", "Ops", "ops@example.test"),
                DirGroup::google("03ghi", "Audit", "audit@example.test"),
            ],
            2,
        ),
    );
    let ann = at.tool_credential_for("ann");
    let assertions = google.assertions();
    assert_eq!(assertions.len(), 1, "one token asked: {assertions:?}");
    assert_eq!(assertions[0].verified, Ok(()), "{:?}", assertions[0].claims);
    assert_eq!(assertions[0].claims["iss"], key.client_email());
    assert!(assertions[0].claims.get("sub").is_none(), "no subject");
    assert_eq!(google.tokens_given(), 1);
    let asked = google.asked_for("ann@example.test");
    assert_eq!(asked.len(), 2, "both pages: {asked:?}");
    assert!(asked.iter().all(|a| a.bearer_known));
    assert!(
        asked
            .iter()
            .all(|a| a.query_param("maxResults") == Some("200"))
    );
    assert_eq!(asked[1].query_param("pageToken"), Some("page-1"));
    assert_eq!(groups_of(&at, &ann), ["01abc", "02def", "03ghi"]);
    assert_eq!(state_of(&at, &ann), "asked");
}

#[test]
fn the_token_is_kept_for_the_next_person_and_asked_again_60_seconds_before_it_ends() {
    // Red now: no token is asked.
    let (at, google, _key) =
        google_world(&[googler("ann"), googler("bob"), googler("cy")], None, &[]);
    // A token of 65 seconds is kept for 5.
    google.expires_in(65);
    let began = Instant::now();
    at.tool_credential_for("ann");
    at.tool_credential_for("bob");
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "the rig was too slow to tell"
    );
    assert_eq!(google.tokens_given(), 1, "kept for the second person");
    wait_past(began, Duration::from_secs(5));
    at.tool_credential_for("cy");
    assert_eq!(google.tokens_given(), 2, "asked again before it ends");
    assert!(
        google.assertions().iter().all(|a| a.verified.is_ok()),
        "{:?}",
        google.assertions()
    );
}

#[test]
fn the_subject_is_in_the_jwt_when_the_connection_has_one() {
    // Red now: no token is asked.
    let (at, google, _key) = google_world(&[googler("ann")], Some("admin@example.test"), &[]);
    at.tool_credential_for("ann");
    let assertions = google.assertions();
    assert_eq!(assertions.len(), 1);
    assert_eq!(assertions[0].verified, Ok(()), "{:?}", assertions[0].claims);
    assert_eq!(assertions[0].claims["sub"], "admin@example.test");
}

#[test]
fn a_token_without_email_is_asked_with_its_sub() {
    // Red now: nothing is asked.
    let (at, google, _key) = google_world(&[Person::new("no-mail").groups_claim(None)], None, &[]);
    google.reply(
        "no-mail",
        Reply::objects(&[DirGroup::google("09x", "X", "x@example.test")]),
    );
    let no_mail = at.tool_credential_for("no-mail");
    assert_eq!(google.asked_for("no-mail").len(), 1);
    assert_eq!(groups_of(&at, &no_mail), ["09x"]);
}

#[test]
fn a_grant_to_a_google_group_s_id_reaches_its_members() {
    // Red now: `ann` has no Groups.
    let (at, google, _key) = google_world(&[googler("ann"), googler("bob")], None, &[]);
    google.reply(
        "ann@example.test",
        Reply::objects(&[DirGroup::google("01abc", "Finance", "finance@example.test")]),
    );
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "01abc", "write");
    let ann = at.tool_credential_for("ann");
    let bob = at.tool_credential_for("bob");
    assert_eq!(your_access(&at, &ann, "ledger"), "write");
    assert_eq!(your_access(&at, &bob, "ledger"), serde_json::Value::Null);
}

#[test]
fn at_a_renewal_google_is_asked_again() {
    // Red now: nothing is asked.
    let (at, google, _key) = google_world(&[googler("ann")], None, &["--session-renewal", "3"]);
    google.reply(
        "ann@example.test",
        Reply::objects(&[DirGroup::google("01abc", "Finance", "finance@example.test")]),
    );
    let ann = at.tool_credential_for("ann");
    let signed_in = Instant::now();
    assert_eq!(groups_of(&at, &ann), ["01abc"]);
    google.reply("ann@example.test", Reply::none());
    wait_past(signed_in, Duration::from_secs(3));
    assert!(
        groups_of(&at, &ann).is_empty(),
        "taken out: gone at the renewal"
    );
    assert!(google.asked_for("ann@example.test").len() >= 2);
}
