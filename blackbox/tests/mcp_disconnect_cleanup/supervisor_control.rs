//! Tests of the hidden supervisor's private control stdin: invalid pipe,
//! regular-file and terminal inputs are refused before starting the command
//! without consuming/writing input or changing flags; a connected Unix stream
//! socket is the supported path; and no owned descendant inherits the control
//! socket.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use blackbox::program::vm_binary;
use blackbox::tool::Machine;
use blackbox::wait;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags, fcntl_getfl, tell};
use rustix::io::ioctl_fionread;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

use super::process::ProcessHandle;
use super::{
    GUARD_EXIT_WAIT, KillGuard, MCP_EXIT_WAIT, NESTED_CLEANUP_WAIT, POLL, StoppedDevFixture,
    local_project, send_check, session_dir, signed_in, start_client, verified_supervisor,
};

/// A bounded fallback for the hidden supervisor entry child, owning only that
/// test child. On failure or timeout it kills and reaps that child alone.
struct SupervisorEntry {
    label: &'static str,
    child: Option<Child>,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    work_dir: PathBuf,
    home_dir: PathBuf,
}

impl SupervisorEntry {
    fn spawn(machine: &Machine, label: &'static str, stdin: Stdio) -> Self {
        let root = machine.root().join(format!("supervisor-entry-{label}"));
        let work_dir = root.join("work");
        let home_dir = root.join("home");
        for dir in [&root, &work_dir, &home_dir] {
            fs::create_dir_all(dir)
                .unwrap_or_else(|error| panic!("cannot make {}: {error}", dir.display()));
        }
        let stdout_path = root.join("stdout");
        let stderr_path = root.join("stderr");
        let stdout = File::create(&stdout_path)
            .unwrap_or_else(|error| panic!("cannot make {}: {error}", stdout_path.display()));
        let stderr = File::create(&stderr_path)
            .unwrap_or_else(|error| panic!("cannot make {}: {error}", stderr_path.display()));
        let child = Command::new(vm_binary())
            .arg("--vibe-process-supervisor")
            .arg("--vibe-supervisor-grace")
            .arg("10")
            .arg("--")
            .arg("--version")
            .current_dir(&work_dir)
            .env("HOME", &home_dir)
            .stdin(stdin)
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()
            .unwrap_or_else(|error| {
                panic!("cannot start hidden supervisor entry ({label}): {error}")
            });
        Self {
            label,
            child: Some(child),
            stdout_path,
            stderr_path,
            work_dir,
            home_dir,
        }
    }

    fn wait_exit(&mut self, limit: Duration) -> ExitStatus {
        let label = self.label;
        let child = self
            .child
            .as_mut()
            .unwrap_or_else(|| panic!("hidden supervisor entry ({label}) was already waited"));
        let status = wait::within(limit, POLL, || {
            child
                .try_wait()
                .map_err(|error| {
                    format!("cannot wait for hidden supervisor entry ({label}): {error}")
                })?
                .ok_or_else(|| format!("hidden supervisor entry ({label}) is still running"))
        })
        .unwrap_or_else(|error| {
            panic!("expected hidden supervisor entry ({label}) to exit within {limit:?}: {error}")
        });
        self.child = None;
        status
    }

    fn stdout(&self) -> Vec<u8> {
        fs::read(&self.stdout_path).unwrap_or_else(|error| {
            panic!(
                "cannot read hidden supervisor entry ({}) stdout {}: {error}",
                self.label,
                self.stdout_path.display()
            )
        })
    }

    fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&fs::read(&self.stderr_path).unwrap_or_default()).into_owned()
    }

    fn assert_no_side_effects(&self, input: &str) {
        for (what, dir) in [("work", &self.work_dir), ("home", &self.home_dir)] {
            let mut entries = fs::read_dir(dir).unwrap_or_else(|error| {
                panic!(
                    "cannot read hidden supervisor entry ({}) {what} directory {} for {input}: {error}",
                    self.label,
                    dir.display()
                )
            });
            let unexpected: Vec<PathBuf> = entries
                .by_ref()
                .map(|entry| {
                    entry
                        .unwrap_or_else(|error| {
                            panic!("cannot read an entry in {}: {error}", dir.display())
                        })
                        .path()
                })
                .collect();
            assert!(
                unexpected.is_empty(),
                "expected hidden supervisor entry ({}) with {input} stdin to have no side effects in {what} {}, found {unexpected:?}",
                self.label,
                dir.display()
            );
        }
    }
}

impl Drop for SupervisorEntry {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _killed = child.kill();
            let _reaped = child.wait();
        }
    }
}

fn assert_invalid_input_rejected(entry: &mut SupervisorEntry, input: &str) -> ExitStatus {
    let status = entry.wait_exit(GUARD_EXIT_WAIT);
    assert!(
        matches!(status.code(), Some(code) if code != 0),
        "expected hidden supervisor entry ({}) with {input} stdin to exit nonzero before starting the CLI, got {status:?}; stdout={:?}; stderr={:?}",
        entry.label,
        String::from_utf8_lossy(&entry.stdout()),
        entry.stderr_lossy()
    );
    let stdout = entry.stdout();
    assert!(
        stdout.is_empty(),
        "expected hidden supervisor entry ({}) with {input} stdin not to start the CLI (no version output), got stdout {:?}; stderr={:?}",
        entry.label,
        String::from_utf8_lossy(&stdout),
        entry.stderr_lossy()
    );
    entry.assert_no_side_effects(input);
    status
}

#[test]
fn hidden_supervisor_refuses_a_pipe_control_input_without_reading_or_writing_it() {
    let machine = Machine::new();
    let (mut reader, mut writer) = std::io::pipe().expect("test pipe");
    let sentinel = b"pipe-supervisor-control-sentinel\n";
    writer.write_all(sentinel).expect("write pipe sentinel");
    writer.flush().expect("flush pipe sentinel");
    let before = ioctl_fionread(&reader).expect("FIONREAD on test pipe");
    assert_eq!(
        before,
        u64::try_from(sentinel.len()).expect("sentinel length fits u64"),
        "test setup: pipe must hold the sentinel bytes"
    );
    let flags_before = fcntl_getfl(&reader).expect("F_GETFL on test pipe");
    let child_input = reader.try_clone().expect("clone test pipe read end");
    let mut entry = SupervisorEntry::spawn(
        &machine,
        "invalid-pipe",
        Stdio::from(OwnedFd::from(child_input)),
    );
    assert_invalid_input_rejected(&mut entry, "pipe");
    let after = ioctl_fionread(&reader).expect("FIONREAD on test pipe after exit");
    assert_eq!(
        after, before,
        "expected the invalid pipe input not to be consumed: FIONREAD changed from {before} to {after}"
    );
    assert_eq!(
        fcntl_getfl(&reader).expect("F_GETFL on test pipe after exit"),
        flags_before,
        "expected the invalid pipe input's file status flags unchanged"
    );
    let mut got = vec![0_u8; sentinel.len()];
    reader
        .read_exact(&mut got)
        .expect("sentinel bytes remain readable from test pipe");
    assert_eq!(got, sentinel, "expected pipe sentinel content unchanged");
    assert_eq!(
        ioctl_fionread(&reader).expect("FIONREAD after reading sentinel"),
        0,
        "expected no extra bytes written into the invalid pipe input"
    );
    drop(writer);
}

#[test]
fn hidden_supervisor_refuses_regular_file_input_without_changing_content_offset_or_flags() {
    let machine = Machine::new();
    let path = machine.root().join("invalid-file-input");
    let sentinel = b"regular-file-supervisor-control-sentinel\n";
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap_or_else(|error| panic!("cannot make {}: {error}", path.display()));
    file.write_all(sentinel)
        .expect("write regular file sentinel");
    let offset = 7_u64;
    file.seek(SeekFrom::Start(offset))
        .expect("seek regular file input");
    let content_before = fs::read(&path).expect("read regular file sentinel");
    assert_eq!(content_before, sentinel);
    let flags_before = fcntl_getfl(&file).expect("F_GETFL on regular file input");
    let child_input = file.try_clone().expect("clone regular file input");
    let mut entry = SupervisorEntry::spawn(&machine, "invalid-file", Stdio::from(child_input));
    assert_invalid_input_rejected(&mut entry, "regular file");
    assert_eq!(
        fs::read(&path).expect("read regular file after exit"),
        content_before,
        "expected the invalid regular-file input content unchanged"
    );
    assert_eq!(
        tell(&file).expect("lseek SEEK_CUR on regular file input"),
        offset,
        "expected the invalid regular-file input cursor offset unchanged at {offset}"
    );
    assert_eq!(
        fcntl_getfl(&file).expect("F_GETFL on regular file input after exit"),
        flags_before,
        "expected the invalid regular-file input status flags unchanged"
    );
}

#[test]
fn hidden_supervisor_refuses_a_test_owned_pty_input_without_starting_cli() {
    let machine = Machine::new();
    let master_fd = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
        .unwrap_or_else(|error| panic!("cannot open test-owned PTY: {error}"));
    grantpt(&master_fd).unwrap_or_else(|error| panic!("cannot grant test-owned PTY: {error}"));
    unlockpt(&master_fd).unwrap_or_else(|error| panic!("cannot unlock test-owned PTY: {error}"));
    let slave_name = ptsname(&master_fd, Vec::new())
        .unwrap_or_else(|error| panic!("cannot name test-owned PTY slave: {error}"))
        .into_string()
        .unwrap_or_else(|error| panic!("test-owned PTY slave name is not UTF-8: {error}"));
    let slave_path = PathBuf::from(slave_name);
    let master = File::from(master_fd);
    let slave = File::from(
        rustix::fs::open(
            &slave_path,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap_or_else(|error| {
            panic!(
                "cannot open test-owned PTY slave {}: {error}",
                slave_path.display()
            )
        }),
    );
    let flags_before = fcntl_getfl(&slave).expect("F_GETFL on test-owned PTY slave");
    let child_input = slave.try_clone().expect("clone test-owned PTY slave");
    let mut entry = SupervisorEntry::spawn(&machine, "invalid-pty", Stdio::from(child_input));
    assert_invalid_input_rejected(&mut entry, "terminal/PTY");
    assert_eq!(
        fcntl_getfl(&slave).expect("F_GETFL on test-owned PTY slave after exit"),
        flags_before,
        "expected the invalid terminal input's file status flags unchanged"
    );
    let mut fds = [PollFd::new(&master, PollFlags::IN)];
    let ready = poll(&mut fds, Some(&Timespec::default()))
        .unwrap_or_else(|error| panic!("cannot poll test-owned PTY master: {error}"));
    let revents = fds[0].revents();
    assert!(
        ready == 0 && !revents.contains(PollFlags::IN),
        "expected no bytes written by the invalid supervisor to the terminal input; master poll ready={ready}, revents={revents:?}"
    );
}

#[test]
fn hidden_supervisor_accepts_a_connected_unix_socket_and_reports_a_terminal_record() {
    let machine = Machine::new();
    let (mut parent_socket, child_socket) =
        UnixStream::pair().expect("test connected Unix stream socket pair");
    let mut entry = SupervisorEntry::spawn(
        &machine,
        "positive-socket",
        Stdio::from(OwnedFd::from(child_socket)),
    );
    let status = entry.wait_exit(GUARD_EXIT_WAIT);
    assert_eq!(
        status.code(),
        Some(0),
        "expected hidden supervisor with a connected Unix socket control input and `--version` to exit 0, got {status:?}; stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&entry.stdout()),
        entry.stderr_lossy()
    );
    let stdout = String::from_utf8(entry.stdout()).expect("CLI version output is UTF-8");
    assert!(
        stdout.contains("vibe ") && stdout.contains("execution core:"),
        "expected the supported socket path to run the CLI and print version output, got {stdout:?}"
    );
    entry.assert_no_side_effects("connected Unix socket");
    parent_socket
        .set_read_timeout(Some(GUARD_EXIT_WAIT))
        .expect("set bounded read timeout on parent control socket");
    let mut record = Vec::new();
    parent_socket
        .read_to_end(&mut record)
        .unwrap_or_else(|error| {
            panic!(
                "cannot read bounded terminal record from parent control socket within {GUARD_EXIT_WAIT:?}: {error}"
            )
        });
    let expected = [b'V', b'M', b'S', b'P', 1, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        record, expected,
        "expected one fixed 11-byte terminal record for CLI exit 0/confirmed cleanup, got {record:?}"
    );
}

const MAX_FD_ENTRIES: usize = 4096;

fn assert_control_socket_not_inherited(
    supervisor: &ProcessHandle,
    owned: &[(&'static str, &ProcessHandle)],
) {
    let fixture = PathBuf::from(format!("/proc/{}/fd/0", supervisor.id.pid));
    let link = fs::read_link(&fixture).unwrap_or_else(|error| {
        panic!(
            "cannot read supervisor {} control socket link {}: {error}",
            supervisor.id.pid,
            fixture.display()
        )
    });
    let link_text = link.to_string_lossy();
    let inode = link_text
        .strip_prefix("socket:[")
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| {
            panic!(
                "expected supervisor {} fd 0 to be a Unix stream socket (socket:[inode]), got {:?}",
                supervisor.id.pid, link_text
            )
        });
    assert!(!inode.is_empty(), "empty supervisor control socket inode");
    let control_target = format!("socket:[{inode}]");

    for (label, handle) in owned {
        assert_ne!(
            handle.id.pid, supervisor.id.pid,
            "owned-process list must not include the supervisor itself"
        );
        let fd_dir = format!("/proc/{}/fd", handle.id.pid);
        let entries = fs::read_dir(&fd_dir).unwrap_or_else(|error| {
            panic!(
                "cannot read fd directory {fd_dir} of {label} pid {}: {error}",
                handle.id.pid
            )
        });
        let mut inspected = 0_usize;
        for entry in entries {
            inspected += 1;
            assert!(
                inspected <= MAX_FD_ENTRIES,
                "expected {label} pid {} to have at most {MAX_FD_ENTRIES} open fds while inspecting control-socket inheritance",
                handle.id.pid
            );
            let entry = entry.unwrap_or_else(|error| {
                panic!(
                    "cannot read an fd entry of {label} pid {} in {fd_dir}: {error}",
                    handle.id.pid
                )
            });
            let path = entry.path();
            let target = fs::read_link(&path).unwrap_or_else(|error| {
                panic!(
                    "cannot read open fd link {} of {label} pid {}: {error}",
                    path.display(),
                    handle.id.pid
                )
            });
            assert_ne!(
                target.to_string_lossy(),
                control_target,
                "expected {label} pid {} not to inherit supervisor {} control socket {control_target}, found fd link {} -> {:?}",
                handle.id.pid,
                supervisor.id.pid,
                path.display(),
                target
            );
        }
        assert!(
            inspected > 0,
            "expected {label} pid {} to have observable open fds",
            handle.id.pid
        );
    }
}

#[test]
fn a_verified_supervisor_control_socket_is_not_inherited_by_the_check_chain() {
    let (_vm, machine) = signed_in();
    let project = local_project(&machine, "mcp-control-not-inherited-check", &[]);
    let records = session_dir(&machine, "control-not-inherited-check");
    let mut client = start_client(&machine, &records);
    let shell = fs::canonicalize("/bin/sh").expect("/bin/sh canonicalizes");
    let sleep = fs::canonicalize("/bin/sleep").expect("/bin/sleep canonicalizes");
    let mut guard = KillGuard::new();

    send_check(&mut client, &project.dir);
    let a = guard.verify_session(client.pid(), &records, &shell, &sleep, None);
    {
        let session = guard.session(a);
        let supervisor = verified_supervisor(
            session,
            "while inspecting control-socket non-inheritance in the check chain",
        );
        let mut owned: Vec<(&'static str, &ProcessHandle)> = vec![
            ("CLI child", &session.cli),
            ("node", &session.node),
            ("child", &session.child),
        ];
        if let Some(leader) = &session.guard_leader {
            owned.push(("guard leader", leader));
        }
        assert_control_socket_not_inherited(supervisor, &owned);
    }
    let run = client.close_input().wait(MCP_EXIT_WAIT);
    assert!(
        run.code.is_some(),
        "the MCP check session did not exit within {MCP_EXIT_WAIT:?}: {}",
        run.describe()
    );
    let gone = wait::eventually_every(NESTED_CLEANUP_WAIT, POLL, || guard.session(a).all_gone());
    assert!(
        gone,
        "owned processes remained after the control-inheritance check session exited: {}",
        guard.session(a).state_summary()
    );
}

#[test]
fn a_verified_supervisor_control_socket_is_not_inherited_by_dev_processes() {
    let mut fixture = StoppedDevFixture::start("control-not-inherited-dev");
    {
        let kept = fixture.cleanup.kept();
        let supervisor = kept
            .iter()
            .find_map(|(label, handle)| (*label == "supervisor").then_some(*handle))
            .unwrap_or_else(|| {
                panic!(
                    "expected a verified supervisor in the dev cleanup handles: {}",
                    fixture.cleanup.state_summary()
                )
            });
        let owned: Vec<(&'static str, &ProcessHandle)> = kept
            .into_iter()
            .filter(|(label, _)| *label != "MCP" && *label != "supervisor")
            .collect();
        assert_control_socket_not_inherited(supervisor, &owned);
    }
    let run = fixture.close_input().wait(MCP_EXIT_WAIT);
    assert!(
        run.code.is_some(),
        "the MCP dev session did not exit within {MCP_EXIT_WAIT:?}: {}",
        run.describe()
    );
    let gone = wait::eventually_every(NESTED_CLEANUP_WAIT, POLL, || fixture.cleanup.all_gone());
    assert!(
        gone,
        "owned dev processes remained after the control-inheritance check session exited: {}",
        fixture.cleanup.state_summary()
    );
}
