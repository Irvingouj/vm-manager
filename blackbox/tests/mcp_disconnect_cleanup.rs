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
//! - Killing a verified supervisor through its pidfd while the connected RPC is
//!   in flight or while EOF cleanup is due is covered below: the call must be
//!   an explicit failure (never success) and EOF must exit nonzero with no
//!   owned process left. Supervisor failures that cannot be selectively
//!   injected through public behavior (a truncated/invalid terminal record,
//!   start failure, or a cleanup wait timing out) have no product test switch
//!   or unsafe hook and remain review-only coverage; the public controls here
//!   cover failed managed commands, normal exit, two sessions, and a released
//!   browser.

#![cfg(target_os = "linux")]

#[path = "mcp_disconnect_cleanup/chain.rs"]
mod chain;
#[path = "mcp_disconnect_cleanup/cleanup.rs"]
mod cleanup;
#[path = "mcp_disconnect_cleanup/process.rs"]
mod process;
#[path = "mcp_disconnect_cleanup/push.rs"]
mod push;
#[path = "mcp_disconnect_cleanup/push_chain.rs"]
mod push_chain;
#[path = "mcp_disconnect_cleanup/readiness.rs"]
mod readiness;
#[path = "mcp_disconnect_cleanup/supervisor_control.rs"]
mod supervisor_control;

use std::fs;
use std::fs::File;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use blackbox::browser::{query_param, url};
use blackbox::deploy::{self, tool_path};
use blackbox::dev::free_port;
use blackbox::local::{Local, local_postgres_bin, local_project, port_open, postmaster_of};
use blackbox::mcp::{Client, LATEST, command_json};
use blackbox::program::vm_binary;
use blackbox::project::{signed_in, stand_ins};
use blackbox::sdk::TempProject;
use blackbox::sessions::{ADA, Installation};
use blackbox::storage::mkfifo;
use blackbox::tool::Machine;
use blackbox::tool_sign_ins::{BrowserCommand, Decision, OPEN_TIMEOUT};
use blackbox::wait;
use rustix::event::PollFlags;
use rustix::fs::{Mode, OFlags};
use rustix::process::{Signal, pidfd_send_signal};
use serde_json::json;

use chain::VerifiedProcesses;
use cleanup::{DevCleanupGuard, KillGuard, SpawnedGuard, stop_cli_and_wait_stopped};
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
/// How long a companion must stay alive after the guard's refusal, so a
/// group kill that the guard issued before exiting is seen as a death and
/// not missed in the scheduling gap before the guard was reaped.
const COMPANION_SURVIVAL_WAIT: Duration = Duration::from_secs(1);
const CLEANUP_WAIT: Duration = Duration::from_secs(5);
/// Above the 50 s grace `vibe mcp` gives `vibe dev` after TERM.
const STOPPED_DEV_MCP_EXIT_WAIT: Duration = Duration::from_secs(70);
const STOPPED_DEV_CLEANUP_WAIT: Duration = Duration::from_secs(20);
/// Signal 15 (SIGTERM) is bit 14 (0x4000) in a Linux `/proc/<pid>/status`
/// pending-signal mask (`ShdPnd` or `SigPnd`).
const SIGTERM_PENDING_BIT: u64 = 1 << 14;

// ---------------------------------------------------------------------------
// Scenario tests
// ---------------------------------------------------------------------------

#[test]
fn eof_during_local_git_pack_verification_of_an_approved_push_cancels_before_transmission() {
    push::run();
}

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
    stop_cli_and_wait_stopped(
        &guard.session(a).cli,
        "session A's CLI child to be stopped",
        "",
    );
    if let Some(supervisor) = &guard.session(a).supervisor {
        assert!(
            supervisor.running() && !supervisor.stopped(),
            "stopping session A's real CLI must not stop or pause its supervisor {}",
            supervisor.id.pid
        );
    }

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
    if let Some(supervisor) = &b_session.supervisor {
        assert!(
            supervisor.running(),
            "session B's supervisor {} ended when session A disconnected",
            supervisor.id.pid
        );
    }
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

/// Which stdin lifeline the misinvoked guard sees after the wrapper is
/// released to `exec` it.
#[derive(Clone, Copy)]
enum StdinLifeline {
    /// Close stdin (EOF) as soon as the wrapper is released. This preserves
    /// the original regression: a guard that waits for EOF and then kills
    /// the group it already leads kills the existing companion.
    ClosedAfterRelease,
    /// Keep the stdin writer open. An already-leading guard must refuse
    /// immediately without waiting on its lifeline.
    KeptOpen,
}

/// What a post-exec probe of the wrapper/guard process saw. A correct
/// immediate refusal can exit before `/proc/<pid>/exe` is read, so `Gone`
/// is a legal observation after the pre-exec wrapper was verified.
enum LeaderAfterExec {
    Snapshot(ProcSnapshot),
    Gone,
    Invalid(String),
}

/// The identities a misinvoked-guard failure message names.
struct GuardDetails<'a> {
    test_pid: u32,
    test_group: u32,
    leader_pid: u32,
    wrapper_started: u64,
    initial_group: Option<u32>,
    companion_pid: u32,
    companion_group: u32,
    companion_exe: &'a Path,
}

impl GuardDetails<'_> {
    fn describe(&self, leader_note: &str, exit: Option<&ExitStatus>) -> String {
        format!(
            "test pid {} (pgrp {}), wrapper/guard pid {} (pgrp {}, started {}), companion pid {} (pgrp {}, exe {}), leader verification {}, exit {}",
            self.test_pid,
            self.test_group,
            self.leader_pid,
            self.initial_group
                .map_or_else(|| "unread".to_owned(), |group| group.to_string()),
            self.wrapper_started,
            self.companion_pid,
            self.companion_group,
            self.companion_exe.display(),
            leader_note,
            exit.map_or_else(
                || "not exited".to_owned(),
                |status| format!("code {:?}, signal {:?}", status.code(), status.signal())
            ),
        )
    }
}

/// Contract timing: "the session ends every owned process group itself
/// before the session exits." On the first exit-ready observation of the
/// MCP session's verified pidfd, every owned CLI/guard/nested-process pidfd
/// must already be exit-ready. This is the check the existing after-exit
/// wait tests did not make: they let the session exit first and waited up to
/// 20 seconds for what remained.
#[test]
fn a_stopped_checks_owned_processes_are_exit_ready_when_the_mcp_session_exits() {
    let (_vm, machine) = signed_in();
    let project = local_project(&machine, "mcp-instant-check", &[]);
    let records = session_dir(&machine, "instant-check");
    let mut client = start_client(&machine, &records);
    let shell = fs::canonicalize("/bin/sh").expect("/bin/sh canonicalizes");
    let sleep = fs::canonicalize("/bin/sleep").expect("/bin/sleep canonicalizes");
    let mut guard = KillGuard::new();

    send_check(&mut client, &project.dir);
    let a = guard.verify_session(client.pid(), &records, &shell, &sleep, None);
    stop_cli_and_wait_stopped(
        &guard.session(a).cli,
        "the stopped session's CLI child to be stopped",
        "",
    );
    if let Some(supervisor) = &guard.session(a).supervisor {
        assert!(
            supervisor.running() && !supervisor.stopped(),
            "stopping the real CLI must not stop or pause its supervisor {}",
            supervisor.id.pid
        );
    }

    let running = client.close_input();
    let not_ready = {
        let session = guard.session(a);
        let mut owned: Vec<(&'static str, &ProcessHandle)> = vec![
            ("CLI child", &session.cli),
            ("node", &session.node),
            ("child", &session.child),
        ];
        if let Some(supervisor) = &session.supervisor {
            owned.push(("supervisor", supervisor));
        }
        if let Some(leader) = &session.guard_leader {
            owned.push(("guard leader", leader));
        }
        readiness::wait_for_mcp_exit_and_probe_owned(&session.mcp, &owned, MCP_EXIT_WAIT)
            .unwrap_or_else(|error| {
                panic!(
                    "could not observe the MCP session's pidfd exit readiness: {error}; {}",
                    session.state_summary()
                )
            })
    };
    assert!(
        not_ready.is_empty(),
        "when the MCP session first became exit-ready on its pidfd, owned process pidfds were not already exit-ready: {not_ready:?}; {}",
        guard.session(a).state_summary()
    );

    let run = running.wait(MCP_EXIT_WAIT);
    assert_eq!(
        run.code,
        Some(0),
        "expected the MCP session to exit normally after EOF during a stopped check; {}",
        run.describe()
    );
    assert_eq!(
        run.stdout.lines().count(),
        1,
        "expected only the initialized session's reply on stdout; {}",
        run.describe()
    );
}

/// A test-owned `/usr/bin/true` process whose pidfd is opened and verified
/// before it is waited for. Reaping it gives a pidfd with `POLLIN | POLLHUP`
/// (or `POLLIN`), which the readiness helper must treat as exit-ready rather
/// than as an error. `Drop` kills and reaps an unreaped probe via its
/// verified pidfd.
struct ReapedTrueProbe {
    child: Child,
    handle: ProcessHandle,
    reaped: bool,
}

impl ReapedTrueProbe {
    fn spawn(true_bin: &Path) -> Self {
        let test_pid = std::process::id();
        let child = Command::new(true_bin)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|error| {
                panic!("cannot start true probe {}: {error}", true_bin.display())
            });
        let pid = child.id();
        let pidfd = open_pidfd(pid).unwrap_or_else(|error| {
            panic!("cannot open the true probe {pid} pidfd before wait: {error}")
        });
        let stat = ProcStat::read_raw(pid).unwrap_or_else(|| {
            panic!("cannot read /proc/{pid}/stat of the true probe before wait")
        });
        assert_eq!(
            stat.parent, test_pid,
            "expected true probe {pid} to be a direct child of the test process {test_pid}"
        );
        assert!(
            matches!(stat.state, 'R' | 'S' | 'D' | 'T' | 't' | 'Z' | 'X' | 'x'),
            "expected true probe {pid} running or an unreaped zombie before wait, got state {:?}",
            stat.state
        );
        if !matches!(stat.state, 'Z' | 'X' | 'x') {
            match fs::read_link(format!("/proc/{pid}/exe")) {
                Ok(exe) => assert_eq!(
                    exe.as_path(),
                    true_bin,
                    "expected true probe {pid} to execute {}",
                    true_bin.display()
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("cannot read executable of true probe {pid}: {error}"),
            }
        }
        Self {
            child,
            handle: ProcessHandle {
                id: ProcessId {
                    pid,
                    started: stat.started,
                },
                pidfd,
            },
            reaped: false,
        }
    }

    fn reap(&mut self, limit: Duration) -> ExitStatus {
        let probe_pid = self.handle.id.pid;
        let status = wait::within(limit, POLL, || {
            self.child
                .try_wait()
                .map_err(|error| format!("cannot wait for true probe {probe_pid}: {error}"))?
                .ok_or_else(|| format!("true probe {probe_pid} is still running"))
        })
        .unwrap_or_else(|error| {
            panic!("expected true probe {probe_pid} to exit within {limit:?}: {error}")
        });
        self.reaped = true;
        status
    }

    fn handle(&self) -> &ProcessHandle {
        &self.handle
    }
}

impl Drop for ReapedTrueProbe {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        let _sent = pidfd_send_signal(&self.handle.pidfd, Signal::KILL);
        let _waited = self.child.wait();
    }
}

/// Positive control for Linux pidfd semantics: after a successful wait/reap,
/// a pidfd's `POLLIN | POLLHUP` is exit-ready for both the MCP wait path and
/// the owned zero-timeout probe path.
#[test]
fn reaped_true_processes_are_exit_ready_for_the_mcp_and_owned_probe_paths() {
    let true_bin = fs::canonicalize("/usr/bin/true")
        .or_else(|_| fs::canonicalize("/bin/true"))
        .unwrap_or_else(|error| panic!("cannot canonicalize true(1): {error}"));
    let mut mcp_probe = ReapedTrueProbe::spawn(&true_bin);
    let mut owned_probe = ReapedTrueProbe::spawn(&true_bin);
    let mcp_status = mcp_probe.reap(GUARD_EXIT_WAIT);
    let owned_status = owned_probe.reap(GUARD_EXIT_WAIT);
    assert_eq!(
        mcp_status.code(),
        Some(0),
        "expected the MCP-role true probe to exit 0"
    );
    assert_eq!(
        owned_status.code(),
        Some(0),
        "expected the owned-role true probe to exit 0"
    );

    let not_ready = readiness::wait_for_mcp_exit_and_probe_owned(
        mcp_probe.handle(),
        &[("reaped owned true", owned_probe.handle())],
        GUARD_EXIT_WAIT,
    )
    .unwrap_or_else(|error| {
        panic!("expected reaped true processes with IN|HUP to be exit-ready, not an error: {error}")
    });
    assert!(
        not_ready.is_empty(),
        "expected both reaped true processes to be exit-ready, got not-ready {not_ready:?}"
    );
}

/// Unit-like classification checks for the readiness helper: `POLLIN` and
/// `POLLIN | POLLHUP` are exit-ready; no events is still-running; lone
/// `POLLHUP`, `POLLERR` and `POLLNVAL` are rejected with label, pid and
/// exact revents.
#[test]
fn pidfd_readiness_rejects_lone_hup_and_error_flags_with_diagnostics() {
    assert!(
        readiness::classify_readiness("owned", 1234, PollFlags::IN).unwrap(),
        "POLLIN alone is exit-ready"
    );
    assert!(
        readiness::classify_readiness("owned", 1234, PollFlags::IN | PollFlags::HUP).unwrap(),
        "POLLIN | POLLHUP after a successful reap is exit-ready"
    );
    assert!(
        !readiness::classify_readiness("owned", 1234, PollFlags::empty()).unwrap(),
        "an empty event set is a still-running process, not an error"
    );
    let lone_hup = readiness::classify_readiness("owned", 1234, PollFlags::HUP)
        .expect_err("a lone POLLHUP must be rejected");
    assert!(
        lone_hup.contains("owned")
            && lone_hup.contains("1234")
            && lone_hup.contains("POLLHUP without POLLIN")
            && lone_hup.contains(&format!("{:?}", PollFlags::HUP)),
        "expected lone HUP diagnostic with label, pid and revents, got {lone_hup:?}"
    );
    for flags in [
        PollFlags::ERR,
        PollFlags::NVAL,
        PollFlags::IN | PollFlags::ERR,
        PollFlags::IN | PollFlags::NVAL,
    ] {
        let error = readiness::classify_readiness("owned", 1234, flags)
            .expect_err("an error event must be rejected");
        assert!(
            error.contains("owned")
                && error.contains("1234")
                && error.contains(&format!("{flags:?}")),
            "expected error diagnostic with label, pid and revents {flags:?}, got {error:?}"
        );
    }
}

/// The new Linux managed path must not silently keep the old direct chain:
/// every non-sign-in managed command MCP starts must run under one verified
/// per-command supervisor (`MCP -> supervisor -> CLI -> ...`). This dedicated
/// presence test is expected to be red on the old direct-chain baseline while
/// the timing test above still reaches its own readiness assertion there.
#[test]
fn a_managed_linux_mcp_session_has_a_verified_supervisor_between_mcp_and_cli() {
    let (_vm, machine) = signed_in();
    let project = local_project(&machine, "mcp-supervisor-present", &[]);
    let records = session_dir(&machine, "supervisor-present");
    let mut client = start_client(&machine, &records);
    let shell = fs::canonicalize("/bin/sh").expect("/bin/sh canonicalizes");
    let sleep = fs::canonicalize("/bin/sleep").expect("/bin/sleep canonicalizes");
    let mut guard = KillGuard::new();

    send_check(&mut client, &project.dir);
    let a = guard.verify_session(client.pid(), &records, &shell, &sleep, None);
    let session = guard.session(a);
    assert!(
        session.supervisor.is_some(),
        "expected the managed Linux MCP command chain to include a verified per-command supervisor between MCP {} and CLI {}: {}",
        session.mcp.id.pid,
        session.cli.id.pid,
        session.state_summary()
    );
    let run = client.close_input().wait(MCP_EXIT_WAIT);
    assert!(
        run.code.is_some(),
        "the MCP session did not exit within {MCP_EXIT_WAIT:?} after EOF during a managed check; {}",
        run.describe()
    );
}

/// Killing the already-verified per-command supervisor through its pidfd
/// while the check's CLI/node/child are running must make the in-flight
/// tools/call return an explicit failure result (not success or a fabricated
/// completion record), leave the session usable via ping, then exit cleanly
/// with no owned process left.
#[test]
fn killing_the_verified_supervisor_fails_the_connected_call_and_keeps_the_session_usable() {
    let (_vm, machine) = signed_in();
    let project = local_project(&machine, "mcp-supervisor-kill-rpc", &[]);
    let records = session_dir(&machine, "supervisor-kill-rpc");
    let mut client = start_client(&machine, &records);
    let shell = fs::canonicalize("/bin/sh").expect("/bin/sh canonicalizes");
    let sleep = fs::canonicalize("/bin/sleep").expect("/bin/sleep canonicalizes");
    let mut guard = KillGuard::new();

    send_check(&mut client, &project.dir);
    let a = guard.verify_session(client.pid(), &records, &shell, &sleep, None);
    {
        let session = guard.session(a);
        let supervisor = verified_supervisor(session, "before the connected call fails");
        assert!(
            session.cli.running()
                && session.node.running()
                && session.child.running()
                && supervisor.running(),
            "expected the CLI, node, child and verified supervisor running before the kill: {}",
            session.state_summary()
        );
        kill_verified_supervisor(session, "while the connected call is in flight");
    }

    let reply = client.read(MCP_EXIT_WAIT);
    assert_eq!(reply["id"], 2, "{reply}");
    let failed = command_json(&reply["result"], true);
    assert_eq!(
        failed["error"]["reason"], "failed",
        "expected an explicit failure command result, not success or a fabricated outcome: {failed}"
    );
    let message = failed["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("process cleanup could not be confirmed"),
        "expected the explicit unconfirmed-cleanup failure message, got {failed}"
    );
    assert!(
        failed.get("ok").is_none(),
        "a killed supervisor's failure must not fabricate a successful command result: {failed}"
    );
    assert!(
        !reply
            .to_string()
            .bytes()
            .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t')),
        "expected no private control bytes in the failure reply: {reply}"
    );

    client.ping();
    let run = client.close_input().wait(MCP_EXIT_WAIT);
    assert_eq!(
        run.code,
        Some(0),
        "expected the session to exit cleanly after the failed connected call and ping; {}",
        run.describe()
    );
    assert_eq!(
        run.stdout.lines().count(),
        3,
        "expected only the initialize, failed call and ping replies on stdout; {}",
        run.describe()
    );
    for line in run.stdout.lines() {
        let record: serde_json::Value =
            serde_json::from_str(line).expect("MCP stdout carries only JSON-RPC records");
        assert_eq!(record["jsonrpc"], "2.0", "{record}");
        assert!(record.get("id").is_some(), "{record}");
    }
    assert!(
        !run.stdout
            .bytes()
            .chain(run.stderr.bytes())
            .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t')),
        "expected no private control bytes in MCP output or standard error: {}",
        run.describe()
    );
    let gone = wait::eventually_every(NESTED_CLEANUP_WAIT, POLL, || guard.session(a).all_gone());
    assert!(
        gone,
        "after the killed supervisor's failure and clean session exit, owned processes were still running after {NESTED_CLEANUP_WAIT:?}: {}",
        guard.session(a).state_summary()
    );
}

/// Killing the already-verified per-command supervisor through its pidfd
/// while the check's CLI/node/child are running, then immediately closing
/// MCP input, must exit the session nonzero on the unconfirmed cleanup (never
/// success or a fake command reply) and leave no owned process within a
/// bounded wait.
#[test]
fn killing_the_verified_supervisor_during_eof_cleanup_exits_nonzero_without_fake_success() {
    let (_vm, machine) = signed_in();
    let project = local_project(&machine, "mcp-supervisor-kill-eof", &[]);
    let records = session_dir(&machine, "supervisor-kill-eof");
    let mut client = start_client(&machine, &records);
    let shell = fs::canonicalize("/bin/sh").expect("/bin/sh canonicalizes");
    let sleep = fs::canonicalize("/bin/sleep").expect("/bin/sleep canonicalizes");
    let mut guard = KillGuard::new();

    send_check(&mut client, &project.dir);
    let a = guard.verify_session(client.pid(), &records, &shell, &sleep, None);
    {
        let session = guard.session(a);
        let supervisor = verified_supervisor(session, "before stopping the CLI for EOF cleanup");
        assert!(
            session.cli.running()
                && session.node.running()
                && session.child.running()
                && supervisor.running(),
            "expected the CLI, node, child and verified supervisor running before stopping the CLI: {}",
            session.state_summary()
        );
    }
    stop_cli_and_wait_stopped(
        &guard.session(a).cli,
        "the verified CLI child to be stopped before EOF cleanup",
        "",
    );
    {
        let session = guard.session(a);
        let supervisor =
            verified_supervisor(session, "after stopping the CLI before closing MCP input");
        assert!(
            session.node.running()
                && session.child.running()
                && supervisor.running()
                && !supervisor.stopped(),
            "expected node, child and supervisor still running (only the CLI stopped) before EOF and the supervisor kill: {}",
            session.state_summary()
        );
        let initial = read_cli_pending_signals(&session.cli, "before closing MCP input");
        assert!(
            !initial.sigterm_pending(),
            "expected no SIGTERM pending initially in the verified stopped CLI child {} before MCP EOF, got {}",
            session.cli.id.pid,
            initial.masks()
        );
    }

    // Close MCP input first: MCP processes EOF, shutdown sends the supervisor
    // its stop request, and the supervisor sends SIGTERM to the stopped CLI.
    // Wait for the kernel's pending-SIGTERM bit before killing the supervisor;
    // cleanup then cannot confirm completion.
    let running = client.close_input();
    let pending = wait_for_cli_sigterm_pending(
        &guard.session(a).cli,
        "after MCP EOF shutdown sent SIGTERM to the stopped CLI",
        CLI_STOP_WAIT,
    );
    assert!(
        pending.sigterm_pending(),
        "expected SIGTERM pending in the verified stopped CLI child {} after MCP EOF, got {}",
        guard.session(a).cli.id.pid,
        pending.masks()
    );
    {
        let session = guard.session(a);
        let supervisor =
            verified_supervisor(session, "after SIGTERM became pending on the stopped CLI");
        assert!(
            session.node.running() && session.child.running() && supervisor.running(),
            "expected node, child and supervisor still running when the EOF shutdown reached the stopped CLI: {}",
            session.state_summary()
        );
        kill_verified_supervisor(session, "after the EOF shutdown reached the stopped CLI");
    }

    let run = running.wait(MCP_EXIT_WAIT);
    assert!(
        matches!(run.code, Some(code) if code != 0),
        "expected the MCP session to exit nonzero on unconfirmed EOF cleanup after killing its supervisor; {}",
        run.describe()
    );
    assert_eq!(
        run.stdout.lines().count(),
        1,
        "expected no tool reply or fake success output after the supervisor was killed and EOF closed; {}",
        run.describe()
    );
    let line = run
        .stdout
        .lines()
        .next()
        .expect("the initialized session's reply");
    let record: serde_json::Value =
        serde_json::from_str(line).expect("MCP stdout carries only JSON-RPC records");
    assert_eq!(record["jsonrpc"], "2.0", "{record}");
    assert_eq!(record["id"], 1, "{record}");
    assert!(
        !run.stdout
            .bytes()
            .chain(run.stderr.bytes())
            .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t')),
        "expected no private control bytes in MCP output or standard error: {}",
        run.describe()
    );
    let gone = wait::eventually_every(NESTED_CLEANUP_WAIT, POLL, || guard.session(a).all_gone());
    assert!(
        gone,
        "after the killed supervisor's nonzero EOF exit, owned processes were still running after {NESTED_CLEANUP_WAIT:?}: {}",
        guard.session(a).state_summary()
    );
}

/// Misinvoking the hidden guard entry in a test-exclusive process group that
/// already has a member must not signal that existing group.
///
/// The wrapper is a direct child of the test. It opens the separate release
/// gate before publishing the finite companion's pid or waiting on the gate,
/// starts the companion, then blocks on the gate before `exec`ing the real
/// program with the hidden guard flag. The test verifies the wrapper and
/// companion and installs their pidfds and cleanup guard while the wrapper
/// is still blocked; only then does it release the wrapper. Its stdin is a
/// separate pipe kept open until the test closes it. The original
/// implementation waits for EOF and then kills the whole existing group
/// (including the companion); a safe guard refuses because it is already a
/// group leader and cannot know the group is its own, immediately and with
/// failure code 1 when invoked.
#[test]
fn a_misinvoked_process_guard_refuses_without_signalling_an_existing_private_group() {
    let machine = Machine::new();
    // Check the EOF mis-kill regression first, so an implementation that
    // waits for EOF and group-kills fails through the companion's death.
    misinvoked_guard_refuses_with_private_group(&machine, "eof", StdinLifeline::ClosedAfterRelease);
    // Then require the same refusal while stdin stays open: this is the
    // immediate-refusal guarantee, and on 3eaff08d the guard waits on its
    // lifeline and times out here instead.
    misinvoked_guard_refuses_with_private_group(&machine, "open", StdinLifeline::KeptOpen);
}

fn misinvoked_guard_refuses_with_private_group(
    machine: &Machine,
    label: &str,
    lifeline: StdinLifeline,
) {
    let dir = machine.root().join(format!("guard-misinvocation-{label}"));
    fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("cannot make {}: {error}", dir.display()));
    let pid_file = dir.join("companion.pid");
    let gate_path = dir.join("gate.fifo");
    mkfifo(&gate_path);
    // O_RDWR keeps a writer and a reader present while the test holds this
    // end: the wrapper's first open of the FIFO cannot block, a written
    // release line stays buffered until its already-open gate fd reads it,
    // and dropping this end gives EOF to a wrapper still waiting.
    let gate_fd = rustix::fs::open(
        &gate_path,
        OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap_or_else(|error| panic!("cannot open release gate {}: {error}", gate_path.display()));
    let gate = File::from(gate_fd);
    let vibe = vm_binary();
    let expected_exe = fs::canonicalize(vibe)
        .unwrap_or_else(|error| panic!("cannot canonicalize {}: {error}", vibe.display()));
    let shell = fs::canonicalize("/bin/sh").expect("/bin/sh canonicalizes");
    let sleep = fs::canonicalize("/bin/sleep").expect("/bin/sleep canonicalizes");
    let test_pid = std::process::id();
    let test_group = ProcStat::read(test_pid)
        .unwrap_or_else(|| panic!("cannot read /proc/{test_pid}/stat of the test process"))
        .group;

    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(
            r#"exec 3<"$2" || exit 125
/bin/sleep 60 </dev/null &
child=$!
printf '%s\n' "$child" > "$1"
IFS= read -r release <&3 || exit 125
[ "$release" = go ] || exit 125
exec 3<&-
exec "$3" "$4""#,
        )
        .arg("guard-wrapper")
        .arg(&pid_file)
        .arg(&gate_path)
        .arg(vibe)
        .arg("--vibe-process-guard")
        .current_dir(&dir)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command
        .spawn()
        .unwrap_or_else(|error| panic!("cannot start the guard wrapper: {error}"));
    let leader_pid = child.id();
    let initial_leader_stat = ProcStat::read_raw(leader_pid);
    let mut guard = SpawnedGuard::new(child, gate);

    // The wrapper is blocked at its gate, so its identity, group and
    // executable can be verified and its pidfd installed before release.
    let wrapper_snapshot = match wait_for_guard_wrapper(leader_pid, test_pid, test_group, &shell) {
        Ok(snapshot) => snapshot,
        Err(error) => panic!(
            "expected the gate-blocked wrapper to show a verified /proc snapshot before exec: {error}"
        ),
    };
    let wrapper_handle = open_verified_process(&wrapper_snapshot, "guard wrapper")
        .unwrap_or_else(|error| panic!("cannot open a verified pidfd for the wrapper: {error}"));
    guard.leader = Some(wrapper_handle);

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

    let companion_group = companion_after.group;
    let initial_note = format!(
        "verified pre-exec wrapper executing {} (started {})",
        shell.display(),
        wrapper_snapshot.started
    );
    let mut leader_note = initial_note.clone();
    let details = GuardDetails {
        test_pid,
        test_group,
        leader_pid,
        wrapper_started: wrapper_snapshot.started,
        initial_group: initial_leader_stat.map(|stat| stat.group),
        companion_pid,
        companion_group,
        companion_exe: &companion_after.exe,
    };
    let detail = |leader_note: &str, exit: Option<&ExitStatus>| details.describe(leader_note, exit);

    assert!(
        initial_leader_stat.is_some_and(|stat| stat.parent == test_pid
            && stat.group == leader_pid
            && stat.group != test_group),
        "expected the wrapper to lead a test-private process group whose id is its pid and differs from the test process's group; {}",
        detail(&leader_note, None)
    );
    assert_eq!(
        wrapper_snapshot.exe.as_path(),
        shell.as_path(),
        "expected the pre-exec wrapper to execute /bin/sh; {}",
        detail(&leader_note, None)
    );
    assert_eq!(
        wrapper_snapshot.parent,
        test_pid,
        "expected the pre-exec wrapper to be a direct child of the test; {}",
        detail(&leader_note, None)
    );
    assert_eq!(
        wrapper_snapshot.group,
        leader_pid,
        "expected the pre-exec wrapper to lead its test-private group; {}",
        detail(&leader_note, None)
    );
    assert_ne!(
        wrapper_snapshot.group,
        test_group,
        "expected the pre-exec wrapper not to share the test process's group; {}",
        detail(&leader_note, None)
    );
    assert!(
        guard.leader.is_some() && guard.companion.is_some(),
        "the wrapper and companion pidfd guards must be installed before release; {}",
        detail(&leader_note, None)
    );

    guard.release_gate().unwrap_or_else(|error| {
        panic!(
            "cannot release the gated wrapper to exec the process guard: {error}; {}",
            detail(&leader_note, None)
        )
    });
    let released_note = verify_guard_after_release(
        &initial_note,
        leader_pid,
        test_pid,
        test_group,
        wrapper_snapshot.started,
        &shell,
        &expected_exe,
    )
    .unwrap_or_else(|error| panic!("{error}; {}", detail(&leader_note, None)));
    leader_note = released_note;

    let stdin_state = match lifeline {
        StdinLifeline::ClosedAfterRelease => {
            drop(guard.input.take());
            "after stdin EOF"
        }
        StdinLifeline::KeptOpen => {
            assert!(
                guard.input.is_some(),
                "test fixture check: stdin writer must stay open for the immediate refusal phase; {}",
                detail(&leader_note, None)
            );
            "while stdin stayed open"
        }
    };
    let status = match guard.wait_exit(GUARD_EXIT_WAIT) {
        Ok(status) => status,
        Err(error) => panic!(
            "expected the misinvoked process guard to refuse {stdin_state} within {GUARD_EXIT_WAIT:?}: {error}; {}",
            detail(&leader_note, None)
        ),
    };
    let companion = guard.companion.as_ref().expect("companion guard installed");
    let companion_died =
        wait::eventually_every(COMPANION_SURVIVAL_WAIT, POLL, || !companion.running());
    assert!(
        !companion_died && companion.running(),
        "after the misinvoked process guard exited {stdin_state}, an existing member of its own private process group was killed; {}",
        detail(&leader_note, Some(&status))
    );
    assert_eq!(
        status.signal(),
        None,
        "expected the misinvoked process guard to refuse with an exit code, not a signal; {}",
        detail(&leader_note, Some(&status))
    );
    assert_eq!(
        status.code(),
        Some(1),
        "expected the misinvoked process guard to refuse without signalling and exit with failure code 1 {stdin_state}; {}",
        detail(&leader_note, Some(&status))
    );
}

/// A stopped `vibe dev` inside an MCP session must not leave the real
/// private Postgres (which may be in its own process group) or its backends
/// running after EOF. The MCP's CLI child is stopped with SIGSTOP via its
/// verified pidfd, then EOF is closed; the session gives the CLI its 50 s
/// grace and kills it. The test waits 70 s for MCP exit (above the grace)
/// and then up to 20 s for the Postgres tree, CLI, supervisor and guards to
/// be gone (about 70-90 s when green; about 100 s while red).
#[test]
fn eof_ends_a_stopped_dev_commands_private_postgres_and_backends() {
    let mut fixture = StoppedDevFixture::start("mcp-dev-disconnect");
    fixture.stop_cli();
    let run = fixture.close_input().wait(STOPPED_DEV_MCP_EXIT_WAIT);
    let postgres_summary = fixture.postgres_summary();
    assert!(
        run.code.is_some(),
        "the MCP session did not exit within {STOPPED_DEV_MCP_EXIT_WAIT:?} after EOF during a stopped `vibe dev`; {postgres_summary}\n{}",
        run.describe()
    );
    let gone = wait::eventually_every(STOPPED_DEV_CLEANUP_WAIT, POLL, || {
        fixture.cleanup.all_gone()
    });
    assert!(
        gone,
        "after the stopped `vibe dev` command's MCP session exited on EOF, owned processes were still running after {STOPPED_DEV_CLEANUP_WAIT:?}: {}; {postgres_summary}",
        fixture.cleanup.state_summary()
    );
    let left = fixture.local.processes_after(Duration::from_secs(5));
    assert!(
        left.is_empty(),
        "after the stopped `vibe dev` command's MCP session exited on EOF, processes of the local run were still running: {left:#?}; {postgres_summary}"
    );
}

/// Contract timing for a stopped local run: at the first exit-ready
/// observation of the MCP session's verified pidfd, every owned process
/// pidfd — supervisor when present, CLI, guard leaders/same-executable
/// descendants, the private Postgres postmaster and its backends — must
/// already be exit-ready. The existing after-exit test allowed up to 20 s
/// after MCP exit; this one does not wait after the exit observation to pass.
#[test]
fn a_stopped_devs_owned_processes_are_exit_ready_when_the_mcp_session_exits() {
    let mut fixture = StoppedDevFixture::start("mcp-dev-instant");
    fixture.stop_cli();
    let running = fixture.close_input();
    let postgres_summary = fixture.postgres_summary();
    let not_ready = {
        let mcp = fixture.cleanup.handle(fixture.mcp_index);
        let mut owned: Vec<(&'static str, &ProcessHandle)> = Vec::new();
        for (label, handle) in fixture.cleanup.kept() {
            if label != "MCP" {
                owned.push((label, handle));
            }
        }
        readiness::wait_for_mcp_exit_and_probe_owned(mcp, &owned, STOPPED_DEV_MCP_EXIT_WAIT)
            .unwrap_or_else(|error| {
                panic!(
                    "could not observe the MCP session's pidfd exit readiness: {error}; {postgres_summary}; {}",
                    fixture.cleanup.state_summary()
                )
            })
    };
    assert!(
        not_ready.is_empty(),
        "when the MCP session first became exit-ready on its pidfd, owned process pidfds were not already exit-ready: {not_ready:?}; {postgres_summary}; {}",
        fixture.cleanup.state_summary()
    );

    let run = running.wait(STOPPED_DEV_MCP_EXIT_WAIT);
    assert_eq!(
        run.code,
        Some(0),
        "expected the MCP session to exit normally after EOF during a stopped `vibe dev`; {postgres_summary}\n{}",
        run.describe()
    );
    assert_eq!(
        run.stdout.lines().count(),
        2,
        "expected the initialized session's reply and the dev listening event on stdout; {postgres_summary}\n{}",
        run.describe()
    );
}

/// A failed managed command keeps its CLI JSON/error mapping and exit status
/// meaning, leaves the session usable, and its supervisor/cleanup leaves no
/// control bytes in protocol output or standard error.
#[test]
fn a_failed_managed_command_keeps_its_mapping_leaves_the_session_usable_and_leaks_no_control_data()
{
    let machine = Machine::new();
    let mut client = Client::ready(&machine);
    let missing = machine.root().join("not-a-project");
    let missing = missing.to_str().expect("machine path is UTF-8");
    let shell = machine.run(&["check", "--project", missing, "--json"]);
    shell.expect_code(1);
    let shell_body = shell.json();
    assert_eq!(
        shell_body["error"]["reason"], "not-a-project",
        "the CLI's direct run must stay its not-a-project failure: {shell_body}"
    );

    let via_mcp = client.refused("vibe_check", &["--project", missing]);
    assert_eq!(
        via_mcp, shell_body,
        "expected the MCP managed command result to preserve the CLI failure body exactly"
    );
    client.ping();

    let run = client.close_input().wait(MCP_EXIT_WAIT);
    assert_eq!(
        run.code,
        Some(0),
        "expected the MCP session to exit normally after the failed managed command; {}",
        run.describe()
    );
    assert_eq!(
        run.stdout.lines().count(),
        3,
        "expected only the initialize, failed check and ping replies on stdout; {}",
        run.describe()
    );
    for line in run.stdout.lines() {
        let record: serde_json::Value =
            serde_json::from_str(line).expect("MCP stdout carries only JSON-RPC records");
        assert_eq!(record["jsonrpc"], "2.0", "{record}");
        assert!(record.get("id").is_some(), "{record}");
    }
    assert!(
        !run.stderr
            .as_bytes()
            .iter()
            .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t')),
        "expected no private supervisor/control bytes on MCP standard error: {:?}",
        run.stderr
    );
}

/// A browser released after a successful MCP `vibe_sign_in` through OIDC is
/// the person's: the MCP session neither waits for it nor kills it at exit.
/// This mirrors the shell-level positive control through the MCP sign-in
/// path (which ADR 0048 keeps direct, not under the command supervisor).
#[test]
fn a_released_browser_is_not_waited_for_or_killed_by_mcp_cleanup() {
    let at = Installation::start(&[]);
    let machine = Machine::new();
    let opener = BrowserCommand::lingering(&machine);
    let (name, value) = opener.env();
    let tool_env = at.tool_env();
    let mut env: Vec<(&str, &str)> = vec![(name, value.as_str())];
    env.extend(tool_env.iter().map(|(key, value)| (*key, value.as_str())));
    let mut client = Client::start(&machine, &env);
    client.initialize(LATEST);

    let args = at.sign_in_args(&[]);
    let more: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    client.send(
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "vibe_sign_in", "arguments": {"args": more}}
        })
        .to_string(),
    );
    let opened = opener.wait_opened(OPEN_TIMEOUT).unwrap_or_else(|| {
        panic!("expected MCP `vibe_sign_in` to open the browser command within {OPEN_TIMEOUT:?}")
    });
    let address = url(&opened);
    let port: u16 = query_param(&address, "port")
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("expected the tool's address to carry its local port"));
    let mut browser = at.browser_as(ADA);
    let steps = at.walk_tool_to_page(&mut browser, &address);
    let page = steps.last().expect("the tool page of the sign-in");
    let confirmed = at.answer_tool_page(&mut browser, page, Decision::Confirm, None);
    at.grant_of(&confirmed, port);
    let at_tool = browser.follow(&confirmed);
    assert_eq!(
        at_tool.response.status, 200,
        "expected the tool to answer the browser sent to it"
    );

    let reply = client.read(MCP_EXIT_WAIT);
    assert_eq!(reply["id"], 2, "{reply}");
    let signed_in = command_json(&reply["result"], false);
    assert_eq!(signed_in["user"], ADA, "{signed_in}");
    let browser_pids = opener.running();
    assert!(
        !browser_pids.is_empty(),
        "expected the lingering BROWSER to still run after MCP `vibe_sign_in` returned"
    );

    let run = client.close_input().wait(MCP_EXIT_WAIT);
    assert_eq!(
        run.code,
        Some(0),
        "expected the MCP session to exit normally after the sign-in; {}",
        run.describe()
    );
    assert_eq!(
        run.stdout.lines().count(),
        2,
        "expected only the initialize and sign-in replies on stdout; {}",
        run.describe()
    );
    assert_eq!(
        opener.running(),
        browser_pids,
        "the released browser must neither be waited for nor killed at MCP exit"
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

/// The verified per-command supervisor of one session, or a clear panic.
fn verified_supervisor<'a>(session: &'a VerifiedProcesses, phase: &str) -> &'a ProcessHandle {
    let supervisor = session.supervisor.as_ref().unwrap_or_else(|| {
        panic!(
            "expected a verified supervisor in the managed chain {phase}: {}",
            session.state_summary()
        )
    });
    assert!(
        supervisor.running(),
        "expected the verified supervisor {} still running {phase}: {}",
        supervisor.id.pid,
        session.state_summary()
    );
    supervisor
}

/// Kills the already-verified supervisor through its pidfd (never a raw PID).
fn kill_verified_supervisor(session: &VerifiedProcesses, phase: &str) {
    let supervisor = verified_supervisor(session, phase);
    pidfd_send_signal(&supervisor.pidfd, Signal::KILL).unwrap_or_else(|error| {
        panic!(
            "cannot kill the verified supervisor {} through its pidfd {phase}: {error}; {}",
            supervisor.id.pid,
            session.state_summary()
        )
    });
}

/// The pending-signal masks read from a verified stopped CLI's status file.
struct CliPendingSignals {
    shared: u64,
    private: u64,
}

impl CliPendingSignals {
    fn sigterm_pending(&self) -> bool {
        (self.shared | self.private) & SIGTERM_PENDING_BIT != 0
    }

    fn masks(&self) -> String {
        format!(
            "ShdPnd={:#018x}, SigPnd={:#018x}",
            self.shared, self.private
        )
    }
}

/// Re-verifies the stopped CLI's identity (pid, start time and stopped state)
/// around reading `/proc/<pid>/status`.
fn verify_stopped_cli_identity(cli: &ProcessHandle, phase: &str) {
    let stat = ProcStat::read(cli.id.pid).unwrap_or_else(|| {
        panic!(
            "expected the verified stopped CLI child {} to remain present {phase}",
            cli.id.pid
        )
    });
    assert_eq!(
        stat.started, cli.id.started,
        "expected the verified stopped CLI child {} identity (started {}) unchanged {phase}, found started {}",
        cli.id.pid, cli.id.started, stat.started
    );
    assert!(
        stat.stopped(),
        "expected the verified CLI child {} still stopped {phase}, found state {:?}",
        cli.id.pid,
        stat.state
    );
}

fn read_cli_pending_signals(cli: &ProcessHandle, phase: &str) -> CliPendingSignals {
    verify_stopped_cli_identity(cli, phase);
    let path = format!("/proc/{}/status", cli.id.pid);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "cannot read {path} of the verified stopped CLI child {} {phase}: {error}",
            cli.id.pid
        )
    });
    let parse = |field: &str| -> u64 {
        let line = text
            .lines()
            .find(|line| line.starts_with(field))
            .unwrap_or_else(|| {
                panic!(
                    "{path} has no {field} line for the verified stopped CLI child {} {phase}",
                    cli.id.pid
                )
            });
        let mask = line.strip_prefix(field).unwrap_or_default().trim();
        u64::from_str_radix(mask, 16).unwrap_or_else(|error| {
            panic!(
                "{path} has a malformed {field} mask {mask:?} for the verified stopped CLI child {} {phase}: {error}",
                cli.id.pid
            )
        })
    };
    let signals = CliPendingSignals {
        shared: parse("ShdPnd:"),
        private: parse("SigPnd:"),
    };
    verify_stopped_cli_identity(cli, phase);
    signals
}

fn wait_for_cli_sigterm_pending(
    cli: &ProcessHandle,
    phase: &str,
    limit: Duration,
) -> CliPendingSignals {
    wait::within(limit, POLL, || {
        let signals = read_cli_pending_signals(cli, phase);
        if signals.sigterm_pending() {
            Ok(signals)
        } else {
            Err(signals.masks())
        }
    })
    .unwrap_or_else(|seen| {
        panic!(
            "expected SIGTERM pending (bit 14, {SIGTERM_PENDING_BIT:#06x}) in the verified stopped CLI child {} {phase} within {limit:?}; last {seen}",
            cli.id.pid
        )
    })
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

/// One verified `vibe dev` session fixture shared by the after-exit cleanup
/// test and the instant MCP-exit readiness test. It performs the full identity
/// verification once, records every owned process in the RAII `cleanup`
/// guard (including an optional per-command supervisor between MCP and CLI),
/// and keeps its summary for assertions and failure messages.
struct StoppedDevFixture {
    cleanup: DevCleanupGuard,
    client: Option<Client>,
    _project: TempProject,
    local: Local,
    mcp_index: usize,
    cli_index: usize,
    supervisor_index: Option<usize>,
    postgres_summary: String,
}

impl StoppedDevFixture {
    fn start(label: &str) -> Self {
        let local = Local::new();
        let project = local_project(&local.machine, label, &[]);
        local.watch(&project.dir);
        let mut client = Client::local(&local);
        let mcp_pid = client.pid();
        let test_pid = std::process::id();
        let mcp_snapshot = ProcSnapshot::read(mcp_pid, "MCP").unwrap_or_else(|error| {
            panic!("cannot read the MCP session's /proc snapshot: {error}")
        });
        assert_eq!(
            mcp_snapshot.parent, test_pid,
            "expected the MCP session ({mcp_pid}) to be a direct child of the test process ({test_pid})"
        );
        let mut cleanup = DevCleanupGuard::new();
        let mcp_handle = open_verified_process(&mcp_snapshot, "MCP").unwrap_or_else(|error| {
            panic!("cannot open a verified pidfd for the MCP session: {error}")
        });
        let mcp_index = cleanup.keep("MCP", mcp_handle);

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
        let found = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
            find_mcp_cli_child(mcp_pid, mcp_exe, project_arg, &port_arg)
        })
        .unwrap_or_else(|error| {
            panic!(
                "expected the MCP session {mcp_pid} to have one verified direct or supervised `vibe dev` CLI child within {PROCESS_APPEAR_WAIT:?}: {error}"
            )
        });
        let cli_snapshot = found.cli;
        let supervisor_snapshot = found.supervisor;
        let supervisor_index = supervisor_snapshot.as_ref().map(|supervisor| {
            assert_eq!(
                supervisor.parent, mcp_pid,
                "expected the supervisor {} to be a direct child of MCP {mcp_pid}",
                supervisor.pid
            );
            assert_eq!(
                supervisor.exe.as_path(),
                mcp_exe,
                "expected supervisor {} to execute the MCP executable {}",
                supervisor.pid,
                mcp_exe.display()
            );
            assert_ne!(
                supervisor.pid, cli_snapshot.pid,
                "expected the supervisor and CLI to be distinct processes"
            );
            assert_eq!(
                supervisor.session, cli_snapshot.session,
                "expected supervisor {} and CLI {} to share a session",
                supervisor.pid, cli_snapshot.pid
            );
            assert!(
                supervisor.session == mcp_snapshot.session || supervisor.session == supervisor.pid,
                "expected supervisor {} session {} to be MCP session {} or its own session {}",
                supervisor.pid,
                supervisor.session,
                mcp_snapshot.session,
                supervisor.pid
            );
            assert_ne!(
                supervisor.group, cli_snapshot.group,
                "expected supervisor {} group to differ from the CLI's private group {}",
                supervisor.pid, cli_snapshot.group
            );
            let handle = open_verified_process(supervisor, "supervisor").unwrap_or_else(|error| {
                panic!(
                    "cannot open a verified pidfd for the supervisor {}: {error}",
                    supervisor.pid
                )
            });
            cleanup.keep("supervisor", handle)
        });
        if let Some(supervisor) = &supervisor_snapshot {
            assert_eq!(
                cli_snapshot.parent, supervisor.pid,
                "expected the CLI {} to have parent supervisor {}",
                cli_snapshot.pid, supervisor.pid
            );
        } else {
            assert_eq!(
                cli_snapshot.parent, mcp_pid,
                "expected the direct CLI {} to have parent MCP {mcp_pid}",
                cli_snapshot.pid
            );
        }
        let cli_args_before = cmdline_args(cli_snapshot.pid)
            .unwrap_or_else(|error| panic!("cannot read the CLI child's command line: {error}"));
        let cli_handle =
            open_verified_process(&cli_snapshot, "CLI child").unwrap_or_else(|error| {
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
            .unwrap_or_else(|error| {
                panic!("cannot canonicalize the harness Postgres binary: {error}")
            });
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

        let mut excluded = vec![mcp_pid, cli_snapshot.pid];
        if let Some(supervisor) = &supervisor_snapshot {
            excluded.push(supervisor.pid);
        }
        let vibe_descendants = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
            open_same_executable_descendants(mcp_pid, mcp_exe, &excluded)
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

        let supervisor_summary = supervisor_snapshot.as_ref().map_or_else(
            || "none".to_owned(),
            |supervisor| {
                format!(
                    "supervisor pid {} (ppid {}, PGID {}, SID {}, started {}, exe {})",
                    supervisor.pid,
                    supervisor.parent,
                    supervisor.group,
                    supervisor.session,
                    supervisor.started,
                    supervisor.exe.display()
                )
            },
        );
        let postgres_summary = format!(
            "test pid {test_pid} (pgrp {}), MCP pid {mcp_pid} (pgrp {}), {supervisor_summary}, CLI pid {} (ppid {}, PGID {}, SID {}), private Postgres postmaster pid {} (ppid {}, PGID {}, SID {}, started {}, exe {}), backends [{}], same-executable descendants [{}], port {port}",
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

        Self {
            cleanup,
            client: Some(client),
            _project: project,
            local,
            mcp_index,
            cli_index,
            supervisor_index,
            postgres_summary,
        }
    }

    fn stop_cli(&self) {
        let postgres_summary = self.postgres_summary();
        let cli = self.cleanup.handle(self.cli_index);
        stop_cli_and_wait_stopped(
            cli,
            "the stopped dev fixture's real CLI child",
            postgres_summary,
        );
        if let Some(index) = self.supervisor_index {
            let supervisor = self.cleanup.handle(index);
            assert!(
                supervisor.running() && !supervisor.stopped(),
                "stopping the real CLI must not stop or pause the supervisor {}; {postgres_summary}",
                supervisor.id.pid
            );
        }
    }

    fn close_input(&mut self) -> blackbox::tool::Running {
        self.client
            .take()
            .expect("the fixture's MCP client has already been closed")
            .close_input()
    }

    fn postgres_summary(&self) -> &str {
        &self.postgres_summary
    }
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
    if let Some(supervisor) = &session.supervisor {
        inspected.push(("supervisor", supervisor.id.pid));
    }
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

/// Verifies the released wrapper/guard process until it has exec'd the real
/// program or legally exited before a post-exec snapshot could be read.
/// Returns the leader verification note for later diagnostics.
fn verify_guard_after_release(
    initial_note: &str,
    leader_pid: u32,
    test_pid: u32,
    test_group: u32,
    wrapper_started: u64,
    shell: &Path,
    expected_exe: &Path,
) -> Result<String, String> {
    let observed = wait::probe(GUARD_EXIT_WAIT, LEADER_POLL, || {
        let stat = match ProcStat::probe(leader_pid) {
            Ok(Some(stat)) => stat,
            Ok(None) => return wait::Probe::Done(LeaderAfterExec::Gone),
            Err(error) => {
                return wait::Probe::Done(LeaderAfterExec::Invalid(format!(
                    "cannot inspect the released wrapper/guard: {error}"
                )));
            }
        };
        if stat.parent != test_pid
            || stat.group != leader_pid
            || stat.group == test_group
            || stat.started != wrapper_started
        {
            return wait::Probe::Done(LeaderAfterExec::Invalid(format!(
                "released wrapper/guard changed identity: parent {}, group {}, started {} (expected parent {test_pid}, group {leader_pid}, started {wrapper_started})",
                stat.parent, stat.group, stat.started
            )));
        }
        let exe = match fs::read_link(format!("/proc/{leader_pid}/exe")) {
            Ok(exe) => exe,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return wait::Probe::Done(LeaderAfterExec::Gone);
            }
            Err(error) => {
                return wait::Probe::Done(LeaderAfterExec::Invalid(format!(
                    "cannot read the released wrapper/guard executable: {error}"
                )));
            }
        };
        if exe.as_path() == shell {
            return wait::Probe::Again(format!(
                "wrapper {leader_pid} has not yet exec'd the guard"
            ));
        }
        if exe.as_path() != expected_exe {
            return wait::Probe::Done(LeaderAfterExec::Invalid(format!(
                "released process runs {} instead of {}; wrapper exec failed",
                exe.display(),
                expected_exe.display()
            )));
        }
        match ProcSnapshot::read(leader_pid, "guard leader after exec") {
            Ok(snapshot)
                if snapshot.parent == test_pid
                    && snapshot.group == leader_pid
                    && snapshot.group != test_group
                    && snapshot.started == wrapper_started
                    && snapshot.exe.as_path() == expected_exe =>
            {
                wait::Probe::Done(LeaderAfterExec::Snapshot(snapshot))
            }
            Ok(snapshot) => wait::Probe::Done(LeaderAfterExec::Invalid(format!(
                "released wrapper/guard changed during post-exec verification: {}",
                snapshot.summary()
            ))),
            Err(error) => match ProcStat::probe(leader_pid) {
                Ok(None) => wait::Probe::Done(LeaderAfterExec::Gone),
                _ => wait::Probe::Done(LeaderAfterExec::Invalid(error)),
            },
        }
    });
    match observed {
        Ok(LeaderAfterExec::Snapshot(snapshot)) => Ok(format!(
            "{initial_note}; verified post-exec guard executing {} (started {})",
            expected_exe.display(),
            snapshot.started
        )),
        Ok(LeaderAfterExec::Gone) => Ok(format!(
            "{initial_note}; exited before a post-exec /proc snapshot (a legal fast exit for immediate refusal)"
        )),
        Ok(LeaderAfterExec::Invalid(error)) => Err(format!(
            "the released wrapper/guard did not have the expected identity: {error}"
        )),
        Err(wait::Missed::TimedOut(seen)) | Err(wait::Missed::GaveUp(seen)) => Err(format!(
            "expected the wrapper to finish its exec into the process guard within {GUARD_EXIT_WAIT:?}: {seen}"
        )),
    }
}

fn wait_for_guard_wrapper(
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
                    "guard wrapper {leader_pid} ended before its executable could be verified"
                ));
            }
            Err(error) => {
                return wait::Probe::GiveUp(format!(
                    "cannot read the state of guard wrapper {leader_pid}: {error}"
                ));
            }
        };
        if stat.parent != test_pid || stat.group != leader_pid || stat.group == test_group {
            return wait::Probe::GiveUp(format!(
                "guard wrapper {leader_pid} has parent {} and group {}, expected parent {test_pid}, group {leader_pid} different from the test group {test_group}",
                stat.parent, stat.group
            ));
        }
        let exe = match fs::read_link(format!("/proc/{leader_pid}/exe")) {
            Ok(exe) => exe,
            Err(error) => {
                return wait::Probe::GiveUp(format!(
                    "cannot read the executable of guard wrapper {leader_pid}: {error}"
                ));
            }
        };
        if exe.as_path() != expected_exe {
            return wait::Probe::Again(format!(
                "guard wrapper {leader_pid} runs {} instead of {}",
                exe.display(),
                expected_exe.display()
            ));
        }
        match ProcSnapshot::read(leader_pid, "guard wrapper") {
            Ok(snapshot)
                if snapshot.parent == test_pid
                    && snapshot.group == leader_pid
                    && snapshot.group != test_group
                    && snapshot.exe.as_path() == expected_exe =>
            {
                wait::Probe::Done(snapshot)
            }
            Ok(snapshot) => wait::Probe::GiveUp(format!(
                "guard wrapper {leader_pid} changed during verification: parent {}, group {}, exe {}",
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
