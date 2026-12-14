//! A Storage claim must survive a lost answer until the write's outcome
//! is known. Each case has a disposable Postgres and storage root. Even
//! while red, only tiny marker files, two puts and at most two conflicting
//! registrations are involved. All waits are bounded, including SyncRep
//! and the single test-only row trigger in the rollback case.

use std::fs;
use std::path::Path;
use std::time::Duration;

use blackbox::lost_answer::{HeldPostgres, LOST_WRITE_TIMEOUT, SETTLE, give_up_held, lose_held};
use blackbox::people::administrator;
use blackbox::resources::{admin_resource, location_body, put_location, records_waited};
use blackbox::sql::Sql;
use blackbox::storage::{
    FILE_WRITERS, FILES, MARKETING, Storage, assert_nowhere, storage_body, terminate, tree,
};
use blackbox::{Request, VmOptions, assert_api_error, wait};

#[derive(Clone, Copy)]
enum Change {
    Registration,
    Location,
}

fn register(s: &Storage, dir: &Path) -> Request {
    s.admin()
        .request("/v1/resources")
        .method("POST")
        .json(&storage_body(MARKETING, &dir.to_string_lossy()))
        .timeout(LOST_WRITE_TIMEOUT)
}

fn marked(dir: &Path) -> bool {
    dir.join(".vibe-resource").is_file() && dir.join(".vibe-staging").is_dir()
}

fn check_landed_move(s: &Storage, old: &Path, dir: &Path) {
    assert!(wait::eventually(SETTLE, || {
        !old.join(".vibe-resource").exists() && !old.join(".vibe-staging").exists()
    }));
    assert_eq!(fs::read(old.join("original.txt")).unwrap(), b"keep");
    assert!(!old.join("live.txt").exists());
    assert!(tree(&dir.join(".vibe-staging")).is_empty());
    let event = "resource-location-changed";
    let records = records_waited(&s.vm, event, 1);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["resource"], MARKETING);
    assert_eq!(records[0]["by"], administrator().id);

    let retry = put_location(
        &s.admin(),
        MARKETING,
        &location_body(&dir.to_string_lossy()),
    );
    retry.expect_status(200);
    assert_eq!(retry.json()["changed"], false);
    s.vm.records_of(&retry);
    assert_eq!(records_waited(&s.vm, event, 1), records);
    let texts = [s.admin().get("/v1/operation-log").text()];
    for path in [old, dir] {
        assert_nowhere(
            &s.vm,
            &texts,
            &path.to_string_lossy(),
            "Storage path",
            "after a lost reply and retry",
        );
    }
}

fn landed(change: Change, lose: fn(&HeldPostgres, Request, &str)) {
    let held = HeldPostgres::start();
    let platform = held.platform("vm_platform_registration_landed");
    let s = Storage::start_with(&VmOptions::new().platform(&platform));
    let parent = s.root().join("teams");
    let dir = parent.join("marketing");
    let child = dir.join("projects");
    fs::create_dir_all(&child).unwrap();
    let old = s.dir(MARKETING);
    let write = match change {
        Change::Registration => register(&s, &dir),
        Change::Location => {
            s.register(MARKETING);
            fs::write(old.join("original.txt"), b"keep").unwrap();
            s.admin()
                .request(&format!("/v1/resources/{MARKETING}/location"))
                .method("PUT")
                .json(&location_body(&dir.to_string_lossy()))
                .timeout(LOST_WRITE_TIMEOUT)
        }
    };
    lose(&held, write, "Storage change");
    // No API lookup while the commit is invisible to another session.
    let sql = Sql::connect(platform.url()).unwrap();
    let visible = sql.value("SELECT count(*) FROM resources WHERE name = 'marketing'");
    let mut reserved = true;
    wait::rounds(6, Duration::from_millis(200), |_| {
        reserved &= marked(&dir);
    });
    held.assert_waiting(1, "Storage change after losing the caller or reply");
    held.let_through();
    held.wait_until_none_waiting("Storage change committed");
    let expected = match change {
        Change::Registration => "0",
        Change::Location => "1",
    };
    assert_eq!(visible.as_deref(), Some(expected));

    // Neither competing request names the original Resource. In particular
    // there has been no read-back of marketing to rebuild a forgotten claim.
    let landed_markers = marked(&dir);
    let outer = s.try_register("outer", &parent.to_string_lossy());
    let inner = s.try_register("inner", &child.to_string_lossy());
    assert!(
        reserved && landed_markers && outer.status == 409 && inner.status == 409,
        "markers intact while held={reserved}, at commit={landed_markers}, parent status={}, child status={}",
        outer.status,
        inner.status
    );
    assert_api_error(&outer, 409, "directory-in-use");
    assert_api_error(&inner, 409, "directory-in-use");
    assert!(tree(&child).is_empty());
    assert!(!parent.join(".vibe-resource").exists());
    assert!(!parent.join(".vibe-staging").exists());
    assert!(marked(&dir));

    if matches!(change, Change::Registration) {
        assert_api_error(&register(&s, &dir).send(), 409, "name-taken");
    }
    let view = wait::poll_until(
        SETTLE,
        Duration::from_millis(100),
        || admin_resource(&s.admin(), MARKETING),
        |answer| answer.status != 503,
    );
    view.expect_status(200);
    assert_eq!(
        view.json()["location"]["directory"],
        dir.to_string_lossy().as_ref()
    );
    assert_eq!(
        s.admin().list_grants(MARKETING).json()["grants"],
        serde_json::json!([])
    );
    s.install(FILES, "operations.js", &[(MARKETING, "storage", "write")]);
    s.grant(MARKETING, FILE_WRITERS, "write");
    s.put_ok("live.txt", "live", None);
    assert_eq!(fs::read(dir.join("live.txt")).unwrap(), b"live");
    if matches!(change, Change::Location) {
        check_landed_move(&s, &old, &dir);
    }
    let Storage { vm, place } = s;
    let restarted = Storage {
        vm: terminate(vm).start(),
        place,
    };
    assert!(marked(&dir));
    restarted.put_ok("after.txt", "after", None);
    assert_eq!(fs::read(dir.join("after.txt")).unwrap(), b"after");
}

#[test]
fn registration_committing_after_503_keeps_the_directory_reserved() {
    landed(Change::Registration, lose_held);
}

#[test]
fn registration_losing_its_caller_keeps_the_directory_reserved() {
    landed(Change::Registration, give_up_held);
}

#[test]
fn a_location_change_committing_after_503_keeps_the_new_directory_reserved() {
    landed(Change::Location, lose_held);
}

#[test]
fn a_location_change_losing_its_caller_keeps_the_new_directory_reserved() {
    landed(Change::Location, give_up_held);
}

#[test]
fn a_child_directory_stays_reserved_while_the_parent_registration_is_invisible() {
    let held = HeldPostgres::start();
    let platform = held.platform("vm_platform_registration_pending");
    let s = Storage::start_with(&VmOptions::new().platform(&platform));
    let dir = s.dir(MARKETING);
    let child = dir.join("nested");
    fs::create_dir_all(&child).unwrap();
    give_up_held(&held, register(&s, &dir), "registering the parent");
    let attempt = s
        .admin()
        .request("/v1/resources")
        .method("POST")
        .json(&storage_body("nested", &child.to_string_lossy()))
        .timeout(LOST_WRITE_TIMEOUT);
    let (competing_marker, answer) = std::thread::scope(|scope| {
        let pending = scope.spawn(move || attempt.send());
        // Release the original write even if the second has reached its
        // own commit or is waiting behind it. Never wait out both timeouts.
        wait::eventually(Duration::from_secs(2), || {
            pending.is_finished() || marked(&child)
        });
        let competing_marker = marked(&child);
        held.assert_waiting(1, "the original write is still pending");
        held.let_through();
        (competing_marker, pending.join().unwrap())
    });
    held.wait_until_none_waiting("registration after a conflicting request");
    assert_api_error(&answer, 409, "directory-in-use");
    assert!(!competing_marker && tree(&child).is_empty());
    assert!(marked(&dir));
}

#[test]
fn a_definite_rollback_releases_the_claim_and_removes_only_what_the_attempt_created() {
    // The lock and trigger exist only on this case's private database.
    // Wait until the INSERT is blocked so that an unchanged tree afterwards
    // proves cleanup of a real attempt, even when the marker predates it.
    let held = HeldPostgres::start();
    let platform = held.platform("vm_platform_registration_rejected");
    let s = Storage::start_with(&VmOptions::new().platform(&platform));
    let sql = Sql::connect(platform.url()).unwrap();
    let lock = Sql::connect(platform.url()).unwrap();
    sql.batch(
        "CREATE FUNCTION reject_registration() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_advisory_xact_lock(166);
           RAISE EXCEPTION 'registration rejected';
         END $$;
         CREATE TRIGGER reject_registration BEFORE INSERT ON resources
         FOR EACH ROW WHEN (NEW.name = 'marketing') EXECUTE FUNCTION reject_registration()",
    );
    let dir = s.dir(MARKETING);
    let staging = dir.join(".vibe-staging");
    let marker = dir.join(".vibe-resource");
    fs::create_dir_all(&staging).unwrap();
    fs::write(dir.join("existing.txt"), b"keep").unwrap();
    for _ in 0..2 {
        let before = tree(&dir);
        let existing_marker = fs::read(&marker).ok();
        lock.batch("BEGIN; SELECT pg_advisory_xact_lock(166)");
        let attempt = register(&s, &dir);
        let (marker_bytes, answer) = std::thread::scope(|scope| {
            let pending = scope.spawn(move || attempt.send());
            let blocked = wait::eventually(Duration::from_secs(5), || {
                sql.value("SELECT 1 FROM pg_locks WHERE locktype='advisory' AND objid=166 AND NOT granted").is_some()
            });
            let captured = fs::read(&marker);
            let staged = staging.is_dir();
            lock.batch("ROLLBACK");
            assert!(
                blocked && staged,
                "the INSERT must see the prepared directory"
            );
            (captured.unwrap(), pending.join().unwrap())
        });
        assert_api_error(&answer, 503, "unavailable");
        assert!(
            wait::eventually(SETTLE, || tree(&dir) == before),
            "after rollback: {:?}",
            tree(&dir)
        );
        assert_eq!(fs::read(dir.join("existing.txt")).unwrap(), b"keep");
        s.admin().get_resource(MARKETING).expect_status(404);
        // The next attempt must keep a pre-existing marker and undo only
        // the staging directory it created, the reverse of the first one.
        if let Some(original) = existing_marker {
            assert_eq!(fs::read(&marker).unwrap(), original);
        } else {
            fs::remove_dir(&staging).unwrap();
            fs::write(&marker, &marker_bytes).unwrap();
        }
    }
    sql.batch("DROP TRIGGER reject_registration ON resources");
    s.register_on(MARKETING, &dir);
    assert!(marked(&dir));
    assert_eq!(
        s.admin().list_grants(MARKETING).json()["grants"],
        serde_json::json!([])
    );
}
