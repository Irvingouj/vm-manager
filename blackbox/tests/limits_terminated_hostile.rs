//! A statement that does not end when it is cancelled (CONTRACT.md,
//! "Limits per request: A statement that does not end when it is
//! cancelled"): still running 2 seconds after its cancel, it is ended from
//! outside (`pg_terminate_backend`); the code is answered with the reason
//! it was cancelled for, at most the grace after the cancel; the
//! connection is not used again and the pool serves on; the program's log
//! has `statement-terminated` with `application`, `resource` (null on the
//! own database), `reason` and `how`; a statement its cancel ended has no
//! such record.
//!
//! The hostile statement is the Application's own: a migration makes
//! `stubborn(seconds)`, which catches every cancel and sleeps on until
//! its seconds are up.
//!
//! One program of this file at a time ([`locked`]). Worst case while red:
//! today the cancel is followed by a terminate already for the three
//! statement limits (the grace is built, not promised), so the answers for
//! `time`, `rows` and `bytes` may hold now and the record is what is
//! missing; a statement its request left behind, its Application disabled
//! or its transaction past 10 s runs on for its 30 s, holding one
//! connection each (no memory to speak of).
//!
//! `rows` is decided when the first row past `statement-rows` has reached
//! the program, not when the statement has ended (CONTRACT.md, "each
//! decided while the statement runs"): rows of 8 KiB fill Postgres's
//! output buffer and leave it as they are made, so twelve of them pass
//! `statement-rows` 5 before the thirteenth runs `stubborn(30)` (an
//! earlier try with six rows, run 2026-12-04, log h3-rows.log, was
//! answered `time`: too few rows past the bound to reach the program).
//!
//! Not testable from outside: on a shared database the read login cannot
//! make a function, and a statement a login can send ends at its cancel
//! (`pg_sleep` and the like): no statement there ignores a cancel, so the
//! shared side is held by `limits_left_behind.rs`.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::VmOptions;
use blackbox::admin;
use blackbox::limits::{APP, Limited, assert_limit_answer, set};
use blackbox::lost_answer::behind_a_proxy;
use blackbox::memory_cap::locked;
use blackbox::own_database::Migration;
use blackbox::records::event;
use blackbox::sql::Sql;
use blackbox::wait;
use serde_json::Value;

/// A function that catches its own cancel, again and again, until its
/// seconds are up.
fn stubborn() -> Migration {
    Migration::new(
        "0002_stubborn",
        &[
            r#"CREATE FUNCTION stubborn(seconds int) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
  until timestamptz := clock_timestamp() + make_interval(secs => seconds);
BEGIN
  WHILE clock_timestamp() < until LOOP
    BEGIN
      PERFORM pg_sleep(extract(epoch from until - clock_timestamp()));
    EXCEPTION WHEN query_canceled THEN
      NULL;
    END;
  END LOOP;
  RETURN 1;
END $$;"#,
        ],
    )
}

fn start() -> Limited {
    start_from(&VmOptions::new())
}

fn start_from(options: &VmOptions) -> Limited {
    Limited::start_with_migrations(&options.clone().memory_cap_mib(768), &[stubborn()])
}

/// The grace (2 s) and the program's own answer, with room for a loaded
/// machine: not the stubborn statement's 30 s.
const ANSWERED_WITHIN: Duration = Duration::from_secs(8);

/// `SELECT stubborn(30)` with `marker` in its text, as a column's name:
/// an Operation log entry's `statement` holds no value, so a marker
/// written as a constant would not be found there.
fn stubborn_sql(marker: &str) -> String {
    format!("select stubborn(30) as s, 1 as \"{marker}\"")
}

/// What runs in [`APP`]'s own database with `marker` in its text.
fn running(h: &Limited, marker: &str) -> Vec<String> {
    h.own
        .own_database(APP)
        .superuser()
        .batch(&format!(
            "SELECT pid || ' ' || coalesce(state, '?') FROM pg_stat_activity WHERE query LIKE '%{marker}%' AND pid <> pg_backend_pid()"
        ))
        .into_iter()
        .filter_map(|row| row.into_iter().next().flatten())
        .collect()
}

/// Fails unless nothing with `marker` runs within `within`.
fn assert_gone(h: &Limited, marker: &str, within: Duration, context: &str) {
    let still = wait::poll_until(
        within,
        Duration::from_millis(100),
        || running(h, marker),
        Vec::is_empty,
    );
    assert!(
        still.is_empty(),
        "{context}: the statement still runs: {still:?}"
    );
}

/// Waits until `marker` runs in the own database (the harness's own
/// check).
fn wait_running(h: &Limited, marker: &str) {
    wait::until(
        "the stubborn statement running",
        Duration::from_secs(20),
        Duration::from_millis(50),
        || (!running(h, marker).is_empty()).then_some(()),
    );
}

/// The `statement-terminated` records of the program's log.
fn terminated(h: &Limited) -> Vec<Value> {
    h.vm()
        .records()
        .into_iter()
        .filter(|r| event(r) == "statement-terminated")
        .collect()
}

/// Waits for a `statement-terminated` record with this reason; fails
/// unless it is the whole record the chapter promises, `how` `how`.
fn assert_terminated(h: &Limited, reason: &str, how: &str) {
    let record = h
        .vm()
        .wait_for_record(&format!("a `statement-terminated` record, {reason}"), |r| {
            event(r) == "statement-terminated" && r["reason"] == reason
        });
    assert_eq!(record["application"], APP, "{record}");
    assert_eq!(record["resource"], Value::Null, "{record}");
    assert_eq!(record["how"], how, "{record}");
}

/// The Operation log entry of the statement with `marker`, completed.
fn entry_of(h: &Limited, marker: &str) -> Value {
    let of_marker = || {
        let (entries, _) = admin::every_entry(h.vm(), &format!("application={APP}"), 1000);
        entries
            .into_iter()
            .filter(|e| e["statement"].as_str().is_some_and(|s| s.contains(marker)))
            .collect::<Vec<_>>()
    };
    wait::within(Duration::from_secs(10), Duration::from_millis(100), || {
        of_marker()
            .into_iter()
            .find(|e| e["outcome"] != "unfinished")
            .ok_or(())
    })
    .unwrap_or_else(|()| {
        panic!(
            "no completed entry of the statement {marker} within 10 s; its entries: {:?}",
            of_marker()
        )
    })
}

/// Fails unless the next statement of [`APP`] is answered at once.
fn assert_served_at_once(h: &Limited, context: &str) {
    let started = Instant::now();
    assert!(h.sql("select 1 as one")["ok"].is_object(), "{context}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{context}: the next statement answered at once, took {:?}",
        started.elapsed()
    );
}

#[test]
fn past_statement_time_a_stubborn_statement_is_ended_from_outside_and_answered_time() {
    let _lock = locked();
    let h = start_from(&admin::options());
    set(h.vm(), "statement-time", 1);
    let marker = "stubborn-time";
    let started = Instant::now();
    let answer = h.sql(&stubborn_sql(marker));
    let took = started.elapsed();
    assert_limit_answer(&answer, "time");
    assert!(
        took >= Duration::from_millis(900) && took < ANSWERED_WITHIN,
        "answered between about 1 and 5 s, took {took:?}"
    );
    assert_gone(&h, marker, Duration::from_secs(1), "statement-time");
    assert_terminated(&h, "time", "ended");
    assert_eq!(entry_of(&h, marker)["error"], "time");
    assert_served_at_once(&h, "after one");
    // Twenty one after another: the connections are replaced.
    for n in 0..20 {
        let marker = format!("stubborn-time-{n}");
        assert_limit_answer(&h.sql(&stubborn_sql(&marker)), "time");
    }
    assert_served_at_once(&h, "after twenty");
    assert!(
        terminated(&h).len() >= 21,
        "a record for each: {:?}",
        terminated(&h)
    );
}

#[test]
fn a_statement_its_cancel_ends_has_no_statement_terminated_record() {
    let _lock = locked();
    let h = start_from(&admin::options());
    set(h.vm(), "statement-time", 1);
    assert_limit_answer(&h.sql("select pg_sleep(5)"), "time");
    assert_served_at_once(&h, "after a plain sleep");
    assert!(terminated(&h).is_empty(), "{:?}", terminated(&h));
}

#[test]
fn a_stubborn_statement_its_request_left_behind_is_ended_from_outside() {
    let _lock = locked();
    let h = start();
    let marker = "stubborn-left";
    // The request answers 1 s after it fired the statement, so that the
    // statement is running when the request ends: a statement whose
    // request ended before it was sent is never sent, and nothing would be
    // ended from outside.
    let response = h.get(&format!(
        "/leave?ms=1000&sql={}",
        blackbox::dev::percent_encode(&stubborn_sql(marker))
    ));
    let answered = Instant::now();
    response.expect_status(200);
    // "Within 3 seconds of the request's end nothing of the request runs".
    assert_gone(
        &h,
        marker,
        Duration::from_secs(6).saturating_sub(answered.elapsed()),
        "left behind",
    );
    assert_terminated(&h, "request-ended", "ended");
    assert_eq!(entry_of(&h, marker)["error"], "request-ended");
    assert_served_at_once(&h, "after a request left one behind");
}

/// Red now for the record only (run 2026-12-04, log i8-hostile.log: the
/// request answered the disabled answer within 2 s of the `200`, the
/// statement gone; no `statement-terminated`).
#[test]
fn a_stubborn_statement_of_an_application_disabled_meanwhile_is_ended_from_outside() {
    let _lock = locked();
    let h = start();
    let marker = "stubborn-disabled";
    let path = format!(
        "/sql?sql={}",
        blackbox::dev::percent_encode(&stubborn_sql(marker))
    );
    // "Requests in flight": the request itself is answered as a disabled
    // Application answers, within its 1 second of the disable's `200`
    // (`IN_FLIGHT_ALLOWED` on a loaded machine), whatever its statement
    // does: not when the statement ends.
    let ((response, answered_at), disabled_at) = thread::scope(|scope| {
        let under_way = scope.spawn(|| {
            let response = h.get(&path);
            (response, Instant::now())
        });
        wait_running(&h, marker);
        admin::disable_ok(h.vm(), APP);
        let disabled_at = Instant::now();
        (under_way.join().unwrap(), disabled_at)
    });
    let after = answered_at.saturating_duration_since(disabled_at);
    assert!(
        after <= admin::IN_FLIGHT_ALLOWED,
        "expected the request in flight answered within 1 s of the disable's `200` ({:?} allowed on a loaded machine), it was answered {after:?} after it\n{}",
        admin::IN_FLIGHT_ALLOWED,
        response.describe()
    );
    admin::assert_disabled_plain(&response, APP, "the request in flight");
    // The answer no longer waits for the statement: the statement is
    // ended from outside the grace (2 s) after its cancel at the disable.
    assert_gone(
        &h,
        marker,
        ANSWERED_WITHIN.saturating_sub(disabled_at.elapsed()),
        "disabled",
    );
    assert_terminated(&h, "application-disabled", "ended");
}

#[test]
fn a_stubborn_statement_in_a_transaction_past_10_seconds_is_ended_from_outside() {
    let _lock = locked();
    let h = start_from(&admin::options());
    set(h.vm(), "statement-time", 60);
    let marker = "stubborn-tx";
    let started = Instant::now();
    let response = h.get(&format!(
        "/tx-sql?sql={}",
        blackbox::dev::percent_encode(&stubborn_sql(marker))
    ));
    let took = started.elapsed();
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_limit_answer(&response.json()["answer"], "time");
    assert!(
        took < Duration::from_secs(10) + ANSWERED_WITHIN,
        "answered within the grace after the transaction's 10 s, took {took:?}"
    );
    assert_gone(&h, marker, Duration::from_secs(1), "transaction-time");
    assert_terminated(&h, "transaction-time", "ended");
}

/// Twelve rows of 8 KiB pass `statement-rows` 5 (they leave Postgres's
/// buffer as they are made), the thirteenth runs `stubborn`. Red now for
/// the record only (run 2026-12-04, log i8-hostile.log: answered `rows`,
/// the statement gone, the entry `rows`; no `statement-terminated`).
#[test]
fn past_statement_rows_a_stubborn_statement_is_ended_from_outside_and_answered_rows() {
    let _lock = locked();
    let h = start_from(&admin::options());
    set(h.vm(), "statement-rows", 5);
    let marker = "stubborn-rows";
    let started = Instant::now();
    let answer = h.sql(&format!(
        "select case when g = 13 then stubborn(30)::text else repeat('x', 8192) end as s, 1 as \"{marker}\" from generate_series(1, 13) g"
    ));
    let took = started.elapsed();
    assert_limit_answer(&answer, "rows");
    assert!(
        took < ANSWERED_WITHIN,
        "answered within about 5 s (the grace and room), not at the statement's 10 s or 30 s, took {took:?}"
    );
    assert_gone(&h, marker, Duration::from_secs(1), "rows");
    assert_eq!(entry_of(&h, marker)["error"], "rows");
    assert_terminated(&h, "rows", "ended");
}

/// 129 rows of 8 KiB cross the byte limit. Two more flush the tail.
/// A cancel during the send
/// could end the statement normally, so let it through only when the
/// backend is sleeping inside the exception handler's protected block.
#[test]
fn past_statement_size_a_stubborn_statement_is_ended_from_outside_and_answered_bytes() {
    let _lock = locked();
    let (postgres, proxy, platform) = behind_a_proxy("vm_platform_limits_bytes");
    let h = start_from(&admin::options().platform(&platform));
    set(h.vm(), "statement-size", 1);
    let observer = Sql::connect(&postgres.url("postgres")).unwrap();
    let marker = "stubborn-bytes";
    let statement = format!(
        "select case when g = 132 then stubborn(30)::text else repeat('x', 8192) end as \"{marker}\" from generate_series(1, 132) g"
    );
    let sleeping = format!(
        "SELECT pid FROM pg_stat_activity
        WHERE pid <> pg_backend_pid() AND state = 'active' AND wait_event = 'PgSleep'
          AND query LIKE '%{marker}%'"
    );
    proxy.arm_cancel();
    let started = Instant::now();
    let (answer, backend, grace) = thread::scope(|scope| {
        let query = scope.spawn(|| h.sql(&statement));
        wait::until(
            "the bytes cancel held at the proxy",
            Duration::from_secs(5),
            Duration::from_millis(2),
            || (proxy.held() == 1).then_some(()),
        );
        let cancelled = Instant::now();
        let backend = wait::within(Duration::from_secs(1), Duration::from_millis(2), || {
            observer.value(&sleeping).ok_or(())
        })
        .unwrap_or_else(|()| {
            let states = observer.batch(&format!(
                "SELECT pid, state, wait_event, query LIKE '%{marker}%' AS marked
                 FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND datname IS NOT NULL"
            ));
            panic!("no marked backend sleeping inside stubborn: {states:?}")
        });
        proxy.release();
        (query.join().unwrap(), backend, cancelled.elapsed())
    });
    assert!(
        proxy.cancel_forwarded(),
        "the complete cancel reached the server socket"
    );
    assert!(proxy.held_chunks().is_empty());
    assert_limit_answer(&answer, "bytes");
    assert!(
        grace >= Duration::from_millis(1900),
        "ended before the two-second grace: {grace:?}"
    );
    assert!(
        started.elapsed() < ANSWERED_WITHIN,
        "{:?}",
        started.elapsed()
    );
    // The proxy fronts a private instance. Query it directly, rather than
    // asking the rig's shared Postgres about an unrelated backend.
    let still_running = format!(
        "SELECT pid FROM pg_stat_activity
        WHERE pid = {backend} OR (pid <> pg_backend_pid() AND query LIKE '%{marker}%')"
    );
    wait::until(
        "the bytes backend gone",
        Duration::from_secs(1),
        Duration::from_millis(20),
        || observer.value(&still_running).is_none().then_some(()),
    );
    assert_terminated(&h, "bytes", "ended");
    let entry = entry_of(&h, marker);
    assert_eq!(entry["outcome"], "failed", "{entry}");
    assert_eq!(entry["error"], "bytes", "{entry}");
    assert_served_at_once(&h, "after the bytes limit");
}

/// The database does not answer the terminate either: the platform's
/// Postgres is reached through the harness's proxy, armed to hold the
/// connection that sends `pg_terminate_backend`. The connection is then
/// dropped from the program's side; the code is answered as before (1 s,
/// the grace, the 5 s, room), the record's `how` is `dropped`.
#[test]
fn a_terminate_the_database_does_not_answer_is_dropped() {
    let _lock = locked();
    let (_postgres, proxy, platform) = behind_a_proxy("vm_platform_limits_dropped");
    let h = start_from(&admin::options().platform(&platform));
    set(h.vm(), "statement-time", 1);
    proxy.arm("pg_terminate_backend");
    let marker = "stubborn-dropped";
    let started = Instant::now();
    let answer = h.sql(&stubborn_sql(marker));
    assert_limit_answer(&answer, "time");
    assert!(
        proxy.held() >= 1,
        "the harness's own check: the terminate was held at the proxy"
    );
    assert!(
        started.elapsed() < Duration::from_secs(8) + ANSWERED_WITHIN,
        "answered within the grace and the 5 s, took {:?}",
        started.elapsed()
    );
    assert_terminated(&h, "time", "dropped");
    proxy.release();
    assert_served_at_once(&h, "after a dropped connection");
}
