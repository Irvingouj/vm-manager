//! Session reset at the connection boundary, for shared databases and own
//! databases (CONTRACT.md, "The login is the boundary" and "Operations on the
//! own database"): shared pools must return connections only after `DISCARD
//! ALL`; own-database runtime connections reset session state without
//! `DISCARD PLANS`, keeping cached plans only where they cannot leak state,
//! identity, search paths or stale schema/function definitions.

use blackbox::history::{APP, history, history_standard, send_later_ok};
use blackbox::own_database::{Migration, Own, own_execute, own_query};
use blackbox::people::{alice, bob, walt, wanda};
use blackbox::postgres::shared;
use blackbox::resources::sent_by_login;
use blackbox::scenario::{READERS, RESOURCE, Scenario, WRITERS, assert_database_error, op, sql_on};
use blackbox::server_log::{entries, log_everything, sent_by};
const SHARED_FIXTURE: &str = r#"
CREATE SCHEMA alt;
CREATE TABLE public.names (label text NOT NULL);
INSERT INTO public.names VALUES ('public');
CREATE TABLE alt.names (label text NOT NULL);
INSERT INTO alt.names VALUES ('alt');
CREATE FUNCTION public.which_name() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  value text;
BEGIN
  SELECT label INTO value FROM names LIMIT 1;
  RETURN value;
END
$$;
CREATE FUNCTION public.under_alt() RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('search_path', 'alt, public', false);
  PERFORM set_config('leftover.which', 'left-behind', false);
  RETURN public.which_name();
END
$$;
CREATE FUNCTION public.changed_value() RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  RETURN 'one';
END
$$;
CREATE TABLE public.shape (id int PRIMARY KEY, label text NOT NULL);
INSERT INTO public.shape VALUES (1, 'v1');
CREATE FUNCTION public.shape_label() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  value text;
BEGIN
  SELECT label INTO value FROM public.shape WHERE id = 1;
  RETURN value;
END
$$;
GRANT USAGE ON SCHEMA alt TO PUBLIC;
GRANT SELECT ON public.names, alt.names, public.shape TO PUBLIC;
"#;

const OWN_FIXTURE: [&str; 12] = [
    "CREATE TABLE public.names (label text NOT NULL);",
    "INSERT INTO public.names VALUES ('public');",
    "CREATE SCHEMA alt;",
    "CREATE TABLE alt.names (label text NOT NULL);",
    "INSERT INTO alt.names VALUES ('alt');",
    r#"CREATE FUNCTION public.which_name() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  value text;
BEGIN
  SELECT label INTO value FROM names LIMIT 1;
  RETURN value;
END
$$;"#,
    r#"CREATE FUNCTION public.under_alt() RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('search_path', 'alt, public', false);
  PERFORM set_config('leftover.which', 'left-behind', false);
  RETURN public.which_name();
END
$$;"#,
    r#"CREATE FUNCTION public.changed_value() RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  RETURN 'one';
END
$$;"#,
    "CREATE TABLE public.shape (id int PRIMARY KEY, label text NOT NULL);",
    "INSERT INTO public.shape VALUES (1, 'v1');",
    r#"CREATE FUNCTION public.shape_label() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  value text;
BEGIN
  SELECT label INTO value FROM public.shape WHERE id = 1;
  RETURN value;
END
$$;"#,
    r#"CREATE FUNCTION public.cached_identity() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  who text;
  actor_name text;
BEGIN
  SELECT user_id, actor INTO who, actor_name FROM vm.identity();
  RETURN who || '|' || actor_name || '|' || pg_backend_pid()::text;
END
$$;"#,
];

#[test]
fn shared_pool_uses_discard_all_and_clears_cached_plans_between_users() {
    let s = Scenario::writable();
    log_everything(s.db.server());
    s.db.superuser().batch(SHARED_FIXTURE);
    let reader_a = alice().in_groups(&[READERS]);
    let reader_b = bob().in_groups(&[READERS]);
    let writer_a = wanda().in_groups(&[WRITERS]);
    let writer_b = walt().in_groups(&[WRITERS]);

    let (_, answer) = s.one(
        &reader_a,
        APP,
        &op(
            "query",
            &sql_on(
                RESOURCE,
                "select public.under_alt() as value, pg_backend_pid() as pid",
            ),
        ),
    );
    assert!(
        answer["ok"].is_object(),
        "expected under_alt() to run on the shared database, got {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "alt",
        "expected under_alt() to see alt.names under its search_path: {answer}"
    );
    let pid = answer["ok"]["rows"][0][1]
        .as_i64()
        .unwrap_or_else(|| panic!("expected a backend pid from under_alt(): {answer}"));

    let (_, answer) = s.one(
        &reader_b,
        APP,
        &op(
            "query",
            &sql_on(
                RESOURCE,
                "select public.which_name() as value,
                        coalesce(current_setting('leftover.which', true), '') as leftover,
                        pg_backend_pid() as pid",
            ),
        ),
    );
    assert!(
        answer["ok"].is_object(),
        "expected which_name() to run for the next reader, got {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "public",
        "a later User must not inherit the earlier search-path plan value: {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][1], "",
        "the leftover setting must be cleared before the connection is reused: {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][2].as_i64(),
        Some(pid),
        "expected the read pool to reuse the same backend for the next User: {answer}"
    );

    let (_, answer) = s.one(
        &reader_a,
        APP,
        &op(
            "query",
            &sql_on(
                RESOURCE,
                "select public.changed_value() as value, pg_backend_pid() as pid",
            ),
        ),
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "one",
        "expected changed_value() before its replacement: {answer}"
    );
    assert_eq!(answer["ok"]["rows"][0][1].as_i64(), Some(pid));
    s.db.superuser().batch(
        r#"CREATE OR REPLACE FUNCTION public.changed_value() RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  RETURN 'two';
END
$$;"#,
    );
    let (_, answer) = s.one(
        &reader_b,
        APP,
        &op(
            "query",
            &sql_on(
                RESOURCE,
                "select public.changed_value() as value, pg_backend_pid() as pid",
            ),
        ),
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "two",
        "a later User must observe the replaced function definition: {answer}"
    );
    assert_eq!(answer["ok"]["rows"][0][1].as_i64(), Some(pid));

    let (_, answer) = s.one(
        &reader_a,
        APP,
        &op(
            "query",
            &sql_on(
                RESOURCE,
                "select public.shape_label() as value, pg_backend_pid() as pid",
            ),
        ),
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "v1",
        "expected shape_label() before the column rename: {answer}"
    );
    assert_eq!(answer["ok"]["rows"][0][1].as_i64(), Some(pid));
    s.db.superuser()
        .batch("ALTER TABLE public.shape RENAME COLUMN label TO title");
    let (_, answer) = s.one(
        &reader_b,
        APP,
        &op(
            "query",
            &sql_on(
                RESOURCE,
                "select public.shape_label() as value, pg_backend_pid() as pid",
            ),
        ),
    );
    assert_database_error(
        &answer,
        "42703",
        "the stale shape_label() plan must fail after the column rename",
    );

    let (_, answer) = s.one(
        &writer_a,
        APP,
        &op(
            "execute",
            &sql_on(RESOURCE, "select leave_session_state() as pid"),
        ),
    );
    assert!(
        answer["ok"].is_object(),
        "expected leave_session_state() to run on the write pool, got {answer}"
    );
    let write_pid = answer["ok"]["rows"][0][0]
        .as_i64()
        .unwrap_or_else(|| panic!("expected leave_session_state() to report a pid: {answer}"));
    let (_, answer) = s.one(
        &writer_b,
        APP,
        &op(
            "execute",
            &sql_on(
                RESOURCE,
                "select coalesce(current_setting('leftover.setting', true), '') as leftover,
                        pg_backend_pid() as pid",
            ),
        ),
    );
    assert!(
        answer["ok"].is_object(),
        "expected the next write-pool operation to run, got {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "",
        "the write pool must clear session settings before reuse: {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][1].as_i64(),
        Some(write_pid),
        "expected the write pool to reuse the same backend: {answer}"
    );

    let reader_sent = sent_by_login(&s.db, &s.db.reader);
    let discard_all_reader = reader_sent
        .iter()
        .filter(|sent| sent.sql.to_ascii_lowercase().contains("discard all"))
        .count();
    assert!(
        discard_all_reader >= 6,
        "expected every shared read-pool operation (6) to end with DISCARD ALL, got {discard_all_reader}; statements: {reader_sent:?}"
    );
    let failed_shape = reader_sent
        .iter()
        .rev()
        .find(|sent| sent.sql.contains("shape_label()"))
        .map(|sent| sent.pid.clone());
    assert_eq!(
        failed_shape,
        Some(pid.to_string()),
        "expected the failed shape_label() call to run on the same reused backend {pid}"
    );
    let writer_sent = sent_by_login(&s.db, &s.db.writer);
    let discard_all_writer = writer_sent
        .iter()
        .filter(|sent| sent.sql.to_ascii_lowercase().contains("discard all"))
        .count();
    assert!(
        discard_all_writer >= 2,
        "expected every shared write-pool operation (2) to end with DISCARD ALL, got {discard_all_writer}; statements: {writer_sent:?}"
    );
}

#[test]
fn own_pool_keeps_cached_plans_resets_session_and_isolates_users_and_schema() {
    log_everything(shared());
    let own = Own::start();
    let mut migrations = history_standard();
    migrations.push(Migration::new("0003_session_fixture", &OWN_FIXTURE));
    let mut sent = migrations.clone();
    let db = own.install(APP, &migrations);
    let alice = alice();
    let bob = bob();

    let (_, answer) = own.one(
        &alice,
        APP,
        &own_query(
            "user",
            "select public.under_alt() as value, pg_backend_pid() as pid",
        ),
    );
    assert!(
        answer["ok"].is_object(),
        "expected under_alt() to run on the own database, got {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "alt",
        "expected under_alt() to see alt.names under its search_path: {answer}"
    );
    let pid = answer["ok"]["rows"][0][1]
        .as_i64()
        .unwrap_or_else(|| panic!("expected a backend pid from under_alt(): {answer}"));

    let (_, answer) = own.one(
        &bob,
        APP,
        &own_query(
            "user",
            "select public.which_name() as value,
                    coalesce(current_setting('leftover.which', true), '') as leftover,
                    pg_backend_pid() as pid",
        ),
    );
    assert!(
        answer["ok"].is_object(),
        "expected which_name() to run for the next own-database User, got {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "public",
        "the cached function plan must not carry the earlier User's search path: {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][1], "",
        "the leftover setting must be cleared before the runtime connection is reused: {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][2].as_i64(),
        Some(pid),
        "expected the own runtime pool to reuse the same backend: {answer}"
    );

    let (_, answer) = own.one(
        &alice,
        APP,
        &own_query("user", "select public.cached_identity() as value"),
    );
    let alice_identity = format!("alice|user|{pid}");
    assert_eq!(
        answer["ok"]["rows"][0][0].as_str(),
        Some(alice_identity.as_str()),
        "cached_identity() must verify the current User and actor afresh: {answer}"
    );
    let (_, answer) = own.one(
        &bob,
        APP,
        &own_query("application", "select public.cached_identity() as value"),
    );
    let bob_identity = format!("bob|application|{pid}");
    assert_eq!(
        answer["ok"]["rows"][0][0].as_str(),
        Some(bob_identity.as_str()),
        "cached_identity() must not reuse the previous User's identity plan: {answer}"
    );

    let (_, answer) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (title) VALUES ('by alice') RETURNING pg_backend_pid() as pid",
        ),
    );
    assert!(
        answer["ok"].is_object(),
        "expected Alice's captured write to run, got {answer}"
    );
    assert_eq!(answer["ok"]["rows"][0][0].as_i64(), Some(pid));
    let (_, answer) = own.one(
        &bob,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (title) VALUES ('by bob') RETURNING pg_backend_pid() as pid",
        ),
    );
    assert!(
        answer["ok"].is_object(),
        "expected Bob's captured write to run, got {answer}"
    );
    assert_eq!(answer["ok"]["rows"][0][0].as_i64(), Some(pid));
    let changes = history(&db);
    assert_eq!(
        changes.len(),
        2,
        "expected two captured writes: {changes:?}"
    );
    for (title, user) in [("by alice", "alice"), ("by bob", "bob")] {
        let row = changes
            .iter()
            .find(|change| change["new"]["title"] == title)
            .unwrap_or_else(|| panic!("expected a history row for {title}: {changes:?}"));
        assert_eq!(
            row["user_id"], user,
            "the captured write must keep its own User's identity: {row}"
        );
        assert_eq!(row["actor"], "user", "{}", row);
    }

    let (_, answer) = own.one(
        &alice,
        APP,
        &own_query(
            "user",
            "select public.changed_value() as value, pg_backend_pid() as pid",
        ),
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "one",
        "expected changed_value() before its replacement: {answer}"
    );
    assert_eq!(answer["ok"]["rows"][0][1].as_i64(), Some(pid));
    let (_, answer) = own.one(
        &alice,
        APP,
        &own_query(
            "user",
            "select public.shape_label() as value, pg_backend_pid() as pid",
        ),
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "v1",
        "expected shape_label() before the column rename: {answer}"
    );
    assert_eq!(answer["ok"]["rows"][0][1].as_i64(), Some(pid));

    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            "0004_session_changes",
            &[
                r#"CREATE OR REPLACE FUNCTION public.changed_value() RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  RETURN 'two';
END
$$;"#,
                r#"ALTER TABLE public.shape RENAME COLUMN label TO title;"#,
            ],
        )],
    );

    let (_, answer) = own.one(
        &bob,
        APP,
        &own_query(
            "user",
            "select public.changed_value() as value, pg_backend_pid() as pid",
        ),
    );
    assert_eq!(
        answer["ok"]["rows"][0][0], "two",
        "the runtime connection must observe the replaced function definition: {answer}"
    );
    assert_eq!(
        answer["ok"]["rows"][0][1].as_i64(),
        Some(pid),
        "expected the same reused runtime backend after the migration: {answer}"
    );
    let (_, answer) = own.one(
        &bob,
        APP,
        &own_query(
            "user",
            "select public.shape_label() as value, pg_backend_pid() as pid",
        ),
    );
    assert_database_error(
        &answer,
        "42703",
        "the stale shape_label() plan must fail after the column rename",
    );
    let (_, answer) = own.one(
        &alice,
        APP,
        &own_query("user", "select public.cached_identity() as value"),
    );
    assert_eq!(
        answer["ok"]["rows"][0][0].as_str(),
        Some(alice_identity.as_str()),
        "cached_identity() must still verify the current User after migration: {answer}"
    );

    let runtime_sent = sent_by(&entries(shared()), &db.name, &db.runtime);
    let shape_call = runtime_sent
        .iter()
        .rev()
        .find(|sent| sent.sql.contains("shape_label()"))
        .map(|sent| sent.pid.clone());
    assert_eq!(
        shape_call,
        Some(pid.to_string()),
        "expected the failing shape_label() call to run on the same reused backend {pid}"
    );
    let reset_text = runtime_sent
        .iter()
        .map(|sent| sent.sql.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "set session authorization default",
        "reset all",
        "deallocate all",
        "close all",
        "unlisten",
        "pg_advisory_unlock_all",
        "discard temp",
        "discard sequences",
    ] {
        assert!(
            reset_text.contains(expected),
            "expected the own runtime reset to include {expected:?}; logged statements:\n{reset_text}"
        );
    }
    assert!(
        !reset_text.contains("discard all"),
        "the own runtime pool must not use DISCARD ALL; logged statements:\n{reset_text}"
    );
    assert!(
        !reset_text.contains("discard plans"),
        "the own runtime pool must keep cached function plans (no DISCARD PLANS); logged statements:\n{reset_text}"
    );
}
