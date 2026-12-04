//! The limits and the platform database (CONTRACT.md, "Limits per
//! request: Reading and setting them"): the program holds the limits, so
//! with the platform database out of reach they are what they were and
//! `GET /v1/limits` still answers; a write whose answer is lost leaves the
//! limit what it was until the program has read it back, never a third
//! number, and a write sent again answers `changed` false; a row the
//! program cannot read as a limit sets nothing and is said in the log
//! without its text.
//!
//! Red now for the unreadable row only: the table is not yet named
//! `limits` (the implementation renames it).

use std::time::{Duration, Instant};

use blackbox::limits::{
    APP, LIMITS_PATH, REQUEST_WAIT, assert_ended_at, limit, path_of, request, set,
};
use blackbox::lost_answer::{HeldPostgres, LOST_WRITE_TIMEOUT, SETTLE, lose_held, quickly};
use blackbox::people::{administrator, alice};
use blackbox::postgres::{Platform, PrivatePostgres};
use blackbox::records::event;
use blackbox::sql::Sql;
use blackbox::{Response, Vm, admin, wait};
use serde_json::{Value, json};

/// Given by the driving session: the table the program keeps the limits
/// in (beside `outbound_hosts`), and its four columns, none of which may
/// be null.
const TABLE: &str = "limits";
const NAME_COLUMN: &str = "name";
const VALUE_COLUMN: &str = "value";
const SET_BY_COLUMN: &str = "set_by";
const SET_AT_COLUMN: &str = "set_at";

/// A program with the stand-in and the administrators' Group on
/// `platform`, with [`APP`] of `fixtures/limits.js`.
fn started_on(platform: &Platform) -> Vm {
    let vm = Vm::start(&admin::options().platform(platform));
    vm.install(APP, &blackbox::vm::fixture_bundle("limits.js"));
    vm
}

fn get(vm: &Vm, path: &str) -> Response {
    vm.request(APP, path)
        .as_user(&alice())
        .timeout(REQUEST_WAIT)
        .send()
}

/// The value of `name` in `GET /v1/limits` as alice, sent with `quickly`.
fn value_now(vm: &Vm, name: &str, context: &str) -> Value {
    let answer = quickly(
        vm,
        &request(vm, Some(&alice()), "GET", LIMITS_PATH),
        context,
    );
    assert_eq!(answer.status, 200, "{context}\n{}", answer.describe());
    answer.json()["limits"]
        .as_array()
        .and_then(|all| all.iter().find(|l| l["name"] == name).cloned())
        .unwrap_or_else(|| panic!("{context}: no {name} in {}", answer.describe()))
}

#[test]
fn with_the_platform_database_stopped_the_limits_are_what_they_were_and_are_read() {
    let mut postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_platform_limits_stopped");
    let vm = started_on(&platform);
    set(&vm, "request-cpu", 100);
    postgres.stop();
    let read = value_now(&vm, "request-cpu", "GET /v1/limits, the database stopped");
    assert_eq!(read["value"], 100, "{read}");
    let started = Instant::now();
    assert_ended_at(&get(&vm, "/spin?ms=60000"), "cpu", Some(100));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "no wait for the database: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_set_whose_answer_is_lost_is_the_old_value_until_read_back_never_a_third() {
    // Worst case while red: the first `set` fails at once (`404`).
    let postgres = HeldPostgres::start();
    let vm = started_on(&postgres.platform("vm_platform_limits_lost"));
    set(&vm, "request-cpu", 100);
    let raise = || {
        request(&vm, Some(&administrator()), "PUT", &path_of("request-cpu"))
            .json(&json!({ "value": 5000 }))
            .timeout(LOST_WRITE_TIMEOUT)
    };
    lose_held(
        &postgres,
        raise(),
        "request-cpu raised to 5000 while commits are held",
    );
    // Meanwhile: what it was, never 5000 and never the default.
    let meanwhile = value_now(&vm, "request-cpu", "GET /v1/limits meanwhile");
    assert_eq!(meanwhile["value"], 100, "{meanwhile}");
    assert_ended_at(&get(&vm, "/spin?ms=500"), "cpu", Some(100));
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    // Read back within 5 s of the database answering (SETTLE leaves room).
    let read_back = wait::within(SETTLE, Duration::from_millis(200), || {
        let now = request(&vm, Some(&alice()), "GET", LIMITS_PATH)
            .send()
            .json();
        let value = now["limits"]
            .as_array()
            .and_then(|all| all.iter().find(|l| l["name"] == "request-cpu").cloned())
            .unwrap_or_default();
        let v = value["value"].as_u64();
        assert!(
            v == Some(100) || v == Some(5000),
            "never a third number: {value}"
        );
        if v == Some(5000) {
            Ok(value)
        } else {
            Err(value)
        }
    })
    .unwrap_or_else(|v| panic!("expected 5000 read back within {SETTLE:?}, still {v}"));
    assert_eq!(read_back["set_by"], administrator().id.as_str());
    let answer = get(&vm, "/spin?ms=500");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let again = raise().send();
    assert_eq!(again.status, 200, "{}", again.describe());
    assert_eq!(
        again.json()["changed"],
        false,
        "sent again after it was made"
    );
}

#[test]
fn a_row_the_program_cannot_read_sets_nothing_and_is_said_without_its_text() {
    let postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_platform_limits_unreadable");
    // The program makes its schema; then rows another hand wrote.
    drop(started_on(&platform));
    let db = Sql::connect(platform.url()).unwrap();
    db.batch(&format!(
        "INSERT INTO {TABLE} ({NAME_COLUMN}, {VALUE_COLUMN}, {SET_BY_COLUMN}, {SET_AT_COLUMN}) VALUES \
         ('no-such-limit-xq', 5, 'another-hand', now()), \
         ('request-cpu', 10, 'another-hand', now()), \
         ('statement-rows', 2000000, 'another-hand', now())"
    ));
    // Started again: the Application is there already.
    let vm = Vm::start(&admin::options().platform(&platform));
    for name in ["request-cpu", "statement-rows"] {
        let object = value_now(&vm, name, "after a restart");
        assert_eq!(object["value"], limit(name).default, "{object}");
        assert_eq!(object["set_by"], Value::Null, "{object}");
    }
    let listed = blackbox::limits::read(&vm, &alice());
    assert_eq!(listed.len(), 8, "no ninth limit: {listed:?}");
    let records: Vec<Value> = vm
        .records()
        .into_iter()
        .filter(|r| event(r) == "limit-unreadable")
        .collect();
    assert_eq!(records.len(), 3, "one for each row: {records:?}");
    for r in &records {
        let text = r.to_string();
        assert!(
            !text.contains("no-such-limit-xq")
                && !text.contains("2000000")
                && !text.contains("another-hand"),
            "the row's text is not in the log: {text}"
        );
    }
    // The program serves as before.
    let answer = get(&vm, "/spin?ms=1");
    assert_eq!(answer.status, 200, "{}", answer.describe());
}
