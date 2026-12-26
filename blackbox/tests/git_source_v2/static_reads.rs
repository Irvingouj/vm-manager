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

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalkChange {
    Grow,
    Shrink,
}

#[cfg(target_os = "linux")]
impl WalkChange {
    fn label(self) -> &'static str {
        match self {
            Self::Grow => "grow",
            Self::Shrink => "shrink",
        }
    }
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

#[cfg(target_os = "linux")]
#[test]
fn a_static_file_grown_after_the_folder_walk_is_refused_as_project_file() {
    walk::run_walk_change_case(WalkChange::Grow, LONGER);
}

#[cfg(target_os = "linux")]
#[test]
fn a_static_file_shrunk_after_the_folder_walk_is_refused_as_project_file() {
    walk::run_walk_change_case(WalkChange::Shrink, SHORTER);
}

#[cfg(target_os = "linux")]
mod walk {
    use std::fs;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::OwnedFd;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use blackbox::deploy::deploy_args;
    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
    use rustix::io::Errno;

    use super::*;

    const INOTIFY_FIRST: &str = "a-first.txt";
    const INOTIFY_TARGET: &str = "z-target.txt";
    const INOTIFY_MIDDLE_COUNT: usize = 10;
    const INOTIFY_MIDDLE_BYTES: usize = 64 * 1024;
    const MAX_WALK_EVENTS: usize = 64;
    const WALK_BOUND: Duration = Duration::from_secs(25);
    const MAX_WALK_ATTEMPTS: usize = 3;
    const WALK_ORIGINAL: &[u8] = b"short\noriginal-tail\n";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum InotifyEvent {
        FirstAccess,
        TargetModify,
        TargetOpen,
        Overflow,
        Ambiguous,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum WalkPhase {
        BeforeFirstAccess,
        FirstAccessSeen,
        Mutated,
        ModifySeen,
        Hit,
        Miss(&'static str),
    }

    fn advance(phase: &mut WalkPhase, event: InotifyEvent) {
        if matches!(phase, WalkPhase::Hit | WalkPhase::Miss(_)) {
            return;
        }
        let current = *phase;
        *phase = match (current, event) {
            (_, InotifyEvent::Overflow) => WalkPhase::Miss("inotify queue overflow"),
            (_, InotifyEvent::Ambiguous) => WalkPhase::Miss("ambiguous target event"),
            (WalkPhase::BeforeFirstAccess, InotifyEvent::FirstAccess) => WalkPhase::FirstAccessSeen,
            (WalkPhase::FirstAccessSeen, InotifyEvent::TargetModify) => {
                WalkPhase::Miss("target modified before the test's mutation")
            }
            (WalkPhase::Mutated, InotifyEvent::TargetModify) => WalkPhase::ModifySeen,
            (WalkPhase::ModifySeen, InotifyEvent::TargetModify) => WalkPhase::ModifySeen,
            (WalkPhase::BeforeFirstAccess, InotifyEvent::TargetModify) => {
                WalkPhase::Miss("target modified before first file access")
            }
            (WalkPhase::ModifySeen, InotifyEvent::TargetOpen) => WalkPhase::Hit,
            (WalkPhase::Mutated, InotifyEvent::TargetOpen) => {
                WalkPhase::Miss("target opened before the mutation's IN_MODIFY")
            }
            (WalkPhase::FirstAccessSeen, InotifyEvent::TargetOpen) => {
                WalkPhase::Miss("target opened before the test's mutation")
            }
            (WalkPhase::BeforeFirstAccess, InotifyEvent::TargetOpen) => {
                WalkPhase::Miss("target opened before first file access")
            }
            (
                WalkPhase::FirstAccessSeen | WalkPhase::Mutated | WalkPhase::ModifySeen,
                InotifyEvent::FirstAccess,
            ) => current,
            _ => WalkPhase::Miss("unexpected inotify event order"),
        };
    }

    struct WatchQueue {
        inotify: OwnedFd,
        first_wd: i32,
        target_wd: i32,
        phase: WalkPhase,
        events: usize,
    }

    impl WatchQueue {
        fn open(first: &Path, target: &Path) -> Self {
            let inotify = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
            let first_wd = inotify::add_watch(&inotify, first, WatchFlags::ACCESS).unwrap();
            let target_wd =
                inotify::add_watch(&inotify, target, WatchFlags::MODIFY | WatchFlags::OPEN)
                    .unwrap();
            assert_ne!(first_wd, target_wd, "duplicate watch descriptor");
            Self {
                inotify,
                first_wd,
                target_wd,
                phase: WalkPhase::BeforeFirstAccess,
                events: 0,
            }
        }

        fn drain(&mut self) {
            let Self {
                inotify,
                first_wd,
                target_wd,
                phase,
                events,
            } = self;
            let (first_wd, target_wd) = (*first_wd, *target_wd);
            let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 4096];
            let mut reader = inotify::Reader::new(&*inotify, &mut buf);
            loop {
                match reader.next() {
                    Ok(event) => {
                        *events += 1;
                        if *events > MAX_WALK_EVENTS {
                            *phase = WalkPhase::Miss("inotify event bound exceeded");
                            break;
                        }
                        let wd = event.wd();
                        let flags = event.events();
                        if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                            advance(phase, InotifyEvent::Overflow);
                        } else if wd == first_wd && flags.contains(ReadFlags::ACCESS) {
                            advance(phase, InotifyEvent::FirstAccess);
                        } else if wd == target_wd {
                            let modify = flags.contains(ReadFlags::MODIFY);
                            let open = flags.contains(ReadFlags::OPEN);
                            let event = if modify && open {
                                InotifyEvent::Ambiguous
                            } else if modify {
                                InotifyEvent::TargetModify
                            } else if open {
                                InotifyEvent::TargetOpen
                            } else {
                                continue;
                            };
                            advance(phase, event);
                        }
                        if matches!(phase, WalkPhase::Miss(_)) {
                            break;
                        }
                    }
                    Err(Errno::INTR) => continue,
                    Err(error) if error == Errno::AGAIN || error == Errno::WOULDBLOCK => break,
                    Err(_) => {
                        *phase = WalkPhase::Miss("inotify read failed");
                        break;
                    }
                }
            }
        }

        fn wait_for_first(&mut self, within: Duration) -> Result<(), String> {
            let last = blackbox::wait::poll_until(
                within,
                Duration::from_millis(1),
                || {
                    self.drain();
                    self.phase
                },
                |phase| *phase != WalkPhase::BeforeFirstAccess,
            );
            match last {
                WalkPhase::FirstAccessSeen => Ok(()),
                WalkPhase::Miss(reason) => Err(reason.to_owned()),
                other => Err(format!(
                    "the first file was not read within the bound: {other:?}"
                )),
            }
        }
    }

    struct WalkHit {
        vm: Vm,
        run: Run,
        events: Vec<Value>,
        id: i64,
    }

    pub(super) fn run_walk_change_case(change: WalkChange, changed: &[u8]) {
        assert_eq!(ORIGINAL.len(), SAME_LENGTH.len());
        assert!(LONGER.len() > ORIGINAL.len());
        assert!(SHORTER.len() < ORIGINAL.len());
        assert!(WALK_ORIGINAL.starts_with(SHORTER));
        assert!(LONGER.len() > WALK_ORIGINAL.len());
        let files = inotify_files();
        let mut names: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        let expected = names.clone();
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        assert_eq!(
            names, expected,
            "the fixture's files must be in bytewise order"
        );
        assert_eq!(names.first().copied(), Some(INOTIFY_FIRST));
        assert_eq!(names.last().copied(), Some(INOTIFY_TARGET));
        let mut misses = Vec::new();
        for attempt in 1..=MAX_WALK_ATTEMPTS {
            match run_walk_attempt(change, changed, attempt, &files) {
                Ok(hit) => {
                    assert_walk_hit(change, changed, hit);
                    return;
                }
                Err(reason) => misses.push(format!("attempt {attempt}: {reason}")),
            }
        }
        panic!(
            "no confirmed inotify fixture hit in {MAX_WALK_ATTEMPTS} attempts: {}",
            misses.join("; ")
        );
    }

    fn inotify_files() -> Vec<File> {
        let mut files = vec![File::new(INOTIFY_FIRST, "first file\n")];
        for index in 0..INOTIFY_MIDDLE_COUNT {
            files.push(File::new(
                &format!("m-{index:03}.txt"),
                static_files::pattern(INOTIFY_MIDDLE_BYTES + index),
            ));
        }
        files.push(File::new(INOTIFY_TARGET, WALK_ORIGINAL));
        files
    }

    impl WalkChange {
        fn mutate(self, target: &mut fs::File, changed: &[u8]) {
            match self {
                Self::Grow => {
                    target.seek(SeekFrom::Start(0)).unwrap();
                    target.write_all(changed).unwrap();
                }
                Self::Shrink => {
                    target
                        .set_len(u64::try_from(changed.len()).unwrap())
                        .unwrap();
                }
            }
        }
    }

    fn run_walk_attempt(
        change: WalkChange,
        changed: &[u8],
        attempt: usize,
        files: &[File],
    ) -> Result<WalkHit, String> {
        let vm = admin::start();
        let id = {
            let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
            let created = owner.create_application(APP).expect_status(201).json();
            created["application_id"].as_i64().unwrap()
        };
        let project = static_project(
            &format!("static-walk-{}-{attempt}", change.label()),
            APP,
            Some(STATIC_PUBLIC),
            files,
        );
        let first_path = project.dir.join("public").join(INOTIFY_FIRST);
        let target_path = project.dir.join("public").join(INOTIFY_TARGET);
        // Open the writable handle before adding watches and never reopen the
        // target: our mutation must produce IN_MODIFY, not IN_OPEN.
        let mut target_file = fs::OpenOptions::new()
            .write(true)
            .open(&target_path)
            .unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        for entry in fs::read_dir(project.dir.join("public")).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() && path != target_path {
                fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
        }
        target_file.set_modified(old).unwrap();
        git_ok(&project.dir, &["update-index", "--refresh"]);
        let authorization = Arc::new(OnceLock::new());
        let (paused, _reached) = sync_channel(1);
        let (_release, resume) = sync_channel(1);
        let trace = StaticRelay {
            authorization: Arc::clone(&authorization),
            pause: Pause::Never,
            paused,
            resume,
        };
        let (proxy, machine, captured) = relay(&vm, Relay::Static(trace));
        let consent = source_target(&machine, &project.dir, None, &[]);
        let credential = machine.kept_credential(&vm);
        assert!(authorization.set(format!("Bearer {credential}")).is_ok());
        let mut queue = WatchQueue::open(&first_path, &target_path);
        let dir = project.dir.to_str().unwrap().to_owned();
        let flags = approved(&consent);
        let args = deploy_args(&dir, &flags);
        let path = tool_path(&machine);
        let cwd = machine.cwd();
        let mut running = machine.spawn_into_files(&cwd, &args, &[("PATH", &path)]);
        let deadline = Instant::now() + WALK_BOUND;
        queue.wait_for_first(deadline.saturating_duration_since(Instant::now()))?;
        change.mutate(&mut target_file, changed);
        queue.phase = WalkPhase::Mutated;
        let left = deadline.saturating_duration_since(Instant::now());
        let (last_phase, _ended) = blackbox::wait::poll_until(
            left,
            Duration::from_millis(1),
            || {
                queue.drain();
                (queue.phase, running.has_ended())
            },
            |(phase, ended)| matches!(phase, WalkPhase::Hit | WalkPhase::Miss(_)) || *ended,
        );
        queue.phase = last_phase;
        if let WalkPhase::Miss(reason) = queue.phase {
            return Err(reason.to_owned());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let run = running.wait(left.max(Duration::from_millis(1)));
        if queue.phase != WalkPhase::Hit {
            queue.drain();
        }
        if let WalkPhase::Miss(reason) = queue.phase {
            return Err(reason.to_owned());
        }
        if queue.phase != WalkPhase::Hit {
            return Err("insufficient evidence: missing a target IN_MODIFY or IN_OPEN".to_owned());
        }
        assert!(
            queue.events <= MAX_WALK_EVENTS,
            "inotify event count exceeded the bound"
        );
        drop(proxy);
        let events: Vec<Value> = captured.try_iter().collect();
        Ok(WalkHit {
            vm,
            run,
            events,
            id,
        })
    }

    fn assert_walk_hit(change: WalkChange, changed: &[u8], hit: WalkHit) {
        let WalkHit {
            vm,
            run,
            events,
            id,
        } = hit;
        let message = run.json_error(1, "project-file");
        assert_preparation_change_message(&message, INOTIFY_TARGET);
        assert!(
            events.is_empty(),
            "{}: expected no Source publication, static PUT or Version, got {events:?}\n{}",
            change.label(),
            run.describe()
        );
        let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
        let current = owner.application(APP);
        assert_eq!(
            current["application_id"],
            id,
            "{}: the existing Application was replaced",
            change.label()
        );
        assert!(
            owner.versions(APP).is_empty(),
            "{}: a Version was stored",
            change.label()
        );
        let pushes = owner.get(PUSHES).expect_status(200).json();
        assert_eq!(
            pushes["pushes"],
            json!([]),
            "{}: a push was recorded: {pushes}",
            change.label()
        );
        let original = File::new(INOTIFY_TARGET, WALK_ORIGINAL);
        let changed_file = File::new(INOTIFY_TARGET, changed);
        let missing =
            static_files::missing_of(&owner, APP, &[original.clone(), changed_file.clone()]);
        assert_eq!(
            missing,
            vec![original.sha256(), changed_file.sha256()],
            "{}: a static file was stored on the installation",
            change.label()
        );
    }

    fn assert_preparation_change_message(message: &str, path: &str) {
        assert!(
            message.contains(path),
            "expected the message to name {path:?}, got {message:?}"
        );
        let words = message.to_lowercase();
        let says_changed_after_check = words.contains("chang") && words.contains("check");
        let says_size = words.contains("size") || words.contains("byte");
        assert!(
            says_changed_after_check || says_size,
            "expected the message to say the file changed after the folder walk, got {message:?}"
        );
    }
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
