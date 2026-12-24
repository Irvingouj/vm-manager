//! A stopped `vibe check` started by an MCP session must not keep its nested
//! process group alive after that session disconnects, and another MCP
//! session's check must keep running meanwhile.
//!
//! Linux only: the fixture verifies `/proc/<pid>/stat`, `/proc/<pid>/exe` and
//! holds verified pidfds for every process it may signal.
//!
//! Coverage notes for issue #207 (review-only paths):
//! - Postgres `Server::ready` calls `child.try_wait()`. The normal case where
//!   the postmaster exits before ready (so `try_wait` returns `Ok(Some)` and
//!   reaps it) is covered elsewhere by the private-Postgres failure tests. The
//!   lost-ownership case where `try_wait` returns `ECHILD` (and `Server::stop`
//!   must clear a bare pid/unguarded group and avoid an unconditional
//!   `start_kill` at its tail) cannot be induced safely or deterministically
//!   through public behavior: only the parent process can reap or lose
//!   ownership of its direct child, the product has no test switch for it,
//!   and altering test-wide `SIGCHLD` disposition or using ptrace would be
//!   unsafe, non-test, or affect unrelated children. That lost-ownership path
//!   remains code-review-only coverage.
//! - Process-guard start cancellation (dropping the start future between
//!   spawning the hidden guard and reading its readiness byte) likewise has
//!   no public switch or deterministic timing trigger. The public misinvoked
//!   guard scenario covers refusal without signalling, while the cancellation
//!   path remains code-review-only coverage.

#![cfg(target_os = "linux")]

#[path = "mcp_disconnect_cleanup/chain.rs"]
mod chain;
#[path = "mcp_disconnect_cleanup/cleanup.rs"]
mod cleanup;
#[path = "mcp_disconnect_cleanup/process.rs"]
mod process;

use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use blackbox::deploy::{self, tool_path};
use blackbox::dev::free_port;
use blackbox::local::{Local, local_postgres_bin, local_project, port_open, postmaster_of};
use blackbox::mcp::{Client, LATEST};
use blackbox::program::vm_binary;
use blackbox::project::{signed_in, stand_ins};
use blackbox::tool::Machine;
use blackbox::wait;
use rustix::process::{Signal, pidfd_send_signal};
use serde_json::json;

use chain::VerifiedProcesses;
use cleanup::{DevCleanupGuard, KillGuard, SpawnedGuard};
use process::{
    ProcSnapshot, ProcStat, ProcessHandle, ProcessId, cmdline_args, find_mcp_cli_child, open_pidfd,
    open_postgres_backends, open_same_executable_descendants, open_verified_process, read_pid,
};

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
        let stat = match ProcStat::probe(leader_pid) {
            Ok(Some(stat)) => stat,
            Ok(None) => {
                return wait::Probe::GiveUp(format!(
                    "process guard {leader_pid} ended before its executable could be verified"
                ));
            }
            Err(error) => {
                return wait::Probe::GiveUp(format!(
                    "cannot read the state of process guard {leader_pid}: {error}"
                ));
            }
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
