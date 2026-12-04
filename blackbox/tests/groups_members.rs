//! The members of a Group of the platform, with the stand-in (CONTRACT.md,
//! "Groups of the platform: A Group of the platform", "On the platform's
//! API" and "A Group has a source"): added and taken out together, whole or
//! not at all, answered with `added` and `removed`; one that is there
//! added, or one that is not removed, changes nothing; the same person in
//! both is refused; `too-many` members; a change holds at once (the program
//! renews a session once a day here), also for the later operation of a
//! request already in flight; `through` names the Group with `"source":
//! "platform"`; `platform_groups` of `GET /v1/me` and of `vibe whoami
//! --json`; `your_access`.
//!
//! Red now: the program has no `/v1/groups`.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::admin;
use blackbox::administrators::{assert_error_entries, entry_named, keys};
use blackbox::api::assert_recent_rfc3339;
use blackbox::assert_api_error;
use blackbox::groups::{
    MAX_CHANGE, MAX_MEMBERS, add_users, change_members, change_members_ok, create_ok, grant_ok,
    member_keys, platform_groups_of, remove_users, show_ok,
};
use blackbox::holders::{platform_group, two_applications_world};
use blackbox::lost_answer::{host_call_of, who};
use blackbox::people::{administrator, bob, carol, dave, flyer};
use blackbox::scenario::{CONTACT, RESOURCE, Scenario, assert_refusal, assert_rows, op, sql_on};
use blackbox::sharing::expected;
use blackbox::tool::signed_in_as;
use serde_json::{Value, json};

const SRE: &str = "sre";

/// `n` user ids `m0000`, `m0001`, ... from `from`, as entries.
fn users(from: usize, n: usize) -> Vec<Value> {
    (from..from + n)
        .map(|i| json!({ "user": format!("m{i:04}") }))
        .collect()
}

/// [`two_applications_world`] with the Group of the platform [`SRE`]
/// holding `read` on [`RESOURCE`].
fn world() -> Scenario {
    let s = two_applications_world();
    create_ok(&s.vm, SRE, None);
    grant_ok(&s.vm, RESOURCE, SRE, "read");
    s
}

fn write() -> Value {
    sql_on(
        RESOURCE,
        "insert into notes (body) values ('platform-group') returning body",
    )
}

#[test]
fn members_are_added_and_taken_out_in_one_change_and_answered() {
    // Red now: no /v1/groups.
    let vm = admin::start();
    create_ok(&vm, SRE, None);
    let first = change_members_ok(
        &vm,
        SRE,
        &json!({ "add": [{ "user": "bob" }, { "email": "later@example.test" }, { "user": "carol" }] }),
    );
    assert_eq!(
        keys(&first["added"]),
        expected(&["user:bob", "email:later@example.test", "user:carol"]),
        "{first}"
    );
    assert_eq!(first["removed"], json!([]));
    assert_eq!(
        member_keys(&first),
        expected(&["user:bob", "email:later@example.test", "user:carol"]),
        "in the order added: {first}"
    );
    let members = &first["members"];
    for key in ["user:bob", "email:later@example.test", "user:carol"] {
        let member = entry_named(members, key);
        assert_eq!(member["added_by"], json!(administrator().id), "{member}");
        assert_recent_rfc3339(&member["added_at"], 300, key);
    }
    assert_eq!(
        entry_named(members, "email:later@example.test")["pending"],
        true,
        "with the stand-in an address stays pending"
    );
    let kept_bob = entry_named(members, "user:bob").clone();

    let second = change_members_ok(
        &vm,
        SRE,
        &json!({ "add": [{ "user": "dave" }], "remove": [{ "user": "bob" }, { "email": "later@example.test" }] }),
    );
    assert_eq!(keys(&second["added"]), expected(&["user:dave"]));
    assert_eq!(
        keys(&second["removed"]),
        expected(&["user:bob", "email:later@example.test"])
    );
    assert_eq!(second["removed"][0], kept_bob, "as it was kept");
    assert_eq!(member_keys(&second), expected(&["user:carol", "user:dave"]));
    assert_eq!(show_ok(&vm, SRE)["members"], second["members"]);
    // A Group may be left with no member.
    let empty = remove_users(&vm, SRE, &["carol", "dave"]);
    assert_eq!(empty["members"], json!([]));
}

#[test]
fn adding_one_that_is_there_and_removing_one_that_is_not_change_nothing() {
    // Red now: no /v1/groups.
    let vm = admin::start();
    create_ok(&vm, SRE, None);
    let first = add_users(&vm, SRE, &["bob", "carol"]);
    let again = change_members_ok(
        &vm,
        SRE,
        &json!({ "add": [{ "user": "bob" }], "remove": [{ "user": "dave" }, { "email": "x@example.test" }] }),
    );
    assert_eq!(again["added"], json!([]));
    assert_eq!(again["removed"], json!([]));
    assert_eq!(
        again["members"], first["members"],
        "a member added again keeps its place, its added_by and its added_at"
    );
}

#[test]
fn a_change_that_is_not_well_formed_is_malformed_and_changes_nothing() {
    // Red now: no /v1/groups (404, not 400).
    let vm = admin::start();
    create_ok(&vm, SRE, None);
    add_users(&vm, SRE, &["bob"]);
    let before = show_ok(&vm, SRE)["members"].clone();
    let cases: Vec<(&str, Value)> = vec![
        (
            "the same person in add and in remove",
            json!({ "add": [{ "user": "carol" }], "remove": [{ "user": "carol" }] }),
        ),
        (
            "the same address in both",
            json!({ "add": [{ "email": "a@example.test" }], "remove": [{ "email": "a@example.test" }] }),
        ),
        (
            "a Group as a member",
            json!({ "add": [{ "group": "ops" }] }),
        ),
        (
            "a Group of the platform as a member",
            json!({ "add": [{ "group": SRE, "source": "platform" }] }),
        ),
        ("everyone", json!({ "add": [{ "everyone": true }] })),
        ("an entry that names nothing", json!({ "add": [{}] })),
        (
            "an entry that names two people",
            json!({ "add": [{ "user": "carol", "email": "c@example.test" }] }),
        ),
        ("neither add nor remove", json!({})),
        ("none in all", json!({ "add": [], "remove": [] })),
        ("101 entries", json!({ "add": users(0, MAX_CHANGE + 1) })),
        (
            "101 entries in add and remove together",
            json!({ "add": users(0, 60), "remove": users(100, 41) }),
        ),
        (
            "a valid entry beside one that is not",
            json!({ "add": [{ "user": "carol" }, { "user": "" }] }),
        ),
        (
            "an unknown member of the body",
            json!({ "add": [{ "user": "carol" }], "members": [] }),
        ),
        (
            "an unknown member of an entry",
            json!({ "add": [{ "user": "carol", "note": "x" }] }),
        ),
        (
            "`pending` in an entry",
            json!({ "add": [{ "email": "p@example.test", "pending": true }] }),
        ),
        (
            "a user id of 257 bytes",
            json!({ "add": [{ "user": "u".repeat(257) }] }),
        ),
        (
            "a user id with a control character",
            json!({ "add": [{ "user": "ca\u{7}rol" }] }),
        ),
        (
            "an address that is not one",
            json!({ "add": [{ "email": "nobody.example.test" }] }),
        ),
        (
            "add that is not a list",
            json!({ "add": { "user": "carol" } }),
        ),
    ];
    for (case, body) in &cases {
        assert_api_error(
            &change_members(&vm, &administrator(), SRE, body),
            400,
            "malformed",
        );
        assert_eq!(
            show_ok(&vm, SRE)["members"],
            before,
            "{case}: nothing changed"
        );
    }
}

#[test]
fn more_than_a_thousand_members_pending_addresses_counted_is_too_many() {
    // Red now: no /v1/groups. Ten changes of 100 members.
    let vm = admin::start();
    create_ok(&vm, SRE, None);
    for from in (0..MAX_MEMBERS - MAX_CHANGE).step_by(MAX_CHANGE) {
        change_members_ok(&vm, SRE, &json!({ "add": users(from, MAX_CHANGE) }));
    }
    let mut last = users(MAX_MEMBERS - MAX_CHANGE, MAX_CHANGE - 1);
    last.push(json!({ "email": "pending@example.test" }));
    change_members_ok(&vm, SRE, &json!({ "add": last }));
    let before = show_ok(&vm, SRE)["members"].clone();
    assert_eq!(before.as_array().map(Vec::len), Some(MAX_MEMBERS));
    let answer = change_members(
        &vm,
        &administrator(),
        SRE,
        &json!({ "add": [{ "user": "m0000" }, { "user": "one-more" }] }),
    );
    assert_api_error(&answer, 409, "too-many");
    assert_error_entries(&answer, &["user:one-more"], "what would have been added");
    assert_eq!(show_ok(&vm, SRE)["members"], before, "nothing changed");
    // One out and one in at the bound: taken.
    let taken = change_members_ok(
        &vm,
        SRE,
        &json!({ "add": [{ "user": "one-more" }], "remove": [{ "email": "pending@example.test" }] }),
    );
    assert_eq!(taken["members"].as_array().map(Vec::len), Some(MAX_MEMBERS));
}

#[test]
fn a_member_added_or_taken_out_holds_from_the_next_request_with_no_renewal() {
    // Red now: no Groups of the platform.
    let s = world();
    let bob = bob().in_groups(&["staff"]);
    let (_, before) = s.one(&bob, "viewer", &op("query", &who()));
    assert_refusal(
        &before,
        "no-grant",
        &json!({ "resource": RESOURCE, "user": "bob", "needed": "read", "held": null, "through": null, "contact": CONTACT }),
        "before bob is a member",
    );
    add_users(&s.vm, SRE, &["bob"]);
    let (response, allowed) = s.one(&bob, "viewer", &op("query", &who()));
    assert_rows(
        &allowed,
        &["who"],
        &json!([[s.db.reader.role]]),
        "the next request after bob is added",
    );
    assert_eq!(
        s.entry_of(&response)["through"],
        platform_group(SRE),
        "the Operation log says the Group of the platform decided"
    );
    remove_users(&s.vm, SRE, &["bob"]);
    let (_, after) = s.one(&bob, "viewer", &op("query", &who()));
    assert_refusal(
        &after,
        "no-grant",
        &json!({ "resource": RESOURCE, "user": "bob", "needed": "read", "held": null, "through": null, "contact": CONTACT }),
        "the next request after bob is taken out",
    );
}

#[test]
fn through_names_the_group_with_its_source_in_the_refusal_and_the_log() {
    // Red now: no Groups of the platform.
    let s = world();
    add_users(&s.vm, SRE, &["carol"]);
    let carol = carol();
    let (response, refused) = s.one(&carol, "board", &op("execute", &write()));
    assert_refusal(
        &refused,
        "no-grant",
        &json!({ "resource": RESOURCE, "user": "carol", "needed": "write", "held": "read", "through": platform_group(SRE), "contact": CONTACT }),
        "a write by a member of a Group of the platform that gives `read`",
    );
    assert_eq!(s.entry_of(&response)["through"], platform_group(SRE));
}

#[test]
fn a_later_operation_of_a_request_in_flight_is_refused_once_the_member_is_out() {
    // Red now: no Groups of the platform.
    let s = world();
    add_users(&s.vm, SRE, &["flyer"]);
    let flyer = flyer();
    let body = json!({
        "calls": [op("query", &who()), op("query", &who())],
        "pauseMs": 4000,
    });
    let (answers, out_at, answered_at) = thread::scope(|scope| {
        let sending = scope.spawn(|| {
            let (_, answers) = s.run_within(&flyer, "viewer", &body, Duration::from_secs(40));
            (answers, Instant::now())
        });
        assert!(
            host_call_of(&s.vm, "flyer").is_some(),
            "the harness's own check: the first call was made"
        );
        remove_users(&s.vm, SRE, &["flyer"]);
        let out_at = Instant::now();
        let (answers, answered_at) = sending.join().unwrap();
        (answers, out_at, answered_at)
    });
    assert!(answered_at > out_at);
    assert_rows(
        &answers[0],
        &["who"],
        &json!([[s.db.reader.role]]),
        "the operation made while flyer was a member",
    );
    assert_refusal(
        &answers[1],
        "no-grant",
        &json!({ "resource": RESOURCE, "user": "flyer", "needed": "read", "held": null, "through": null, "contact": CONTACT }),
        "the later operation of the same request",
    );
}

#[test]
fn me_and_whoami_say_the_groups_of_the_platform_by_name_beside_the_directorys() {
    // Red now: no `platform_groups`.
    let s = world();
    let vm = &s.vm;
    create_ok(vm, "ops", None);
    create_ok(vm, "dbas", None);
    let dave = dave().in_groups(&["staff"]);
    let machine = signed_in_as(vm, &dave);
    assert_eq!(platform_groups_of(vm, &dave), Vec::<String>::new());
    add_users(vm, SRE, &["dave"]);
    add_users(vm, "ops", &["dave"]);
    add_users(vm, "dbas", &["bob"]);
    assert_eq!(
        platform_groups_of(vm, &dave),
        ["ops", "sre"],
        "by name, the Groups dave is a member of now"
    );
    let me = vm.api_as(&dave).me().json();
    assert_eq!(
        me["groups"],
        json!(["staff"]),
        "`groups` stays the directory's: {me}"
    );
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(who["platform_groups"], json!(["ops", "sre"]), "{who}");
    remove_users(vm, "ops", &["dave"]);
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(
        who["platform_groups"],
        json!(["sre"]),
        "at once, with no sign-in again: {who}"
    );
    assert_eq!(platform_groups_of(vm, &dave), ["sre"]);
}

#[test]
fn your_access_counts_the_groups_of_the_platform_at_once() {
    // Red now: no Groups of the platform.
    let s = world();
    let bob = bob();
    let access = || {
        let answer = s.vm.api_as(&bob).get_resource(RESOURCE);
        answer.expect_status(200);
        answer.json()["your_access"].clone()
    };
    assert_eq!(access(), json!(null));
    add_users(&s.vm, SRE, &["bob"]);
    assert_eq!(access(), json!("read"));
    let listed = s.vm.api_as(&bob).list_resources().json();
    let mine = listed["resources"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["name"] == RESOURCE))
        .map(|r| r["your_access"].clone());
    assert_eq!(mine, Some(json!("read")), "{listed}");
    remove_users(&s.vm, SRE, &["bob"]);
    assert_eq!(access(), json!(null));
}
