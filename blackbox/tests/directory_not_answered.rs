//! A directory that does not answer (CONTRACT.md, "Asking the directory for
//! a person's Groups: A directory that refuses or does not answer"): not
//! reached, late, `408`, `429`, `5xx`, an answer that cannot be read, over
//! 1 MiB, a next page under another root, more than 20 pages (`too-large`).
//! At a sign-in the sign-in does not complete, as when the provider does not
//! answer (`502`, no session); at a renewal the request is `503` with
//! `Retry-After`, the Application's code is not run, the session stays, and
//! once the
//! directory answers again the Groups are those it answers then, never those
//! read before in between; the log's `directory-not-answered` with its
//! `reason`, at most once in 60 seconds for each reason. More than 1,000
//! Groups fails the sign-in as from a claim.
//!
//! Red now: nothing is asked, so every sign-in completes.
//!
//! Worst case of the late directory: the stand-in answers after 12 s; the
//! program gives up at 10 s; while red the sign-in completes at once and
//! the test fails then.

use std::time::{Duration, Instant};

use blackbox::browser::Step;
use blackbox::dashboard::oidc_url;
use blackbox::directory::{
    DirGroup, Reply, elsewhere, entra_world, grant_to_group, me_of, register, your_access,
};
use blackbox::sessions::{ADA, Installation, wait_out_retry_after, wait_past};
use serde_json::{Value, json};

/// A browser of `sub` opening the Dashboard, signing in on the way; the
/// last step.
fn sign_in_last_step(at: &Installation, sub: &str) -> (blackbox::browser::Browser, Step) {
    let mut browser = at.browser_as(sub);
    let steps = browser.navigate(&oidc_url(at, "/"));
    let last = steps.last().cloned().unwrap_or_else(|| panic!("no steps"));
    (browser, last)
}

/// Fails unless the sign-in of `sub` did not complete: the last step is
/// `502` (as when the provider itself does not answer: "Signing in with
/// OIDC", step 3), and `/me` then says there is no session.
fn assert_sign_in_fails(at: &Installation, sub: &str, what: &str) {
    let (mut browser, last) = sign_in_last_step(at, sub);
    assert_eq!(
        last.response.status,
        502,
        "{what}: the sign-in does not complete\n{}",
        last.response.describe()
    );
    // "the platform's own page, `502`, saying that the company's directory
    // did not answer and which of these it was, with the link to try again"
    // (CONTRACT.md, "A directory that refuses or does not answer"): a page,
    // the directory named, a link. Which of the ways it was is said in the
    // program's own words, which no test holds but the status's number
    // ([`at_a_sign_in_a_directory_that_does_not_answer_fails_it_and_writes_the_reason`]).
    let page = &last.response;
    assert!(
        page.header("content-type")
            .is_some_and(|c| c.to_ascii_lowercase().starts_with("text/html")),
        "{what}: the platform's own page\n{}",
        page.describe()
    );
    let text = page.text();
    assert!(
        text.to_lowercase().contains("directory"),
        "{what}: the page says that the company's directory did not answer\n{text}"
    );
    assert!(
        text.contains("href="),
        "{what}: the page has the link to try again\n{text}"
    );
    let me = at.me(&mut browser);
    assert_eq!(me.status, 401, "{what}: no session\n{}", me.describe());
}

/// The `directory-not-answered` records so far.
fn not_answered(at: &Installation) -> Vec<Value> {
    at.logged("directory-not-answered")
}

#[test]
fn at_a_sign_in_a_directory_that_does_not_answer_fails_it_and_writes_the_reason() {
    // Red now: nothing is asked; every sign-in completes.
    let cases: Vec<(&str, Reply, Option<&str>)> = vec![
        ("s408", Reply::Status(408), Some("status")),
        ("s429", Reply::Status(429), Some("status")),
        ("s500", Reply::Status(500), Some("status")),
        ("s503", Reply::Status(503), Some("status")),
        ("not-json", Reply::NotJson, Some("unreadable")),
        ("too-large", Reply::TooLarge, Some("too-large")),
        ("another-root", Reply::AnotherRoot, Some("another-root")),
        ("endless", Reply::EndlessPages, Some("too-large")),
    ];
    let people: Vec<_> = cases.iter().map(|(sub, _, _)| elsewhere(sub)).collect();
    let (at, graph) = entra_world(&people, None, &[]);
    for (sub, reply, _) in &cases {
        graph.reply(sub, reply.clone());
        // Which of them it was is said in words ("Signing in with OIDC",
        // step 3), not by the status's number: `assert_sign_in_fails`
        // reads that the page names the directory.
        assert_sign_in_fails(&at, sub, sub);
    }
    let records = not_answered(&at);
    for (sub, _, reason) in &cases {
        if let Some(reason) = reason {
            assert!(
                records
                    .iter()
                    .any(|r| r["reason"] == *reason && r["kind"] == "entra"),
                "{sub}: a `directory-not-answered` record with reason {reason}: {records:?}"
            );
        }
    }
    let status = records
        .iter()
        .find(|r| r["reason"] == "status")
        .cloned()
        .unwrap_or_default();
    assert_eq!(status["status"], 408, "the first of its reason: {status}");
    for reason in ["status", "too-large"] {
        assert_eq!(
            records.iter().filter(|r| r["reason"] == reason).count(),
            1,
            "{reason}: at most once in 60 seconds for each reason: {records:?}"
        );
    }
}

#[test]
fn a_directory_not_reached_or_late_fails_the_sign_in() {
    // Red now: nothing is asked.
    let (at, graph) = entra_world(&[elsewhere("late"), elsewhere("gone")], None, &[]);
    graph.delay(Duration::from_secs(12));
    let began = Instant::now();
    assert_sign_in_fails(&at, "late", "late");
    assert!(
        began.elapsed() < Duration::from_secs(12),
        "the program gives up within its 10 seconds"
    );
    at.assert_logged("directory-not-answered", &[("reason", json!("timeout"))]);
    drop(graph);
    assert_sign_in_fails(&at, "gone", "not reached");
    at.assert_logged(
        "directory-not-answered",
        &[("reason", json!("unreachable"))],
    );
}

#[test]
fn more_than_1000_groups_fails_the_sign_in_as_from_a_claim() {
    // Red now: nothing is asked; the sign-in completes.
    let (at, graph) = entra_world(&[elsewhere("many")], None, &[]);
    graph.reply(
        "many",
        Reply::Many {
            count: 1001,
            per_page: 999,
        },
    );
    let (mut browser, last) = sign_in_last_step(&at, "many");
    assert_eq!(last.response.status, 400, "{}", last.response.describe());
    assert_eq!(at.me(&mut browser).status, 401, "no session");
}

#[test]
fn at_a_renewal_it_is_503_the_session_stays_and_no_group_read_before_is_used() {
    // Red now: nothing is asked.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &["--session-renewal", "3"]);
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "read");
    let far = at.tool_credential_for("far");
    let signed_in = Instant::now();
    assert_eq!(your_access(&at, &far, "ledger"), "read");
    graph.reply("far", Reply::Status(503));
    wait_past(signed_in, Duration::from_secs(3));
    let mut last = None;
    for target in ["/v1/me", "/v1/resources/ledger"] {
        let answer = blackbox::tool::bearer(&at.vm, target, &far).send();
        let answered = Instant::now();
        assert_eq!(answer.status, 503, "{target}: {}", answer.describe());
        assert!(answer.header("retry-after").is_some(), "{target}");
        assert!(
            !answer.text().contains("\"read\""),
            "{target}: the Group read before is not used"
        );
        last = Some((answer, answered));
    }
    // Taken out of g-1 meanwhile; the directory answers again, and the
    // renewal is tried once the Retry-After has passed (CONTRACT.md, "A
    // renewal that was not answered is not tried again at once").
    graph.reply("far", Reply::none());
    if let Some((answer, answered)) = &last {
        wait_out_retry_after(answer, *answered);
    }
    let me = me_of(&at, &far);
    assert_eq!(me.status, 200, "the session stayed: {}", me.describe());
    assert_eq!(me.json()["groups"], json!([]), "the Groups answered now");
    assert_eq!(your_access(&at, &far, "ledger"), Value::Null);
}

#[test]
fn at_a_renewal_the_application_s_code_is_not_run_while_the_directory_does_not_answer() {
    // Red now: nothing is asked, so the renewal goes through and the code runs.
    let (at, graph) = blackbox::directory::entra_world_with(
        &[elsewhere("far")],
        None,
        &blackbox::sessions::oidc_options()
            .application("honest", "honest.js")
            .args_extra(&["--session-renewal", "2"]),
    );
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    let mut browser = at.browser_as("far");
    let signed_in = Instant::now();
    at.sign_in(&mut browser, "honest", "/");
    graph.reply("far", Reply::Status(503));
    wait_past(signed_in, Duration::from_secs(2));
    let answer = at.get_json(&mut browser, "honest", "/");
    let answered = Instant::now();
    assert_eq!(answer.status, 503, "{}", answer.describe());
    assert!(
        answer.header("retry-after").is_some(),
        "{}",
        answer.describe()
    );
    at.vm.records_of(&answer).assert_no_application_code_ran();
    graph.reply("far", Reply::none());
    wait_out_retry_after(&answer, answered);
    assert_eq!(
        at.user_seen(&mut browser, "honest")["id"],
        "far",
        "the session stayed; the code runs once the directory answers"
    );
}
