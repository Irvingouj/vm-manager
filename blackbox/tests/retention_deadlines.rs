//! Deletion deadlines and the retention period setting (CONTRACT.md,
//! "Delete an Application, and restore it within the retention period
//! (#51): The retention period setting (#199)"): a deletion stores the
//! deadline as that deletion's time in the platform database plus the whole
//! days then in force; the default is 30 days; a change of the period
//! affects only later deletions and never moves an existing `expires_at`,
//! whether the Application is live, retained, restored or awaiting cleanup;
//! and it survives a restart and a platform database upgrade.
//!
//! Red now: there is no `/v1/retention`, so the first `set` fails.

use std::time::Duration;

use blackbox::admin;
use blackbox::api::parse_rfc3339;
use blackbox::own_database::Own;
use blackbox::people::{administrator, alice};
use blackbox::records::event;
use blackbox::retention;
use blackbox::{assert_api_error, wait};
use serde_json::{Value, json};

#[test]
fn a_deletion_with_no_stored_setting_uses_the_30_day_default_from_platform_database_time() {
    let vm = admin::start();
    let sql = admin::platform_sql(&vm);
    let api = vm.api_as(&alice());
    api.create_application("board").expect_status(201);
    let before = retention::database_now_seconds(&sql);
    let deleted = admin::delete(&api, "board");
    let after = retention::database_now_seconds(&sql);
    let expires = parse_rfc3339(deleted["expires_at"].as_str().unwrap_or_default())
        .unwrap_or_else(|| panic!("expected an RFC 3339 deadline, got {deleted}"));
    let thirty = 30_i64 * 86_400;
    assert!(
        (before + thirty..=after + thirty).contains(&expires),
        "expected expires_at between {} and {}, got {} ({deleted})",
        before + thirty,
        after + thirty,
        expires
    );
    assert_eq!(
        retention::expiration_seconds(&sql, "board"),
        expires,
        "the API and the platform database name the same deadline"
    );
    retention::assert_default(&retention::read(&vm, &alice()));
}

#[test]
fn a_change_of_period_affects_only_later_deletions_and_never_moves_a_stored_deadline() {
    let vm = admin::start();
    let sql = admin::platform_sql(&vm);
    let api = vm.api_as(&alice());
    for name in ["live", "first", "restorable", "second", "third"] {
        api.create_application(name).expect_status(201);
    }

    retention::set(&vm, 5);
    retention::delete_with_days(&api, "first", 5);
    let first = retention::application_expiry(&sql, "first");
    retention::delete_with_days(&api, "restorable", 5);
    let restorable = retention::application_expiry(&sql, "restorable");
    assert_eq!(
        retention::application_expiry(&sql, "live"),
        "",
        "a live Application has no deadline"
    );

    retention::set(&vm, 9);
    assert_eq!(
        retention::application_expiry(&sql, "first"),
        first,
        "a retained deadline was not moved"
    );
    assert_eq!(
        retention::application_expiry(&sql, "restorable"),
        restorable,
        "a retained deadline was not moved"
    );
    assert_eq!(
        retention::application_expiry(&sql, "live"),
        "",
        "a live Application still has no deadline"
    );
    admin::restore(&vm, "restorable");
    assert_eq!(
        retention::application_expiry(&sql, "restorable"),
        "",
        "a restored Application has no deadline"
    );

    retention::delete_with_days(&api, "second", 9);
    let second = retention::application_expiry(&sql, "second");

    retention::put_back(&vm);
    assert_eq!(
        retention::application_expiry(&sql, "first"),
        first,
        "putting the period back did not move a retained deadline"
    );
    assert_eq!(
        retention::application_expiry(&sql, "second"),
        second,
        "putting the period back did not move a retained deadline"
    );
    assert_eq!(
        retention::application_expiry(&sql, "live"),
        "",
        "putting the period back did not move a live Application"
    );
    assert_eq!(
        retention::application_expiry(&sql, "restorable"),
        "",
        "putting the period back did not move a restored Application"
    );

    retention::delete_with_days(&api, "third", 30);
    let third = retention::application_expiry(&sql, "third");
    assert_eq!(
        retention::application_expiry(&sql, "first"),
        first,
        "a later deletion did not move an earlier deadline"
    );
    assert_eq!(
        retention::application_expiry(&sql, "second"),
        second,
        "a later deletion did not move an earlier deadline"
    );
    assert_ne!(first, second, "5 days and 9 days are different deadlines");
    assert_ne!(second, third, "9 days and 30 days are different deadlines");
}

#[test]
fn the_period_survives_a_restart_and_a_deletion_after_it_uses_the_stored_period() {
    let vm = admin::start();
    let api = vm.api_as(&alice());
    retention::set(&vm, 7);
    api.create_application("board").expect_status(201);
    retention::delete_with_days(&api, "board", 7);
    let before_restart = retention::read(&vm, &alice());

    let vm = vm.restart();
    assert_eq!(retention::read(&vm, &alice()), before_restart);
    let api = vm.api_as(&alice());
    api.create_application("later").expect_status(201);
    retention::delete_with_days(&api, "later", 7);

    retention::put_back(&vm);
    let vm = vm.restart();
    retention::assert_default(&retention::read(&vm, &alice()));
    let api = vm.api_as(&alice());
    api.create_application("after-reset").expect_status(201);
    retention::delete_with_days(&api, "after-reset", 30);
}

#[test]
fn upgrading_from_step_30_applies_steps_31_and_32_uses_the_default_and_keeps_deadlines() {
    let vm = admin::start();
    let sql = admin::platform_sql(&vm);
    let api = vm.api_as(&alice());
    retention::set(&vm, 5);
    api.create_application("board").expect_status(201);
    retention::delete_with_days(&api, "board", 5);
    let deadline = retention::application_expiry(&sql, "board");

    let stopped = blackbox::storage::kill(vm);
    admin::revert_retention_setting_step(&sql);
    let vm = stopped.start();
    let starts: Vec<Value> = vm
        .records()
        .into_iter()
        .filter(|record| event(record) == "platform-database")
        .collect();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0]["steps_applied"], json!([31, 32]), "{starts:?}");
    assert_eq!(starts[0]["structure_step"], 32, "{starts:?}");
    retention::assert_default(&retention::read(&vm, &alice()));
    assert_eq!(
        retention::application_expiry(&sql, "board"),
        deadline,
        "the stored deadline is preserved across the upgrade"
    );
    admin::restore(&vm, "board");
}

#[test]
fn awaiting_cleanup_deadline_is_not_moved_by_a_change_or_put_back() {
    let own = Own::start();
    let db = own.install("board", &[]);
    let sql = admin::platform_sql(&own.vm);
    retention::set(&own.vm, 5);
    retention::delete_with_days(&own.api(), "board", 5);

    let holder = db.superuser();
    holder.batch("BEGIN");
    let stopped = blackbox::storage::kill(own.vm);
    admin::set_expiry_in_past(&sql, "board", 1);
    let deadline = retention::application_expiry(&sql, "board");
    let vm = stopped.start();
    wait::until(
        "the expired Application claimed for cleanup",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || sql.value("SELECT 1 FROM applications WHERE name='board' AND retiring"),
    );
    retention::set(&vm, 9);
    assert_eq!(
        retention::application_expiry(&sql, "board"),
        deadline,
        "setting the period moved no awaiting-cleanup deadline"
    );
    retention::put_back(&vm);
    assert_eq!(
        retention::application_expiry(&sql, "board"),
        deadline,
        "putting the period back moved no awaiting-cleanup deadline"
    );
    // The expired Application is still not restorable.
    let admin_api = vm.api_as(&administrator());
    assert_api_error(
        &admin_api.post(&admin::restoration("board"), &json!({})),
        404,
        "not-found",
    );
    drop(holder);
}
