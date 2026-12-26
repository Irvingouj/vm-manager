//! Delete during each wait in a history read, then reuse the name in the
//! same running installation. Worst case while red: 64 eight-second sleeps
//! on the fixture's shared database and one blocked history read.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::admin::IN_FLIGHT_ALLOWED;
use blackbox::history::{outbox_count, platform_sql, wait_shipped, wait_shipped_within};
use blackbox::history_reading::{ReadEntry, assert_history_entry, column_values, ok_changes};
use blackbox::history_shipping::count_with;
use blackbox::memory_cap::locked;
use blackbox::operations_share::{hold_64, start};
use blackbox::own_database::{OwnDatabase, assert_ok, literal};
use blackbox::people::{alice, installer};
use blackbox::sql::Sql;
use blackbox::transactions::{APP, Target, Txs, install, outside, step};
use blackbox::{Response, VmOptions, assert_api_error, wait};
use serde_json::{Value, json};

const POLL: Duration = Duration::from_millis(20);
const WAIT: Duration = Duration::from_secs(5);

fn mark(t: &Txs, app: &str, key: &str, marker: &str) {
    let insert = outside(
        "execute",
        Target::Own("user"),
        &format!(
            "INSERT INTO stash(k,v) VALUES ({},{})",
            literal(key),
            literal(marker)
        ),
    );
    let (_, answers) = t.run(&alice(), app, &[insert]);
    assert_ok(&answers[0], marker);
}

fn read_stash(t: &Txs, app: &str) -> Response {
    t.send(
        &alice(),
        app,
        &[step(
            "history",
            json!({"own":true,"as":"user","schema":"public","table":"stash"}),
        )],
    )
}

fn check_generation(t: &Txs, app: &str, marker: &str) {
    mark(t, app, "same-key", marker);
    let response = read_stash(t, app);
    let changes = ok_changes(&response.expect_status(200).json()["answers"][0], marker);
    assert_eq!(column_values(&changes, 1), [json!(marker)]);
    assert_history_entry(
        &t.entries_of(&response)[0],
        &response.request_id(),
        "alice",
        app,
        &ReadEntry::allowed("user", "public", "stash", 1),
        marker,
    );
}

fn delete_during_read(t: &Txs, app: &str, synchronized: impl FnOnce()) -> Value {
    thread::scope(|scope| {
        let pending = scope.spawn(|| (read_stash(t, app), Instant::now()));
        let original = wait::until("history started", WAIT, POLL, || {
            t.log().into_iter().find(|e| {
                e["application"] == app
                    && e["operation"] == "history"
                    && e["outcome"] == "unfinished"
            })
        });
        synchronized();
        assert!(!pending.is_finished());
        t.vm()
            .api_as(&installer())
            .post(
                &format!("/v1/applications/{app}/delete"),
                &json!({"confirm":app}),
            )
            .expect_status(200);
        let deleted = Instant::now();
        let (response, ended) = pending.join().unwrap();
        assert!(ended.saturating_duration_since(deleted) <= IN_FLIGHT_ALLOWED);
        assert!(
            matches!(response.status, 404 | 503),
            "{}",
            response.describe()
        );
        assert!(!response.text().contains("old-marker"));
        assert!(!response.text().contains("changes"));
        let entries = wait::poll_until(
            WAIT,
            POLL,
            || t.entries_of(&response),
            |entries| entries.iter().any(|e| e["outcome"] != "unfinished"),
        );
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0]["id"], original["id"]);
        assert_history_entry(
            &entries[0],
            &response.request_id(),
            "alice",
            app,
            &ReadEntry::failed("user", "public", "stash", "application-disabled"),
            "deleted during history",
        );
        entries.into_iter().next().unwrap()
    })
}

fn accelerate_expiry(sql: &Sql, app: &str) -> String {
    let name = literal(app);
    let backdate = if sql
        .value(
            "SELECT 1 FROM information_schema.columns
             WHERE table_name='applications' AND column_name='deleted_at'",
        )
        .is_some()
    {
        "deleted_at = deleted_at - interval '31 days',"
    } else {
        ""
    };
    sql.value(&format!(
        "UPDATE applications SET {backdate} expires_at=expires_at - interval '31 days'
         WHERE name={name} AND expires_at > now() RETURNING id"
    ))
    .unwrap()
}

fn check_reuse(t: &Txs, db: &OwnDatabase, id: &str, cancelled: &Value) {
    let app = &db.application;
    let sql = platform_sql(db);
    let name = literal(app);
    wait::until(
        "cleanup releases the name without restart",
        Duration::from_secs(30),
        Duration::from_millis(100),
        || {
            sql.value(&format!("SELECT 1 FROM applications WHERE name={name}"))
                .is_none()
                .then_some(())
        },
    );
    assert!(
        sql.value(&format!(
            "SELECT 1 FROM pg_database WHERE datname={}",
            literal(&db.name)
        ))
        .is_none()
    );
    assert_eq!(count_with(&sql, app, "true"), 0);
    install(t.vm(), app, &[]);
    check_generation(t, app, "new-marker");
    let retired = format!(":{id}:{app}");
    assert_eq!(
        count_with(&sql, &retired, "true"),
        0,
        "the expired Change history was quarantined instead of deleted"
    );
    assert_eq!(
        count_with(&sql, app, "h.new->>'v'='old-marker'"),
        0,
        "old Change history survived into the replacement"
    );
    assert_eq!(count_with(&sql, app, "h.new->>'v'='new-marker'"), 1);
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history WHERE application LIKE ':%'")
            .as_deref(),
        Some("0")
    );
    assert!(t.log().contains(cancelled));
}

fn blocked(lock: &Sql, table: &str) -> Vec<String> {
    lock.batch(&format!(
        "SELECT pid || ':' || virtualtransaction FROM pg_locks WHERE relation='{table}'::regclass
         AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
         AND mode='AccessShareLock' AND NOT granted
         AND pg_backend_pid()=ANY(pg_blocking_pids(pid))"
    ))
    .into_iter()
    .flatten()
    .flatten()
    .collect()
}

fn delete_under_lock(lock: Sql, table: &str, bound: Duration, t: &Txs) {
    // Keep expiry in its own committed session. During the platform lock,
    // even an observer's count of Change history would block.
    let sql = platform_sql(&t.own);
    assert_eq!(count_with(&sql, APP, "h.table_name='stash'"), 1);
    lock.batch(&format!(
        "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
    ));
    let mut started = Vec::new();
    let mut deadline = None;
    let cancelled = delete_during_read(t, APP, || {
        started = wait::until("blocked history statement", WAIT, POLL, || {
            let waiting = blocked(&lock, table);
            (!waiting.is_empty()).then_some(waiting)
        });
        deadline = Some(Instant::now() + bound + Duration::from_secs(3));
    });
    let id = accelerate_expiry(&sql, APP);
    let retiring = format!(
        "SELECT 1 FROM applications WHERE name={} AND id={} AND retiring",
        literal(APP),
        literal(&id)
    );
    let deadline = deadline.unwrap();
    wait::until(
        "retiring Application still owns its name",
        deadline.saturating_duration_since(Instant::now()),
        POLL,
        || sql.value(&retiring),
    );
    assert_api_error(
        &t.vm().api_as(&installer()).create_application(APP),
        409,
        "name-taken",
    );
    // Both original 5s fixture waits expired: HTTP had returned 503 and
    // the original Operation log entry was already failed, yet the same
    // PostgreSQL waiter was still present at 5s in each test. CONTRACT.md
    // (1071, 2897, 5411) allows independent shipment and the platform
    // statement to finish after cancellation. Their existing timeouts
    // are 10s per shipment step and 20s per platform statement. Give observation 3s
    // of slack, keeping the HTTP and log checks above. Track only original
    // waiters: cleanup may start fresh waits on this lock.
    let remaining = wait::poll_until(
        deadline.saturating_duration_since(Instant::now()),
        Duration::from_millis(100),
        || blocked(&lock, table),
        |waiting| waiting.iter().all(|id| !started.contains(id)),
    );
    assert!(
        remaining.iter().all(|id| !started.contains(id)),
        "{table}: original waiters {started:?}, blocked beyond {bound:?} plus 3s: {remaining:?}"
    );
    assert!(sql.value(&retiring).is_some());
    lock.batch("ROLLBACK");
    drop(lock);
    check_reuse(t, &t.own, &id, &cancelled);
}

#[test]
fn deletion_interrupts_history_waiting_for_shipment() {
    let _guard = locked();
    let t = Txs::start();
    check_generation(&t, APP, "old-marker");
    wait_shipped(&t.own);
    delete_under_lock(t.own.superuser(), "vm.outbox", Duration::from_secs(10), &t);
}

#[test]
fn deletion_interrupts_the_platform_history_query() {
    let _guard = locked();
    let t = Txs::start();
    check_generation(&t, APP, "old-marker");
    wait_shipped(&t.own);
    delete_under_lock(
        platform_sql(&t.own),
        "change_history",
        Duration::from_secs(20),
        &t,
    );
}

#[test]
fn deletion_interrupts_history_waiting_for_an_operation_place() {
    let _guard = locked();
    let fill = start(&VmOptions::new().memory_cap_mib(768), 1);
    let t = &fill.t;
    let app = &fill.names[0];
    let db = OwnDatabase::find(t.vm().platform(), app).unwrap();
    check_generation(t, app, "old-marker");
    wait_shipped(&db);
    let lock = platform_sql(&db);
    lock.batch("BEGIN; LOCK TABLE change_history IN SHARE MODE");
    mark(t, app, "staged", "waiting");
    assert_eq!(outbox_count(&db), 1);
    let observer = t.db().superuser();
    let full = || {
        observer
            .value(
                "SELECT count(*) FROM pg_stat_activity
             WHERE datname=current_database() AND wait_event='PgSleep'",
            )
            .as_deref()
            == Some("64")
    };
    let cancelled = thread::scope(|scope| {
        let held = hold_64(scope, t, app, &fill.resources[0]);
        wait::until("all 64 statements running", WAIT, POLL, || {
            full().then_some(())
        });
        let entry = delete_during_read(t, app, || {
            lock.batch("ROLLBACK");
            wait_shipped_within(&db, WAIT);
            assert!(full(), "a place opened before shipment finished");
        });
        for handle in held {
            let response = handle.join().unwrap();
            assert!(
                matches!(response.status, 404 | 503),
                "{}",
                response.describe()
            );
        }
        entry
    });
    wait::until("all sleeping statements cancelled", WAIT, POLL, || {
        observer.value(
            "SELECT 1 WHERE NOT EXISTS (SELECT FROM pg_stat_activity
             WHERE datname=current_database() AND wait_event='PgSleep')",
        )
    });
    assert_eq!(count_with(&lock, app, "h.table_name='stash'"), 2);
    let id = accelerate_expiry(&lock, app);
    check_reuse(t, &db, &id, &cancelled);
}
