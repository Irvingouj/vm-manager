//! Control the reply after Postgres has committed locally and is waiting
//! for synchronous replication. Only a disposable, private Postgres and
//! its migration role participate. Each run writes one row, creates one
//! table and runs one capped program at a time.

use std::time::{Duration, Instant};

use blackbox::changed_outside::{capture_checks, stop};
use blackbox::history::{APP, Change, SHIPPED_WITHIN, assert_change, history_tables};
use blackbox::lost_answer::HeldPostgres;
use blackbox::out_of_reach::version_request;
use blackbox::own_database::{Migration, Own, comment_of, literal};
use blackbox::people::alice;
use blackbox::postgres::{Platform, PrivatePostgres};
use blackbox::server_log;
use blackbox::sql::Sql;
use blackbox::{INSTALLER, Request, Response, VmOptions, assert_api_error, wait};
use serde_json::json;

const NAME: &str = "0001_change";
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    LostReply,
    Disconnected,
    Superseded,
    SupersededWithLostReply,
}

impl Scenario {
    fn superseded(self) -> bool {
        matches!(self, Self::Superseded | Self::SupersededWithLostReply)
    }
}

#[test]
fn the_pending_structure_is_settled_before_answering_a_lost_commit() {
    deploy(Scenario::LostReply);
}

#[test]
fn losing_the_commit_and_the_read_back_keeps_the_evidence_for_recovery() {
    deploy(Scenario::Disconnected);
}

#[test]
fn a_confirmed_commit_cannot_promote_a_superseded_pending_record() {
    deploy(Scenario::Superseded);
}

#[test]
fn a_lost_reply_cannot_promote_a_superseded_pending_record() {
    deploy(Scenario::SupersededWithLostReply);
}

fn deployed(postgres: &PrivatePostgres) -> (Own, Sql, String) {
    let platform = Platform::on(postgres, "vm_platform_commit");
    let own = Own::start_with(&VmOptions::new().memory_cap_mib(768).platform(&platform));
    own.create(APP);
    own.send_ok(APP, &[history_tables()]);
    let state = Sql::connect(platform.url()).unwrap();
    let db = state
        .value(&format!(
            "SELECT datname FROM pg_database WHERE shobj_description(oid, 'pg_database') = {}",
            literal(&comment_of(APP))
        ))
        .expect("the Application's own database");
    assert!(
        db.starts_with("vm_platform_commit_app_")
            && db.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    );
    (own, state, db)
}

#[test]
fn two_pending_migrations_share_one_45_second_limit() {
    let postgres = PrivatePostgres::start().unwrap();
    let (own, _state, db) = deployed(&postgres);
    let app = Sql::connect(&postgres.url(&db)).unwrap();
    let record = || app.batch("SELECT m::text FROM vm.migrations m ORDER BY 1");
    let before = record();
    // Even if the deadline is missing, the sleeps total only 21 + 28 seconds.
    let pause = "SELECT pg_sleep(7);";
    let create = "CREATE TABLE added (id integer PRIMARY KEY);";
    let update = "UPDATE parents SET name = 'changed' WHERE id = 1;";
    let list = [
        history_tables(),
        Migration::new(NAME, &[create, pause, pause, pause]),
        Migration::new("0002_update", &[update, pause, pause, pause, pause]),
    ];
    let request = version_request(&own, APP, &list, Duration::from_secs(75));
    let started = Instant::now();
    let reply = request.send();
    let elapsed = started.elapsed();
    assert_api_error(&reply, 422, "migration-timed-out");
    assert!(
        elapsed >= Duration::from_secs(45),
        "ended after {elapsed:?}"
    );
    let error = &reply.json()["error"];
    assert!(
        error["message"].as_str().is_some_and(|m| m.contains("45")),
        "{error}"
    );
    assert_eq!(record(), before);
    assert_eq!(app.value("SELECT to_regclass('public.added')::text"), None);
    assert_eq!(
        app.value("SELECT name FROM parents WHERE id=1").as_deref(),
        Some("made by 0000")
    );
    assert_eq!(own.version_numbers(APP), [1]);
    assert_eq!(own.serving(&alice(), APP), 1);
    let retry = [
        history_tables(),
        Migration::new(NAME, &[create]),
        Migration::new("0002_update", &[update]),
    ];
    assert_eq!(own.send_ok(APP, &retry)["number"], 2);
    assert_eq!(own.serving(&alice(), APP), 2);
    assert_eq!(record().len(), 3);
}

fn held_postgres() -> HeldPostgres {
    let postgres = HeldPostgres::start();
    // HeldPostgres normally holds platform writes too. Restore the rig's
    // asynchronous default before the platform opens any connection.
    postgres
        .superuser()
        .batch("ALTER ROLE CURRENT_USER RESET synchronous_commit");
    postgres
}

fn migrations() -> [Migration; 2] {
    [
        history_tables(),
        Migration::new(
            NAME,
            &[
                "CREATE TABLE added (id integer PRIMARY KEY);",
                "SET LOCAL synchronous_commit = on;",
                "UPDATE parents SET name = 'committed once' WHERE id = 1;",
            ],
        ),
    ]
}

fn held_commit<T>(
    state: &Sql,
    db: &str,
    sender: &std::thread::ScopedJoinHandle<'_, T>,
) -> Option<String> {
    wait::poll_until(
        Duration::from_secs(8),
        POLL,
        || {
            state.value(&format!(
                "SELECT pid::text FROM pg_stat_activity
                 WHERE datname='{db}' AND usename='{db}_owner'
                 AND wait_event='SyncRep' AND query ILIKE 'COMMIT%'"
            ))
        },
        |pid| pid.is_some() || sender.is_finished(),
    )
}

#[test]
fn stopping_after_local_commit_then_resending_records_the_version_once() {
    let postgres = held_postgres();
    let (own, state, db) = deployed(postgres.postgres());
    let list = migrations();
    let request = version_request(&own, APP, &list, Duration::from_secs(45));
    postgres.hold();
    let stopped = std::thread::scope(|scope| {
        let sender = scope.spawn(move || request.try_send());
        let waiting = held_commit(&state, &db, &sender);
        let stopped = stop(own);
        postgres.let_through();
        assert!(waiting.is_some(), "no held migration COMMIT");
        assert!(
            sender.join().unwrap().is_err(),
            "unexpected deployment reply"
        );
        stopped
    });
    let app = Sql::connect(&postgres.postgres().url(&db)).unwrap();
    let record = || app.batch("SELECT m::text FROM vm.migrations m ORDER BY 1");
    assert!(wait::eventually_every(Duration::from_secs(8), POLL, || {
        record().len() == 2
    }));
    let committed = record();
    let own = stopped.start();
    assert_eq!(own.version_numbers(APP), [1]);
    assert_eq!(own.serving(&alice(), APP), 1);
    assert_eq!(own.send_ok(APP, &list)["number"], 2);
    assert_eq!(own.version_numbers(APP), [1, 2]);
    assert_eq!(own.serving(&alice(), APP), 2);
    assert_eq!(record(), committed);
    assert!(capture_checks(&own, APP).is_empty());
    assert_history(&app, &state);
}

fn deploy(scenario: Scenario) {
    let postgres = held_postgres();
    let (own, state, db) = deployed(postgres.postgres());
    let list = migrations();
    let request = version_request(&own, APP, &list, Duration::from_secs(45));
    let (reply, pending) = interrupt(&postgres, &state, &db, request, scenario);
    let app = Sql::connect(&postgres.postgres().url(&db)).unwrap();
    let record = || app.batch("SELECT m::text FROM vm.migrations m ORDER BY 1");
    let committed = record();
    assert_eq!(committed.len(), 2);
    assert_eq!(
        app.value("SELECT name FROM parents WHERE id=1").as_deref(),
        Some("committed once")
    );
    assert_eq!(
        app.value("SELECT count(*) FROM added").as_deref(),
        Some("0")
    );
    let serving = if scenario == Scenario::Superseded {
        reply.expect_status(201);
        assert_eq!(own.version_numbers(APP), [1, 2]);
        2
    } else {
        assert_api_error(&reply, 503, "unavailable");
        assert_eq!(own.version_numbers(APP), [1]);
        1
    };
    if scenario.superseded() {
        own.vm.records_of(&reply);
        let events = own
            .vm
            .records()
            .into_iter()
            .filter(|r| r["event"] == "own-database-structure-not-kept" && r["application"] == APP)
            .count();
        assert_eq!(events, 1, "the missing promotion must be reported once");
    }
    assert_eq!(own.serving(&alice(), APP), serving);
    let conflicting = [
        history_tables(),
        Migration::new(NAME, &["UPDATE parents SET name = 'other';"]),
    ];
    assert_api_error(&own.send(APP, &conflicting), 409, "migrations-diverged");
    let own = Own {
        vm: own.vm.restart(),
    };
    assert_eq!(own.send_ok(APP, &list)["number"], serving + 1);
    assert_eq!(own.serving(&alice(), APP), serving + 1);
    assert_eq!(record(), committed);
    assert!(capture_checks(&own, APP).is_empty());
    assert_eq!(
        state
            .value("SELECT count(*) FROM own_database_states WHERE pending IS NOT NULL")
            .as_deref(),
        Some("0")
    );
    assert_history(&app, &state);
    assert_eq!(
        pending,
        scenario != Scenario::LostReply,
        "pending at the deployment reply"
    );
}

/// A local COMMIT is durable while SyncRep still holds its reply.
/// For a lost reply terminate only that backend before releasing the hold.
fn interrupt(
    postgres: &HeldPostgres,
    state: &Sql,
    db: &str,
    request: Request,
    scenario: Scenario,
) -> (Response, bool) {
    postgres.hold();
    let pending = || {
        state
            .value("SELECT (pending IS NOT NULL)::text FROM own_database_states")
            .expect("the installation tracks one Application")
            == "true"
    };
    let answer = std::thread::scope(|scope| {
        let sender = scope.spawn(move || request.try_send());
        let waiting = held_commit(state, db, &sender);
        if let Some(pid) = waiting.as_ref() {
            assert!(pending(), "the pending structure must precede COMMIT");
            if scenario == Scenario::Disconnected {
                state.batch(&format!("ALTER DATABASE {db} ALLOW_CONNECTIONS false"));
            }
            if scenario.superseded() {
                state.batch(
                    "CREATE TEMP TABLE original AS
                       SELECT pending, pending_record,
                         CASE WHEN left(pending_record,1) = '0' THEN '1' ELSE '0' END
                           || substr(pending_record, 2) AS replacement
                       FROM own_database_states;
                     UPDATE own_database_states SET pending_record = original.replacement FROM original"
                );
            }
            if scenario == Scenario::Superseded {
                postgres.let_through();
            } else {
                let pid = pid.parse::<i32>().unwrap();
                assert_eq!(
                    state
                        .value(&format!("SELECT pg_terminate_backend({pid})::text"))
                        .as_deref(),
                    Some("true")
                );
            }
        } else {
            postgres.let_through();
        }
        let reply = sender.join().unwrap().expect("deployment reply");
        assert!(
            waiting.is_some(),
            "no held COMMIT, deployment answered {}",
            reply.status
        );
        reply
    });
    // Observe before any request can cause a new comparison.
    let observed = pending();
    if scenario.superseded() {
        // Restore only if both the substituted digest and structure survived untouched.
        let restored = state.batch("UPDATE own_database_states s SET pending_record = o.pending_record FROM original o
             WHERE s.pending_record = o.replacement AND s.pending::text = o.pending::text RETURNING 1");
        assert_eq!(
            restored.len(),
            1,
            "the replacement evidence must survive settlement"
        );
    }
    if scenario != Scenario::Superseded {
        postgres.let_through();
    }
    if scenario == Scenario::Disconnected {
        state.batch(&format!("ALTER DATABASE {db} ALLOW_CONNECTIONS true"));
    }
    (answer, observed)
}

fn assert_history(app: &Sql, state: &Sql) {
    assert!(wait::eventually_every(SHIPPED_WITHIN, POLL, || {
        app.value("SELECT count(*) FROM vm.outbox").as_deref() == Some("0")
    }));
    let changes = state.batch("SELECT to_jsonb(h)::text FROM change_history h ORDER BY h.id");
    assert_eq!(changes.len(), 1);
    assert_change(
        &serde_json::from_str(changes[0][0].as_deref().unwrap()).unwrap(),
        &Change::by_migration(INSTALLER, NAME)
            .on("public", "parents")
            .update(
                json!({"id":1}),
                json!({"id":1,"name":"made by 0000"}),
                json!({"id":1,"name":"committed once"}),
                json!(["name"]),
            ),
        "committed once despite a missing acknowledgement",
    );
}

#[test]
fn comparison_and_the_fresh_migration_read_share_one_platform_session() {
    let postgres = PrivatePostgres::start().unwrap();
    let (own, _state, db) = deployed(&postgres);
    server_log::log_everything(&postgres);
    let first = server_log::entries(&postgres).len();
    let list = [
        history_tables(),
        Migration::new(NAME, &["CREATE TABLE added (id integer PRIMARY KEY);"]),
    ];
    assert_eq!(own.send_ok(APP, &list)["number"], 2);
    let entries = server_log::entries(&postgres);
    // Use the statement text only to identify the operations. Shipping
    // can use a third backend. Never print a statement or its parameters.
    let calls = |role| server_log::sent_by(&entries[first..], &db, &format!("{db}_{role}"));
    let platform = calls("platform");
    let comparison = platform
        .iter()
        .position(|s| s.sql.to_ascii_lowercase().contains("structure_state"))
        .expect("the second deployment compares structure");
    let reads_record = |s: &&server_log::Sent| s.sql.to_ascii_lowercase().contains("vm.migrations");
    let previous = platform[..comparison]
        .iter()
        .rfind(reads_record)
        .expect("the comparison checks the migration record");
    let fresh = platform[comparison + 1..]
        .iter()
        .find(reads_record)
        .expect("a fresh migration read must follow comparison");
    let writer = calls("owner");
    let apply = writer
        .iter()
        .position(|s| s.sql.to_ascii_lowercase().contains("create table added"))
        .expect("the migration role applies the pending statement");
    let migration = &writer[apply].pid;
    assert!(
        writer[..apply]
            .iter()
            .any(|s| &s.pid == migration && s.sql.to_ascii_lowercase().contains("pg_advisory"))
    );
    assert_ne!(&previous.pid, migration);
    assert_ne!(&fresh.pid, migration);
    assert_eq!(previous.pid, platform[comparison].pid);
    assert_eq!(
        fresh.pid, platform[comparison].pid,
        "the fresh read opened another session"
    );
}
