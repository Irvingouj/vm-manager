//! Upgrade actual form 4 and 5 databases, including the baseline kept at deployment.

use std::time::Duration;

use blackbox::changed_outside::{assert_capture_check_entry, capture_checks, capture_shape, stop};
use blackbox::history::{
    APP, Change, assert_change, history, platform_sql, row_json, send_later, ship,
};
use blackbox::history_earlier::{
    CURRENT_FORM, FORM_FIVE, FORM_FOUR, Programs, assert_form, binary_of, with_programs,
};
use blackbox::history_reading::write;
use blackbox::out_of_reach::{
    CaptureTrigger, ON_INSERT, ON_UPDATE, assert_answer, capture_trigger, capture_triggers, refused,
};
use blackbox::own_database::{Migration, Own, OwnDatabase, ident};
use blackbox::people::alice;
use blackbox::sql::Sql;
use blackbox::vm::{Vm, VmOptions};
use serde_json::{Value, json};

enum Fixture {
    DisabledInsert,
    AddedColumn,
    ApplicationTrigger,
    Clean,
    RetryClean,
    RetryEarlierColumn,
    RetryLaterColumn,
    LostBaseline,
}

fn row_capture(triggers: &[CaptureTrigger]) -> &CaptureTrigger {
    // capture_triggers selects functions in vm. The Application's BEFORE
    // trigger can have the usual name of the platform's AFTER trigger.
    let mut pairs = triggers
        .iter()
        .filter(|t| t.table == "items" && t.tgtype == ON_UPDATE | 1);
    let pair = pairs.next().expect("one AFTER UPDATE row capture");
    assert!(pairs.next().is_none(), "duplicate row capture");
    pair
}

fn assert_items_capture(own: &Sql) {
    // Check the functions, not trigger names: an Application trigger can
    // occupy a usual name. Keep disabled, filtered or extra triggers visible.
    let triggers = own.batch(
        "SELECT format('%s %s %s %s %s %s', t.tgtype, t.tgfoid::regprocedure,
                       coalesce(t.tgoldtable::text, '-'), coalesce(t.tgnewtable::text, '-'),
                       t.tgenabled, CASE WHEN t.tgqual IS NULL AND t.tgattr=''::int2vector
                            AND t.tgnargs=0 AND NOT t.tgisinternal THEN 'all' ELSE 'restricted' END)
         FROM pg_trigger t JOIN pg_proc p ON p.oid=t.tgfoid
         WHERE t.tgrelid='public.items'::regclass AND p.pronamespace='vm'::regnamespace
         ORDER BY t.tgtype",
    );
    let expected = [
        "4 vm.capture() - vm_new O all",
        "8 vm.capture() vm_old - O all",
        "16 vm.capture() vm_old vm_new O all",
        "17 vm.capture_pair() - - O all",
        "34 vm.capture_truncate() - - O all",
    ];
    assert_eq!(triggers, expected.map(|s| vec![Some(s.to_owned())]));
}

fn published_tables(admin: &Sql, form: i32) -> Value {
    let rows = admin.batch(&format!(
        "SELECT s.tables::text FROM own_database_states s
         JOIN own_databases d USING (application_id)
         JOIN applications a ON a.id=d.application_id
         WHERE a.name='{APP}' AND d.ready AND d.form={form}
           AND s.pending IS NULL AND s.pending_record IS NULL"
    ));
    assert_eq!(
        rows.len(),
        1,
        "expected one settled baseline for {APP} at form {form}"
    );
    let tables: Value = serde_json::from_str(rows[0][0].as_deref().unwrap()).unwrap();
    assert!(
        tables["public.items"]
            .as_str()
            .is_some_and(|digest| !digest.is_empty())
    );
    tables
}

fn audit_rows(admin: &Sql) -> Vec<Value> {
    // Use the API field names for the shared contract assertion. Include
    // the durable id so a second report cannot replace the first unnoticed.
    admin.batch(
        "SELECT to_jsonb(entry)::text FROM (
           SELECT id, operation, statement, outcome, error, application, own_database,
                  actor, user_id AS \"user\", request, resource, transaction_id AS \"transaction\", rows
           FROM operation_log WHERE operation='capture-check'
         ) entry ORDER BY entry.id",
    ).into_iter().map(|row| {
        let entry = serde_json::from_str(row[0].as_deref().unwrap()).unwrap();
        assert_capture_check_entry(&entry, APP);
        entry
    }).collect()
}

// No host call: the first use could repair capture and change the baseline.
fn inspect_publication(db: &OwnDatabase) -> Vec<Value> {
    let own = db.superuser();
    let admin = platform_sql(db);
    assert_items_capture(&own);
    let observed = own
        .value("SELECT jsonb_object_agg(table_name,digest)::text FROM vm.structure_state()")
        .unwrap();
    assert_eq!(
        published_tables(&admin, CURRENT_FORM),
        serde_json::from_str::<Value>(&observed).unwrap()
    );
    audit_rows(&admin)
}

fn interrupt_publication(db: &OwnDatabase, options: &VmOptions, old: i32) {
    let admin = platform_sql(db);
    let original = published_tables(&admin, old);
    // nextval survives rollback, so a different startup failure cannot
    // masquerade as reaching the fault. Only this disposable platform is affected.
    admin.batch(&format!(
        "CREATE SEQUENCE public.form_attempt;
        CREATE FUNCTION public.reject_form() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
        BEGIN
          PERFORM nextval('public.form_attempt');
          RAISE EXCEPTION 'test rejects form publication';
        END $$;
        CREATE TRIGGER reject_form BEFORE UPDATE OF form ON own_databases
        FOR EACH ROW WHEN (OLD.form = {old} AND NEW.form = {CURRENT_FORM})
        EXECUTE FUNCTION public.reject_form()",
    ));
    // Either refusing startup or serving with a retry pending is allowed.
    // Drop any running program before removing the fault.
    drop(Vm::try_start(options, Duration::from_secs(45)));
    assert_eq!(
        admin
            .value("SELECT is_called FROM public.form_attempt")
            .as_deref(),
        Some("t")
    );
    assert_form(db, old);
    assert_eq!(published_tables(&admin, old), original);
    assert!(audit_rows(&admin).is_empty());
    row_capture(&capture_triggers(db));
    admin.batch(
        "DROP TRIGGER reject_form ON own_databases;
        DROP FUNCTION public.reject_form();
        DROP SEQUENCE public.form_attempt",
    );
}

impl Fixture {
    fn has_extra(&self) -> bool {
        matches!(
            self,
            Self::AddedColumn | Self::RetryEarlierColumn | Self::RetryLaterColumn
        )
    }

    fn run(self, programs: &Programs, old: i32) {
        let earlier = Own::start();
        let mut statements = vec!["CREATE TABLE items (id int PRIMARY KEY, v int);"];
        if matches!(self, Self::ApplicationTrigger) {
            statements.extend([
                "CREATE FUNCTION bump() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN NEW.v := NEW.v + 1; RETURN NEW; END $$;",
                "CREATE TRIGGER vm_capture_update_pair BEFORE UPDATE ON items
                 FOR EACH ROW EXECUTE FUNCTION bump();",
            ]);
        }
        let mut sent = vec![Migration::new("0000_items", &statements)];
        let db = earlier.install(APP, &sent);
        earlier.api().share_with_everyone(APP);
        assert_form(&db, old);
        write(
            &earlier,
            APP,
            &alice(),
            "user",
            "INSERT INTO items VALUES (1,10)",
        );
        let before = history(&db);
        assert_eq!(before.len(), 1);
        assert_eq!(before[0]["new"], json!({"id":1,"v":10}));
        assert!(capture_checks(&earlier, APP).is_empty());
        let options = VmOptions::new().platform(earlier.vm.platform());
        let stopped = stop(earlier);
        let add_column = || db.rows("ALTER TABLE items ADD COLUMN extra int DEFAULT 7");
        match self {
            Self::DisabledInsert | Self::LostBaseline => {
                let trigger = capture_trigger(&db, "items", ON_INSERT);
                assert_eq!(trigger.tgtype & 1, 0);
                db.rows(&format!(
                    "ALTER TABLE items DISABLE TRIGGER {}",
                    ident(&trigger.name)
                ));
                assert!(capture_shape(&db).iter().any(|s| s.ends_with("enabled=D")));
            }
            Self::AddedColumn | Self::RetryEarlierColumn => {
                add_column();
            }
            Self::ApplicationTrigger | Self::Clean | Self::RetryClean | Self::RetryLaterColumn => {}
        }
        if matches!(self, Self::LostBaseline) {
            // Let the real form 5 upgrade overwrite the earlier baseline.
            // A successful insert with no audit or history demonstrates the
            // gap. Form 6 can repair capture but cannot recreate that event.
            programs.use_intermediate(&FORM_FIVE);
            let middle = stopped.start();
            assert_form(&db, 5);
            write(
                &middle,
                APP,
                &alice(),
                "user",
                "INSERT INTO items VALUES (9,90)",
            );
            assert_eq!(row_json(&db, "items", "id=9"), json!({"id":9,"v":90}));
            assert!(capture_shape(&db).iter().any(|s| s.ends_with("enabled=D")));
            assert!(capture_checks(&middle, APP).is_empty());
            assert_eq!(history(&db), before);
            drop(middle);
        }
        programs.use_current();
        if matches!(
            self,
            Self::RetryClean | Self::RetryEarlierColumn | Self::RetryLaterColumn
        ) {
            interrupt_publication(&db, &options, old);
            assert_eq!(history(&db), before);
            if matches!(self, Self::RetryLaterColumn) {
                add_column();
            }
        }
        let own = stopped.start();
        assert_form(&db, CURRENT_FORM);
        let audit = inspect_publication(&db);
        let outside = matches!(self, Self::DisabledInsert) || self.has_extra();
        let count = audit.len();
        if matches!(self, Self::LostBaseline) {
            assert!(count <= 1);
        } else {
            assert_eq!(count, usize::from(outside), "capture-check at startup");
        }
        if count == 1 {
            let record = own.vm.wait_for_record("changed items", outside_record);
            assert_eq!(record["tables"], json!(["public.items"]));
            assert_eq!(record["uncaptured"], json!([]));
        }
        let triggers = capture_triggers(&db);
        // First use is a read. A write that discovers drift could itself be refused.
        ship(&own, &alice(), APP, "public", "items");
        assert_eq!(audit_rows(&platform_sql(&db)), audit);
        assert_eq!(capture_triggers(&db), triggers);
        assert_eq!(history(&db), before);
        if matches!(self, Self::ApplicationTrigger) {
            assert_eq!(
                db.column(
                    "SELECT tgname FROM pg_trigger WHERE tgrelid='items'::regclass
                AND tgfoid='bump()'::regprocedure"
                ),
                ["vm_capture_update_pair"]
            );
            let name = ident(&row_capture(&triggers).name);
            let migration = "0001_touch_capture";
            let change = Migration::new(
                migration,
                &[
                    &format!("ALTER TABLE items DISABLE TRIGGER {name};"),
                    &format!("ALTER TABLE items ENABLE TRIGGER {name};"),
                ],
            );
            let response = send_later(&own, &mut sent, &[change]);
            assert_answer(
                &response,
                const { &[refused("capture-changed")] },
                migration,
                Some("items"),
            );
            assert_eq!(capture_triggers(&db), triggers);
        }
        let image = |id: i32, v: i32| {
            let mut row = json!({"id":id,"v":v});
            if self.has_extra() {
                row["extra"] = json!(7);
            }
            row
        };
        let insert = write(
            &own,
            APP,
            &alice(),
            "user",
            "INSERT INTO items(id,v) VALUES (2,20)",
        );
        let update = write(
            &own,
            APP,
            &alice(),
            "user",
            "UPDATE items SET id=3, v=30 WHERE id=1",
        );
        let v = if matches!(self, Self::ApplicationTrigger) {
            31
        } else {
            30
        };
        let updated = row_json(&db, "items", "id=3");
        let rows = history(&db);
        if outside {
            let checks = capture_checks(&own, APP);
            let enabled = db.column(
                "SELECT t.tgname FROM pg_trigger t JOIN pg_proc p ON p.oid=t.tgfoid
                 WHERE t.tgrelid='items'::regclass AND p.pronamespace='vm'::regnamespace
                   AND (t.tgtype & 5)=4 AND t.tgenabled='O'",
            );
            let inserted = rows
                .iter()
                .filter(|r| r["kind"] == "insert" && r["request"] == insert)
                .count();
            assert_eq!(
                json!({
                    "checks":checks.len(),
                    "insert_enabled":usize::from(!enabled.is_empty()),
                    "insert_history":inserted,
                    "update_history":rows.iter().filter(|r| r["request"]==update).count(),
                    "extra_is_7":usize::from(updated["extra"]==7),
                    "earlier_unchanged":usize::from(rows.first()==before.first()),
                }),
                json!({
                    "checks":1, "insert_enabled":1, "insert_history":1, "update_history":1,
                    "extra_is_7":usize::from(self.has_extra()),
                    "earlier_unchanged":1,
                })
            );
            assert_capture_check_entry(&checks[0], APP);
        }
        assert!(capture_shape(&db).iter().all(|s| s.ends_with("enabled=O")));
        assert_eq!(updated, image(3, v));
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], before[0]);
        assert_change(
            &rows[1],
            &Change::by(&alice().id, "user", &insert)
                .on("public", "items")
                .insert(json!({"id":2}), image(2, 20)),
            "insert after upgrade",
        );
        assert_change(
            &rows[2],
            &Change::by(&alice().id, "user", &update)
                .on("public", "items")
                .update(
                    json!({"id":1}),
                    image(1, 10),
                    image(3, v),
                    json!(["id", "v"]),
                ),
            "update after upgrade",
        );
        row_capture(&triggers);
        if matches!(self, Self::LostBaseline) {
            assert_eq!(row_json(&db, "items", "id=9"), json!({"id":9,"v":90}));
        }
        assert_eq!(audit_rows(&platform_sql(&db)), audit);
        assert_eq!(capture_checks(&own, APP).len(), count);
        assert_eq!(
            own.vm
                .records()
                .iter()
                .filter(|r| outside_record(r))
                .count(),
            count
        );
        let restarted = stop(own).start();
        assert_form(&db, CURRENT_FORM);
        assert_eq!(inspect_publication(&db), audit);
        assert_eq!(capture_triggers(&db), triggers);
        ship(&restarted, &alice(), APP, "public", "items");
        assert_eq!(audit_rows(&platform_sql(&db)), audit);
        assert_eq!(capture_triggers(&db), triggers);
        assert_eq!(capture_checks(&restarted, APP).len(), count);
        assert!(!restarted.vm.records().iter().any(outside_record));
        assert_eq!(history(&db), rows);
    }
}

fn outside_record(record: &Value) -> bool {
    record["event"] == "capture-changed-outside" && record["application"] == APP
}

macro_rules! upgrade_case {
    ($test:ident, $program:ident, $old:literal, $fixture:ident) => {
        #[test]
        fn $test() {
            with_programs(stringify!($test), &$program, |programs| {
                Fixture::$fixture.run(programs, $old);
            });
        }
    };
}

upgrade_case!(
    disabled_insert_is_reported_once_and_repaired,
    FORM_FOUR,
    4,
    DisabledInsert
);
upgrade_case!(
    added_column_is_reported_once_and_preserved,
    FORM_FOUR,
    4,
    AddedColumn
);
upgrade_case!(
    clean_upgrade_preserves_capture_without_an_audit,
    FORM_FOUR,
    4,
    Clean
);
upgrade_case!(
    clean_retry_keeps_one_row_trigger_without_an_audit,
    FORM_FOUR,
    4,
    RetryClean
);
upgrade_case!(
    retry_reports_a_column_added_before_the_interrupted_upgrade,
    FORM_FOUR,
    4,
    RetryEarlierColumn
);
upgrade_case!(
    retry_reports_a_column_added_after_failed_publication,
    FORM_FOUR,
    4,
    RetryLaterColumn
);
upgrade_case!(
    form_five_disabled_insert_is_reported_once_and_repaired,
    FORM_FIVE,
    5,
    DisabledInsert
);
upgrade_case!(
    form_five_added_column_is_reported_once_and_preserved,
    FORM_FIVE,
    5,
    AddedColumn
);
upgrade_case!(
    form_five_clean_upgrade_preserves_capture_without_an_audit,
    FORM_FIVE,
    5,
    Clean
);
upgrade_case!(
    form_five_clean_retry_keeps_one_row_trigger_without_an_audit,
    FORM_FIVE,
    5,
    RetryClean
);
upgrade_case!(
    form_five_retry_reports_a_column_added_before_the_interrupted_upgrade,
    FORM_FIVE,
    5,
    RetryEarlierColumn
);
upgrade_case!(
    form_five_retry_reports_a_column_added_after_failed_publication,
    FORM_FIVE,
    5,
    RetryLaterColumn
);
upgrade_case!(
    application_trigger_keeps_its_name_and_behavior,
    FORM_FOUR,
    4,
    ApplicationTrigger
);

#[test]
fn repair_capture_already_saved_disabled_by_form_five() {
    binary_of(&FORM_FIVE);
    with_programs(
        "repair_capture_already_saved_disabled_by_form_five",
        &FORM_FOUR,
        |programs| {
            Fixture::LostBaseline.run(programs, 4);
        },
    );
}
