//! Removing a Group of the platform (CONTRACT.md, "Groups of the platform:
//! On the platform's API", "Removing a Group"): every entry that names it
//! goes with it in the same act, and the answer says what went (its
//! members and `named_by` as they were); its members lose what it gave them
//! at their next request; `409` `last-administrator` and `409`
//! `last-contributor` (with `error.applications`) refuse it with nothing
//! changed; a Group made again under the name is a new Group.
//!
//! Red now: the program has no Groups of the platform.

use blackbox::administrators::{Entry, change_body, change_ok, is_administrator, list_of};
use blackbox::groups::{
    NamedBy, add_users, create_ok, grant_ok, member_keys, named_by, platform_groups_of, remove,
    remove_ok, show_ok,
};
use blackbox::holders::grants_on;
use blackbox::lost_answer::who;
use blackbox::people::{administrator, alice, bob};
use blackbox::scenario::{CONTACT, RESOURCE, Scenario, assert_refusal, op};
use blackbox::sharing::{
    TRACED, assert_cannot_open, assert_opens, contributors_ok, create_unshared, expected, keys,
    platform_group, share_ok,
};
use blackbox::{VmOptions, assert_api_error};
use serde_json::json;

const CREW: &str = "crew";
const APP: &str = "incident-board";

/// The program (sessions renewed once a day), [`RESOURCE`] registered,
/// `board` declaring it at `read`, [`APP`] made by alice, and [`CREW`] with
/// bob a member, named by a Grant (`read`), by [`APP`]'s sharing and
/// Contributors, and by the administrators' list beside the administrator
/// by id.
fn world() -> Scenario {
    let s = Scenario::start_with(&VmOptions::new().args_extra(&["--session-renewal", "86400"]));
    s.register(RESOURCE);
    s.install("board", "operations.js", &[(RESOURCE, "read")]);
    create_unshared(&s.vm, &alice().in_groups(&["staff"]), APP, TRACED);
    create_ok(&s.vm, CREW, None);
    add_users(&s.vm, CREW, &["bob"]);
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
        &change_body(
            &[
                Entry::user(&administrator().id),
                Entry::platform_group(CREW),
            ],
            &[],
        ),
    );
    s
}

#[test]
fn removing_a_group_takes_every_entry_that_names_it_and_answers_what_went() {
    let s = world();
    let before = show_ok(&s.vm, CREW);
    let removed = remove_ok(&s.vm, CREW);
    assert_eq!(member_keys(&removed), expected(&["user:bob"]), "{removed}");
    assert_eq!(removed["members"], before["members"], "as they were");
    assert_eq!(
        named_by(&removed),
        NamedBy {
            administrators: true,
            grants: vec![(RESOURCE.to_owned(), "read".to_owned())],
            shared_with: vec![APP.to_owned()],
            contributors: vec![APP.to_owned()],
        }
    );
    assert!(
        !grants_on(&s.admin(), RESOURCE)
            .iter()
            .any(|(k, _)| k == "platform-group:crew"),
        "its Grant went"
    );
    let application = s.vm.api_as(&alice().in_groups(&["staff"])).application(APP);
    assert!(
        !keys(&application["shared_with"]).contains(&"platform-group:crew".to_owned()),
        "its sharing went: {application}"
    );
    assert!(
        !keys(&application["contributors"]).contains(&"platform-group:crew".to_owned()),
        "its Contributors' entry went: {application}"
    );
    assert_eq!(
        blackbox::administrators::keys(&list_of(&s.vm, &administrator())),
        expected(&[&format!("user:{}", administrator().id)]),
        "its administrators' entry went"
    );
    assert_api_error(
        &blackbox::groups::show(&s.vm, &administrator(), CREW),
        404,
        "not-found",
    );
}

#[test]
fn its_members_lose_what_it_gave_at_their_next_request() {
    let s = world();
    assert_opens(&s.vm, &bob(), APP, "the harness's own check");
    assert!(is_administrator(&s.vm, &bob()));
    remove_ok(&s.vm, CREW);
    assert_cannot_open(&s.vm, &bob(), APP, "after the removal");
    assert!(!is_administrator(&s.vm, &bob()));
    assert_eq!(platform_groups_of(&s.vm, &bob()), Vec::<String>::new());
    let (_, refused) = s.one(&bob(), "board", &op("query", &who()));
    assert_refusal(
        &refused,
        "no-grant",
        &json!({ "resource": RESOURCE, "user": "bob", "needed": "read", "held": null, "through": null, "contact": CONTACT }),
        "after the removal",
    );
}

#[test]
fn a_removal_that_would_leave_the_administrators_list_empty_is_last_administrator() {
    let s = world();
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(&[], &[Entry::user(&administrator().id)]),
    );
    let before = show_ok(&s.vm, CREW);
    let grants = grants_on(&s.admin(), RESOURCE);
    // bob is a member of crew, the one entry, and so an administrator.
    let answer = remove(&s.vm, &bob(), CREW);
    assert_api_error(&answer, 409, "last-administrator");
    // The one entry that would have gone, the Group's, as the list's own
    // refusal has its entries.
    blackbox::administrators::assert_error_entries(
        &answer,
        &["platform-group:crew"],
        "the removal of the Group on the list alone",
    );
    assert_eq!(show_ok(&s.vm, CREW), before, "nothing changed");
    assert_eq!(grants_on(&s.admin(), RESOURCE), grants);
    assert!(is_administrator(&s.vm, &bob()));
}

#[test]
fn a_removal_that_would_leave_an_application_with_no_contributor_is_last_contributor() {
    let s = world();
    let alice = s.vm.api_as(&alice().in_groups(&["staff"]));
    contributors_ok(
        &alice,
        &s.vm,
        APP,
        &json!({ "remove": [{ "user": "alice" }] }),
    );
    let before = show_ok(&s.vm, CREW);
    let answer = remove(&s.vm, &administrator(), CREW);
    assert_api_error(&answer, 409, "last-contributor");
    assert_eq!(
        answer.json()["error"]["applications"],
        json!([APP]),
        "{}",
        answer.describe()
    );
    assert_eq!(show_ok(&s.vm, CREW), before, "nothing changed");
    assert_opens(&s.vm, &bob(), APP, "still shared with crew");
}

#[test]
fn a_group_made_again_under_the_name_is_a_new_group() {
    let s = world();
    remove_ok(&s.vm, CREW);
    let again = create_ok(&s.vm, CREW, None);
    assert_eq!(again["members"], json!([]), "no member: {again}");
    assert_eq!(named_by(&again), NamedBy::nothing(), "no entry names it");
    assert_eq!(platform_groups_of(&s.vm, &bob()), Vec::<String>::new());
    assert_cannot_open(&s.vm, &bob(), APP, "the old sharing did not come back");
    assert!(!is_administrator(&s.vm, &bob()));
}
