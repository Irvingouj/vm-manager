//! The states a person's Groups are read to, with the two new ones
//! (CONTRACT.md, "Asking the directory for a person's Groups: A directory
//! that refuses or does not answer"): `groups_read` and the counts of `GET
//! /v1/oidc` across `read`, `elsewhere`, `unreadable`, `absent`, `asked` and
//! `refused`; with `when-elsewhere` nobody is left `elsewhere`; with no
//! directory nothing is asked, and a company whose tokens carry no Groups
//! signs in `absent` and works with Grants to people and Groups of the
//! platform.
//!
//! Red now: `asked` and `refused` are not counted.

use blackbox::directory::{
    DirGroup, Google, GoogleKey, Graph, Reply, ada_by_id, connection_with, elsewhere, entra_world,
    holding, me_of, register, your_access,
};
use blackbox::oidc::{Person, Provider};
use blackbox::sessions::{ADA, Installation, oidc_options, post_as_tool};
use blackbox::tool::bearer;
use serde_json::{Value, json};

fn counts(at: &Installation, admin: &str) -> Value {
    let answer = bearer(&at.vm, "/v1/oidc", admin).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()["groups_read"].clone()
}

#[test]
fn with_when_elsewhere_nobody_is_left_elsewhere_and_the_six_states_are_counted() {
    // Red now: nothing is asked; `asked` and `refused` are not counted.
    let (at, graph) = entra_world(
        &[
            holding("claimed", &["c-group"]),
            elsewhere("answered"),
            elsewhere("denied"),
        ],
        None,
        &[],
    );
    graph.reply("answered", Reply::objects(&[DirGroup::group("g-1", "One")]));
    graph.reply("denied", Reply::Status(403));
    for sub in ["claimed", "answered", "denied"] {
        at.tool_credential_for(sub);
    }
    let admin = at.tool_credential_for(ADA);
    assert_eq!(
        counts(&at, &admin),
        json!({ "read": 2, "elsewhere": 0, "unreadable": 0, "absent": 0, "asked": 1, "refused": 1 }),
        "Ada and `claimed` read; nobody elsewhere"
    );
}

#[test]
fn with_no_directory_nothing_is_asked_and_elsewhere_stays() {
    // Red now: `asked` and `refused` are not counted.
    let people = vec![
        ada_by_id(),
        elsewhere("far"),
        Person::new("plain")
            .email("plain@example.test")
            .groups_claim(None),
    ];
    let provider = Provider::start(&people);
    let graph = Graph::start(&provider.access_tokens());
    let key = GoogleKey::main();
    let google = Google::start(&key);
    let connection = connection_with(&provider, None);
    let at = Installation::connected(provider, &oidc_options(), &connection);
    let far = at.tool_credential_for("far");
    let plain = at.tool_credential_for("plain");
    assert!(graph.asked().is_empty(), "Graph saw nothing");
    assert!(google.asked().is_empty(), "Google saw nothing");
    assert_eq!(me_of(&at, &far).json()["groups_read"], "elsewhere");
    assert_eq!(me_of(&at, &plain).json()["groups_read"], "absent");
    let admin = at.tool_credential_for(ADA);
    assert_eq!(
        counts(&at, &admin),
        json!({ "read": 1, "elsewhere": 1, "unreadable": 0, "absent": 1, "asked": 0, "refused": 0 })
    );
    drop(at);
}

#[test]
fn a_company_without_a_key_signs_in_absent_and_works_with_people_and_platform_groups() {
    // Red now: `refused` is not counted.
    let people = vec![
        ada_by_id(),
        Person::new("ann")
            .email("ann@example.test")
            .groups_claim(None),
        Person::new("bob")
            .email("bob@example.test")
            .groups_claim(None),
    ];
    let provider = Provider::start(&people);
    let connection = connection_with(&provider, None);
    let at = Installation::connected(provider, &oidc_options(), &connection);
    let admin = at.tool_credential_for(ADA);
    let _own = register(&at, &admin, "own");
    let _crew = register(&at, &admin, "crewdb");
    let give = |resource: &str, body: Value| {
        let answer = post_as_tool(
            &at,
            &admin,
            &format!("/v1/resources/{resource}/grants"),
            &body,
        );
        assert_eq!(answer.status, 200, "{}", answer.describe());
    };
    give("own", json!({ "user": "ann", "access": "read" }));
    let made = post_as_tool(&at, &admin, "/v1/groups", &json!({ "name": "crew" }));
    assert_eq!(made.status, 201, "{}", made.describe());
    let added = post_as_tool(
        &at,
        &admin,
        "/v1/groups/crew/members",
        &json!({ "add": [{ "user": "bob" }] }),
    );
    assert_eq!(added.status, 200, "{}", added.describe());
    give(
        "crewdb",
        json!({ "group": "crew", "source": "platform", "access": "write" }),
    );
    let ann = at.tool_credential_for("ann");
    let bob = at.tool_credential_for("bob");
    for credential in [&ann, &bob] {
        assert_eq!(me_of(&at, credential).json()["groups_read"], "absent");
    }
    assert_eq!(your_access(&at, &ann, "own"), "read");
    assert_eq!(your_access(&at, &bob, "crewdb"), "write");
    assert_eq!(counts(&at, &admin)["refused"], 0);
}
