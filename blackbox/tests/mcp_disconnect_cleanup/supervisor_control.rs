//! Tests of the hidden supervisor's private control stdin: invalid pipe,
//! regular-file and terminal inputs are refused before starting the command
//! without consuming/writing input or changing flags; a connected Unix stream
//! socket is the supported path; and no owned descendant inherits the control
//! socket.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use blackbox::program::vm_binary;
use blackbox::tool::Machine;
use blackbox::wait;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags, fcntl_getfl, tell};
use rustix::io::ioctl_fionread;
use rustix::net::sockopt::set_socket_send_buffer_size;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

use super::process::ProcessHandle;
use super::{
    CLEANUP_WAIT, GUARD_EXIT_WAIT, KillGuard, MCP_EXIT_WAIT, NESTED_CLEANUP_WAIT, POLL,
    StoppedDevFixture, local_project, send_check, session_dir, signed_in, start_client,
    verified_supervisor,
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
            let _reaped = wait::within(CLEANUP_WAIT, POLL, || {
                child.try_wait().ok().flatten().ok_or(())
            });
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
    let record = read_bounded_control_record(&mut parent_socket, GUARD_EXIT_WAIT);
    let expected = [b'V', b'M', b'S', b'P', 1, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        record, expected,
        "expected one fixed 11-byte terminal record for CLI exit 0/confirmed cleanup, got {record:?}"
    );
}

const TERMINAL_RECORD_LEN: usize = 11;
const PROBE_RECORD_LIMIT: usize = TERMINAL_RECORD_LEN + 1;

/// Reads at most 12 bytes (the exact 11-byte record plus one) from the parent
/// control socket under one total deadline, so extra bytes are detected as a
/// length mismatch rather than hidden by an unbounded read or hanging.
fn read_bounded_control_record(socket: &mut UnixStream, limit: Duration) -> Vec<u8> {
    let deadline = Instant::now()
        .checked_add(limit)
        .unwrap_or_else(|| panic!("terminal-record read deadline {limit:?} overflows"));
    let mut record = Vec::with_capacity(PROBE_RECORD_LIMIT);
    let mut buffer = [0_u8; PROBE_RECORD_LIMIT];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!(
                "expected bounded terminal record from parent control socket within {limit:?}, timed out after {} bytes {record:?}",
                record.len()
            );
        }
        socket
            .set_read_timeout(Some(remaining))
            .unwrap_or_else(|error| {
                panic!("cannot set bounded terminal-record read timeout: {error}")
            });
        let want = PROBE_RECORD_LIMIT.saturating_sub(record.len());
        let target = buffer
            .get_mut(..want)
            .unwrap_or_else(|| panic!("terminal-record probe window {want} exceeds buffer"));
        match socket.read(target) {
            Ok(0) => break,
            Ok(read) => {
                let bytes = buffer
                    .get(..read)
                    .unwrap_or_else(|| panic!("terminal-record read returned {read} bytes"));
                record.extend_from_slice(bytes);
                if record.len() >= PROBE_RECORD_LIMIT {
                    break;
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                panic!(
                    "expected bounded terminal record from parent control socket within {limit:?}, timed out after {} bytes {record:?}: {error}",
                    record.len()
                );
            }
            Err(error) => {
                panic!("cannot read bounded terminal record from parent control socket: {error}");
            }
        }
    }
    record
}

#[test]
fn hidden_supervisor_refuses_connected_unix_datagram_input_without_starting_cli() {
    let machine = Machine::new();
    let (datagram, peer) = UnixDatagram::pair().expect("test connected Unix datagram pair");
    let sentinel = b"datagram-supervisor-control-sentinel\n";
    peer.send(sentinel)
        .expect("queue datagram control sentinel");
    let before = ioctl_fionread(&datagram).expect("FIONREAD on test datagram");
    assert_eq!(
        before,
        u64::try_from(sentinel.len()).expect("sentinel length fits u64"),
        "test setup: datagram endpoint must hold sentinel bytes"
    );
    let flags_before = fcntl_getfl(&datagram).expect("F_GETFL on test datagram");
    let child_input = datagram.try_clone().expect("clone test datagram endpoint");
    let mut entry = SupervisorEntry::spawn(
        &machine,
        "invalid-unix-datagram",
        Stdio::from(OwnedFd::from(child_input)),
    );
    assert_invalid_input_rejected(&mut entry, "connected Unix datagram");
    assert_eq!(
        fcntl_getfl(&datagram).expect("F_GETFL on test datagram after exit"),
        flags_before,
        "expected the invalid Unix datagram input's shared file status flags unchanged"
    );
    assert_eq!(
        ioctl_fionread(&datagram).expect("FIONREAD on test datagram after exit"),
        before,
        "expected the invalid Unix datagram input not to consume its sentinel bytes"
    );
    assert_eq!(
        ioctl_fionread(&peer).expect("FIONREAD on peer datagram endpoint"),
        0,
        "expected no bytes written back to the datagram peer"
    );
}

#[test]
fn hidden_supervisor_refuses_unconnected_unix_listener_input_without_starting_cli() {
    let machine = Machine::new();
    let listener_path = machine.root().join("unconnected-control.sock");
    let listener = UnixListener::bind(&listener_path).unwrap_or_else(|error| {
        panic!(
            "cannot bind test-owned UnixListener {}: {error}",
            listener_path.display()
        )
    });
    let flags_before = fcntl_getfl(&listener).expect("F_GETFL on test UnixListener");
    let child_input = listener.try_clone().expect("clone test UnixListener");
    let mut entry = SupervisorEntry::spawn(
        &machine,
        "invalid-unix-listener",
        Stdio::from(OwnedFd::from(child_input)),
    );
    assert_invalid_input_rejected(&mut entry, "unconnected Unix stream listener");
    assert_eq!(
        fcntl_getfl(&listener).expect("F_GETFL on test UnixListener after exit"),
        flags_before,
        "expected the unconnected Unix stream input's shared file status flags unchanged"
    );
}

#[test]
fn hidden_supervisor_refuses_loopback_tcp_input_without_starting_cli_or_consuming_bytes() {
    let machine = Machine::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback TCP listener");
    let address = listener
        .local_addr()
        .expect("loopback TCP listener address");
    let mut sender = TcpStream::connect(address).expect("connect loopback TCP stream");
    let (receiver, _) = listener.accept().expect("accept loopback TCP stream");
    let sentinel = b"tcp-supervisor-control-sentinel\n";
    sender
        .write_all(sentinel)
        .expect("send loopback TCP sentinel");
    let sentinel_len = u64::try_from(sentinel.len()).expect("sentinel length fits u64");
    let before = wait::within(GUARD_EXIT_WAIT, POLL, || {
        let ready = ioctl_fionread(&receiver)
            .map_err(|error| format!("cannot check FIONREAD on loopback TCP receiver: {error}"))?;
        (ready == sentinel_len)
            .then_some(ready)
            .ok_or_else(|| format!("loopback TCP receiver holds {ready} sentinel bytes"))
    })
    .unwrap_or_else(|error| panic!("test setup: {error}"));
    let flags_before = fcntl_getfl(&receiver).expect("F_GETFL on loopback TCP receiver");
    let child_input = receiver.try_clone().expect("clone loopback TCP receiver");
    let mut entry = SupervisorEntry::spawn(
        &machine,
        "invalid-tcp",
        Stdio::from(OwnedFd::from(child_input)),
    );
    assert_invalid_input_rejected(&mut entry, "loopback TCP stream");
    assert_eq!(
        fcntl_getfl(&receiver).expect("F_GETFL on loopback TCP receiver after exit"),
        flags_before,
        "expected the loopback TCP input's shared file status flags unchanged"
    );
    assert_eq!(
        ioctl_fionread(&receiver).expect("FIONREAD on loopback TCP receiver after exit"),
        before,
        "expected the invalid loopback TCP input not to consume its sentinel bytes"
    );
    assert_eq!(
        ioctl_fionread(&sender).expect("FIONREAD on loopback TCP sender"),
        0,
        "expected no bytes written back to the loopback TCP sender"
    );
}

const STALLED_SEND_CAP: usize = 8 * 1024 * 1024;
const STALLED_SEND_WAIT: Duration = Duration::from_secs(15);

#[test]
fn hidden_supervisor_bounds_a_stalled_terminal_record_send_and_exits_nonzero() {
    let machine = Machine::new();
    let (parent_socket, child_socket) =
        UnixStream::pair().expect("test stalled-send Unix stream pair");
    set_socket_send_buffer_size(&child_socket, 4096)
        .unwrap_or_else(|error| panic!("cannot shrink test socket send buffer: {error}"));
    child_socket
        .set_nonblocking(true)
        .expect("make test socket endpoint nonblocking");
    let chunk = [0_u8; 4096];
    let mut filled = 0_usize;
    loop {
        match (&child_socket).write(&chunk) {
            Ok(0) => panic!("test socket wrote zero bytes while filling its send buffer"),
            Ok(written) => {
                filled = filled
                    .checked_add(written)
                    .unwrap_or_else(|| panic!("test socket filled byte count overflowed"));
                assert!(
                    filled < STALLED_SEND_CAP,
                    "test setup: socket send buffer did not reach WouldBlock before {STALLED_SEND_CAP} bytes (filled {filled})"
                );
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => panic!("cannot fill test socket send buffer: {error}"),
        }
    }
    let mut entry = SupervisorEntry::spawn(
        &machine,
        "stalled-terminal-record",
        Stdio::from(OwnedFd::from(child_socket)),
    );
    let status = entry.wait_exit(STALLED_SEND_WAIT);
    assert!(
        matches!(status.code(), Some(code) if code != 0),
        "expected hidden supervisor with a full parent-unread control socket to exit nonzero within {STALLED_SEND_WAIT:?} on bounded terminal-record send timeout, got {status:?}; stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&entry.stdout()),
        entry.stderr_lossy()
    );
    let stdout = String::from_utf8_lossy(&entry.stdout()).into_owned();
    assert!(
        stdout.contains("vibe ") && stdout.contains("execution core:"),
        "expected the CLI `--version` output to be produced normally before the stalled terminal-record send failed, got {stdout:?}"
    );
    entry.assert_no_side_effects("stalled terminal-record send");
    // Parent end stayed open and was never read; only test-owned sockets/chid
    // exist and the child is already reaped. Drop the parent after assertions.
    drop(parent_socket);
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
