//! Startup must inspect committed changes after acquiring the migration lock.

use std::time::Duration;

use blackbox::changed_outside::{assert_capture_check_entry, capture_checks, stop};
use blackbox::history::{APP, Change, assert_change, history, platform_sql, ship};
use blackbox::history_earlier::{CURRENT_FORM, FORM_FOUR, assert_form, with_programs};
use blackbox::history_reading::write;
use blackbox::out_of_reach::{ON_INSERT, ON_UPDATE, capture_triggers};
use blackbox::own_database::{Migration, Own, ident};
use blackbox::people::alice;
use blackbox::wait::eventually;
use serde_json::json;

const MIGRATIONS_LOCK: i64 = 0x766d_6d69_6772_6174;

#[test]
fn upgrade_captures_the_table_committed_by_the_preceding_lock_holder() {
    waiting_upgrade(
        "upgrade_captures_the_table_committed_by_the_preceding_lock_holder",
        1,
    );
}

#[test]
fn two_waiting_upgrades_publish_one_audit_and_complete_capture() {
    waiting_upgrade(
        "two_waiting_upgrades_publish_one_audit_and_complete_capture",
        2,
    );
}

fn waiting_upgrade(test: &str, count: usize) {
    with_programs(test, &FORM_FOUR, |programs| {
        let earlier = Own::start();
        let db = earlier.install(
            APP,
            &[Migration::new(
                "0000_items",
                &["CREATE TABLE items (id int PRIMARY KEY);"],
            )],
        );
        earlier.api().share_with_everyone(APP);
        assert_form(&db, 4);
        let stopped = stop(earlier);
        programs.use_current();
        let holder = db.superuser();
        holder.batch(&format!(
            "BEGIN;
                 SELECT pg_catalog.pg_advisory_xact_lock({MIGRATIONS_LOCK}::bigint);
                 SET LOCAL ROLE {};
                 CREATE TABLE public.late_items (id int PRIMARY KEY);
                 RESET ROLE;",
            ident(&db.owner)
        ));
        let processes = std::thread::scope(|scope| {
            let mut starts = Vec::new();
            for expected in 1..=count {
                starts.push(scope.spawn(|| stopped.start()));
                // Match the holder's exact lock tag. The second waiter
                // can be queued behind the first as well as the holder.
                let blocked = eventually(Duration::from_secs(10), || {
                    holder.value(
                            "SELECT count(DISTINCT w.pid) FROM pg_catalog.pg_locks h
                             JOIN pg_catalog.pg_locks w USING (locktype,database,classid,objid,objsubid)
                             WHERE h.locktype='advisory' AND h.pid=pg_backend_pid() AND h.granted
                               AND h.database=(SELECT oid FROM pg_database WHERE datname=current_database())
                               AND NOT w.granted AND cardinality(pg_blocking_pids(w.pid))>0",
                        ).as_deref()==Some(expected.to_string().as_str())
                });
                if !blocked {
                    holder.batch("ROLLBACK");
                    panic!("did not observe {expected} distinct migration lock waiters");
                }
            }
            holder.batch("COMMIT");
            starts
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        let own = processes.last().unwrap();

        // Observe both databases directly before the first request can
        // trigger another comparison and conceal a stale startup snapshot.
        assert_form(&db, CURRENT_FORM);
        let installed = capture_triggers(&db);
        let events = |table: &str| {
            let mut types = installed
                .iter()
                .filter(|t| t.table == table)
                .map(|t| t.tgtype)
                .collect::<Vec<_>>();
            types.sort_unstable();
            types
        };
        let late = events("late_items");
        let checks = platform_sql(&db)
            .value("SELECT count(*) FROM operation_log WHERE operation='capture-check'");
        let records = || {
            processes
                .iter()
                .flat_map(|p| p.vm.records())
                .filter(|r| r["event"] == "capture-changed-outside" && r["application"] == APP)
                .collect::<Vec<_>>()
        };
        let audit = records();
        let failed = processes
            .iter()
            .enumerate()
            .filter_map(|(index, p)| {
                p.vm.records()
                    .iter()
                    .any(|r| r["event"] == "own-database-not-in-form" && r["application"] == APP)
                    .then_some(index + 1)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            json!({"late_events":late,"checks":checks,"records":audit.len(),"not_in_form":failed}),
            json!({"late_events":events("items"),"checks":"1","records":1,"not_in_form":[]}),
            "after {count} observed migration lock waiters, before any request"
        );
        assert!(late.iter().any(|t| t & ON_INSERT != 0));
        assert!(late.contains(&(ON_UPDATE | 1)));
        assert_eq!(audit[0]["tables"], json!(["public.late_items"]));
        assert_eq!(audit[0]["uncaptured"], json!([]));
        let request = write(
            own,
            APP,
            &alice(),
            "user",
            "INSERT INTO late_items VALUES (7)",
        );
        let rows = history(&db);
        assert_eq!(rows.len(), 1);
        assert_change(
            &rows[0],
            &Change::by(&alice().id, "user", &request)
                .on("public", "late_items")
                .insert(json!({"id":7}), json!({"id":7})),
            "first write to the table committed ahead of startup",
        );
        let entries = capture_checks(own, APP);
        assert_eq!(entries.len(), 1);
        assert_capture_check_entry(&entries[0], APP);
        assert_eq!(records().len(), 1);
        drop(processes);
        let restarted = stopped.start();
        ship(&restarted, &alice(), APP, "public", "late_items");
        assert_eq!(capture_triggers(&db), installed);
        assert_eq!(capture_checks(&restarted, APP), entries);
        assert!(
            !restarted
                .vm
                .records()
                .iter()
                .any(|r| r["event"] == "capture-changed-outside")
        );
        assert_eq!(history(&db), rows);
    });
}
