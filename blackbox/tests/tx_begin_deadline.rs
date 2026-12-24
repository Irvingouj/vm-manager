//! A replacement connection gets only the time left for tx.begin.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::limits;
use blackbox::outbound_surface::DbProxy;
use blackbox::people::wanda;
use blackbox::scenario::{READERS, RESOURCE, Scenario, assert_error_kind, resource_body};
use blackbox::transactions::{
    APP, FIXTURE, Target, assert_began, assert_ended, assert_refused_begin_entry, begin, commit,
    counted, query_in,
};
use blackbox::wait;
use serde_json::json;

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
