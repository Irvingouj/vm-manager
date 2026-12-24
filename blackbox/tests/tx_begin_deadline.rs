//! A replacement connection gets only the time left for tx.begin.

use std::net::SocketAddr;
use std::thread;
use std::time::{Duration, Instant};

use blackbox::limits;
use blackbox::outbound_surface::DbProxy;
use blackbox::people::wanda;
use blackbox::postgres::shared;
use blackbox::scenario::{READERS, RESOURCE, Scenario, WRITERS, assert_error_kind, resource_body};
use blackbox::shared_database::token;
use blackbox::transactions::{
    APP, FIXTURE, Target, Txs, assert_began, assert_ended, assert_refused_begin_entry, begin,
    commit, counted, delay_transaction_key, of_operations, query_in, rollback, server_sleep,
};
use blackbox::wait;
use blackbox::{Platform, Response, User, VmOptions};
use serde_json::{Value, json};

const OWN_STATEMENT_TIME: Duration = Duration::from_secs(5);
const OWN_KEY_DELAY: Duration = Duration::from_millis(2_500);
const TIMER_MARGIN: Duration = Duration::from_millis(1_200);
const EARLY_MARGIN: Duration = Duration::from_millis(700);
const DELAY_MARGIN: Duration = Duration::from_millis(200);
const PROXY_TICK: Duration = Duration::from_millis(20);
const IDENTITY_AND_PID: &str =
    "select user_id, application, actor, request, pg_backend_pid() from vm.identity()";
const IDENTITY: &str = "select user_id, application, actor, request from vm.identity()";

fn own_database_through_proxy(prefix: &str) -> (DbProxy, Txs) {
    let postgres = shared();
    let target = format!("{}:{}", postgres.host(), postgres.port())
        .parse()
        .expect("the Postgres's address");
    let proxy = DbProxy::start(target);
    let name = format!("{prefix}_{}", token());
    let platform = Platform::on_address(postgres, &name, proxy.address());
    let t = Txs::start_with(&VmOptions::new().platform(&platform));
    (proxy, t)
}

struct NestedOwnFixture {
    startup: DbProxy,
    reused: DbProxy,
    txs: Txs,
}

impl NestedOwnFixture {
    fn warm_for_stale_retry(&self, user: &User, target: Target<'_>) -> i64 {
        let old_pid = warm_own_connection(&self.txs, user, target);
        assert_eq!(
            self.txs.own_runtime_sessions(),
            vec![old_pid],
            "expected only the warmed own database runtime backend before the request"
        );
        // Only an own-database keyed begin carries this text; the old pooled
        // connection is held there, before the key lookup reaches Postgres.
        self.reused.arm("vm.transaction_key");
        old_pid
    }
}

fn own_database_through_nested_proxies(prefix: &str) -> NestedOwnFixture {
    let postgres = shared();
    let target: SocketAddr = format!("{}:{}", postgres.host(), postgres.port())
        .parse()
        .expect("the Postgres's address");
    let startup = DbProxy::start(target);
    let reused = DbProxy::start(startup.address());
    let name = format!("{prefix}_{}", token());
    let platform = Platform::on_address(postgres, &name, reused.address());
    let txs = Txs::start_with(&VmOptions::new().platform(&platform));
    NestedOwnFixture {
        startup,
        reused,
        txs,
    }
}

fn warm_own_connection(t: &Txs, user: &User, target: Target<'_>) -> i64 {
    let (_, warm) = t.run(
        user,
        APP,
        &[
            begin(target, "read", "warm"),
            query_in("warm", "select pg_backend_pid()"),
            commit("warm"),
        ],
    );
    let pid = counted(&warm[1], "pooled own connection");
    assert_ended(&warm[2], "return the own connection");
    pid
}

fn fail_held_proxy(proxy: &DbProxy, context: &str) {
    proxy.fail();
    assert!(
        wait::eventually_every(Duration::from_secs(2), PROXY_TICK, || proxy.held() == 0),
        "{context}: the held connection was not released by the proxy failure"
    );
}

fn assert_refused_unavailable_begin(t: &Txs, response: &Response, answer: &Value, context: &str) {
    assert_error_kind(answer, "unavailable", context);
    let entries = t.entries_of(response);
    assert_eq!(
        entries.iter().filter(|e| e["operation"] == "begin").count(),
        1,
        "{context}: expected exactly one begin entry, got {entries:?}"
    );
    assert_refused_begin_entry(&entries, "unavailable", context);
}

fn assert_no_runtime_sessions(t: &Txs, context: &str) {
    let left = wait::poll_until(
        Duration::from_secs(5),
        Duration::from_millis(50),
        || t.own_runtime_sessions(),
        Vec::is_empty,
    );
    assert!(
        left.is_empty(),
        "{context}: expected no session of the own database's runtime role left, but Postgres shows {left:?}"
    );
    let still = t.sessions_in_transaction(Target::Own("user"), Duration::from_secs(5));
    assert!(
        still.is_empty(),
        "{context}: expected no runtime session left in a transaction, but Postgres shows:\n{still:#?}"
    );
}

fn assert_fresh_recovery(t: &Txs, user: &User, old_pid: i64, context: &str) {
    let (response, recovered) = t.run(
        user,
        APP,
        &[
            begin(Target::Own("user"), "read", "after"),
            query_in("after", "select pg_backend_pid()"),
            rollback("after"),
        ],
    );
    assert_began(&recovered[0], context);
    assert_ne!(
        counted(&recovered[1], "fresh own connection"),
        old_pid,
        "{context}: the recovered begin must use a fresh backend"
    );
    assert_ended(&recovered[2], context);
    let entries = t.entries_of(&response);
    let begins = of_operations(&entries, &["begin"]);
    assert_eq!(
        begins.len(),
        1,
        "{context}: expected one begin entry, got {entries:?}"
    );
    assert_eq!(
        begins[0]["outcome"], "allowed",
        "{context}: recovery must begin without a failed entry: {entries:?}"
    );
    assert!(
        begins[0]["transaction"].as_str().is_some(),
        "{context}: a recovered begin carries its transaction id: {entries:?}"
    );
}

/// Holds the old pooled connection at its keyed begin, proves it is the old
/// own-database runtime backend, consumes the deterministic delay, fails it,
/// and holds the replacement startup packet. Returns the moment the
/// replacement was observed held.
fn hold_stale_retry_until_replacement(fixture: &NestedOwnFixture, old_pid: i64) -> Instant {
    let t = &fixture.txs;
    assert!(
        wait::eventually_every(Duration::from_secs(3), PROXY_TICK, || fixture.reused.held()
            == 1),
        "the pooled own database connection did not reach the keyed begin"
    );
    let held_at = Instant::now();
    assert_eq!(
        t.own_runtime_sessions(),
        vec![old_pid],
        "expected only the old own database runtime backend while the pooled connection is held"
    );

    // A deterministic server-side delay, observed by its return, consumes
    // part of the original begin deadline before the old connection fails.
    server_sleep(&t.own, OWN_KEY_DELAY);
    let consumed = held_at.elapsed();
    assert!(
        consumed >= OWN_KEY_DELAY.saturating_sub(DELAY_MARGIN),
        "the control delay returned too early: {consumed:?}"
    );
    assert_eq!(
        fixture.reused.held(),
        1,
        "the pooled connection was not held for the delay"
    );
    assert_eq!(
        t.own_runtime_sessions(),
        vec![old_pid],
        "expected only the old own database runtime backend before failing the pooled connection"
    );

    // Arm the upstream proxy only once the old connection is held, and match
    // only the own runtime role's startup packet.
    fixture.startup.arm(&format!("user\0{}", t.own.runtime));
    fixture.reused.fail();
    assert!(
        wait::eventually_every(Duration::from_secs(2), PROXY_TICK, || fixture
            .startup
            .held()
            == 1),
        "the host did not try a replacement connection with the own runtime role"
    );
    Instant::now()
}

#[test]
fn replacement_authentication_shares_the_original_begin_deadline() {
    let s = Scenario::start();
    let db = &s.db;
    let startup = DbProxy::start(format!("{}:{}", db.host(), db.port()).parse().unwrap());
    let reused = DbProxy::start(startup.address());
    let mut body = resource_body(RESOURCE, db, &db.reader);
    body["connection"]["host"] = json!("127.0.0.1");
    body["connection"]["port"] = json!(reused.address().port());
    s.register_body(RESOURCE, &body);
    s.grant(RESOURCE, READERS, "read");
    s.install(APP, FIXTURE, &[(RESOURCE, "read")]);
    limits::set(&s.vm, "statement-time", 4);

    let user = wanda().in_groups(&[READERS]);
    let open = |name| begin(Target::Shared(RESOURCE), "read", name);
    let (_, warm) = s.run(
        &user,
        APP,
        &json!({"steps": [
            open("warm"), query_in("warm", "select pg_backend_pid()"), commit("warm")
        ]}),
    );
    let old_pid = counted(&warm[1], "pooled connection");
    assert_ended(&warm[2], "return the connection");

    // Arm both before the request: only an already authenticated session
    // can reach BEGIN. Match the startup packet by field name, before any
    // authentication challenge. Never read or print the proxy trace.
    startup.arm("user\0");
    reused.arm("BEGIN");
    let (response, answers) = thread::scope(|scope| {
        let started = Instant::now();
        let request = scope.spawn(|| s.run(&user, APP, &json!({"steps": [open("probe")]})));
        let tick = Duration::from_millis(20);
        assert!(
            wait::eventually_every(Duration::from_secs(2), tick, || reused.held() == 1),
            "no BEGIN on the pooled connection"
        );
        let held = Instant::now();
        thread::sleep(Duration::from_millis(2400));
        reused.fail();
        assert!(
            wait::eventually_every(Duration::from_secs(1), tick, || startup.held() == 1),
            "the host did not try a replacement connection"
        );

        // The original deadline is at most 4 s after observing BEGIN.
        // A fresh deadline would be at least 6.4 s after that observation.
        // Keep authentication blocked until the answer or the 5 s cutoff.
        let answered = wait::eventually_every(
            Duration::from_secs(5).saturating_sub(held.elapsed()),
            tick,
            || request.is_finished(),
        );
        let elapsed = started.elapsed();
        let since_begin = held.elapsed();
        let still_held = startup.held();
        startup.release();
        let result = request.join().unwrap();
        assert_eq!(still_held, 1);
        assert!(
            answered && since_begin < Duration::from_millis(5500),
            "missed the original deadline: {since_begin:?} since BEGIN"
        );
        assert!(
            elapsed >= Duration::from_millis(3800),
            "answered too early: {elapsed:?}"
        );
        result
    });
    assert_error_kind(&answers[0], "unavailable", "replacement timed out");
    assert_refused_begin_entry(
        &s.entries_of(&response),
        "unavailable",
        "replacement timed out",
    );

    // Fill the request's four places on the same Resource, then settle each.
    let names = ["a", "b", "c", "d"];
    let mut steps = names.map(open).to_vec();
    steps.push(query_in("a", "select pg_backend_pid()"));
    steps.extend(names.map(commit));
    let (_, recovered) = s.run(&user, APP, &json!({"steps": steps}));
    assert_eq!(recovered.len(), steps.len());
    for answer in &recovered[..4] {
        assert_began(answer, "after replacement timeout");
    }
    assert_ne!(counted(&recovered[4], "fresh connection"), old_pid);
    for answer in &recovered[5..] {
        assert_ended(answer, "release recovered connection");
    }
}

#[test]
fn own_database_begin_key_delay_fits_one_statement_budget() {
    let (proxy, t) = own_database_through_proxy("vm_plat_own_key_ok");
    limits::set(t.vm(), "statement-time", OWN_STATEMENT_TIME.as_secs());
    let user = wanda().in_groups(&[READERS, WRITERS]);
    let own = Target::Own("user");
    let old_pid = warm_own_connection(&t, &user, own);
    delay_transaction_key(&t.own, OWN_KEY_DELAY);
    let key_sql = t.own.superuser();
    let key_started = Instant::now();
    assert!(
        key_sql.value("SELECT vm.transaction_key()").is_some(),
        "the delayed transaction key answered no value"
    );
    let key_took = key_started.elapsed();
    assert!(
        key_took >= OWN_KEY_DELAY.saturating_sub(DELAY_MARGIN),
        "the transaction key delay was bypassed: a direct key lookup took {key_took:?}"
    );

    let (response, answers) = t.run(
        &user,
        APP,
        &[
            begin(own, "write", "a"),
            query_in("a", IDENTITY_AND_PID),
            rollback("a"),
            begin(own, "write", "b"),
            query_in("b", IDENTITY_AND_PID),
            commit("b"),
        ],
    );
    assert_eq!(answers.len(), 6, "{answers:?}");
    let expected = json!([[user.id, APP, "user", response.request_id(), old_pid]]);
    assert_began(&answers[0], "own begin within the statement budget");
    assert_eq!(
        answers[1]["ok"]["rows"], expected,
        "vm.identity() in the own transaction"
    );
    assert_ended(&answers[2], "rollback the own transaction");
    assert_began(&answers[3], "second own begin within the statement budget");
    assert_eq!(
        answers[4]["ok"]["rows"], expected,
        "vm.identity() in the second own transaction"
    );
    assert_ended(&answers[5], "commit the own transaction");

    let entries = t.entries_of(&response);
    let begins = of_operations(&entries, &["begin"]);
    assert_eq!(
        begins.len(),
        2,
        "expected two begin entries, got {entries:?}"
    );
    for entry in begins {
        assert_eq!(
            entry["outcome"], "allowed",
            "a begin within the statement budget must not fail: {entry}"
        );
        assert!(
            entry["transaction"].as_str().is_some(),
            "a successful begin carries its transaction id: {entry}"
        );
    }
    drop(proxy);
}

#[test]
fn own_database_begin_key_and_attach_share_one_deadline() {
    let (proxy, t) = own_database_through_proxy("vm_plat_own_key_deadline");
    limits::set(t.vm(), "statement-time", OWN_STATEMENT_TIME.as_secs());
    let user = wanda().in_groups(&[READERS, WRITERS]);
    let own = Target::Own("user");
    let old_pid = warm_own_connection(&t, &user, own);
    delay_transaction_key(&t.own, OWN_KEY_DELAY);

    let remaining = OWN_STATEMENT_TIME.saturating_sub(OWN_KEY_DELAY);
    proxy.arm("vm.ctx");
    let (response, answers) = thread::scope(|scope| {
        let request = scope.spawn(|| t.run(&user, APP, &[begin(own, "write", "probe")]));
        assert!(
            wait::eventually_every(Duration::from_secs(10), PROXY_TICK, || proxy.held() == 1),
            "the own database begin did not reach the identity attach through the proxy"
        );
        let held_at = Instant::now();

        let answered = wait::eventually_every(remaining + TIMER_MARGIN, PROXY_TICK, || {
            request.is_finished()
        });
        let since_held = held_at.elapsed();
        let still_held = proxy.held();
        fail_held_proxy(&proxy, "own begin key plus attach deadline");
        let result = request.join().unwrap();
        assert_eq!(
            still_held, 1,
            "the identity attach reached Postgres instead of remaining held"
        );
        assert!(
            answered,
            "the own database begin did not finish within the remaining budget: {since_held:?} since attach was held"
        );
        assert!(
            since_held >= remaining.saturating_sub(EARLY_MARGIN),
            "answered before the remaining statement budget ran out: {since_held:?} since attach was held"
        );
        assert!(
            since_held < remaining + TIMER_MARGIN,
            "the attach got a fresh budget after the key lookup: {since_held:?} since attach was held, expected about {remaining:?}"
        );
        result
    });
    assert_refused_unavailable_begin(
        &t,
        &response,
        &answers[0],
        "own begin key plus attach deadline",
    );
    assert_no_runtime_sessions(&t, "after the own begin attach deadline");
    assert_fresh_recovery(&t, &user, old_pid, "own begin after the failed one");
}

#[test]
fn stale_own_database_connection_retry_shares_the_original_begin_deadline() {
    let fixture = own_database_through_nested_proxies("vm_plat_own_stale_deadline");
    limits::set(
        fixture.txs.vm(),
        "statement-time",
        OWN_STATEMENT_TIME.as_secs(),
    );
    let user = wanda().in_groups(&[READERS, WRITERS]);
    let own = Target::Own("user");
    let old_pid = fixture.warm_for_stale_retry(&user, own);
    let remaining = OWN_STATEMENT_TIME.saturating_sub(OWN_KEY_DELAY);
    let (response, answers) = thread::scope(|scope| {
        let request = scope.spawn(|| fixture.txs.run(&user, APP, &[begin(own, "write", "probe")]));
        let retry_at = hold_stale_retry_until_replacement(&fixture, old_pid);

        let answered = wait::eventually_every(remaining + TIMER_MARGIN, PROXY_TICK, || {
            request.is_finished()
        });
        let since_retry = retry_at.elapsed();
        let still_held = fixture.startup.held();
        fail_held_proxy(&fixture.startup, "stale retry deadline");
        let result = request.join().unwrap();
        assert_eq!(
            still_held, 1,
            "the replacement connection reached Postgres instead of remaining held"
        );
        assert!(
            answered,
            "the stale retry did not finish within the remaining budget: {since_retry:?} since the replacement was held"
        );
        assert!(
            since_retry >= remaining.saturating_sub(EARLY_MARGIN),
            "answered before the remaining statement budget ran out: {since_retry:?} since the replacement was held"
        );
        assert!(
            since_retry < remaining + TIMER_MARGIN,
            "the replacement got a fresh budget instead of sharing the original one: {since_retry:?} since the replacement was held, expected about {remaining:?}"
        );
        result
    });
    assert_refused_unavailable_begin(&fixture.txs, &response, &answers[0], "stale retry deadline");
    assert_no_runtime_sessions(&fixture.txs, "after the stale retry deadline");
    assert_fresh_recovery(
        &fixture.txs,
        &user,
        old_pid,
        "own begin after the stale retry deadline",
    );
}

#[test]
fn stale_own_database_connection_retry_recovers_on_a_fresh_connection() {
    let fixture = own_database_through_nested_proxies("vm_plat_own_stale_ok");
    limits::set(
        fixture.txs.vm(),
        "statement-time",
        OWN_STATEMENT_TIME.as_secs(),
    );
    let user = wanda().in_groups(&[READERS, WRITERS]);
    let own = Target::Own("user");
    let old_pid = fixture.warm_for_stale_retry(&user, own);
    let steps = [
        begin(own, "write", "a"),
        query_in("a", "select pg_backend_pid()"),
        query_in("a", IDENTITY),
        rollback("a"),
        begin(own, "write", "b"),
        query_in("b", "select pg_backend_pid()"),
        query_in("b", IDENTITY),
        commit("b"),
    ];
    let (response, answers) = thread::scope(|scope| {
        let request = scope.spawn(|| fixture.txs.run(&user, APP, &steps));
        let _retry_at = hold_stale_retry_until_replacement(&fixture, old_pid);
        fixture.startup.release();
        assert!(
            wait::eventually_every(Duration::from_secs(2), PROXY_TICK, || fixture
                .startup
                .held()
                == 0),
            "the held replacement startup was not released"
        );
        request.join().unwrap()
    });

    assert_eq!(answers.len(), steps.len(), "{answers:?}");
    assert_began(&answers[0], "begin after replacement");
    let fresh_pid = counted(&answers[1], "fresh backend after replacement");
    assert_ne!(
        fresh_pid, old_pid,
        "the retried begin must run on a fresh backend"
    );
    let request = response.request_id();
    assert_eq!(
        answers[2]["ok"]["rows"],
        json!([[user.id, APP, "user", request]]),
        "vm.identity() in the first recovered transaction"
    );
    assert_ended(&answers[3], "rollback the recovered transaction");
    assert_began(&answers[4], "second begin after replacement");
    assert_eq!(
        counted(&answers[5], "fresh pooled backend"),
        fresh_pid,
        "the fresh connection returns to the pool"
    );
    assert_eq!(
        answers[6]["ok"]["rows"],
        json!([[user.id, APP, "user", request]]),
        "vm.identity() in the second recovered transaction"
    );
    assert_ended(&answers[7], "commit the recovered transaction");

    let entries = fixture.txs.entries_of(&response);
    assert_eq!(entries.len(), steps.len(), "{entries:?}");
    let begins = of_operations(&entries, &["begin"]);
    assert_eq!(
        begins.len(),
        2,
        "expected two begin entries, got {entries:?}"
    );
    for entry in begins {
        assert_eq!(
            entry["outcome"], "allowed",
            "recovery must not leave a failed begin entry: {entry}"
        );
        assert!(
            entry["transaction"].as_str().is_some(),
            "a successful begin carries its transaction id: {entry}"
        );
    }
    let sessions = wait::poll_until(
        Duration::from_secs(5),
        Duration::from_millis(50),
        || fixture.txs.own_runtime_sessions(),
        |sessions| sessions == &vec![fresh_pid],
    );
    assert_eq!(
        sessions,
        vec![fresh_pid],
        "expected only the fresh runtime session after recovery"
    );
}
