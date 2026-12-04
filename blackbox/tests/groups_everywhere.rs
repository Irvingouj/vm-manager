//! A Group of the platform wherever a Group is named (CONTRACT.md, "Groups
//! of the platform: A Group has a source", "What changes in earlier
//! sections"): as the holder of a Grant, as whom an Application is shared
//! with, as a Contributor and on the administrators' list, its members hold
//! each from the next request, and lose each at once when taken out; the
//! Group's `named_by` says all four.
//!
//! Red now: the program has no Groups of the platform.

use blackbox::administrators::{Entry, change_body, change_ok, is_administrator};
use blackbox::groups::{NamedBy, add_users, create_ok, grant_ok, named_by, remove_users, show_ok};
use blackbox::lost_answer::who;
use blackbox::people::{administrator, alice, bob, carol};
use blackbox::scenario::{CONTACT, RESOURCE, Scenario, assert_refusal, assert_rows, op};
use blackbox::sharing::{
    TRACED, assert_cannot_open, assert_opens, contributors_ok, create_unshared, keys,
    platform_group, share_ok,
};
use blackbox::{VmOptions, assert_api_error};
use serde_json::json;

const CREW: &str = "crew";
const APP: &str = "incident-board";

/// The program (sessions renewed once a day), [`RESOURCE`] registered,
/// `board` declaring it at `read`, [`APP`] made by alice and shared with
/// nobody, and the Group of the platform [`CREW`].
fn world() -> Scenario {
    let s = Scenario::start_with(&VmOptions::new().args_extra(&["--session-renewal", "86400"]));
    s.register(RESOURCE);
    s.install("board", "operations.js", &[(RESOURCE, "read")]);
    create_unshared(&s.vm, &alice().in_groups(&["staff"]), APP, TRACED);
    create_ok(&s.vm, CREW, Some("The incident crew"));
    s
}

#[test]
fn a_grant_to_a_group_of_the_platform_reaches_its_members_until_they_are_taken_out() {
    let s = world();
    grant_ok(&s.vm, RESOURCE, CREW, "read");
    add_users(&s.vm, CREW, &["bob"]);
    let (_, read) = s.one(&bob(), "board", &op("query", &who()));
    assert_rows(
        &read,
        &["who"],
        &json!([[s.db.reader.role]]),
        "a member reads",
    );
    remove_users(&s.vm, CREW, &["bob"]);
    let (_, refused) = s.one(&bob(), "board", &op("query", &who()));
    assert_refusal(
        &refused,
        "no-grant",
        &json!({ "resource": RESOURCE, "user": "bob", "needed": "read", "held": null, "through": null, "contact": CONTACT }),
        "taken out",
    );
}

#[test]
fn an_application_shared_with_a_group_of_the_platform_opens_for_its_members_only() {
    let s = world();
    let alice = s.vm.api_as(&alice().in_groups(&["staff"]));
    let after = share_ok(
        &alice,
        &s.vm,
        APP,
        &json!({ "add": [platform_group(CREW)] }),
    );
    assert_eq!(
        keys(&after["shared_with"]),
        [format!("platform-group:{CREW}")],
        "{after}"
    );
    assert_cannot_open(&s.vm, &bob(), APP, "before bob is a member");
    // A Group from the directory of the same name is another Group.
    assert_cannot_open(
        &s.vm,
        &carol().in_groups(&[CREW]),
        APP,
        "the directory's crew",
    );
    add_users(&s.vm, CREW, &["bob"]);
    assert_opens(&s.vm, &bob(), APP, "a member, at the next request");
    remove_users(&s.vm, CREW, &["bob"]);
    assert_cannot_open(&s.vm, &bob(), APP, "taken out, at the next request");
}

#[test]
fn a_group_of_the_platform_as_a_contributor_makes_its_members_contributors() {
    let s = world();
    let alice = s.vm.api_as(&alice().in_groups(&["staff"]));
    contributors_ok(
        &alice,
        &s.vm,
        APP,
        &json!({ "add": [platform_group(CREW)] }),
    );
    let bob_api = s.vm.api_as(&bob());
    assert_api_error(
        &bob_api.change_sharing(APP, &json!({ "add": [{ "user": "carol" }] })),
        403,
        "not-a-contributor",
    );
    add_users(&s.vm, CREW, &["bob"]);
    let shared = bob_api.change_sharing(APP, &json!({ "add": [{ "user": "carol" }] }));
    assert_eq!(
        shared.status,
        200,
        "a member is a Contributor\n{}",
        shared.describe()
    );
    remove_users(&s.vm, CREW, &["bob"]);
    assert_api_error(
        &bob_api.change_sharing(APP, &json!({ "remove": [{ "user": "carol" }] })),
        403,
        "not-a-contributor",
    );
}

#[test]
fn a_group_of_the_platform_on_the_administrators_list_makes_its_members_administrators() {
    let s = world();
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(&[Entry::platform_group(CREW)], &[]),
    );
    assert!(!is_administrator(&s.vm, &bob()));
    add_users(&s.vm, CREW, &["bob"]);
    assert!(is_administrator(&s.vm, &bob()), "at the next request");
    assert_eq!(
        s.vm.api_as(&bob()).get("/v1/administrators").status,
        200,
        "an administrators' request"
    );
    // A Group from the directory of the same name is not on the list.
    assert!(!is_administrator(&s.vm, &carol().in_groups(&[CREW])));
    remove_users(&s.vm, CREW, &["bob"]);
    assert!(!is_administrator(&s.vm, &bob()), "taken out");
    assert_api_error(
        &s.vm.api_as(&bob()).get("/v1/administrators"),
        403,
        "not-an-administrator",
    );
}

#[test]
fn named_by_says_every_entry_that_names_the_group() {
    let s = world();
    assert_eq!(named_by(&show_ok(&s.vm, CREW)), NamedBy::nothing());
    grant_ok(&s.vm, RESOURCE, CREW, "read");
    let alice = s.vm.api_as(&alice().in_groups(&["staff"]));
    share_ok(
        &alice,
        &s.vm,
        APP,
        &json!({ "add": [platform_group(CREW)] }),
    );
    contributors_ok(
        &alice,
        &s.vm,
        APP,
        &json!({ "add": [platform_group(CREW)] }),
    );
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(&[Entry::platform_group(CREW)], &[]),
    );
    // Entries that name the directory's crew are not this Group's.
    s.grant(RESOURCE, CREW, "read");
    assert_eq!(
        named_by(&show_ok(&s.vm, CREW)),
        NamedBy {
            administrators: true,
            grants: vec![(RESOURCE.to_owned(), "read".to_owned())],
            shared_with: vec![APP.to_owned()],
            contributors: vec![APP.to_owned()],
        }
    );
}
