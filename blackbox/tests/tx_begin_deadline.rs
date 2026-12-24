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
    commit, counted, delay_transaction_key, of_operations, query_in, rollback,
};
use blackbox::wait;
use blackbox::{Platform, User, VmOptions};
use serde_json::json;

const OWN_STATEMENT_TIME: u64 = 5;
const OWN_KEY_DELAY: &str = "2.5";
const OWN_KEY_DELAY_MS: u64 = 2_500;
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

fn own_database_through_nested_proxies(prefix: &str) -> (DbProxy, DbProxy, Txs) {
    let postgres = shared();
    let target: SocketAddr = format!("{}:{}", postgres.host(), postgres.port())
        .parse()
        .expect("the Postgres's address");
    let startup = DbProxy::start(target);
    let reused = DbProxy::start(startup.address());
    let name = format!("{prefix}_{}", token());
    let platform = Platform::on_address(postgres, &name, reused.address());
    let t = Txs::start_with(&VmOptions::new().platform(&platform));
    (startup, reused, t)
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
    limits::set(t.vm(), "statement-time", OWN_STATEMENT_TIME);
    let user = wanda().in_groups(&[READERS, WRITERS]);
    let own = Target::Own("user");
    let old_pid = warm_own_connection(&t, &user, own);
    delay_transaction_key(&t.own, OWN_KEY_DELAY);

    let started = Instant::now();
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
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(2 * OWN_KEY_DELAY_MS - 200),
        "the transaction key delay was bypassed: two begins took {elapsed:?}"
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
    limits::set(t.vm(), "statement-time", OWN_STATEMENT_TIME);
    let user = wanda().in_groups(&[READERS, WRITERS]);
    let own = Target::Own("user");
    let old_pid = warm_own_connection(&t, &user, own);
    delay_transaction_key(&t.own, OWN_KEY_DELAY);

    proxy.arm("vm.ctx");
    let (response, answers) = thread::scope(|scope| {
        let started = Instant::now();
        let request = scope.spawn(|| t.run(&user, APP, &[begin(own, "write", "probe")]));
        assert!(
            wait::eventually_every(Duration::from_secs(10), PROXY_TICK, || proxy.held() == 1),
            "the own database begin did not reach the identity attach through the proxy"
        );
        let held_at = Instant::now();
        let delayed = held_at.duration_since(started);
        assert!(
            delayed >= Duration::from_millis(OWN_KEY_DELAY_MS - 500),
            "the key lookup delay did not finish before the attach was held: {delayed:?}"
        );

        let answered =
            wait::eventually_every(Duration::from_secs(7), PROXY_TICK, || request.is_finished());
        let elapsed = started.elapsed();
        let since_held = held_at.elapsed();
        let still_held = proxy.held();
        proxy.fail();
        assert!(
            wait::eventually_every(Duration::from_secs(2), PROXY_TICK, || proxy.held() == 0),
            "the held attach connection was not released by the proxy failure"
        );
        let result = request.join().unwrap();
        assert_eq!(
            still_held, 1,
            "the identity attach reached Postgres instead of remaining held"
        );
        assert!(
            answered,
            "the own database begin did not finish within the deadline: {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(OWN_STATEMENT_TIME * 1000 - 700),
            "answered before the statement budget ran out: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(OWN_KEY_DELAY_MS + OWN_STATEMENT_TIME * 1000 - 1200),
            "the attach got a fresh budget after the key lookup: total {elapsed:?}, {since_held:?} since attach was held"
        );
        result
    });
    assert_error_kind(
        &answers[0],
        "unavailable",
        "own begin key plus attach deadline",
    );
    let entries = t.entries_of(&response);
    assert_eq!(
        entries.iter().filter(|e| e["operation"] == "begin").count(),
        1,
        "expected exactly one begin entry, got {entries:?}"
    );
    assert_refused_begin_entry(
        &entries,
        "unavailable",
        "own begin key plus attach deadline",
    );
    assert_no_runtime_sessions(&t, "after the own begin attach deadline");

    let (_, recovered) = t.run(
        &user,
        APP,
        &[
            begin(own, "read", "again"),
            query_in("again", "select pg_backend_pid()"),
            rollback("again"),
        ],
    );
    assert_began(&recovered[0], "own begin after the failed one");
    assert_ne!(counted(&recovered[1], "fresh own connection"), old_pid);
    assert_ended(&recovered[2], "rollback on the fresh connection");
}

#[test]
fn stale_own_database_connection_retry_shares_the_original_begin_deadline() {
    let (startup, reused, t) = own_database_through_nested_proxies("vm_plat_own_stale_deadline");
    limits::set(t.vm(), "statement-time", OWN_STATEMENT_TIME);
    let user = wanda().in_groups(&[READERS, WRITERS]);
    let own = Target::Own("user");
    let old_pid = warm_own_connection(&t, &user, own);
    assert_eq!(
        t.own_runtime_sessions(),
        vec![old_pid],
        "expected only the warmed own database runtime backend before the request"
    );

    // Only an own-database keyed begin carries this text; the old pooled
    // connection is held there, before the key lookup reaches Postgres.
    reused.arm("vm.transaction_key");
    let (response, answers) = thread::scope(|scope| {
        let started = Instant::now();
        let request = scope.spawn(|| t.run(&user, APP, &[begin(own, "write", "probe")]));
        assert!(
            wait::eventually_every(Duration::from_secs(3), PROXY_TICK, || reused.held() == 1),
            "the pooled own database connection did not reach the keyed begin"
        );
        let held_at = Instant::now();
        assert_eq!(
            startup.held(),
            0,
            "a replacement startup was held before the old connection failed"
        );
        assert_eq!(
            t.own_runtime_sessions(),
            vec![old_pid],
            "expected only the old own database runtime backend while the pooled connection is held"
        );

        // A deterministic server-side delay, observed by its return, consumes
        // part of the original begin deadline before the old connection fails.
        t.own
            .superuser()
            .value(&format!("SELECT pg_sleep({OWN_KEY_DELAY})::text"));
        let consumed = held_at.elapsed();
        assert!(
            consumed >= Duration::from_millis(OWN_KEY_DELAY_MS - 100),
            "the control delay returned too early: {consumed:?}"
        );
        assert_eq!(
            reused.held(),
            1,
            "the pooled connection was not held for the delay"
        );
        assert_eq!(
            startup.held(),
            0,
            "a replacement startup was held before the old connection failed"
        );
        assert_eq!(
            t.own_runtime_sessions(),
            vec![old_pid],
            "expected only the old own database runtime backend before failing the pooled connection"
        );

        // Arm the upstream proxy only once the old connection is held, and
        // match only the own runtime role's startup packet.
        startup.arm(&format!("user\0{}", t.own.runtime));
        reused.fail();
        assert!(
            wait::eventually_every(Duration::from_secs(2), PROXY_TICK, || startup.held() == 1),
            "the host did not try a replacement connection with the own runtime role"
        );

        let answered =
            wait::eventually_every(Duration::from_secs(7), PROXY_TICK, || request.is_finished());
        let elapsed = started.elapsed();
        let still_held = startup.held();
        startup.fail();
        assert!(
            wait::eventually_every(Duration::from_secs(2), PROXY_TICK, || startup.held() == 0),
            "the held replacement startup was not released by the proxy failure"
        );
        let result = request.join().unwrap();
        assert_eq!(
            still_held, 1,
            "the replacement connection reached Postgres instead of remaining held"
        );
        assert!(
            answered,
            "the stale retry did not finish within the original deadline: {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(OWN_STATEMENT_TIME * 1000 - 700),
            "answered before the original statement budget ran out: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(OWN_KEY_DELAY_MS + OWN_STATEMENT_TIME * 1000 - 1200),
            "the replacement got a fresh budget instead of sharing the original one: {elapsed:?}"
        );
        result
    });
    assert_error_kind(&answers[0], "unavailable", "stale retry deadline");
    let entries = t.entries_of(&response);
    assert_eq!(
        entries.iter().filter(|e| e["operation"] == "begin").count(),
        1,
        "expected exactly one begin entry, got {entries:?}"
    );
    assert_refused_begin_entry(&entries, "unavailable", "stale retry deadline");
    assert_no_runtime_sessions(&t, "after the stale retry deadline");

    let (_, recovered) = t.run(
        &user,
        APP,
        &[
            begin(own, "read", "after"),
            query_in("after", "select pg_backend_pid()"),
            rollback("after"),
        ],
    );
    assert_began(&recovered[0], "own begin after the stale retry deadline");
    assert_ne!(
        counted(&recovered[1], "fresh own connection"),
        old_pid,
        "the recovered begin must use a fresh backend"
    );
    assert_ended(&recovered[2], "rollback on the fresh connection");
}

#[test]
fn stale_own_database_connection_retry_recovers_on_a_fresh_connection() {
    let (startup, reused, t) = own_database_through_nested_proxies("vm_plat_own_stale_ok");
    limits::set(t.vm(), "statement-time", OWN_STATEMENT_TIME);
    let user = wanda().in_groups(&[READERS, WRITERS]);
    let own = Target::Own("user");
    let old_pid = warm_own_connection(&t, &user, own);
    assert_eq!(
        t.own_runtime_sessions(),
        vec![old_pid],
        "expected only the warmed own database runtime backend before the request"
    );

    reused.arm("vm.transaction_key");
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
        let request = scope.spawn(|| t.run(&user, APP, &steps));
        assert!(
            wait::eventually_every(Duration::from_secs(3), PROXY_TICK, || reused.held() == 1),
            "the pooled own database connection did not reach the keyed begin"
        );
        assert_eq!(
            startup.held(),
            0,
            "a replacement startup was held before the old connection failed"
        );
        assert_eq!(
            t.own_runtime_sessions(),
            vec![old_pid],
            "expected only the old own database runtime backend while the pooled connection is held"
        );
        startup.arm(&format!("user\0{}", t.own.runtime));
        reused.fail();
        assert!(
            wait::eventually_every(Duration::from_secs(2), PROXY_TICK, || startup.held() == 1),
            "the host did not try a replacement connection with the own runtime role"
        );
        startup.release();
        assert!(
            wait::eventually_every(Duration::from_secs(2), PROXY_TICK, || startup.held() == 0),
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

    let entries = t.entries_of(&response);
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
        || t.own_runtime_sessions(),
        |sessions| sessions == &vec![fresh_pid],
    );
    assert_eq!(
        sessions,
        vec![fresh_pid],
        "expected only the fresh runtime session after recovery"
    );
}
