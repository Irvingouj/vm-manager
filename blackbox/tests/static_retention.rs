//! Static files at creation, deletion and release of an Application name.
//! Each disposable installation sees at most a few 2 MiB transfers while red.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use blackbox::admin::{expire_board, platform_sql, start};
use blackbox::api::marked_bundle;
use blackbox::people::{administrator, alice, bob};
use blackbox::sharing::{add, remove, user};
use blackbox::sql::Sql;
use blackbox::static_files::{
    File, assert_file_answer, missing, missing_of, pattern, put_file, static_member, version_with,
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
    api.send_version(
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
