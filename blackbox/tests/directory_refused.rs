//! A directory that refuses (CONTRACT.md, "Asking the directory for a
//! person's Groups: A directory that refuses or does not answer"): Graph's
//! `401`, `403` or another `4xx` (not `408`, `429`), Google's refused token:
//! the person signs in with no Groups from the directory, state `refused`,
//! said in `groups_read` of `GET /v1/me`, `/me` and `vibe whoami`, in the
//! Dashboard's `data-vm-groups-notice="refused"`, in the counts of `GET
//! /v1/oidc` and the installation's page; the log's `directory-refused` at
//! each sign-in and at a renewal only when the state changed; their own
//! Grants and Groups of the platform reach them, a Grant to a directory
//! Group does not.
//!
//! Red now: nothing is asked; nobody is `refused`.

use std::time::{Duration, Instant};

use blackbox::admin_pages::INSTALLATION;
use blackbox::dashboard::{oidc_page, oidc_sign_in};
use blackbox::directory::{
    DirGroup, Reply, elsewhere, entra_world, google_world, grant_to_group, groups_of, register,
    state_of, your_access,
};
use blackbox::oidc::Person;
use blackbox::sessions::{ADA, Installation, post_as_tool, wait_past};
use blackbox::tool::{Machine, bearer};
use serde_json::{Value, json};

/// The `directory-refused` records of `user` so far.
fn refused_records(at: &Installation, user: &str) -> Vec<Value> {
    at.logged("directory-refused")
        .into_iter()
        .filter(|r| r["user"] == user)
        .collect()
}

#[test]
fn graph_s_401_403_and_another_4xx_sign_the_person_in_refused_with_no_groups() {
    // Red now: nothing is asked; each signs in `elsewhere`.
    let graph_error = |code: &str| json!({ "error": { "code": code, "message": "no" } });
    let cases = [
        (
            "r401",
            401,
            graph_error("InvalidAuthenticationToken"),
            "InvalidAuthenticationToken",
        ),
        (
            "r403",
            403,
            graph_error("Authorization_RequestDenied"),
            "Authorization_RequestDenied",
        ),
        (
            "r404",
            404,
            graph_error("Request_ResourceNotFound"),
            "Request_ResourceNotFound",
        ),
        ("r400", 400, json!({}), ""),
    ];
    let people: Vec<Person> = cases.iter().map(|(sub, ..)| elsewhere(sub)).collect();
    let (at, graph) = entra_world(&people, None, &[]);
    for (sub, status, body, code) in cases {
        graph.reply(sub, Reply::Error { status, body });
        let credential = at.tool_credential_for(sub);
        assert!(groups_of(&at, &credential).is_empty(), "{sub}");
        assert_eq!(state_of(&at, &credential), "refused", "{sub}");
        let record = at.assert_logged(
            "directory-refused",
            &[
                ("user", json!(sub)),
                ("kind", json!("entra")),
                ("status", json!(status)),
            ],
        );
        assert_eq!(
            record["error"], code,
            "Graph's `error.code`, empty when none: {record}"
        );
    }
}

/// A person of a Google company: an address, no Groups claim.
fn googler(sub: &str) -> Person {
    Person::new(sub)
        .email(&format!("{sub}@example.test"))
        .groups_claim(None)
}

#[test]
fn google_s_refusals_sign_the_person_in_refused_with_the_code_said() {
    // Red now: nothing is asked; each signs in `absent`.
    let (at, google, _key) = google_world(
        &[googler("reason"), googler("status"), googler("bare")],
        None,
        &[],
    );
    let cases = [
        (
            "reason",
            json!({ "error": { "code": 403, "message": "no", "status": "PERMISSION_DENIED", "errors": [{ "reason": "forbidden" }] } }),
            "forbidden",
        ),
        (
            "status",
            json!({ "error": { "code": 403, "message": "no", "status": "PERMISSION_DENIED" } }),
            "PERMISSION_DENIED",
        ),
        ("bare", json!({}), ""),
    ];
    for (sub, body, code) in cases {
        google.reply(
            &format!("{sub}@example.test"),
            Reply::Error { status: 403, body },
        );
        let credential = at.tool_credential_for(sub);
        assert_eq!(state_of(&at, &credential), "refused", "{sub}");
        let record = at.assert_logged(
            "directory-refused",
            &[
                ("user", json!(sub)),
                ("kind", json!("google")),
                ("status", json!(403)),
            ],
        );
        assert_eq!(
            record["error"], code,
            "`error.errors[0].reason`, else `error.status`: {record}"
        );
    }
}

#[test]
fn a_refused_google_token_signs_the_person_in_refused() {
    // Red now: nothing is asked; `ann` signs in `absent`.
    let (at, google, _key) = google_world(&[googler("ann")], None, &[]);
    google.refuse_tokens(Some((400, "invalid_grant")));
    let ann = at.tool_credential_for("ann");
    assert!(groups_of(&at, &ann).is_empty());
    assert_eq!(state_of(&at, &ann), "refused");
    at.assert_logged(
        "directory-refused",
        &[
            ("user", json!("ann")),
            ("kind", json!("google")),
            ("status", json!(400)),
            ("error", json!("invalid_grant")),
        ],
    );
    assert!(
        google.asked_for("ann@example.test").is_empty(),
        "no Groups asked without a token"
    );
}

#[test]
fn a_refused_person_keeps_their_own_grants_and_groups_of_the_platform() {
    // Red now: nothing is asked.
    let (at, graph) = entra_world(&[elsewhere("denied"), elsewhere("member")], None, &[]);
    graph.reply("denied", Reply::Status(403));
    graph.reply(
        "member",
        Reply::objects(&[DirGroup::group("g-1", "Finance")]),
    );
    let admin = at.tool_credential_for(ADA);
    let _own = register(&at, &admin, "own");
    let _platform = register(&at, &admin, "platform");
    let _directory = register(&at, &admin, "directory");
    let given = |resource: &str, body: Value| {
        let answer = post_as_tool(
            &at,
            &admin,
            &format!("/v1/resources/{resource}/grants"),
            &body,
        );
        assert_eq!(answer.status, 200, "{}", answer.describe());
    };
    given("own", json!({ "user": "denied", "access": "read" }));
    let made = post_as_tool(&at, &admin, "/v1/groups", &json!({ "name": "crew" }));
    assert_eq!(made.status, 201, "{}", made.describe());
    let added = post_as_tool(
        &at,
        &admin,
        "/v1/groups/crew/members",
        &json!({ "add": [{ "user": "denied" }] }),
    );
    assert_eq!(added.status, 200, "{}", added.describe());
    given(
        "platform",
        json!({ "group": "crew", "source": "platform", "access": "read" }),
    );
    grant_to_group(&at, &admin, "directory", "g-1", "read");
    let denied = at.tool_credential_for("denied");
    let member = at.tool_credential_for("member");
    assert_eq!(state_of(&at, &denied), "refused");
    assert_eq!(your_access(&at, &denied, "own"), "read", "their own Grant");
    assert_eq!(
        your_access(&at, &denied, "platform"),
        "read",
        "a Group of the platform"
    );
    assert_eq!(
        your_access(&at, &denied, "directory"),
        Value::Null,
        "not a directory Group's"
    );
    assert_eq!(your_access(&at, &member, "directory"), "read");
}

#[test]
fn refused_is_said_on_me_whoami_the_dashboard_and_the_installation_s_counts() {
    // Red now: nothing says `refused`.
    let (at, graph) = entra_world(&[elsewhere("denied")], None, &[]);
    graph.reply("denied", Reply::Status(403));
    let mut browser = at.browser_as("denied");
    let (_, page) = oidc_sign_in(&at, &mut browser);
    let notices: Vec<&str> = page
        .root()
        .with_attr("data-vm-groups-notice")
        .iter()
        .filter_map(|e| e.attr("data-vm-groups-notice"))
        .collect();
    assert_eq!(notices, ["refused"], "{}", page.describe());
    assert!(
        !page.root().with_attr("data-vm-groups-notice")[0]
            .text()
            .is_empty(),
        "words beside the notice"
    );
    let me = at.me(&mut browser);
    assert_eq!(me.status, 200, "{}", me.describe());
    assert_eq!(me.json()["groups_read"], "refused");
    let machine = Machine::new();
    at.sign_in_tool(&machine, "denied");
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(who["groups_read"], "refused", "{who}");
    let words = machine.run(&["whoami"]).ok_text();
    assert!(!words.trim().is_empty());
    let admin = at.tool_credential_for(ADA);
    let counts = bearer(&at.vm, "/v1/oidc", &admin).send().json()["groups_read"].clone();
    assert_eq!(counts["refused"], 1, "{counts}");
    assert_eq!(counts["asked"], 0, "{counts}");
    let mut ada = at.browser_as(ADA);
    oidc_sign_in(&at, &mut ada);
    let installation = oidc_page(&at, &mut ada, INSTALLATION, 200, "the installation");
    let found = installation.root().with_attr("data-vm-groups-read");
    let [element] = found.as_slice() else {
        panic!("one `data-vm-groups-read`\n{}", installation.describe());
    };
    assert_eq!(element.attr("data-vm-count-refused"), Some("1"));
    assert_eq!(element.attr("data-vm-count-asked"), Some("0"));
    let last = installation.root().with_attr("data-vm-directory-refused");
    let [said] = last.as_slice() else {
        panic!(
            "one `data-vm-directory-refused`\n{}",
            installation.describe()
        );
    };
    assert_eq!(said.attr("data-vm-directory-refused"), Some("403"));
    assert!(!said.text().is_empty(), "the code in words");
}

#[test]
fn at_a_renewal_directory_refused_is_written_only_when_the_state_changed() {
    // Red now: no such record.
    let (at, graph) = entra_world(&[elsewhere("denied")], None, &["--session-renewal", "3"]);
    graph.reply("denied", Reply::Status(403));
    let denied = at.tool_credential_for("denied");
    let signed_in = Instant::now();
    assert_eq!(refused_records(&at, "denied").len(), 1, "at the sign-in");
    wait_past(signed_in, Duration::from_secs(3));
    assert_eq!(state_of(&at, &denied), "refused");
    assert_eq!(
        refused_records(&at, "denied").len(),
        1,
        "renewed refused again: no change, no record"
    );
    graph.reply("denied", Reply::none());
    let renewed = Instant::now();
    wait_past(renewed, Duration::from_secs(3));
    assert_eq!(state_of(&at, &denied), "asked");
    graph.reply("denied", Reply::Status(401));
    let renewed = Instant::now();
    wait_past(renewed, Duration::from_secs(3));
    assert_eq!(state_of(&at, &denied), "refused");
    at.assert_logged(
        "directory-refused",
        &[("user", json!("denied")), ("status", json!(401))],
    );
    assert_eq!(
        refused_records(&at, "denied").len(),
        2,
        "one change back, one record"
    );
}

#[test]
fn directory_refused_is_written_at_warn_and_directory_not_answered_at_error() {
    // Red now: neither record is written. A record's level is what a program
    // started with `VIBE_LOG` still writes (CONTRACT.md, "The program's
    // log"): `warn` writes both; `error` writes `directory-not-answered`
    // alone.
    let people = [elsewhere("denied"), elsewhere("unanswered")];
    for level in ["warn", "error"] {
        let (at, graph) = blackbox::directory::entra_world_with(
            &people,
            None,
            &blackbox::sessions::oidc_options().env("VIBE_LOG", level),
        );
        graph.reply("denied", Reply::Status(403));
        graph.reply("unanswered", Reply::Status(500));
        at.tool_credential_for("denied");
        // The sign-in of `unanswered` does not complete; its record, written
        // after the refusal's, says the log has been read that far.
        let mut browser = at.browser_as("unanswered");
        browser.navigate(&blackbox::dashboard::oidc_url(&at, "/"));
        at.assert_logged(
            "directory-not-answered",
            &[("reason", json!("status")), ("status", json!(500))],
        );
        let refused = refused_records(&at, "denied");
        match level {
            "warn" => assert_eq!(refused.len(), 1, "written at `warn`: {refused:?}"),
            _ => assert!(refused.is_empty(), "`warn` is below `error`: {refused:?}"),
        }
    }
}
