//! A deploy verifies each static file again before sending it
//! (CONTRACT.md, "Static files: The command"). While the deploy is paused
//! after the Missing answer, the project file is changed, removed or
//! replaced by a symbolic link to a file holding the original bytes.

use std::os::unix::fs::symlink;

use blackbox::deploy::source_target;

use super::*;

const FILE_PATH: &str = "docs/read.txt";
const ORIGINAL: &[u8] = b"checked-bytes\n";
const SAME_LENGTH: &[u8] = b"mutated-bytes\n";
const LONGER: &[u8] = b"checked-bytes-and-more\n";
const SHORTER: &[u8] = b"short\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Unchanged,
    SameLength,
    Longer,
    Shorter,
    Gone,
    Symlink,
    DirectorySymlink,
}

impl Change {
    fn label(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::SameLength => "same-length",
            Self::Longer => "longer",
            Self::Shorter => "shorter",
            Self::Gone => "gone",
            Self::Symlink => "symlink",
            Self::DirectorySymlink => "directory-symlink",
        }
    }

    fn unreadable_allowed(self) -> bool {
        matches!(self, Self::Gone | Self::Symlink | Self::DirectorySymlink)
    }
}

#[test]
fn unchanged_static_bytes_are_verified_sent_and_stored() {
    run_static_read_case(Change::Unchanged);
}

#[test]
fn a_static_file_changed_to_the_same_length_after_checking_refuses_put() {
    run_static_read_case(Change::SameLength);
}

#[test]
fn a_static_file_grown_after_checking_refuses_put() {
    run_static_read_case(Change::Longer);
}

#[test]
fn a_static_file_shortened_after_checking_refuses_put() {
    run_static_read_case(Change::Shorter);
}

#[test]
fn a_static_file_removed_after_checking_refuses_put() {
    run_static_read_case(Change::Gone);
}

#[test]
fn a_static_file_replaced_by_a_link_to_its_bytes_after_checking_refuses_put() {
    run_static_read_case(Change::Symlink);
}

#[test]
fn a_static_file_beneath_a_linked_directory_after_checking_refuses_put() {
    run_static_read_case(Change::DirectorySymlink);
}

fn run_static_read_case(change: Change) {
    assert_eq!(ORIGINAL.len(), SAME_LENGTH.len());
    assert!(LONGER.len() > ORIGINAL.len());
    assert!(SHORTER.len() < ORIGINAL.len());

    let vm = admin::start();
    let id = {
        let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
        let created = owner.create_application(APP).expect_status(201).json();
        created["application_id"].as_i64().unwrap()
    };
    let original = File::new(FILE_PATH, ORIGINAL);
    let files = vec![original.clone()];
    let project = static_project(
        &format!("static-read-{}", change.label()),
        APP,
        Some(STATIC_PUBLIC),
        &files,
    );
    let authorization = Arc::new(OnceLock::new());
    let (paused, reached) = sync_channel(1);
    let (release, resume) = sync_channel(1);
    let trace = StaticRelay {
        authorization: Arc::clone(&authorization),
        pause: Pause::Missing,
        paused,
        resume,
    };
    let (proxy, machine, captured) = relay(&vm, Relay::Static(trace));
    let consent = source_target(&machine, &project.dir, None, &[]);
    let credential = machine.kept_credential(&vm);
    assert!(authorization.set(format!("Bearer {credential}")).is_ok());
    let path = project.dir.join("public").join(FILE_PATH);
    let dir = &project.dir;
    let (vm, run) = std::thread::scope(move |scope| {
        let cli = scope.spawn(move || {
            let run = deploy(&machine, dir, &approved(&consent));
            drop(proxy);
            run
        });
        reached
            .recv_timeout(DEPLOY_TIMEOUT)
            .expect("deploy did not ask which static files are missing");
        mutate(change, &path, dir);
        release.try_send(vm.address()).unwrap();
        (vm, cli.join().unwrap())
    });
    let events: Vec<Value> = captured.try_iter().collect();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let current = owner.application(APP);
    assert_eq!(
        current["application_id"], id,
        "the Application was replaced"
    );
    let digest = original.sha256();
    let fail = |what: &str| panic!("{what}\n{}\nevents: {events:?}", run.describe());
    let mut writes = events.iter();
    let source = writes
        .next()
        .unwrap_or_else(|| fail("missing the source publication"));
    assert_eq!(source["method"], "POST", "{events:?}");
    assert_eq!(source["path"], SOURCE, "{events:?}");
    assert_eq!(source["status"], 201, "{events:?}");
    assert_eq!(source["id"], id, "{events:?}");
    let missing = writes
        .next()
        .unwrap_or_else(|| fail("missing the static missing request"));
    assert_eq!(missing["method"], "POST", "{events:?}");
    assert_eq!(
        missing["path"],
        format!("{STATIC}/{id}/missing"),
        "{events:?}"
    );
    assert_eq!(missing["status"], 200, "{events:?}");
    assert_eq!(missing["query"], json!({"sha256":[digest]}), "{events:?}");
    if change == Change::Unchanged {
        let summary = run.ok_json();
        let upload = writes
            .next()
            .unwrap_or_else(|| fail("missing the static file PUT"));
        assert_eq!(upload["method"], "PUT", "{events:?}");
        assert_eq!(
            upload["path"],
            format!("{STATIC}/{id}/files/{digest}"),
            "{events:?}"
        );
        assert_eq!(upload["status"], 201, "{events:?}");
        assert_eq!(upload["digest"], digest, "{events:?}");
        let version = writes
            .next()
            .unwrap_or_else(|| fail("missing the Version request"));
        assert_eq!(version["method"], "POST", "{events:?}");
        assert_eq!(version["path"], VERSIONS, "{events:?}");
        assert_eq!(version["status"], 201, "{events:?}");
        assert_eq!(version["id"], id, "{events:?}");
        assert!(
            writes.next().is_none(),
            "unexpected follow-up write: {events:?}"
        );
        assert_eq!(
            summary["static"],
            json!({"files":1,"sent":1,"bytes_sent":original.bytes.len()}),
            "{summary}"
        );
        assert_eq!(owner.versions(APP).len(), 1);
        assert!(
            static_files::missing_of(&owner, APP, &files).is_empty(),
            "the unchanged file was not stored"
        );
        let listed = owner
            .get(&format!("{VERSIONS}/1/static"))
            .expect_status(200)
            .json();
        assert_eq!(listed["files"], json!([original.entry()]), "{listed}");
    } else {
        let message = run.json_error(1, "project-file");
        assert_changed_message(&message, FILE_PATH, change.unreadable_allowed());
        assert!(
            writes.next().is_none(),
            "unexpected follow-up write after {}: {events:?}",
            change.label()
        );
        assert!(
            events
                .iter()
                .all(|event| !(event["method"] == "PUT" && event["digest"] == digest)),
            "the checked digest was uploaded: {events:?}"
        );
        assert!(
            events
                .iter()
                .all(|event| !(event["method"] == "POST" && event["path"] == VERSIONS)),
            "a Version was requested: {events:?}"
        );
        assert!(owner.versions(APP).is_empty(), "a Version was stored");
        assert_eq!(
            static_files::missing_of(&owner, APP, &files),
            vec![digest],
            "the checked file was stored on the installation"
        );
    }
}

fn mutate(change: Change, path: &Path, project: &Path) {
    match change {
        Change::Unchanged => (),
        Change::SameLength => fs::write(path, SAME_LENGTH).unwrap(),
        Change::Longer => fs::write(path, LONGER).unwrap(),
        Change::Shorter => fs::write(path, SHORTER).unwrap(),
        Change::Gone => fs::remove_file(path).unwrap(),
        Change::Symlink => {
            let target = project.join("original-copy.txt");
            fs::write(&target, ORIGINAL).unwrap();
            fs::remove_file(path).unwrap();
            symlink("../../original-copy.txt", path).unwrap();
            assert!(fs::symlink_metadata(path).unwrap().file_type().is_symlink());
            assert_eq!(fs::read(&target).unwrap(), ORIGINAL);
        }
        Change::DirectorySymlink => {
            let replacement = project.join("replacement-docs");
            fs::create_dir_all(&replacement).unwrap();
            fs::write(replacement.join("read.txt"), ORIGINAL).unwrap();
            let directory = project.join("public/docs");
            fs::remove_dir_all(&directory).unwrap();
            symlink("../replacement-docs", &directory).unwrap();
            assert!(
                fs::symlink_metadata(&directory)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert!(
                fs::symlink_metadata(replacement.join("read.txt"))
                    .unwrap()
                    .file_type()
                    .is_file()
            );
            assert_eq!(fs::read(directory.join("read.txt")).unwrap(), ORIGINAL);
        }
    }
}

fn assert_changed_message(message: &str, path: &str, unreadable_allowed: bool) {
    assert!(
        message.contains(path),
        "expected the message to name {path:?}, got {message:?}"
    );
    let words = message.to_lowercase();
    let says_changed = words.contains("chang") && words.contains("check");
    let says_unreadable = words.contains("cannot be read")
        || words.contains("could not be read")
        || words.contains("unable to read")
        || words.contains("unreadable");
    let says_link = words.contains("symbolic link") || words.contains("symlink");
    assert!(
        says_changed || (unreadable_allowed && (says_unreadable || says_link)),
        "expected the message to say the file changed after it was checked, got {message:?}"
    );
}
