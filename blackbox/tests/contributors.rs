//! The Contributors of an Application (CONTRACT.md, "Contributors and
//! sharing: The two lists", "On the platform's API"), with the stand-in
//! sign-in: a Contributor adds and removes Contributors, people or Groups;
//! a Contributor by a Group deploys, goes back and reads logs; the last
//! Contributor cannot be removed; a Contributor may remove themselves while
//! one is left; at most 100.
//!
//! Acceptance criterion: "A Contributor adds and removes Contributors,
//! people or Groups; the last Contributor cannot be removed."

use blackbox::api::{marked_bundle, version_body};
use blackbox::logs::{from_to, go_back, page};
use blackbox::people::{administrator, alice, bob, carol, dave, oscar};
use blackbox::scenario::{ADMINISTRATORS, vm};
use blackbox::sharing::{
    BOARD, MAX_CONTRIBUTORS, MAX_ENTRIES_A_REQUEST, add, add_remove, as_read,
    assert_application_members, assert_entry, assert_error_entries, contributors_ok, entry_named,
    expected, group, keys, remove, user, with_board,
};
use blackbox::{User, Vm, assert_api_error};
use serde_json::{Value, json};

const APP: &str = BOARD;

fn read(vm: &Vm, reader: &User) -> Value {
    let application = vm.api_as(reader).application(APP);
    assert_application_members(&application, &format!("{APP} as {:?} reads it", reader.id));
    application
}

#[test]
fn the_creator_is_the_first_contributor_with_who_added_them_and_when() {
    let vm = vm();
    let created = vm
        .api_as(&alice().in_groups(&["staff"]))
        .create_application(APP);
    created.expect_status(201);
    let application = created.json();
    assert_eq!(
        keys(&application["contributors"]),
        expected(&["user:alice"])
    );
    assert_entry(
        entry_named(&application["contributors"], "user:alice"),
        "alice",
        None,
        None,
        "the creator, with the stand-in (no name, no email)",
    );
    assert_application_members(&application, "the answer to POST /v1/applications");
    assert_eq!(
        entry_named(&application["contributors"], "user:alice")["added_at"],
        application["created_at"],
        "the creator's entry was added when the Application was created, in {application}"
    );
    assert_eq!(application["contributor"], true);
    assert_eq!(
        read(&vm, &alice().in_groups(&["staff"]))["contributors"],
        application["contributors"],
        "the creator's entry is answered the same when read"
    );
}

#[test]
fn a_contributor_adds_people_and_groups_in_the_order_added_with_who_and_when() {
    let vm = with_board();
    let after = contributors_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[user("bob"), group("finance")]),
    );
    assert_eq!(
        keys(&after["contributors"]),
        expected(&["user:alice", "user:bob", "group:finance"])
    );
    let carols = vm.api_as(&carol().in_groups(&["finance"]));
    let after = contributors_ok(&carols, &vm, APP, &add(&[group("ops"), user("dave")]));
    let list = &after["contributors"];
    assert_eq!(
        keys(list),
        expected(&[
            "user:alice",
            "user:bob",
            "group:finance",
            "group:ops",
            "user:dave"
        ])
    );
    assert_entry(entry_named(list, "user:bob"), "alice", None, None, "bob");
    assert_entry(
        entry_named(list, "group:finance"),
        "alice",
        None,
        None,
        "finance",
    );
    assert_entry(
        entry_named(list, "group:ops"),
        "carol",
        None,
        None,
        "ops, added by carol, a Contributor through finance",
    );
    assert_entry(entry_named(list, "user:dave"), "carol", None, None, "dave");
    assert_eq!(
        as_read(&after),
        read(&vm, &carol().in_groups(&["finance"])),
        "the answer is the Application as it is after"
    );
    // Added again, by someone else: each keeps its place, `added_by` and
    // `added_at`.
    let again = contributors_ok(&carols, &vm, APP, &add(&[user("bob"), user("alice")]));
    assert_eq!(again["contributors"], after["contributors"]);
    // Each of them is a Contributor now.
    for each in [
        bob(),
        carol().in_groups(&["finance"]),
        oscar().in_groups(&["ops"]),
        dave(),
    ] {
        assert_eq!(
            read(&vm, &each)["contributor"],
            true,
            "{:?} is a Contributor",
            each.id
        );
    }
}

#[test]
fn a_contributor_removes_people_and_groups_and_they_can_no_longer_deploy() {
    let vm = with_board();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    contributors_ok(&api, &vm, APP, &add(&[user("bob"), group("finance")]));
    vm.api_as(&bob())
        .send_bundle_verified(APP, &marked_bundle("by-bob"))
        .expect_status(201);
    vm.api_as(&carol().in_groups(&["finance"]))
        .send_bundle_verified(APP, &marked_bundle("by-carol"))
        .expect_status(201);
    let after = contributors_ok(&vm.api_as(&bob()), &vm, APP, &remove(&[group("finance")]));
    assert_eq!(
        keys(&after["contributors"]),
        expected(&["user:alice", "user:bob"])
    );
    assert_api_error(
        &vm.api_as(&carol().in_groups(&["finance"]))
            .send_version_raw(
                APP,
                &blackbox::api::version_body(&marked_bundle("by-carol-again")),
            ),
        403,
        "not-a-contributor",
    );
    contributors_ok(&api, &vm, APP, &remove(&[user("bob")]));
    assert_api_error(
        &vm.api_as(&bob()).send_version_raw(
            APP,
            &blackbox::api::version_body(&marked_bundle("by-bob-again")),
        ),
        403,
        "not-a-contributor",
    );
    assert_api_error(
        &vm.api_as(&bob())
            .change_contributors(APP, &add(&[user("bob")])),
        403,
        "not-a-contributor",
    );
}

#[test]
fn a_contributor_by_a_group_deploys_goes_back_and_reads_logs() {
    let vm = with_board();
    contributors_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[group("finance")]),
    );
    let carols = vm.api_as(&carol().in_groups(&["finance"]));
    let sent = carols.send_bundle_verified(APP, &marked_bundle("carols"));
    sent.expect_status(201);
    assert_eq!(sent.json()["number"], 2, "{}", sent.describe());
    assert_eq!(sent.json()["created_by"], "carol");
    let served = vm.get_as(&carol().in_groups(&["finance"]), APP, "/");
    assert_eq!(served.status, 200, "{}", served.describe());
    let gone_back = go_back(&carols, APP, &from_to(2, None));
    gone_back.expect_status(200);
    assert_eq!(
        gone_back.json()["serving_version"],
        1,
        "{}",
        gone_back.describe()
    );
    let opened = vm.get_as(&carol().in_groups(&["finance"]), APP, "/hello");
    assert_eq!(opened.status, 200, "{}", opened.describe());
    let entry = blackbox::logs::wait_for_entry(&carols, APP, &opened.request_id()).0;
    assert_eq!(entry["user"], "carol", "{entry}");
    let logs = page(&carols, APP, "?limit=10");
    assert!(!logs.entries.is_empty(), "carol reads the logs");
    carols.versions(APP);
    // Someone it is shared with, who is no Contributor, does none of it.
    let bobs = vm.api_as(&bob());
    blackbox::sharing::share_ok(&carols, &vm, APP, &add(&[user("bob")]));
    assert_api_error(
        &bobs.send_version_raw(APP, &blackbox::api::version_body(&marked_bundle("bobs"))),
        403,
        "not-a-contributor",
    );
    assert_api_error(
        &go_back(&bobs, APP, &from_to(1, None)),
        403,
        "not-a-contributor",
    );
    assert_api_error(
        &blackbox::logs::logs(&bobs, APP, ""),
        403,
        "not-a-contributor",
    );
}

#[test]
fn a_contributor_by_a_group_stops_being_one_when_their_groups_no_longer_hold_it() {
    let vm = with_board();
    contributors_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[group("finance")]),
    );
    let still = carol().in_groups(&["finance"]);
    vm.api_as(&still)
        .send_bundle_verified(APP, &marked_bundle("in-finance"))
        .expect_status(201);
    // The stand-in states the Groups at each request: the same person
    // without the Group is no Contributor.
    let left = carol().in_groups(&["staff"]);
    assert_api_error(
        &vm.api_as(&left)
            .send_version_raw(APP, &blackbox::api::version_body(&marked_bundle("left"))),
        403,
        "not-a-contributor",
    );
    assert_eq!(
        read(&vm, &alice().in_groups(&["staff"]))["contributors"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
}

#[test]
fn the_last_contributor_cannot_be_removed() {
    let vm = with_board();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let before = read(&vm, &alice().in_groups(&["staff"]));
    let alices = entry_named(&before["contributors"], "user:alice").clone();
    for body in [
        remove(&[user("alice")]),
        add_remove(&[], &[user("alice")]),
        // `nobody` is not there, so not something it would have removed.
        remove(&[user("nobody"), user("alice")]),
    ] {
        let answer = api.change_contributors(APP, &body);
        assert_api_error(&answer, 409, "last-contributor");
        assert_error_entries(
            &answer,
            &["user:alice"],
            &format!("last-contributor for {body}"),
        );
        assert_eq!(
            answer.json()["error"]["entries"][0],
            alices,
            "the entry it would have removed, as it is kept"
        );
        let message = answer.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(
            message.contains("alice"),
            "expected the refusal to name the entry it is about, got {message:?}"
        );
    }
    // Two Contributors removed at once, leaving none.
    contributors_ok(&api, &vm, APP, &add(&[group("finance")]));
    let both = api.change_contributors(APP, &remove(&[user("alice"), group("finance")]));
    assert_api_error(&both, 409, "last-contributor");
    assert_error_entries(
        &both,
        &["user:alice", "group:finance"],
        "last-contributor, two removed at once",
    );
    let after = read(&vm, &alice().in_groups(&["staff"]));
    assert_eq!(
        keys(&after["contributors"]),
        expected(&["user:alice", "group:finance"]),
        "a refused change changes nothing"
    );
    assert_eq!(after["shared_with"], before["shared_with"]);
    // Replacing the last one in the same request leaves one: taken.
    contributors_ok(&api, &vm, APP, &remove(&[group("finance")]));
    let replaced = contributors_ok(
        &api,
        &vm,
        APP,
        &add_remove(&[user("bob")], &[user("alice")]),
    );
    assert_eq!(keys(&replaced["contributors"]), expected(&["user:bob"]));
}

#[test]
fn a_contributor_may_remove_themselves_while_one_is_left() {
    let vm = with_board();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    contributors_ok(&api, &vm, APP, &add(&[user("bob")]));
    let alices = entry_named(
        &read(&vm, &alice().in_groups(&["staff"]))["contributors"],
        "user:alice",
    )
    .clone();
    let after = contributors_ok(&api, &vm, APP, &remove(&[user("alice")]));
    assert_eq!(keys(&after["contributors"]), expected(&["user:bob"]));
    assert_eq!(
        after["contributor"], false,
        "the answer is as the asker sees it after: alice is no longer a Contributor"
    );
    assert!(
        after.get("shared_with").is_some_and(Value::is_null),
        "the answer is as the asker sees it after: `shared_with` null, got {after}"
    );
    assert_eq!(after["added"], json!([]), "in {after}");
    assert_eq!(
        after["removed"],
        json!([alices]),
        "`removed` is her entry as it was kept"
    );
    assert_api_error(
        &api.change_contributors(APP, &add(&[user("alice")])),
        403,
        "not-a-contributor",
    );
    assert_api_error(
        &vm.api_as(&bob())
            .change_contributors(APP, &remove(&[user("bob")])),
        409,
        "last-contributor",
    );
}

#[test]
fn a_contributor_by_a_group_may_remove_their_group_while_one_is_left() {
    let vm = with_board();
    contributors_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[group("finance")]),
    );
    let after = contributors_ok(
        &vm.api_as(&carol().in_groups(&["finance"])),
        &vm,
        APP,
        &remove(&[group("finance")]),
    );
    assert_eq!(keys(&after["contributors"]), expected(&["user:alice"]));
}

#[test]
fn a_platform_administrator_who_is_not_a_contributor_cannot_change_the_contributors() {
    let vm = with_board();
    let admin = vm.api_as(&administrator());
    for body in [
        add(&[user(&administrator().id)]),
        add(&[group(ADMINISTRATORS)]),
        remove(&[user("alice")]),
    ] {
        assert_api_error(
            &admin.change_contributors(APP, &body),
            403,
            "not-a-contributor",
        );
    }
    assert_eq!(
        keys(&read(&vm, &alice().in_groups(&["staff"]))["contributors"]),
        expected(&["user:alice"])
    );
    assert_api_error(
        &admin.send_version_raw(APP, &blackbox::api::version_body(&marked_bundle("admins"))),
        403,
        "not-a-contributor",
    );
}

#[test]
fn at_most_a_hundred_contributors() {
    let vm = with_board();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let first: Vec<Value> = (0..MAX_ENTRIES_A_REQUEST - 1)
        .map(|n| user(&format!("c{n:02}")))
        .collect();
    let full = contributors_ok(&api, &vm, APP, &add(&first));
    assert_eq!(
        full["contributors"].as_array().map(Vec::len),
        Some(MAX_CONTRIBUTORS)
    );
    for (body, name, would_add) in [
        (add(&[user("one-more")]), "one-more", vec!["user:one-more"]),
        (add(&[group("finance")]), "finance", vec!["group:finance"]),
        (
            add_remove(&[user("x1"), user("x2")], &[user("c00")]),
            "x",
            vec!["user:x1", "user:x2"],
        ),
        // Already there, so not something it would have added.
        (
            add(&[user("c01"), user("one-more")]),
            "one-more",
            vec!["user:one-more"],
        ),
    ] {
        let answer = api.change_contributors(APP, &body);
        assert_api_error(&answer, 409, "too-many");
        assert_error_entries(&answer, &would_add, &format!("too-many for {body}"));
        let message = answer.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(
            message.contains(name),
            "expected the refusal to name the entry it is about ({name:?}), got {message:?}"
        );
    }
    assert_eq!(
        read(&vm, &alice().in_groups(&["staff"])),
        as_read(&full),
        "a refused change changes nothing"
    );
    let swapped = contributors_ok(
        &api,
        &vm,
        APP,
        &add_remove(&[user("one-more")], &[user("c00")]),
    );
    assert_eq!(
        swapped["contributors"].as_array().map(Vec::len),
        Some(MAX_CONTRIBUTORS)
    );
}

#[test]
fn an_email_nobody_is_known_by_is_a_pending_contributor_who_can_do_nothing() {
    // CONTRACT.md, "A Grant is given to a person, a Group or everyone:
    // Naming a person by their address, in every list". With the stand-in
    // a pending entry is never bound.
    let vm = with_board();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let answer = api.change_contributors(
        APP,
        &add(&[user("bob"), blackbox::sharing::email("carol@example.test")]),
    );
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let after = answer.json();
    assert_eq!(
        keys(&after["added"]),
        expected(&["user:bob", "email:carol@example.test"]),
        "{after}"
    );
    assert_eq!(
        keys(&read(&vm, &alice().in_groups(&["staff"]))["contributors"]),
        expected(&["user:alice", "user:bob", "email:carol@example.test"])
    );
    // The pending entry gives nothing: carol, with that address or not,
    // changes nothing as a Contributor would.
    let carol = vm
        .api_as(&blackbox::people::carol())
        .change_contributors(APP, &add(&[user("zed")]));
    assert_api_error(&carol, 403, "not-a-contributor");
}

#[test]
fn the_last_person_may_leave_while_a_pending_address_stays_and_then_nobody_can_change_it() {
    // Passes now; pins the default until the product owner answers "May
    // the last person leave an Application's Contributors while only an
    // address nobody has signed in with is left?" (CONTRACT.md, "A pending
    // entry gives nothing until it is bound").
    let vm = with_board();
    let alice = alice().in_groups(&["staff"]);
    let api = vm.api_as(&alice);
    contributors_ok(
        &api,
        &vm,
        APP,
        &add(&[blackbox::sharing::email("later@example.test")]),
    );
    let left = api.change_contributors(APP, &remove(&[user("alice")]));
    assert_eq!(left.status, 200, "taken: {}", left.describe());
    let next = api.change_contributors(APP, &add(&[user("alice")]));
    assert_api_error(&next, 403, "not-a-contributor");
    let shared = api.change_sharing(APP, &add(&[user("bob")]));
    assert_api_error(&shared, 403, "not-a-contributor");
}

#[test]
fn the_log_has_a_line_for_each_change_of_the_contributors() {
    let vm = with_board();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    contributors_ok(&api, &vm, APP, &add(&[user("bob"), group("finance")]));
    let line = vm.wait_for_record("a `contributors-changed` record", |r| {
        r["event"] == "contributors-changed"
    });
    assert_eq!(line["application"], APP, "{line}");
    assert_eq!(line["by"], "alice", "{line}");
    assert_eq!(
        keys(&line["added"]),
        expected(&["user:bob", "group:finance"])
    );
    assert_eq!(line["removed"], json!([]), "{line}");
    contributors_ok(&api, &vm, APP, &add(&[user("bob")]));
    contributors_ok(
        &vm.api_as(&bob()),
        &vm,
        APP,
        &remove(&[group("finance"), user("zed")]),
    );
    let removal = vm.wait_for_record("the `contributors-changed` record of the removal", |r| {
        r["event"] == "contributors-changed" && r["by"] == "bob"
    });
    assert_eq!(removal["added"], json!([]), "{removal}");
    assert_eq!(
        keys(&removal["removed"]),
        expected(&["group:finance"]),
        "{removal}"
    );
    let lines: Vec<Value> = vm
        .records()
        .into_iter()
        .filter(|r| r["event"] == "contributors-changed")
        .collect();
    assert_eq!(
        lines.len(),
        2,
        "no line for the change that changed nothing: {lines:?}"
    );
}

#[test]
fn a_version_sent_by_a_contributor_added_later_serves() {
    let vm = with_board();
    contributors_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[user("bob")]),
    );
    let sent = vm
        .api_as(&bob())
        .send_version_verified(APP, &version_body(&marked_bundle("bobs")));
    sent.expect_status(201);
    blackbox::api::assert_served_by(&vm, &vm.get_as(&bob(), APP, "/"), APP, "bobs", 2);
}
