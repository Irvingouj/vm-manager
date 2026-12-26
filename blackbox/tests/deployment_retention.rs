//! Writes outliving the Application whose name they resolved.

use std::io;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use blackbox::admin::{self, expire_board, platform_sql};
use blackbox::api::{assert_served_by, marked_bundle};
use blackbox::outbound_surface::DbProxy;
use blackbox::own_database::{
    Migration, OwnDatabase, migrations_json, version_body_with_migrations,
};
use blackbox::people::{administrator, alice, bob, carol, wanda};
use blackbox::postgres::{Platform, shared};
use blackbox::sharing::{add, assert_cannot_open, remove, user};
use blackbox::sql::Sql;
use blackbox::static_files::{File, put_file, static_member, version_with};
use blackbox::{Vm, wait};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, oneshot};

fn target() -> SocketAddr {
    let pg = shared();
    format!("{}:{}", pg.host(), pg.port()).parse().unwrap()
}

fn start(address: SocketAddr) -> Vm {
    let vm = empty(address);
    vm.api_as(&alice())
        .create_application("board")
        .expect_status(201);
    vm
}

fn empty(address: SocketAddr) -> Vm {
    let platform = Platform::on_address(shared(), Platform::fresh().name(), address);
    Vm::start(&admin::options().platform(&platform))
}

fn version(marker: &str, migrations: &[Migration]) -> Value {
    version_body_with_migrations(&marked_bundle(marker), &[], migrations)
}

fn served(vm: &Vm, marker: &str, number: u64) {
    let response = vm.get_as(&alice(), "board", "/");
    assert_served_by(vm, &response, "board", marker, number);
}

// Reuse the retention suite's Version body and migration helpers without
// depending on tests in another file.
fn static_version(marker: &str, migrations: &[Migration], file: &File) -> Value {
    let mut body = version_with(
        &marked_bundle(marker),
        &static_member("handler", std::slice::from_ref(file)),
    );
    body["migrations"] = migrations_json(migrations);
    body
}

#[test]
fn initial_version_lookup_refuses_the_expired_identity_regardless_of_replacement_files() {
    // Collect both answers before checking the refusal. A static-file error
    // in one case and an identity refusal in the other disclose inventory.
    let absent = delayed_inventory_lookup(Inventory::ControlOnly);
    let present = delayed_inventory_lookup(Inventory::WithRequestedFile);
    assert_eq!(
        (absent.status, absent.json()),
        (present.status, present.json()),
        "the old Version exposed a difference in the replacement's inventory"
    );
    for answer in [&absent, &present] {
        blackbox::assert_api_error(answer, 404, "not-found");
    }
}

#[derive(Clone, Copy)]
enum Inventory {
    ControlOnly,
    WithRequestedFile,
}

// The proxy outlives the scope. Release during unwinding too, before the
// scope tries to join the HTTP client waiting for this database request.
struct HeldInventory<'a>(&'a DbProxy);

impl Drop for HeldInventory<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn delayed_inventory_lookup(inventory: Inventory) -> blackbox::Response {
    // DbProxy disarms on the first matching chunk. Use a new one per case.
    let proxy = DbProxy::start(target());
    let vm = start(proxy.address());
    let api = vm.api_as(&alice());
    let sql = platform_sql(&vm);
    let identity = || {
        sql.value("SELECT id FROM applications WHERE name='board' AND expires_at IS NULL")
            .unwrap()
    };
    let original = identity();
    let file = File::new("old.txt", "the digest in the pending Version");
    let control = File::new("control.txt", "held by both replacements");
    put_file(&api, "board", &file.bytes).expect_status(201);
    // Retention may keep retired rows under a different name. Observe only
    // board, without refreshing sent_at or sending a digest to the proxy.
    let snapshot = || {
        sql.batch(
            "SELECT sha256, sent_at::text, xmin::text FROM static_files
             WHERE application_name='board' ORDER BY sha256 LIMIT 3",
        )
    };
    let staged = snapshot();
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0][0], Some(file.sha256()));
    let unprovisioned = || {
        assert!(
            sql.batch("SELECT application_id FROM own_databases")
                .is_empty()
        );
        assert!(blackbox::own_database::own_databases_of(vm.platform()).is_empty());
    };
    unprovisioned();

    // The verified Version carries Alice's Application id and a receipt.
    // Admission must retain that selected identity, including at the first
    // read of the static files.
    let stale = Migration::new("0000_stale", &["CREATE TABLE stale (id integer);"]);
    let body = static_version("stale", std::slice::from_ref(&stale), &file);
    let body = api.verified_version_body("board", &body);
    assert!(body["application_id"].as_i64().is_some_and(|id| id > 0));
    assert!(
        body["hosted_receipt"]
            .as_str()
            .is_some_and(|r| !r.is_empty())
    );
    let request = api
        .request("/v1/applications/board/versions")
        .method("POST")
        .json(&body)
        .timeout(Duration::from_secs(40));
    // Only this Version can send the digest now. The client-to-Postgres
    // chunk is held before forwarding; backend replies are never paused.
    proxy.arm(&file.sha256());
    let answer = thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        let held = HeldInventory(&proxy);
        assert!(
            wait::eventually_every(Duration::from_secs(5), Duration::from_millis(5), || {
                proxy.held() == 1
            }),
            "the initial digest request never reached the proxy"
        );
        assert!(!pending.is_finished());
        unprovisioned();
        expire_board(&vm, &sql);
        assert!(snapshot().is_empty(), "the original file survived expiry");
        api.create_application("board").expect_status(201);
        let replacement = identity();
        assert_ne!(original, replacement);
        put_file(&api, "board", &control.bytes).expect_status(201);
        let mut expected = vec![control.sha256()];
        if matches!(inventory, Inventory::WithRequestedFile) {
            put_file(&api, "board", &file.bytes).expect_status(201);
            expected.push(file.sha256());
        }
        expected.sort();
        let before = snapshot();
        // At most two digests are expected. The third row in the query
        // makes an extra file fail the count instead of going unnoticed.
        assert_eq!(before.len(), expected.len());
        for (row, digest) in before.iter().zip(&expected) {
            assert_eq!(row[0].as_ref(), Some(digest));
            assert!(row[1].as_ref().is_some_and(|sent| !sent.is_empty()));
        }
        assert!(api.versions("board").is_empty());
        unprovisioned();
        assert_eq!(proxy.held(), 1);
        assert!(!pending.is_finished(), "old Version ended before release");
        drop(held);
        let answer = pending.join().unwrap();

        // Include xmin to catch a rewrite even if sent_at was preserved.
        // Unchanged rows alone cannot rule out a read of another identity.
        assert_eq!(snapshot(), before, "old Version changed static inventory");
        assert_eq!(identity(), replacement);
        assert!(api.versions("board").is_empty());
        assert!(sql.batch("SELECT number FROM versions").is_empty());
        unprovisioned();
        vm.records_of(&answer).assert_no_application_code_ran();
        inactive(&vm);
        answer
    });

    // The same Contributor can publish the replacement's first Version,
    // using its control file and starting its own migration history at zero.
    let fresh = Migration::new("0000_fresh", &["CREATE TABLE fresh (id integer);"]);
    let body = static_version("fresh", std::slice::from_ref(&fresh), &control);
    api.send_version_verified("board", &body).expect_status(201);
    let db = OwnDatabase::find(vm.platform(), "board").unwrap();
    assert!(db.has_table("fresh"));
    assert!(!db.has_table("stale"));
    assert_eq!(api.versions("board").len(), 1);
    served(&vm, "fresh", 1);
    let response = vm.get_as(&alice(), "board", "/control.txt");
    assert_eq!(response.expect_status(200).body(), control.bytes.as_slice());
    answer
}

#[test]
fn restoring_the_original_identity_after_the_version_lookup_waits_can_finish() {
    let proxy = DbProxy::start(target());
    let vm = start(proxy.address());
    let api = vm.api_as(&alice());
    let sql = platform_sql(&vm);
    let original = sql
        .value("SELECT id FROM applications WHERE name='board' AND expires_at IS NULL")
        .unwrap();
    let file = File::new("old.txt", "kept through deletion and restoration");
    put_file(&api, "board", &file.bytes).expect_status(201);
    let migration = Migration::new("0000_restored", &["CREATE TABLE restored (id integer);"]);
    let body = static_version("restored", std::slice::from_ref(&migration), &file);
    let body = api.verified_version_body("board", &body);
    let request = api
        .request("/v1/applications/board/versions")
        .method("POST")
        .json(&body)
        .timeout(Duration::from_secs(40));
    proxy.arm(&file.sha256());
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        let held = HeldInventory(&proxy);
        assert!(
            wait::eventually_every(Duration::from_secs(5), Duration::from_millis(5), || {
                proxy.held() == 1
            }),
            "the initial digest request never reached the proxy"
        );
        assert!(!pending.is_finished());
        admin::delete(&api, "board");
        admin::restore(&vm, "board");
        assert_eq!(
            sql.value("SELECT id FROM applications WHERE name='board' AND expires_at IS NULL"),
            Some(original.clone())
        );
        assert_eq!(
            sql.value(&format!(
                "SELECT count(*) FROM static_files
                  WHERE application_name='board' AND sha256='{}'",
                file.sha256()
            )),
            Some("1".to_owned())
        );
        drop(held);
        let answer = pending.join().unwrap().expect_status(201).json();
        assert_eq!(answer["number"], 1);
        assert_eq!(
            sql.value("SELECT id FROM applications WHERE name='board' AND expires_at IS NULL"),
            Some(original)
        );
        let db = OwnDatabase::find(vm.platform(), "board").unwrap();
        assert!(db.has_table("restored"));
        assert_eq!(api.versions("board").len(), 1);
        served(&vm, "restored", 1);
        let response = vm.get_as(&alice(), "board", "/old.txt");
        assert_eq!(response.expect_status(200).body(), file.bytes.as_slice());
    });
}

#[test]
fn a_pending_migration_cannot_extend_the_replacements_identical_history() {
    let base = Migration::new("0000_base", &["CREATE TABLE base (id integer);"]);
    delayed_migration(Some(&[base]));
}

#[test]
fn first_provisioning_cannot_migrate_a_replacement() {
    delayed_migration(Some(&[]));
}

#[test]
fn first_provisioning_cannot_create_the_replacements_database() {
    delayed_migration(None);
}

// None leaves the replacement without a Version until after the old answer.
fn delayed_migration(replacement: Option<&[Migration]>) {
    let base = replacement.unwrap_or_default();
    let (old, fresh) = if base.is_empty() {
        ("0000_old", "0000_fresh")
    } else {
        ("0001_old", "0001_fresh")
    };
    let proxy = DbProxy::start(target());
    let vm = start(proxy.address());
    let api = vm.api_as(&alice());
    let sql = platform_sql(&vm);
    let original_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    // Read the catalog directly: an orphan has no Application to join to
    // and provisioning can leave a row without creating a physical database.
    let owners = || sql.batch("SELECT application_id FROM own_databases ORDER BY 1");
    if base.is_empty() {
        assert!(owners().is_empty());
    }
    if !base.is_empty() {
        api.send_version_verified("board", &version("original", base))
            .expect_status(201);
    }
    let file = File::new("old.txt", "only the delayed deployment lists this file");
    let stage = || {
        assert!(matches!(
            put_file(&api, "board", &file.bytes).status,
            200 | 201
        ));
    };
    stage();
    let mut history = base.to_vec();
    history.push(Migration::new(old, &["CREATE TABLE stale (id integer);"]));
    let mut body = version("stale", &history);
    body["static"] = static_member("handler", std::slice::from_ref(&file));
    let body = api.verified_version_body("board", &body);
    let request = api
        .request("/v1/applications/board/versions")
        .method("POST")
        .json(&body)
        .timeout(Duration::from_secs(40));
    // Staging is complete. The only request looking up this digest now is
    // the Version checking its files for the Application it has resolved.
    proxy.arm(&file.sha256());
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        assert!(wait::eventually_every(
            Duration::from_secs(5),
            Duration::from_millis(5),
            || proxy.held() == 1
        ));
        assert_eq!(
            OwnDatabase::find(vm.platform(), "board").is_some(),
            !base.is_empty()
        );
        expire_board(&vm, &sql);
        api.create_application("board").expect_status(201);
        stage();
        if let Some(migrations) = replacement {
            api.send_version_verified("board", &version("replacement", migrations))
                .expect_status(201);
            served(&vm, "replacement", 1);
        }
        let before = api.versions("board");
        let db = OwnDatabase::find(vm.platform(), "board");
        assert_eq!(db.is_some(), replacement.is_some());
        let record = || {
            db.as_ref()
                .map(|db| db.column("SELECT m::text FROM vm.migrations m ORDER BY 1"))
        };
        let applied = record();
        let provisioned = owners();
        if replacement.is_none() {
            assert!(provisioned.is_empty());
        }
        proxy.release();
        let answer = pending.join().unwrap();
        assert_eq!(
            owners(),
            provisioned,
            "deployment for expired Application {original_id} changed own_databases"
        );
        let after = OwnDatabase::find(vm.platform(), "board");
        assert_eq!(
            db.as_ref().map(|db| &db.name),
            after.as_ref().map(|db| &db.name),
            "old deployment changed provisioning (HTTP {})",
            answer.status
        );
        assert!(
            !after.as_ref().is_some_and(|db| db.has_table("stale")),
            "old deployment created stale (HTTP {})",
            answer.status
        );
        assert_eq!(record(), applied);
        assert_eq!(api.versions("board"), before);
        if replacement.is_some() {
            served(&vm, "replacement", 1);
        }
        assert_ne!(answer.status, 201);
    });
    let mut next = base.to_vec();
    next.push(Migration::new(fresh, &["CREATE TABLE fresh (id integer);"]));
    api.send_version_verified("board", &version("fresh", &next))
        .expect_status(201);
    let db = OwnDatabase::find(vm.platform(), "board").unwrap();
    assert!(db.has_table("fresh"));
    served(&vm, "fresh", if replacement.is_some() { 2 } else { 1 });
}

#[test]
fn a_late_successful_commit_reply_cannot_publish_over_a_replacement() {
    late_commit(Replacement::Serving, Reply::Deliver);
}

#[test]
fn a_late_commit_cannot_publish_the_first_version_of_a_replacement() {
    late_commit(Replacement::Empty, Reply::Deliver);
}

#[test]
fn a_late_commit_cannot_reclaim_a_released_name() {
    late_commit(Replacement::Absent, Reply::Deliver);
}

#[test]
fn losing_the_old_commit_reply_keeps_the_replacement_serving() {
    late_commit(Replacement::Serving, Reply::Lose);
}

#[derive(Clone, Copy)]
enum Reply {
    Deliver,
    Lose,
}

#[derive(Clone, Copy)]
enum Replacement {
    Absent,
    Empty,
    Serving,
}

fn inactive(vm: &Vm) {
    let response = vm.get_as(&alice(), "board", "/");
    response.expect_status(404);
    vm.records_of(&response).assert_no_application_code_ran();
}

fn late_commit(replacement: Replacement, reply: Reply) {
    let proxy = Replies::start(reply);
    let vm = start(proxy.address);
    let api = vm.api_as(&alice());
    api.send_bundle_verified("board", &marked_bundle("original"))
        .expect_status(201);
    let sql = platform_sql(&vm);
    sql.batch(
        "CREATE FUNCTION mark_old() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.number = 2 THEN RAISE NOTICE 'fixture-old-version-insert'; END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER fixture_insert AFTER INSERT ON versions
         FOR EACH ROW EXECUTE FUNCTION mark_old()",
    );
    let body = api.verified_version_body("board", &version("late", &[]));
    let request = api
        .request("/v1/applications/board/versions")
        .method("POST")
        .json(&body)
        .timeout(Duration::from_secs(40));
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        proxy
            .held
            .recv_timeout(Duration::from_secs(8))
            .expect("old COMMIT reply");
        assert!(sql.value("SELECT 1 FROM versions WHERE number=2").is_some());
        sql.batch("DROP TRIGGER fixture_insert ON versions");
        expire_board(&vm, &sql);
        let before = match replacement {
            Replacement::Serving => {
                api.create_with_bundle("board", &marked_bundle("replacement"));
                served(&vm, "replacement", 1);
                api.versions("board")
            }
            Replacement::Empty => {
                api.create_application("board").expect_status(201);
                inactive(&vm);
                Vec::new()
            }
            Replacement::Absent => {
                inactive(&vm);
                Vec::new()
            }
        };
        proxy.release.notify_one();
        let answer = pending.join().unwrap();
        match replacement {
            Replacement::Serving => served(&vm, "replacement", 1),
            Replacement::Empty => inactive(&vm),
            Replacement::Absent => {
                inactive(&vm);
                api.get_application("board").expect_status(404);
                api.create_application("board").expect_status(201);
                inactive(&vm);
            }
        }
        assert_eq!(api.versions("board"), before);
        match reply {
            Reply::Deliver => {
                answer.expect_status(201);
            }
            Reply::Lose => blackbox::assert_api_error(&answer, 503, "unavailable"),
        }
    });
    api.send_bundle_verified("board", &marked_bundle("fresh"))
        .expect_status(201);
    let number = match replacement {
        Replacement::Serving => 2,
        Replacement::Empty | Replacement::Absent => 1,
    };
    served(&vm, "fresh", number);
}

#[derive(Clone, Copy)]
enum Change {
    Create,
    Share,
    Contributor,
    Disable,
    Enable,
}

#[test]
fn late_sharing_cannot_change_replacement_access() {
    registry_change(Change::Share, Reply::Deliver, Identity::Replacement);
}

#[test]
fn late_contributors_cannot_change_replacement_access() {
    registry_change(Change::Contributor, Reply::Deliver, Identity::Replacement);
}

#[test]
fn late_disable_cannot_stop_replacement_requests() {
    registry_change(Change::Disable, Reply::Deliver, Identity::Replacement);
}

#[test]
fn late_enable_cannot_restart_a_disabled_replacement() {
    registry_change(Change::Enable, Reply::Deliver, Identity::Replacement);
}

#[test]
fn late_creation_cannot_replace_the_new_owner() {
    registry_change(Change::Create, Reply::Deliver, Identity::Replacement);
}

#[test]
fn late_creation_cannot_reclaim_the_released_name() {
    registry_change(Change::Create, Reply::Deliver, Identity::Released);
}

#[test]
fn lost_old_sharing_reply_keeps_replacement_access() {
    registry_change(Change::Share, Reply::Lose, Identity::Replacement);
}

#[test]
fn lost_old_contributor_reply_keeps_replacement_access() {
    registry_change(Change::Contributor, Reply::Lose, Identity::Replacement);
}

#[test]
fn lost_old_disable_reply_keeps_replacement_serving() {
    registry_change(Change::Disable, Reply::Lose, Identity::Replacement);
}

#[test]
fn lost_old_enable_reply_keeps_replacement_disabled() {
    registry_change(Change::Enable, Reply::Lose, Identity::Replacement);
}

#[test]
fn lost_creation_reply_keeps_the_new_owner() {
    registry_change(Change::Create, Reply::Lose, Identity::Replacement);
}

#[test]
fn lost_creation_can_be_read_and_deployed_on_the_same_id() {
    registry_change(Change::Create, Reply::Lose, Identity::Same);
}

#[test]
fn late_sharing_cannot_prevent_reading_back_an_unknown_replacement() {
    registry_change(Change::Share, Reply::Deliver, Identity::Unknown);
}

#[test]
fn late_contributors_cannot_prevent_reading_back_an_unknown_replacement() {
    registry_change(Change::Contributor, Reply::Deliver, Identity::Unknown);
}

#[test]
fn late_disable_cannot_prevent_reading_back_an_unknown_replacement() {
    registry_change(Change::Disable, Reply::Deliver, Identity::Unknown);
}

#[test]
fn delayed_and_lost_replies_on_the_same_id_apply_the_committed_change() {
    registry_change(Change::Create, Reply::Deliver, Identity::Same);
    for change in [
        Change::Share,
        Change::Contributor,
        Change::Disable,
        Change::Enable,
    ] {
        for reply in [Reply::Deliver, Reply::Lose] {
            registry_change(change, reply, Identity::Same);
        }
    }
}

#[test]
fn a_later_disable_on_the_same_id_wins_over_an_old_enable_reply() {
    for reply in [Reply::Deliver, Reply::Lose] {
        registry_change(Change::Enable, reply, Identity::NewerDisable);
    }
}

#[derive(Clone, Copy)]
enum Identity {
    Same,
    NewerDisable,
    Replacement,
    Unknown,
    Released,
}

fn registry_change(change: Change, reply: Reply, identity: Identity) {
    let proxy = Replies::start(reply);
    let vm = empty(proxy.address);
    let api = vm.api_as(&alice());
    let sql = platform_sql(&vm);
    if !matches!(change, Change::Create) {
        api.create_application("board").expect_status(201);
        api.send_bundle_verified("board", &marked_bundle("original"))
            .expect_status(201);
        // The replacement also commits a list change before read-back.
        // Advance the original list twice without leaving an extra member.
        if matches!(change, Change::Share | Change::Contributor) {
            let entry = [user("ada")];
            for edit in [add(&entry), remove(&entry)] {
                let answer = if matches!(change, Change::Share) {
                    api.change_sharing("board", &edit)
                } else {
                    api.change_contributors("board", &edit)
                };
                answer.expect_status(200);
            }
        }
        // Even after the replacement is deployed and disabled, the old
        // change has the higher generation.
        for _ in 0..2 {
            admin::disable_ok(&vm, "board");
            admin::enable_ok(&vm, "board");
        }
        if matches!(change, Change::Enable) {
            admin::disable_ok(&vm, "board");
        }
    }
    mark_registry(&sql);
    let admin = vm.api_as(&administrator());
    let request = match change {
        Change::Create => api
            .request("/v1/applications")
            .json(&json!({"name":"board"})),
        Change::Share => api
            .request("/v1/applications/board/sharing")
            .json(&add(&[user("bob")])),
        Change::Contributor => api
            .request("/v1/applications/board/contributors")
            .json(&add(&[user("bob")])),
        Change::Disable => admin
            .request("/v1/applications/board/disable")
            .json(&json!({})),
        Change::Enable => admin
            .request("/v1/applications/board/enable")
            .json(&json!({})),
    }
    .method("POST")
    .timeout(Duration::from_secs(40));
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        proxy
            .held
            .recv_timeout(Duration::from_secs(8))
            .expect("registry commit");
        let id = || {
            sql.value("SELECT id FROM applications WHERE name='board'")
                .unwrap()
        };
        let old = id();
        sql.batch("DROP TRIGGER fixture_registry ON applications");
        assert!(!pending.is_finished());
        if matches!(identity, Identity::NewerDisable) {
            admin::disable_ok(&vm, "board");
        }
        if matches!(
            identity,
            Identity::Released | Identity::Replacement | Identity::Unknown
        ) {
            if matches!(change, Change::Create) {
                // Discover a committed creation even before its caller hears back.
                api.create_application("board").expect_status(409);
            }
            expire_board(&vm, &sql);
        }
        let fresh = vm.api_as(&carol());
        let mut running = None;
        if matches!(identity, Identity::Replacement | Identity::Unknown) {
            fresh.create_application("board").expect_status(201);
            assert_ne!(id(), old);
            fresh
                .send_bundle_verified("board", &blackbox::fixture_bundle(admin::WAITS))
                .expect_status(201);
            if matches!(identity, Identity::Unknown) {
                // Lose the replacement's own successful commit on another
                // connection while the old successful answer remains held.
                sql.batch(
                    "CREATE FUNCTION lose_replacement() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN
                       RAISE NOTICE 'fixture-lose-replacement';
                       RETURN NEW;
                     END $$;
                     CREATE CONSTRAINT TRIGGER lose_replacement AFTER UPDATE ON applications
                     DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION lose_replacement()",
                );
                let lost = fresh.change_sharing("board", &add(&[user("wanda")]));
                blackbox::assert_api_error(&lost, 503, "unavailable");
                sql.batch("DROP TRIGGER lose_replacement ON applications");
                // A request here would trigger read-back before the old
                // answer arrives. Observe the loss through the log instead.
                assert!(
                    vm.records_of(&lost)
                        .of_event("application-unknown")
                        .iter()
                        .any(|r| r["application"] == "board")
                );
            } else if matches!(change, Change::Enable) {
                admin::disable_ok(&vm, "board");
            } else if matches!(change, Change::Disable) {
                let r = vm.request("board", "/plain?ms=1500").as_user(&carol());
                running = Some(scope.spawn(move || r.send()));
                assert!(wait::eventually_every(
                    Duration::from_secs(4),
                    Duration::from_millis(10),
                    || {
                        vm.records().iter().any(|r| {
                            r["event"] == "printed" && r["message"] == "waits: began /plain"
                        })
                    }
                ));
            }
            if matches!(reply, Reply::Lose) {
                // An unrelated lost reply must not make the replacement
                // unknown. Keep a read-back from concealing that mistake.
                sql.batch("BEGIN; SELECT id FROM applications WHERE name='board' FOR UPDATE");
            }
        }
        let check_unknown = matches!(identity, Identity::Same)
            && matches!(reply, Reply::Lose)
            && !matches!(change, Change::Create);
        if check_unknown {
            sql.batch("BEGIN; SELECT id FROM applications WHERE name='board' FOR UPDATE");
        }
        assert!(!pending.is_finished());
        proxy.release.notify_one();
        let answer = pending.join().unwrap();
        if check_unknown {
            let uncertain = vm.get_as(&alice(), "board", "/");
            uncertain.expect_status(503);
            assert!(uncertain.header("retry-after").is_some());
            sql.batch("ROLLBACK");
        }
        match identity {
            Identity::Same => match change {
                Change::Share | Change::Contributor => {
                    let response = vm.get_as(&bob(), "board", "/");
                    assert_served_by(&vm, &response, "board", "original", 1);
                    assert_eq!(
                        vm.api_as(&bob()).application("board")["contributor"],
                        matches!(change, Change::Contributor)
                    );
                }
                Change::Disable => admin::assert_disabled_plain(
                    &vm.get_as(&alice(), "board", "/"),
                    "board",
                    "same id",
                ),
                Change::Enable => served(&vm, "original", 1),
                Change::Create => {
                    assert_eq!(api.application("board")["contributor"], true);
                    assert_eq!(id(), old);
                    api.send_bundle_verified("board", &marked_bundle("fresh"))
                        .expect_status(201);
                    served(&vm, "fresh", 1);
                }
            },
            Identity::NewerDisable => admin::assert_disabled_plain(
                &vm.get_as(&alice(), "board", "/"),
                "board",
                "newer disable on same id",
            ),
            Identity::Released => {
                api.get_application("board").expect_status(404);
                inactive(&vm);
                fresh.create_application("board").expect_status(201);
                assert_ne!(id(), old);
                fresh
                    .send_bundle_verified("board", &marked_bundle("carol"))
                    .expect_status(201);
                let response = vm.get_as(&carol(), "board", "/");
                assert_served_by(&vm, &response, "board", "carol", 1);
                assert_cannot_open(&vm, &alice(), "board", "released creation");
            }
            Identity::Replacement | Identity::Unknown => {
                if matches!(identity, Identity::Unknown) {
                    // Wanda's entry exists only in the replacement's
                    // committed change, so success requires a fresh read.
                    vm.get_as(&wanda(), "board", "/plain?ms=1")
                        .expect_status(200);
                    assert_eq!(
                        vm.api_as(&wanda()).application("board")["contributor"],
                        false
                    );
                }
                let response = vm.get_as(&carol(), "board", "/plain?ms=1");
                let bob_response = matches!(change, Change::Share | Change::Contributor)
                    .then(|| vm.get_as(&bob(), "board", "/plain?ms=1"));
                if matches!(reply, Reply::Lose) {
                    sql.batch("ROLLBACK");
                }
                if let Some(running) = running {
                    running.join().unwrap().expect_status(200);
                }
                if let Some(bob_response) = bob_response {
                    assert_eq!(
                        (response.status, bob_response.status),
                        (200, 403),
                        "replacement owner Carol and old recipient Bob"
                    );
                }
                if matches!(change, Change::Enable) {
                    admin::assert_disabled_plain(&response, "board", "replacement");
                } else {
                    response.expect_status(200);
                }
                assert_eq!(fresh.application("board")["contributor"], true);
                if matches!(change, Change::Enable) {
                    admin::enable_ok(&vm, "board");
                }
                for outsider in [alice(), bob()] {
                    assert_cannot_open(&vm, &outsider, "board", "old access");
                    blackbox::assert_api_error(
                        &vm.api_as(&outsider).get_application("board"),
                        403,
                        "not-shared",
                    );
                }
                fresh
                    .change_sharing("board", &add(&[user("bob")]))
                    .expect_status(200);
                vm.get_as(&bob(), "board", "/plain?ms=1").expect_status(200);
            }
        }
        match (reply, change) {
            // A duplicate creation already discovered the original row.
            // Either creator can be the one to publish it first.
            (Reply::Deliver, Change::Create)
                if !matches!(identity, Identity::Same) && answer.status == 409 =>
            {
                blackbox::assert_api_error(&answer, 409, "name-taken");
            }
            (Reply::Deliver, Change::Create) => {
                answer.expect_status(201);
            }
            (Reply::Deliver, _) => {
                answer.expect_status(200);
            }
            (Reply::Lose, _) => blackbox::assert_api_error(&answer, 503, "unavailable"),
        }
    });
}

fn mark_registry(sql: &Sql) {
    sql.batch(
        "CREATE FUNCTION mark_registry() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           RAISE NOTICE 'fixture-registry';
           RETURN NEW;
         END $$;
         CREATE CONSTRAINT TRIGGER fixture_registry AFTER INSERT OR UPDATE ON applications
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION mark_registry()",
    );
}

#[test]
fn a_late_deletion_reply_cannot_stop_requests_started_after_restore() {
    deletion_reply(Reply::Deliver, AfterDeletion::Restored);
}

#[test]
fn losing_a_deletion_reply_cannot_stop_or_forget_the_restored_application() {
    deletion_reply(Reply::Lose, AfterDeletion::Restored);
}

#[test]
fn restore_keeps_an_earlier_disable_when_the_deletion_reply_is_late_or_lost() {
    for reply in [Reply::Deliver, Reply::Lose] {
        deletion_reply(reply, AfterDeletion::RestoredDisabled);
    }
}

#[test]
fn without_restore_a_late_or_lost_deletion_reply_stops_the_original_request() {
    for reply in [Reply::Deliver, Reply::Lose] {
        deletion_reply(reply, AfterDeletion::StillDeleted);
    }
}

#[test]
fn the_first_deletion_reply_arrives_after_two_restores() {
    deletion_reply(Reply::Deliver, AfterDeletion::RestoredTwice);
}

#[test]
fn the_first_deletion_reply_is_lost_after_two_restores() {
    deletion_reply(Reply::Lose, AfterDeletion::RestoredTwice);
}

#[derive(Clone, Copy)]
enum AfterDeletion {
    StillDeleted,
    Restored,
    RestoredDisabled,
    RestoredTwice,
}

fn waiting_request<'s>(
    scope: &'s thread::Scope<'s, '_>,
    vm: &Vm,
    path: &str,
    ms: u64,
) -> thread::ScopedJoinHandle<'s, blackbox::Response> {
    let request = vm
        .request("board", &format!("{path}?ms={ms}"))
        .as_user(&alice())
        .timeout(Duration::from_secs(15));
    let running = scope.spawn(move || request.send());
    let began = format!("waits: began {path}");
    vm.wait_for_record(&began, |r| r["event"] == "printed" && r["message"] == began);
    assert!(!running.is_finished(), "{path} already answered");
    running
}

fn assert_interrupted(running: thread::ScopedJoinHandle<'_, blackbox::Response>) {
    assert!(
        wait::eventually_every(admin::IN_FLIGHT_ALLOWED, Duration::from_millis(10), || {
            running.is_finished()
        }),
        "request still running after {:?}",
        admin::IN_FLIGHT_ALLOWED
    );
    let answer = running.join().unwrap();
    // A stop already signalled to running code may answer as a disable.
    // A fresh request to a deleted Application must separately give 404.
    if answer.status == 503 {
        admin::assert_disabled_plain(&answer, "board", "interrupted by deletion");
    } else {
        answer.expect_status(404);
    }
}

// Also release on assertion failure, before the scope joins the waiting client.
struct HeldDeletion<'a>(&'a Notify);

impl Drop for HeldDeletion<'_> {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

fn deletion_reply(reply: Reply, state: AfterDeletion) {
    let proxy = Replies::start(reply);
    let vm = start(proxy.address);
    let api = vm.api_as(&alice());
    api.send_bundle_verified("board", &blackbox::fixture_bundle(admin::WAITS))
        .expect_status(201);
    if matches!(state, AfterDeletion::RestoredDisabled) {
        admin::disable_ok(&vm, "board");
    }
    let sql = platform_sql(&vm);
    let id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    let restore = || {
        vm.api_as(&administrator())
            .post("/v1/admin/applications/board/restore", &json!({}))
            .expect_status(200);
        assert_eq!(
            sql.value("SELECT id FROM applications WHERE name='board' AND expires_at IS NULL")
                .as_ref(),
            Some(&id)
        );
    };
    let delete = api
        .request("/v1/applications/board/delete")
        .method("POST")
        .json(&json!({"confirm":"board"}))
        .timeout(Duration::from_secs(40));
    thread::scope(|scope| {
        let old = (!matches!(state, AfterDeletion::RestoredDisabled))
            .then(|| waiting_request(scope, &vm, "/before", 8000));
        mark_registry(&sql);
        let pending = scope.spawn(|| delete.send());
        proxy
            .held
            .recv_timeout(Duration::from_secs(8))
            .expect("deletion COMMIT reply");
        let held = HeldDeletion(&proxy.release);
        assert_eq!(
            sql.value("SELECT id FROM applications WHERE name='board' AND expires_at > now()")
                .as_ref(),
            Some(&id)
        );
        sql.batch("DROP TRIGGER fixture_registry ON applications");
        let settle = || {
            assert!(!pending.is_finished());
            drop(held);
            let answer = pending.join().unwrap();
            match reply {
                Reply::Deliver => {
                    answer.expect_status(200);
                }
                Reply::Lose => blackbox::assert_api_error(&answer, 503, "unavailable"),
            }
        };
        if matches!(state, AfterDeletion::StillDeleted) {
            settle();
            assert_interrupted(old.unwrap());
            inactive(&vm);
            blackbox::assert_api_error(&api.get_application("board"), 404, "not-found");
            return;
        }

        restore();
        if let Some(old) = old {
            assert_interrupted(old);
        }
        let delete_again = || {
            let middle = waiting_request(scope, &vm, "/next-deletion", 8000);
            delete.send().expect_status(200);
            assert_interrupted(middle);
            inactive(&vm);
        };
        if matches!(state, AfterDeletion::RestoredTwice) {
            api.change_sharing("board", &add(&[user("carol")]))
                .expect_status(200);
            api.change_contributors("board", &add(&[user("wanda")]))
                .expect_status(200);
        }
        let before = api.application("board");
        if matches!(state, AfterDeletion::RestoredTwice) {
            delete_again();
            restore();
        }
        let restored = (!matches!(state, AfterDeletion::RestoredDisabled))
            .then(|| waiting_request(scope, &vm, "/restored", 2500));
        // Block fallback read-back before the first writer learns its outcome.
        sql.batch("BEGIN; SELECT id FROM applications WHERE name='board' FOR UPDATE");
        if let Some(request) = &restored {
            assert!(!request.is_finished(), "/restored ended before release");
        }
        settle();
        let probe = vm.get_as(&alice(), "board", "/now");
        if let Some(request) = restored {
            probe.expect_status(200);
            if matches!(state, AfterDeletion::RestoredTwice) {
                vm.get_as(&carol(), "board", "/shared").expect_status(200);
                vm.get_as(&bob(), "board", "/denied").expect_status(403);
                vm.get_as(&wanda(), "board", "/contributor")
                    .expect_status(200);
            }
            let response = request.join().unwrap();
            assert_eq!(response.expect_status(200).json()["waited"], 2500);
        } else {
            admin::assert_disabled_plain(&probe, "board", "restored while disabled");
        }
        sql.batch("ROLLBACK");
        assert_eq!(api.application("board"), before);
        if matches!(state, AfterDeletion::RestoredTwice) {
            assert_eq!(
                vm.api_as(&wanda()).application("board")["contributor"],
                true
            );
            assert_eq!(
                vm.api_as(&carol()).application("board")["contributor"],
                false
            );
        }
        if matches!(state, AfterDeletion::Restored) {
            delete_again();
        }
    });
}

struct Replies {
    address: SocketAddr,
    held: std::sync::mpsc::Receiver<()>,
    release: Arc<Notify>,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Replies {
    fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let target = target();
        let (stop, mut done) = oneshot::channel();
        let (signal, held) = std::sync::mpsc::sync_channel(1);
        let release = Arc::new(Notify::new());
        let resume = Arc::clone(&release);
        let worker = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let mut connections = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        _ = &mut done => break,
                        Some(_) = connections.join_next() => (),
                        accepted = listener.accept(), if connections.len() < 64 => {
                            let (client, _) = accepted.unwrap();
                            connections.spawn(forward(client, target, signal.clone(), Arc::clone(&resume), reply));
                        }
                    }
                }
                connections.shutdown().await;
            });
        });
        Self {
            address,
            held,
            release,
            stop: Some(stop),
            worker: Some(worker),
        }
    }
}

impl Drop for Replies {
    fn drop(&mut self) {
        drop(self.stop.take());
        self.worker.take().unwrap().join().unwrap();
    }
}

async fn forward(
    mut client: TcpStream,
    target: SocketAddr,
    signal: std::sync::mpsc::SyncSender<()>,
    resume: Arc<Notify>,
    reply: Reply,
) -> io::Result<()> {
    let mut server = TcpStream::connect(target).await?;
    server.set_nodelay(true)?;
    client.set_nodelay(true)?;
    let (mut input, mut output) = client.split();
    let (mut replies, mut requests) = server.split();
    // The fixture uses cleartext Postgres. Read complete backend frames:
    // a NOTICE and a CommandComplete can each span several TCP reads.
    let downstream = async {
        let mut marked = false;
        let mut creation_reads = None;
        let mut lose_replacement = false;
        let mut body = Vec::new();
        loop {
            let tag = replies.read_u8().await?;
            let length = replies.read_u32().await?;
            if !(4..=1024 * 1024).contains(&length) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            body.resize(usize::try_from(length - 4).unwrap(), 0);
            replies.read_exact(&mut body).await?;
            if tag == b'N'
                && body.split(|b| *b == 0).any(|field| {
                    matches!(field, b"Mfixture-old-version-insert" | b"Mfixture-registry")
                })
            {
                marked = true;
            }
            if tag == b'N'
                && body
                    .split(|b| *b == 0)
                    .any(|field| field == b"Mfixture-lose-replacement")
            {
                lose_replacement = true;
            }
            if lose_replacement && tag == b'C' && body == b"COMMIT\0" {
                return Ok(());
            }
            // An implicit creation reaches idle before reading the new
            // Application in two SELECTs. Hold the last CommandComplete,
            // after both results are fixed. Explicit transactions instead
            // stop directly at COMMIT, before ReadyForQuery.
            if marked && tag == b'Z' && body == b"I" && creation_reads.is_none() {
                creation_reads = Some(0);
            }
            if tag == b'C'
                && body.starts_with(b"SELECT ")
                && let Some(n) = &mut creation_reads
            {
                *n += 1;
            }
            if marked && tag == b'C' && (body == b"COMMIT\0" || creation_reads == Some(2)) {
                marked = false;
                creation_reads = None;
                signal.try_send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(18), resume.notified()).await?;
                if matches!(reply, Reply::Lose) {
                    // Close only the marked connection before forwarding
                    // any byte of the successful CommandComplete.
                    return Ok(());
                }
            }
            output.write_u8(tag).await?;
            output.write_u32(length).await?;
            output.write_all(&body).await?;
        }
    };
    tokio::select! {
        result = tokio::io::copy(&mut input, &mut requests) => result.map(|_| ()),
        result = downstream => result,
    }
}

#[derive(Clone, Copy)]
enum VersionRead {
    List,
    One,
    Static,
}

fn committed_board(api: &blackbox::Api<'_>, marker: &str, file: &File) {
    api.create_application("board").expect_status(201);
    put_file(api, "board", &file.bytes).expect_status(201);
    let body = version_with(
        &marked_bundle(marker),
        &static_member("handler", std::slice::from_ref(file)),
    );
    api.send_version_verified("board", &body).expect_status(201);
}

fn stale_version_read(route: VersionRead) {
    let proxy = DbProxy::start(target());
    let vm = empty(proxy.address());
    let sql = platform_sql(&vm);
    let old_file = File::new("index.html", "old");
    let old_api = vm.api_as(&alice());
    committed_board(&old_api, "old", &old_file);
    let request = version_request(&old_api, route);
    // Each fresh fixture has not prepared these reads yet, so the proxy
    // sees the query's Parse bytes. The authorization query has answered
    // old; hold the Version query before Postgres executes it.
    proxy.arm(version_needle(route));
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        wait::until(
            "the stale reader waits before its second query",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || (proxy.held() > 0).then_some(()),
        );
        assert!(!pending.is_finished());
        expire_board(&vm, &sql);
        let fresh = vm.api_as(&carol());
        let new_file = File::new("index.html", "new");
        committed_board(&fresh, "new", &new_file);
        assert_eq!(
            fresh.get_version("board", 1).expect_status(200).json()["created_by"],
            "carol"
        );
        assert_eq!(
            fresh
                .get("/v1/applications/board/versions/1/static")
                .expect_status(200)
                .json()["files"][0]["sha256"],
            new_file.sha256()
        );
        proxy.release();
        let answer = pending.join().unwrap();
        blackbox::assert_api_error(&answer, 404, "not-found");
        assert_eq!(old_api.list_versions("board").status, 403);
        assert_eq!(
            fresh.list_versions("board").expect_status(200).json()["versions"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            fresh
                .get("/v1/applications/board/versions/1/static")
                .expect_status(200)
                .json()["files"][0]["sha256"],
            new_file.sha256()
        );
    });
}

#[test]
fn a_version_list_cannot_cross_into_a_replacement_while_authorized() {
    stale_version_read(VersionRead::List);
}

#[test]
fn one_version_cannot_cross_into_a_replacement_while_authorized() {
    stale_version_read(VersionRead::One);
}

#[test]
fn a_static_manifest_cannot_cross_into_a_replacement_after_its_version_reads() {
    stale_version_read(VersionRead::Static);
}

fn version_needle(route: VersionRead) -> &'static str {
    match route {
        VersionRead::List | VersionRead::One => "AS static_bytes",
        VersionRead::Static => "SELECT a.id, v.not_found FROM applications a",
    }
}

fn version_request(api: &blackbox::Api<'_>, route: VersionRead) -> blackbox::Request {
    match route {
        VersionRead::List => api.request("/v1/applications/board/versions"),
        VersionRead::One => api.request("/v1/applications/board/versions/1"),
        VersionRead::Static => api.request("/v1/applications/board/versions/1/static"),
    }
}

#[derive(Clone, Copy)]
enum Survival {
    Restored,
    Deleted,
}

fn same_application_version_read(route: VersionRead, outcome: Survival) {
    let proxy = DbProxy::start(target());
    let vm = empty(proxy.address());
    let old_file = File::new("index.html", "old");
    let old_api = vm.api_as(&alice());
    committed_board(&old_api, "old", &old_file);
    let request = version_request(&old_api, route);
    proxy.arm(version_needle(route));
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        wait::until(
            "the same-owner reader waits for its Version query",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || (proxy.held() > 0).then_some(()),
        );
        old_api
            .post(
                "/v1/applications/board/delete",
                &json!({"confirm": "board"}),
            )
            .expect_status(200);
        if matches!(outcome, Survival::Restored) {
            vm.api_as(&administrator())
                .post("/v1/admin/applications/board/restore", &json!({}))
                .expect_status(200);
        }
        proxy.release();
        let answer = pending.join().unwrap();
        if matches!(outcome, Survival::Deleted) {
            blackbox::assert_api_error(&answer, 404, "not-found");
            return;
        }
        let json = answer.expect_status(200).json();
        match route {
            VersionRead::List => assert_eq!(json["versions"][0]["created_by"], "alice"),
            VersionRead::One => assert_eq!(json["created_by"], "alice"),
            VersionRead::Static => {
                assert_eq!(json["files"][0]["sha256"], old_file.sha256());
            }
        }
    });
}

#[test]
fn restoring_the_same_application_preserves_version_and_static_reads() {
    for route in [VersionRead::List, VersionRead::One, VersionRead::Static] {
        same_application_version_read(route, Survival::Restored);
    }
}

#[test]
fn deleting_without_a_replacement_does_not_serve_the_pending_version_read() {
    for route in [VersionRead::List, VersionRead::One, VersionRead::Static] {
        same_application_version_read(route, Survival::Deleted);
    }
}

#[test]
fn a_static_manifest_holds_its_application_while_deletion_waits() {
    let proxy = DbProxy::start(target());
    let vm = empty(proxy.address());
    let sql = platform_sql(&vm);
    let old_file = File::new("index.html", "old");
    let old_api = vm.api_as(&alice());
    committed_board(&old_api, "old", &old_file);
    let request = version_request(&old_api, VersionRead::Static);
    // The Version read has finished. Hold the manifest query by id before
    // Postgres runs it, and try to delete the same Application meanwhile.
    proxy.arm("size FROM version_static_files");
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        wait::until(
            "the manifest holds its file query",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || (proxy.held() > 0).then_some(()),
        );
        let cleanup = scope.spawn(|| {
            let state = platform_sql(&vm);
            expire_board(&vm, &state);
        });
        wait::until(
            "deletion waits for the manifest's application read",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || sql.value("SELECT 1 FROM pg_locks WHERE NOT granted LIMIT 1"),
        );
        proxy.release();
        let response = pending.join().unwrap();
        let manifest = response.expect_status(200).json();
        assert_eq!(manifest["files"][0]["sha256"], old_file.sha256());
        cleanup.join().unwrap();
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='board'")
                .is_none()
        );
    });
}
