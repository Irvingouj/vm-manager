//! What the tests of a write whose answer is lost share (CONTRACT.md, "A
//! write whose answer is lost", and "Contributors and sharing: Opening an
//! Application" for an Application's two lists): a Postgres of the test's
//! own for the platform database, on which the harness can make every
//! commit that wrote something wait, and let commits through again.
//!
//! How commits are held: the harness's Postgres is started with
//! `synchronous_commit=off`, for speed; a commit waits for a standby only
//! with it on, so it is turned on for the role the program connects as (the
//! superuser) before the program opens its first session. Then
//! `synchronous_standby_names` naming a standby that does not exist, and a
//! reload: reads are answered, a commit that wrote waits (`SyncRep` in
//! `pg_stat_activity`), still holding its locks and not yet seen by anyone
//! else. Resetting it and reloading lets the waiting commits land. The
//! program gives up on a write after its limit for an operation on the
//! platform database (20 s) and answers `503` `unavailable`; the commit is
//! still on its way then.
//!
//! The Applications' requests, the API's answers and the host's decisions
//! are seen from outside: the program's `host-call` record says what the
//! host decided at the moment of a call, before its Operation log entry
//! (which waits with every other commit) is written.

use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::api::assert_api_error;
use crate::http::{Request, Response, User};
use crate::outbound_surface::DbProxy;
use crate::postgres::{Platform, PrivatePostgres};
use crate::records::{event, user_of};
use crate::scenario::{RESOURCE, sql_on};
use crate::shared_database::token;
use crate::sql::Sql;
use crate::vm::Vm;
use crate::wait::poll_until;

/// How long the program may take to answer while the platform database
/// holds commits: what it answers then it answers at once.
pub const QUICK: Duration = Duration::from_secs(2);

/// How long the program has, once commits go through, to have read what
/// became of a write whose answer was lost.
pub const SETTLE: Duration = Duration::from_secs(15);

/// How long the harness waits for the answer of a write the program gives
/// up on (it does after 20 s).
pub const LOST_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the harness waits for something it has caused to be seen (a
/// commit waiting, a record written).
const SEEN_WITHIN: Duration = Duration::from_secs(10);

/// A Postgres of the test's own on which commits can be held.
pub struct HeldPostgres {
    postgres: PrivatePostgres,
}

impl HeldPostgres {
    /// Starts it and turns `synchronous_commit` on for the role the program
    /// will connect as. Commits go through until [`HeldPostgres::hold`].
    pub fn start() -> Self {
        let postgres = PrivatePostgres::start()
            .unwrap_or_else(|e| panic!("the harness could not start a Postgres of its own: {e}"));
        let held = Self { postgres };
        held.superuser()
            .batch("ALTER ROLE CURRENT_USER SET synchronous_commit = on");
        held
    }

    /// The Postgres itself.
    pub fn postgres(&self) -> &PrivatePostgres {
        &self.postgres
    }

    /// A platform database of this name on it, as its superuser (the role
    /// whose commits are held).
    pub fn platform(&self, name: &str) -> Platform {
        Platform::on(&self.postgres, name)
    }

    /// A new connection of the harness's superuser.
    pub fn superuser(&self) -> Sql {
        Sql::connect(&self.postgres.url("postgres"))
            .unwrap_or_else(|e| panic!("the harness cannot reach its own Postgres: {e}"))
    }

    /// Makes every commit that wrote something wait.
    pub fn hold(&self) {
        self.set_standby(Some("nobody"));
    }

    /// Lets commits through again, those waiting included.
    pub fn let_through(&self) {
        self.set_standby(None);
    }

    /// How many commits are waiting.
    pub fn waiting(&self) -> usize {
        self.superuser()
            .value("SELECT count(*) FROM pg_stat_activity WHERE wait_event = 'SyncRep'")
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    /// Waits until at least `at_least` commits are waiting; the harness's
    /// own check fails otherwise.
    pub fn wait_for_waiting(&self, at_least: usize, context: &str) {
        let now = poll_until(
            SEEN_WITHIN,
            Duration::from_millis(20),
            || self.waiting(),
            |now| *now >= at_least,
        );
        assert!(
            now >= at_least,
            "the harness's own check, {context}: expected {at_least} commits waiting at the test Postgres within {SEEN_WITHIN:?}, {now} are"
        );
    }

    /// Waits until no commit is waiting any more: every write that was on
    /// its way has landed. The harness's own check fails otherwise.
    pub fn wait_until_none_waiting(&self, context: &str) {
        let now = poll_until(
            SEEN_WITHIN,
            Duration::from_millis(20),
            || self.waiting(),
            |now| *now == 0,
        );
        assert!(
            now == 0,
            "the harness's own check, {context}: expected no commit waiting at the test Postgres within {SEEN_WITHIN:?} once commits go through, {now} are"
        );
    }

    /// Fails (as the harness's own check) unless at least `at_least`
    /// commits are waiting now.
    pub fn assert_waiting(&self, at_least: usize, context: &str) {
        let now = self.waiting();
        assert!(
            now >= at_least,
            "the harness's own check, {context}: expected {at_least} commits still on their way at the test Postgres, {now} are"
        );
    }

    /// How many lines of the server's log name `synchronous_standby_names`.
    fn reloads_seen(&self) -> usize {
        self.postgres
            .server_log()
            .lines()
            .filter(|l| l.contains("synchronous_standby_names"))
            .count()
    }

    /// Sets `synchronous_standby_names` (or resets it with `None`) and
    /// reloads, waiting until the server's log shows the server took it,
    /// and a little more for every server process to have taken it before
    /// its next command.
    fn set_standby(&self, value: Option<&str>) {
        let sql = self.superuser();
        let before = self.reloads_seen();
        match value {
            Some(value) => sql.batch(&format!(
                "ALTER SYSTEM SET synchronous_standby_names = '{value}'"
            )),
            None => sql.batch("ALTER SYSTEM RESET synchronous_standby_names"),
        };
        sql.batch("SELECT pg_reload_conf()");
        let seen = poll_until(
            SEEN_WITHIN,
            Duration::from_millis(20),
            || self.reloads_seen(),
            |seen| *seen != before,
        );
        assert!(
            seen != before,
            "the harness's own check: expected the test Postgres to take the new configuration\n{}",
            self.postgres.server_log()
        );
        thread::sleep(Duration::from_millis(300));
    }
}

/// Sends `request`, which must be answered within [`QUICK`]: what the
/// program answers while it cannot tell what became of a write.
pub fn quickly(vm: &Vm, request: &Request, context: &str) -> Response {
    let began = Instant::now();
    let response = request
        .try_send()
        .unwrap_or_else(|e| vm.fail(&format!("{context}: no answer ({e})")));
    let took = began.elapsed();
    assert!(
        took < QUICK,
        "{context}: expected an answer at once, without waiting for the platform database, it took {took:?}\n{}",
        response.describe()
    );
    response
}

/// Fails unless this is the `503` with `retry-after` of an Application the
/// program cannot tell how to serve now.
pub fn assert_503_retry(response: &Response, context: &str) {
    assert!(
        response.status == 503 && response.header("retry-after").is_some(),
        "{context}: expected `503` with `retry-after`, nothing served on a guess, got\n{}",
        response.describe()
    );
}

/// The `host-call` record of this User's call, waiting up to a few
/// seconds; `None` when none is written by then. (Each call a test makes
/// while commits are held is made by a User of its own.)
pub fn host_call_of(vm: &Vm, user: &str) -> Option<Value> {
    poll_until(
        SEEN_WITHIN,
        Duration::from_millis(20),
        || {
            vm.records()
                .into_iter()
                .find(|r| event(r) == "host-call" && user_of(r) == Some(user))
        },
        Option::is_some,
    )
}

/// `Ok` when the `host-call` record of this User's call says the host
/// refused it with `reason`, else what it says instead, for the failure.
pub fn host_call_refused(vm: &Vm, user: &str, reason: &str) -> Result<(), String> {
    match host_call_of(vm, user) {
        Some(record)
            if record["outcome"].as_str() == Some("refused")
                && record["reason"].as_str() == Some(reason) =>
        {
            Ok(())
        }
        Some(record) => Err(format!(
            "expected the host to decide {user:?}'s call `refused` {reason:?} at the moment of the call, its `host-call` record says {record}"
        )),
        None => Err(format!(
            "expected a `host-call` record for {user:?}'s call within {SEEN_WITHIN:?}, there is none"
        )),
    }
}

/// A write whose answer the proxy drops (the chunk holding `needle`):
/// answered `503` `unavailable` within the program's own limit, with the
/// write's connection held by the proxy.
pub fn lose_dropped(proxy: &DbProxy, needle: &str, request: &Request, what: &str) {
    proxy.arm(needle);
    let began = Instant::now();
    let answer = request
        .try_send()
        .unwrap_or_else(|e| panic!("{what}: expected `503` `unavailable`, no answer ({e})"));
    assert_api_error(&answer, 503, "unavailable");
    assert!(
        began.elapsed() < Duration::from_secs(40),
        "{what}: expected the `503` within the program's own limit, it took {:?}",
        began.elapsed()
    );
    assert_eq!(
        proxy.held(),
        1,
        "{what}: the harness's own check: expected the proxy to hold the write's connection ({needle:?} in a chunk), it held {}; first bytes: {:?}",
        proxy.held(),
        proxy.held_chunks()
    );
}

/// The host's answer to the one call of a request to the fixture: `200`
/// from the Application, and the first of its `answers`.
pub fn answer_of(vm: &Vm, response: &Response, context: &str) -> Value {
    if response.status != 200 {
        vm.fail(&format!(
            "{context}: expected `200` from the Application with the host's answer, got\n{}",
            response.describe()
        ));
    }
    response.json()["answers"][0].clone()
}

/// A Postgres of the test's own, a proxy in front of it, and the platform
/// database `name` reached through that proxy.
pub fn behind_a_proxy(name: &str) -> (PrivatePostgres, DbProxy, Platform) {
    let postgres = PrivatePostgres::start().expect("a Postgres of the test's own");
    let target = format!("{}:{}", postgres.host(), postgres.port())
        .parse()
        .expect("the Postgres's address");
    let proxy = DbProxy::start(target);
    let platform = Platform::on_address(&postgres, name, proxy.address());
    (postgres, proxy, platform)
}

/// `{ resource, sql }` inserting a row whose body is `marker` into `notes`,
/// returning it: a write, with its marker in the statement's text so that
/// the shared database's log shows whether it was sent.
pub fn insert_note(resource: &str, marker: &str) -> Value {
    sql_on(
        resource,
        &format!("insert into notes (body) values ('{marker}') returning body"),
    )
}

/// The answer of a write sent while commits are held, which the program
/// gives up on: `503` `unavailable`. Fails unless `answer` came and is
/// that; `what` says which request it answers.
pub fn assert_lost(answer: Result<Response, String>, what: &str) {
    let answer =
        answer.unwrap_or_else(|e| panic!("{what}: expected `503` `unavailable`, no answer ({e})"));
    assert_api_error(&answer, 503, "unavailable");
}

/// The Group the Users of these tests are in.
pub const CREW: &str = "crew";

/// A User of [`CREW`]. Each call made while commits are held is made by a
/// User of its own, so that its `host-call` record can be found.
pub fn crew(id: &str) -> User {
    User::new(id).in_groups(&[CREW])
}

/// A fresh marker for a write.
pub fn marker(what: &str) -> String {
    format!("{what}-{}", token())
}

/// `{ resource, sql }` on [`RESOURCE`] saying which role the statement ran
/// as.
pub fn who() -> Value {
    sql_on(RESOURCE, "select current_user as who")
}

/// `POST /` of `fixtures/operations.js` on `application` as `user` with one
/// call, waiting as long as a write the program gives up on.
pub fn call_request(vm: &Vm, user: &User, application: &str, call: &Value) -> Request {
    vm.request(application, "/")
        .as_user(user)
        .method("POST")
        .json(&json!({ "calls": [call] }))
        .timeout(LOST_WRITE_TIMEOUT)
}

/// One call to `application` as `user`, sent and answered `200` now: the
/// host's answer.
pub fn call(vm: &Vm, user: &User, application: &str, call: &Value, context: &str) -> Value {
    let response = call_request(vm, user, application, call).send();
    answer_of(vm, &response, context)
}

/// Holds commits and sends `request`: answered `503` `unavailable` with its
/// commit waiting.
pub fn lose_held(postgres: &HeldPostgres, request: Request, what: &str) {
    postgres.hold();
    let waiting = postgres.waiting() + 1;
    thread::scope(|scope| {
        let sending = scope.spawn(move || request.try_send());
        postgres.wait_for_waiting(waiting, what);
        assert_lost(sending.join().unwrap(), what);
    });
    postgres.assert_waiting(waiting, what);
}

/// Sends `request` and gives up on it after `wait`, as a sender does whose
/// write is held: no answer must come by then.
pub fn given_up(request: Request, wait: Duration, what: &str) {
    let answer = request.timeout(wait).try_send();
    assert!(
        answer.is_err(),
        "the harness's own check, {what}: expected no answer within {wait:?} (the write is held), got {:?}",
        answer.map(|a| a.status)
    );
}

/// Holds commits and sends `request`, given up by its sender after 4 s,
/// with its commit waiting.
pub fn give_up_held(postgres: &HeldPostgres, request: Request, what: &str) {
    postgres.hold();
    let waiting = postgres.waiting() + 1;
    thread::scope(|scope| {
        let sending = scope.spawn(move || given_up(request, Duration::from_secs(4), what));
        postgres.wait_for_waiting(waiting, what);
        sending.join().unwrap();
    });
    postgres.assert_waiting(waiting, what);
}

/// The client disconnects before the server's own write timeout. Read
/// concurrently while the old value is still visible in Postgres. An
/// owner can still be waiting for the commit or already doing read-back.
/// Return that concurrent answer once the held commit has landed.
pub fn abandon_write(
    postgres: &HeldPostgres,
    write: Request,
    read: Request,
    what: &str,
) -> Response {
    give_up_held(postgres, write, what);
    let concurrent = read.timeout(QUICK).try_send();
    postgres.assert_waiting(1, what);
    postgres.let_through();
    postgres.wait_until_none_waiting(what);
    let answer = concurrent.unwrap_or_else(|e| panic!("{what}: concurrent read failed: {e}"));
    assert!(
        matches!(answer.status, 200 | 503),
        "{what}: unexpected concurrent status {}",
        answer.status
    );
    answer
}

/// Sends the request `make` builds until it is answered something but `503`
/// (allowed for a short while: the program is finding the Resource out),
/// within 5 s. A `409` at any point fails.
pub fn asked_again(make: &dyn Fn() -> Request, what: &str) -> Response {
    poll_until(
        Duration::from_secs(5),
        Duration::from_millis(250),
        || {
            let answer = make().send();
            assert_ne!(
                answer.status,
                409,
                "{what}: expected never `409` because of the program's own earlier write, got\n{}",
                answer.describe()
            );
            answer
        },
        |answer| answer.status != 503,
    )
}
