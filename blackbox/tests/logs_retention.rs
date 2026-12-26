//! Logs belong to one Application through failed writes and name reuse.
//! Keep the same installation running so pending counts survive deletion.

use std::time::Duration;

use blackbox::admin::{self, expire_board, logged, platform_sql};
use blackbox::api::{assert_served_by, marked_bundle};
use blackbox::logs::{encode, page, wait_for_entry};
use blackbox::people::{alice, bob};
use blackbox::sql::Sql;
use blackbox::{Vm, wait};
use serde_json::Value;

const APP: &str = "board";
const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);

fn request(vm: &Vm, marker: &str) -> String {
    let answer = vm.get_as(&bob(), APP, "/");
    assert_served_by(vm, &answer, APP, marker, 1);
    answer.request_id()
}

fn kept(vm: &Vm, marker: &str) -> Value {
    wait_for_entry(&vm.api_as(&alice()), APP, &request(vm, marker)).0
}

fn reject_next_write(sql: &Sql) {
    // Stop before inserting a row or checking its foreign key: cleanup
    // must be free to delete the old Application while this writer waits.
    // nextval survives rollback, so queued writes need no intervening DDL.
    sql.batch(
        "CREATE SEQUENCE log_attempt;
         CREATE FUNCTION reject_log() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF nextval('log_attempt') = 1 THEN
             PERFORM pg_advisory_xact_lock(51001);
             RAISE EXCEPTION 'fixture rejected log entry';
           END IF;
           RETURN NULL;
         END $$;
         CREATE TRIGGER reject_log BEFORE INSERT ON log_entries
         FOR EACH STATEMENT EXECUTE FUNCTION reject_log()",
    );
}

fn finish_failure(vm: &Vm) {
    let event = wait::until("failed Logs write", WAIT, POLL, || {
        logged(vm, "log-entries-unwritten").into_iter().next()
    });
    assert_eq!(event["entries"], 1, "{event}");
    assert!(
        event["error"]
            .as_str()
            .unwrap()
            .contains("fixture rejected log entry"),
        "{event}"
    );
}

#[test]
fn the_same_application_reports_a_failed_write_once() {
    let vm = admin::start_with_board();
    let sql = platform_sql(&vm);
    reject_next_write(&sql);
    let lost = request(&vm, "one");
    finish_failure(&vm);
    let first = kept(&vm, "one");
    let second = kept(&vm, "one");
    assert_ne!(first["request"], lost);
    assert_eq!(first["dropped_before"], 1);
    assert_eq!(second["dropped_before"], 0);
    assert_eq!(page(&vm.api_as(&alice()), APP, "").entries, [first, second]);
}

fn waiting_writer(sql: &Sql) -> Option<String> {
    sql.value(
        "SELECT pid || ':' || virtualtransaction FROM pg_locks
         WHERE locktype='advisory' AND objid=51001 AND NOT granted
           AND database=(SELECT oid FROM pg_database WHERE datname=current_database())",
    )
}

fn hold_write(vm: &Vm, sql: &Sql) -> String {
    sql.batch("SELECT pg_advisory_lock(51001)");
    request(vm, "one");
    wait::until("old Logs insert", WAIT, POLL, || waiting_writer(sql))
}

fn release_after_request(vm: &Vm, sql: &Sql, writer: String, marker: &str) -> Value {
    let queued = request(vm, marker);
    let owner = vm.api_as(&alice());
    let query = format!("?request={}", encode(&queued));
    assert!(page(&owner, APP, &query).entries.is_empty());
    assert_eq!(waiting_writer(sql), Some(writer));
    assert!(logged(vm, "log-entries-unwritten").is_empty());
    sql.batch("SELECT pg_advisory_unlock(51001)");
    finish_failure(vm);
    wait_for_entry(&owner, APP, &queued).0
}

#[test]
fn an_already_queued_entry_of_the_same_application_reports_the_failure_once() {
    let vm = admin::start_with_board();
    let sql = platform_sql(&vm);
    reject_next_write(&sql);
    let writer = hold_write(&vm, &sql);
    let first = release_after_request(&vm, &sql, writer, "one");
    let second = kept(&vm, "one");
    assert_eq!(first["dropped_before"], 1, "{first}");
    assert_eq!(second["dropped_before"], 0, "{second}");
    assert_eq!(page(&vm.api_as(&alice()), APP, "").entries, [first, second]);
}

#[derive(Clone, Copy)]
enum Failure {
    BeforeDeletion,
    AfterReplacementRequest,
}

fn reuse(failure: Failure) {
    let vm = admin::start_with_board();
    let sql = platform_sql(&vm);
    let old_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    let retired = format!(":{old_id}:board");
    let owner = vm.api_as(&alice());
    let cursor = kept(&vm, "one");
    let old = kept(&vm, "one");
    let after = format!("?after={}", encode(cursor["id"].as_str().unwrap()));
    let by_id = format!("?request={}", encode(old["request"].as_str().unwrap()));
    for query in [&after, &by_id] {
        assert_eq!(page(&owner, APP, query).entries, std::slice::from_ref(&old));
    }

    reject_next_write(&sql);
    let pending = match failure {
        Failure::BeforeDeletion => {
            request(&vm, "one");
            finish_failure(&vm);
            None
        }
        Failure::AfterReplacementRequest => Some(hold_write(&vm, &sql)),
    };
    expire_board(&vm, &sql);
    owner.create_with_bundle(APP, &marked_bundle("replacement"));
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM applications WHERE id={old_id} OR name='{retired}'"
        ))
        .as_deref(),
        Some("0"),
        "the expired Application row or a quarantined copy remains"
    );
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM log_entries WHERE application_id={old_id}"
        ))
        .as_deref(),
        Some("0"),
        "the expired Application's Logs remain"
    );
    let first = match pending {
        Some(writer) => release_after_request(&vm, &sql, writer, "replacement"),
        None => kept(&vm, "replacement"),
    };
    let second = kept(&vm, "replacement");
    let new = [first, second];
    assert!(page(&owner, APP, &by_id).entries.is_empty());
    for query in ["", &after] {
        assert_eq!(page(&owner, APP, query).entries, new);
    }
    for entry in new {
        assert_eq!(entry["dropped_before"], 0, "{entry}");
    }
}

#[test]
fn a_replacement_does_not_inherit_an_earlier_failed_write() {
    reuse(Failure::BeforeDeletion);
}

#[test]
fn a_replacement_does_not_inherit_a_write_that_fails_after_its_first_request() {
    reuse(Failure::AfterReplacementRequest);
}
