//! Groups of the platform on the platform's API, with the stand-in
//! (CONTRACT.md, "Groups of the platform: A Group of the platform" and "On
//! the platform's API"): a Group made, read, described and removed by a
//! Platform administrator; the listing every signed-in User gets, by name,
//! with nothing of the members; `name-taken`, `malformed` (the bounds of a
//! name and a description, an unknown member of a body), `not-found` and
//! `too-many` Groups; `401` without a sign-in and `403`
//! `not-an-administrator` before anything else for everyone else; `405`
//! with `allow` on each path; a name percent-encoded in a path; the four
//! records of the program's log, each only when something changed.
//!
//! Red now: the program has no `/v1/groups` (every test here fails on
//! that, but the `401`s).

use blackbox::admin::{self, logged};
use blackbox::admin_pages::assert_same_body;
use blackbox::api::{assert_recent_rfc3339, send};
use blackbox::dashboard::allowed;
use blackbox::groups::{
    MAX_DESCRIPTION, MAX_GROUPS, MAX_NAME, NamedBy, PATH, add_users, change_members,
    change_members_ok, create, create_ok, describe, fill, group_path, list, listed_names,
    member_keys, members_path, named_by, remove, remove_ok, remove_users, show, show_ok,
};
use blackbox::people::{administrator, bob, carol, dave, eve, second_administrator};
use blackbox::sharing::expected;
use blackbox::{Vm, assert_api_error};
use serde_json::{Value, json};

/// The records of this event so far.
fn records(vm: &Vm, event: &str) -> Vec<Value> {
    logged(vm, event)
}

/// A record of `event` for the Group `name` written after the act that
/// made it: waited for, the one record.
fn record_of(vm: &Vm, event: &str, name: &str) -> Value {
    vm.wait_for_record(&format!("a {event} record of {name:?}"), |r| {
        r["event"] == event && r["group"] == name
    })
}

#[test]
fn a_group_is_made_read_and_described_by_a_platform_administrator() {
    // Red now: POST /v1/groups is not a path of the program.
    let vm = admin::start();
    let made = create_ok(&vm, "sre", Some("Site reliability"));
    assert_eq!(made["name"], "sre", "{made}");
    assert_eq!(made["source"], "platform", "{made}");
    assert_eq!(made["description"], "Site reliability", "{made}");
    assert_eq!(made["created_by"], json!(administrator().id), "{made}");
    assert_recent_rfc3339(&made["created_at"], 300, "created_at");
    assert_eq!(made["members"], json!([]), "made with no member: {made}");
    assert_eq!(named_by(&made), NamedBy::nothing(), "{made}");
    assert_eq!(
        show_ok(&vm, "sre"),
        made,
        "GET answers the Group as it was made"
    );

    let changed = describe(&vm, &second_administrator(), "sre", "On call, every week");
    assert_eq!(changed.status, 200, "{}", changed.describe());
    let changed = changed.json();
    blackbox::groups::assert_group_members(&changed, "the Group described");
    assert_eq!(changed["description"], "On call, every week", "{changed}");
    for member in ["name", "created_by", "created_at", "members", "named_by"] {
        assert_eq!(
            changed[member], made[member],
            "describing changes the description alone: {member}"
        );
    }
    assert_eq!(show_ok(&vm, "sre"), changed);

    // A description is optional, and may hold a line end.
    let bare = create_ok(&vm, "ops", None);
    assert_eq!(bare["name"], "ops");
    assert_eq!(
        bare["description"], "",
        "a Group made without `description` has `\"description\": \"\"`"
    );
    let lines = create_ok(&vm, "dbas", Some("Databases\nand their backups"));
    assert_eq!(lines["description"], "Databases\nand their backups");
}

#[test]
fn the_listing_is_every_users_by_name_with_nothing_of_the_members() {
    // Red now: no /v1/groups.
    let vm = admin::start();
    assert_eq!(
        listed_names(&vm, &bob()),
        Vec::<String>::new(),
        "before any Group"
    );
    for name in ["sre", "Ops", "a b", "dbas"] {
        create_ok(&vm, name, Some("text"));
    }
    add_users(&vm, "sre", &["carol"]);
    // By name in byte order: `Ops` (0x4F) before `a b` (0x61).
    let want = ["Ops", "a b", "dbas", "sre"];
    for user in [
        bob(),
        carol(),
        dave().in_groups(&["staff"]),
        administrator(),
    ] {
        assert_eq!(listed_names(&vm, &user), want, "as {}", user.id);
    }
    let answer = list(&vm, &bob()).json();
    let sre = answer["groups"]
        .as_array()
        .and_then(|g| g.iter().find(|g| g["name"] == "sre"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        sre,
        json!({ "name": "sre", "description": "text", "source": "platform" }),
        "nothing of the members"
    );
}

#[test]
fn a_name_already_made_is_name_taken_and_names_are_compared_exactly() {
    // Red now: no /v1/groups.
    let vm = admin::start();
    create_ok(&vm, "sre", Some("first"));
    let again = create(&vm, &administrator(), "sre", Some("second"));
    assert_api_error(&again, 409, "name-taken");
    assert_eq!(
        show_ok(&vm, "sre")["description"],
        "first",
        "nothing changed"
    );
    for other in ["SRE", "sre ", " sre", "srе"] {
        let made = create_ok(&vm, other, None);
        assert_eq!(made["name"], other, "{other:?} is another name");
    }
    assert_eq!(listed_names(&vm, &bob()).len(), 5);
}

#[test]
fn what_is_not_well_formed_is_malformed_and_changes_nothing() {
    // Red now: no /v1/groups (404, not 400).
    let vm = admin::start();
    create_ok(&vm, "sre", Some("kept"));
    let longest = "n".repeat(MAX_NAME);
    let made = create_ok(&vm, &longest, Some(&"d".repeat(MAX_DESCRIPTION)));
    assert_eq!(made["name"], json!(longest), "256 bytes is a name");
    let made = create_ok(&vm, &"é".repeat(MAX_NAME / 2), None);
    assert_eq!(made["name"].as_str().map(str::len), Some(MAX_NAME));
    let before = listed_names(&vm, &bob());

    let cases: Vec<(String, Value)> = vec![
        ("an empty name".to_owned(), json!({ "name": "" })),
        (
            "a name of 257 bytes".to_owned(),
            json!({ "name": "n".repeat(MAX_NAME + 1) }),
        ),
        (
            "a name of 258 bytes in two-byte letters".to_owned(),
            json!({ "name": "é".repeat(MAX_NAME / 2 + 1) }),
        ),
        (
            "a name with a line end".to_owned(),
            json!({ "name": "s\nre" }),
        ),
        ("a name with a tab".to_owned(), json!({ "name": "s\tre" })),
        ("a name with DEL".to_owned(), json!({ "name": "s\u{7f}re" })),
        (
            "a name with C1 NEL".to_owned(),
            json!({ "name": "s\u{85}re" }),
        ),
        ("no name".to_owned(), json!({ "description": "x" })),
        ("a name that is a number".to_owned(), json!({ "name": 7 })),
        ("a name that is null".to_owned(), json!({ "name": null })),
        (
            "a description of 1,025 bytes".to_owned(),
            json!({ "name": "new", "description": "d".repeat(MAX_DESCRIPTION + 1) }),
        ),
        (
            "a description with a control character".to_owned(),
            json!({ "name": "new", "description": "a\u{1b}b" }),
        ),
        (
            "a description with a tab".to_owned(),
            json!({ "name": "new", "description": "a\tb" }),
        ),
        (
            "a description that is a number".to_owned(),
            json!({ "name": "new", "description": 1 }),
        ),
        (
            "a member the body does not have".to_owned(),
            json!({ "name": "new", "members": [] }),
        ),
        (
            "`source` in the body".to_owned(),
            json!({ "name": "new", "source": "platform" }),
        ),
    ];
    for (case, body) in &cases {
        let answer = vm.api_as(&administrator()).post(PATH, body);
        assert_api_error(&answer, 400, "malformed");
        assert_eq!(listed_names(&vm, &bob()), before, "{case}: nothing made");
    }
    for raw in ["not json", "[]", "{\"name\": \"new\"} x", ""] {
        let answer = send(&vm, Some(&administrator()), PATH, "POST", Some(raw));
        assert_api_error(&answer, 400, "malformed");
    }
    let describe_cases: Vec<(String, Value)> = vec![
        (
            "1,025 bytes".to_owned(),
            json!({ "description": "d".repeat(MAX_DESCRIPTION + 1) }),
        ),
        (
            "a control character".to_owned(),
            json!({ "description": "a\u{7}b" }),
        ),
        (
            "an unknown member".to_owned(),
            json!({ "description": "x", "name": "other" }),
        ),
        ("no description".to_owned(), json!({})),
    ];
    for (case, body) in &describe_cases {
        let answer = vm.api_as(&administrator()).post(&group_path("sre"), body);
        assert_api_error(&answer, 400, "malformed");
        assert_eq!(
            show_ok(&vm, "sre")["description"],
            "kept",
            "{case}: nothing changed"
        );
    }
    assert_eq!(
        records(&vm, "group-changed").len(),
        0,
        "no record of a refused change"
    );
}

#[test]
fn a_group_that_is_not_there_is_not_found() {
    // Red now: no /v1/groups.
    let vm = admin::start();
    create_ok(&vm, "sre", None);
    remove_ok(&vm, "sre");
    for name in ["nothing", "sre", "SRE"] {
        assert_api_error(&show(&vm, &administrator(), name), 404, "not-found");
        assert_api_error(
            &describe(&vm, &administrator(), name, "x"),
            404,
            "not-found",
        );
        assert_api_error(
            &change_members(
                &vm,
                &administrator(),
                name,
                &json!({ "add": [{ "user": "bob" }] }),
            ),
            404,
            "not-found",
        );
        assert_api_error(&remove(&vm, &administrator(), name), 404, "not-found");
    }
}

#[test]
fn more_than_a_thousand_groups_is_too_many() {
    // Red now: no /v1/groups. Makes 1,000 Groups, eight requests at a time.
    let vm = admin::start();
    fill(&vm, "g", 0, MAX_GROUPS, None);
    assert_eq!(listed_names(&vm, &bob()).len(), MAX_GROUPS);
    let answer = create(&vm, &administrator(), "one-more", None);
    assert_api_error(&answer, 409, "too-many");
    let error = answer.json()["error"].clone();
    assert!(
        error.get("entries").is_none(),
        "`too-many` for a Group too many has nothing more: {error}"
    );
    assert_eq!(listed_names(&vm, &bob()).len(), MAX_GROUPS, "nothing made");
    assert_api_error(&show(&vm, &administrator(), "one-more"), 404, "not-found");
    // One removed, one made: at the bound again.
    remove_ok(&vm, "g0000");
    create_ok(&vm, "one-more", None);
}

#[test]
fn without_a_sign_in_it_is_401_and_for_anyone_else_403_before_anything_else() {
    // Passes now for the 401s; the 403s are red (the paths are unknown).
    let vm = admin::start();
    create_ok(&vm, "sre", None);
    let every: Vec<(String, &str, Option<&str>)> = vec![
        (PATH.to_owned(), "GET", None),
        (PATH.to_owned(), "POST", Some(r#"{"name":"x"}"#)),
        (group_path("sre"), "GET", None),
        (group_path("sre"), "POST", Some(r#"{"description":"x"}"#)),
        (group_path("sre"), "DELETE", None),
        (
            members_path("sre"),
            "POST",
            Some(r#"{"add":[{"user":"eve"}]}"#),
        ),
    ];
    for (path, method, body) in &every {
        let answer = send(&vm, None, path, method, *body);
        assert_eq!(
            answer.status,
            401,
            "{method} {path} without a sign-in\n{}",
            answer.describe()
        );
    }
    // Everything but the listing is a Platform administrator's, and the
    // 403 comes before whether the Group is there, the body or the method
    // that is not taken.
    let mut first: Option<(String, Vec<u8>)> = None;
    for user in [
        eve(),
        dave().in_groups(&["staff", "sre", "Platform-Admins"]),
    ] {
        let mut cases: Vec<(String, &str, Option<&str>)> = vec![
            (PATH.to_owned(), "POST", Some(r#"{"name":"x"}"#)),
            (PATH.to_owned(), "POST", Some("not json")),
        ];
        for name in ["sre", "not-there"] {
            cases.extend([
                (group_path(name), "GET", None),
                (group_path(name), "POST", Some(r#"{"description":"x"}"#)),
                (group_path(name), "POST", Some("{}")),
                (group_path(name), "DELETE", None),
                (
                    members_path(name),
                    "POST",
                    Some(r#"{"add":[{"user":"eve"}]}"#),
                ),
                (members_path(name), "POST", Some("[]")),
                (members_path(name), "GET", None),
                (group_path(name), "PUT", Some("{}")),
            ]);
        }
        for (path, method, body) in &cases {
            let answer = send(&vm, Some(&user), path, method, *body);
            assert_api_error(&answer, 403, "not-an-administrator");
            assert_same_body(&mut first, &answer, &format!("{method} {path}"), &user.id);
        }
    }
    assert_eq!(listed_names(&vm, &bob()), ["sre"], "nothing changed");
    assert_eq!(show_ok(&vm, "sre")["members"], json!([]));
}

#[test]
fn another_method_is_405_with_allow_on_each_path() {
    // Red now: the paths are unknown (404).
    let vm = admin::start();
    create_ok(&vm, "sre", None);
    for (path, methods, allow) in [
        (
            PATH.to_owned(),
            &["DELETE", "PUT", "PATCH"][..],
            &["GET", "POST"][..],
        ),
        (
            group_path("sre"),
            &["PUT", "PATCH"][..],
            &["DELETE", "GET", "POST"][..],
        ),
        (
            members_path("sre"),
            &["GET", "DELETE", "PUT", "PATCH"][..],
            &["POST"][..],
        ),
    ] {
        for method in methods {
            let answer = send(&vm, Some(&administrator()), &path, method, None);
            assert_api_error(&answer, 405, "method-not-allowed");
            assert_eq!(
                allowed(&answer),
                allow,
                "{method} {path}\n{}",
                answer.describe()
            );
        }
    }
}

#[test]
fn a_name_in_a_path_is_percent_encoded() {
    // Red now: no /v1/groups.
    let vm = admin::start();
    for name in ["a b/c", "on-call?x=1", "100%", "é#"] {
        create_ok(&vm, name, None);
        let shown = show_ok(&vm, name);
        assert_eq!(
            shown["name"], name,
            "{name:?} read back by its encoded path"
        );
        let added = add_users(&vm, name, &["bob"]);
        assert_eq!(member_keys(&added), expected(&["user:bob"]), "{name:?}");
        let described = describe(&vm, &administrator(), name, "d");
        assert_eq!(described.status, 200, "{name:?}\n{}", described.describe());
        remove_ok(&vm, name);
    }
    // `a b` is not `a%20b`: the name `a%20b` is another Group.
    create_ok(&vm, "a b", None);
    assert_api_error(&show(&vm, &administrator(), "a%20b"), 404, "not-found");
}

#[test]
fn each_act_writes_its_record_and_only_when_something_changed() {
    // Red now: no /v1/groups, no records.
    let vm = admin::start();
    create_ok(&vm, "sre", Some("first"));
    let made = record_of(&vm, "group-created", "sre");
    assert_eq!(made["by"], json!(administrator().id), "{made}");

    describe(&vm, &administrator(), "sre", "second").expect_status(200);
    let changed = record_of(&vm, "group-changed", "sre");
    assert_eq!(changed["by"], json!(administrator().id), "{changed}");
    // The same description again changes nothing.
    describe(&vm, &administrator(), "sre", "second").expect_status(200);

    let added = add_users(&vm, "sre", &["bob", "carol"]);
    let record = record_of(&vm, "group-members-changed", "sre");
    assert_eq!(record["by"], json!(administrator().id), "{record}");
    assert_eq!(record["added"], added["added"], "{record}");
    assert_eq!(record["removed"], json!([]), "{record}");
    // Adding one that is there and removing one that is not change
    // nothing, and write nothing.
    let nothing = change_members_ok(
        &vm,
        "sre",
        &json!({ "add": [{ "user": "bob" }], "remove": [{ "user": "dave" }] }),
    );
    assert_eq!(nothing["added"], json!([]));
    assert_eq!(nothing["removed"], json!([]));
    let taken = remove_users(&vm, "sre", &["carol"]);
    vm.wait_for_record("the record of carol taken out", |r| {
        r["event"] == "group-members-changed" && r["removed"] != json!([])
    });
    assert_eq!(
        records(&vm, "group-members-changed")
            .last()
            .map(|r| r["removed"].clone()),
        Some(taken["removed"].clone())
    );

    let removed = remove_ok(&vm, "sre");
    let gone = record_of(&vm, "group-removed", "sre");
    assert_eq!(gone["by"], json!(administrator().id), "{gone}");
    assert_eq!(gone["named_by"], removed["named_by"], "{gone}");

    // A later act, so that records of the ones before are in the log.
    create_ok(&vm, "later", None);
    record_of(&vm, "group-created", "later");
    let counts: Vec<usize> = [
        "group-created",
        "group-changed",
        "group-members-changed",
        "group-removed",
    ]
    .iter()
    .map(|e| records(&vm, e).len())
    .collect();
    assert_eq!(
        counts,
        [2, 1, 2, 1],
        "one record an act that changed something, none otherwise"
    );
    // A refused act writes nothing either.
    assert_api_error(
        &create(&vm, &administrator(), "later", None),
        409,
        "name-taken",
    );
    assert_api_error(&create(&vm, &bob(), "x", None), 403, "not-an-administrator");
    create_ok(&vm, "last", None);
    record_of(&vm, "group-created", "last");
    assert_eq!(records(&vm, "group-created").len(), 3);
}
