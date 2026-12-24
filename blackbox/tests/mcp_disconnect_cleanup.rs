//! A stopped `vibe check` started by an MCP session must not keep its nested
//! process group alive after that session disconnects, and another MCP
//! session's check must keep running meanwhile.
//!
//! Linux only: the fixture verifies `/proc/<pid>/stat`, `/proc/<pid>/exe` and
//! holds verified pidfds for every process it may signal.

#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::time::Duration;

use blackbox::deploy::{self, tool_path};
use blackbox::dev::free_port;
use blackbox::local::{Local, local_postgres_bin, local_project, port_open, postmaster_of};
use blackbox::mcp::{Client, LATEST};
use blackbox::program::vm_binary;
use blackbox::project::{signed_in, stand_ins};
use blackbox::tool::Machine;
use blackbox::wait;
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
use serde_json::json;

/// A bounded fallback so a broken or panicking test never leaves an
/// unbounded long-lived stand-in behind. It must outlast the red assertion
/// wait below (10 s grace plus the bounded cleanup and absence waits).
const NODE_STAND_IN: &str = r#"printf '%s\n' "$$" > "$VIBE_TEST_MCP_DIR/node.pid"
printf '%s\n' "$PPID" > "$VIBE_TEST_MCP_DIR/cli.pid"
/bin/sleep 60 &
child=$!
printf '%s\n' "$child" > "$VIBE_TEST_MCP_DIR/child.pid"
wait "$child""#;

const POLL: Duration = Duration::from_millis(25);
const PROCESS_APPEAR_WAIT: Duration = Duration::from_secs(20);
const CLI_STOP_WAIT: Duration = Duration::from_secs(5);
const MCP_EXIT_WAIT: Duration = Duration::from_secs(25);
const NESTED_CLEANUP_WAIT: Duration = Duration::from_secs(20);
const NORMAL_CLEANUP_WAIT: Duration = Duration::from_secs(15);
/// A short poll for a guard that may refuse and exit at once when misinvoked.
const LEADER_POLL: Duration = Duration::from_millis(1);
const GUARD_EXIT_WAIT: Duration = Duration::from_secs(5);
const CLEANUP_WAIT: Duration = Duration::from_secs(5);
/// Above the 50 s grace `vibe mcp` gives `vibe dev` after TERM.
const STOPPED_DEV_MCP_EXIT_WAIT: Duration = Duration::from_secs(70);
const STOPPED_DEV_CLEANUP_WAIT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// Scenario tests
// ---------------------------------------------------------------------------

#[test]
fn eof_ends_a_stopped_checks_nested_process_group_and_spares_another_session() {
    let (vm, machine_a) = signed_in();
    let machine_b = deploy::signed_in(&vm);
    let project_a = local_project(&machine_a, "mcp-disconnect-a", &[]);
    let project_b = local_project(&machine_b, "mcp-disconnect-b", &[]);
    let records_a = session_dir(&machine_a, "a");
    let records_b = session_dir(&machine_b, "b");
    let mut client_a = start_client(&machine_a, &records_a);
    let mut client_b = start_client(&machine_b, &records_b);
    let shell = fs::canonicalize("/bin/sh").expect("/bin/sh canonicalizes");
    let sleep = fs::canonicalize("/bin/sleep").expect("/bin/sleep canonicalizes");
    let mut guard = KillGuard::new();

    send_check(&mut client_a, &project_a.dir);
    send_check(&mut client_b, &project_b.dir);

    let a = guard.verify_session(client_a.pid(), &records_a, &shell, &sleep, None);
    let a_groups = guard.session(a).groups();
    let b = guard.verify_session(client_b.pid(), &records_b, &shell, &sleep, Some(a_groups));

    assert_no_protocol_streams(client_a.pid(), guard.session(a));
    assert_no_protocol_streams(client_b.pid(), guard.session(b));

    // The stopped CLI cannot run the project command's own TERM cleanup.
    // Only session A is stopped; session B stays the concurrent control.
    guard.stop_cli(a);
    wait::until(
        "session A's CLI child to be stopped",
        CLI_STOP_WAIT,
        POLL,
        || guard.session(a).cli.stopped().then_some(()),
    );

    let run_a = client_a.close_input().wait(MCP_EXIT_WAIT);
    assert!(
        run_a.code.is_some(),
        "session A's MCP did not exit within {MCP_EXIT_WAIT:?} after EOF during a stopped check"
    );

    let b_session = guard.session(b);
    assert!(
        b_session.mcp.running(),
        "session B's MCP exited when session A disconnected"
    );
    assert!(
        b_session.cli.running(),
        "session B's CLI child ended when session A disconnected"
    );
    assert!(
        b_session.node.running(),
        "session B's node ended when session A disconnected"
    );
    assert!(
        b_session.child.running(),
        "session B's child sleep ended when session A disconnected"
    );
    if let Some(guard_leader) = &b_session.guard_leader {
        assert!(
            guard_leader.running(),
            "session B's guard leader {} ended when session A disconnected",
            guard_leader.id.pid
        );
    }

    // On the bug this fixture regresses, only the CLI's group was killed and
    // node and its same-group child survive, so this must stay red.
    let a_gone = wait::eventually_every(NESTED_CLEANUP_WAIT, POLL, || guard.session(a).all_gone());
    let session = guard.session(a);
    assert!(
        a_gone,
        "after session A's MCP exited on EOF, its processes were still running after {NESTED_CLEANUP_WAIT:?}: {}",
        session.state_summary()
    );

    let run_b = client_b.close_input().wait(MCP_EXIT_WAIT);
    assert!(
        run_b.code.is_some(),
        "session B's MCP did not exit within {MCP_EXIT_WAIT:?} after EOF during a check"
    );
    let b_gone = wait::eventually_every(NORMAL_CLEANUP_WAIT, POLL, || guard.session(b).all_gone());
    let session = guard.session(b);
    assert!(
        b_gone,
        "after session B's MCP exited on EOF, its processes were still running after {NORMAL_CLEANUP_WAIT:?}: {}",
        session.state_summary()
    );
}

/// Misinvoking the hidden guard entry in a test-exclusive process group that
/// already has a member must not signal that existing group.
///
/// The wrapper is a direct child of the test, starts the finite companion
/// and `exec`s the real program with the hidden guard flag while the test
/// keeps its stdin pipe open. The first implementation waits for EOF and
/// then kills the whole existing group (including the companion); a safe
/// guard refuses because it is already a group leader and cannot know the
/// group is its own.
#[test]
fn a_misinvoked_process_guard_refuses_without_signalling_an_existing_private_group() {
    let machine = Machine::new();
    let dir = machine.root().join("guard-misinvocation");
    fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("cannot make {}: {error}", dir.display()));
    let pid_file = dir.join("companion.pid");
    let vibe = vm_binary();
    let expected_exe = fs::canonicalize(vibe)
        .unwrap_or_else(|error| panic!("cannot canonicalize {}: {error}", vibe.display()));
    let sleep = fs::canonicalize("/bin/sleep").expect("/bin/sleep canonicalizes");
    let test_pid = std::process::id();
    let test_group = ProcStat::read(test_pid)
        .unwrap_or_else(|| panic!("cannot read /proc/{test_pid}/stat of the test process"))
        .group;

    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(
            r#"/bin/sleep 60 </dev/null &
child=$!
printf '%s\n' "$child" > "$1"
exec "$2" "$3""#,
        )
        .arg("guard-wrapper")
        .arg(&pid_file)
        .arg(vibe)
        .arg("--vibe-process-guard")
        .current_dir(&dir)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("cannot start the guard wrapper: {error}"));
    let leader_pid = child.id();
    let input = child.stdin.take().expect("wrapper stdin pipe");
    let initial_leader_stat = ProcStat::read_raw(leader_pid);
    let mut guard = SpawnedGuard::new(child, input);

    let (leader_snapshot, mut leader_note) =
        match wait_for_guard_leader(leader_pid, test_pid, test_group, &expected_exe) {
            Ok(snapshot) => (Some(snapshot), None),
            Err(error) => (None, Some(error)),
        };

    let companion_snapshot = wait::within(
        PROCESS_APPEAR_WAIT,
        POLL,
        || -> Result<ProcSnapshot, String> {
            let pid = read_pid(&pid_file)?;
            let snapshot = ProcSnapshot::read(pid, "companion")?;
            validate_companion(&snapshot, leader_pid, test_group, &sleep)?;
            Ok(snapshot)
        },
    )
    .unwrap_or_else(|error| {
        panic!("expected the wrapper's finite companion to show a verified /proc snapshot: {error}")
    });
    let companion_pid = companion_snapshot.pid;
    let companion_fd = open_pidfd(companion_pid)
        .unwrap_or_else(|error| panic!("cannot open the companion's pidfd: {error}"));
    let companion_after = ProcSnapshot::read(companion_pid, "companion")
        .unwrap_or_else(|error| panic!("cannot revalidate the companion: {error}"));
    validate_companion(&companion_after, leader_pid, test_group, &sleep)
        .unwrap_or_else(|error| panic!("companion validation after opening its pidfd: {error}"));
    companion_snapshot
        .unchanged(&companion_after, "companion")
        .unwrap_or_else(|error| panic!("{error}"));
    guard.companion = Some(ProcessHandle {
        id: ProcessId {
            pid: companion_after.pid,
            started: companion_after.started,
        },
        pidfd: companion_fd,
    });

    if let Some(snapshot) = &leader_snapshot {
        match open_verified_process(snapshot, "guard leader") {
            Ok(handle) => guard.leader = Some(handle),
            Err(error) => leader_note = Some(error),
        }
    }

    let companion_group = companion_after.group;
    let detail = |exit: Option<&ExitStatus>| {
        format!(
            "test pid {test_pid} (pgrp {test_group}), wrapper/guard pid {leader_pid} (pgrp {}), companion pid {companion_pid} (pgrp {companion_group}, exe {}), leader verification {}, exit {}",
            initial_leader_stat.map_or_else(|| "unread".to_owned(), |stat| stat.group.to_string()),
            companion_after.exe.display(),
            leader_note.as_deref().unwrap_or("verified"),
            exit.map_or_else(
                || "not exited".to_owned(),
                |status| format!("code {:?}, signal {:?}", status.code(), status.signal())
            ),
        )
    };

    assert!(
        initial_leader_stat.is_some_and(|stat| stat.parent == test_pid
            && stat.group == leader_pid
            && stat.group != test_group),
        "expected the wrapper/guard to lead a test-private process group whose id is its pid and differs from the test process's group; {}",
        detail(None)
    );
    if let Some(snapshot) = &leader_snapshot {
        assert_eq!(
            snapshot.exe.as_path(),
            expected_exe.as_path(),
            "expected the wrapper/guard to execute the real vibe binary; {}",
            detail(None)
        );
        assert_eq!(
            snapshot.group,
            leader_pid,
            "expected the wrapper/guard to be its process group leader; {}",
            detail(None)
        );
        assert_ne!(
            snapshot.group,
            test_group,
            "expected the wrapper/guard not to share the test process's group; {}",
            detail(None)
        );
    }
    assert!(
        guard.companion.is_some(),
        "the companion pidfd guard must be installed before EOF; {}",
        detail(None)
    );

    drop(guard.input.take());
    let status = match guard.wait_exit(GUARD_EXIT_WAIT) {
        Ok(status) => status,
        Err(error) => panic!(
            "expected the process guard to exit within {GUARD_EXIT_WAIT:?} after stdin EOF: {error}; {}",
            detail(None)
        ),
    };
    let companion = guard.companion.as_ref().expect("companion guard installed");
    assert!(
        companion.running(),
        "after stdin EOF the misinvoked process guard killed an existing member of its own private process group; {}",
        detail(Some(&status))
    );
    assert_eq!(
        status.code(),
        Some(1),
        "expected the misinvoked process guard to refuse without signalling and exit with failure code 1; {}",
        detail(Some(&status))
    );
}

/// A stopped `vibe dev` inside an MCP session must not leave the real
/// private Postgres (which may be in its own process group) or its backends
/// running after EOF. The MCP's direct CLI child is stopped with SIGSTOP
/// via its verified pidfd, then EOF is closed; the session gives the CLI
/// its 50 s grace and kills it. The test waits 70 s for MCP exit (above the
/// grace) and then up to 20 s for the Postgres tree, CLI and guards to be
/// gone (about 70-90 s when green; about 100 s while red).
#[test]
fn eof_ends_a_stopped_dev_commands_private_postgres_and_backends() {
    let local = Local::new();
    let project = local_project(&local.machine, "mcp-dev-disconnect", &[]);
    local.watch(&project.dir);
    let mut client = Client::local(&local);
    let mcp_pid = client.pid();
    let test_pid = std::process::id();
    let mcp_snapshot = ProcSnapshot::read(mcp_pid, "MCP")
        .unwrap_or_else(|error| panic!("cannot read the MCP session's /proc snapshot: {error}"));
    assert_eq!(
        mcp_snapshot.parent, test_pid,
        "expected the MCP session ({mcp_pid}) to be a direct child of the test process ({test_pid})"
    );
    let mut cleanup = DevCleanupGuard::new();
    let mcp_handle = open_verified_process(&mcp_snapshot, "MCP").unwrap_or_else(|error| {
        panic!("cannot open a verified pidfd for the MCP session: {error}")
    });
    cleanup.keep("MCP", mcp_handle);

    let port = free_port();
    let port_arg = port.to_string();
    let project_arg = project
        .dir
        .to_str()
        .unwrap_or_else(|| panic!("project path is not UTF-8: {:?}", project.dir));
    let event = client.ok("vibe_dev", &["--project", project_arg, "--port", &port_arg]);
    assert_eq!(event["event"], "listening");
    assert!(
        port_open(port),
        "expected `vibe dev` to listen on port {port}"
    );

    let mcp_exe = mcp_snapshot.exe.as_path();
    let cli_snapshot = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
        find_mcp_cli_child(mcp_pid, mcp_exe, project_arg, &port_arg)
    })
    .unwrap_or_else(|error| {
        panic!(
            "expected the MCP session {mcp_pid} to have one verified direct `vibe dev` CLI child within {PROCESS_APPEAR_WAIT:?}: {error}"
        )
    });
    let cli_args_before = cmdline_args(cli_snapshot.pid)
        .unwrap_or_else(|error| panic!("cannot read the CLI child's command line: {error}"));
    let cli_handle = open_verified_process(&cli_snapshot, "CLI child").unwrap_or_else(|error| {
        panic!(
            "cannot open a verified pidfd for the CLI child {}: {error}",
            cli_snapshot.pid
        )
    });
    let cli_args_after = cmdline_args(cli_snapshot.pid)
        .unwrap_or_else(|error| panic!("cannot re-read the CLI child's command line: {error}"));
    assert_eq!(
        cli_args_before, cli_args_after,
        "the CLI child {} changed its command line while its pidfd was being opened",
        cli_snapshot.pid
    );
    let cli_index = cleanup.keep("CLI child", cli_handle);

    let postgres_bin = local_postgres_bin();
    let expected_postgres = fs::canonicalize(Path::new(&postgres_bin).join("postgres"))
        .unwrap_or_else(|error| panic!("cannot canonicalize the harness Postgres binary: {error}"));
    let postmaster_snapshot = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
        let postmaster = postmaster_of(&project.dir).ok_or_else(|| {
            "the project's postmaster.pid does not yet name a listening Postgres".to_owned()
        })?;
        let snapshot = ProcSnapshot::read(postmaster.pid, "private Postgres postmaster")?;
        if snapshot.parent != cli_snapshot.pid {
            return Err(format!(
                "private Postgres postmaster {} has parent {}, expected the CLI child {}",
                snapshot.pid, snapshot.parent, cli_snapshot.pid
            ));
        }
        if snapshot.exe.as_path() != expected_postgres.as_path() {
            return Err(format!(
                "private Postgres postmaster {} executes {}, expected {}",
                snapshot.pid,
                snapshot.exe.display(),
                expected_postgres.display()
            ));
        }
        Ok(snapshot)
    })
    .unwrap_or_else(|error| {
        panic!(
            "expected the private Postgres postmaster of the stopped dev command to be verified within {PROCESS_APPEAR_WAIT:?}: {error}"
        )
    });
    let postmaster_handle =
        open_verified_process(&postmaster_snapshot, "private Postgres postmaster")
            .unwrap_or_else(|error| {
                panic!(
                    "cannot open a verified pidfd for the private Postgres postmaster {} (PGID {}, SID {}): {error}",
                    postmaster_snapshot.pid, postmaster_snapshot.group, postmaster_snapshot.session
                )
            });
    cleanup.keep("private Postgres postmaster", postmaster_handle);

    let backends = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
        open_postgres_backends(&postmaster_snapshot)
    })
    .unwrap_or_else(|error| {
        panic!(
            "expected the private Postgres postmaster {} (PGID {}, SID {}) to have verified backends within {PROCESS_APPEAR_WAIT:?}: {error}",
            postmaster_snapshot.pid, postmaster_snapshot.group, postmaster_snapshot.session
        )
    });
    let backend_summary: Vec<String> = backends
        .iter()
        .map(|(snapshot, _)| {
            format!(
                "pid {} (PGID {}, SID {}, started {}, exe {})",
                snapshot.pid,
                snapshot.group,
                snapshot.session,
                snapshot.started,
                snapshot.exe.display()
            )
        })
        .collect();
    for (_, handle) in backends {
        cleanup.keep("Postgres backend", handle);
    }

    let vibe_descendants = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
        open_same_executable_descendants(mcp_pid, mcp_exe, &[mcp_pid, cli_snapshot.pid])
    })
    .unwrap_or_else(|error| {
        panic!(
            "failed while opening verified pidfds for descendants of the MCP session's own executable: {error}"
        )
    });
    let descendant_summary: Vec<String> = vibe_descendants
        .iter()
        .map(|(snapshot, _)| {
            format!(
                "pid {} (PGID {}, SID {})",
                snapshot.pid, snapshot.group, snapshot.session
            )
        })
        .collect();
    for (_, handle) in vibe_descendants {
        cleanup.keep("same-executable descendant", handle);
    }

    let postgres_summary = format!(
        "test pid {test_pid} (pgrp {}), MCP pid {mcp_pid} (pgrp {}), CLI pid {} (ppid {}, PGID {}, SID {}), private Postgres postmaster pid {} (ppid {}, PGID {}, SID {}, started {}, exe {}), backends [{}], same-executable descendants [{}], port {port}",
        ProcStat::read(test_pid).map_or(0, |stat| stat.group),
        mcp_snapshot.group,
        cli_snapshot.pid,
        cli_snapshot.parent,
        cli_snapshot.group,
        cli_snapshot.session,
        postmaster_snapshot.pid,
        postmaster_snapshot.parent,
        postmaster_snapshot.group,
        postmaster_snapshot.session,
        postmaster_snapshot.started,
        postmaster_snapshot.exe.display(),
        backend_summary.join("; "),
        descendant_summary.join("; "),
    );

    let cli = cleanup.handle(cli_index);
    pidfd_send_signal(&cli.pidfd, Signal::STOP).unwrap_or_else(|error| {
        panic!(
            "cannot stop the verified CLI child {} with SIGSTOP via its pidfd: {error}; {postgres_summary}",
            cli_snapshot.pid
        )
    });
    wait::within(CLI_STOP_WAIT, POLL, || {
        cleanup.handle(cli_index).stopped().then_some(()).ok_or(())
    })
    .unwrap_or_else(|()| {
        panic!(
            "the verified CLI child {} did not show stopped within {CLI_STOP_WAIT:?}; {postgres_summary}",
            cli_snapshot.pid
        )
    });

    let run = client.close_input().wait(STOPPED_DEV_MCP_EXIT_WAIT);
    assert!(
        run.code.is_some(),
        "the MCP session did not exit within {STOPPED_DEV_MCP_EXIT_WAIT:?} after EOF during a stopped `vibe dev`; {postgres_summary}\n{}",
        run.describe()
    );
    let gone = wait::eventually_every(STOPPED_DEV_CLEANUP_WAIT, POLL, || cleanup.all_gone());
    assert!(
        gone,
        "after the stopped `vibe dev` command's MCP session exited on EOF, owned processes were still running after {STOPPED_DEV_CLEANUP_WAIT:?}: {}; {postgres_summary}",
        cleanup.state_summary()
    );
    let left = local.processes_after(Duration::from_secs(5));
    assert!(
        left.is_empty(),
        "after the stopped `vibe dev` command's MCP session exited on EOF, processes of the local run were still running: {left:#?}; {postgres_summary}"
    );
}

// ---------------------------------------------------------------------------
// Scenario fixtures and assertions
// ---------------------------------------------------------------------------

fn session_dir(machine: &Machine, label: &str) -> PathBuf {
    let dir = machine.root().join(format!("mcp-disconnect-{label}"));
    fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("cannot make {}: {error}", dir.display()));
    dir
}

fn start_client(machine: &Machine, records: &Path) -> Client {
    let bin = stand_ins(&machine.root().join("bin"), &[("node", NODE_STAND_IN)]);
    let path = format!("{}:{}", bin.display(), tool_path(machine));
    let records = records.to_str().expect("records folder is UTF-8");
    let mut client = Client::start(machine, &[("PATH", &path), ("VIBE_TEST_MCP_DIR", records)]);
    client.initialize(LATEST);
    client
}

fn send_check(client: &mut Client, project: &Path) {
    let project = project.to_str().expect("project path is UTF-8");
    client.send(
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "vibe_check", "arguments": {"args": ["--project", project]}}
        })
        .to_string(),
    );
}

fn assert_no_protocol_streams(mcp_pid: u32, session: &VerifiedProcesses) {
    let protocol: Vec<PathBuf> = (0..=2)
        .map(|fd| {
            fs::read_link(format!("/proc/{mcp_pid}/fd/{fd}"))
                .expect("MCP has its three protocol streams")
        })
        .collect();
    let mut inspected = vec![
        ("node", session.node.id.pid),
        ("child", session.child.id.pid),
    ];
    if let Some(leader) = &session.guard_leader {
        inspected.push(("guard leader", leader.id.pid));
    }
    for (label, pid) in inspected {
        let entries = fs::read_dir(format!("/proc/{pid}/fd"))
            .unwrap_or_else(|error| panic!("cannot read {label} {pid}'s open files: {error}"));
        for entry in entries.flatten() {
            if let Ok(target) = fs::read_link(entry.path()) {
                assert!(
                    !protocol.contains(&target),
                    "session {label} process {pid} inherited an MCP protocol stream {target:?}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Process identity: /proc snapshots, verified pidfds and process discovery
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcStat {
    state: char,
    parent: u32,
    group: u32,
    session: u32,
    started: u64,
}

impl ProcStat {
    fn read_raw(pid: u32) -> Option<Self> {
        let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, after_name) = text.rsplit_once(')')?;
        let fields: Vec<&str> = after_name.split_whitespace().collect();
        let state = fields.first()?.chars().next()?;
        Some(Self {
            state,
            parent: fields.get(1)?.parse().ok()?,
            group: fields.get(2)?.parse().ok()?,
            session: fields.get(3)?.parse().ok()?,
            started: fields.get(19)?.parse().ok()?,
        })
    }

    fn read(pid: u32) -> Option<Self> {
        let stat = Self::read_raw(pid)?;
        if matches!(stat.state, 'Z' | 'X' | 'x') {
            return None;
        }
        Some(stat)
    }

    fn stopped(self) -> bool {
        matches!(self.state, 'T' | 't')
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessId {
    pid: u32,
    started: u64,
}

impl ProcessId {
    fn running(self) -> bool {
        ProcStat::read(self.pid).is_some_and(|stat| stat.started == self.started)
    }

    fn stopped(self) -> bool {
        ProcStat::read(self.pid).is_some_and(|stat| stat.started == self.started && stat.stopped())
    }
}

#[derive(Debug)]
struct ProcSnapshot {
    pid: u32,
    parent: u32,
    group: u32,
    session: u32,
    started: u64,
    exe: PathBuf,
}

impl ProcSnapshot {
    fn read(pid: u32, label: &str) -> Result<Self, String> {
        let stat =
            ProcStat::read(pid).ok_or_else(|| format!("{label} process {pid} is not running"))?;
        let exe = fs::read_link(format!("/proc/{pid}/exe")).map_err(|error| {
            format!("cannot read the executable of {label} process {pid}: {error}")
        })?;
        Ok(Self {
            pid,
            parent: stat.parent,
            group: stat.group,
            session: stat.session,
            started: stat.started,
            exe,
        })
    }

    fn unchanged(&self, now: &Self, label: &str) -> Result<(), String> {
        if self.pid != now.pid
            || self.parent != now.parent
            || self.group != now.group
            || self.session != now.session
            || self.started != now.started
            || self.exe.as_path() != now.exe.as_path()
        {
            return Err(format!(
                "{label} process {} changed while its pidfd was being opened",
                self.pid
            ));
        }
        Ok(())
    }

    fn summary(&self) -> String {
        format!(
            "pid {} (ppid {}, PGID {}, SID {}, started {}, exe {})",
            self.pid,
            self.parent,
            self.group,
            self.session,
            self.started,
            self.exe.display()
        )
    }
}

#[derive(Debug)]
struct ProcessHandle {
    id: ProcessId,
    pidfd: OwnedFd,
}

impl ProcessHandle {
    fn verified(snapshot: &ProcSnapshot, pidfd: OwnedFd) -> Self {
        Self {
            id: ProcessId {
                pid: snapshot.pid,
                started: snapshot.started,
            },
            pidfd,
        }
    }

    fn running(&self) -> bool {
        self.id.running()
    }

    fn stopped(&self) -> bool {
        self.id.stopped()
    }
}

fn read_pid(path: &Path) -> Result<u32, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let line = text.lines().next().map(str::trim).unwrap_or("");
    line.parse::<u32>().map_err(|error| {
        format!(
            "{} does not hold a process id ({line:?}): {error}",
            path.display()
        )
    })
}

fn open_pidfd(pid: u32) -> Result<OwnedFd, String> {
    let raw =
        i32::try_from(pid).map_err(|_| format!("process id {pid} does not fit in a pidfd pid"))?;
    let pid = Pid::from_raw(raw).ok_or_else(|| format!("process id {pid} is zero"))?;
    pidfd_open(pid, PidfdFlags::empty())
        .map_err(|error| format!("cannot open a pidfd for process {pid}: {error}"))
}

fn open_verified_process(snapshot: &ProcSnapshot, label: &str) -> Result<ProcessHandle, String> {
    let pidfd = open_pidfd(snapshot.pid)?;
    let after = ProcSnapshot::read(snapshot.pid, label)?;
    snapshot.unchanged(&after, label)?;
    Ok(ProcessHandle::verified(&after, pidfd))
}

fn live_proc_pids() -> Result<Vec<u32>, String> {
    let entries = fs::read_dir("/proc").map_err(|error| format!("cannot read /proc: {error}"))?;
    let mut pids = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        pids.push(pid);
    }
    pids.sort_unstable();
    Ok(pids)
}

fn descendants_of(root: u32) -> Result<Vec<u32>, String> {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for pid in live_proc_pids()? {
        if pid == root {
            continue;
        }
        let Some(stat) = ProcStat::read(pid) else {
            continue;
        };
        children.entry(stat.parent).or_default().push(pid);
    }
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        let Some(kids) = children.get(&parent) else {
            continue;
        };
        for &kid in kids {
            if seen.insert(kid) {
                found.push(kid);
                frontier.push(kid);
            }
        }
    }
    found.sort_unstable();
    Ok(found)
}

fn cmdline_args(pid: u32) -> Result<Vec<String>, String> {
    let bytes = fs::read(format!("/proc/{pid}/cmdline"))
        .map_err(|error| format!("cannot read /proc/{pid}/cmdline: {error}"))?;
    Ok(bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect())
}

fn find_mcp_cli_child(
    mcp_pid: u32,
    mcp_exe: &Path,
    project: &str,
    port: &str,
) -> Result<ProcSnapshot, String> {
    let test_pid = std::process::id();
    let mut candidates = Vec::new();
    for pid in live_proc_pids()? {
        if pid == mcp_pid || pid == test_pid {
            continue;
        }
        let Some(stat) = ProcStat::read(pid) else {
            continue;
        };
        if stat.parent != mcp_pid {
            continue;
        }
        let Ok(exe) = fs::read_link(format!("/proc/{pid}/exe")) else {
            continue;
        };
        if exe.as_path() != mcp_exe {
            continue;
        }
        let snapshot = ProcSnapshot::read(pid, "CLI child")?;
        let args = cmdline_args(pid)?;
        let has = |needle: &str| args.iter().any(|arg| arg == needle);
        if has("dev") && has("--project") && has(project) && has("--port") && has(port) {
            candidates.push(snapshot);
        }
    }
    match candidates.len() {
        0 => Err(format!(
            "no direct child of MCP {mcp_pid} runs the same executable with dev, --project {project:?} and --port {port}"
        )),
        1 => candidates
            .into_iter()
            .next()
            .ok_or_else(|| "expected one verified CLI child".to_owned()),
        count => Err(format!(
            "expected one direct child of MCP {mcp_pid} running dev for the project, found {count}: {:?}",
            candidates
                .iter()
                .map(|snapshot| snapshot.pid)
                .collect::<Vec<_>>()
        )),
    }
}

fn open_postgres_backends(
    postmaster: &ProcSnapshot,
) -> Result<Vec<(ProcSnapshot, ProcessHandle)>, String> {
    let mut opened = Vec::new();
    for pid in descendants_of(postmaster.pid)? {
        let snapshot = ProcSnapshot::read(pid, "Postgres backend")?;
        if snapshot.exe.as_path() != postmaster.exe.as_path() {
            return Err(format!(
                "descendant {pid} of the private Postgres postmaster {} executes {}, expected {}",
                postmaster.pid,
                snapshot.exe.display(),
                postmaster.exe.display()
            ));
        }
        let handle = open_verified_process(&snapshot, "Postgres backend")?;
        opened.push((snapshot, handle));
    }
    if opened.is_empty() {
        return Err(format!(
            "no Postgres backend (a descendant of postmaster {}) was visible",
            postmaster.pid
        ));
    }
    Ok(opened)
}

fn open_same_executable_descendants(
    root_pid: u32,
    exe: &Path,
    exclude: &[u32],
) -> Result<Vec<(ProcSnapshot, ProcessHandle)>, String> {
    let mut opened = Vec::new();
    for pid in descendants_of(root_pid)? {
        if exclude.contains(&pid) || ProcStat::read(pid).is_none() {
            continue;
        }
        let Ok(snapshot) = ProcSnapshot::read(pid, "same-executable descendant") else {
            continue;
        };
        if snapshot.exe.as_path() != exe {
            continue;
        }
        let handle = open_verified_process(&snapshot, "same-executable descendant")?;
        opened.push((snapshot, handle));
    }
    Ok(opened)
}

fn validate_companion(
    snapshot: &ProcSnapshot,
    leader_pid: u32,
    test_group: u32,
    sleep: &Path,
) -> Result<(), String> {
    if snapshot.parent != leader_pid {
        return Err(format!(
            "companion {} has parent {}, expected the wrapper/guard {}",
            snapshot.pid, snapshot.parent, leader_pid
        ));
    }
    if snapshot.group != leader_pid {
        return Err(format!(
            "companion {} is in group {}, expected the wrapper/guard's group {leader_pid}",
            snapshot.pid, snapshot.group
        ));
    }
    if snapshot.group == test_group {
        return Err(format!(
            "companion {} shares the test process's group {test_group}",
            snapshot.pid
        ));
    }
    if snapshot.exe.as_path() != sleep {
        return Err(format!(
            "companion {} executes {}, expected {}",
            snapshot.pid,
            snapshot.exe.display(),
            sleep.display()
        ));
    }
    Ok(())
}

fn wait_for_guard_leader(
    leader_pid: u32,
    test_pid: u32,
    test_group: u32,
    expected_exe: &Path,
) -> Result<ProcSnapshot, String> {
    let looked = wait::probe(PROCESS_APPEAR_WAIT, LEADER_POLL, || {
        let Some(stat) = ProcStat::read(leader_pid) else {
            return wait::Probe::GiveUp(format!(
                "process guard {leader_pid} ended before its executable could be verified"
            ));
        };
        if stat.parent != test_pid || stat.group != leader_pid || stat.group == test_group {
            return wait::Probe::GiveUp(format!(
                "process guard {leader_pid} has parent {} and group {}, expected parent {test_pid}, group {leader_pid} different from the test group {test_group}",
                stat.parent, stat.group
            ));
        }
        let exe = match fs::read_link(format!("/proc/{leader_pid}/exe")) {
            Ok(exe) => exe,
            Err(error) => {
                return wait::Probe::GiveUp(format!(
                    "cannot read the executable of process guard {leader_pid}: {error}"
                ));
            }
        };
        if exe.as_path() != expected_exe {
            return wait::Probe::Again(format!(
                "process guard {leader_pid} runs {} instead of {}",
                exe.display(),
                expected_exe.display()
            ));
        }
        match ProcSnapshot::read(leader_pid, "guard leader") {
            Ok(snapshot)
                if snapshot.parent == test_pid
                    && snapshot.group == leader_pid
                    && snapshot.group != test_group
                    && snapshot.exe.as_path() == expected_exe =>
            {
                wait::Probe::Done(snapshot)
            }
            Ok(snapshot) => wait::Probe::GiveUp(format!(
                "process guard {leader_pid} changed during verification: parent {}, group {}, exe {}",
                snapshot.parent,
                snapshot.group,
                snapshot.exe.display()
            )),
            Err(error) => wait::Probe::GiveUp(error),
        }
    });
    match looked {
        Ok(snapshot) => Ok(snapshot),
        Err(wait::Missed::TimedOut(seen)) => Err(seen),
        Err(wait::Missed::GaveUp(seen)) => Err(seen),
    }
}

// ---------------------------------------------------------------------------
// Process chain verification
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct SessionGroups {
    mcp: u32,
    cli: u32,
    tool: u32,
}

#[derive(Debug)]
struct VerifiedProcesses {
    mcp: ProcessId,
    cli: ProcessHandle,
    node: ProcessHandle,
    child: ProcessHandle,
    /// Present when node joined a separate guard process's group instead of
    /// leading its own group.
    guard_leader: Option<ProcessHandle>,
    mcp_group: u32,
    cli_group: u32,
    tool_group: u32,
}

impl VerifiedProcesses {
    fn groups(&self) -> SessionGroups {
        SessionGroups {
            mcp: self.mcp_group,
            cli: self.cli_group,
            tool: self.tool_group,
        }
    }

    fn all_gone(&self) -> bool {
        !self.cli.running()
            && !self.node.running()
            && !self.child.running()
            && self
                .guard_leader
                .as_ref()
                .is_none_or(|leader| !leader.running())
    }

    fn state_summary(&self) -> String {
        let guard_leader = self.guard_leader.as_ref().map_or_else(
            || "none".to_owned(),
            |leader| format!("{} (pid {})", leader.running(), leader.id.pid),
        );
        format!(
            "cli={} (pid {}), node={} (pid {}), child={} (pid {}), guard_leader={guard_leader}",
            self.cli.running(),
            self.cli.id.pid,
            self.node.running(),
            self.node.id.pid,
            self.child.running(),
            self.child.id.pid,
        )
    }
}

/// Pidfds opened for one process chain, before the chain is re-verified.
struct OpenedPidfds {
    cli: OwnedFd,
    node: OwnedFd,
    child: OwnedFd,
    guard_leader: Option<OwnedFd>,
}

/// One complete MCP -> CLI -> (node, optional guard leader) -> child process
/// chain and the executable identities it must have.
struct ProcessChain<'a> {
    mcp: ProcSnapshot,
    cli: ProcSnapshot,
    node: ProcSnapshot,
    child: ProcSnapshot,
    /// Present when node joined a separate guard process's group instead of
    /// leading its own group.
    guard_leader: Option<ProcSnapshot>,
    shell: &'a Path,
    sleep: &'a Path,
}

impl<'a> ProcessChain<'a> {
    fn read(
        mcp_pid: u32,
        records: &Path,
        shell: &'a Path,
        sleep: &'a Path,
    ) -> Result<Self, String> {
        let cli_pid = read_pid(&records.join("cli.pid"))?;
        let node_pid = read_pid(&records.join("node.pid"))?;
        let child_pid = read_pid(&records.join("child.pid"))?;
        let mcp = ProcSnapshot::read(mcp_pid, "MCP")?;
        let cli = ProcSnapshot::read(cli_pid, "CLI")?;
        let node = ProcSnapshot::read(node_pid, "node")?;
        let child = ProcSnapshot::read(child_pid, "child")?;
        let guard_leader_pid = (node.group != node.pid).then_some(node.group);
        let guard_leader = match guard_leader_pid {
            Some(pid) => Some(ProcSnapshot::read(pid, "guard leader")?),
            None => None,
        };
        Ok(Self {
            mcp,
            cli,
            node,
            child,
            guard_leader,
            shell,
            sleep,
        })
    }

    fn reread(&self) -> Result<Self, String> {
        let mcp = ProcSnapshot::read(self.mcp.pid, "MCP")?;
        let cli = ProcSnapshot::read(self.cli.pid, "CLI")?;
        let node = ProcSnapshot::read(self.node.pid, "node")?;
        let child = ProcSnapshot::read(self.child.pid, "child")?;
        let guard_leader = match self.guard_leader.as_ref() {
            Some(leader) => Some(ProcSnapshot::read(leader.pid, "guard leader")?),
            None => None,
        };
        Ok(Self {
            mcp,
            cli,
            node,
            child,
            guard_leader,
            shell: self.shell,
            sleep: self.sleep,
        })
    }

    fn validate(&self, mcp_pid: u32, other: Option<SessionGroups>) -> Result<(), String> {
        if self.mcp.pid != mcp_pid {
            return Err(format!(
                "MCP snapshot is for {}, not {mcp_pid}",
                self.mcp.pid
            ));
        }
        self.validate_ancestry()?;
        self.validate_groups(other)?;
        self.validate_guard_leader()?;
        self.validate_executables()
    }

    fn validate_ancestry(&self) -> Result<(), String> {
        if self.cli.parent != self.mcp.pid {
            return Err(format!(
                "CLI {} has parent {}, expected MCP {}",
                self.cli.pid, self.cli.parent, self.mcp.pid
            ));
        }
        if self.node.parent != self.cli.pid {
            return Err(format!(
                "node {} has parent {}, expected CLI {}",
                self.node.pid, self.node.parent, self.cli.pid
            ));
        }
        if self.child.parent != self.node.pid {
            return Err(format!(
                "child {} has parent {}, expected node {}",
                self.child.pid, self.child.parent, self.node.pid
            ));
        }
        Ok(())
    }

    fn validate_groups(&self, other: Option<SessionGroups>) -> Result<(), String> {
        if self.cli.group != self.cli.pid {
            return Err(format!(
                "CLI {} is in group {}, expected its own group",
                self.cli.pid, self.cli.group
            ));
        }
        if self.cli.group == self.mcp.group {
            return Err(format!(
                "CLI {} shares the MCP's group {}",
                self.cli.pid, self.mcp.group
            ));
        }
        let tool_group = self.node.group;
        if tool_group == self.cli.group {
            return Err(format!(
                "node {} shares CLI {}'s group {tool_group}",
                self.node.pid, self.cli.pid
            ));
        }
        if tool_group == self.mcp.group {
            return Err(format!(
                "node {} shares the MCP's group {tool_group}",
                self.node.pid
            ));
        }
        if tool_group == self.node.pid {
            if let Some(leader) = &self.guard_leader {
                return Err(format!(
                    "node {} leads its own group {tool_group}, so guard leader {} was unexpected",
                    self.node.pid, leader.pid
                ));
            }
        } else {
            let Some(leader) = &self.guard_leader else {
                return Err(format!(
                    "node {} is in group {tool_group}, whose leader {tool_group} was not read",
                    self.node.pid
                ));
            };
            if leader.pid != tool_group {
                return Err(format!(
                    "guard leader {} is not the leader of node {}'s group {tool_group}",
                    leader.pid, self.node.pid
                ));
            }
            if leader.group != leader.pid {
                return Err(format!(
                    "guard leader {} is in group {}, expected its own group",
                    leader.pid, leader.group
                ));
            }
        }
        if self.child.group != tool_group {
            return Err(format!(
                "child {} is in group {}, expected node {}'s group {tool_group}",
                self.child.pid, self.child.group, self.node.pid
            ));
        }
        if let Some(other) = other {
            self.validate_isolation(other)?;
        }
        Ok(())
    }

    fn validate_isolation(&self, other: SessionGroups) -> Result<(), String> {
        let tool_group = self.node.group;
        if tool_group == other.tool {
            return Err(format!(
                "session tool group {tool_group} is the other session's tool group"
            ));
        }
        if tool_group == other.cli {
            return Err(format!(
                "session tool group {tool_group} is the other session's CLI group"
            ));
        }
        if tool_group == other.mcp {
            return Err(format!(
                "session tool group {tool_group} is the other session's MCP group"
            ));
        }
        if other.tool == self.cli.group {
            return Err(format!(
                "the other session's tool group {} is this session's CLI group",
                other.tool
            ));
        }
        if other.tool == self.mcp.group {
            return Err(format!(
                "the other session's tool group {} is this session's MCP group",
                other.tool
            ));
        }
        if self.cli.group == other.cli {
            return Err(format!(
                "this session's CLI group {} is the other session's CLI group",
                self.cli.group
            ));
        }
        Ok(())
    }

    fn validate_guard_leader(&self) -> Result<(), String> {
        let Some(leader) = &self.guard_leader else {
            return Ok(());
        };
        if self.node.group == self.node.pid {
            // validate_groups already refused the unexpected leader.
            return Ok(());
        }
        if leader.parent != self.cli.pid {
            return Err(format!(
                "guard leader {} has parent {}, expected CLI {}",
                leader.pid, leader.parent, self.cli.pid
            ));
        }
        if leader.exe.as_path() != self.mcp.exe.as_path() {
            return Err(format!(
                "guard leader executable {} does not match the MCP/CLI executable {}",
                leader.exe.display(),
                self.mcp.exe.display()
            ));
        }
        if leader.pid == self.cli.pid || leader.pid == self.node.pid || leader.pid == self.child.pid
        {
            return Err(format!(
                "guard leader {} is not distinct from CLI {} node {} or child {}",
                leader.pid, self.cli.pid, self.node.pid, self.child.pid
            ));
        }
        Ok(())
    }

    fn validate_executables(&self) -> Result<(), String> {
        if self.cli.exe.as_path() != self.mcp.exe.as_path() {
            return Err(format!(
                "CLI executable {} does not match MCP executable {}",
                self.cli.exe.display(),
                self.mcp.exe.display()
            ));
        }
        if self.node.exe.as_path() != self.shell {
            return Err(format!(
                "node executable {} is not the expected shell {}",
                self.node.exe.display(),
                self.shell.display()
            ));
        }
        if self.child.exe.as_path() != self.sleep {
            return Err(format!(
                "child executable {} is not the expected sleep {}",
                self.child.exe.display(),
                self.sleep.display()
            ));
        }
        Ok(())
    }

    fn unchanged(&self, after: &Self) -> Result<(), String> {
        self.mcp.unchanged(&after.mcp, "MCP")?;
        self.cli.unchanged(&after.cli, "CLI")?;
        self.node.unchanged(&after.node, "node")?;
        self.child.unchanged(&after.child, "child")?;
        match (&self.guard_leader, &after.guard_leader) {
            (Some(before), Some(after)) => before.unchanged(after, "guard leader")?,
            (None, None) => {}
            _ => {
                return Err("guard leader changed while its pidfd was being opened".to_owned());
            }
        }
        Ok(())
    }

    fn open_pidfds(&self) -> Result<OpenedPidfds, String> {
        let cli = open_pidfd(self.cli.pid)?;
        let node = open_pidfd(self.node.pid)?;
        let child = open_pidfd(self.child.pid)?;
        let guard_leader = match self.guard_leader.as_ref() {
            Some(leader) => Some(open_pidfd(leader.pid)?),
            None => None,
        };
        Ok(OpenedPidfds {
            cli,
            node,
            child,
            guard_leader,
        })
    }

    fn verify(
        mcp_pid: u32,
        records: &Path,
        shell: &'a Path,
        sleep: &'a Path,
        other: Option<SessionGroups>,
    ) -> Result<VerifiedProcesses, String> {
        let before = Self::read(mcp_pid, records, shell, sleep)?;
        before
            .validate(mcp_pid, other)
            .map_err(|error| format!("{error}; chain {}", before.state_summary()))?;
        // Every handle is opened before its process is verified again, and an
        // unverified handle is only dropped (closed), never signalled or kept.
        let pidfds = before.open_pidfds()?;
        let after = before.reread()?;
        after
            .validate(mcp_pid, other)
            .map_err(|error| format!("{error}; chain {}", after.state_summary()))?;
        before.unchanged(&after)?;
        after.into_verified(pidfds)
    }

    fn into_verified(self, pidfds: OpenedPidfds) -> Result<VerifiedProcesses, String> {
        let guard_leader = match (pidfds.guard_leader, self.guard_leader.as_ref()) {
            (Some(pidfd), Some(snapshot)) => Some(ProcessHandle::verified(snapshot, pidfd)),
            (None, None) => None,
            _ => return Err("guard leader handle changed while it was being verified".to_owned()),
        };
        Ok(VerifiedProcesses {
            mcp: ProcessId {
                pid: self.mcp.pid,
                started: self.mcp.started,
            },
            cli: ProcessHandle::verified(&self.cli, pidfds.cli),
            node: ProcessHandle::verified(&self.node, pidfds.node),
            child: ProcessHandle::verified(&self.child, pidfds.child),
            guard_leader,
            mcp_group: self.mcp.group,
            cli_group: self.cli.group,
            tool_group: self.node.group,
        })
    }

    fn state_summary(&self) -> String {
        let guard_leader = self
            .guard_leader
            .as_ref()
            .map_or_else(|| "none".to_owned(), ProcSnapshot::summary);
        format!(
            "MCP {}, CLI {}, node {}, child {}, guard leader {guard_leader}",
            self.mcp.summary(),
            self.cli.summary(),
            self.node.summary(),
            self.child.summary(),
        )
    }
}

// ---------------------------------------------------------------------------
// RAII cleanup guards: signals only through verified pidfds
// ---------------------------------------------------------------------------

struct KillGuard {
    sessions: Vec<VerifiedProcesses>,
}

impl KillGuard {
    fn new() -> Self {
        Self {
            sessions: Vec::new(),
        }
    }

    fn verify_session(
        &mut self,
        mcp_pid: u32,
        records: &Path,
        shell: &Path,
        sleep: &Path,
        other: Option<SessionGroups>,
    ) -> usize {
        let verified = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
            ProcessChain::verify(mcp_pid, records, shell, sleep, other)
        })
        .unwrap_or_else(|error| {
            panic!(
                "the MCP session at {mcp_pid} did not show a verified CLI -> node -> child chain (with any guard leader) within {PROCESS_APPEAR_WAIT:?}: {error}"
            )
        });
        let index = self.sessions.len();
        self.sessions.push(verified);
        index
    }

    fn session(&self, index: usize) -> &VerifiedProcesses {
        self.sessions.get(index).expect("a verified session")
    }

    fn stop_cli(&self, index: usize) {
        let cli = &self.session(index).cli;
        pidfd_send_signal(&cli.pidfd, Signal::STOP).unwrap_or_else(|error| {
            panic!("cannot stop session {index}'s CLI child with SIGSTOP via its pidfd: {error}")
        });
    }
}

impl Drop for KillGuard {
    fn drop(&mut self) {
        for session in &self.sessions {
            for handle in [&session.cli, &session.node, &session.child] {
                // Each handle was verified at the pidfd's process start; ESRCH
                // means it already ended. Dropping must not panic while a test
                // unwinds, and a failed send cannot reach another process.
                let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
            }
            if let Some(leader) = &session.guard_leader {
                let _sent = pidfd_send_signal(&leader.pidfd, Signal::KILL);
            }
        }
    }
}

struct SpawnedGuard {
    child: Option<Child>,
    input: Option<ChildStdin>,
    leader: Option<ProcessHandle>,
    companion: Option<ProcessHandle>,
}

impl SpawnedGuard {
    fn new(child: Child, input: ChildStdin) -> Self {
        Self {
            child: Some(child),
            input: Some(input),
            leader: None,
            companion: None,
        }
    }

    fn wait_exit(&mut self, limit: Duration) -> Result<ExitStatus, String> {
        let status = {
            let child = self
                .child
                .as_mut()
                .ok_or_else(|| "the process guard was already reaped".to_owned())?;
            wait::within(limit, POLL, || {
                child
                    .try_wait()
                    .map_err(|error| format!("cannot wait for the process guard: {error}"))?
                    .ok_or_else(|| "the process guard is still running".to_owned())
            })
        };
        match status {
            Ok(status) => {
                self.child = None;
                Ok(status)
            }
            Err(error) => Err(error),
        }
    }
}

impl Drop for SpawnedGuard {
    fn drop(&mut self) {
        drop(self.input.take());
        if let Some(handle) = &self.leader {
            let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
        }
        if let Some(handle) = &self.companion {
            let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
        }
        if let Some(child) = self.child.as_mut() {
            let _reaped = wait::within(CLEANUP_WAIT, POLL, || {
                child.try_wait().ok().flatten().ok_or(())
            });
        }
        if let Some(companion) = &self.companion {
            let _gone = wait::within(CLEANUP_WAIT, POLL, || {
                (!companion.running()).then_some(()).ok_or(())
            });
        }
    }
}

struct DevCleanupGuard {
    handles: Vec<(&'static str, ProcessHandle)>,
}

impl DevCleanupGuard {
    fn new() -> Self {
        Self {
            handles: Vec::new(),
        }
    }

    fn keep(&mut self, label: &'static str, handle: ProcessHandle) -> usize {
        let index = self.handles.len();
        self.handles.push((label, handle));
        index
    }

    fn handle(&self, index: usize) -> &ProcessHandle {
        &self
            .handles
            .get(index)
            .expect("a verified process handle")
            .1
    }

    fn all_gone(&self) -> bool {
        self.handles.iter().all(|(_, handle)| !handle.running())
    }

    fn state_summary(&self) -> String {
        self.handles
            .iter()
            .map(|(label, handle)| {
                let state = if handle.running() { "running" } else { "gone" };
                format!(
                    "{label} pid {} (started {}, {state})",
                    handle.id.pid, handle.id.started
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

impl Drop for DevCleanupGuard {
    fn drop(&mut self) {
        for (_, handle) in &self.handles {
            let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
        }
        let _gone = wait::within(CLEANUP_WAIT, POLL, || {
            self.all_gone().then_some(()).ok_or(())
        });
    }
}
