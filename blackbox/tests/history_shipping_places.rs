//! After shipment a history query must take an operation place. The
//! original entry survives a full share. Worst case while red: the usual
//! 64 statements of share_operations, each sleeping for eight seconds.

use std::thread;
use std::time::Duration;

use blackbox::VmOptions;
use blackbox::history_reading::{ReadEntry, assert_history_entry, ok_changes};
use blackbox::memory_cap::locked;
use blackbox::operations_share::{Fill, assert_held_answered, hold_64, start};
use blackbox::people::alice;
use blackbox::records::event;
use blackbox::transactions::step;
use blackbox::wait;
use serde_json::json;

#[test]
fn a_history_query_that_cannot_get_a_place_completes_its_entry_and_can_be_retried() {
    let _lock = locked();
    let Fill {
        t,
        names,
        resources,
    } = start(&VmOptions::new().memory_cap_mib(768), 1);
    let app = &names[0];
    // Only the statements filling the share use Grants. Alice has none.
    let read = || {
        t.send(
            &alice(),
            app,
            &[step(
                "history",
                json!({"own":true,"as":"user","schema":"public","table":"stash"}),
            )],
        )
    };
    let expected = ok_changes(&read().json()["answers"][0], "baseline");
    thread::scope(|scope| {
        let observer = t.db().superuser();
        let held = hold_64(scope, &t, app, &resources[0]);
        wait::until(
            "all operation places occupied",
            Duration::from_secs(5),
            Duration::from_millis(25),
            || {
                (observer
                    .value(
                        "SELECT count(*) FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event = 'PgSleep'",
                    )
                    .as_deref()
                    == Some("64"))
                .then_some(())
            },
        );
        let pending = scope.spawn(read);
        let started = wait::poll_until(
            Duration::from_secs(3),
            Duration::from_millis(50),
            || {
                t.log()
                    .into_iter()
                    .find(|e| e["operation"] == "history" && e["outcome"] == "unfinished")
            },
            Option::is_some,
        );
        let response = pending.join().unwrap();
        assert_eq!(
            response.json()["answers"][0],
            json!({"error":{"kind":"unavailable"}})
        );
        let entries = t.entries_of(&response);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(
            entries[0]["id"],
            started.expect("entry before waiting for a place")["id"]
        );
        assert_history_entry(
            &entries[0],
            &response.request_id(),
            "alice",
            app,
            &ReadEntry::failed("user", "public", "stash", "unavailable"),
            "share full",
        );
        assert!(t.vm().records().iter().any(|r| event(r) == "share-full"
            && r["application"] == app.as_str()
            && r["what"] == "operations"));
        assert_held_answered(held, "the full share");
    });
    let response = read();
    assert_eq!(
        ok_changes(&response.json()["answers"][0], "retry"),
        expected
    );
    let entries = t.entries_of(&response);
    assert_eq!(entries.len(), 1);
    assert_history_entry(
        &entries[0],
        &response.request_id(),
        "alice",
        app,
        &ReadEntry::allowed(
            "user",
            "public",
            "stash",
            u64::try_from(expected.len()).unwrap(),
        ),
        "share available again",
    );
}
