//! A stopped `vibe check` started by an MCP session must not keep its nested
//! process group alive after that session disconnects, and another MCP
//! session's check must keep running meanwhile.
//!
//! Linux only: the fixture verifies `/proc/<pid>/stat`, `/proc/<pid>/exe` and
//! holds verified pidfds for every process it may signal.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use blackbox::deploy::{self, tool_path};
use blackbox::local::local_project;
use blackbox::mcp::{Client, LATEST};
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

    let a = verify_into_guard(&mut guard, client_a.pid(), &records_a, &shell, &sleep, None);
    let a_groups = guard.session(a).groups();
    let b = verify_into_guard(
        &mut guard,
        client_b.pid(),
        &records_b,
        &shell,
        &sleep,
        Some(a_groups),
    );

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcStat {
    state: char,
    parent: u32,
    group: u32,
    started: u64,
}

impl ProcStat {
    fn read(pid: u32) -> Option<Self> {
        let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, after_name) = text.rsplit_once(')')?;
        let fields: Vec<&str> = after_name.split_whitespace().collect();
        let state = fields.first()?.chars().next()?;
        if matches!(state, 'Z' | 'X' | 'x') {
            return None;
        }
        Some(Self {
            state,
            parent: fields.get(1)?.parse().ok()?,
            group: fields.get(2)?.parse().ok()?,
            started: fields.get(19)?.parse().ok()?,
        })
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
            started: stat.started,
            exe,
        })
    }

    fn unchanged(&self, now: &Self, label: &str) -> Result<(), String> {
        if self.pid != now.pid
            || self.parent != now.parent
            || self.group != now.group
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
}

#[derive(Debug)]
struct ProcessHandle {
    id: ProcessId,
    pidfd: OwnedFd,
}

impl ProcessHandle {
    fn running(&self) -> bool {
        self.id.running()
    }

    fn stopped(&self) -> bool {
        self.id.stopped()
    }
}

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

struct KillGuard {
    sessions: Vec<VerifiedProcesses>,
}

impl KillGuard {
    fn new() -> Self {
        Self {
            sessions: Vec::new(),
        }
    }

    fn keep(&mut self, session: VerifiedProcesses) -> usize {
        let index = self.sessions.len();
        self.sessions.push(session);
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

fn validate_chain(
    mcp_pid: u32,
    mcp: &ProcSnapshot,
    cli: &ProcSnapshot,
    node: &ProcSnapshot,
    child: &ProcSnapshot,
    guard_leader: Option<&ProcSnapshot>,
    other: Option<&SessionGroups>,
    shell: &Path,
    sleep: &Path,
) -> Result<(), String> {
    if mcp.pid != mcp_pid {
        return Err(format!("MCP snapshot is for {}, not {mcp_pid}", mcp.pid));
    }
    if cli.parent != mcp_pid {
        return Err(format!(
            "CLI {} has parent {}, expected MCP {mcp_pid}",
            cli.pid, cli.parent
        ));
    }
    if cli.group != cli.pid {
        return Err(format!(
            "CLI {} is in group {}, expected its own group",
            cli.pid, cli.group
        ));
    }
    if cli.group == mcp.group {
        return Err(format!(
            "CLI {} shares the MCP's group {}",
            cli.pid, mcp.group
        ));
    }
    if node.parent != cli.pid {
        return Err(format!(
            "node {} has parent {}, expected CLI {}",
            node.pid, node.parent, cli.pid
        ));
    }
    let tool_group = node.group;
    if tool_group == cli.group {
        return Err(format!(
            "node {} shares CLI {}'s group {tool_group}",
            node.pid, cli.pid
        ));
    }
    if tool_group == mcp.group {
        return Err(format!(
            "node {} shares the MCP's group {tool_group}",
            node.pid
        ));
    }
    if tool_group == node.pid {
        if let Some(leader) = guard_leader {
            return Err(format!(
                "node {} leads its own group {tool_group}, so guard leader {} was unexpected",
                node.pid, leader.pid
            ));
        }
    } else {
        let Some(leader) = guard_leader else {
            return Err(format!(
                "node {} is in group {tool_group}, whose leader {tool_group} was not read",
                node.pid
            ));
        };
        if leader.pid != tool_group {
            return Err(format!(
                "guard leader {} is not the leader of node {}'s group {tool_group}",
                leader.pid, node.pid
            ));
        }
        if leader.group != leader.pid {
            return Err(format!(
                "guard leader {} is in group {}, expected its own group",
                leader.pid, leader.group
            ));
        }
        if leader.parent != cli.pid {
            return Err(format!(
                "guard leader {} has parent {}, expected CLI {}",
                leader.pid, leader.parent, cli.pid
            ));
        }
        if leader.exe.as_path() != mcp.exe.as_path() {
            return Err(format!(
                "guard leader executable {} does not match the MCP/CLI executable {}",
                leader.exe.display(),
                mcp.exe.display()
            ));
        }
        if leader.pid == cli.pid || leader.pid == node.pid || leader.pid == child.pid {
            return Err(format!(
                "guard leader {} is not distinct from CLI {} node {} or child {}",
                leader.pid, cli.pid, node.pid, child.pid
            ));
        }
    }
    if child.parent != node.pid {
        return Err(format!(
            "child {} has parent {}, expected node {}",
            child.pid, child.parent, node.pid
        ));
    }
    if child.group != tool_group {
        return Err(format!(
            "child {} is in group {}, expected node {}'s group {tool_group}",
            child.pid, child.group, node.pid
        ));
    }
    if let Some(other) = other {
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
        if other.tool == cli.group {
            return Err(format!(
                "the other session's tool group {} is this session's CLI group",
                other.tool
            ));
        }
        if other.tool == mcp.group {
            return Err(format!(
                "the other session's tool group {} is this session's MCP group",
                other.tool
            ));
        }
        if cli.group == other.cli {
            return Err(format!(
                "this session's CLI group {} is the other session's CLI group",
                cli.group
            ));
        }
    }
    if cli.exe.as_path() != mcp.exe.as_path() {
        return Err(format!(
            "CLI executable {} does not match MCP executable {}",
            cli.exe.display(),
            mcp.exe.display()
        ));
    }
    if node.exe.as_path() != shell {
        return Err(format!(
            "node executable {} is not the expected shell {}",
            node.exe.display(),
            shell.display()
        ));
    }
    if child.exe.as_path() != sleep {
        return Err(format!(
            "child executable {} is not the expected sleep {}",
            child.exe.display(),
            sleep.display()
        ));
    }
    Ok(())
}

fn verify_process_chain(
    mcp_pid: u32,
    records: &Path,
    shell: &Path,
    sleep: &Path,
    other: Option<SessionGroups>,
) -> Result<VerifiedProcesses, String> {
    let cli_pid = read_pid(&records.join("cli.pid"))?;
    let node_pid = read_pid(&records.join("node.pid"))?;
    let child_pid = read_pid(&records.join("child.pid"))?;
    let before_mcp = ProcSnapshot::read(mcp_pid, "MCP")?;
    let before_cli = ProcSnapshot::read(cli_pid, "CLI")?;
    let before_node = ProcSnapshot::read(node_pid, "node")?;
    let before_child = ProcSnapshot::read(child_pid, "child")?;
    let guard_leader_pid = (before_node.group != before_node.pid).then_some(before_node.group);
    let before_guard_leader = match guard_leader_pid {
        Some(pid) => Some(ProcSnapshot::read(pid, "guard leader")?),
        None => None,
    };
    validate_chain(
        mcp_pid,
        &before_mcp,
        &before_cli,
        &before_node,
        &before_child,
        before_guard_leader.as_ref(),
        other.as_ref(),
        shell,
        sleep,
    )?;

    // Every handle is opened before its process is verified again, and an
    // unverified handle is only dropped (closed), never signalled or kept.
    let cli_fd = open_pidfd(cli_pid)?;
    let node_fd = open_pidfd(node_pid)?;
    let child_fd = open_pidfd(child_pid)?;
    let guard_leader_fd = match guard_leader_pid {
        Some(pid) => Some(open_pidfd(pid)?),
        None => None,
    };
    let after_mcp = ProcSnapshot::read(mcp_pid, "MCP")?;
    let after_cli = ProcSnapshot::read(cli_pid, "CLI")?;
    let after_node = ProcSnapshot::read(node_pid, "node")?;
    let after_child = ProcSnapshot::read(child_pid, "child")?;
    let after_guard_leader = match guard_leader_pid {
        Some(pid) => Some(ProcSnapshot::read(pid, "guard leader")?),
        None => None,
    };
    validate_chain(
        mcp_pid,
        &after_mcp,
        &after_cli,
        &after_node,
        &after_child,
        after_guard_leader.as_ref(),
        other.as_ref(),
        shell,
        sleep,
    )?;
    before_mcp.unchanged(&after_mcp, "MCP")?;
    before_cli.unchanged(&after_cli, "CLI")?;
    before_node.unchanged(&after_node, "node")?;
    before_child.unchanged(&after_child, "child")?;
    match (&before_guard_leader, &after_guard_leader) {
        (Some(before), Some(after)) => before.unchanged(after, "guard leader")?,
        (None, None) => {}
        _ => {
            return Err("guard leader changed while its pidfd was being opened".to_owned());
        }
    }
    let guard_leader = match (guard_leader_fd, after_guard_leader) {
        (Some(pidfd), Some(snapshot)) => Some(ProcessHandle {
            id: ProcessId {
                pid: snapshot.pid,
                started: snapshot.started,
            },
            pidfd,
        }),
        (None, None) => None,
        _ => return Err("guard leader handle changed while it was being verified".to_owned()),
    };

    Ok(VerifiedProcesses {
        mcp: ProcessId {
            pid: mcp_pid,
            started: after_mcp.started,
        },
        cli: ProcessHandle {
            id: ProcessId {
                pid: cli_pid,
                started: after_cli.started,
            },
            pidfd: cli_fd,
        },
        node: ProcessHandle {
            id: ProcessId {
                pid: node_pid,
                started: after_node.started,
            },
            pidfd: node_fd,
        },
        child: ProcessHandle {
            id: ProcessId {
                pid: child_pid,
                started: after_child.started,
            },
            pidfd: child_fd,
        },
        guard_leader,
        mcp_group: after_mcp.group,
        cli_group: after_cli.group,
        tool_group: after_node.group,
    })
}

fn verify_into_guard(
    guard: &mut KillGuard,
    mcp_pid: u32,
    records: &Path,
    shell: &Path,
    sleep: &Path,
    other: Option<SessionGroups>,
) -> usize {
    let verified = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
        verify_process_chain(mcp_pid, records, shell, sleep, other)
    })
    .unwrap_or_else(|error| {
        panic!(
            "the MCP session at {mcp_pid} did not show a verified CLI -> node -> child chain (with any guard leader) within {PROCESS_APPEAR_WAIT:?}: {error}"
        )
    });
    guard.keep(verified)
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
