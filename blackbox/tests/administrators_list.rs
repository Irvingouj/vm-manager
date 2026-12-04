//! The administrators' list on the platform's API, with the stand-in
//! sign-in (CONTRACT.md, "The administrators' list, and Group information
//! that is missing: The list" and "On the platform's API"): `GET` and `POST
//! /v1/administrators`; a person on the list by id, in no Group, is a
//! Platform administrator, and so are the members of a Group on it; an
//! address nobody signed in with is kept pending; adding what is there and
//! removing what is not change nothing; `added` and `removed`; the `400`
//! `malformed` the chapter names; `last-administrator` and `too-many` with
//! `error.entries`; an administrator who takes themselves off is refused
//! from the next request; the `administrators-changed` record; `401` and
//! `403` for everyone else, on both methods; another method is `405` with
//! `allow`.
//!
//! Red now: the program has no `/v1/administrators` (every test here but
//! the refusal of someone not signed in fails on that).

use blackbox::admin::{self, logged};
use blackbox::admin_pages::assert_same_body;
use blackbox::administrators::{
    Entry, MAX_ENTRIES, PATH, assert_error_entries, assert_list_members, change, change_body,
    change_ok, entry_named, get, is_administrator, keys, list_of,
};
use blackbox::api::{assert_recent_rfc3339, send};
use blackbox::dashboard::allowed;
use blackbox::people::{administrator, bob, carol, dave, eve, second_administrator};
use blackbox::sharing::expected;
use blackbox::{Vm, assert_api_error};
use serde_json::{Value, json};

/// The `administrators-changed` records so far.
fn changes(vm: &Vm) -> Vec<Value> {
    logged(vm, "administrators-changed")
}

/// `n` Groups `g000`, `g001`, ... as entries.
fn groups(n: usize) -> Vec<Entry> {
    (0..n).map(|i| Entry::group(&format!("g{i:03}"))).collect()
}

#[test]
fn the_list_is_empty_until_its_first_entry() {
    // Red now: GET /v1/administrators is not a path of the program.
    let vm = admin::start();
    let answer = get(&vm, &administrator());
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(answer.json(), json!({ "administrators": [] }));
}

#[test]
fn a_user_a_group_and_an_address_are_added_and_answered_in_the_order_added() {
    // Red now: no list.
    let vm = admin::start();
    let first = change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::group("ops"), Entry::user("bob")], &[]),
    );
    assert_eq!(
        keys(&first["added"]),
        expected(&["group:ops", "user:bob"]),
        "{first}"
    );
    assert_eq!(keys(&first["removed"]), Vec::<String>::new(), "{first}");
    let second = change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::email("new.person@example.test")], &[]),
    );
    assert_eq!(
        keys(&second["added"]),
        expected(&["email:new.person@example.test"]),
        "an address nobody signed in with is kept pending: {second}"
    );
    let list = &second["administrators"];
    assert_eq!(
        keys(list),
        expected(&["group:ops", "user:bob", "email:new.person@example.test"]),
        "in the order added: {second}"
    );
    for key in ["group:ops", "user:bob", "email:new.person@example.test"] {
        let entry = entry_named(list, key);
        assert_eq!(
            entry["added_by"],
            json!(administrator().id),
            "{key}: {entry}"
        );
        assert_recent_rfc3339(&entry["added_at"], 300, key);
    }
    let bob = entry_named(list, "user:bob");
    assert_eq!(
        (&bob["name"], &bob["email"]),
        (&Value::Null, &Value::Null),
        "with the stand-in a person's name and address are null: {bob}"
    );
    assert_eq!(
        entry_named(list, "email:new.person@example.test")["pending"],
        true
    );
    assert_eq!(
        list_of(&vm, &administrator()),
        *list,
        "GET answers the list as the change left it"
    );
}

#[test]
fn a_person_on_the_list_by_id_and_in_no_group_is_a_platform_administrator() {
    // Red now: no list; bob is no administrator.
    let vm = admin::start();
    assert!(!is_administrator(&vm, &bob()), "the harness's own check");
    assert_api_error(&get(&vm, &bob()), 403, "not-an-administrator");
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user(&bob().id)], &[]),
    );
    assert!(is_administrator(&vm, &bob()), "GET /v1/me says so");
    assert_eq!(get(&vm, &bob()).status, 200);
    let applications = vm.api_as(&bob()).get(admin::LIST);
    assert_eq!(
        applications.status,
        200,
        "an administrators' request\n{}",
        applications.describe()
    );
    // At once for a tool credential too, made before the change.
    let (credential, _) = vm.api_as(&carol()).tool_credential();
    let me = || {
        blackbox::tool::bearer(&vm, "/v1/me", &credential)
            .send()
            .json()["platform_administrator"]
            .clone()
    };
    assert_eq!(me(), false);
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user(&carol().id)], &[]),
    );
    assert_eq!(me(), true, "from the next request, with no new sign-in");
}

#[test]
fn a_group_on_the_list_makes_its_members_platform_administrators() {
    // Red now: no list.
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::group("ops")], &[]),
    );
    assert!(is_administrator(&vm, &carol().in_groups(&["staff", "ops"])));
    assert_eq!(get(&vm, &carol().in_groups(&["ops"])).status, 200);
    for (who, groups) in [("no Group", &[][..]), ("another", &["Ops"][..])] {
        let carol = carol().in_groups(groups);
        assert!(!is_administrator(&vm, &carol), "{who}");
        assert_api_error(&get(&vm, &carol), 403, "not-an-administrator");
    }
}

#[test]
fn someone_neither_on_the_list_nor_in_a_group_on_it_is_not_an_administrator() {
    // Red now: no list (and so not the reason after a change).
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob"), Entry::group("ops")], &[]),
    );
    let dave = dave().in_groups(&["staff"]);
    assert!(!is_administrator(&vm, &dave));
    assert_api_error(&get(&vm, &dave), 403, "not-an-administrator");
    assert_api_error(
        &change(&vm, &dave, &change_body(&[Entry::user(&dave.id)], &[])),
        403,
        "not-an-administrator",
    );
    assert_eq!(
        keys(&list_of(&vm, &administrator())),
        expected(&["user:bob", "group:ops"]),
        "a refused change changes nothing"
    );
}

#[test]
fn adding_one_that_is_there_and_removing_one_that_is_not_change_nothing() {
    // Red now: no list.
    let vm = admin::start();
    let first = change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob"), Entry::group("ops")], &[]),
    );
    vm.wait_for_record("the first administrators-changed", |r| {
        r["event"] == "administrators-changed"
    });
    let again = change_ok(
        &vm,
        &second_administrator(),
        &change_body(&[Entry::user("bob")], &[Entry::group("not-there")]),
    );
    assert_eq!(keys(&again["added"]), Vec::<String>::new(), "{again}");
    assert_eq!(keys(&again["removed"]), Vec::<String>::new(), "{again}");
    assert_eq!(
        again["administrators"], first["administrators"],
        "an entry added again keeps its place, its added_by and its added_at"
    );
    // A change after it, so that a record of the one before would be in
    // the log by now.
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::group("later")], &[]),
    );
    vm.wait_for_record("the later administrators-changed", |r| {
        r["event"] == "administrators-changed" && keys(&r["added"]) == expected(&["group:later"])
    });
    assert_eq!(
        changes(&vm).len(),
        2,
        "no record for a change that changed nothing: {:?}",
        changes(&vm)
    );
}

#[test]
fn removing_answers_the_entry_as_it_was_kept() {
    // Red now: no list.
    let vm = admin::start();
    let added = change_ok(
        &vm,
        &administrator(),
        &change_body(
            &[
                Entry::user("bob"),
                Entry::group("ops"),
                Entry::email("later@example.test"),
            ],
            &[],
        ),
    );
    let kept_bob = entry_named(&added["administrators"], "user:bob").clone();
    let kept_address = entry_named(&added["administrators"], "email:later@example.test").clone();
    let removed = change_ok(
        &vm,
        &second_administrator(),
        &change_body(
            &[],
            &[Entry::user("bob"), Entry::email("later@example.test")],
        ),
    );
    assert_eq!(
        keys(&removed["removed"]),
        expected(&["user:bob", "email:later@example.test"]),
        "in the order of the list: {removed}"
    );
    assert_eq!(removed["removed"][0], kept_bob, "as it was kept");
    assert_eq!(
        removed["removed"][1], kept_address,
        "an address in `remove` takes the pending entry of that address"
    );
    assert_eq!(keys(&removed["administrators"]), expected(&["group:ops"]));
    assert_eq!(keys(&removed["added"]), Vec::<String>::new());
}

#[test]
fn a_change_that_is_not_well_formed_is_malformed_and_changes_nothing() {
    // Red now: no path (it is 404, not 400).
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob")], &[]),
    );
    let before = list_of(&vm, &administrator());
    let long = "x".repeat(257);
    let mut cases: Vec<(String, Value)> = vec![
        (
            "the same entry in add and in remove".to_owned(),
            json!({ "add": [{ "group": "ops" }], "remove": [{ "group": "ops" }] }),
        ),
        (
            "the same address in add and in remove".to_owned(),
            json!({ "add": [{ "email": "a@example.test" }], "remove": [{ "email": "a@example.test" }] }),
        ),
        (
            "an entry that names two things".to_owned(),
            json!({ "add": [{ "user": "carol", "group": "ops" }] }),
        ),
        (
            "an entry that names nothing".to_owned(),
            json!({ "add": [{}] }),
        ),
        (
            "everyone".to_owned(),
            json!({ "add": [{ "everyone": true }] }),
        ),
        ("no add and no remove".to_owned(), json!({})),
        ("an empty add".to_owned(), json!({ "add": [] })),
        (
            "no entry in all".to_owned(),
            json!({ "add": [], "remove": [] }),
        ),
        (
            "101 entries in add".to_owned(),
            change_body(&groups(MAX_ENTRIES + 1), &[]),
        ),
        (
            "101 entries in add and remove together".to_owned(),
            change_body(
                &groups(60),
                &(0..41)
                    .map(|i| Entry::group(&format!("r{i:03}")))
                    .collect::<Vec<_>>(),
            ),
        ),
        (
            "a member the request does not have".to_owned(),
            json!({ "add": [{ "user": "carol" }], "everyone": true }),
        ),
        (
            "a member an entry does not have".to_owned(),
            json!({ "add": [{ "user": "carol", "note": "x" }] }),
        ),
        (
            "`pending` in an entry of a change".to_owned(),
            json!({ "add": [{ "email": "p@example.test", "pending": true }] }),
        ),
        (
            "add that is not a list".to_owned(),
            json!({ "add": { "user": "carol" } }),
        ),
        (
            "a user id that is a number".to_owned(),
            json!({ "add": [{ "user": 7 }] }),
        ),
    ];
    for (kind, bad) in [
        ("user", String::new()),
        ("user", long.clone()),
        ("user", "ca\u{7}rol".to_owned()),
        ("group", String::new()),
        ("group", long),
        ("group", "o\nps".to_owned()),
        ("email", String::new()),
        ("email", "nobody.example.test".to_owned()),
        ("email", "a@b@example.test".to_owned()),
        ("email", "@example.test".to_owned()),
        ("email", "nobody@".to_owned()),
        ("email", format!("{}@example.test", "a".repeat(250))),
        ("email", "no\u{1b}body@example.test".to_owned()),
    ] {
        let mut entry = serde_json::Map::new();
        entry.insert(kind.to_owned(), json!(bad));
        cases.push((
            format!("a {kind} of {} bytes: {bad:?}", bad.len()),
            json!({ "add": [Value::Object(entry)] }),
        ));
    }
    for (case, body) in &cases {
        assert_api_error(&change(&vm, &administrator(), body), 400, "malformed");
        assert_eq!(
            list_of(&vm, &administrator()),
            before,
            "{case}: nothing changed"
        );
    }
    for raw in ["not json", "[]", "{\"add\": [{\"user\": \"carol\"}]} x"] {
        let answer = send(&vm, Some(&administrator()), PATH, "POST", Some(raw));
        assert_api_error(&answer, 400, "malformed");
    }
    assert_eq!(
        changes(&vm).len(),
        1,
        "only the first change was made: {:?}",
        changes(&vm)
    );
}

#[test]
fn a_change_that_would_leave_the_list_empty_is_last_administrator() {
    // Red now: no list.
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob")], &[]),
    );
    let before = list_of(&vm, &administrator());
    for (case, body) in [
        ("the one entry", change_body(&[], &[Entry::user("bob")])),
        (
            "the one entry and one that is not there",
            change_body(&[], &[Entry::group("not-there"), Entry::user("bob")]),
        ),
    ] {
        let answer = change(&vm, &administrator(), &body);
        assert_api_error(&answer, 409, "last-administrator");
        assert_error_entries(&answer, &["user:bob"], case);
        assert_eq!(list_of(&vm, &administrator()), before, "{case}");
    }
    // Removed and added at once: an entry is left, so it is taken.
    let swapped = change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::group("ops")], &[Entry::user("bob")]),
    );
    assert_eq!(keys(&swapped["administrators"]), expected(&["group:ops"]));
}

#[test]
fn more_than_a_hundred_after_the_whole_change_is_too_many() {
    // Red now: no list.
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&groups(MAX_ENTRIES), &[]),
    );
    let before = list_of(&vm, &administrator());
    assert_eq!(before.as_array().map(Vec::len), Some(MAX_ENTRIES));
    let answer = change(
        &vm,
        &administrator(),
        &change_body(&[Entry::group("g000"), Entry::group("one-more")], &[]),
    );
    assert_api_error(&answer, 409, "too-many");
    assert_error_entries(
        &answer,
        &["group:one-more"],
        "only what the change would have added",
    );
    assert_eq!(list_of(&vm, &administrator()), before, "nothing changed");
    // One removed and one added at the bound: 100 after, taken.
    let taken = change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::group("one-more")], &[Entry::group("g000")]),
    );
    assert_eq!(
        taken["administrators"].as_array().map(Vec::len),
        Some(MAX_ENTRIES)
    );
}

#[test]
fn an_administrator_takes_themselves_off_and_is_refused_from_the_next_request() {
    // Red now: no list.
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob"), Entry::group("ops")], &[]),
    );
    let off = change_ok(&vm, &bob(), &change_body(&[], &[Entry::user("bob")]));
    assert_eq!(keys(&off["removed"]), expected(&["user:bob"]));
    assert_api_error(&get(&vm, &bob()), 403, "not-an-administrator");
    assert!(!is_administrator(&vm, &bob()));
}

#[test]
fn a_change_writes_administrators_changed_with_the_entries_as_kept() {
    // Red now: no list, no record.
    let vm = admin::start();
    let added = change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob"), Entry::email("p@example.test")], &[]),
    );
    let record = vm.wait_for_record("an administrators-changed record", |r| {
        r["event"] == "administrators-changed"
    });
    assert_eq!(record["by"], json!(administrator().id), "{record}");
    assert_eq!(record["added"], added["added"], "{record}");
    assert_eq!(record["removed"], json!([]), "{record}");
    assert_list_members(&record["added"], "the record's added");
    let removed = change_ok(
        &vm,
        &administrator(),
        &change_body(&[], &[Entry::user("bob")]),
    );
    let record = vm.wait_for_record("the record of the removal", |r| {
        r["event"] == "administrators-changed" && r["removed"] != json!([])
    });
    assert_eq!(record["removed"], removed["removed"], "{record}");
    assert_eq!(record["added"], json!([]), "{record}");
}

#[test]
fn someone_not_signed_in_is_401_and_anyone_else_403_the_same_on_both_methods() {
    // Passes now for the 401; the 403s are red (the path is unknown).
    let vm = admin::start();
    for method in ["GET", "POST"] {
        let answer = send(&vm, None, PATH, method, Some("{}"));
        assert_eq!(answer.status, 401, "{method}\n{}", answer.describe());
    }
    let mut first: Option<(String, Vec<u8>)> = None;
    for user in [eve(), dave().in_groups(&["staff", "Platform-Admins"])] {
        for (method, body) in [
            ("GET", None),
            ("POST", Some(r#"{"add":[{"user":"eve"}]}"#)),
            ("POST", Some("not json")),
            ("POST", Some("{}")),
            ("DELETE", None),
            ("PUT", Some("{}")),
        ] {
            let answer = send(&vm, Some(&user), PATH, method, body);
            assert_api_error(&answer, 403, "not-an-administrator");
            assert_same_body(&mut first, &answer, &format!("{method} {body:?}"), &user.id);
        }
    }
    assert_eq!(list_of(&vm, &administrator()), json!([]), "nothing changed");
}

#[test]
fn another_method_is_405_with_allow() {
    // Red now: the path is unknown (404).
    let vm = admin::start();
    for method in ["DELETE", "PUT", "PATCH"] {
        let answer = send(&vm, Some(&administrator()), PATH, method, None);
        assert_api_error(&answer, 405, "method-not-allowed");
        assert_eq!(
            allowed(&answer),
            ["GET", "POST"],
            "{method}\n{}",
            answer.describe()
        );
    }
}
