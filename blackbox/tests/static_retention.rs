//! Static files at creation, deletion and release of an Application name.
//! Each disposable installation sees at most a few 2 MiB transfers while red.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Duration;

use blackbox::admin::{expire_board, platform_sql, start};
use blackbox::api::marked_bundle;
use blackbox::people::{administrator, alice, bob};
use blackbox::sharing::{add, remove, user};
use blackbox::sql::Sql;
use blackbox::static_files::{
    File, assert_file_answer, missing, missing_of, pattern, put_file, seed_many_static,
    static_member, version_with,
};
use blackbox::{Api, Response, User, Vm, assert_api_error, wait};
use serde_json::json;

const APP: &str = "board";

fn large() -> File {
    File::new("large.bin", pattern(2 * 1024 * 1024 + 1))
}

fn upload(api: &Api<'_>, file: &File, status: u16) {
    assert_eq!(
        put_file(api, APP, &file.bytes).expect_status(status).json(),
        json!({"sha256":file.sha256(),"size":file.bytes.len()})
    );
}

fn list_in_version(api: &Api<'_>, files: &[File]) -> Response {
    api.send_version_verified(
        APP,
        &version_with(&marked_bundle("files"), &static_member("handler", files)),
    )
}

fn use_files(vm: &Vm, creator: &User, files: &[File]) {
    let api = vm.api_as(creator);
    assert!(missing_of(&api, APP, files).is_empty());
    list_in_version(&api, files).expect_status(201);
    api.share_with_everyone(APP);
    for file in files {
        let answer = vm.get_as(creator, APP, &format!("/{}", file.path));
        assert_file_answer(&answer, file, &file.path);
    }
}

#[test]
fn a_free_names_empty_and_multi_piece_files_survive_restart_and_creation_by_the_sender() {
    let vm = start();
    let sender = vm.api_as(&alice());
    let files = [File::new("empty.txt", ""), large()];
    let digests = files.each_ref().map(File::sha256);
    assert_eq!(missing_of(&sender, APP, &files), digests);
    for file in &files {
        upload(&sender, file, 201);
        upload(&sender, file, 200);
    }
    assert!(missing_of(&sender, APP, &files).is_empty());
    assert_eq!(missing_of(&sender, "elsewhere", &files), digests);
    let vm = vm.restart();
    let sender = vm.api_as(&alice());
    assert!(missing_of(&sender, APP, &files).is_empty());
    sender.create_application(APP).expect_status(201);
    use_files(&vm, &alice(), &files);
}

#[test]
fn another_creator_can_use_the_digest_and_only_contributors_can_check_or_upload() {
    let vm = start();
    let sender = vm.api_as(&alice());
    let creator = vm.api_as(&bob());
    let file = large();
    upload(&sender, &file, 201);
    assert!(missing_of(&creator, APP, std::slice::from_ref(&file)).is_empty());
    creator.create_application(APP).expect_status(201);
    assert_api_error(
        &missing(&sender, APP, &[file.sha256()]),
        403,
        "not-a-contributor",
    );
    assert_api_error(
        &put_file(&sender, APP, &file.bytes),
        403,
        "not-a-contributor",
    );
    assert_api_error(&put_file(&sender, APP, b"new"), 403, "not-a-contributor");
    use_files(&vm, &bob(), std::slice::from_ref(&file));
    creator
        .change_contributors(APP, &add(&[user(&alice().id)]))
        .expect_status(200);
    assert!(missing_of(&sender, APP, std::slice::from_ref(&file)).is_empty());
    upload(&sender, &file, 200);
}

fn delete_board(vm: &Vm) {
    vm.api_as(&alice())
        .post("/v1/applications/board/delete", &json!({"confirm":APP}))
        .expect_status(200);
}

fn restore_board(vm: &Vm) {
    vm.api_as(&administrator())
        .post("/v1/admin/applications/board/restore", &json!({}))
        .expect_status(200);
}

fn completed(vm: &Vm) -> [File; 2] {
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let files = [
        File::new("listed.txt", "listed"),
        File::new("unused.txt", "unused"),
    ];
    for file in &files {
        upload(&owner, file, 201);
    }
    list_in_version(&owner, &files[..1]).expect_status(201);
    files
}

#[test]
fn deletion_hides_both_operations_and_restore_keeps_even_unused_files() {
    let vm = start();
    let files = completed(&vm);
    delete_board(&vm);
    let new = File::new("new.txt", "during deletion");
    for who in [alice(), bob()] {
        let api = vm.api_as(&who);
        assert_api_error(
            &missing(&api, APP, &[files[0].sha256(), new.sha256()]),
            404,
            "not-found",
        );
        assert_api_error(&put_file(&api, APP, &new.bytes), 404, "not-found");
        assert_api_error(&put_file(&api, APP, &files[0].bytes), 404, "not-found");
    }
    restore_board(&vm);
    assert_eq!(
        missing_of(&vm.api_as(&alice()), APP, std::slice::from_ref(&new)),
        [new.sha256()]
    );
    use_files(&vm, &alice(), &files);
}

#[test]
fn release_forgets_listed_and_unused_files() {
    let vm = start();
    let files = completed(&vm);
    expire_board(&vm, &platform_sql(&vm));
    let next = vm.api_as(&bob());
    let digests = files.each_ref().map(File::sha256);
    assert_eq!(missing_of(&next, APP, &files), digests);
    next.create_application(APP).expect_status(201);
    assert_eq!(missing_of(&next, APP, &files), digests);
    for file in &files {
        assert_api_error(
            &list_in_version(&next, std::slice::from_ref(file)),
            422,
            "static-file-missing",
        );
    }
}

#[test]
fn a_released_name_accepts_a_fresh_upload_before_recreation() {
    let vm = start();
    let [fresh, _] = completed(&vm);
    expire_board(&vm, &platform_sql(&vm));
    let next = vm.api_as(&bob());
    upload(&next, &fresh, 201);
    next.create_application(APP).expect_status(201);
    use_files(&vm, &bob(), &[fresh]);
}

struct Transfer {
    socket: TcpStream,
    last: u8,
}

impl Transfer {
    fn begin(vm: &Vm, who: &User, file: &File) -> Self {
        let timeout = Duration::from_secs(10);
        let mut socket = TcpStream::connect_timeout(&vm.address(), timeout).unwrap();
        socket.set_read_timeout(Some(timeout)).unwrap();
        socket.set_write_timeout(Some(timeout)).unwrap();
        write!(socket, "PUT /v1/applications/{APP}/static/files/{} HTTP/1.1\r\nHost: {}\r\nx-vm-stand-in-user: {}\r\nContent-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
            file.sha256(), vm.api_host(), who.id, file.bytes.len()).unwrap();
        let head = blackbox::http::read_head_lossy(&mut socket);
        assert!(
            head.starts_with(b"HTTP/1.1 100 "),
            "{}",
            String::from_utf8_lossy(&head)
        );
        let (&last, prefix) = file.bytes.split_last().unwrap();
        socket.write_all(prefix).unwrap();
        Self { socket, last }
    }

    fn staged(vm: &Vm, who: &User, file: &File) -> Self {
        // Synchronize on committed data, independent of the choice of table
        // for free names. Each rig starts without any static files.
        let sql = platform_sql(vm);
        let probe = format!(
            "SELECT COALESCE(sum(octet_length(bytes)),0)::bigint
               FROM static_file_pieces
              WHERE application_name = '{APP}' AND sha256 = '{}' AND upload <> 0",
            file.sha256()
        );
        let expected = i64::try_from(file.bytes.len() - 1).unwrap();
        assert_eq!(sql.value(&probe), Some("0".to_owned()));
        let pending = Self::begin(vm, who, file);
        // Every byte but the final one is committed before a test changes
        // the name. Otherwise a later piece can race the change.
        wait::until(
            "all bytes before the withheld last byte",
            Duration::from_secs(10),
            Duration::from_millis(20),
            || {
                sql.value(&probe)
                    .and_then(|seen| seen.parse::<i64>().ok())
                    .filter(|seen| *seen == expected)
            },
        );
        pending
    }

    fn finish(mut self) -> Response {
        self.socket.write_all(&[self.last]).unwrap();
        let mut raw = String::new();
        self.socket
            .take(64 * 1024)
            .read_to_string(&mut raw)
            .unwrap();
        Response::parse_for_tests(&raw)
    }
}

fn cannot_publish(api: &Api<'_>, transfer: Transfer, file: &File) {
    let response = transfer.finish();
    // The contract does not specify a status for a changed destination.
    assert!(response.status >= 400, "{}", response.describe());
    assert_eq!(
        missing_of(api, APP, std::slice::from_ref(file)),
        [file.sha256()]
    );
    assert_api_error(
        &list_in_version(api, std::slice::from_ref(file)),
        422,
        "static-file-missing",
    );
}

#[test]
fn a_denied_missing_check_does_not_extend_an_unused_files_lifetime() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let file = File::new("unused.txt", "unused");
    upload(&owner, &file, 201);

    // The only file in this disposable installation is well inside its hour.
    let sql = platform_sql(&vm);
    let before = sql
        .value("UPDATE static_files SET sent_at = now() - interval '20 minutes' RETURNING sent_at")
        .expect("one unused file");
    assert_api_error(
        &missing(&vm.api_as(&bob()), APP, &[file.sha256()]),
        403,
        "not-a-contributor",
    );
    assert_eq!(sql.value("SELECT sent_at FROM static_files"), Some(before));
}

#[test]
fn taking_a_name_stops_even_the_creators_own_pending_upload() {
    let vm = start();
    let file = large();
    let pending = Transfer::staged(&vm, &alice(), &file);
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    cannot_publish(&owner, pending, &file);
}

#[test]
fn a_name_becoming_free_again_does_not_revive_an_old_free_name_upload() {
    let vm = start();
    let file = File::new("one.txt", "x");
    // Withhold the only byte after 100 Continue: no staged piece can
    // identify this transfer when the name is taken and released.
    let pending = Transfer::begin(&vm, &alice(), &file);
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    expire_board(&vm, &platform_sql(&vm));
    let response = pending.finish();
    assert!(response.status >= 400, "{}", response.describe());
    assert_eq!(
        missing_of(&owner, APP, std::slice::from_ref(&file)),
        [file.sha256()]
    );
    upload(&owner, &file, 201);
    owner.create_application(APP).expect_status(201);
    use_files(&vm, &alice(), &[file]);
}

#[test]
fn release_and_recreation_by_the_same_user_stop_an_old_transfer() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let file = large();
    let pending = Transfer::staged(&vm, &alice(), &file);
    expire_board(&vm, &platform_sql(&vm));
    owner.create_application(APP).expect_status(201);
    cannot_publish(&owner, pending, &file);
}

#[test]
fn a_transfer_finishing_while_deleted_cannot_supply_the_restored_application() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let file = large();
    let pending = Transfer::staged(&vm, &alice(), &file);
    delete_board(&vm);
    assert_api_error(&pending.finish(), 404, "not-found");
    restore_board(&vm);
    assert_eq!(
        missing_of(&owner, APP, std::slice::from_ref(&file)),
        [file.sha256()]
    );
}

#[test]
fn a_still_authorized_contributor_can_finish_after_restore_of_the_same_application() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    owner
        .change_contributors(APP, &add(&[user(&bob().id)]))
        .expect_status(200);
    let file = large();
    let pending = Transfer::staged(&vm, &bob(), &file);
    delete_board(&vm);
    restore_board(&vm);
    pending.finish().expect_status(201);
    use_files(&vm, &alice(), &[file]);
}

fn staged_pieces(sql: &Sql, file: &File) -> usize {
    sql.value(&format!(
        "SELECT count(*) FROM static_file_pieces
          WHERE application_name = '{APP}' AND sha256 = '{}' AND upload <> 0",
        file.sha256()
    ))
    .expect("staged piece count")
    .parse()
    .unwrap()
}

#[test]
fn revocation_stops_a_pending_upload_and_removes_only_its_staged_pieces() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let entry = [user(&bob().id)];
    owner
        .change_contributors(APP, &add(&entry))
        .expect_status(200);
    let file = large();
    let other = File::new("other.bin", pattern(4 * 1024 * 1024 + 1));
    let pending = Transfer::staged(&vm, &bob(), &file);
    let keeping = Transfer::staged(&vm, &alice(), &other);
    let sql = platform_sql(&vm);
    assert!(staged_pieces(&sql, &file) > 0);
    assert!(staged_pieces(&sql, &other) > 0);
    owner
        .change_contributors(APP, &remove(&entry))
        .expect_status(200);
    assert_api_error(&pending.finish(), 403, "not-a-contributor");
    assert_eq!(staged_pieces(&sql, &file), 0, "revoked upload still staged");
    assert!(
        staged_pieces(&sql, &other) > 0,
        "another upload lost its pieces"
    );
    assert_eq!(
        missing_of(&owner, APP, std::slice::from_ref(&file)),
        [file.sha256()]
    );
    keeping.finish().expect_status(201);
    assert_eq!(staged_pieces(&sql, &other), 0);
    use_files(&vm, &alice(), &[other]);
}

#[test]
fn unchanged_destination_accepts_a_new_file_and_a_duplicate() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let file = large();
    Transfer::staged(&vm, &alice(), &file)
        .finish()
        .expect_status(201);
    Transfer::begin(&vm, &alice(), &file)
        .finish()
        .expect_status(200);
    use_files(&vm, &alice(), &[file]);
}

#[test]
fn revocation_stops_a_pending_duplicate() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let file = large();
    upload(&owner, &file, 201);
    let entry = [user(&bob().id)];
    owner
        .change_contributors(APP, &add(&entry))
        .expect_status(200);
    // A duplicate may consume the body without staging a second copy.
    let pending = Transfer::begin(&vm, &bob(), &file);
    owner
        .change_contributors(APP, &remove(&entry))
        .expect_status(200);
    assert_api_error(&pending.finish(), 403, "not-a-contributor");
    assert_eq!(staged_pieces(&platform_sql(&vm), &file), 0);
    use_files(&vm, &alice(), &[file]);
}
// ---- static cleanup at expiry: draft additions for static_retention.rs ----

fn static_rows_at(sql: &Sql, name: &str, digest: &str) -> (i64, i64) {
    let count = |table: &str| -> i64 {
        sql.value(&format!(
            "SELECT count(*) FROM {table}
              WHERE application_name = '{name}' AND sha256 = '{digest}'"
        ))
        .unwrap_or_else(|| panic!("{table} count"))
        .parse()
        .unwrap()
    };
    (count("static_files"), count("static_file_pieces"))
}

fn static_total_at(sql: &Sql, name: &str) -> (i64, i64) {
    let count = |table: &str| -> i64 {
        sql.value(&format!(
            "SELECT count(*) FROM {table} WHERE application_name = '{name}'"
        ))
        .unwrap_or_else(|| panic!("{table} total"))
        .parse()
        .unwrap()
    };
    (count("static_files"), count("static_file_pieces"))
}

fn seed_isolated_static(sql: &Sql, name: &str, digest: &str) {
    sql.batch(&format!(
        "INSERT INTO static_files (application_name, sha256, size, sent_by)
           VALUES ('{name}', '{digest}', 1, 'alice');
         INSERT INTO static_file_pieces (application_name, sha256, upload, piece, bytes)
           VALUES ('{name}', '{digest}', 17, 0, decode('6b', 'hex'))"
    ));
}

#[test]
fn expiry_removes_only_the_retiring_applications_static_files_and_pieces() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let files = [
        File::new("listed.txt", "listed"),
        File::new("unused.txt", "unused"),
    ];
    for file in &files {
        upload(&owner, file, 201);
    }
    list_in_version(&owner, &files[..1]).expect_status(201);

    // Another Application has the same bytes and digest and a referencing
    // Version; expiry of board must not touch it.
    let neighbour = File::new("neighbour.txt", "listed");
    owner.create_application("neighbour").expect_status(201);
    put_file(&owner, "neighbour", &neighbour.bytes).expect_status(201);
    owner
        .send_version_verified(
            "neighbour",
            &version_with(
                &marked_bundle("neighbour"),
                &static_member("handler", std::slice::from_ref(&neighbour)),
            ),
        )
        .expect_status(201);

    // This upload is only staged (upload <> 0) when board expires.
    let staged_file = large();
    let pending = Transfer::staged(&vm, &alice(), &staged_file);

    let sql = platform_sql(&vm);
    let original_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    let retired = format!(":{original_id}:board");
    let isolated_name = ":999999:board";
    let isolated_digest = "e".repeat(64);
    seed_isolated_static(&sql, isolated_name, &isolated_digest);

    expire_board(&vm, &sql);
    let stale = pending.finish();
    assert!(stale.status >= 400, "{}", stale.describe());

    for file in [&files[0], &files[1], &staged_file] {
        let digest = file.sha256();
        for name in [APP, retired.as_str()] {
            assert_eq!(
                static_rows_at(&sql, name, &digest),
                (0, 0),
                "static rows of the retired Application remain at name {name}"
            );
        }
    }
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM version_static_files WHERE application_id={original_id}"
        ))
        .as_deref(),
        Some("0")
    );

    // Same-digest neighbour remains complete and usable.
    assert!(static_rows_at(&sql, "neighbour", &files[0].sha256()).1 > 0);
    assert_eq!(static_rows_at(&sql, "neighbour", &files[0].sha256()).0, 1);
    assert!(missing_of(&owner, "neighbour", std::slice::from_ref(&neighbour)).is_empty());
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM version_static_files v
               JOIN applications a ON a.id = v.application_id
              WHERE a.name='neighbour' AND v.sha256='{}'",
            files[0].sha256()
        ))
        .as_deref(),
        Some("1")
    );

    // Already-isolated rows are not part of this retirement.
    assert_eq!(
        static_rows_at(&sql, isolated_name, &isolated_digest),
        (1, 1)
    );

    // The released name starts empty and must not recover old files.
    let next = vm.api_as(&bob());
    next.create_application(APP).expect_status(201);
    let digests = files.each_ref().map(File::sha256);
    assert_eq!(missing_of(&next, APP, &files), digests);
}

#[test]
fn an_interrupted_static_cleanup_keeps_the_name_and_retries() {
    let vm = start();
    vm.api_as(&alice())
        .create_application(APP)
        .expect_status(201);
    let sql = platform_sql(&vm);
    seed_many_static(&sql, APP, &alice().id);
    let isolated_name = ":424242:board";
    let isolated_digest = "f".repeat(64);
    seed_isolated_static(&sql, isolated_name, &isolated_digest);
    sql.batch(
        "CREATE SEQUENCE fixture_static_attempt;
         CREATE FUNCTION fixture_refuse_static() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM nextval('fixture_static_attempt');
           RAISE EXCEPTION 'fixture: static cleanup interrupted';
         END $$;
         CREATE TRIGGER fixture_refuse_static BEFORE DELETE ON static_files
         FOR EACH STATEMENT EXECUTE FUNCTION fixture_refuse_static()",
    );
    delete_board(&vm);
    sql.batch(
        "UPDATE applications SET expires_at = now() - interval '1 second'
          WHERE name='board' AND expires_at IS NOT NULL",
    );
    wait::until(
        "cleanup attempted to delete static files",
        Duration::from_secs(10),
        Duration::from_millis(20),
        || sql.value("SELECT 1 FROM fixture_static_attempt WHERE is_called"),
    );
    assert_api_error(
        &vm.api_as(&bob()).create_application(APP),
        409,
        "name-taken",
    );
    assert!(
        sql.value("SELECT 1 FROM applications WHERE name='board' AND retiring")
            .is_some(),
        "failed static cleanup released or lost the retiring Application"
    );
    assert!(
        static_total_at(&sql, APP).0 > 0,
        "static files were removed despite the failed cleanup"
    );
    sql.batch(
        "DROP TRIGGER fixture_refuse_static ON static_files;
         DROP FUNCTION fixture_refuse_static();
         DROP SEQUENCE fixture_static_attempt",
    );
    wait::until(
        "name released after static cleanup retry",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || sql.value("SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='board')"),
    );
    assert_eq!(static_total_at(&sql, APP), (0, 0));
    assert_eq!(
        static_total_at(&sql, isolated_name),
        (1, 1),
        "an already isolated static row was changed"
    );
    vm.api_as(&bob()).create_application(APP).expect_status(201);
}

#[test]
fn expiry_removes_static_rows_in_bounded_batches() {
    let vm = start();
    vm.api_as(&alice())
        .create_application(APP)
        .expect_status(201);
    let sql = platform_sql(&vm);
    seed_many_static(&sql, APP, &alice().id);
    sql.batch(
        "CREATE TABLE fixture_static_batches (source text NOT NULL, amount integer NOT NULL);
         CREATE FUNCTION fixture_static_bound() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE n integer := (SELECT count(*) FROM removed);
         BEGIN
           IF n > 256 THEN
             RAISE EXCEPTION 'fixture: oversized static cleanup batch';
           END IF;
           INSERT INTO fixture_static_batches VALUES (TG_TABLE_NAME, n);
           RETURN NULL;
         END $$;
         CREATE TRIGGER fixture_bound_files AFTER DELETE ON static_files
           REFERENCING OLD TABLE AS removed FOR EACH STATEMENT
           EXECUTE FUNCTION fixture_static_bound();
         CREATE TRIGGER fixture_bound_pieces AFTER DELETE ON static_file_pieces
           REFERENCING OLD TABLE AS removed FOR EACH STATEMENT
           EXECUTE FUNCTION fixture_static_bound()",
    );
    expire_board(&vm, &sql);
    for (table, rows) in [("static_files", "300"), ("static_file_pieces", "450")] {
        assert_eq!(
            sql.value(&format!(
                "SELECT coalesce(sum(amount),0) FROM fixture_static_batches
                  WHERE source = '{table}'"
            ))
            .as_deref(),
            Some(rows),
            "rows were not removed from {table}"
        );
        let largest: i64 = sql
            .value(&format!(
                "SELECT coalesce(max(amount),0) FROM fixture_static_batches
                  WHERE source = '{table}'"
            ))
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            (1..=256).contains(&largest),
            "batch size for {table} was {largest}"
        );
    }
    assert_eq!(static_total_at(&sql, APP), (0, 0));
}

#[test]
fn an_expired_unclaimed_application_cannot_be_restored() {
    let vm = start();
    vm.api_as(&alice())
        .create_application(APP)
        .expect_status(201);
    let sql = platform_sql(&vm);
    sql.batch(
        "CREATE SEQUENCE fixture_claim_attempt;
         CREATE FUNCTION fixture_refuse_claim() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.retiring AND NOT OLD.retiring AND NEW.name = 'board' THEN
             PERFORM nextval('fixture_claim_attempt');
             RAISE EXCEPTION 'fixture: claim paused';
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER fixture_refuse_claim BEFORE UPDATE ON applications
         FOR EACH ROW EXECUTE FUNCTION fixture_refuse_claim()",
    );
    delete_board(&vm);
    // Backdate while the worker's claim is refused by the fixture trigger:
    // the row is expired but still unclaimed, deterministically.
    sql.batch(
        "UPDATE applications SET expires_at = clock_timestamp() - interval '1 second'
          WHERE name='board' AND expires_at IS NOT NULL",
    );
    wait::until(
        "worker attempted to claim the expired Application",
        Duration::from_secs(10),
        Duration::from_millis(20),
        || sql.value("SELECT 1 FROM fixture_claim_attempt WHERE is_called"),
    );
    assert_eq!(
        sql.value(
            "SELECT count(*) FROM applications
              WHERE name='board' AND expires_at <= now() AND NOT retiring"
        )
        .as_deref(),
        Some("1")
    );
    assert_api_error(
        &vm.api_as(&administrator())
            .post(&format!("/v1/admin/applications/{APP}/restore"), &json!({})),
        404,
        "not-found",
    );
    assert_api_error(
        &vm.api_as(&bob()).create_application(APP),
        409,
        "name-taken",
    );
    sql.batch(
        "DROP TRIGGER fixture_refuse_claim ON applications;
         DROP FUNCTION fixture_refuse_claim();
         DROP SEQUENCE fixture_claim_attempt",
    );
    wait::until(
        "name released after the claim is allowed",
        Duration::from_secs(30),
        Duration::from_millis(20),
        || sql.value("SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='board')"),
    );
}

#[test]
fn an_existing_applications_zero_byte_staged_upload_cannot_publish_after_release_and_recreation() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let sql = platform_sql(&vm);
    let original_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .expect("the original Application");
    let file = File::new("one.txt", "x");
    // Withhold the only byte after 100 Continue. The upload belongs to the
    // existing Application, with no body byte sent and nothing staged.
    let pending = Transfer::begin(&vm, &alice(), &file);
    assert_eq!(staged_pieces(&sql, &file), 0);
    expire_board(&vm, &sql);
    owner.create_application(APP).expect_status(201);
    let recreated_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .expect("the recreated Application");
    assert_ne!(original_id, recreated_id);
    let response = pending.finish();
    assert!(response.status >= 400, "{}", response.describe());
    assert_eq!(
        missing_of(&owner, APP, std::slice::from_ref(&file)),
        [file.sha256()]
    );
    assert_eq!(
        static_rows_at(&sql, APP, &file.sha256()),
        (0, 0),
        "the recreated Application received static rows from the old upload"
    );
    let retired = format!(":{original_id}:{APP}");
    assert_eq!(
        static_rows_at(&sql, &retired, &file.sha256()),
        (0, 0),
        "the retired Application kept static rows of the old upload"
    );
}

#[test]
fn a_truncated_static_upload_does_not_publish_its_staged_bytes() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let piece_size = 256 * 1024;
    let file = File::new("cut.bin", pattern(piece_size + 1024));
    let digest = file.sha256();
    let timeout = Duration::from_secs(10);
    let mut socket = TcpStream::connect_timeout(&vm.address(), timeout).unwrap();
    socket.set_read_timeout(Some(timeout)).unwrap();
    socket.set_write_timeout(Some(timeout)).unwrap();
    write!(
        socket,
        "PUT /v1/applications/{APP}/static/files/{digest} HTTP/1.1\r\nHost: {}\r\nx-vm-stand-in-user: {}\r\nContent-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
        vm.api_host(),
        alice().id,
        file.bytes.len() + 1,
    )
    .unwrap();
    let head = blackbox::http::read_head_lossy(&mut socket);
    assert!(
        head.starts_with(b"HTTP/1.1 100 "),
        "{}",
        String::from_utf8_lossy(&head)
    );
    socket.write_all(&file.bytes).unwrap();
    let sql = platform_sql(&vm);
    wait::until(
        "a staged piece of the truncated upload",
        Duration::from_secs(10),
        Duration::from_millis(20),
        || (staged_pieces(&sql, &file) > 0).then_some(()),
    );
    // End the body after a committed piece but before the stated length.
    // The bytes sent so far already hash to the digest in the path, so only
    // the cut itself can keep them from being published.
    socket.shutdown(Shutdown::Write).unwrap();
    let mut raw = String::new();
    (&mut socket)
        .take(64 * 1024)
        .read_to_string(&mut raw)
        .unwrap();
    let response = Response::parse_for_tests(&raw);
    assert!(response.status >= 400, "{}", response.describe());
    assert_eq!(
        static_rows_at(&sql, APP, &digest).0,
        0,
        "a truncated upload published a static file"
    );
    assert_eq!(
        missing_of(&owner, APP, std::slice::from_ref(&file)),
        [digest]
    );
}

#[test]
fn an_unfinished_piece_older_than_an_hour_is_removed_by_the_next_static_request() {
    let vm = start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let listed = File::new("listed.txt", "listed");
    let fresh = File::new("fresh.txt", "fresh");
    for file in [&listed, &fresh] {
        upload(&owner, file, 201);
    }
    list_in_version(&owner, std::slice::from_ref(&listed)).expect_status(201);

    let unfinished = large();
    let pending = Transfer::staged(&vm, &alice(), &unfinished);
    let sql = platform_sql(&vm);
    assert!(staged_pieces(&sql, &unfinished) > 0);
    sql.batch(&format!(
        "UPDATE static_file_pieces SET staged_at = now() - interval '61 minutes'
          WHERE application_name = '{APP}' AND sha256 = '{}' AND upload <> 0",
        unfinished.sha256()
    ));

    let files = [listed, fresh, unfinished];
    assert_eq!(
        missing_of(&owner, APP, &files),
        [files[2].sha256()],
        "the sweep should remove only the old unfinished pieces"
    );
    assert_eq!(
        staged_pieces(&sql, &files[2]),
        0,
        "old unfinished pieces survived the static request"
    );
    assert_eq!(static_rows_at(&sql, APP, &files[2].sha256()), (0, 0));
    for file in &files[..2] {
        assert_eq!(
            static_rows_at(&sql, APP, &file.sha256()),
            (1, 1),
            "the sweep removed a live completed file"
        );
    }
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM version_static_files
              WHERE application_name = '{APP}' AND sha256 = '{}'",
            files[0].sha256()
        ))
        .as_deref(),
        Some("1"),
        "the sweep removed a Version's file reference"
    );

    let late = pending.finish();
    assert!(late.status >= 400, "{}", late.describe());
    assert_eq!(static_rows_at(&sql, APP, &files[2].sha256()), (0, 0));
}
