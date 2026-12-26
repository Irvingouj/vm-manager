//! The retention period and the platform database (CONTRACT.md, "Delete an
//! Application, and restore it within the retention period (#51): The
//! retention period setting (#199)"): the period is held in memory, so with
//! the platform database out of reach `GET /v1/retention` still answers;
//! each write is bounded and `503 unavailable` when the platform database
//! does not answer; a write whose answer is lost leaves the period what it
//! was until the program has read it back, never a third value, and a write
//! sent again answers `changed` false.
//!
//! Red now: there is no `/v1/retention` (`404` for every path).

use std::time::{Duration, Instant};

use blackbox::admin;
use blackbox::admin_pages::{let_go, lock_everything};
use blackbox::lost_answer::{HeldPostgres, LOST_WRITE_TIMEOUT, SETTLE, lose_held};
use blackbox::people::{administrator, alice};
use blackbox::postgres::{Platform, PrivatePostgres};
use blackbox::retention;
use blackbox::{Vm, assert_api_error, wait};
use serde_json::json;

fn started_on(postgres: &HeldPostgres, name: &str) -> Vm {
    let platform = postgres.platform(name);
    Vm::start(&admin::options().platform(&platform))
}

#[test]
fn with_the_platform_database_stopped_get_answers_from_memory_and_writes_are_unavailable() {
    let mut postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_platform_retention_stopped");
    let vm = Vm::start(&admin::options().platform(&platform));
    retention::set(&vm, 5);
    let before = retention::read(&vm, &alice());
    postgres.stop();

    let read =
        retention::read_quickly(&vm, &alice(), "GET /v1/retention with the database stopped");
    assert_eq!(read, before, "the period held in memory");

    let began = Instant::now();
    let refused = retention::put_as(&vm, &administrator(), &json!(9));
    assert_api_error(&refused, 503, "unavailable");
    assert!(
        began.elapsed() < Duration::from_secs(16),
        "PUT is bounded at about 10 s, took {:?}",
        began.elapsed()
    );
    let after = retention::read_quickly(&vm, &alice(), "GET /v1/retention after a refused write");
    assert_eq!(after, before, "the refused write changed nothing");
}

#[test]
fn each_write_waits_at_most_about_ten_seconds_for_the_platform_database() {
    let vm = admin::start();
    retention::set(&vm, 5);
    let lock = lock_everything(&vm);

    let read = retention::read_quickly(&vm, &alice(), "GET while platform tables are locked");
    assert_eq!(read["days"], 5, "{read}");

    let began = Instant::now();
    let put = retention::request(&vm, Some(&administrator()), "PUT")
        .json(&json!({ "days": 9 }))
        .timeout(Duration::from_secs(40))
        .send();
    let put_took = began.elapsed();
    let delete_began = Instant::now();
    let delete = retention::request(&vm, Some(&administrator()), "DELETE")
        .timeout(Duration::from_secs(40))
        .send();
    let delete_took = delete_began.elapsed();
    let_go(&lock);

    assert_api_error(&put, 503, "unavailable");
    assert_api_error(&delete, 503, "unavailable");
    assert!(
        put_took >= Duration::from_secs(9) && put_took < Duration::from_secs(16),
        "PUT ended after about 10 s in the platform database, took {put_took:?}"
    );
    assert!(
        delete_took >= Duration::from_secs(9) && delete_took < Duration::from_secs(16),
        "DELETE ended after about 10 s in the platform database, took {delete_took:?}"
    );
    let still = retention::read(&vm, &alice());
    assert_eq!(still["days"], 5, "{still}");
    assert_eq!(still["set_by"], administrator().id.as_str(), "{still}");
}

#[test]
fn a_set_whose_answer_is_lost_is_the_old_period_until_read_back_never_a_third() {
    // Worst case while red: the first `set` fails at once (`404`).
    let postgres = HeldPostgres::start();
    let vm = started_on(&postgres, "vm_platform_retention_lost_set");
    retention::set(&vm, 5);
    let raise = || {
        retention::request(&vm, Some(&administrator()), "PUT")
            .json(&json!({ "days": 9 }))
            .timeout(LOST_WRITE_TIMEOUT)
    };
    lose_held(
        &postgres,
        raise(),
        "the retention period raised to 9 while commits are held",
    );
    let meanwhile = retention::read_quickly(&vm, &alice(), "GET /v1/retention meanwhile");
    assert_eq!(meanwhile["days"], 5, "the old period, never 9: {meanwhile}");
    assert_eq!(
        meanwhile["set_by"],
        administrator().id.as_str(),
        "{meanwhile}"
    );

    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    let read_back = wait::within(SETTLE, Duration::from_millis(200), || {
        let now = retention::request(&vm, Some(&alice()), "GET").send().json();
        let days = now["days"].as_u64();
        assert!(
            days == Some(5) || days == Some(9),
            "never a third number: {now}"
        );
        if days == Some(9) { Ok(now) } else { Err(now) }
    })
    .unwrap_or_else(|now| panic!("expected 9 read back within {SETTLE:?}, still {now}"));
    assert_eq!(
        read_back["set_by"],
        administrator().id.as_str(),
        "{read_back}"
    );
    assert!(read_back["set_at"].is_string(), "{read_back}");

    let again = raise().send();
    assert_eq!(again.status, 200, "{}", again.describe());
    let again = again.json();
    assert_eq!(again["changed"], false, "sent again after it was made");
    assert_eq!(again["days"], 9, "{again}");
    assert_eq!(again["set_by"], read_back["set_by"], "{again}");
    assert_eq!(again["set_at"], read_back["set_at"], "{again}");
}

#[test]
fn a_put_back_whose_answer_is_lost_is_the_old_period_until_read_back_never_a_third() {
    // Worst case while red: the first `set` fails at once (`404`).
    let postgres = HeldPostgres::start();
    let vm = started_on(&postgres, "vm_platform_retention_lost_put_back");
    retention::set(&vm, 7);
    let put_back =
        || retention::request(&vm, Some(&administrator()), "DELETE").timeout(LOST_WRITE_TIMEOUT);
    lose_held(
        &postgres,
        put_back(),
        "the retention period put back while commits are held",
    );
    let meanwhile = retention::read_quickly(&vm, &alice(), "GET /v1/retention meanwhile");
    assert_eq!(
        meanwhile["days"], 7,
        "the old period, never the default yet: {meanwhile}"
    );
    assert_eq!(
        meanwhile["set_by"],
        administrator().id.as_str(),
        "{meanwhile}"
    );

    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    let read_back = wait::within(SETTLE, Duration::from_millis(200), || {
        let now = retention::request(&vm, Some(&alice()), "GET").send().json();
        let days = now["days"].as_u64();
        assert!(
            days == Some(7) || days == Some(30),
            "never a third number: {now}"
        );
        if days == Some(30) { Ok(now) } else { Err(now) }
    })
    .unwrap_or_else(|now| panic!("expected the default read back within {SETTLE:?}, still {now}"));
    assert!(read_back["set_by"].is_null(), "{read_back}");
    assert!(read_back["set_at"].is_null(), "{read_back}");

    let again = put_back().send();
    assert_eq!(again.status, 200, "{}", again.describe());
    let again = again.json();
    assert_eq!(again["changed"], false, "sent again after it was made");
    assert_eq!(again["days"], 30, "{again}");
    assert!(again["set_by"].is_null(), "{again}");
    assert!(again["set_at"].is_null(), "{again}");
}
