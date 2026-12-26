//! End-to-end probe for docs/research/history-session-reset.md.
//!
//! Run a built `vibe` binary selected by `VIBE_BIN` to compare reset
//! strategies. Each measured operation is one HTTP request and transaction
//! on a reused backend (`SINGLE`), or one HTTP request of 64 sequential
//! operations on one reused backend (`BURST`). Every answer reports its
//! backend PID; the probe asserts one backend per kind. `DIRECT` measures
//! the tail reset statement on one connection, alternating the two tails.
//!
//! Black-box disposable databases only. Copy to blackbox/tests while running
//! and remove it afterwards (as the existing research probes do).

use std::time::Instant;

use blackbox::history::APP;
use blackbox::own_database::{Own, own_execute, own_query, standard};
use blackbox::people::{alice, rita, wanda};
use blackbox::postgres::shared;
use blackbox::scenario::{READERS, RESOURCE, Scenario, WRITERS, ask, op, sql_on};
use blackbox::sql::Sql;
use serde_json::{Value, json};

const WARMUP: usize = 3;
const ROUNDS: usize = 60;
const BURST_CALLS: usize = 64;
const BURST_ROUNDS: usize = 8;
const DIRECT_ROUNDS: usize = 400;

fn pid_of(answer: &Value) -> i64 {
    let value = &answer["ok"]["rows"][0][0];
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or_else(|| panic!("no pid in {answer}"))
}

fn record(mode: &str, kind: &str, phase: &str, round: usize, calls: usize, pid: i64, us: u128) {
    println!("{mode},{kind},{phase},{round},{calls},{pid},{us}");
}

fn check_pid(pid: &mut Option<i64>, got: i64, context: &str) {
    if let Some(previous) = *pid {
        assert_eq!(previous, got, "{context}: backend changed");
    } else {
        *pid = Some(got);
    }
}

#[test]
fn measure_end_to_end() {
    let own = Own::start();
    let own_db = own.install(APP, &standard());
    let _ = own_db;
    let own_user = alice();
    for (kind, call) in [
        (
            "own_query",
            own_query("user", "SELECT pg_backend_pid() AS pid"),
        ),
        (
            "own_execute",
            own_execute(
                "user",
                "UPDATE seeded SET label = label WHERE id = 1 RETURNING pg_backend_pid() AS pid",
            ),
        ),
    ] {
        let mut pid = None;
        for round in 0..WARMUP + ROUNDS {
            let began = Instant::now();
            let (response, answer) = own.one(&own_user, APP, &call);
            let elapsed = began.elapsed().as_micros();
            assert_eq!(response.status, 200, "{kind}: {answer}");
            let got = pid_of(&answer);
            check_pid(&mut pid, got, kind);
            let phase = if round < WARMUP { "warmup" } else { "measure" };
            record("SINGLE", kind, phase, round, 1, got, elapsed);
        }
        let calls: Vec<Value> = (0..BURST_CALLS).map(|_| call.clone()).collect();
        for round in 0..=BURST_ROUNDS {
            let began = Instant::now();
            let (response, answers) = own.run(&own_user, APP, &calls);
            let elapsed = began.elapsed().as_micros();
            assert_eq!(response.status, 200, "{kind} burst round {round}");
            assert_eq!(answers.len(), BURST_CALLS, "{kind} burst round {round}");
            for answer in &answers {
                let got = pid_of(answer);
                check_pid(&mut pid, got, kind);
            }
            let phase = if round == 0 { "warmup" } else { "measure" };
            record(
                "BURST",
                kind,
                phase,
                round,
                BURST_CALLS,
                pid.unwrap_or(0),
                elapsed,
            );
        }
    }

    let s = Scenario::writable();
    let read = rita().in_groups(&[READERS]);
    let write = wanda().in_groups(&[WRITERS]);
    let query = op("query", &ask("SELECT pg_backend_pid() AS pid"));
    let execute = op(
        "execute",
        &sql_on(
            RESOURCE,
            "UPDATE incidents SET open = open WHERE id = 1 RETURNING pg_backend_pid() AS pid",
        ),
    );
    for (kind, user, application, call) in [
        ("shared_query", &read, "viewer", &query),
        ("shared_execute", &write, "board", &execute),
    ] {
        let mut pid = None;
        for round in 0..WARMUP + ROUNDS {
            let began = Instant::now();
            let (response, answer) = s.one(user, application, call);
            let elapsed = began.elapsed().as_micros();
            assert_eq!(response.status, 200, "{kind}: {answer}");
            let got = pid_of(&answer);
            check_pid(&mut pid, got, kind);
            let phase = if round < WARMUP { "warmup" } else { "measure" };
            record("SINGLE", kind, phase, round, 1, got, elapsed);
        }
        let calls: Vec<Value> = (0..BURST_CALLS).map(|_| call.clone()).collect();
        let body = json!({ "calls": calls });
        for round in 0..=BURST_ROUNDS {
            let began = Instant::now();
            let (response, answers) = s.run(user, application, &body);
            let elapsed = began.elapsed().as_micros();
            assert_eq!(response.status, 200, "{kind} burst round {round}");
            assert_eq!(answers.len(), BURST_CALLS, "{kind} burst round {round}");
            for answer in &answers {
                let got = pid_of(answer);
                check_pid(&mut pid, got, kind);
            }
            let phase = if round == 0 { "warmup" } else { "measure" };
            record(
                "BURST",
                kind,
                phase,
                round,
                BURST_CALLS,
                pid.unwrap_or(0),
                elapsed,
            );
        }
    }
}

#[test]
fn measure_reset_statement_tails() {
    let url = shared().url("postgres");
    let sql = Sql::connect(&url).expect("connect");
    let discard = "DISCARD ALL";
    let selective = "SET SESSION AUTHORIZATION DEFAULT; RESET ALL; DEALLOCATE ALL; CLOSE ALL; UNLISTEN *; SELECT pg_catalog.pg_advisory_unlock_all(); DISCARD TEMP; DISCARD SEQUENCES";
    let timed = |tail: &str| {
        sql.batch("BEGIN; SELECT 1; COMMIT");
        let began = Instant::now();
        sql.batch(tail);
        began.elapsed().as_micros()
    };
    for _ in 0..10 {
        let _ = timed(discard);
        let _ = timed(selective);
    }
    for round in 0..DIRECT_ROUNDS {
        let order = if round % 2 == 0 {
            ["discard", "selective"]
        } else {
            ["selective", "discard"]
        };
        for (idx, arm) in order.into_iter().enumerate() {
            let tail = if arm == "discard" { discard } else { selective };
            let elapsed = timed(tail);
            println!("DIRECT,{arm},{round},{idx},{elapsed}");
        }
    }
}
