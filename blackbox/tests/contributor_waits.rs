//! Contributor standing and migration history can change between an
//! initial read and a write. Hold one row in a private platform database,
//! queue at most two real HTTP writes and observe Postgres lock ordering.
//! Every wait is bounded. Even on failure the holder drops before joining
//! the workers. Only one small, non-repeatable migration is ever pending.

use std::thread;
use std::time::Duration;

use blackbox::admin::platform_sql;
use blackbox::api::{assert_served_by, marked_bundle, state_of};
use blackbox::groups;
use blackbox::logs::{from_to, go_back};
use blackbox::own_database::{OwnDatabase, first_tables, version_body_with_migrations};
use blackbox::people::{alice, bob, carol};
use blackbox::scenario;
use blackbox::sharing::{
    BOARD, add, as_read, assert_cannot_open, group, keys, platform_group, remove, user,
};
use blackbox::sql::Sql;
use blackbox::{Response, Vm, assert_api_error, wait};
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
    let vm = board();
    let owner = vm.api_as(&alice());
    let body = owner.verified_version_body(BOARD, &extended_version());
    let short =
        owner.verified_version_body(BOARD, &blackbox::api::version_body(&marked_bundle("short")));
    let (extended, refused) = queued(
        &vm,
        || owner.send_version_raw(BOARD, &body),
        || owner.send_version_raw(BOARD, &short),
        || {},
    );
    extended.expect_status(201);
    assert_api_error(&refused, 409, "migrations-diverged");
    assert!(
        OwnDatabase::find(vm.platform(), BOARD)
            .unwrap()
            .has_table("seeded")
    );
    assert_served_by(&vm, &vm.get_as(&alice(), BOARD, "/"), BOARD, "third", 3);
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
