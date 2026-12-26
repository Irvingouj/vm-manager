//! Contributor standing and migration history can change between an
//! initial read and a write. Hold one row in a private platform database,
//! queue at most two real HTTP writes and observe Postgres lock ordering.
//! Every wait is bounded. Even on failure the holder drops before joining
//! the workers. Only one small, non-repeatable migration is ever pending.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use blackbox::admin::platform_sql;
use blackbox::api::{assert_served_by, marked_bundle, state_of};
use blackbox::deploy::git_binary;
use blackbox::groups;
use blackbox::logs::{from_to, go_back};
use blackbox::lost_answer::HeldPostgres;
use blackbox::own_database::{
    BREAKPOINT, Migration, Own, OwnDatabase, comment_of, first_tables, literal,
    version_body_with_migrations,
};
use blackbox::people::{alice, bob, carol};
use blackbox::program::run_to_exit;
use blackbox::scenario;
use blackbox::sharing::{
    BOARD, add, as_read, assert_cannot_open, group, keys, platform_group, remove, user,
};
use blackbox::sql::Sql;
use blackbox::tool::set_mode;
use blackbox::{Response, Vm, VmOptions, assert_api_error, wait};
use serde_json::Value;

const TEAM: &str = "publishers";

fn extended_version() -> Value {
    version_body_with_migrations(&marked_bundle("third"), &[], &[first_tables()])
}

fn board() -> Vm {
    let vm = scenario::vm();
    let owner = vm.api_as(&alice());
    owner.create_application(BOARD).expect_status(201);
    for marker in ["first", "second"] {
        owner
            .send_bundle_verified(BOARD, &marked_bundle(marker))
            .expect_status(201);
    }
    vm
}

fn hold(vm: &Vm) -> (Sql, i32) {
    let lock = platform_sql(vm);
    lock.batch("BEGIN");
    // Let migration login take FOR SHARE. Stop the writer at the final
    // FOR UPDATE, after another deployment can enter the migration turn.
    let pid = lock
        .value("SELECT pg_backend_pid() FROM applications WHERE name='board' FOR KEY SHARE")
        .unwrap();
    (lock, pid.parse().unwrap())
}

fn blocked_by(
    observer: &Sql,
    pid: i32,
    request: &thread::ScopedJoinHandle<'_, Response>,
) -> Option<i32> {
    let query = format!(
        "SELECT pid FROM pg_stat_activity WHERE datname=current_database()
           AND {pid}=ANY(pg_blocking_pids(pid))"
    );
    wait::poll_until(
        Duration::from_secs(3),
        Duration::from_millis(25),
        || observer.value(&query).map(|s| s.parse().unwrap()),
        |waiting| waiting.is_some() || request.is_finished(),
    )
}

/// The second writer either queues in Postgres behind the first or the
/// own database already refuses its shorter list before recording.
fn queued(
    vm: &Vm,
    first: impl FnOnce() -> Response + Send,
    second: impl FnOnce() -> Response + Send,
    while_waiting: impl FnOnce(),
) -> (Response, Response) {
    thread::scope(|scope| {
        let observer = platform_sql(vm);
        let (lock, pid) = hold(vm);
        let earlier = scope.spawn(first);
        let blocked = blocked_by(&observer, pid, &earlier)
            .expect("first writer must wait for the Application");
        let later = scope.spawn(second);
        let behind = blocked_by(&observer, blocked, &later);
        assert!(
            behind.is_some() || later.is_finished(),
            "second writer did not reach the queue or finish"
        );
        while_waiting();
        lock.batch("ROLLBACK");
        let first = earlier.join().unwrap();
        let second = later.join().unwrap();
        assert!(
            behind.is_some() || second.status == 409,
            "writer ended before the first, statuses {} and {}",
            first.status,
            second.status
        );
        (first, second)
    })
}

#[derive(Clone, Copy)]
enum Change {
    Delete,
    Contributors,
    Sharing,
    GoBack,
    Version,
}

impl Change {
    fn attempt(self, vm: &Vm, version_body: Option<&Value>) -> Response {
        let api = vm.api_as(&bob().in_groups(&["staff"]));
        match self {
            Self::Delete => api.post(
                "/v1/applications/board/delete",
                &serde_json::json!({"confirm": BOARD}),
            ),
            Self::Contributors => api.change_contributors(BOARD, &add(&[user(&carol().id)])),
            Self::Sharing => api.change_sharing(BOARD, &add(&[user(&carol().id)])),
            Self::GoBack => go_back(&api, BOARD, &from_to(2, None)),
            Self::Version => api.send_version_raw(
                BOARD,
                version_body.expect("a Version attempt carries its verified body"),
            ),
        }
    }
}

fn verified_version_as_bob(vm: &Vm) -> Value {
    vm.api_as(&bob().in_groups(&["staff"]))
        .verified_version_body(BOARD, &extended_version())
}

fn assert_refused_write(vm: &Vm, refused: &Response) {
    assert_api_error(refused, 403, "not-a-contributor");
    let records = vm.records_of(refused);
    assert_eq!(records.request["user"], bob().id);
    assert_eq!(records.request["status"], 403);
    for event in ["contributors-changed", "sharing-changed", "went-back"] {
        assert!(records.of_event(event).is_empty());
    }
}

fn still_second(vm: &Vm) {
    assert_served_by(vm, &vm.get_as(&alice(), BOARD, "/"), BOARD, "second", 2);
    assert_cannot_open(
        vm,
        &bob().in_groups(&["staff"]),
        BOARD,
        "removed Contributor",
    );
    assert_cannot_open(vm, &carol(), BOARD, "refused change");
}

fn direct_removal(change: Change) {
    let vm = board();
    let owner = vm.api_as(&alice());
    let entry = user(&bob().id);
    owner
        .change_contributors(BOARD, &add(std::slice::from_ref(&entry)))
        .expect_status(200);
    let versions = owner.versions(BOARD);
    let version_body = matches!(change, Change::Version).then(|| verified_version_as_bob(&vm));
    let (removed, refused) = queued(
        &vm,
        || owner.change_contributors(BOARD, &remove(&[entry])),
        || change.attempt(&vm, version_body.as_ref()),
        || {},
    );
    removed.expect_status(200);
    let records = vm.records_of(&removed);
    let changes = records.of_event("contributors-changed");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["by"], alice().id);
    assert_eq!(keys(&changes[0]["removed"]), ["user:bob"]);
    assert_refused_write(&vm, &refused);
    let expected = (as_read(&removed.json()), versions);
    assert_eq!(state_of(&owner, BOARD), expected);
    still_second(&vm);
    let vm = vm.restart();
    let owner = vm.api_as(&alice());
    assert_eq!(state_of(&owner, BOARD), expected);
    still_second(&vm);
    if matches!(change, Change::Version) {
        // The refused Version was checked before its migrations, so it left
        // the own database as the second Version made it. The next accepted
        // Version continues from the latest recorded list (empty) and may
        // add the migration.
        let db = OwnDatabase::find(vm.platform(), BOARD).unwrap();
        assert!(!db.has_table("seeded"));
        let short = owner
            .send_bundle_verified(BOARD, &marked_bundle("short"))
            .expect_status(201)
            .json();
        assert_eq!(short["number"], 3);
        let extended = owner
            .send_version_verified(BOARD, &extended_version())
            .expect_status(201)
            .json();
        assert_eq!(extended["number"], 4);
        assert_eq!(db.column("SELECT label FROM seeded"), ["seeded by 0000"]);
        assert_served_by(&vm, &vm.get_as(&alice(), BOARD, "/"), BOARD, "third", 4);
    }
}

#[test]
fn a_removed_contributor_cannot_change_contributors_after_waiting() {
    direct_removal(Change::Contributors);
}

#[test]
fn a_removed_contributor_cannot_share_after_waiting() {
    direct_removal(Change::Sharing);
}

#[test]
fn a_removed_contributor_cannot_go_back_after_waiting() {
    direct_removal(Change::GoBack);
}

#[test]
fn a_removed_contributor_cannot_record_a_version_after_waiting() {
    direct_removal(Change::Version);
}

fn team_board() -> Vm {
    let vm = board();
    groups::create_ok(&vm, TEAM, None);
    groups::add_users(&vm, TEAM, &[&bob().id]);
    vm.api_as(&alice())
        .change_contributors(BOARD, &add(&[platform_group(TEAM)]))
        .expect_status(200);
    vm
}

fn during_removal(vm: &Vm, change: Change, version_body: Option<&Value>) -> Response {
    thread::scope(|scope| {
        let observer = platform_sql(vm);
        let (lock, pid) = hold(vm);
        let attempt = scope.spawn(|| change.attempt(vm, version_body));
        blocked_by(&observer, pid, &attempt).expect("writer waiting before Group removal");
        groups::remove_users(vm, TEAM, &[&bob().id]);
        lock.batch("ROLLBACK");
        attempt.join().unwrap()
    })
}

fn group_removal(change: Change) {
    let vm = team_board();
    let before = state_of(&vm.api_as(&alice()), BOARD);
    let version_body = matches!(change, Change::Version).then(|| verified_version_as_bob(&vm));
    let refused = during_removal(&vm, change, version_body.as_ref());
    assert_refused_write(&vm, &refused);
    assert_eq!(state_of(&vm.api_as(&alice()), BOARD), before);
    still_second(&vm);
    let vm = vm.restart();
    assert_eq!(state_of(&vm.api_as(&alice()), BOARD), before);
    still_second(&vm);
}

#[test]
fn deletion_rechecks_contributor_standing_after_waiting() {
    direct_removal(Change::Delete);
    group_removal(Change::Delete);
}

#[test]
fn a_removed_group_member_cannot_change_contributors_after_waiting() {
    group_removal(Change::Contributors);
}

#[test]
fn a_removed_group_member_cannot_share_after_waiting() {
    group_removal(Change::Sharing);
}

#[test]
fn a_removed_group_member_cannot_go_back_after_waiting() {
    group_removal(Change::GoBack);
}

#[test]
fn standing_after_waiting_is_checked_before_reporting_a_serving_version_conflict() {
    let vm = team_board();
    let owner = vm.api_as(&alice());
    // Both start with a current serving Version and Contributor standing.
    // By the time the later go-back can run, it has lost both.
    let (accepted, refused) = queued(
        &vm,
        || go_back(&owner, BOARD, &from_to(2, None)),
        || Change::GoBack.attempt(&vm, None),
        || {
            groups::remove_users(&vm, TEAM, &[&bob().id]);
        },
    );
    accepted.expect_status(200);
    assert_refused_write(&vm, &refused);
    assert_served_by(&vm, &vm.get_as(&alice(), BOARD, "/"), BOARD, "first", 1);
}

#[test]
fn a_removed_group_member_cannot_record_a_version_after_waiting() {
    group_removal(Change::Version);
}

#[test]
fn directory_standing_survives_a_platform_group_removal() {
    let vm = team_board();
    vm.api_as(&alice())
        .change_contributors(BOARD, &add(&[group("staff")]))
        .expect_status(200);
    let answer = during_removal(&vm, Change::Sharing, None);
    answer.expect_status(200);
    let records = vm.records_of(&answer);
    let changed = records.of_event("sharing-changed");
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0]["by"], bob().id);
    assert_served_by(&vm, &vm.get_as(&carol(), BOARD, "/"), BOARD, "second", 2);
}

#[test]
fn a_concurrent_send_cannot_shorten_the_latest_migration_list() {
    let held = HeldPostgres::start();
    held.superuser()
        .batch("ALTER ROLE CURRENT_USER RESET synchronous_commit");
    let platform = held.platform("vm_platform_late_migration_race");
    let gate_root = platform.data_home().join("git-gate");
    fs::create_dir_all(&gate_root).unwrap();
    let gate = GitGate::new(&gate_root);
    let own = Own::start_with(
        &VmOptions::new()
            .memory_cap_mib(768)
            .platform(&platform)
            .env("PATH", &gate.path()),
    );
    let owner = own.vm.api_as(&alice());
    owner.create_application(BOARD).expect_status(201);
    for marker in ["first", "second"] {
        owner
            .send_bundle_verified(BOARD, &marked_bundle(marker))
            .expect_status(201);
    }
    let db_name = board_db_name(&held, platform.name());
    let migration = paused_extension();
    let extended_body = late_extension_body(&owner, &migration);
    let short_body = owner.verified_version_body(
        BOARD,
        &version_body_with_migrations(&marked_bundle("short"), &[], &[]),
    );

    held.hold();
    let race = thread::scope(|scope| {
        let extended_request = owner
            .request(&format!("/v1/applications/{BOARD}/versions"))
            .method("POST")
            .json(&extended_body)
            .timeout(Duration::from_secs(60));
        let extended_sender = scope.spawn(move || extended_request.try_send());
        let waiting = migration_commit_waiting(&held, &db_name, &extended_sender);
        gate.arm();
        held.let_through();
        let reached = wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(25),
            || gate.reached(),
            |reached| *reached,
        );
        let short_request = owner
            .request(&format!("/v1/applications/{BOARD}/versions"))
            .method("POST")
            .json(&short_body)
            .timeout(Duration::from_secs(60));
        let short_sender = scope.spawn(move || short_request.try_send());
        let released = if reached { gate.release() } else { Ok(()) };
        let extended = extended_sender
            .join()
            .expect("the extended Version thread ended")
            .expect("the extended Version was answered");
        let refused = short_sender
            .join()
            .expect("the shorter Version thread ended")
            .expect("the shorter Version was answered");
        OrderedMigrationRace {
            extended,
            refused,
            waiting,
            reached,
            released,
        }
    });
    assert!(
        race.waiting.is_some(),
        "expected the extension migration COMMIT waiting before recording"
    );
    assert!(
        race.reached,
        "expected the extension submission to pause in final Git validation"
    );
    race.released
        .unwrap_or_else(|problem| panic!("the Git gate release failed: {problem}"));
    race.extended.expect_status(201);
    assert_eq!(race.extended.json()["number"], 3);
    assert_api_error(&race.refused, 409, "migrations-diverged");
    let app_db = Sql::connect(&held.postgres().url(&db_name)).unwrap();
    assert_eq!(
        app_db.value("SELECT label FROM seeded").as_deref(),
        Some("seeded by 0000"),
        "the committed extension migration must remain after the shorter refusal"
    );
    assert_eq!(owner.versions(BOARD).len(), 3);
    assert_served_by(
        &own.vm,
        &own.vm.get_as(&alice(), BOARD, "/"),
        BOARD,
        "third",
        3,
    );
}

#[test]
fn recording_checks_the_latest_migrations_after_the_lock_wait() {
    let vm = board();
    let owner = vm.api_as(&alice());
    // A real competing send can already detect a mismatch in the own
    // database, before it reaches recording. Isolate the last check by
    // staging a previous Version's extension on the platform alone. Copy
    // the exact database representation of an accepted list in this rig.
    owner.create_application("source").expect_status(201);
    owner
        .send_version_verified("source", &extended_version())
        .expect_status(201);
    let short =
        owner.verified_version_body(BOARD, &blackbox::api::version_body(&marked_bundle("short")));
    let refused = thread::scope(|scope| {
        let observer = platform_sql(&vm);
        let (lock, pid) = hold(&vm);
        let later = scope.spawn(|| owner.send_version_raw(BOARD, &short));
        blocked_by(&observer, pid, &later).expect("shorter send waiting to record");
        assert_eq!(
            lock.batch(
                "UPDATE versions v SET migrations = earlier.migrations
             FROM versions earlier
             WHERE v.application_id=(SELECT id FROM applications WHERE name='board')
               AND v.number=2
               AND earlier.application_id=(SELECT id FROM applications WHERE name='source')
               AND earlier.number=1 AND earlier.migrations <> v.migrations
             RETURNING v.number"
            )
            .len(),
            1
        );
        lock.batch("COMMIT");
        later.join().unwrap()
    });
    assert_api_error(&refused, 409, "migrations-diverged");
    assert_eq!(owner.versions(BOARD).len(), 2);
    assert_served_by(&vm, &vm.get_as(&alice(), BOARD, "/"), BOARD, "second", 2);
}

struct PausedBoard {
    held: HeldPostgres,
    own: Own,
    db_name: String,
}

struct PausedAttempt {
    response: Response,
    waiting: Option<String>,
}

struct OrderedMigrationRace {
    extended: Response,
    refused: Response,
    waiting: Option<String>,
    reached: bool,
    released: Result<(), String>,
}

struct FinalGitAttempt {
    waiting: Option<String>,
    response: Response,
    reached: bool,
    released: Result<(), String>,
}

fn board_db_name(held: &HeldPostgres, platform_name: &str) -> String {
    held.superuser()
        .value(&format!(
            "SELECT d.datname FROM pg_database d
             WHERE d.datname LIKE '{}_app_%'
               AND shobj_description(d.oid, 'pg_database') = {}",
            platform_name,
            literal(&comment_of(BOARD))
        ))
        .expect("the Application's own database on the held Postgres")
}

fn paused_board() -> PausedBoard {
    let held = HeldPostgres::start();
    held.superuser()
        .batch("ALTER ROLE CURRENT_USER RESET synchronous_commit");
    let platform = held.platform("vm_platform_contributor_waits");
    let own = Own::start_with(&VmOptions::new().memory_cap_mib(768).platform(&platform));
    let owner = own.vm.api_as(&alice());
    owner.create_application(BOARD).expect_status(201);
    for marker in ["first", "second"] {
        owner
            .send_bundle_verified(BOARD, &marked_bundle(marker))
            .expect_status(201);
    }
    let db_name = board_db_name(&held, own.vm.platform().name());
    PausedBoard { held, own, db_name }
}

fn paused_extension() -> Migration {
    let first = first_tables();
    first.with_sql(&format!(
        "{}\n{}\nSET LOCAL synchronous_commit = on;\n",
        first.sql.trim_end(),
        BREAKPOINT
    ))
}

fn late_extension_body(api: &blackbox::Api<'_>, migration: &Migration) -> Value {
    api.verified_version_body(
        BOARD,
        &version_body_with_migrations(
            &marked_bundle("third"),
            &[],
            std::slice::from_ref(migration),
        ),
    )
}

fn migration_commit_waiting(
    held: &HeldPostgres,
    db_name: &str,
    sender: &thread::ScopedJoinHandle<'_, Result<Response, String>>,
) -> Option<String> {
    wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(25),
        || {
            held.superuser().value(&format!(
                "SELECT pid::text FROM pg_stat_activity
                 WHERE datname='{db_name}' AND usename='{db_name}_owner'
                   AND wait_event='SyncRep' AND query ILIKE 'COMMIT%'"
            ))
        },
        |pid| pid.is_some() || sender.is_finished(),
    )
}

fn during_paused_migration_commit(
    board: &PausedBoard,
    api: &blackbox::Api<'_>,
    body: &Value,
    while_paused: impl FnOnce(),
) -> PausedAttempt {
    board.held.hold();
    thread::scope(|scope| {
        let request = api
            .request(&format!("/v1/applications/{BOARD}/versions"))
            .method("POST")
            .json(body)
            .timeout(Duration::from_secs(60));
        let sender = scope.spawn(move || request.try_send());
        let waiting = migration_commit_waiting(&board.held, &board.db_name, &sender);
        while_paused();
        board.held.let_through();
        let response = sender
            .join()
            .expect("the Version request thread ended")
            .expect("the Version request was answered");
        PausedAttempt { response, waiting }
    })
}

#[test]
fn direct_removal_after_committed_migration_refuses_and_keeps_late_postconditions() {
    let board = paused_board();
    let vm = &board.own.vm;
    let owner = vm.api_as(&alice());
    let entry = user("bob");
    owner
        .change_contributors(BOARD, &add(std::slice::from_ref(&entry)))
        .expect_status(200);
    let bob_api = vm.api_as(&bob().in_groups(&["staff"]));
    let migration = paused_extension();
    let body = late_extension_body(&bob_api, &migration);
    let versions = owner.versions(BOARD);
    let mut removed_slot = None;
    let attempt = during_paused_migration_commit(&board, &bob_api, &body, || {
        removed_slot = Some(owner.change_contributors(BOARD, &remove(&[entry])));
    });
    assert!(
        attempt.waiting.is_some(),
        "expected the migration COMMIT waiting before the recording check"
    );
    let removed = removed_slot.expect("the Contributor removal ran while paused");
    removed.expect_status(200);
    assert_api_error(&attempt.response, 403, "not-a-contributor");
    let expected = (as_read(&removed.json()), versions);
    let app_db = Sql::connect(&board.held.postgres().url(&board.db_name)).unwrap();
    assert_eq!(
        app_db.value("SELECT label FROM seeded").as_deref(),
        Some("seeded by 0000"),
        "the committed migration must stay committed after the late refusal"
    );
    assert_eq!(state_of(&owner, BOARD), expected);
    still_second(vm);

    let vm = board.own.vm.restart();
    let owner = vm.api_as(&alice());
    assert_eq!(state_of(&owner, BOARD), expected);
    still_second(&vm);
    let app_db = Sql::connect(&board.held.postgres().url(&board.db_name)).unwrap();
    assert_eq!(
        app_db.value("SELECT label FROM seeded").as_deref(),
        Some("seeded by 0000")
    );
    assert_api_error(
        &owner.send_bundle_verified(BOARD, &marked_bundle("short")),
        409,
        "migrations-diverged",
    );
    let extended = owner
        .send_version_verified(
            BOARD,
            &version_body_with_migrations(
                &marked_bundle("third"),
                &[],
                std::slice::from_ref(&migration),
            ),
        )
        .expect_status(201)
        .json();
    assert_eq!(extended["number"], 3);
    assert_eq!(
        app_db.value("SELECT label FROM seeded").as_deref(),
        Some("seeded by 0000")
    );
    assert_served_by(&vm, &vm.get_as(&alice(), BOARD, "/"), BOARD, "third", 3);
}

#[test]
fn group_removal_after_committed_migration_refuses_and_keeps_late_postconditions() {
    let board = paused_board();
    let vm = &board.own.vm;
    let owner = vm.api_as(&alice());
    groups::create_ok(vm, TEAM, None);
    groups::add_users(vm, TEAM, &[&bob().id]);
    owner
        .change_contributors(BOARD, &add(&[platform_group(TEAM)]))
        .expect_status(200);
    let bob_api = vm.api_as(&bob().in_groups(&["staff"]));
    let migration = paused_extension();
    let body = late_extension_body(&bob_api, &migration);
    let versions = owner.versions(BOARD);
    let before = state_of(&owner, BOARD);
    let attempt = during_paused_migration_commit(&board, &bob_api, &body, || {
        groups::remove_users(vm, TEAM, &[&bob().id]);
    });
    assert!(
        attempt.waiting.is_some(),
        "expected the migration COMMIT waiting before the recording check"
    );
    assert_api_error(&attempt.response, 403, "not-a-contributor");
    assert_eq!(owner.versions(BOARD), versions);
    assert_eq!(state_of(&owner, BOARD), before);
    still_second(vm);
    let app_db = Sql::connect(&board.held.postgres().url(&board.db_name)).unwrap();
    assert_eq!(
        app_db.value("SELECT label FROM seeded").as_deref(),
        Some("seeded by 0000"),
        "the committed migration must stay committed after the Group removal refusal"
    );

    let vm = board.own.vm.restart();
    let owner = vm.api_as(&alice());
    assert_eq!(state_of(&owner, BOARD), before);
    still_second(&vm);
    assert_api_error(
        &owner.send_bundle_verified(BOARD, &marked_bundle("short")),
        409,
        "migrations-diverged",
    );
    let extended = owner
        .send_version_verified(
            BOARD,
            &version_body_with_migrations(
                &marked_bundle("third"),
                &[],
                std::slice::from_ref(&migration),
            ),
        )
        .expect_status(201)
        .json();
    assert_eq!(extended["number"], 3);
    let app_db = Sql::connect(&board.held.postgres().url(&board.db_name)).unwrap();
    assert_eq!(
        app_db.value("SELECT label FROM seeded").as_deref(),
        Some("seeded by 0000")
    );
    assert_served_by(&vm, &vm.get_as(&alice(), BOARD, "/"), BOARD, "third", 3);
}

struct GitGate {
    bin: PathBuf,
    pause: PathBuf,
    reached: PathBuf,
    timed_out: PathBuf,
    fifo: PathBuf,
}

fn nonblocking_flag() -> i32 {
    i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).expect("O_NONBLOCK fits i32")
}

impl GitGate {
    fn new(root: &Path) -> Self {
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let pause = root.join("pause");
        let reached = root.join("reached");
        let timed_out = root.join("timed_out");
        let fifo = root.join("fifo");
        let shim = bin.join("git");
        let real = git_binary();
        // Bash's builtin `read -t` bounds the wait without spawning a child;
        // the read-write open keeps the FIFO non-blocking. A timeout writes
        // the marker and exits without leaving a process behind.
        let script = format!(
            "#!/bin/bash\nif [ -e \"{}\" ]; then\n  rm -f \"{}\"\n  : > \"{}\"\n  exec 3<> \"{}\"\n  if ! IFS= read -r -t 20 -u 3 _; then\n    : > \"{}\"\n    exec 3>&-\n    exit 124\n  fi\n  exec 3>&-\nfi\nexec \"{}\" \"$@\"\n",
            pause.display(),
            pause.display(),
            reached.display(),
            fifo.display(),
            timed_out.display(),
            real.display()
        );
        fs::write(&shim, script).unwrap();
        set_mode(&shim, 0o700);
        let finished = run_to_exit(
            {
                let mut command = Command::new("mkfifo");
                command.arg(&fifo);
                command
            },
            Duration::from_secs(10),
        )
        .expect("mkfifo was started and bounded");
        assert!(
            finished.status.is_some_and(|status| status.success()),
            "mkfifo failed: {} {}",
            finished.status_text(),
            finished.stderr
        );
        Self {
            bin,
            pause,
            reached,
            timed_out,
            fifo,
        }
    }

    fn path(&self) -> String {
        format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    fn arm(&self) {
        fs::write(&self.pause, b"pause").unwrap();
    }

    fn reached(&self) -> bool {
        fs::symlink_metadata(&self.reached).is_ok()
    }

    fn timed_out(&self) -> bool {
        fs::symlink_metadata(&self.timed_out).is_ok()
    }

    fn release(&self) -> Result<(), String> {
        let flag = nonblocking_flag();
        let fifo = &self.fifo;
        wait::within(
            Duration::from_secs(5),
            Duration::from_millis(20),
            || -> Result<(), String> {
                let mut writer = std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(flag)
                    .open(fifo)
                    .map_err(|error| {
                        format!(
                            "open {} non-blocking: {error} (shim timed out: {})",
                            fifo.display(),
                            self.timed_out()
                        )
                    })?;
                writer
                    .write_all(b"go\n")
                    .map_err(|error| format!("write the Git gate release: {error}"))?;
                writer
                    .flush()
                    .map_err(|error| format!("flush the Git gate release: {error}"))
            },
        )
    }
}

impl Drop for GitGate {
    fn drop(&mut self) {
        let _removed = fs::remove_file(&self.pause);
        let flag = nonblocking_flag();
        if let Ok(mut writer) = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(flag)
            .open(&self.fifo)
        {
            let _released = writer.write_all(b"go\n");
        }
    }
}

#[test]
fn group_member_removed_while_final_git_validation_waits_cannot_record_version() {
    let held = HeldPostgres::start();
    held.superuser()
        .batch("ALTER ROLE CURRENT_USER RESET synchronous_commit");
    let platform = held.platform("vm_platform_final_git_revocation");
    let gate_root = platform.data_home().join("git-gate");
    fs::create_dir_all(&gate_root).unwrap();
    let gate = GitGate::new(&gate_root);
    let own = Own::start_with(
        &VmOptions::new()
            .memory_cap_mib(768)
            .platform(&platform)
            .env("PATH", &gate.path()),
    );
    let vm = &own.vm;
    let owner = vm.api_as(&alice());
    owner.create_application(BOARD).expect_status(201);
    owner
        .send_bundle_verified(BOARD, &marked_bundle("first"))
        .expect_status(201);
    groups::create_ok(vm, TEAM, None);
    groups::add_users(vm, TEAM, &[&bob().id]);
    owner
        .change_contributors(BOARD, &add(&[platform_group(TEAM)]))
        .expect_status(200);
    let bob_api = vm.api_as(&bob().in_groups(&["staff"]));
    let migration = paused_extension();
    let body = late_extension_body(&bob_api, &migration);
    let versions_before = owner.versions(BOARD);
    let state_before = state_of(&owner, BOARD);
    let db_name = board_db_name(&held, platform.name());
    let app_db = Sql::connect(&held.postgres().url(&db_name)).unwrap();

    held.hold();
    let attempt = thread::scope(|scope| {
        let request = bob_api
            .request(&format!("/v1/applications/{BOARD}/versions"))
            .method("POST")
            .json(&body)
            .timeout(Duration::from_secs(60));
        let sender = scope.spawn(move || request.try_send());
        let waiting = migration_commit_waiting(&held, &db_name, &sender);
        gate.arm();
        held.let_through();
        let reached = wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(25),
            || gate.reached(),
            |reached| *reached,
        );
        groups::remove_users(vm, TEAM, &[&bob().id]);
        let released = if reached { gate.release() } else { Ok(()) };
        let response = sender
            .join()
            .expect("the Version request thread ended")
            .expect("the Version request was answered");
        FinalGitAttempt {
            waiting,
            response,
            reached,
            released,
        }
    });
    assert!(
        attempt.waiting.is_some(),
        "expected the migration COMMIT waiting before the final source check"
    );
    assert!(
        attempt.reached,
        "expected the final Git source validation to reach the deterministic gate"
    );
    attempt
        .released
        .unwrap_or_else(|problem| panic!("the Git gate release failed: {problem}"));
    assert_eq!(
        app_db.value("SELECT label FROM seeded").as_deref(),
        Some("seeded by 0000"),
        "the migration committed before the final source check must stay committed"
    );
    assert_api_error(&attempt.response, 403, "not-a-contributor");
    assert_eq!(owner.versions(BOARD), versions_before);
    assert_eq!(state_of(&owner, BOARD), state_before);
    assert_served_by(vm, &vm.get_as(&alice(), BOARD, "/"), BOARD, "first", 1);
}
