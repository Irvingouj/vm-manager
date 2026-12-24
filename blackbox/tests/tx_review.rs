//! Transaction admission, settlement and request cleanup (issue 61).

use std::thread;
use std::time::Duration;

use blackbox::engine_process::resident_bytes;
use blackbox::people::wanda;
use blackbox::postgres::PrivatePostgres;
use blackbox::scenario::{
    READERS, RESOURCE, WRITERS, assert_database_error, assert_error_kind, assert_refusal,
};
use blackbox::sql::Sql;
use blackbox::transactions::{
    APP, Target, Txs, VIEWER, assert_began, assert_ended, assert_no_transaction,
    assert_program_never_sent, assert_refused_begin_entry, begin, begin_with, commit, counted,
    execute_in, fire, insert_marker, install, of_operations, outside, query_in, rollback, sleep,
    the_rollback, together,
};
use blackbox::{Platform, VmOptions, wait};
use serde_json::json;

const OWN: Target<'static> = Target::Own("user");
const SHARED: Target<'static> = Target::Shared(RESOURCE);
const WAIT: Duration = Duration::from_secs(4);

// Only the test holds an exclusive lock. Count waiters on this exact table
// so each request has reached its last statement before starting the next.
fn wait_for_readers(lock: &Sql, table: &str, n: usize) {
    let sql = format!(
        "select count(*) from pg_locks where relation = '{table}'::regclass
         and database = (select oid from pg_database where datname = current_database())
         and mode = 'AccessShareLock' and not granted"
    );
    wait::until(
        format!("{n} readers of {table}"),
        WAIT,
        Duration::from_millis(20),
        || (lock.value(&sql)?.parse::<usize>().ok()? == n).then_some(()),
    );
}

#[test]
fn four_staged_requests_fill_one_program_wide_budget() {
    let t = &Txs::start();
    for app in ["third", "fourth"] {
        install(t.vm(), app, &[(RESOURCE, "write")]);
    }
    let lock = t.db().superuser();
    lock.batch("begin; lock table incidents in access exclusive mode");
    let (response, answers) = thread::scope(|scope| {
        let mut holders = Vec::new();
        for (app, access) in [
            (APP, "write"),
            (VIEWER, "read"),
            ("third", "write"),
            ("fourth", "read"),
        ] {
            holders.push(scope.spawn(move || {
                t.run(
                    &wanda().in_groups(&[READERS, WRITERS]),
                    app,
                    &[
                        begin(OWN, "read", "a"),
                        begin(OWN, "read", "b"),
                        begin(OWN, "read", "c"),
                        begin(SHARED, access, "d"),
                        query_in("d", "select 1 from incidents limit 1"),
                    ],
                )
                .1
            }));
            wait_for_readers(&lock, "incidents", holders.len());
        }
        // Each own pool still has a spare connection.
        let probe = t.run(
            &wanda().in_groups(&[READERS, WRITERS]),
            APP,
            &[begin(OWN, "read", "probe")],
        );
        wait_for_readers(&lock, "incidents", 4);
        lock.batch("rollback");
        for holder in holders {
            let a = holder.join().unwrap();
            for answer in &a[..4] {
                assert_began(answer, "one of sixteen");
            }
            assert_eq!(counted(&a[4], "holder still live"), 1);
        }
        probe
    });
    assert_error_kind(&answers[0], "unavailable", "seventeenth transaction");
    assert_refused_begin_entry(&t.entries_of(&response), "unavailable", "program full");
    let (_, a) = t.run(
        &wanda().in_groups(&[READERS, WRITERS]),
        APP,
        &[begin(OWN, "read", "new"), rollback("new")],
    );
    assert_began(&a[0], "after request cleanup");
    assert_ended(&a[1], "release new transaction");
}

#[test]
fn another_request_can_query_while_four_own_transactions_are_open() {
    let t = Txs::start();
    let lock = t.own.superuser();
    lock.batch("begin; lock table stash in access exclusive mode");
    thread::scope(|scope| {
        let holder = scope.spawn(|| {
            t.run(
                &wanda().in_groups(&[READERS, WRITERS]),
                APP,
                &[
                    begin(OWN, "read", "a"),
                    begin(OWN, "read", "b"),
                    begin(OWN, "read", "c"),
                    begin(OWN, "read", "d"),
                    query_in("d", "select count(*)::int from stash"),
                ],
            )
        });
        wait_for_readers(&lock, "stash", 1);
        let (_, probe) = t.run(
            &wanda().in_groups(&[READERS, WRITERS]),
            APP,
            &[outside("query", OWN, "select 42")],
        );
        wait_for_readers(&lock, "stash", 1);
        lock.batch("rollback");
        let (_, a) = holder.join().unwrap();
        for answer in &a[..4] {
            assert_began(answer, "own holder");
        }
        assert_eq!(counted(&a[4], "holder released"), 0);
        assert_eq!(counted(&probe[0], "spare own connection"), 42);
    });
}

#[test]
fn failed_begins_give_back_both_request_and_program_capacity() {
    let t = Txs::start();
    // The declaration and Grant allow writes, but the Resource has no
    // write login. Stay in one request past both bounds, then fill all
    // four places without ending any of the successful transactions.
    let target = Target::Shared(blackbox::transactions::RO);
    let mut steps = vec![begin(target, "write", "failed"); 17];
    let names = ["a", "b", "c", "d"];
    steps.extend(names.map(|name| begin(OWN, "read", name)));
    steps.extend(names.map(rollback));
    let (_, answers) = t.run(&wanda().in_groups(&[WRITERS]), APP, &steps);
    assert_eq!(answers.len(), steps.len());
    for answer in &answers[..17] {
        assert_error_kind(answer, "read-only-resource", "failed begin");
    }
    for answer in &answers[17..21] {
        assert_began(answer, "all four places available after failed begins");
    }
    for answer in &answers[21..] {
        assert_ended(answer, "release successful transaction");
    }
}

#[test]
fn begin_replaces_an_idle_connection_closed_by_postgres() {
    let t = Txs::start();
    let steps = [
        begin(SHARED, "write", "a"),
        query_in("a", "select pg_backend_pid()"),
        rollback("a"),
    ];
    let (_, a) = t.run(&wanda().in_groups(&[READERS, WRITERS]), APP, &steps);
    assert_ended(&a[2], "return connection to pool");
    let pid = counted(&a[1], "original backend");
    let sql = t.db().superuser();
    wait::until(
        "idle pooled session",
        WAIT,
        Duration::from_millis(20),
        || {
            sql.value(&format!(
                "select pid from pg_stat_activity where pid = {pid} and state = 'idle'"
            ))
        },
    );
    assert_eq!(
        sql.value(&format!("select pg_terminate_backend({pid}, 2000)"))
            .as_deref(),
        Some("t")
    );
    let marker = "fresh-backend-once";
    let (response, b) = t.run(
        &wanda().in_groups(&[READERS, WRITERS]),
        APP,
        &[
            begin(SHARED, "write", "a"),
            query_in("a", "select pg_backend_pid()"),
            execute_in("a", &insert_marker(SHARED, marker)),
            commit("a"),
        ],
    );
    assert_began(&b[0], "after server disconnect");
    assert_ne!(counted(&b[1], "fresh backend"), pid);
    assert!(b[2].get("ok").is_some(), "{b:?}");
    assert_ended(&b[3], "fresh connection");
    assert_eq!(t.shared_notes_with(marker), 1);
    let entries = t.entries_of(&response);
    assert_eq!(entries.len(), 4, "{entries:?}");
    // Count actual sends as well: a replay rolled back before a retry
    // would leave only one row. The warm-up transaction rolled back.
    let sent: Vec<_> = t
        .db()
        .statements()
        .into_iter()
        .filter(|entry| {
            blackbox::shared_database::login_of_entry(entry).as_ref() == Some(&t.db().writer.role)
        })
        .collect();
    assert_eq!(
        sent.iter().filter(|s| s.contains(marker)).count(),
        1,
        "{sent:?}"
    );
    assert_eq!(
        sent.iter()
            .filter(|s| s.to_ascii_uppercase().contains(": COMMIT"))
            .count(),
        1,
        "{sent:?}"
    );
}

#[test]
fn a_serialization_failure_at_commit_ends_and_logs_the_loser() {
    let t = Txs::start();
    let serial = |name| {
        begin_with(
            json!({"resource": RESOURCE, "access":"write", "isolation":"serializable"}),
            name,
        )
    };
    // Both take a predicate lock before either inserts. Both inserts succeed;
    // the first commit makes the other a pivot in a serialization cycle.
    let (response, a) = t.run(
        &wanda().in_groups(&[READERS, WRITERS]),
        APP,
        &[
            serial("a"),
            serial("b"),
            query_in("a", "select count(*)::int from notes"),
            query_in("b", "select count(*)::int from notes"),
            execute_in("a", &insert_marker(SHARED, "ssi-winner")),
            execute_in("b", &insert_marker(SHARED, "ssi-loser")),
            commit("a"),
            commit("b"),
            rollback("b"),
        ],
    );
    let loser = assert_began(&a[1], "second serializable transaction");
    for answer in &a[2..6] {
        assert!(answer.get("ok").is_some(), "{a:?}");
    }
    assert_ended(&a[6], "winner");
    assert_database_error(&a[7], "40001", "commit of loser");
    assert_no_transaction(&a[8], "after rejected commit");
    let entries = t.entries_of(&response);
    let commits = of_operations(&entries, &["commit"]);
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[1]["transaction"], loser);
    assert_eq!(commits[1]["outcome"], "failed");
    assert_eq!(commits[1]["error"], "40001");
    assert_eq!(t.shared_notes_with("ssi-winner"), 1);
    assert_eq!(t.shared_notes_with("ssi-loser"), 0);
}

#[test]
fn losing_the_operation_log_refuses_a_statement_and_rolls_back_an_unlogged_commit() {
    let mut postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_platform_tx_log_down");
    let s = blackbox::scenario::Scenario::start_with(&VmOptions::new().platform(&platform));
    s.register_writable(RESOURCE);
    s.grant(RESOURCE, WRITERS, "write");
    s.install(APP, blackbox::transactions::FIXTURE, &[(RESOURCE, "write")]);
    let lock = s.db.superuser();
    lock.batch("begin; lock table incidents in access exclusive mode");
    let response = thread::scope(|scope| {
        let request = scope.spawn(|| {
            s.vm.request(APP, "/")
                .method("POST")
                .as_user(&wanda().in_groups(&[WRITERS]))
                .json(&json!({"steps": [
                    begin(SHARED, "write", "a"),
                    execute_in("a", &insert_marker(SHARED, "before-outage")),
                    query_in("a", "select 1 from incidents limit 1"),
                    query_in("a", "select 'never-after-outage'"),
                    commit("a")
                ]}))
                .timeout(blackbox::transactions::TX_REQUEST_TIMEOUT)
                .send()
        });
        wait_for_readers(&lock, "incidents", 1);
        postgres.stop();
        lock.batch("rollback");
        request.join().unwrap()
    });
    assert_eq!(response.status, 200, "{}", response.describe());
    let body = response.json();
    let a = body["answers"].as_array().unwrap();
    assert!(a[1].get("ok").is_some(), "{a:?}");
    for answer in &a[3..=4] {
        assert_refusal(
            answer,
            "log-unavailable",
            &json!({"resource": RESOURCE}),
            "log down",
        );
    }
    assert_program_never_sent(&s.db, "never-after-outage", "unlogged query");
    let roles = [s.db.writer.role.clone()];
    assert!(
        blackbox::transactions::wait_for_none(WAIT, || blackbox::transactions::in_transaction(
            &lock,
            s.db.name(),
            &roles
        ))
        .is_empty()
    );
    assert_eq!(
        lock.value("select count(*) from notes where body = 'before-outage'")
            .as_deref(),
        Some("0")
    );
}

#[test]
fn only_sixty_four_commands_can_wait_and_overflow_leaves_the_transaction_usable() {
    let t = Txs::start();
    let batch: Vec<_> = (0..65)
        .map(|i| query_in("a", &format!("select 'queued-{i}-end'")))
        .collect();
    let (response, a) = t.run(
        &wanda().in_groups(&[READERS, WRITERS]),
        APP,
        &[
            begin(SHARED, "read", "a"),
            fire(&query_in("a", "select 1 from pg_sleep(1)")),
            sleep(100),
            together(&batch),
            query_in("a", "select 99"),
            commit("a"),
        ],
    );
    let results = a[3].as_array().unwrap();
    assert_eq!(results.len(), 65);
    let mut refused = 0;
    for (i, answer) in results.iter().enumerate() {
        let marker = format!("queued-{i}-end");
        if answer.get("error").is_some() {
            assert_error_kind(answer, "unavailable", "queue full");
            assert_program_never_sent(t.db(), &marker, "queue full");
            refused += 1;
        } else {
            assert_eq!(answer["ok"]["rows"], json!([[marker]]));
        }
    }
    assert_eq!(refused, 1);
    assert_eq!(counted(&a[4], "after overflow"), 99);
    assert_ended(&a[5], "commit after overflow");
    assert_eq!(t.entries_of(&response).len(), 68);
}

#[test]
fn ending_requests_with_full_queues_reuses_host_memory() {
    // One request at a time, 4 MiB queued, at worst 112 MiB of retained
    // parameters over all rounds if cleanup is broken. Cap the program too.
    let t = Txs::start_with(&VmOptions::new().memory_cap_mib(768));
    let lock = t.db().superuser();
    lock.batch("begin; lock table incidents in access exclusive mode");
    let mut steps = vec![
        begin(SHARED, "read", "a"),
        fire(&query_in("a", "select 1 from incidents limit 1")),
        sleep(60),
    ];
    let mut queued = query_in("a", "select length($1::text)");
    queued["padParam"] = json!(65536);
    // Concurrent calls can reach the host in any order. The first reply
    // must be the overflow, since the table lock prevents any progress.
    steps.push(json!({"first": vec![queued; 65]}));
    let round = || {
        let (response, a) = t.run(&wanda().in_groups(&[READERS, WRITERS]), APP, &steps);
        let id = assert_began(&a[0], "queue owner");
        assert_error_kind(a.last().unwrap(), "unavailable", "all 64 commands queued");
        let entries = t.entries_eventually(&response, 3);
        assert_eq!(entries.len(), 3, "{entries:?}");
        assert_eq!(
            the_rollback(&entries, &id, "cleanup")["error"],
            "request-ended"
        );
        assert_eq!(entries[1]["operation"], "query");
        assert_eq!(entries[1]["error"], "request-ended");
        assert!(t.sessions_in_transaction(SHARED, WAIT).is_empty());
        resident_bytes(t.vm().pid()).unwrap()
    };
    let warm = (0..8).map(|_| round()).max().unwrap();
    let mut end = warm;
    for _ in 0..20 {
        end = round();
    }
    // Permit allocator slack of ten full queues; leaking every queue adds 80 MiB.
    assert!(
        end <= warm + 40 * 1024 * 1024,
        "host bytes after warmup {warm}, after 20 more requests {end}"
    );
}
