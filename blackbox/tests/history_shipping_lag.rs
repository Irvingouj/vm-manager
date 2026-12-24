//! Shipment waits and the Application's 64 operation places. Block only
//! writers of change_history, so a premature read could return stale data.
//! history_operation.rs covers shipment failure and the single time limit;
//! limits_races.rs covers cancellation during the query itself.

use std::thread;
use std::time::Duration;

use blackbox::admin::{assert_disabled_plain, disable_ok, enable_ok};
use blackbox::history::{APP, history_standard, installed, platform_sql, wait_shipped};
use blackbox::history_reading::{ReadEntry, assert_history_entry, ok_changes, public, write};
use blackbox::own_database::{Own, OwnDatabase, assert_ok, own_execute, own_query};
use blackbox::people::alice;
use blackbox::records::event;
use blackbox::sql::Sql;
use blackbox::{limits, wait};
use serde_json::{Value, json};

const OTHER: &str = "ledger";
const PLACES: usize = 64;

fn block_shipment(own: &Own, db: &OwnDatabase) -> Sql {
    wait_shipped(db);
    let lock = platform_sql(db);
    lock.batch("BEGIN; LOCK TABLE change_history IN SHARE MODE");
    write(
        own,
        APP,
        &alice(),
        "user",
        "insert into things (id, title) select i, 'held' from generate_series(1,64) i",
    );
    wait::until(
        "shipment waiting for the test lock",
        Duration::from_secs(8),
        Duration::from_millis(20),
        || shipment_blocked(&lock).then_some(()),
    );
    lock
}

fn shipment_blocked(lock: &Sql) -> bool {
    lock.value(
        "SELECT EXISTS (
            SELECT FROM pg_locks
            WHERE relation = 'change_history'::regclass
              AND mode = 'RowExclusiveLock' AND NOT granted
              AND pg_backend_pid() = ANY(pg_blocking_pids(pid))
        )::text",
    )
    .as_deref()
        == Some("true")
}

// A single request leaves room for the probes even on a two-core machine.
fn reads(count: usize) -> Value {
    let calls: Vec<_> = (1..=PLACES)
        .cycle()
        .take(count)
        .map(|id| public("user", "things", &json!({"key":{"id":id}})))
        .collect();
    json!({"mode":"together", "calls":calls})
}

fn history_entries(own: &Own) -> Vec<Value> {
    // Own::log requests 1,000 entries; the default page only holds 100.
    own.log()
        .into_iter()
        .filter(|e| e["application"] == APP && e["operation"] == "history")
        .collect()
}

fn assert_admitted_reads(answers: &[Value], count: usize) {
    assert_eq!(answers.len(), count);
    for (index, answer) in answers.iter().enumerate() {
        let changes = ok_changes(answer, "admitted read");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["key"], json!({"id":index % PLACES + 1}));
    }
}

#[test]
fn outstanding_history_is_bounded_per_application_and_recovers_after_shipment() {
    let (own, db) = installed();
    wait_shipped(&own.install(OTHER, &history_standard()));
    thread::scope(|scope| {
        let lock = block_shipment(&own, &db);
        // Two groups of 64, each asking for the same 64 committed rows.
        let held =
            scope.spawn(|| own.run_body(&alice(), APP, &reads(128), Duration::from_secs(20)));
        let started = waiting(&own, &lock, 128);
        assert!(
            !own.vm
                .records()
                .iter()
                .any(|r| event(r) == "operations-busy")
        );
        let excess = scope.spawn(|| interruptible_read(&own));
        wait::until(
            "the 129th read refused before admission",
            Duration::from_secs(8),
            Duration::from_millis(20),
            || {
                let count = history_entries(&own).len();
                assert_eq!(count, 128, "the 129th read must not start an entry");
                excess.is_finished().then_some(())
            },
        );
        let response = excess.join().unwrap();
        response.expect_status(200);
        assert_eq!(
            response.json()["answers"],
            json!([{"error":{"kind":"unavailable"}}])
        );
        assert!(own.entries_of(&response).is_empty());
        own.vm
            .wait_for_record("operations-busy for the excess read", |r| {
                event(r) == "operations-busy"
                    && r["application"] == APP
                    && r["own_database"] == true
                    && r.get("resource").is_some_and(Value::is_null)
            });

        write(
            &own,
            OTHER,
            &alice(),
            "user",
            "insert into things (id, title) values (1, 'other')",
        );
        let other =
            scope.spawn(|| own.run_body(&alice(), OTHER, &reads(1), Duration::from_secs(20)));
        let admitted = wait::until(
            "the other Application's history admitted",
            Duration::from_secs(8),
            Duration::from_millis(20),
            || {
                own.log()
                    .into_iter()
                    .find(|e| e["application"] == OTHER && e["operation"] == "history")
            },
        );
        assert_eq!(admitted["outcome"], "unfinished");
        assert_eq!(waiting(&own, &lock, 128), started);
        lock.batch("ROLLBACK");

        let (response, answers) = other.join().unwrap();
        assert_eq!(ok_changes(&answers[0], OTHER).len(), 1);
        let entry = own.entry_of(&response);
        assert_eq!(entry["id"], admitted["id"]);
        let expected = ReadEntry::allowed("user", "public", "things", 1);
        assert_history_entry(
            &entry,
            &response.request_id(),
            "alice",
            OTHER,
            &expected,
            "other Application",
        );

        let (response, answers) = held.join().unwrap();
        assert_admitted_reads(&answers, 128);
        assert_completed(&own, &started, &response.request_id(), &expected);
    });
    assert_recovered(&own);
}

fn interruptible_read(own: &Own) -> blackbox::Response {
    own.vm
        .request(APP, "/")
        .as_user(&alice())
        .method("POST")
        .json(&reads(1))
        .timeout(Duration::from_secs(20))
        .send()
}

fn waiting(own: &Own, lock: &Sql, count: usize) -> Vec<Value> {
    let entries = wait::poll_until(
        Duration::from_secs(8),
        Duration::from_millis(20),
        || history_entries(own),
        |entries| entries.len() >= count,
    );
    assert_eq!(entries.len(), count, "reads started: {entries:?}");
    assert!(
        entries.iter().all(|e| e["outcome"] == "unfinished"),
        "{entries:?}"
    );
    assert!(shipment_blocked(lock));
    entries
}

fn assert_completed(own: &Own, started: &[Value], request: &str, want: &ReadEntry<'_>) {
    let entries = wait::poll_until(
        Duration::from_secs(3),
        Duration::from_millis(20),
        || history_entries(own),
        |entries| entries.iter().all(|e| e["outcome"] != "unfinished"),
    );
    assert_eq!(entries.len(), started.len());
    for before in started {
        let entry = entries
            .iter()
            .find(|e| e["id"] == before["id"])
            .expect("complete the original entry");
        assert_history_entry(entry, request, "alice", APP, want, "after shipment wait");
    }
}

fn assert_recovered(own: &Own) {
    let (response, answers) = own.run_body(&alice(), APP, &reads(1), Duration::from_secs(20));
    assert_eq!(ok_changes(&answers[0], "retry").len(), 1);
    assert_history_entry(
        &own.entry_of(&response),
        &response.request_id(),
        "alice",
        APP,
        &ReadEntry::allowed("user", "public", "things", 1),
        "retry",
    );
}

#[test]
fn all_shipment_waits_leave_room_for_writes_and_plain_statements() {
    let (own, db) = installed();
    wait_shipped(&own.install(OTHER, &history_standard()));
    thread::scope(|scope| {
        let lock = block_shipment(&own, &db);
        let read =
            scope.spawn(|| own.run_body(&alice(), APP, &reads(PLACES), Duration::from_secs(20)));
        let started = waiting(&own, &lock, PLACES);
        for app in [OTHER, APP] {
            let calls = [
                own_query("user", "select 1"),
                own_execute(
                    "user",
                    "insert into things (id,title) values (100, 'during')",
                ),
            ];
            let (response, answers) = own.run_body(
                &alice(),
                app,
                &json!({"mode":"together","calls":calls}),
                Duration::from_secs(20),
            );
            assert_eq!(answers.len(), 2);
            for answer in &answers {
                assert_ok(answer, app);
            }
            let entries = own.entries_of(&response);
            assert_eq!(entries.len(), 2);
            assert!(
                entries.iter().all(|e| e["outcome"] == "allowed"),
                "{entries:?}"
            );
        }
        assert_eq!(waiting(&own, &lock, PLACES), started);
        lock.batch("ROLLBACK");
        let (response, answers) = read.join().unwrap();
        assert_admitted_reads(&answers, PLACES);
        assert_completed(
            &own,
            &started,
            &response.request_id(),
            &ReadEntry::allowed("user", "public", "things", 1),
        );
    });
    wait_shipped(&db);
    for record in own.vm.records() {
        assert!(
            !matches!(event(&record), "share-full" | "operations-busy"),
            "{record}"
        );
    }
}

#[test]
fn disabling_during_shipment_ends_the_authorized_read_even_after_reenable() {
    let (own, db) = installed();
    let lock = block_shipment(&own, &db);
    thread::scope(|scope| {
        let read = scope.spawn(|| interruptible_read(&own));
        let started = waiting(&own, &lock, 1);
        disable_ok(&own.vm, APP);
        enable_ok(&own.vm, APP);
        lock.batch("ROLLBACK");
        let response = read.join().unwrap();
        assert_disabled_plain(&response, APP, "disable during shipment");
        assert_completed(
            &own,
            &started,
            &response.request_id(),
            &ReadEntry::failed("user", "public", "things", "application-disabled"),
        );
    });
    assert_recovered(&own);
}

#[test]
fn a_request_deadline_completes_the_read_while_shipping_is_still_blocked() {
    let (own, db) = installed();
    let lock = block_shipment(&own, &db);
    limits::set(&own.vm, "request-time", 2);
    thread::scope(|scope| {
        let read = scope.spawn(|| interruptible_read(&own));
        let started = waiting(&own, &lock, 1);
        let response = read.join().unwrap();
        limits::assert_ended_at(&response, "time", None);
        assert_completed(
            &own,
            &started,
            &response.request_id(),
            &ReadEntry::failed("user", "public", "things", "request-ended"),
        );
        assert!(shipment_blocked(&lock));
    });
    lock.batch("ROLLBACK");
    limits::put_back(&own.vm, "request-time");
    assert_recovered(&own);
}
