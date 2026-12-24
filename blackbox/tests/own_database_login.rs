//! Only a fresh own database runtime login may repair password drift.
//! Each test uses disposable local Postgres instances, one capped program
//! at a time and at most four concurrent calls writing one row each.

use std::time::{Duration, Instant};

use blackbox::changed_outside::stop;
use blackbox::limits::{assert_ended_at, set};
use blackbox::own_database::{Migration, Own, ident, literal, own_execute, own_query};
use blackbox::people::alice;
use blackbox::postgres::{Platform, PrivatePostgres};
use blackbox::scenario::{
    READERS, RESOURCE, Scenario, ask, assert_database_error, assert_error_kind, assert_executed,
    assert_rows,
};
use blackbox::sealed::{Stored, old_form_password};
use blackbox::shared_database::token;
use blackbox::sql::Sql;
use blackbox::{Response, Vm, VmOptions, server_log, wait};
use serde_json::{Value, json};

const APP: &str = "board";
const POLL: Duration = Duration::from_millis(25);

struct Fixture {
    own: Own,
    admin: Sql,
    postgres: PrivatePostgres,
    role: String,
    password: String,
    drift: String,
}

fn verifier(admin: &Sql, role: &str) -> String {
    admin
        .value(&format!(
            "SELECT rolpassword FROM pg_authid WHERE rolname = {}",
            literal(role)
        ))
        .expect("the fixture role has a password")
}

fn check_private(vm: &Vm, response: &Response, secrets: &[&str]) {
    vm.records_of(response);
    let output = format!("{} {:?}", response.describe(), vm.records());
    assert!(!output.contains("SCRAM-SHA-256$"));
    for secret in secrets {
        assert!(!output.contains(secret), "a credential was disclosed");
    }
}

impl Fixture {
    fn start() -> Self {
        let postgres = PrivatePostgres::start().unwrap();
        let platform = Platform::on(&postgres, "vm_login");
        let own = Own::start_with(&VmOptions::new().memory_cap_mib(768).platform(&platform));
        own.create(APP);
        own.send_ok(
            APP,
            &[Migration::new(
                "0000_writes",
                &[
                    "CREATE TABLE writes (n integer);",
                    "CREATE SEQUENCE attempts;",
                    "CREATE FUNCTION fail_statement() RETURNS integer LANGUAGE plpgsql AS $$
                     BEGIN
                       PERFORM nextval('attempts');
                       RAISE EXCEPTION 'statement failed' USING ERRCODE = '28P01';
                     END $$;",
                ],
            )],
        );
        let stopped = stop(own);
        let stored = Stored::of(&platform);
        let id = stored
            .admin()
            .value("SELECT application_id FROM own_databases")
            .unwrap();
        let db = format!("vm_login_app_{}", id.parse::<u64>().unwrap());
        let role = format!("{db}_runtime");
        let admin = Sql::connect(&postgres.url(&db)).unwrap();
        // Let startup seal known fixture values so the test can detect a
        // disclosure without ever needing to read a sealed credential.
        let service = old_form_password();
        let password = old_form_password();
        admin.batch(&format!(
            "ALTER ROLE {} PASSWORD {}; ALTER ROLE {} PASSWORD {}",
            ident(&format!("{db}_platform")),
            literal(&service),
            ident(&role),
            literal(&password)
        ));
        stored.set_own_passwords(APP, &service, &password);
        let own = stopped.start();
        Self {
            own,
            admin,
            postgres,
            role,
            password,
            drift: token(),
        }
    }

    fn change_password(&self) {
        self.admin.batch(&format!(
            "ALTER ROLE {} PASSWORD {}",
            ident(&self.role),
            literal(&self.drift)
        ));
    }

    fn block_repair(&self) {
        self.admin.batch(&format!(
            "BEGIN; SELECT 1 FROM pg_authid WHERE rolname = {} FOR UPDATE",
            literal(&self.role)
        ));
    }

    fn check(&self, response: &Response) {
        check_private(
            &self.own.vm,
            response,
            &[
                &self.password,
                &self.drift,
                &verifier(&self.admin, &self.role),
            ],
        );
    }

    fn call(&self, call: &Value) -> Value {
        let (response, answer) = self.own.one(&alice(), APP, call);
        self.check(&response);
        answer
    }

    fn failures(&self) -> usize {
        server_log::entries(&self.postgres)
            .iter()
            .filter(|e| e.user == self.role && e.text.contains("password authentication failed"))
            .count()
    }

    fn writes(&self) -> usize {
        self.admin.batch("SELECT n FROM writes").len()
    }

    fn commits(&self) -> usize {
        let db = self.admin.value("SELECT current_database()").unwrap();
        server_log::sent_by(&server_log::entries(&self.postgres), &db, &self.role)
            .iter()
            .flat_map(|s| s.sql.split(';'))
            .filter(|sql| sql.trim().eq_ignore_ascii_case("COMMIT"))
            .count()
    }
}

fn insert() -> Value {
    own_execute("application", "INSERT INTO writes VALUES (1) RETURNING n")
}

fn inserted(answer: &Value) {
    assert_executed(answer, &["n"], &json!([[1]]), 1, "one write");
}

#[test]
fn a_normal_login_and_a_statement_reporting_28p01_never_reset_or_replay() {
    let f = Fixture::start();
    let original = verifier(&f.admin, &f.role);
    server_log::log_everything(&f.postgres);
    inserted(&f.call(&insert()));
    // A single execute may also use Postgres autocommit.
    assert!(f.commits() <= 1);
    let answer = f.call(&own_execute("application", "SELECT fail_statement()"));
    assert_database_error(&answer, "28P01", "the statement failed after login");
    // Unlike the transaction, the sequence increment survives rollback.
    assert_eq!(
        f.admin
            .value("SELECT last_value FROM attempts WHERE is_called")
            .as_deref(),
        Some("1")
    );
    assert_eq!(f.writes(), 1);
    assert!(original == verifier(&f.admin, &f.role));
    assert_eq!(f.failures(), 0);
}

#[test]
fn a_second_password_refusal_ends_the_open() {
    let f = Fixture::start();
    // Expiry survives a password change, so even the repaired login fails.
    f.admin.batch(&format!(
        "ALTER ROLE {} VALID UNTIL '2000-01-01'",
        ident(&f.role)
    ));
    let answer = f.call(&insert());
    assert_error_kind(&answer, "unavailable", "the retry also failed");
    assert_eq!(f.failures(), 2);
    assert_eq!(f.writes(), 0);
}

#[test]
fn drift_on_a_fresh_login_restores_the_stored_password_and_writes_once() {
    let f = Fixture::start();
    f.change_password();
    server_log::log_everything(&f.postgres);
    inserted(&f.call(&insert()));
    assert_eq!(f.failures(), 1);
    assert_eq!(f.writes(), 1);
    let db = f.admin.value("SELECT current_database()").unwrap();
    assert!(f.commits() <= 1);
    assert!(Sql::connect(&f.postgres.url_as(&f.role, &f.password, &db)).is_ok());
}

#[test]
fn concurrent_failed_opens_share_one_repair() {
    let f = Fixture::start();
    f.change_password();
    server_log::log_everything(&f.postgres);
    f.block_repair();
    let requests = vec![(alice(), APP, json!({"calls": [insert()]})); 4];
    let answers = std::thread::scope(|scope| {
        let calls = scope.spawn(|| f.own.at_once(&requests));
        let overlap = wait::eventually_every(Duration::from_secs(3), POLL, || {
            f.failures() >= 2 || calls.is_finished()
        });
        f.admin.batch("ROLLBACK");
        assert!(overlap && f.failures() >= 2, "expected overlapping opens");
        calls.join().unwrap()
    });
    for (response, answers) in answers {
        f.check(&response);
        inserted(&answers[0]);
    }
    assert_eq!(f.writes(), 4);
    // Count only statement entries, never the duplicate duration lines.
    let repairs = server_log::entries(&f.postgres)
        .iter()
        .filter(|e| {
            (e.text.starts_with("LOG:  statement: ") || e.text.starts_with("LOG:  execute "))
                && e.text.contains(&f.role)
                && e.text.to_ascii_uppercase().contains("ALTER ROLE")
        })
        .count();
    assert_eq!(repairs, 1);
}

#[test]
fn a_blocked_repair_is_bounded_and_the_next_open_can_recover() {
    let f = Fixture::start();
    f.change_password();
    f.block_repair();
    let start = Instant::now();
    let answer = f.call(&insert());
    let elapsed = start.elapsed();
    f.admin.batch("ROLLBACK");
    assert_error_kind(&answer, "unavailable", "blocked repair");
    assert!(elapsed < Duration::from_secs(6), "took {elapsed:?}");
    assert_eq!(f.writes(), 0);
    assert_eq!(f.failures(), 1);
    inserted(&f.call(&insert()));
    assert_eq!(f.writes(), 1);
}

#[test]
fn a_short_request_stops_waiting_before_the_connection_deadline() {
    let f = Fixture::start();
    set(&f.own.vm, "request-time", 1);
    f.change_password();
    f.block_repair();
    let request = f
        .own
        .vm
        .request(APP, "/")
        .as_user(&alice())
        .method("POST")
        .json(&json!({"calls": [insert()]}))
        .timeout(Duration::from_secs(8));
    let start = Instant::now();
    let response = request.send();
    let elapsed = start.elapsed();
    f.admin.batch("ROLLBACK");
    f.check(&response);
    assert_ended_at(&response, "time", Some(1));
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    assert_eq!(f.writes(), 0);
}

#[test]
fn a_non_password_login_error_leaves_the_role_alone() {
    let f = Fixture::start();
    f.admin
        .batch(&format!("ALTER ROLE {} NOLOGIN", ident(&f.role)));
    let original = verifier(&f.admin, &f.role);
    let answer = f.call(&own_query("user", "SELECT 1 AS n"));
    assert_error_kind(&answer, "unavailable", "role cannot log in");
    assert!(original == verifier(&f.admin, &f.role));
    assert_eq!(f.failures(), 0);
    f.admin
        .batch(&format!("ALTER ROLE {} LOGIN", ident(&f.role)));
    let answer = f.call(&own_query("user", "SELECT 1 AS n"));
    assert_rows(&answer, &["n"], &json!([[1]]), "login enabled again");
}

#[test]
fn a_shared_database_password_is_never_restored() {
    let postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_shared_login");
    // Scenario creates its shared database on a second disposable Postgres.
    let mut s = Scenario::start_with(&VmOptions::new().memory_cap_mib(768).platform(&platform));
    s.register(RESOURCE);
    s.grant(RESOURCE, READERS, "read");
    s.install(APP, "query.js", &[(RESOURCE, "read")]);
    s.vm = s.vm.restart();
    let admin = s.db.superuser();
    let drift = token();
    let role = &s.db.reader.role;
    admin.batch(&format!(
        "ALTER ROLE {} PASSWORD {}",
        ident(role),
        literal(&drift)
    ));
    let changed = verifier(&admin, role);
    let (response, answer) = s.query(&alice().in_groups(&[READERS]), APP, &ask("SELECT 1 AS n"));
    check_private(
        &s.vm,
        &response,
        &[s.db.reader.password(), &drift, &changed],
    );
    assert_error_kind(&answer, "unavailable", "shared login failed");
    assert!(changed == verifier(&admin, role));
}
