//! Startup of an installation whose first Versions predate own databases.
//! All metadata changes are confined to a disposable private Postgres.

use std::time::Duration;

use blackbox::changed_outside::stop;
use blackbox::own_database::{Migration, Own, own_query};
use blackbox::people::alice;
use blackbox::postgres::{Platform, PrivatePostgres};
use blackbox::scenario::assert_rows;
use blackbox::shared_database::token;
use blackbox::sql::Sql;
use blackbox::{Vm, VmOptions};
use serde_json::json;

#[test]
fn failed_start_reports_the_private_postgres_log_without_sql_or_parameters() {
    let postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_start_diagnostic");
    let admin = Sql::connect(&postgres.url("postgres")).unwrap();
    let marker = format!("startup-marker-{}", token());
    let statement = format!("fixture-statement-{}", token());
    let parameter = format!("fixture-parameter-{}", token());
    admin.batch(&format!("DO $$ BEGIN RAISE LOG '{marker}'; END $$"));
    admin.batch("SET log_statement = 'all'; SET log_parameter_max_length = -1");
    admin
        .try_with_params(
            &format!("SELECT $1::text,\n       '{statement}'"),
            &[&parameter],
        )
        .unwrap();
    let log = postgres.server_log();
    assert!(log.contains(&marker) && log.contains(&statement) && log.contains(&parameter));

    let options = VmOptions::new()
        .memory_cap_mib(768)
        .platform(&platform)
        .args_extra(&["--invalid-fixture-option"]);
    let diagnostic = Vm::try_start(&options, Duration::from_secs(10))
        .err()
        .expect("the invalid option must stop startup before listening");
    assert!(!diagnostic.contains(postgres.password().expose()));
    assert!(!diagnostic.contains(&statement));
    assert!(!diagnostic.contains(&parameter));
    assert!(
        diagnostic.contains(&marker),
        "the startup failure omitted the private Postgres log marker"
    );
}

#[test]
fn startup_provisions_only_applications_with_exclusively_pre_step_three_versions() {
    let postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_platform_legacy");
    let own = Own::start_with(&VmOptions::new().memory_cap_mib(768).platform(&platform));
    let state = Sql::connect(platform.url()).unwrap();
    for name in ["source", "legacy", "later", "migrated"] {
        own.create(name);
    }
    own.send_ok("source", &[]);
    own.send_ok("source", &[]);
    own.send_ok(
        "source",
        &[Migration::new(
            "0000_marker",
            &["CREATE TABLE marker (id int);"],
        )],
    );
    let stopped = stop(own);
    // Copy real bundles and Version fields to the independent Application ids.
    // Only "later" has a recent Version; only "migrated" has a migration.
    // Keep Version 1 serving even where a later Version exists.
    state.batch(
        "UPDATE applications SET created_at = '2000-01-01' WHERE name <> 'source';
         INSERT INTO versions
         SELECT (jsonb_populate_record(v, jsonb_build_object(
             'application_id', target.id,
             'created_at', CASE WHEN target.name = 'later' AND v.number = 2
                                THEN v.created_at ELSE '2000-01-02' END
         ))).*
         FROM versions v JOIN applications source ON source.id = v.application_id
         CROSS JOIN applications target
         WHERE source.name = 'source' AND target.name <> 'source'
           AND (v.number <= 2 OR target.name = 'migrated');
         UPDATE applications SET serving_version = 1 WHERE name <> 'source'",
    );
    let versions = || state.batch("SELECT v::text FROM versions v ORDER BY application_id, number");
    let before = versions();
    assert_eq!(before.len(), 10);
    let databases = || {
        state.batch(
            "SELECT a.name, d.oid, o.application_id FROM applications a
             LEFT JOIN own_databases o ON a.id = o.application_id
             LEFT JOIN pg_database d ON d.datname = 'vm_platform_legacy_app_' || a.id
             WHERE d.oid IS NOT NULL OR o.application_id IS NOT NULL
             ORDER BY a.name",
        )
    };
    let original = databases();
    assert_eq!(original.len(), 1);
    let check = |own: &Own| {
        assert!(versions() == before, "startup changed a Version");
        assert_eq!(own.version_numbers("legacy"), [1, 2]);
        assert_eq!(own.serving(&alice(), "legacy"), 1);
        let (_, answer) = own.one(
            &alice(),
            "legacy",
            &own_query("application", "SELECT 1 AS n"),
        );
        assert_rows(&answer, &["n"], &json!([[1]]), "the legacy own database");
        let (_, answer) = own.one(
            &alice(),
            "source",
            &own_query("application", "SELECT count(*)::int AS n FROM marker"),
        );
        assert_rows(&answer, &["n"], &json!([[0]]), "the unrelated Application");
    };
    let own = stopped.start();
    let provisioned = databases();
    assert!(
        provisioned
            .iter()
            .all(|row| row[1].is_some() && row[2].is_some()),
        "expected a database and its record together: {provisioned:?}"
    );
    assert_eq!(provisioned.len(), 2, "{provisioned:?}");
    assert_eq!(provisioned[0][0].as_deref(), Some("legacy"));
    assert_eq!(provisioned[1], original[0]);
    check(&own);
    let own = stop(own).start();
    assert_eq!(databases(), provisioned);
    check(&own);
}

#[test]
fn startup_resumes_only_interrupted_legacy_provisioning() {
    let postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_resume");
    let own = Own::start_with(&VmOptions::new().memory_cap_mib(768).platform(&platform));
    let state = Sql::connect(platform.url()).unwrap();
    for name in ["legacy", "later", "migrated"] {
        own.create(name);
        own.send_ok(name, &[]);
    }
    own.send_ok(
        "migrated",
        &[Migration::new(
            "0000_marker",
            &[
                "CREATE TABLE marker (n integer);",
                "INSERT INTO marker VALUES (42);",
            ],
        )],
    );
    let stopped = stop(own);
    // Model a stop after database creation but before publishing readiness.
    // Even the old Application with migrations must be left alone.
    state.batch(
        "UPDATE applications SET created_at = '2000-01-01' WHERE name <> 'later';
         UPDATE versions SET created_at = '2000-01-02' WHERE application_id IN
            (SELECT id FROM applications WHERE name <> 'later');
         UPDATE own_databases SET ready = false",
    );
    let versions = || state.batch("SELECT v::text FROM versions v ORDER BY application_id, number");
    let before = versions();
    assert_eq!(before.len(), 4);
    let databases = || {
        state.batch(
            "SELECT datname, oid FROM pg_database WHERE starts_with(datname, 'vm_resume_app_')
         ORDER BY datname",
        )
    };
    let original = databases();
    assert_eq!(original.len(), 3);
    let ready = || {
        state.batch(
            "SELECT a.name FROM applications a JOIN own_databases o ON o.application_id = a.id
         WHERE o.ready ORDER BY a.name",
        )
    };
    assert!(ready().is_empty());
    let untouched = || {
        state.batch(
            "SELECT o::text, r.rolpassword FROM applications a
         JOIN own_databases o ON o.application_id = a.id
         JOIN pg_authid r ON r.rolname = 'vm_resume_app_' || a.id || '_runtime'
         WHERE a.name <> 'legacy' ORDER BY a.name",
        )
    };
    let others = untouched();
    assert_eq!(others.len(), 2);
    assert!(others.iter().all(|row| row[1].is_some()));
    let migrated = state
        .value("SELECT 'vm_resume_app_' || id FROM applications WHERE name = 'migrated'")
        .unwrap();
    let check = |own: &Own| {
        assert!(
            untouched() == others,
            "startup changed unrelated records or runtime credentials"
        );
        assert_eq!(ready(), vec![vec![Some("legacy".to_owned())]]);
        assert_eq!(databases(), original);
        assert!(versions() == before, "startup changed a Version");
        let app = Sql::connect(&postgres.url(&migrated)).unwrap();
        assert_eq!(
            app.batch("SELECT n FROM marker"),
            vec![vec![Some("42".to_owned())]]
        );
        assert_eq!(own.serving(&alice(), "legacy"), 1);
        let (_, answer) = own.one(
            &alice(),
            "legacy",
            &own_query("application", "SELECT 1 AS n"),
        );
        assert_rows(&answer, &["n"], &json!([[1]]), "the resumed own database");
    };
    let own = stopped.start();
    check(&own);
    let legacy_verifier = || {
        state
            .value(
                "SELECT r.rolpassword FROM applications a
         JOIN pg_authid r ON r.rolname = 'vm_resume_app_' || a.id || '_runtime'
         WHERE a.name = 'legacy'",
            )
            .expect("the resumed runtime role has a password")
    };
    let restored = legacy_verifier();
    let own = stop(own).start();
    check(&own);
    assert!(
        legacy_verifier() == restored,
        "a ready role was reset again"
    );
}
