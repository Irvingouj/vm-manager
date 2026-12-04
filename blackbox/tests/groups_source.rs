//! A Group has a source (CONTRACT.md, "Groups of the platform: A Group has
//! a source", "What changes in earlier sections"): a Group of the platform
//! `sre` and the Group from the directory `sre` are two Groups; two Grants
//! on one Resource to them are two entries, by name and the directory's
//! first; an entry in a request without `source` means the directory's,
//! `"source": "directory"` may be said and another word is `400`
//! `malformed`; naming a Group of the platform that is not there is `422`
//! `unknown-group` with `error.entry`, nothing changed, wherever an entry
//! is taken; and the query form `group=<name>&source=platform` of `GET
//! /v1/admin/grants` and `DELETE /v1/resources/<name>/grants`.
//!
//! Red now: the program has no Groups of the platform and reads no
//! `source`.

use blackbox::administrators::{Entry, change_body, list_of};
use blackbox::api::Api;
use blackbox::assert_api_error;
use blackbox::groups::{add_users, assert_unknown_group, create_ok, grant_body, grant_ok};
use blackbox::holders::{
    Holder, directory_group, grants_of_query, grants_on, platform_group, revoke_query,
    two_applications_world,
};
use blackbox::lost_answer::who;
use blackbox::people::{administrator, bob, carol, installer};
use blackbox::scenario::{CONTACT, RESOURCE, assert_refusal, assert_rows, op, sql_on};
use blackbox::sharing::{self, keys};
use serde_json::{Value, json};

fn write() -> Value {
    sql_on(
        RESOURCE,
        "insert into notes (body) values ('two-sources') returning body",
    )
}

#[test]
fn a_group_of_the_platform_and_a_group_from_the_directory_of_one_name_are_two_groups() {
    // Red now: no Groups of the platform.
    let s = two_applications_world();
    create_ok(&s.vm, "sre", None);
    grant_ok(&s.vm, RESOURCE, "sre", "write");
    s.grant(RESOURCE, "sre", "read");
    add_users(&s.vm, "sre", &["bob"]);

    // carol is in the directory's sre: she reads, and may not write.
    let carol = carol().in_groups(&["sre"]);
    let (_, refused) = s.one(&carol, "board", &op("execute", &write()));
    assert_refusal(
        &refused,
        "no-grant",
        &json!({ "resource": RESOURCE, "user": "carol", "needed": "write", "held": "read", "through": directory_group("sre"), "contact": CONTACT }),
        "a member of the directory's sre only",
    );
    // bob is in the platform's sre: he writes.
    let (response, written) = s.one(&bob(), "board", &op("execute", &write()));
    assert!(written["ok"].is_object(), "bob writes: {written}");
    assert_eq!(s.entry_of(&response)["through"], platform_group("sre"));
    // A person in both holds the higher; the directory's is named first
    // only among equal levels.
    let (_, both) = s.one(&bob().in_groups(&["sre"]), "viewer", &op("query", &who()));
    assert_rows(&both, &["who"], &json!([[s.db.reader.role]]), "in both");
}

#[test]
fn two_grants_on_one_resource_are_two_entries_by_name_the_directorys_first() {
    // Red now: no Groups of the platform.
    let s = two_applications_world();
    for name in ["sre", "a", "z"] {
        create_ok(&s.vm, name, None);
    }
    grant_ok(&s.vm, RESOURCE, "sre", "write");
    grant_ok(&s.vm, RESOURCE, "z", "read");
    s.grant(RESOURCE, "sre", "read");
    s.grant(RESOURCE, "b", "read");
    grant_ok(&s.vm, RESOURCE, "a", "structure");
    let groups: Vec<(String, String)> = grants_on(&s.admin(), RESOURCE)
        .into_iter()
        .filter(|(k, _)| k.starts_with("group:") || k.starts_with("platform-group:"))
        .collect();
    assert_eq!(
        groups,
        [
            ("platform-group:a", "structure"),
            ("group:b", "read"),
            ("group:sre", "read"),
            ("platform-group:sre", "write"),
            ("platform-group:z", "read"),
        ]
        .map(|(k, a)| (k.to_owned(), a.to_owned())),
        "by name in byte order, and of two of one name the directory's first"
    );
    let listed = s.admin().list_grants(RESOURCE).json();
    for grant in listed["grants"].as_array().into_iter().flatten() {
        if grant.get("group").is_some() {
            assert!(
                grant["source"] == "directory" || grant["source"] == "platform",
                "every answered Group has its source: {grant}"
            );
        }
    }
}

#[test]
fn an_entry_without_source_is_the_directorys_and_another_word_is_malformed() {
    // Red now: `source` is not read (an unknown member is refused as
    // malformed today, so the first case fails on that).
    let s = two_applications_world();
    let admin = s.admin();
    let path = format!("/v1/resources/{RESOURCE}/grants");
    let said = admin.post(
        &path,
        &json!({ "group": "ops", "source": "directory", "access": "read" }),
    );
    assert_eq!(said.status, 200, "{}", said.describe());
    let bare = admin.post(&path, &json!({ "group": "dbas", "access": "read" }));
    assert_eq!(bare.status, 200, "{}", bare.describe());
    assert_eq!(
        blackbox::holders::holder_key(&bare.json()).as_deref(),
        Some("group:dbas"),
        "without source, the directory's: {}",
        bare.describe()
    );
    let before = grants_on(&admin, RESOURCE);
    for (case, body) in [
        (
            "another word",
            json!({ "group": "x", "source": "other", "access": "read" }),
        ),
        (
            "a capital",
            json!({ "group": "x", "source": "Platform", "access": "read" }),
        ),
        (
            "an empty word",
            json!({ "group": "x", "source": "", "access": "read" }),
        ),
        (
            "null",
            json!({ "group": "x", "source": null, "access": "read" }),
        ),
        (
            "source with a user",
            json!({ "user": "bob", "source": "platform", "access": "read" }),
        ),
        (
            "source alone",
            json!({ "source": "platform", "access": "read" }),
        ),
    ] {
        let answer = admin.post(&path, &body);
        assert_api_error(&answer, 400, "malformed");
        assert_eq!(
            grants_on(&admin, RESOURCE),
            before,
            "{case}: nothing changed"
        );
    }
    // The same in the lists' changes.
    let refused = admin.post(
        "/v1/administrators",
        &json!({ "add": [{ "group": "x", "source": "other" }] }),
    );
    assert_api_error(&refused, 400, "malformed");
    let refused = Api::new(&s.vm, &installer()).change_sharing(
        "board",
        &json!({ "add": [{ "group": "x", "source": "other" }] }),
    );
    assert_api_error(&refused, 400, "malformed");
}

#[test]
fn naming_a_group_of_the_platform_that_is_not_there_is_unknown_group_wherever_an_entry_is_taken() {
    // Red now: no Groups of the platform.
    let s = two_applications_world();
    let vm = &s.vm;
    let admin = s.admin();
    blackbox::administrators::change_ok(
        vm,
        &administrator(),
        &change_body(&[Entry::user(&administrator().id)], &[]),
    );
    let administrators_before = list_of(vm, &administrator());
    let grants_before = grants_on(&admin, RESOURCE);
    let contributor = Api::new(vm, &installer());
    let shared_before = contributor.get_application("board").json();

    let answer = admin.post(
        &format!("/v1/resources/{RESOURCE}/grants"),
        &grant_body("nowhere", "read"),
    );
    assert_unknown_group(&answer, "nowhere", "a Grant");
    let answer = admin.post(
        "/v1/administrators",
        &change_body(&[Entry::user("bob"), Entry::platform_group("nowhere")], &[]),
    );
    assert_unknown_group(&answer, "nowhere", "the administrators' list");
    let answer = contributor.change_sharing(
        "board",
        &sharing::add(&[sharing::user("bob"), sharing::platform_group("nowhere")]),
    );
    assert_unknown_group(&answer, "nowhere", "sharing");
    let answer = contributor.change_contributors(
        "board",
        &sharing::add(&[sharing::platform_group("nowhere")]),
    );
    assert_unknown_group(&answer, "nowhere", "Contributors");

    assert_eq!(
        grants_on(&admin, RESOURCE),
        grants_before,
        "nothing changed"
    );
    assert_eq!(list_of(vm, &administrator()), administrators_before);
    let shared_after = contributor.get_application("board").json();
    assert_eq!(
        keys(&shared_after["shared_with"]),
        keys(&shared_before["shared_with"])
    );
    assert_eq!(
        keys(&shared_after["contributors"]),
        keys(&shared_before["contributors"])
    );
    // A Group from the directory is not checked: the platform cannot know it.
    let answer = admin.post(
        &format!("/v1/resources/{RESOURCE}/grants"),
        &json!({ "group": "nowhere", "access": "read" }),
    );
    assert_eq!(answer.status, 200, "{}", answer.describe());
    // Once made, the same entry is taken.
    create_ok(vm, "nowhere", None);
    grant_ok(vm, RESOURCE, "nowhere", "read");
}

// CONTRACT.md, "Groups of the platform": `unknown-group` "wherever an
// entry is taken: where one is added and where one is taken away alike".
// Each list its own test, so that each is reached. Not run before this
// round.

#[test]
fn revoking_a_grant_of_a_group_of_the_platform_that_is_not_there_is_unknown_group() {
    let s = two_applications_world();
    let admin = s.admin();
    let before = grants_on(&admin, RESOURCE);
    let answer = revoke_query(&admin, RESOURCE, "group=nowhere&source=platform");
    assert_unknown_group(&answer, "nowhere", "a revoke");
    assert_eq!(grants_on(&admin, RESOURCE), before, "nothing changed");
}

#[test]
fn removing_a_group_of_the_platform_that_is_not_there_from_the_administrators_is_unknown_group() {
    let s = two_applications_world();
    let vm = &s.vm;
    blackbox::administrators::change_ok(
        vm,
        &administrator(),
        &change_body(&[Entry::user(&administrator().id)], &[]),
    );
    let before = list_of(vm, &administrator());
    let answer = s.admin().post(
        "/v1/administrators",
        &change_body(&[], &[Entry::platform_group("nowhere")]),
    );
    assert_unknown_group(&answer, "nowhere", "the administrators' list");
    assert_eq!(list_of(vm, &administrator()), before, "nothing changed");
}

#[test]
fn removing_a_group_of_the_platform_that_is_not_there_from_sharing_or_contributors_is_unknown_group()
 {
    let s = two_applications_world();
    let contributor = Api::new(&s.vm, &installer());
    let before = contributor.get_application("board").json();
    let answer = contributor.change_sharing(
        "board",
        &sharing::remove(&[sharing::platform_group("nowhere")]),
    );
    assert_unknown_group(&answer, "nowhere", "sharing");
    let answer = contributor.change_contributors(
        "board",
        &sharing::remove(&[sharing::platform_group("nowhere")]),
    );
    assert_unknown_group(&answer, "nowhere", "Contributors");
    let after = contributor.get_application("board").json();
    assert_eq!(keys(&after["shared_with"]), keys(&before["shared_with"]));
    assert_eq!(keys(&after["contributors"]), keys(&before["contributors"]));
}

#[test]
fn the_query_names_a_group_of_the_platform_with_source_platform() {
    // Red now: no Groups of the platform.
    let s = two_applications_world();
    let admin = s.admin();
    create_ok(&s.vm, "sre", None);
    grant_ok(&s.vm, RESOURCE, "sre", "write");
    s.grant(RESOURCE, "sre", "read");

    let platform = grants_of_query(&admin, "group=sre&source=platform");
    assert_eq!(platform.status, 200, "{}", platform.describe());
    let body = platform.json();
    assert_eq!(body["group"], "sre", "{body}");
    assert_eq!(body["source"], "platform", "{body}");
    let levels: Vec<&Value> = body["grants"]
        .as_array()
        .map(|g| g.iter().map(|g| &g["access"]).collect())
        .unwrap_or_default();
    assert_eq!(levels, [&json!("write")], "only the platform's: {body}");
    for query in ["group=sre", "group=sre&source=directory"] {
        let directory = grants_of_query(&admin, query).json();
        assert_eq!(directory["source"], "directory", "{query}: {directory}");
        let levels: Vec<&Value> = directory["grants"]
            .as_array()
            .map(|g| g.iter().map(|g| &g["access"]).collect())
            .unwrap_or_default();
        assert_eq!(levels, [&json!("read")], "{query}: {directory}");
    }
    for query in [
        "group=sre&source=other",
        "group=sre&source=",
        "group=sre&source=platform&source=platform",
        "user=bob&source=platform",
        "source=platform",
    ] {
        assert_api_error(&grants_of_query(&admin, query), 400, "malformed");
        assert_api_error(&revoke_query(&admin, RESOURCE, query), 400, "malformed");
    }
    assert_eq!(
        Holder::platform_group("sre").query(),
        "group=sre&source=platform",
        "the harness's own check"
    );
    let revoked = revoke_query(&admin, RESOURCE, "group=sre&source=platform");
    assert_eq!(revoked.status, 200, "{}", revoked.describe());
    let revoked = revoked.json();
    assert_eq!(revoked["changed"], true, "{revoked}");
    assert_eq!(revoked["was"], "write", "{revoked}");
    assert_eq!(
        blackbox::holders::holder_key(&revoked).as_deref(),
        Some("platform-group:sre")
    );
    let left: Vec<(String, String)> = grants_on(&admin, RESOURCE)
        .into_iter()
        .filter(|(k, _)| k.ends_with(":sre"))
        .collect();
    assert_eq!(
        left,
        [("group:sre".to_owned(), "read".to_owned())],
        "the directory's Grant is untouched"
    );
}
