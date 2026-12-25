//! The project's local state, `.vibe/local/`, as an outsider can see it
//! (CONTRACT.md, "The local loop: one request as a test User": "The
//! command", the paragraph of the three more ways it ends; "What a run
//! does", step 2; ticket "Local loop: run the Application on the Builder's
//! machine and send a request as a test User").
//!
//! A new project declaring nothing; each test warms it with one run first,
//! so that the private Postgres's data folder, `.vibe/local/postgres/`, is
//! there.

#[cfg(target_os = "linux")]
#[path = "local_state/held_postgres.rs"]
mod held_postgres;

#[cfg(target_os = "linux")]
use held_postgres::{HeldPostgres, postmaster_is_ready, resolves_to, wait_until_ready};

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blackbox::local::{Local, OUTSIDER, local_project};
use blackbox::tool::closed_address;

fn warm(local: &Local, dir: &Path) -> String {
    let requested = local.request_ok(dir, "/", OUTSIDER, &[]);
    assert_eq!(requested.status(), 200, "{}", requested.describe());
    requested.request_id()
}

fn assert_nothing_left(local: &Local, context: &str) {
    let left = local.processes_after(Duration::from_secs(5));
    assert!(
        left.is_empty(),
        "{context}: expected nothing the run started left running, found {left:#?}"
    );
}

/// A child of the test's own that does nothing for five minutes; killed
/// and reaped when dropped.
struct Bystander(Child);

impl Bystander {
    fn start() -> Self {
        Self(Command::new("sleep").arg("300").spawn().unwrap())
    }
    fn pid(&self) -> u32 {
        self.0.id()
    }
    fn still_running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Bystander {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

#[cfg(target_os = "linux")]
impl Bystander {
    /// The bystander working inside `dir`, so that Linux can see its
    /// working directory in the project's Postgres data folder.
    fn start_in(dir: &Path) -> Self {
        Self(
            Command::new("sleep")
                .arg("300")
                .current_dir(dir)
                .spawn()
                .unwrap(),
        )
    }
}

#[test]
fn a_stale_postmaster_pid_is_not_believed_and_the_process_it_names_is_left_alone() {
    let local = Local::new();
    let project = local_project(&local.machine, "stale-board", &[]);
    warm(&local, &project.dir);
    let data = project.dir.join(".vibe/local/postgres");
    assert!(data.is_dir(), "the harness's own check: {}", data.display());
    let mut bystander = Bystander::start();
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // The lines Postgres writes, naming a process that is not a Postgres
    // and a port nothing listens on: as a Postgres that is gone (the
    // machine switched off) leaves it, its number since given to another.
    let port = closed_address().port();
    fs::write(
        data.join("postmaster.pid"),
        format!(
            "{}\n{}\n{started}\n{port}\n\n127.0.0.1\n  1234567         0\nready   \n",
            bystander.pid(),
            data.display()
        ),
    )
    .unwrap();
    let requested = local.request_ok(&project.dir, "/", OUTSIDER, &[]);
    assert_eq!(
        requested.status(),
        200,
        "expected the stale file not believed and the run to go on\n{}",
        requested.describe()
    );
    assert!(
        bystander.still_running(),
        "expected the process the file named ({}) left alone: no process signalled on the word of a file",
        bystander.pid()
    );
    assert_nothing_left(&local, "after a stale postmaster.pid");
}

#[test]
fn vm_log_and_postgres_log_are_started_anew_by_every_run() {
    let local = Local::new();
    let project = local_project(&local.machine, "log-board", &[]);
    let vm_log = project.dir.join(".vibe/local/vibe.log");
    let postgres_log = project.dir.join(".vibe/local/postgres.log");
    let first = warm(&local, &project.dir);
    let after_first = fs::read_to_string(&vm_log).unwrap();
    assert!(
        after_first.contains(&first),
        "expected the program's log of the run, with the record of its request ({first}), in .vibe/local/vibe.log\n{after_first}"
    );
    let second = warm(&local, &project.dir);
    let after_second = fs::read_to_string(&vm_log).unwrap();
    assert!(
        after_second.contains(&second),
        "expected the second run's request ({second}) in vibe.log\n{after_second}"
    );
    assert!(
        !after_second.contains(&first),
        "expected vibe.log started anew: the first run's request ({first}) no longer in it\n{after_second}"
    );
    let words = fs::read_to_string(&postgres_log).unwrap();
    assert_eq!(
        words.matches("starting PostgreSQL").count(),
        1,
        "expected postgres.log started anew: one start in it after two runs\n{words}"
    );
}

#[test]
fn a_vm_local_that_is_not_a_folder_is_local_state() {
    let local = Local::new();
    let project = local_project(&local.machine, "plain-board", &[]);
    fs::create_dir_all(project.dir.join(".vibe")).unwrap();
    fs::write(project.dir.join(".vibe/local"), "not a folder\n").unwrap();
    let message = local
        .request(&project.dir, "/", OUTSIDER, &[])
        .json_error(1, "local-state");
    assert!(
        message.contains(".vibe/local") && message.to_lowercase().contains("remov"),
        "expected the message to say that removing .vibe/local/ starts the local databases anew, got {message:?}"
    );
    assert_nothing_left(&local, "local-state");
}

/// Fails unless `run` ended `local-state` (exit code `1`) as CONTRACT.md
/// says of a `.vibe/local/` that cannot be used ("The local loop: one request
/// as a test User", the three more ways it ends; "The local run on a busy
/// machine": only a failure of the private Postgres is `postgres-failed`):
/// the message names `.vibe/local` and says that removing it starts the local
/// databases anew, and the `error` has no `step` and no `cause`.
fn assert_local_state_not_postgres(run: &blackbox::tool::Run, context: &str) {
    let message = run.json_error(1, "local-state");
    assert!(
        message.contains(".vibe/local") && message.to_lowercase().contains("remov"),
        "{context}: expected the message to say that removing .vibe/local/ starts the local databases anew, got {message:?}"
    );
    let error = &run.json()["error"];
    for member in ["step", "cause"] {
        assert!(
            error.get(member).is_none(),
            "{context}: expected no `{member}` in a local-state error (not a failure of the private Postgres), got {error:#}"
        );
    }
}

/// A new project whose `.vibe/local/<name>` is made by `make` before its
/// first run.
fn project_with(local: &Local, name: &str, make: impl FnOnce(&Path)) -> blackbox::sdk::TempProject {
    let project = local_project(&local.machine, name, &[]);
    let dir = project.dir.join(".vibe/local");
    fs::create_dir_all(&dir).unwrap();
    make(&dir);
    project
}

#[test]
fn a_postgres_log_that_is_a_folder_is_local_state() {
    let local = Local::new();
    let project = project_with(&local, "log-folder-board", |dir| {
        fs::create_dir(dir.join("postgres.log")).unwrap();
    });
    let run = local.request(&project.dir, "/", OUTSIDER, &[]);
    assert_local_state_not_postgres(&run, "postgres.log a folder");
    assert_nothing_left(&local, "postgres.log a folder");
}

#[test]
fn a_postgres_data_folder_that_is_a_file_is_local_state() {
    let local = Local::new();
    let project = project_with(&local, "data-file-board", |dir| {
        fs::write(dir.join("postgres"), "not a folder\n").unwrap();
    });
    let run = local.request(&project.dir, "/", OUTSIDER, &[]);
    assert_local_state_not_postgres(&run, "postgres a file");
    assert_nothing_left(&local, "postgres a file");
}

#[test]
fn a_data_folder_without_postgres_data_that_cannot_be_made_anew_is_local_state() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let local = Local::new();
    let project = project_with(&local, "data-kept-board", |dir| {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let kept = dir.join("postgres").join("kept");
        fs::create_dir_all(&kept).unwrap();
        fs::write(kept.join("file"), "cannot be removed\n").unwrap();
    });
    let kept = project.dir.join(".vibe/local/postgres/kept");
    if fs::metadata(&kept).unwrap().uid() == 0 {
        eprintln!(
            "this test runs as root, for whom a folder of mode 0500 does not stop a removal: the case cannot be provoked here"
        );
        return;
    }
    // No PG_VERSION: no Postgres data yet. What `kept/` holds cannot be
    // removed, so the data folder cannot be made anew.
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o500)).unwrap();
    let run = local.request(&project.dir, "/", OUTSIDER, &[]);
    // Given back before anything is asserted, so that the test's folder can
    // be removed whatever the outcome.
    if kept.exists() {
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_local_state_not_postgres(&run, "a data folder that cannot be made anew");
    assert_nothing_left(&local, "a data folder that cannot be made anew");
}

#[test]
fn a_data_folder_left_without_postgres_data_by_a_failed_initdb_that_cannot_be_made_anew_is_local_state()
 {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let real = blackbox::local::local_postgres_bin();
    let probe = Local::new();
    let failing = blackbox::project::stand_ins(
        &probe.machine.root().join("failing-initdb"),
        &[
            ("postgres", &format!("exec '{real}/postgres' \"$@\"")),
            ("initdb", "echo 'a stand-in initdb that fails' >&2\nexit 1"),
            ("pg_ctl", &format!("exec '{real}/pg_ctl' \"$@\"")),
        ],
    );
    let local = Local::new().with_bin(failing.to_str().unwrap());
    let project = local_project(&local.machine, "initdb-failed-board", &[]);
    // A first run whose initdb fails: what a next run needs is left in
    // .vibe/local/, and no Postgres data.
    let first = local.request(&project.dir, "/", OUTSIDER, &[]);
    first.json_error(1, "postgres-failed");
    let error = &first.json()["error"];
    assert_eq!(
        error["step"].as_str(),
        Some("initdb"),
        "{}",
        first.describe()
    );
    assert_eq!(
        error["cause"].as_str(),
        Some("ended"),
        "{}",
        first.describe()
    );
    let local_dir = project.dir.join(".vibe/local");
    let data = local_dir.join("postgres");
    if !data.exists() {
        fs::create_dir(&data).unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert!(
        !data.join("PG_VERSION").exists(),
        "the harness's own check: no Postgres data after a failed initdb"
    );
    let kept = data.join("kept");
    fs::create_dir_all(&kept).unwrap();
    fs::write(kept.join("file"), "cannot be removed\n").unwrap();
    if fs::metadata(&kept).unwrap().uid() == 0 {
        eprintln!(
            "this test runs as root, for whom a folder of mode 0500 does not stop a removal: the case cannot be provoked here"
        );
        return;
    }
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o500)).unwrap();
    // The second run with the real programs.
    let run = local.request_with_env(
        &project.dir,
        "/",
        OUTSIDER,
        &[],
        &[("VIBE_LOCAL_POSTGRES_BIN", real.as_str())],
    );
    // Given back before anything is asserted.
    if kept.exists() {
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_local_state_not_postgres(
        &run,
        "a data folder a failed initdb left, that cannot be made anew",
    );
    assert_nothing_left(
        &local,
        "a data folder a failed initdb left, that cannot be made anew",
    );
}

#[test]
fn vm_dev_with_a_postgres_log_that_is_a_folder_is_local_state() {
    let local = Local::new();
    let project = project_with(&local, "dev-log-folder", |dir| {
        fs::create_dir(dir.join("postgres.log")).unwrap();
    });
    let dev =
        blackbox::dev::Dev::spawn_on_a_free_port(&local, &project.dir, "dev-log-folder", true);
    let run = dev.wait_end_trying_ports(Duration::from_secs(200));
    assert_local_state_not_postgres(&run, "vibe dev, postgres.log a folder");
    assert_nothing_left(&local, "vibe dev, postgres.log a folder");
}

#[test]
fn a_private_postgres_that_does_not_start_is_postgres_failed_naming_its_log() {
    let local = Local::new();
    let project = local_project(&local.machine, "broken-board", &[]);
    warm(&local, &project.dir);
    let mut conf = fs::OpenOptions::new()
        .append(true)
        .open(project.dir.join(".vibe/local/postgres/postgresql.conf"))
        .unwrap();
    conf.write_all(b"\nthis is not a setting at all\n").unwrap();
    drop(conf);
    let message = local
        .request(&project.dir, "/", OUTSIDER, &[])
        .json_error(1, "postgres-failed");
    assert!(
        message.contains(".vibe/local/postgres.log"),
        "expected the message to name .vibe/local/postgres.log, got {message:?}"
    );
    let words = fs::read_to_string(project.dir.join(".vibe/local/postgres.log")).unwrap();
    assert!(
        words.contains("postgresql.conf"),
        "expected postgres.log to hold Postgres's own complaint about its configuration\n{words}"
    );
    assert_nothing_left(&local, "postgres-failed");
}

/// Writes a truncated `postmaster.pid` holding only `first_line` and its
/// line end into a warmed project's data folder (CONTRACT.md, "What a run
/// does", step 2, the paragraph on invalid and single-user process ids).
fn write_truncated_postmaster_pid(data: &Path, first_line: &str) -> (PathBuf, Vec<u8>) {
    assert!(
        data.is_dir(),
        "the harness's own check: the warmed data folder is there: {}",
        data.display()
    );
    let path = data.join("postmaster.pid");
    let bytes = format!("{first_line}\n").into_bytes();
    fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

/// Fails unless `run` ended `local-state` (exit code `1`) without a panic,
/// and the message omits advice about removing `.vibe/local/` because a
/// process may still be using the data.
fn assert_local_state_refusal(run: &blackbox::tool::Run, context: &str) -> String {
    let message = run.json_error(1, "local-state");
    assert!(
        !message.to_lowercase().contains("remov"),
        "{context}: expected the message to omit advice about removing .vibe/local/, got {message:?}"
    );
    assert!(
        !run.stderr.contains("panicked"),
        "{context}: expected no panic, got\n{}",
        run.describe()
    );
    message
}

/// Fails unless a run recovered from a stale truncated `postmaster.pid`:
/// the request succeeded, the stale file was removed, and nothing the run
/// started is left running.
fn assert_stale_recovery(local: &Local, dir: &Path, pid_file: &Path, context: &str) {
    let requested = local.request_ok(dir, "/", OUTSIDER, &[]);
    assert_eq!(
        requested.status(),
        200,
        "{context}: expected the stale file not believed and the request to succeed\n{}",
        requested.describe()
    );
    assert!(
        !pid_file.exists(),
        "{context}: expected the stale postmaster.pid removed"
    );
    assert_nothing_left(local, context);
}

/// Fails unless `vibe local reset` refuses a single-user `postmaster.pid`
/// in an already warmed project and preserves everything it must leave
/// untouched: the PID file's exact bytes, the sentinel data file, `PG_VERSION`,
/// the live Bystander, `state.json`'s exact bytes, and nothing the command
/// started still running.
fn assert_reset_preserves_single_user(local: &Local, dir: &Path, extra_line: &[u8]) {
    let data = dir.join(".vibe/local/postgres");
    assert!(
        data.is_dir(),
        "the harness's own check: the warmed data folder is there: {}",
        data.display()
    );
    let version = data.join("PG_VERSION");
    assert!(
        version.is_file(),
        "the harness's own check: Postgres data is there: {}",
        version.display()
    );
    let sentinel = data.join("sentinel.txt");
    let sentinel_bytes = b"kept through the refused reset\n";
    fs::write(&sentinel, sentinel_bytes).unwrap();
    let state = dir.join(".vibe/local/state.json");
    assert!(
        state.is_file(),
        "the harness's own check: local state is there: {}",
        state.display()
    );
    let state_before = fs::read(&state).unwrap();
    let mut bystander = Bystander::start();
    let pid_file = data.join("postmaster.pid");
    let mut pid_bytes = format!("-{}\n", bystander.pid()).into_bytes();
    pid_bytes.extend_from_slice(extra_line);
    fs::write(&pid_file, &pid_bytes).unwrap();
    let context = "vibe local reset with a single-user postmaster.pid";
    let run = local.reset(dir, &[]);
    assert_local_state_refusal(&run, context);
    assert!(
        fs::read(&pid_file).unwrap() == pid_bytes,
        "{context}: expected the single-user postmaster.pid left with its exact bytes"
    );
    assert!(
        fs::read(&sentinel).unwrap() == sentinel_bytes,
        "{context}: expected the sentinel data file left as it was"
    );
    assert!(
        version.is_file(),
        "{context}: expected PG_VERSION left in the data folder"
    );
    assert!(
        bystander.still_running(),
        "{context}: expected the process whose negative pid the file holds ({}) left alone",
        bystander.pid()
    );
    let state_after = fs::read(&state).unwrap();
    assert!(
        state_before == state_after,
        "{context}: expected state.json left with its exact original bytes"
    );
    assert_nothing_left(local, context);
}

#[test]
fn request_refuses_single_user_pid_of_live_process() {
    let local = Local::new();
    let project = local_project(&local.machine, "single-user-request-board", &[]);
    warm(&local, &project.dir);
    let data = project.dir.join(".vibe/local/postgres");
    let mut bystander = Bystander::start();
    let (pid_file, bytes) = write_truncated_postmaster_pid(&data, &format!("-{}", bystander.pid()));
    let run = local.request(&project.dir, "/", OUTSIDER, &[]);
    assert_local_state_refusal(&run, "a negative pid of a live process on request");
    assert!(
        fs::read(&pid_file).unwrap() == bytes,
        "expected the single-user postmaster.pid left with its exact bytes"
    );
    assert!(
        bystander.still_running(),
        "expected the process whose negative pid the file holds ({}) left alone",
        bystander.pid()
    );
    assert_nothing_left(&local, "a negative pid of a live process on request");
}

#[test]
fn request_recovers_from_zero_pid() {
    let local = Local::new();
    let project = local_project(&local.machine, "zero-pid-request-board", &[]);
    warm(&local, &project.dir);
    let data = project.dir.join(".vibe/local/postgres");
    let (pid_file, _) = write_truncated_postmaster_pid(&data, "0");
    assert_stale_recovery(
        &local,
        &project.dir,
        &pid_file,
        "a zero pid in a truncated postmaster.pid",
    );
}

#[test]
fn request_recovers_from_most_negative_pid() {
    let local = Local::new();
    let project = local_project(&local.machine, "min-pid-request-board", &[]);
    warm(&local, &project.dir);
    let data = project.dir.join(".vibe/local/postgres");
    let (pid_file, _) = write_truncated_postmaster_pid(&data, "-2147483648");
    assert_stale_recovery(
        &local,
        &project.dir,
        &pid_file,
        "the most negative pid in a truncated postmaster.pid",
    );
}

#[test]
fn request_recovers_from_reaped_child_negative_pid() {
    let local = Local::new();
    let project = local_project(&local.machine, "reaped-child-request-board", &[]);
    warm(&local, &project.dir);
    let data = project.dir.join(".vibe/local/postgres");
    let mut child = Command::new("sleep").arg("0").spawn().unwrap();
    let pid = child.id();
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "the harness's own check: the test's own child ended and was reaped"
    );
    let (pid_file, _) = write_truncated_postmaster_pid(&data, &format!("-{pid}"));
    assert_stale_recovery(
        &local,
        &project.dir,
        &pid_file,
        "a negative pid of a reaped child in a truncated postmaster.pid",
    );
}

#[test]
fn reset_refuses_single_user_pid_with_readable_state() {
    let local = Local::new();
    let project = local_project(&local.machine, "single-user-reset-board", &[]);
    warm(&local, &project.dir);
    assert_reset_preserves_single_user(&local, &project.dir, &[]);
}

#[test]
fn reset_refuses_single_user_pid_with_corrupt_state() {
    let local = Local::new();
    let project = local_project(&local.machine, "single-user-reset-corrupt-board", &[]);
    warm(&local, &project.dir);
    let state = project.dir.join(".vibe/local/state.json");
    assert!(
        state.is_file(),
        "the harness's own check: local state is there: {}",
        state.display()
    );
    fs::write(&state, "not the local state of any run {\n").unwrap();
    assert_reset_preserves_single_user(&local, &project.dir, &[]);
}

#[test]
fn reset_refuses_single_user_pid_with_non_utf8_later_line() {
    let local = Local::new();
    let project = local_project(&local.machine, "single-user-reset-non-utf8-board", &[]);
    warm(&local, &project.dir);
    // A later line of a real Postgres PID file can hold path bytes that are
    // not UTF-8; the single-user id is still read from the first line.
    assert_reset_preserves_single_user(&local, &project.dir, b"\xff\xfe\n");
}

#[test]
fn reset_remakes_corrupt_state_without_single_user_pid() {
    let local = Local::new();
    let project = local_project(&local.machine, "reset-corrupt-state-board", &[]);
    warm(&local, &project.dir);
    let data = project.dir.join(".vibe/local/postgres");
    let version = data.join("PG_VERSION");
    assert!(
        version.is_file(),
        "the harness's own check: Postgres data is there: {}",
        version.display()
    );
    let sentinel = data.join("sentinel.txt");
    fs::write(&sentinel, "old data\n").unwrap();
    let state = project.dir.join(".vibe/local/state.json");
    assert!(
        state.is_file(),
        "the harness's own check: local state is there: {}",
        state.display()
    );
    let corrupt = "not the local state of any run {\n";
    fs::write(&state, corrupt).unwrap();
    let run = local.reset(&project.dir, &[]);
    let body = run.ok_json();
    assert!(
        body["reset"].as_bool() == Some(true),
        "expected the reset to report `reset: true`"
    );
    assert!(
        !sentinel.exists(),
        "expected reset to remake the data folder without the old sentinel"
    );
    assert!(
        version.is_file(),
        "expected reset to remake the Postgres data folder with PG_VERSION"
    );
    let remade = fs::read_to_string(&state).unwrap();
    assert!(remade != corrupt, "expected reset to write state.json anew");
    assert!(
        !remade.trim().is_empty(),
        "expected reset to write a non-empty state.json"
    );
    assert_nothing_left(&local, "reset with corrupt local state");
}

/// What a same-directory positive PID file names.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
enum SameDirPidFile {
    /// A normal PID file with the data path, timestamp, closed port and
    /// remaining lines.
    Full,
    /// Only the positive process id, without a port line.
    WithoutPort,
    /// A normal PID file except that the data path line is not UTF-8.
    NonUtf8Path,
}

/// The local command a same-directory PID file refuses.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
enum SameDirAction {
    Request,
    Reset,
}

/// Fails unless the chosen local command refuses a positive PID naming a
/// live process working in this project's Postgres data folder, leaving the
/// PID file, data, state and process untouched (CONTRACT.md, "What a run
/// does", step 2, the Linux paragraph).
#[cfg(target_os = "linux")]
fn assert_same_dir_refusal(
    local: &Local,
    dir: &Path,
    pid_file_shape: SameDirPidFile,
    action: SameDirAction,
) {
    let data = dir.join(".vibe/local/postgres");
    assert!(
        data.is_dir(),
        "the harness's own check: the warmed data folder is there: {}",
        data.display()
    );
    let version = data.join("PG_VERSION");
    assert!(
        version.is_file(),
        "the harness's own check: Postgres data is there: {}",
        version.display()
    );
    let sentinel = data.join("sentinel.txt");
    let sentinel_bytes = b"kept through the same-directory refusal\n";
    fs::write(&sentinel, sentinel_bytes).unwrap();
    let state = dir.join(".vibe/local/state.json");
    assert!(
        state.is_file(),
        "the harness's own check: local state is there: {}",
        state.display()
    );
    let state_before = fs::read(&state).unwrap();
    let mut bystander = Bystander::start_in(&data);
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let port = closed_address().port();
    let pid_bytes = match pid_file_shape {
        SameDirPidFile::Full => format!(
            "{}\n{}\n{started}\n{port}\n\n127.0.0.1\n  1234567         0\nready   \n",
            bystander.pid(),
            data.display()
        )
        .into_bytes(),
        SameDirPidFile::WithoutPort => format!("{}\n", bystander.pid()).into_bytes(),
        SameDirPidFile::NonUtf8Path => {
            let mut bytes = format!("{}\n", bystander.pid()).into_bytes();
            bytes.extend_from_slice(b"\xff\xfe\n");
            bytes.extend_from_slice(
                format!("{started}\n{port}\n\n127.0.0.1\n  1234567         0\nready   \n")
                    .as_bytes(),
            );
            bytes
        }
    };
    let pid_file = data.join("postmaster.pid");
    fs::write(&pid_file, &pid_bytes).unwrap();
    let (context, run) = match action {
        SameDirAction::Request => (
            "local.request with a same-directory positive pid",
            local.request(dir, "/", OUTSIDER, &[]),
        ),
        SameDirAction::Reset => (
            "local.reset with a same-directory positive pid",
            local.reset(dir, &[]),
        ),
    };
    let message = assert_local_state_refusal(&run, context);
    assert!(
        message.contains(
            "a process is working in this project's Postgres data directory: wait for it to exit and try again"
        ),
        "{context}: expected the message to say a process is working in the data directory and to wait for it to exit, got {message:?}"
    );
    assert!(
        fs::read(&pid_file).unwrap() == pid_bytes,
        "{context}: expected the postmaster.pid left with its exact bytes"
    );
    assert!(
        fs::read(&sentinel).unwrap() == sentinel_bytes,
        "{context}: expected the sentinel data file left as it was"
    );
    assert!(
        version.is_file(),
        "{context}: expected PG_VERSION left in the data folder"
    );
    assert!(
        bystander.still_running(),
        "{context}: expected the process working in the data folder ({}) left alone",
        bystander.pid()
    );
    let state_after = fs::read(&state).unwrap();
    assert!(
        state_before == state_after,
        "{context}: expected state.json left with its exact original bytes"
    );
    // End the test's own Bystander before the leftover check: its working
    // directory is inside the watched data folder.
    drop(bystander);
    assert_nothing_left(local, context);
}

#[cfg(target_os = "linux")]
#[test]
fn request_refuses_positive_pid_working_in_data_directory() {
    let local = Local::new();
    let project = local_project(&local.machine, "same-dir-request-board", &[]);
    warm(&local, &project.dir);
    assert_same_dir_refusal(
        &local,
        &project.dir,
        SameDirPidFile::Full,
        SameDirAction::Request,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn reset_refuses_positive_pid_working_in_data_directory() {
    let local = Local::new();
    let project = local_project(&local.machine, "same-dir-reset-board", &[]);
    warm(&local, &project.dir);
    assert_same_dir_refusal(
        &local,
        &project.dir,
        SameDirPidFile::Full,
        SameDirAction::Reset,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn reset_refuses_same_directory_positive_pid_with_corrupt_state() {
    let local = Local::new();
    let project = local_project(&local.machine, "same-dir-corrupt-board", &[]);
    warm(&local, &project.dir);
    let state = project.dir.join(".vibe/local/state.json");
    assert!(
        state.is_file(),
        "the harness's own check: local state is there: {}",
        state.display()
    );
    fs::write(&state, "not the local state of any run {\n").unwrap();
    assert_same_dir_refusal(
        &local,
        &project.dir,
        SameDirPidFile::Full,
        SameDirAction::Reset,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn request_refuses_same_directory_positive_pid_without_port() {
    let local = Local::new();
    let project = local_project(&local.machine, "same-dir-no-port-request-board", &[]);
    warm(&local, &project.dir);
    assert_same_dir_refusal(
        &local,
        &project.dir,
        SameDirPidFile::WithoutPort,
        SameDirAction::Request,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn reset_refuses_same_directory_positive_pid_without_port() {
    let local = Local::new();
    let project = local_project(&local.machine, "same-dir-no-port-reset-board", &[]);
    warm(&local, &project.dir);
    assert_same_dir_refusal(
        &local,
        &project.dir,
        SameDirPidFile::WithoutPort,
        SameDirAction::Reset,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn reset_refuses_same_directory_positive_pid_with_non_utf8_path() {
    let local = Local::new();
    let project = local_project(&local.machine, "same-dir-non-utf8-path-board", &[]);
    warm(&local, &project.dir);
    assert_same_dir_refusal(
        &local,
        &project.dir,
        SameDirPidFile::NonUtf8Path,
        SameDirAction::Reset,
    );
}

/// A real authenticated Postgres of the project, started directly as the
/// test's child, responds to SIGINT and exits, but is not reaped until after
/// `local.reset` returns. The tool authenticates it, signals it, and waits
/// for it to be gone; because it remains a zombie, it reports `DoesNotStop`
/// and omits local removal advice (CONTRACT.md, "What a run does", step 2).
#[cfg(target_os = "linux")]
#[test]
fn reset_refuses_a_real_postgres_that_does_not_stop_without_removal_advice() {
    let local = Local::new();
    let project = local_project(&local.machine, "does-not-stop-reset-board", &[]);
    warm(&local, &project.dir);
    let data = project.dir.join(".vibe/local/postgres");
    assert!(
        data.is_dir(),
        "the harness's own check: the warmed data folder is there: {}",
        data.display()
    );
    let version = data.join("PG_VERSION");
    assert!(
        version.is_file(),
        "the harness's own check: Postgres data is there: {}",
        version.display()
    );
    let sentinel = data.join("sentinel.txt");
    let sentinel_bytes = b"kept through a refused reset of a running server\n";
    fs::write(&sentinel, sentinel_bytes).unwrap();
    let state = project.dir.join(".vibe/local/state.json");
    assert!(
        state.is_file(),
        "the harness's own check: local state is there: {}",
        state.display()
    );
    let state_before = fs::read(&state).unwrap();
    let port = closed_address().port();
    let mut postgres = HeldPostgres::spawn(&data, port);
    let pid = postgres.pid();
    wait_until_ready(&project.dir, &data, pid);
    assert!(
        postgres.still_running(),
        "expected the real Postgres ({pid}) still running before local.reset"
    );
    let group = blackbox::engine_process::process_group_of(pid);
    assert!(
        matches!(group, Some(group) if group != pid),
        "expected the real Postgres ({pid}) to inherit the test's process group and not lead its own, got {group:?}"
    );
    let at_reset = blackbox::local::postmaster_of(&project.dir)
        .unwrap_or_else(|| panic!("expected the real postmaster.pid in {}", data.display()));
    assert_eq!(
        at_reset.pid, pid,
        "expected the real postmaster.pid to name the held child ({pid})"
    );
    assert_eq!(
        at_reset.listen, "127.0.0.1",
        "expected the real Postgres to listen on 127.0.0.1 only"
    );
    assert_eq!(
        at_reset.port, port,
        "expected the real Postgres to listen on the allocated port {port}"
    );
    assert!(
        postmaster_is_ready(&at_reset.file),
        "expected the real postmaster.pid line 8 ready before local.reset"
    );
    assert!(
        resolves_to(&at_reset.data, &data),
        "expected postmaster.pid data {} to resolve to {}",
        at_reset.data.display(),
        data.display()
    );
    let run = local.reset(&project.dir, &[]);
    let status = postgres.wait_and_disarm();
    assert!(
        status.success(),
        "expected the held real Postgres ({pid}) to exit normally from SIGINT, got {status}"
    );
    let context = "vibe local reset with a real authenticated Postgres that does not stop";
    let message = assert_local_state_refusal(&run, context);
    assert!(
        message.contains("does not stop, even when killed")
            && message.contains("run the command again in a moment"),
        "{context}: expected the does-not-stop guidance, got {message:?}"
    );
    assert!(
        fs::read(&state).unwrap() == state_before,
        "{context}: expected state.json left with its exact original bytes"
    );
    assert!(
        fs::read(&sentinel).unwrap() == sentinel_bytes,
        "{context}: expected the sentinel data file left as it was"
    );
    assert!(
        version.is_file(),
        "{context}: expected PG_VERSION left in the data folder"
    );
    assert_nothing_left(&local, context);
}
