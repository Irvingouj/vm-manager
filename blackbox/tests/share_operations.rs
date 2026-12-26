//! An Application's share of the operations under way (CONTRACT.md,
//! "Limits per request: An Application's share of the operations under
//! way"): the program runs at most 256 operations at once on databases and
//! Storage; one Application's share is 64; an operation past its share
//! waits up to 5 seconds for a place of the share and is then `unavailable`
//! with no Operation log entry, `share-full` `operations` in the program's
//! log (no `operations-busy`); past the program's 256, `unavailable` after
//! about 5 seconds with `operations-busy`.
//!
//! How the 64 are held: each a `select 1 as one from pg_sleep(8)` on a
//! shared database, all running at once, none waiting for a connection, so
//! that none gives its place back before the 65th has waited its 5
//! seconds (a statement waiting for a connection would give its place back
//! at its own 5 seconds, before the 65th's wait ends). A Resource's read
//! connections are 8 (seen in `limits_races.rs`: 8 of 256 `pg_sleep(8)`
//! on one Resource ran, the others waited for a connection): so the
//! program has the shared database registered as 8 Resources for each
//! Application at its share (`ops_r0`, `ops_r1`, ...), and an Application
//! holds 8 statements on each of its 8, in 8 requests of 8 made together.
//! The 65th, and B's statement, are on the Application's own database,
//! whose connections are free: so the 65th would be served at once if
//! nothing but the share held it. An authorized Storage call waits on
//! the same share. A refusal still gets its entry while the share is full.
//!
//! One program at a time ([`locked`]). Red now (stage C is not built):
//! nothing bounds one Application's operations, so A's 65th is served at
//! once. Worst case while red: 4 × 64 statements of 8 s on 256 connections
//! of the harness's Postgres (its `max_connections` is 500); no memory to
//! speak of.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::VmOptions;
use blackbox::memory_cap::locked;
use blackbox::operations_share::{Fill, assert_held_answered, hold_64, start};
use blackbox::own_database::version_body_with_migrations;
use blackbox::people::{installer, wanda};
use blackbox::records::event;
use blackbox::scenario::{Expected, READERS, RESOURCE, WRITERS, assert_entry, assert_refusal};
use blackbox::storage::{MARKETING, Place, storage_body};
use blackbox::transactions::{FIXTURE, Target, Txs, VIEWER, migrations, outside, step, together};
use blackbox::{Response, fixture_bundle};
use serde_json::{Value, json};

/// The own database, as the Application.
const OWN: Target<'static> = Target::Own("application");

/// One statement of `application` that would end at once, on its own
/// database: its response, its answer, how long it took.
fn one_at_once(t: &Txs, application: &str) -> (Response, Value, Duration) {
    timed_step(t, application, outside("query", OWN, "select 1 as one"))
}

fn timed_step(t: &Txs, application: &str, operation: Value) -> (Response, Value, Duration) {
    let began = Instant::now();
    let response = t.send(
        &wanda().in_groups(&[WRITERS, READERS]),
        application,
        &[operation],
    );
    let took = began.elapsed();
    let answer = response.json()["answers"][0].clone();
    (response, answer, took)
}

fn records_of(t: &Txs, application: &str, wanted: &str, what: Option<&str>) -> usize {
    t.vm()
        .records()
        .iter()
        .filter(|r| {
            event(r) == wanted
                && r["application"] == application
                && what.is_none_or(|w| r["what"] == w)
        })
        .count()
}

/// Fails unless `answer` is `unavailable` after about 5 seconds and the
/// request has no Operation log entry of it.
fn assert_unavailable_after_5_seconds(
    t: &Txs,
    response: &Response,
    answer: &Value,
    took: Duration,
    context: &str,
) {
    assert_eq!(
        answer["error"]["kind"], "unavailable",
        "{context}: expected `unavailable`, got {answer} after {took:?}"
    );
    assert!(
        took >= Duration::from_secs(4) && took < Duration::from_secs(8),
        "{context}: after about 5 seconds of waiting, took {took:?}"
    );
    let entries = t.entries_of(response);
    assert!(
        entries.is_empty(),
        "{context}: no Operation log entry, got {entries:?}"
    );
}

/// Keep the same SQL Resources and migrations when adding a readable Storage Resource.
fn add_storage(t: &Txs, application: &str, resources: &[String], place: &Place) {
    let dir = place.root().join(MARKETING);
    std::fs::create_dir(&dir).unwrap();
    t.scenario
        .admin()
        .create_resource(&storage_body(MARKETING, &dir.to_string_lossy()))
        .expect_status(201);
    t.scenario.grant(MARKETING, READERS, "read");
    let sql: Vec<_> = resources
        .iter()
        .map(|name| (name.as_str(), "read"))
        .collect();
    let mut body = version_body_with_migrations(&fixture_bundle(FIXTURE), &sql, &migrations());
    body["declared_access"]["resources"][MARKETING] = json!({"kind":"storage", "access":"read"});
    t.vm()
        .api_as(&installer())
        .send_version_verified(application, &body)
        .expect_status(201);
}

fn head(resource: &str) -> Value {
    step("storage.head", json!({"resource": resource, "key": "x"}))
}

/// Both operations should be refused even though wanda has a Grant on
/// the database. Neither Resource is in this Application's declaration.
fn refused_pair(t: &Txs, application: &str) -> Response {
    let pair = together(&[
        head("absent"),
        outside("query", Target::Shared(RESOURCE), "select 1 as one"),
    ]);
    let (response, answers, _) = timed_step(t, application, pair);
    assert_refusal(
        &answers[0],
        "not-declared",
        &json!({"resource": "absent", "kind": "storage"}),
        "a refused Storage operation",
    );
    assert_refusal(
        &answers[1],
        "not-declared",
        &json!({"resource": RESOURCE}),
        "a refused query",
    );
    response
}

fn assert_refusals_logged(t: &Txs, application: &str, response: &Response) {
    let entries = t.entries_of(response);
    assert_eq!(
        entries.len(),
        2,
        "both refusals must be logged: {entries:?}"
    );
    let id = response.request_id();
    for (operation, resource) in [("storage.head", "absent"), ("query", RESOURCE)] {
        let entry = entries
            .iter()
            .find(|e| e["operation"] == operation)
            .unwrap();
        assert_entry(
            entry,
            &Expected {
                operation,
                resource: Some(resource),
                version: 2,
                ..Expected::refused(&id, "wanda", application, "not-declared")
            },
            "a refused call must not have run",
        );
    }
}

#[test]
fn the_65th_operation_of_an_application_is_unavailable_after_5_seconds_while_another_is_served() {
    let _lock = locked();
    let place = Place::new("operations");
    let options = VmOptions::new().args_extra(&["--storage-root", &place.root().to_string_lossy()]);
    let Fill {
        t,
        names,
        resources,
    } = start(&options, 1);
    let a = names[0].as_str();
    add_storage(&t, a, &resources[0], &place);
    let refused = thread::scope(|scope| {
        let held = hold_64(scope, &t, a, &resources[0]);
        blackbox::wait::rounds(1, Duration::from_millis(1000), |_| {});
        let (waiting, refused) = thread::scope(|inner| {
            let sixty_fifth = inner.spawn(|| one_at_once(&t, a));
            let storage = inner.spawn(|| timed_step(&t, a, head(MARKETING)));
            // B meanwhile, at once.
            blackbox::wait::rounds(1, Duration::from_millis(300), |_| {});
            let (_, b, b_took) = one_at_once(&t, VIEWER);
            assert!(
                b["ok"].is_object() && b_took < Duration::from_secs(2),
                "B's statement answered at once: {b} after {b_took:?}"
            );
            let refused = refused_pair(&t, a);
            (
                [
                    ("query", sixty_fifth.join().unwrap()),
                    ("storage.head", storage.join().unwrap()),
                ],
                refused,
            )
        });
        for (operation, (response, answer, took)) in waiting {
            println!("A's {operation} was answered {answer} after {took:?}");
            assert_unavailable_after_5_seconds(&t, &response, &answer, took, operation);
        }
        assert_eq!(
            records_of(&t, a, "share-full", Some("operations")),
            1,
            "one `share-full` `operations` for A within a minute"
        );
        assert_eq!(
            records_of(&t, a, "operations-busy", None),
            0,
            "no `operations-busy` for a refusal of the share"
        );
        assert_held_answered(held, "A's 64");
        refused
    });
    let (_, next, _) = one_at_once(&t, a);
    assert!(next["ok"].is_object(), "A's next once its 64 ended: {next}");
    let (response, answer, _) = timed_step(&t, a, head(MARKETING));
    assert_eq!(answer, json!({"ok": null}), "no file at this key");
    let entries = t.entries_of(&response);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["operation"], "storage.head");
    assert_eq!(entries[0]["outcome"], "allowed");
    assert_refusals_logged(&t, a, &refused_pair(&t, a));
    // Check the refusals from the busy period after all 64 statements ended,
    // so a refusal logged beside its answer has had time to become visible.
    assert_refusals_logged(&t, a, &refused);
}

/// Passes now, as far as known before the run: the program's 256 were the
/// program's before this stage.
#[test]
fn four_applications_at_their_share_fill_the_256_and_a_fifths_operation_is_operations_busy() {
    let _lock = locked();
    let Fill {
        t,
        names,
        resources,
    } = start(&VmOptions::new(), 5);
    thread::scope(|scope| {
        let mut held = Vec::new();
        for n in 0..4 {
            held.extend(hold_64(scope, &t, &names[n], &resources[n]));
        }
        blackbox::wait::rounds(1, Duration::from_millis(1500), |_| {});
        let fifth = names[4].as_str();
        let (response, answer, took) = one_at_once(&t, fifth);
        println!("the fifth's statement was answered {answer} after {took:?}");
        assert_unavailable_after_5_seconds(&t, &response, &answer, took, "the fifth's");
        assert!(
            records_of(&t, fifth, "operations-busy", None) >= 1,
            "`operations-busy` for the fifth"
        );
        assert_eq!(
            records_of(&t, fifth, "share-full", None),
            0,
            "no `share-full` for an Application within its share"
        );
        assert_held_answered(held, "the four Applications' 64");
    });
}
