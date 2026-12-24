//! Child-side Linux supervisor: enables single-command child-subreaper
//! ownership, spawns the CLI with the parent-death signal expectation, reaps
//! the whole adopted tree in bounded rounds with deadlines first, and writes
//! one bounded terminal record over the private control connection.

use std::io;
use std::process::ExitCode;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use super::super::record::{CleanupCompletion, CliCompletion, STOP_BYTE, TerminalRecord};
use super::super::within;
use super::{CLEANUP_WAIT, SUPERVISED_CHILD_ARGUMENT, SUPERVISED_PARENT_ARGUMENT};

/// Installs the kernel parent-death signal for a CLI started by the hidden
/// supervisor child flag. The supervisor passed its expected pid as a
/// comparison-only hidden argument (never a signal target). The CLI rejects
/// init, a mismatched parent before setting, and any parent change after
/// setting, so a supervisor that dies during startup leaves no silently
/// unowned CLI. The check narrows but cannot remove the tiny window between
/// the final `getppid` check and the parent's death.
pub fn install_supervised_child(expected_parent: Option<u32>) -> bool {
    use rustix::process::{Pid, Signal, getpid, getppid, set_parent_process_death_signal};
    let Some(raw) = expected_parent else {
        return false;
    };
    let Ok(raw) = i32::try_from(raw) else {
        return false;
    };
    let Some(expected) = Pid::from_raw(raw) else {
        return false;
    };
    if expected == Pid::INIT || expected == getpid() {
        return false;
    }
    if getppid() != Some(expected) {
        return false;
    }
    if set_parent_process_death_signal(Some(Signal::KILL)).is_err() {
        return false;
    }
    getppid() == Some(expected)
}

/// Runs the hidden per-command supervisor entry.
pub fn run_process_supervisor(grace: Duration, command: Vec<String>) -> ExitCode {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return finish_supervisor(TerminalRecord {
            cli: CliCompletion::StartFailed,
            cleanup: CleanupCompletion::Confirmed,
        });
    };
    let result = runtime.block_on(supervise(grace, command));
    runtime.shutdown_timeout(Duration::from_millis(0));
    result
}

/// Most children reaped in one round before the supervisor checks deadlines
/// and control again.
const REAP_ROUND_MAX: usize = 64;

/// How many owned children the supervisor still has, as the kernel tells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Children {
    Remaining,
    NoneLeft,
    Lost,
}

/// What one bounded reaping round saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReapRound {
    Idle,
    More,
    NoChildren,
    Failed,
}

/// What the one control read returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlRead {
    Stop,
    Closed,
    Error,
}

/// The supervisor's control-connection lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlState {
    Open,
    StopRequested,
    PeerClosed,
    Failed,
}

/// One authoritative deadline per lifecycle phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Running,
    Stopping { deadline: tokio::time::Instant },
    Draining { deadline: tokio::time::Instant },
}

impl Phase {
    fn deadline(self) -> Option<tokio::time::Instant> {
        match self {
            Self::Running => None,
            Self::Stopping { deadline } | Self::Draining { deadline } => Some(deadline),
        }
    }
}

/// The final cleanup decision after the lifecycle loop ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Confirmed,
    Failed,
}

struct SupervisedTree {
    cli_pid: rustix::process::Pid,
    cli: Option<CliCompletion>,
    children: Children,
}

impl SupervisedTree {
    fn new(cli_pid: rustix::process::Pid) -> Self {
        Self {
            cli_pid,
            cli: None,
            children: Children::Remaining,
        }
    }

    /// Reaps at most [`REAP_ROUND_MAX`] exited children, recording the CLI's
    /// exact wait outcome and noticing when the kernel reports no children
    /// left (`ECHILD`). A capped round lets the outer loop check deadlines
    /// and control events between bursts of exited children.
    fn reap_round(&mut self) -> ReapRound {
        use rustix::io::Errno;
        use rustix::process::{WaitOptions, wait};
        for _ in 0..REAP_ROUND_MAX {
            match wait(WaitOptions::NOHANG) {
                Ok(Some((pid, status))) => {
                    if pid == self.cli_pid && self.cli.is_none() {
                        self.cli = Some(cli_completion(status));
                    }
                }
                Ok(None) => {
                    self.children = Children::Remaining;
                    return ReapRound::Idle;
                }
                Err(Errno::INTR) => {}
                Err(Errno::CHILD) => {
                    self.children = Children::NoneLeft;
                    return ReapRound::NoChildren;
                }
                Err(_) => {
                    self.children = Children::Lost;
                    return ReapRound::Failed;
                }
            }
        }
        ReapRound::More
    }
}

fn cli_completion(status: rustix::process::WaitStatus) -> CliCompletion {
    if let Some(code) = status.exit_status() {
        CliCompletion::Exited { code }
    } else if let Some(signal) = status.terminating_signal() {
        CliCompletion::Signaled { signal }
    } else {
        CliCompletion::StatusLost
    }
}

fn spawn_cli(command: &[String]) -> io::Result<rustix::process::Pid> {
    use rustix::process::{Pid, getpid};
    use std::os::unix::process::CommandExt;

    let executable = std::env::current_exe()?;
    let parent = getpid();
    let mut process = std::process::Command::new(executable);
    process
        .arg(crate::tool::child::GUARD_CHILDREN_ARGUMENT)
        .arg(SUPERVISED_CHILD_ARGUMENT)
        .arg(SUPERVISED_PARENT_ARGUMENT)
        .arg(parent.as_raw_nonzero().get().to_string())
        .args(command)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::null())
        .process_group(0);
    let child = process.spawn()?;
    let id = child.id();
    drop(child);
    i32::try_from(id)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::other("the supervised command has no process id"))
}

async fn supervise(grace: Duration, command: Vec<String>) -> ExitCode {
    use rustix::process::{Pid, Signal, kill_process, kill_process_group, set_child_subreaper};
    use tokio::signal::unix::{SignalKind, signal};

    if command.is_empty() {
        return finish_supervisor(TerminalRecord {
            cli: CliCompletion::StartFailed,
            cleanup: CleanupCompletion::Confirmed,
        });
    }
    if set_child_subreaper(Some(Pid::INIT)).is_err()
        || rustix::process::child_subreaper().ok().flatten() != Some(Pid::INIT)
    {
        return finish_supervisor(TerminalRecord {
            cli: CliCompletion::StartFailed,
            cleanup: CleanupCompletion::Confirmed,
        });
    }
    let mut child_events = match signal(SignalKind::child()) {
        Ok(events) => events,
        Err(_) => {
            return finish_supervisor(TerminalRecord {
                cli: CliCompletion::StartFailed,
                cleanup: CleanupCompletion::Confirmed,
            });
        }
    };
    let cli_pid = match spawn_cli(&command) {
        Ok(pid) => pid,
        Err(_) => {
            return finish_supervisor(TerminalRecord {
                cli: CliCompletion::StartFailed,
                cleanup: CleanupCompletion::Confirmed,
            });
        }
    };
    let mut tree = SupervisedTree::new(cli_pid);
    let mut reaping_more = matches!(tree.reap_round(), ReapRound::More);

    let control = async {
        let mut stdin = tokio::io::stdin();
        let mut bytes = [0u8; 8];
        loop {
            match stdin.read(&mut bytes).await {
                Ok(0) => return ControlRead::Closed,
                Ok(1) if bytes.first() == Some(&STOP_BYTE) => return ControlRead::Stop,
                Ok(_) => return ControlRead::Error,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return ControlRead::Error,
            }
        }
    };
    tokio::pin!(control);
    let mut control_state = ControlState::Open;
    let mut phase = Phase::Running;

    let end = 'alive: loop {
        if tree.children == Children::Lost {
            break End::Failed;
        }
        if tree.cli.is_some() && tree.children == Children::NoneLeft {
            break End::Confirmed;
        }
        if tree.cli.is_none() && tree.children == Children::NoneLeft {
            tree.cli = Some(CliCompletion::StatusLost);
            break End::Confirmed;
        }
        match phase {
            Phase::Running if tree.cli.is_some() => {
                phase = Phase::Draining {
                    deadline: within(CLEANUP_WAIT),
                };
            }
            Phase::Stopping { .. } if tree.cli.is_some() => {
                phase = Phase::Draining {
                    deadline: within(CLEANUP_WAIT),
                };
            }
            _ => {}
        }
        let deadline = phase.deadline();
        let mut timer_fired = false;
        tokio::select! {
            biased;
            () = wait_until(deadline), if deadline.is_some() => {
                timer_fired = true;
            }
            result = &mut control, if control_state == ControlState::Open => {
                control_state = match result {
                    ControlRead::Stop => ControlState::StopRequested,
                    ControlRead::Closed => ControlState::PeerClosed,
                    ControlRead::Error => ControlState::Failed,
                };
                if matches!(phase, Phase::Running) && tree.cli.is_none() {
                    kill_process(cli_pid, Signal::TERM).ok();
                    phase = Phase::Stopping {
                        deadline: within(grace),
                    };
                }
            }
            event = child_events.recv() => {
                if event.is_none() {
                    break 'alive End::Failed;
                }
            }
            _ = std::future::ready(()), if reaping_more => {}
        }
        if timer_fired {
            match phase {
                Phase::Stopping { .. } => {
                    kill_process_group(cli_pid, Signal::KILL).ok();
                    kill_process(cli_pid, Signal::KILL).ok();
                    phase = Phase::Draining {
                        deadline: within(CLEANUP_WAIT),
                    };
                }
                Phase::Draining { .. } => break 'alive End::Failed,
                Phase::Running => {}
            }
            continue 'alive;
        }
        let round = tree.reap_round();
        reaping_more = matches!(round, ReapRound::More);
        if tree.children == Children::Lost {
            break 'alive End::Failed;
        }
    };

    let cli = tree.cli.unwrap_or(CliCompletion::StatusLost);
    let cleanup = if end == End::Failed
        || control_state == ControlState::Failed
        || tree.children == Children::Lost
    {
        CleanupCompletion::Failed
    } else {
        CleanupCompletion::Confirmed
    };
    finish_supervisor(TerminalRecord { cli, cleanup })
}

async fn wait_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

/// Reads the hidden supervisor entry's one-byte control request and writes
/// no terminal record until the CLI's whole tree is done.
fn write_terminal(record: TerminalRecord) -> bool {
    let bytes = record.encode();
    let mut rest = bytes.get(..).unwrap_or_default();
    let stdin = std::io::stdin();
    while !rest.is_empty() {
        match rustix::io::write(&stdin, rest) {
            Ok(0) => return false,
            Ok(n) => {
                let Some(tail) = rest.get(n..) else {
                    return false;
                };
                rest = tail;
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return false,
        }
    }
    true
}

fn finish_supervisor(record: TerminalRecord) -> ExitCode {
    if !write_terminal(record) {
        return ExitCode::FAILURE;
    }
    ExitCode::from(record.expected_exit().code())
}
