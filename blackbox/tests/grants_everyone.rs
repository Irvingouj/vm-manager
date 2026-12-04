//! A Grant to everyone signed in (CONTRACT.md, "A Grant is given to a
//! person, a Group or everyone"), with the stand-in: `read` to everyone
//! lets a User in no Group read, `through` `{ "everyone": true }`; the
//! highest of own, Group's and everyone's decides, and `through` names the
//! one that decides in the chapter's order when levels are equal; `write`
//! to everyone needs the Resource's name said again (`409`
//! `confirmation-needed` with `error.resource`, `error.confirm`,
//! `error.page`, nothing changed, asked every time; a wrong `confirm` the
//! same; with it made, `grant-set` `"confirmed": true` at level `warn`;
//! `confirm` with another holder or level is `400`); revoking everyone's
//! leaves each person their own; the listing's order; `GET
//! /v1/admin/grants?everyone=true`; the 1,000 counts every kind; Storage.
//!
//! Red now: a Grant names a Group only (`400` `malformed`).

use blackbox::User;
use blackbox::assert_api_error;
use blackbox::holders::{
    Holder, MAX_GRANTS, grants_of, grants_on, holder_key, revoke, set, set_everyone_confirmed,
    set_ok, through_key, two_applications_world,
};
use blackbox::http::keys_of;
use blackbox::lost_answer::who;
use blackbox::people::{nogroups, wes, wyn};
use blackbox::resources::{fill_grants, records_waited};
use blackbox::scenario::{CONTACT, RESOURCE, Scenario, assert_refusal, assert_rows, op, sql_on};
use blackbox::storage::{MARKETING, Storage, head};
use serde_json::{Value, json};

/// The Group of these tests.
const CREW: &str = "crew";

fn world() -> Scenario {
    two_applications_world()
}

fn write() -> Value {
    sql_on(
        RESOURCE,
        "insert into notes (body) values ('grants-everyone') returning body",
    )
}

/// The key `through` names when `user` reads through `viewer`: from the
/// Operation log entry of an allowed read.
fn read_through(s: &Scenario, user: &User) -> Option<String> {
    let (response, read) = s.one(user, "viewer", &op("query", &who()));
    assert_rows(
        &read,
        &["who"],
        &json!([[s.db.reader.role]]),
        &format!("{} reads", user.id),
    );
    through_key(&s.entry_of(&response), &format!("{}'s read", user.id))
}

/// The key `through` names when `user` is refused a write it holds less
/// than, and `held`.
fn refused_write(s: &Scenario, user: &User) -> (Option<String>, Value) {
    let (_, refused) = s.one(user, "board", &op("execute", &write()));
    let refusal = &refused["refused"]["refusal"];
    assert_eq!(refusal["reason"], "no-grant", "{refused}");
    (
        through_key(refusal, &format!("{}'s refusal", user.id)),
        refusal["held"].clone(),
    )
}

#[test]
fn read_to_everyone_lets_a_user_in_no_group_read_through_everyone() {
    let s = world();
    let answer = set_ok(&s.admin(), RESOURCE, &Holder::Everyone, "read");
    assert_eq!(
        keys_of(&answer),
        ["access", "changed", "everyone", "resource", "was"],
        "{answer}"
    );
    assert_eq!(answer["everyone"], true);
    let nobody = nogroups();
    assert_eq!(read_through(&s, &nobody).as_deref(), Some("everyone"));
    let (_, refused) = s.one(&nobody, "board", &op("execute", &write()));
    assert_refusal(
        &refused,
        "no-grant",
        &json!({
            "resource": RESOURCE, "user": nobody.id, "needed": "write", "held": "read",
            "through": { "everyone": true }, "contact": CONTACT,
        }),
        "a write by a User reached by everyone's read",
    );
    let mine = s.vm.api_as(&nobody).get_resource(RESOURCE);
    assert_eq!(mine.json()["your_access"], "read", "{}", mine.describe());
}

#[test]
fn the_highest_decides_and_through_names_the_one_that_decides() {
    let s = world();
    set_ok(&s.admin(), RESOURCE, &Holder::Everyone, "read");
    set_ok(&s.admin(), RESOURCE, &Holder::group(CREW), "structure");
    set_ok(&s.admin(), RESOURCE, &Holder::group("alpha"), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::user(&wes().id), "read");
    // Own, a Group and everyone all at `read`: their own is named.
    let wes_in_both = wes().in_groups(&[CREW, "alpha"]);
    assert_eq!(
        read_through(&s, &wes_in_both).as_deref(),
        Some(format!("user:{}", wes().id).as_str()),
        "equal levels: the person's own first"
    );
    // A Group and everyone at `read`: the Group is named.
    let member = wyn().in_groups(&["alpha", CREW]);
    assert_eq!(
        read_through(&s, &member).as_deref(),
        Some("group:alpha"),
        "equal levels: a Group's before everyone's"
    );
    // A lower Group's and everyone's `read`: everyone's decides.
    let crew_only = wyn().in_groups(&[CREW]);
    assert_eq!(
        read_through(&s, &crew_only).as_deref(),
        Some("everyone"),
        "the highest decides"
    );
    let (through, held) = refused_write(&s, &crew_only);
    assert_eq!(
        (through.as_deref(), held),
        (Some("everyone"), json!("read"))
    );
    // A higher Group's: it decides over everyone's and own.
    set_ok(&s.admin(), RESOURCE, &Holder::group(CREW), "write");
    let (_, wrote) = s.one(&wes_in_both, "board", &op("execute", &write()));
    assert!(wrote["ok"].is_object(), "write through crew: {wrote}");
    let (response, _) = s.one(&wes_in_both, "board", &op("execute", &write()));
    assert_eq!(
        through_key(&s.entry_of(&response), "the write's entry").as_deref(),
        Some("group:crew"),
        "the Grant that let it through"
    );
}

#[test]
fn write_to_everyone_without_confirm_is_409_confirmation_needed_and_changes_nothing() {
    let s = world();
    let answer = set(&s.admin(), RESOURCE, &Holder::Everyone, "write");
    assert_api_error(&answer, 409, "confirmation-needed");
    let error = &answer.json()["error"];
    assert_eq!(error["resource"], RESOURCE, "{error}");
    assert_eq!(error["confirm"], RESOURCE, "the text to type: {error}");
    let page = error["page"].as_str().unwrap_or_default();
    assert!(
        page.starts_with("https://dashboard.")
            && page.ends_with(&format!("/admin/resources/{RESOURCE}/everyone-write")),
        "the whole address of the Dashboard's page that asks: {page:?}"
    );
    let message = error["message"].as_str().unwrap_or_default();
    assert!(
        message.contains(&format!(
            "vibe admin grant {RESOURCE} --everyone --access write"
        )),
        "the message names the command at a terminal: {message:?}"
    );
    assert!(
        grants_on(&s.admin(), RESOURCE).is_empty(),
        "nothing changed"
    );
    // A wrong name is the same.
    for wrong in ["", "DEVOPS", "devops ", "yes", "true"] {
        let answer = set_everyone_confirmed(&s.admin(), RESOURCE, "write", wrong);
        assert_api_error(&answer, 409, "confirmation-needed");
    }
    assert!(
        grants_on(&s.admin(), RESOURCE).is_empty(),
        "nothing changed"
    );
    assert!(
        records_waited(&s.vm, "grant-set", 0).is_empty(),
        "no `grant-set` for what was not made"
    );
}

#[test]
fn write_to_everyone_with_the_name_is_made_and_on_record_and_asked_again_every_time() {
    let s = world();
    let answer = set_everyone_confirmed(&s.admin(), RESOURCE, "write", RESOURCE);
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(answer.json()["changed"], true);
    assert_eq!(
        grants_on(&s.admin(), RESOURCE),
        [("everyone".to_owned(), "write".to_owned())]
    );
    let records = records_waited(&s.vm, "grant-set", 1);
    let record = records
        .iter()
        .find(|r| holder_key(r).as_deref() == Some("everyone"))
        .unwrap_or_else(|| panic!("a `grant-set` for everyone: {records:?}"));
    assert_eq!(record["confirmed"], true, "{record}");
    assert_eq!(record["access"], "write", "{record}");
    // A User in no Group writes.
    let (_, wrote) = s.one(&nogroups(), "board", &op("execute", &write()));
    assert!(wrote["ok"].is_object(), "{wrote}");
    // Asked every time, also when everyone holds `write` already.
    let again = set(&s.admin(), RESOURCE, &Holder::Everyone, "write");
    assert_api_error(&again, 409, "confirmation-needed");
    // `read` and `structure` to everyone need none, and are ordinary.
    let lower = set_ok(&s.admin(), RESOURCE, &Holder::Everyone, "read");
    assert_eq!(lower["was"], "write", "{lower}");
    let records = records_waited(&s.vm, "grant-set", 2);
    assert_eq!(records.len(), 2, "two `grant-set` records: {records:?}");
    let record = records
        .iter()
        .find(|r| r["access"] == "read")
        .unwrap_or_else(|| panic!("a `grant-set` of `read` to everyone: {records:?}"));
    assert!(
        record.get("confirmed").is_none_or(|c| c != &json!(true)),
        "a `read` to everyone is no confirmed one: {record}"
    );
}

/// CONTRACT.md, "The program's log" (which records `VIBE_LOG` writes) and
/// "Grants in full": `grant-set` for `write` to everyone is at level
/// `warn`, an ordinary Grant at `info`; with `VIBE_LOG=warn` only the first
/// is written.
#[test]
fn with_vibe_log_warn_the_confirmed_write_to_everyone_is_written_and_a_plain_grant_is_not() {
    let s = Scenario::start_with(&blackbox::VmOptions::new().env("VIBE_LOG", "warn"));
    s.register(RESOURCE);
    set_ok(&s.admin(), RESOURCE, &Holder::group("sre"), "read");
    let made = set_everyone_confirmed(&s.admin(), RESOURCE, "write", RESOURCE);
    assert_eq!(made.status, 200, "{}", made.describe());
    let records = records_waited(&s.vm, "grant-set", 1);
    let [record] = records.as_slice() else {
        panic!("only the confirmed `grant-set` is written at `warn`: {records:?}");
    };
    assert_eq!(holder_key(record).as_deref(), Some("everyone"), "{record}");
    assert_eq!(record["confirmed"], true, "{record}");
    assert_eq!(record["access"], "write", "{record}");
}

#[test]
fn confirm_with_another_holder_or_level_is_400_malformed() {
    let s = world();
    for body in [
        json!({ "group": CREW, "access": "write", "confirm": RESOURCE }),
        json!({ "user": "wes", "access": "write", "confirm": RESOURCE }),
        json!({ "email": "a@example.test", "access": "write", "confirm": RESOURCE }),
        json!({ "everyone": true, "access": "read", "confirm": RESOURCE }),
        json!({ "everyone": true, "access": "structure", "confirm": RESOURCE }),
    ] {
        let answer = s
            .admin()
            .post(&format!("/v1/resources/{RESOURCE}/grants"), &body);
        assert_api_error(&answer, 400, "malformed");
    }
    // `not-found` before it.
    let answer = set(&s.admin(), "no-such-resource", &Holder::Everyone, "write");
    assert_api_error(&answer, 404, "not-found");
    assert!(
        grants_on(&s.admin(), RESOURCE).is_empty(),
        "nothing changed"
    );
}

#[test]
fn revoking_everyone_s_grant_leaves_each_person_their_own_and_their_groups() {
    let s = world();
    set_everyone_confirmed(&s.admin(), RESOURCE, "write", RESOURCE).expect_status(200);
    set_ok(&s.admin(), RESOURCE, &Holder::user(&wes().id), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::group(CREW), "structure");
    let answer = revoke(&s.admin(), RESOURCE, &Holder::Everyone);
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(
        keys_of(&body),
        ["changed", "everyone", "resource", "was"],
        "{body}"
    );
    assert_eq!(body["was"], "write");
    assert_eq!(
        read_through(&s, &wes()).as_deref(),
        Some(format!("user:{}", wes().id).as_str())
    );
    let (through, held) = refused_write(&s, &wyn().in_groups(&[CREW]));
    assert_eq!(
        (through.as_deref(), held),
        (Some("group:crew"), json!("structure"))
    );
    let (through, held) = refused_write(&s, &nogroups());
    assert_eq!(
        (through, held),
        (None, Value::Null),
        "nothing reaches them now"
    );
    let revoked = records_waited(&s.vm, "grant-revoked", 1);
    assert!(
        revoked
            .iter()
            .any(|r| r["everyone"] == true && r.get("group").is_none()),
        "`grant-revoked` with `everyone`: {revoked:?}"
    );
}

#[test]
fn the_listing_is_everyone_then_groups_then_people_then_pending_addresses() {
    let s = world();
    for (holder, access) in [
        (Holder::user("zed"), "read"),
        (Holder::email("b@example.test"), "read"),
        (Holder::group("beta"), "write"),
        (Holder::user("abe"), "structure"),
        (Holder::email("a@example.test"), "write"),
        (Holder::Everyone, "read"),
        (Holder::group("Alpha"), "read"),
    ] {
        set_ok(&s.admin(), RESOURCE, &holder, access);
    }
    let want: Vec<(String, String)> = [
        ("everyone", "read"),
        ("group:Alpha", "read"),
        ("group:beta", "write"),
        ("user:abe", "structure"),
        ("user:zed", "read"),
        ("email:a@example.test", "write"),
        ("email:b@example.test", "read"),
    ]
    .iter()
    .map(|(k, a)| ((*k).to_owned(), (*a).to_owned()))
    .collect();
    assert_eq!(grants_on(&s.admin(), RESOURCE), want, "GET .../grants");
    let target = format!("/v1/admin/resources/{RESOURCE}");
    let answer = s.admin().get(&target);
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(
        blackbox::holders::listed(&answer.json()["grants"]),
        want,
        "the same entries in the same order in {target}"
    );
    let entry = &s.admin().list_grants(RESOURCE).json()["grants"][0];
    assert_eq!(
        keys_of(entry),
        ["access", "everyone", "granted_at", "granted_by"],
        "{entry}"
    );
    let pending = &s.admin().list_grants(RESOURCE).json()["grants"][5];
    assert_eq!(
        keys_of(pending),
        ["access", "email", "granted_at", "granted_by", "pending"],
        "{pending}"
    );
}

#[test]
fn the_grants_of_everyone_are_answered_by_everyone_true() {
    let s = world();
    s.register("second");
    set_ok(&s.admin(), RESOURCE, &Holder::Everyone, "read");
    set_ok(&s.admin(), "second", &Holder::Everyone, "structure");
    set_ok(&s.admin(), RESOURCE, &Holder::group("everyone"), "write");
    let answer = grants_of(&s.admin(), &Holder::Everyone);
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(keys_of(&body), ["everyone", "grants"], "{body}");
    let resources: Vec<(&str, &str)> = body["grants"]
        .as_array()
        .map(|g| {
            g.iter()
                .map(|e| {
                    (
                        e["resource"].as_str().unwrap_or(""),
                        e["access"].as_str().unwrap_or(""),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        resources,
        [(RESOURCE, "read"), ("second", "structure")],
        "by Resource's name; a Group named `everyone` is another holder"
    );
}

#[test]
fn the_thousand_counts_every_kind_of_grant() {
    let s = world();
    fill_grants(&s.vm, RESOURCE, 0, MAX_GRANTS - 3, "read");
    set_ok(&s.admin(), RESOURCE, &Holder::user("p1"), "read");
    set_ok(
        &s.admin(),
        RESOURCE,
        &Holder::email("p2@example.test"),
        "read",
    );
    set_ok(&s.admin(), RESOURCE, &Holder::Everyone, "read");
    for holder in [
        Holder::group("one-more"),
        Holder::user("one-more"),
        Holder::email("one-more@example.test"),
    ] {
        assert_api_error(&set(&s.admin(), RESOURCE, &holder, "read"), 409, "too-many");
    }
    // One that holds a Grant is changed all the same.
    let changed = set_ok(&s.admin(), RESOURCE, &Holder::user("p1"), "write");
    assert_eq!(changed["was"], "read", "{changed}");
}

#[test]
fn on_a_storage_resource_write_to_everyone_needs_the_confirmation_and_structure_is_malformed() {
    let s = Storage::ready();
    let answer = set(&s.admin(), MARKETING, &Holder::Everyone, "write");
    assert_api_error(&answer, 409, "confirmation-needed");
    for holder in [Holder::Everyone, Holder::user("wes")] {
        assert_api_error(
            &set(&s.admin(), MARKETING, &holder, "structure"),
            400,
            "malformed",
        );
    }
    let made = set_everyone_confirmed(&s.admin(), MARKETING, "read", MARKETING);
    assert_api_error(&made, 400, "malformed");
    set_ok(&s.admin(), MARKETING, &Holder::Everyone, "read");
    let (_, answer) = s.one(
        &nogroups(),
        blackbox::storage::VIEWER,
        &head(MARKETING, "nothing.txt"),
    );
    // `storage.head` of a key no file has answers `{ ok: null }`
    // (CONTRACT.md, the operations' table): an answer, not a refusal.
    assert_eq!(
        answer,
        json!({ "ok": null }),
        "a User in no Group reads through everyone's Grant: {answer}"
    );
}
