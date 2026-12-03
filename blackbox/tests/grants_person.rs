//! A Grant to a person (CONTRACT.md, "A Grant is given to a person, a Group
//! or everyone"), with the stand-in: a person named by id who is in no
//! Group reads at `read` through a fixture Application, is refused
//! `no-grant` for a write with `held` `read` and `through` their own Grant,
//! writes at `write`; the Operation log's `through`; `your_access` and the
//! structure; the revoke by `DELETE ...?user=` ends it at once, also inside
//! a request in flight (the program started with `--session-renewal
//! 86400`); the answers' shapes; `grant-set` and `grant-revoked` with
//! `user`; the same level again changes nothing; `GET
//! /v1/admin/grants?user=`; a person and a Group of the same text are two
//! holders.
//!
//! Red now: a Grant names a Group only (`400` `malformed` for `user`).

use std::thread;
use std::time::{Duration, Instant};

use blackbox::User;
use blackbox::holders::{
    Holder, grants_of, grants_on, holder_key, revoke, set_ok, through_key, two_applications_world,
};
use blackbox::http::keys_of;
use blackbox::lost_answer::{host_call_of, who};
use blackbox::people::{flyer, wes, wyn};
use blackbox::resources::records_waited;
use blackbox::scenario::{CONTACT, RESOURCE, Scenario, assert_refusal, assert_rows, op, sql_on};
use serde_json::{Value, json};

/// `devops` with a read and a write login, no Grant; `board` declares it
/// at `write`, `viewer` at `read`; a renewal of a day.
fn world() -> Scenario {
    two_applications_world()
}

fn write() -> Value {
    sql_on(
        RESOURCE,
        "insert into notes (body) values ('grants-person') returning body",
    )
}

/// The `no-grant` fields for `user`.
fn no_grant(user: &User, needed: &str, held: Option<&str>, through: &Value) -> Value {
    json!({
        "resource": RESOURCE, "user": user.id, "needed": needed, "held": held,
        "through": through, "contact": CONTACT,
    })
}

fn own(user: &User) -> Value {
    json!({ "user": user.id })
}

#[test]
fn a_person_in_no_group_given_read_reads_and_is_refused_a_write_through_their_own_grant() {
    let s = world();
    let wes = wes();
    assert!(
        wes.groups.is_empty(),
        "the harness's own check: wes is in no Group"
    );
    let answer = set_ok(&s.admin(), RESOURCE, &Holder::user(&wes.id), "read");
    assert_eq!(
        keys_of(&answer),
        [
            "access", "changed", "email", "name", "resource", "user", "was"
        ],
        "{answer}"
    );
    assert_eq!(answer["user"], wes.id.as_str());
    assert_eq!(answer["name"], Value::Null, "the stand-in keeps no name");
    assert_eq!(answer["email"], Value::Null);
    assert_eq!(answer["changed"], true);
    assert_eq!(answer["was"], Value::Null);

    let (response, read) = s.one(&wes, "viewer", &op("query", &who()));
    assert_rows(
        &read,
        &["who"],
        &json!([[s.db.reader.role]]),
        "a read at `read`",
    );
    let entry = s.entry_of(&response);
    assert_eq!(
        through_key(&entry, "the allowed read's entry").as_deref(),
        Some(format!("user:{}", wes.id).as_str()),
        "{entry}"
    );

    let (response, refused) = s.one(&wes, "board", &op("execute", &write()));
    assert_refusal(
        &refused,
        "no-grant",
        &no_grant(&wes, "write", Some("read"), &own(&wes)),
        "a write by a person holding read of their own",
    );
    let fix = refused["refused"]["fix"].as_str().unwrap_or_default();
    assert!(fix.contains(CONTACT), "the fix names the contact: {fix:?}");
    let entry = s.entry_of(&response);
    assert_eq!(
        through_key(&entry, "the refused write's entry").as_deref(),
        Some(format!("user:{}", wes.id).as_str()),
        "for `no-grant`, the Grant that gives `held`: {entry}"
    );

    let answer = set_ok(&s.admin(), RESOURCE, &Holder::user(&wes.id), "write");
    assert_eq!(answer["was"], "read", "{answer}");
    let (_, wrote) = s.one(&wes, "board", &op("execute", &write()));
    assert!(wrote["ok"].is_object(), "a write at `write`: {wrote}");
}

#[test]
fn someone_reached_by_no_grant_has_through_null_in_the_refusal_and_the_entry() {
    let s = world();
    set_ok(&s.admin(), RESOURCE, &Holder::user("someone-else"), "write");
    let wyn = wyn();
    let (response, refused) = s.one(&wyn, "viewer", &op("query", &who()));
    assert_refusal(
        &refused,
        "no-grant",
        &no_grant(&wyn, "read", None, &Value::Null),
        "a person's Grant of another id reaches nothing",
    );
    let entry = s.entry_of(&response);
    assert_eq!(
        through_key(&entry, "the refused read's entry"),
        None,
        "{entry}"
    );
}

#[test]
fn your_access_and_the_structure_follow_the_person_s_own_grant() {
    let s = world();
    let wes = wes();
    let api = s.vm.api_as(&wes);
    let before = api.get_resource(RESOURCE);
    assert_eq!(before.status, 200, "{}", before.describe());
    assert_eq!(
        before.json()["your_access"],
        Value::Null,
        "{}",
        before.describe()
    );
    set_ok(&s.admin(), RESOURCE, &Holder::user(&wes.id), "structure");
    let after = api.get_resource(RESOURCE);
    assert_eq!(
        after.json()["your_access"],
        "structure",
        "{}",
        after.describe()
    );
    let listed = api.list_resources();
    let mine = listed.json()["resources"]
        .as_array()
        .and_then(|all| all.iter().find(|r| r["name"] == RESOURCE).cloned())
        .unwrap_or(Value::Null);
    assert_eq!(mine["your_access"], "structure", "{}", listed.describe());
    let structure = api.get(&format!("/v1/resources/{RESOURCE}/structure"));
    assert_eq!(
        structure.status,
        200,
        "the structure, by the person's own Grant\n{}",
        structure.describe()
    );
}

#[test]
fn the_revoke_by_user_ends_the_grant_at_once_with_no_renewal() {
    let s = world();
    let wes = wes();
    set_ok(&s.admin(), RESOURCE, &Holder::user(&wes.id), "write");
    let (_, wrote) = s.one(&wes, "board", &op("execute", &write()));
    assert!(wrote["ok"].is_object(), "before: {wrote}");
    let answer = revoke(&s.admin(), RESOURCE, &Holder::user(&wes.id));
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let answer = answer.json();
    assert_eq!(
        keys_of(&answer),
        ["changed", "resource", "user", "was"],
        "{answer}"
    );
    assert_eq!(answer["changed"], true);
    assert_eq!(answer["was"], "write");
    let (_, refused) = s.one(&wes, "viewer", &op("query", &who()));
    assert_refusal(
        &refused,
        "no-grant",
        &no_grant(&wes, "read", None, &Value::Null),
        "right after the revoke, with no renewal",
    );
    let again = revoke(&s.admin(), RESOURCE, &Holder::user(&wes.id));
    assert_eq!(again.status, 200, "{}", again.describe());
    assert_eq!(again.json()["changed"], false, "a revoke asked again");
}

#[test]
fn a_revoke_holds_for_the_later_operations_of_a_request_in_flight() {
    let s = world();
    let flyer = flyer();
    set_ok(&s.admin(), RESOURCE, &Holder::user(&flyer.id), "read");
    let body = json!({
        "calls": [op("query", &who()), op("query", &who())],
        "pauseMs": 4000,
    });
    let (answers, revoked_at, answered_at) = thread::scope(|scope| {
        let sending = scope.spawn(|| {
            let (_, answers) = s.run_within(&flyer, "viewer", &body, Duration::from_secs(40));
            (answers, Instant::now())
        });
        assert!(
            host_call_of(&s.vm, &flyer.id).is_some(),
            "the harness's own check: the first call was made"
        );
        let answer = revoke(&s.admin(), RESOURCE, &Holder::user(&flyer.id));
        assert_eq!(answer.status, 200, "{}", answer.describe());
        let revoked_at = Instant::now();
        let (answers, answered_at) = sending.join().unwrap();
        (answers, revoked_at, answered_at)
    });
    assert!(answered_at > revoked_at);
    assert_rows(
        &answers[0],
        &["who"],
        &json!([[s.db.reader.role]]),
        "the operation made before the revoke",
    );
    assert_refusal(
        &answers[1],
        "no-grant",
        &no_grant(&flyer, "read", None, &Value::Null),
        "the later operation of the same request",
    );
}

#[test]
fn grant_set_and_grant_revoked_name_the_person_and_the_same_level_again_changes_nothing() {
    let s = world();
    let wes = wes();
    set_ok(&s.admin(), RESOURCE, &Holder::user(&wes.id), "read");
    let again = set_ok(&s.admin(), RESOURCE, &Holder::user(&wes.id), "read");
    assert_eq!(again["changed"], false, "{again}");
    assert_eq!(again["was"], "read", "{again}");
    let records = records_waited(&s.vm, "grant-set", 1);
    let mine: Vec<&Value> = records
        .iter()
        .filter(|r| holder_key(r).as_deref() == Some(format!("user:{}", wes.id).as_str()))
        .collect();
    assert_eq!(
        mine.len(),
        1,
        "one `grant-set`, none for the same level: {records:?}"
    );
    assert_eq!(mine[0]["resource"], RESOURCE);
    assert_eq!(mine[0]["access"], "read");
    assert!(
        mine[0].get("group").is_none(),
        "the holder in place of `group`: {}",
        mine[0]
    );
    revoke(&s.admin(), RESOURCE, &Holder::user(&wes.id)).expect_status(200);
    let revoked = records_waited(&s.vm, "grant-revoked", 1);
    assert!(
        revoked.iter().any(|r| r["user"] == wes.id.as_str()
            && r["resource"] == RESOURCE
            && r.get("group").is_none()),
        "`grant-revoked` with `user`: {revoked:?}"
    );
}

#[test]
fn the_grants_of_a_person_are_answered_by_user() {
    let s = world();
    let wes = wes();
    set_ok(&s.admin(), RESOURCE, &Holder::user(&wes.id), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::group(&wes.id), "write");
    let answer = grants_of(&s.admin(), &Holder::user(&wes.id));
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(
        keys_of(&body),
        ["email", "grants", "name", "user"],
        "{body}"
    );
    assert_eq!(body["user"], wes.id.as_str());
    let grants = body["grants"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        grants.len(),
        1,
        "their own only, not the Group of the same text: {body}"
    );
    assert_eq!(
        keys_of(&grants[0]),
        ["access", "granted_at", "granted_by", "kind", "resource"],
        "{body}"
    );
    assert_eq!(grants[0]["resource"], RESOURCE);
    assert_eq!(grants[0]["access"], "read");
    let nobody = grants_of(&s.admin(), &Holder::user("never-signed-in-anywhere"));
    assert_eq!(nobody.status, 200, "{}", nobody.describe());
    assert_eq!(
        nobody.json(),
        json!({ "user": "never-signed-in-anywhere", "name": null, "email": null, "grants": [] })
    );
}

#[test]
fn a_person_and_a_group_of_the_same_text_are_two_holders() {
    let s = world();
    let wes = wes();
    set_ok(&s.admin(), RESOURCE, &Holder::group(&wes.id), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::user(&wes.id), "write");
    assert_eq!(
        grants_on(&s.admin(), RESOURCE),
        [
            (format!("group:{}", wes.id), "read".to_owned()),
            (format!("user:{}", wes.id), "write".to_owned()),
        ],
        "two Grants, Groups before people"
    );
    let (_, wrote) = s.one(&wes, "board", &op("execute", &write()));
    assert!(
        wrote["ok"].is_object(),
        "wes, in no Group, by their own: {wrote}"
    );
    revoke(&s.admin(), RESOURCE, &Holder::user(&wes.id)).expect_status(200);
    let (_, refused) = s.one(&wes, "viewer", &op("query", &who()));
    assert_refusal(
        &refused,
        "no-grant",
        &no_grant(&wes, "read", None, &Value::Null),
        "wes is in no Group named wes",
    );
    let member = wyn().in_groups(&[&wes.id]);
    let (_, read) = s.one(&member, "viewer", &op("query", &who()));
    assert_rows(
        &read,
        &["who"],
        &json!([[s.db.reader.role]]),
        "a member of the Group of that text",
    );
}

#[test]
fn a_grant_to_a_person_that_is_not_well_formed_is_malformed() {
    let s = world();
    for body in [
        json!({ "user": "", "access": "read" }),
        json!({ "user": "x".repeat(257), "access": "read" }),
        json!({ "user": "a\u{7}b", "access": "read" }),
        json!({ "user": "wes", "group": "wes", "access": "read" }),
        json!({ "access": "read" }),
        json!({ "everyone": false, "access": "read" }),
        json!({ "everyone": "true", "access": "read" }),
    ] {
        let answer = s
            .admin()
            .post(&format!("/v1/resources/{RESOURCE}/grants"), &body);
        blackbox::assert_api_error(&answer, 400, "malformed");
    }
    assert!(grants_on(&s.admin(), RESOURCE).is_empty(), "nothing given");
}

#[test]
fn a_stored_user_id_that_breaks_the_rule_is_listed_in_its_place_in_byte_order() {
    // Red now (not run before this round): the odd id is listed after the
    // valid ones, not in its place.
    let s = world();
    set_ok(&s.admin(), RESOURCE, &Holder::user("bbb-person"), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::user("zzz-later"), "read");
    // A control character breaks the rule of a user id (the test above): no
    // write of the program can store it, so it is written by hand, and the
    // program started again on the same platform database.
    let odd = "a\u{7}odd";
    assert!(
        blackbox::admin::rewrite_stored_text(&s.vm, "zzz-later", odd) >= 1,
        "the harness's own check: the Grant's user id is stored as written"
    );
    let Scenario { vm, db } = s;
    let s = Scenario {
        vm: blackbox::storage::terminate(vm).start(),
        db,
    };
    let want = vec![
        (format!("user:{odd}"), "read".to_owned()),
        ("user:bbb-person".to_owned(), "read".to_owned()),
    ];
    assert_eq!(
        grants_on(&s.admin(), RESOURCE),
        want,
        "people by user id in byte order, the odd one in its place"
    );
    let answer = s.admin().get(&format!("/v1/admin/resources/{RESOURCE}"));
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(
        blackbox::holders::listed(&body["grants"]),
        want,
        "the administrators' reading in the same order: {body}"
    );
}
