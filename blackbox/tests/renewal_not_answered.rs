//! A renewal that was not answered is not tried again at once (CONTRACT.md,
//! "Asking the directory for a person's Groups: A directory that refuses or
//! does not answer"): after a renewal the provider or the directory did not
//! answer, that session's requests are `503` with `Retry-After` without the
//! provider or the directory being asked again until that time has passed;
//! the first request after it begins the next renewal. For a session of the
//! browser and for a tool credential.
//!
//! Red now: each request after an unanswered renewal begins another, so the
//! provider's `refresh_token` grants (and the directory's questions) number
//! five after five requests, not one.
//!
//! Each test waits the `Retry-After` out: about 2 s to the renewal, then the
//! `Retry-After` the program says (10 s) and 0.7 s; about 15 s each.

use std::time::{Duration, Instant};

use blackbox::directory::{DirGroup, Graph, Reply, elsewhere, entra_world_with, me_of};
use blackbox::oidc::TokenStatus;
use blackbox::sessions::{ADA, Installation, ada, oidc_options, retry_after, wait_past};

/// The requests made one after another while the renewal is not answered.
const REQUESTS: usize = 5;
/// The renewal period the installations are started with.
const RENEWAL: u64 = 2;

fn refreshes(at: &Installation) -> usize {
    at.provider.grants("refresh_token").len()
}

/// An installation asking the Graph stand-in, `far` signed in with g-1.
fn directory_world() -> (Installation, Graph) {
    let (at, graph) = entra_world_with(
        &[elsewhere("far")],
        None,
        &oidc_options()
            .application("honest", "honest.js")
            .args_extra(&["--session-renewal", &RENEWAL.to_string()]),
    );
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    (at, graph)
}

#[test]
fn a_directory_that_does_not_answer_a_renewal_is_asked_once_until_retry_after_has_passed() {
    // Red now: each of the five requests begins a renewal; the provider is
    // asked for five refreshes and the directory five times.
    let (at, graph) = directory_world();
    let mut browser = at.browser_as("far");
    let signed_in = Instant::now();
    at.sign_in(&mut browser, "honest", "/");
    let asked_at_sign_in = graph.asked_for("far").len();
    assert_eq!(refreshes(&at), 0, "no renewal yet");
    graph.reply("far", Reply::Status(503));
    wait_past(signed_in, Duration::from_secs(RENEWAL));
    let mut first_503 = None;
    let mut wait = Duration::ZERO;
    for i in 0..REQUESTS {
        let answer = at.get_json(&mut browser, "honest", "/");
        first_503.get_or_insert_with(Instant::now);
        wait = retry_after(&answer, &format!("request {i}"));
        at.vm.records_of(&answer).assert_no_application_code_ran();
    }
    assert_eq!(
        refreshes(&at),
        1,
        "the provider was asked for one refresh in {REQUESTS} requests"
    );
    assert_eq!(
        graph.asked_for("far").len() - asked_at_sign_in,
        1,
        "the directory was asked once in {REQUESTS} requests"
    );
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    wait_past(first_503.unwrap(), wait);
    let answer = at.get_json(&mut browser, "honest", "/");
    assert_eq!(
        answer.status,
        200,
        "past Retry-After, the next request begins the next renewal\n{}",
        answer.describe()
    );
    assert_eq!(refreshes(&at), 2, "the provider asked once more");
    assert_eq!(
        graph.asked_for("far").len() - asked_at_sign_in,
        2,
        "the directory asked once more"
    );
}

#[test]
fn a_provider_that_does_not_answer_a_renewal_is_asked_once_until_retry_after_has_passed() {
    // Red now: each of the five requests begins a renewal; five refreshes.
    let at = Installation::start_with(
        &[("honest", "honest.js")],
        &[ada()],
        &["--session-renewal", &RENEWAL.to_string()],
    );
    let mut browser = at.browser_as(ADA);
    let signed_in = Instant::now();
    at.sign_in(&mut browser, "honest", "/");
    at.provider.token_status(Some(TokenStatus::new(
        503,
        "temporarily_unavailable",
        "try later",
    )));
    wait_past(signed_in, Duration::from_secs(RENEWAL));
    let mut first_503 = None;
    let mut wait = Duration::ZERO;
    for i in 0..REQUESTS {
        let answer = at.get_json(&mut browser, "honest", "/");
        first_503.get_or_insert_with(Instant::now);
        wait = retry_after(&answer, &format!("request {i}"));
        at.vm.records_of(&answer).assert_no_application_code_ran();
    }
    assert_eq!(
        refreshes(&at),
        1,
        "the provider was asked for one refresh in {REQUESTS} requests"
    );
    at.provider.token_status(None);
    wait_past(first_503.unwrap(), wait);
    let answer = at.get_json(&mut browser, "honest", "/");
    assert_eq!(
        answer.status,
        200,
        "past Retry-After, the next request begins the next renewal\n{}",
        answer.describe()
    );
    assert_eq!(refreshes(&at), 2, "the provider asked once more");
}

#[test]
fn a_tool_credential_s_unanswered_renewal_is_asked_once_until_retry_after_has_passed() {
    // Red now: each of the five requests begins a renewal; the provider is
    // asked for five refreshes and the directory five times. The requests
    // are `GET /v1/me` with the credential, what `vibe whoami` sends.
    let (at, graph) = directory_world();
    let far = at.tool_credential_for("far");
    let signed_in = Instant::now();
    assert_eq!(me_of(&at, &far).status, 200, "signed in");
    let asked_at_sign_in = graph.asked_for("far").len();
    let refreshes_at_sign_in = refreshes(&at);
    graph.reply("far", Reply::Status(503));
    wait_past(signed_in, Duration::from_secs(RENEWAL));
    let mut first_503 = None;
    let mut wait = Duration::ZERO;
    for i in 0..REQUESTS {
        let answer = me_of(&at, &far);
        first_503.get_or_insert_with(Instant::now);
        wait = retry_after(&answer, &format!("request {i}"));
    }
    assert_eq!(
        refreshes(&at) - refreshes_at_sign_in,
        1,
        "the provider was asked for one refresh in {REQUESTS} requests"
    );
    assert_eq!(
        graph.asked_for("far").len() - asked_at_sign_in,
        1,
        "the directory was asked once in {REQUESTS} requests"
    );
    graph.reply("far", Reply::none());
    wait_past(first_503.unwrap(), wait);
    let me = me_of(&at, &far);
    assert_eq!(
        me.status,
        200,
        "past Retry-After, the next request begins the next renewal\n{}",
        me.describe()
    );
    assert_eq!(
        refreshes(&at) - refreshes_at_sign_in,
        2,
        "the provider asked once more"
    );
    assert_eq!(
        graph.asked_for("far").len() - asked_at_sign_in,
        2,
        "the directory asked once more"
    );
}
