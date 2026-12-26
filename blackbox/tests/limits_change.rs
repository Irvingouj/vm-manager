//! A change of a limit holds from the next request, for each limit but
//! `request-memory` (`limits_memory_hostile.rs`) and `request-operations`
//! (`limits_operations.rs`): lowered, put back, raised (CONTRACT.md,
//! "Limits per request": "A change holds for every request whose code is
//! given it after the change's `200`"; "A request under way keeps what held
//! when it began"; "A statement takes the three statement limits as they
//! are when it begins"; "A limit bounds what it names and nothing else").
//!
//! Red now: there is no `/v1/limits`, so the first `set` fails.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::api::assert_api_error;
use blackbox::limits::{Limited, assert_ended_at, assert_limit_answer, put_back, set};
use blackbox::load::assert_refused;
use blackbox::people::installer;
use blackbox::records::event;
use blackbox::wait;

/// "Not 30": a time that is the promise itself, with room for a loaded
/// machine.
const NOT_THE_DEFAULT: Duration = Duration::from_secs(10);

fn timed(h: &Limited, path: &str) -> (blackbox::Response, Duration) {
    let started = Instant::now();
    let answer = h.get(path);
    (answer, started.elapsed())
}

#[test]
fn request_time_lowered_ends_code_that_never_answers_and_raised_lets_a_long_one_answer() {
    let h = Limited::start();
    set(h.vm(), "request-time", 2);
    let (answer, took) = timed(&h, "/never");
    assert_ended_at(&answer, "time", Some(2));
    assert!(took < NOT_THE_DEFAULT, "ended at about 2 s, took {took:?}");
    h.assert_still_served();
    assert_ended_at(&h.get("/wait?ms=4000"), "time", Some(2));
    put_back(h.vm(), "request-time");
    h.get("/wait?ms=3000").expect_status(200);
    set(h.vm(), "request-time", 6);
    let answer = h.get("/wait?ms=4000");
    assert_eq!(
        answer.status,
        200,
        "raised from 2 to 6\n{}",
        answer.describe()
    );
}

#[test]
fn request_cpu_lowered_ends_a_loop_and_raised_lets_three_seconds_of_cpu_answer() {
    let h = Limited::start();
    set(h.vm(), "request-cpu", 100);
    let (answer, took) = timed(&h, "/spin?ms=60000");
    assert_ended_at(&answer, "cpu", Some(100));
    assert!(
        took < Duration::from_millis(1900),
        "ended well under the default 2 s of CPU, took {took:?}"
    );
    put_back(h.vm(), "request-cpu");
    h.get("/spin?ms=500").expect_status(200);
    set(h.vm(), "request-cpu", 5000);
    let answer = h.get("/spin?ms=3000");
    assert_eq!(answer.status, 200, "{}", answer.describe());
}

#[test]
fn response_size_lowered_ends_a_body_of_2_mib_and_raised_lets_12_mib_arrive() {
    let h = Limited::start();
    set(h.vm(), "response-size", 1);
    assert_ended_at(&h.get("/body?mib=2"), "response-size", Some(1));
    put_back(h.vm(), "response-size");
    let answer = h.get("/body?mib=2");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_ended_at(&h.get("/body?mib=12"), "response-size", Some(8));
    set(h.vm(), "response-size", 16);
    let answer = h.get_large("/body?mib=12", 13 * 1024 * 1024);
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(answer.body().len(), 12 * 1024 * 1024, "the body whole");
}

#[test]
fn statement_time_lowered_cuts_a_sleep_and_raised_lets_twelve_seconds_answer() {
    let h = Limited::start();
    set(h.vm(), "statement-time", 1);
    let started = Instant::now();
    assert_limit_answer(&h.sql("select pg_sleep(3)"), "time");
    let took = started.elapsed();
    assert!(
        took < Duration::from_millis(2900),
        "cut at about 1 s, took {took:?}"
    );
    put_back(h.vm(), "statement-time");
    assert!(h.sql("select pg_sleep(3)")["ok"].is_object());
    set(h.vm(), "statement-time", 15);
    let answer = h.sql("select pg_sleep(12)");
    assert!(answer["ok"].is_object(), "past the default 10 s: {answer}");
}

#[test]
fn statement_rows_lowered_refuses_a_sixth_row_and_raised_lets_15000_arrive() {
    let h = Limited::start();
    set(h.vm(), "statement-rows", 5);
    assert_eq!(h.sql("select generate_series(1, 5)")["ok"]["rows"], 5);
    assert_limit_answer(&h.sql("select generate_series(1, 6)"), "rows");
    put_back(h.vm(), "statement-rows");
    assert_eq!(h.sql("select generate_series(1, 6)")["ok"]["rows"], 6);
    assert_limit_answer(&h.sql("select generate_series(1, 15000)"), "rows");
    set(h.vm(), "statement-rows", 20_000);
    assert_eq!(
        h.sql("select generate_series(1, 15000)")["ok"]["rows"],
        15_000
    );
}

#[test]
fn statement_size_lowered_refuses_2_mib_and_raised_lets_12_mib_arrive() {
    let h = Limited::start();
    set(h.vm(), "statement-size", 1);
    assert_limit_answer(&h.sql("select repeat('x', 2 * 1024 * 1024)"), "bytes");
    put_back(h.vm(), "statement-size");
    assert_eq!(
        h.sql("select repeat('x', 2 * 1024 * 1024)")["ok"]["rows"],
        1
    );
    assert_limit_answer(&h.sql("select repeat('x', 12 * 1024 * 1024)"), "bytes");
    set(h.vm(), "statement-size", 16);
    let answer = h.sql("select repeat('x', 12 * 1024 * 1024)");
    assert_eq!(answer["ok"]["rows"], 1, "{answer}");
}

/// Waits until the request that printed `waiting <said>` is given to the
/// code.
fn wait_until_waiting(h: &Limited, said: &str) {
    let line = format!("waiting {said}");
    wait::until(
        "the request given to the code",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            h.vm()
                .records()
                .iter()
                .any(|r| event(r) == "printed" && r["message"] == line.as_str())
                .then_some(())
        },
    );
}

#[test]
fn a_request_under_way_keeps_the_request_time_that_held_when_it_began() {
    let h = Limited::start();
    // Begun under the default 30, lowered to 1 meanwhile: answered.
    thread::scope(|scope| {
        let under_way = scope.spawn(|| h.get("/wait?ms=4000&say=kept-30"));
        wait_until_waiting(&h, "kept-30");
        set(h.vm(), "request-time", 1);
        let answer = under_way.join().unwrap();
        assert_eq!(answer.status, 200, "{}", answer.describe());
    });
    // Begun under 2, raised to 30 meanwhile: still ended at about 2.
    set(h.vm(), "request-time", 2);
    thread::scope(|scope| {
        let started = Instant::now();
        let under_way = scope.spawn(|| h.get("/wait?ms=4000&say=kept-2"));
        wait_until_waiting(&h, "kept-2");
        set(h.vm(), "request-time", 30);
        assert_ended_at(&under_way.join().unwrap(), "time", Some(2));
        let took = started.elapsed();
        assert!(
            took < Duration::from_millis(3900),
            "ended at about 2 s, not at 4: {took:?}"
        );
    });
}

#[test]
fn a_statement_begun_after_the_change_takes_the_new_statement_limits_in_a_request_under_way() {
    let h = Limited::start();
    let sql = blackbox::dev::percent_encode("select generate_series(1, 6)");
    thread::scope(|scope| {
        let under_way = scope.spawn(|| h.get(&format!("/sql?sql={sql}&say=rows&ms=3000")));
        wait_until_waiting(&h, "rows");
        set(h.vm(), "statement-rows", 5);
        let answer = under_way.join().unwrap();
        assert_eq!(answer.status, 200, "{}", answer.describe());
        assert_limit_answer(&answer.json()["answer"], "rows");
    });
}

#[test]
fn a_statement_in_a_transaction_is_cut_at_what_is_left_of_its_10_seconds() {
    let h = Limited::start();
    set(h.vm(), "statement-time", 60);
    let started = Instant::now();
    let answer = h.get(&format!(
        "/tx-sql?sql={}",
        blackbox::dev::percent_encode("select pg_sleep(20)")
    ));
    let took = started.elapsed();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_limit_answer(&answer.json()["answer"], "time");
    assert!(
        took < Duration::from_secs(18),
        "cut at the transaction's 10 s, not at 60: took {took:?}"
    );
}

/// About 300 ms of CPU at the top level, then a handler.
const SPINS_AT_LOAD: &str = "const until = Date.now() + 300;\nwhile (Date.now() < until) {}\nglobalThis.default = { fetch() { return new Response(\"spun at load\"); } };\n";

#[test]
fn a_load_at_a_deploy_runs_under_the_limits_as_set() {
    let h = Limited::start();
    let api = h.vm().api_as(&installer());
    api.create_application("spinner").expect_status(201);
    set(h.vm(), "request-cpu", 50);
    let error = assert_refused(
        &api.send_bundle_verified("spinner", SPINS_AT_LOAD),
        "load-not-finished",
    );
    assert_eq!(error["limit"], "cpu", "{error}");
    put_back(h.vm(), "request-cpu");
    api.send_bundle_verified("spinner", SPINS_AT_LOAD)
        .expect_status(201);
    // A refusal that is not the load's stays as it was.
    assert_api_error(
        &api.send_version_raw("no-such-app", &blackbox::api::version_body(SPINS_AT_LOAD)),
        404,
        "not-found",
    );
}

/// `set_config(name, value, is_local)` run by `ts_stat`, as in
/// `limits_hold.rs` (which a statement check does not see).
fn lifted(name: &str) -> String {
    format!(
        "(select * from ts_stat($vm$select to_tsvector('simple', 'set ' || set_config('{name}', '0', false))$vm$) limit 1) lifted"
    )
}

#[test]
fn no_sql_lifts_a_set_statement_time() {
    let h = Limited::start();
    set(h.vm(), "statement-time", 2);
    for name in ["statement_timeout", "lock_timeout", "transaction_timeout"] {
        // For the session, on as many connections as a few statements reach.
        for _ in 0..4 {
            h.sql(&format!("select 1 from {}", lifted(name)));
        }
        let started = Instant::now();
        let answer = h.sql(&format!("select pg_sleep(5) from {}", lifted(name)));
        assert_limit_answer(&answer, "time");
        let took = started.elapsed();
        assert!(
            took < Duration::from_millis(4500),
            "{name}: cut at about 2 s, took {took:?}"
        );
    }
}
