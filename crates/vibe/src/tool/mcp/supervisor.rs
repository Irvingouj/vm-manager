//! The per-command supervisor for MCP-managed commands (ADR 0048).
//!
//! On Linux every MCP-managed command except sign-in runs as
//! `MCP -> supervisor -> CLI`: the supervisor is this executable under the
//! hidden `--vibe-process-supervisor` entry, owns only that command's tree as
//! a child subreaper, reaps the CLI and every adopted descendant, and reports
//! one bounded terminal record over a private control connection. The CLI
//! asks the kernel for a parent-death signal when it starts, so a supervisor
//! that dies does not leave the CLI running unowned. On platforms without
//! the Linux child-subreaper primitive the MCP keeps its direct CLI child
//! path; no timeout or fixed delay is reported as confirmed completion there,
//! and a forced non-Linux direct stop reports an explicit failure because it
//! cannot prove detached descendants ended.

#[cfg(target_os = "linux")]
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream as StdUnixStream;
use std::process::ExitCode;
#[cfg(target_os = "linux")]
use std::process::Stdio;
use std::time::Duration;
#[cfg(target_os = "linux")]
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const SUPERVISOR_FLAG: &str = "vibe-process-supervisor";
#[cfg(target_os = "linux")]
pub const SUPERVISOR_ARGUMENT: &str = "--vibe-process-supervisor";
pub const SUPERVISOR_GRACE_FLAG: &str = "vibe-supervisor-grace";
#[cfg(target_os = "linux")]
pub const SUPERVISOR_GRACE_ARGUMENT: &str = "--vibe-supervisor-grace";
pub const SUPERVISED_CHILD_FLAG: &str = "vibe-supervised-child";
#[cfg(target_os = "linux")]
pub const SUPERVISED_CHILD_ARGUMENT: &str = "--vibe-supervised-child";
pub const SUPERVISED_PARENT_FLAG: &str = "vibe-supervised-parent";
#[cfg(target_os = "linux")]
pub const SUPERVISED_PARENT_ARGUMENT: &str = "--vibe-supervised-parent";

#[cfg(target_os = "linux")]
const STOP_BYTE: u8 = b'S';
#[cfg(target_os = "linux")]
const RECORD_LEN: usize = 11;
#[cfg(target_os = "linux")]
const RECORD_VERSION: u8 = 1;

/// The supervisor's cleanup bound after the CLI is reaped or forced.
#[cfg(target_os = "linux")]
pub(crate) const CLEANUP_WAIT: Duration = Duration::from_secs(10);
/// Extra time the MCP gives the supervisor to report and exit.
#[cfg(target_os = "linux")]
const REPORT_MARGIN: Duration = Duration::from_secs(2);
/// Bound for collecting a terminal record after the output pipe closed.
#[cfg(target_os = "linux")]
const FINISH_WAIT: Duration = Duration::from_secs(5);
/// Bound for forcing and reaping a failed supervisor process.
#[cfg(target_os = "linux")]
const FORCE_REAP_WAIT: Duration = Duration::from_secs(2);

/// The CLI's exact wait outcome, or an explicit failure to learn it.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CliCompletion {
    Exited { code: i32 },
    Signaled { signal: i32 },
    StartFailed,
    StatusLost,
}

/// Whether the whole owned tree was confirmed finished.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CleanupCompletion {
    Confirmed,
    Failed,
}

/// One bounded terminal record: the CLI outcome and cleanup outcome.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TerminalRecord {
    pub(crate) cli: CliCompletion,
    pub(crate) cleanup: CleanupCompletion,
}

/// A completion failure with whatever CLI outcome was observed, preserved
/// separately for the failure message and never reported as success.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CleanupFailure {
    pub(crate) status: Option<CliCompletion>,
}

#[cfg(target_os = "linux")]
impl TerminalRecord {
    fn encode(self) -> [u8; RECORD_LEN] {
        let (cli_tag, value) = match self.cli {
            CliCompletion::Exited { code } => (0_u8, code),
            CliCompletion::Signaled { signal } => (1_u8, signal),
            CliCompletion::StartFailed => (2_u8, 0),
            CliCompletion::StatusLost => (3_u8, 0),
        };
        let cleanup_tag = match self.cleanup {
            CleanupCompletion::Confirmed => 0_u8,
            CleanupCompletion::Failed => 1_u8,
        };
        let [v0, v1, v2, v3] = value.to_le_bytes();
        [
            b'V',
            b'M',
            b'S',
            b'P',
            RECORD_VERSION,
            cli_tag,
            v0,
            v1,
            v2,
            v3,
            cleanup_tag,
        ]
    }

    fn decode(bytes: &[u8; RECORD_LEN]) -> Option<Self> {
        let [
            m0,
            m1,
            m2,
            m3,
            version,
            cli_tag,
            v0,
            v1,
            v2,
            v3,
            cleanup_tag,
        ] = *bytes;
        if [m0, m1, m2, m3] != *b"VMSP" || version != RECORD_VERSION {
            return None;
        }
        let value = i32::from_le_bytes([v0, v1, v2, v3]);
        let cli = match cli_tag {
            0 if (0..=255).contains(&value) => CliCompletion::Exited { code: value },
            1 if value > 0 => CliCompletion::Signaled { signal: value },
            2 if value == 0 => CliCompletion::StartFailed,
            3 if value == 0 => CliCompletion::StatusLost,
            _ => return None,
        };
        let cleanup = match cleanup_tag {
            0 => CleanupCompletion::Confirmed,
            1 => CleanupCompletion::Failed,
            _ => return None,
        };
        Some(Self { cli, cleanup })
    }
}

/// The completion bound for one stop request: the CLI's grace, the
/// supervisor's cleanup bound, and time for its terminal record and exit.
#[cfg(target_os = "linux")]
pub(crate) fn stop_limit(grace: Duration) -> Duration {
    grace + CLEANUP_WAIT + REPORT_MARGIN
}

#[cfg(target_os = "linux")]
fn within(limit: Duration) -> tokio::time::Instant {
    tokio::time::Instant::now() + limit
}

/// Reads the hidden supervisor entry's one-byte control request and writes
/// no terminal record until the CLI's whole tree is done.
#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
fn finish_supervisor(record: TerminalRecord) -> ExitCode {
    if !write_terminal(record) {
        return ExitCode::FAILURE;
    }
    if record.cleanup == CleanupCompletion::Confirmed
        && matches!(
            record.cli,
            CliCompletion::Exited { .. } | CliCompletion::Signaled { .. }
        )
    {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Installs the kernel parent-death signal for a CLI started by the hidden
/// supervisor child flag. The supervisor passed its expected pid as a
/// comparison-only hidden argument (never a signal target). The CLI rejects
/// init, a mismatched parent before setting, and any parent change after
/// setting, so a supervisor that dies during startup leaves no silently
/// unowned CLI. Linux only: the signal is not a portable primitive, and the
/// check narrows but cannot remove the tiny window between the final
/// `getppid` check and the parent's death.
#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn install_supervised_child(_expected_parent: Option<u32>) -> bool {
    false
}

/// Runs the hidden per-command supervisor entry.
#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn run_process_supervisor(_grace: Duration, _command: Vec<String>) -> ExitCode {
    ExitCode::FAILURE
}

/// Most children reaped in one round before the supervisor checks deadlines
/// and control again.
#[cfg(target_os = "linux")]
const REAP_ROUND_MAX: usize = 64;

/// How many owned children the supervisor still has, as the kernel tells it.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Children {
    Remaining,
    NoneLeft,
    Lost,
}

/// What one bounded reaping round saw.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReapRound {
    Idle,
    More,
    NoChildren,
    Failed,
}

/// What the one control read returned.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlRead {
    Stop,
    Closed,
    Error,
}

/// The supervisor's control-connection lifecycle.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlState {
    Open,
    StopRequested,
    PeerClosed,
    Failed,
}

/// One authoritative deadline per lifecycle phase.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Running,
    Stopping { deadline: tokio::time::Instant },
    Draining { deadline: tokio::time::Instant },
}

#[cfg(target_os = "linux")]
impl Phase {
    fn deadline(self) -> Option<tokio::time::Instant> {
        match self {
            Self::Running => None,
            Self::Stopping { deadline } | Self::Draining { deadline } => Some(deadline),
        }
    }
}

/// The final cleanup decision after the lifecycle loop ends.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Confirmed,
    Failed,
}

#[cfg(target_os = "linux")]
struct SupervisedTree {
    cli_pid: rustix::process::Pid,
    cli: Option<CliCompletion>,
    children: Children,
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
fn cli_completion(status: rustix::process::WaitStatus) -> CliCompletion {
    if let Some(code) = status.exit_status() {
        CliCompletion::Exited { code }
    } else if let Some(signal) = status.terminating_signal() {
        CliCompletion::Signaled { signal }
    } else {
        CliCompletion::StatusLost
    }
}

#[cfg(target_os = "linux")]
fn spawn_cli(command: &[String]) -> io::Result<rustix::process::Pid> {
    use rustix::process::{Pid, getpid};
    use std::os::unix::process::CommandExt;

    let executable = std::env::current_exe()?;
    let parent = getpid();
    let mut process = std::process::Command::new(executable);
    process
        .arg(super::super::child::GUARD_CHILDREN_ARGUMENT)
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

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
async fn wait_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

// ---- Parent side: the MCP session's owner of one supervisor --------------

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopRequest {
    NotSent,
    Sent,
    Failed,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Deadline {
    Unset,
    Waiting(tokio::time::Instant),
    Expired,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SupervisorExit {
    Code(i32),
    Signal(i32),
    Unknown,
}

#[cfg(target_os = "linux")]
fn supervisor_exit(status: std::process::ExitStatus) -> SupervisorExit {
    use std::os::unix::process::ExitStatusExt;
    if let Some(code) = status.code() {
        SupervisorExit::Code(code)
    } else if let Some(signal) = status.signal() {
        SupervisorExit::Signal(signal)
    } else {
        SupervisorExit::Unknown
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildState {
    Owned,
    Exited(SupervisorExit),
    Lost,
    Unreaped,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordProgress {
    Incomplete,
    Complete(TerminalRecord),
    Failed,
}

#[cfg(target_os = "linux")]
enum StopMode {
    Stop,
    Finish,
}

/// One MCP-owned supervisor process and its private control connection.
/// Everything that must survive cancellation lives in these fields.
#[cfg(target_os = "linux")]
pub(crate) struct Supervised {
    child: tokio::process::Child,
    reader: tokio::net::unix::OwnedReadHalf,
    writer: tokio::net::unix::OwnedWriteHalf,
    stop: StopRequest,
    record_bytes: [u8; RECORD_LEN],
    record_len: usize,
    record: RecordProgress,
    child_state: ChildState,
    deadline: Deadline,
    force_deadline: Option<tokio::time::Instant>,
}

#[cfg(target_os = "linux")]
impl Supervised {
    pub(crate) fn spawn<'a>(
        argv: impl Iterator<Item = &'a str>,
        grace: Duration,
    ) -> io::Result<Self> {
        use tokio::net::UnixStream;

        let (parent_control, child_control) = StdUnixStream::pair()?;
        parent_control.set_nonblocking(true)?;
        let parent_control = UnixStream::from_std(parent_control)?;
        let (reader, writer) = parent_control.into_split();
        let child_control: OwnedFd = child_control.into();
        let mut process = tokio::process::Command::new(std::env::current_exe()?);
        process
            .arg(SUPERVISOR_ARGUMENT)
            .arg(SUPERVISOR_GRACE_ARGUMENT)
            .arg(grace.as_secs().to_string())
            .arg("--")
            .args(argv)
            .stdin(Stdio::from(child_control))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(false);
        let child = process.spawn()?;
        Ok(Self {
            child,
            reader,
            writer,
            stop: StopRequest::NotSent,
            record_bytes: [0u8; RECORD_LEN],
            record_len: 0,
            record: RecordProgress::Incomplete,
            child_state: ChildState::Owned,
            deadline: Deadline::Unset,
            force_deadline: None,
        })
    }

    pub(crate) fn stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.stdout.take()
    }

    /// Waits for the terminal record and reaping after output closed.
    pub(crate) async fn finish(&mut self) -> Result<TerminalRecord, CleanupFailure> {
        self.drive(StopMode::Finish, FINISH_WAIT).await
    }

    /// Sends the one stop request if needed, then waits for the terminal
    /// record, cleanup confirmation and reaping within one persistent bound.
    pub(crate) async fn stop(&mut self, limit: Duration) -> Result<(), CleanupFailure> {
        self.drive(StopMode::Stop, limit).await.map(drop)
    }

    async fn drive(
        &mut self,
        mode: StopMode,
        limit: Duration,
    ) -> Result<TerminalRecord, CleanupFailure> {
        if self.deadline == Deadline::Unset {
            self.deadline = Deadline::Waiting(within(limit));
        }
        loop {
            if let RecordProgress::Complete(record) = self.record
                && let ChildState::Exited(exit) = self.child_state
            {
                if terminal_consistent(record, exit) {
                    return record_result(record);
                }
                return Err(CleanupFailure {
                    status: Some(record.cli),
                });
            }
            if matches!(self.record, RecordProgress::Failed)
                || matches!(self.child_state, ChildState::Lost | ChildState::Unreaped)
            {
                let status = match self.record {
                    RecordProgress::Complete(record) => Some(record.cli),
                    _ => None,
                };
                self.force_stop_supervisor().await;
                return Err(CleanupFailure { status });
            }
            let deadline = match self.deadline {
                Deadline::Waiting(deadline) => deadline,
                Deadline::Expired => {
                    let status = match self.record {
                        RecordProgress::Complete(record) => Some(record.cli),
                        _ => None,
                    };
                    self.force_stop_supervisor().await;
                    return Err(CleanupFailure { status });
                }
                Deadline::Unset => return Err(CleanupFailure { status: None }),
            };
            let reserve_stop = matches!(mode, StopMode::Stop) && self.stop == StopRequest::NotSent;
            let read_record =
                self.record_len < RECORD_LEN && matches!(self.record, RecordProgress::Incomplete);
            let child_owned = self.child_state == ChildState::Owned;
            let remaining = RECORD_LEN.saturating_sub(self.record_len);
            let mut chunk = [0u8; RECORD_LEN];
            let mut empty: [u8; 0] = [];
            let target: &mut [u8] = if read_record {
                match chunk.get_mut(..remaining) {
                    Some(target) => target,
                    None => {
                        self.record = RecordProgress::Failed;
                        continue;
                    }
                }
            } else {
                &mut empty
            };
            let mut read_n = 0_usize;
            let mut deadline_fired = false;
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => {
                    self.deadline = Deadline::Expired;
                    deadline_fired = true;
                }
                result = self.reader.read(target), if read_record => {
                    match result {
                        Ok(0) | Err(_) => {
                            self.record = RecordProgress::Failed;
                        }
                        Ok(n) => {
                            read_n = n;
                        }
                    }
                }
                result = self.writer.write(&[STOP_BYTE]), if reserve_stop => {
                    match result {
                        Ok(1) => self.stop = StopRequest::Sent,
                        Ok(_) => {
                            self.stop = StopRequest::Failed;
                            if matches!(self.record, RecordProgress::Incomplete) {
                                self.record = RecordProgress::Failed;
                            }
                        }
                        Err(error)
                            if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => {
                            self.stop = StopRequest::Failed;
                        }
                    }
                }
                result = self.child.wait(), if child_owned => {
                    match result {
                        Ok(status) => {
                            self.child_state = ChildState::Exited(supervisor_exit(status));
                        }
                        Err(_error) => self.child_state = ChildState::Lost,
                    }
                }
            }
            if deadline_fired {
                let status = match self.record {
                    RecordProgress::Complete(record) => Some(record.cli),
                    _ => None,
                };
                self.force_stop_supervisor().await;
                return Err(CleanupFailure { status });
            }
            if read_n > 0 {
                let end = self.record_len.saturating_add(read_n);
                let copied = match (
                    chunk.get(..read_n),
                    self.record_bytes.get_mut(self.record_len..end),
                ) {
                    (Some(source), Some(destination)) => {
                        destination.copy_from_slice(source);
                        true
                    }
                    _ => false,
                };
                if copied && end <= RECORD_LEN {
                    self.record_len = end;
                    if self.record_len == RECORD_LEN {
                        self.record = match TerminalRecord::decode(&self.record_bytes) {
                            Some(record) => RecordProgress::Complete(record),
                            None => RecordProgress::Failed,
                        };
                    }
                } else {
                    self.record = RecordProgress::Failed;
                }
            }
        }
    }

    async fn force_stop_supervisor(&mut self) {
        if self.child_state != ChildState::Owned {
            return;
        }
        let deadline = match self.force_deadline {
            Some(deadline) => deadline,
            None => {
                let deadline = within(FORCE_REAP_WAIT);
                self.force_deadline = Some(deadline);
                self.child.start_kill().ok();
                deadline
            }
        };
        match tokio::time::timeout_at(deadline, self.child.wait()).await {
            Ok(Ok(status)) => {
                self.child_state = ChildState::Exited(supervisor_exit(status));
            }
            Ok(Err(_)) => self.child_state = ChildState::Lost,
            Err(_) => self.child_state = ChildState::Unreaped,
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Supervised {
    fn drop(&mut self) {
        if self.child_state == ChildState::Owned {
            self.child.start_kill().ok();
        }
    }
}

/// A confirmed terminal record with a normal CLI outcome needs supervisor
/// exit code 0; a legitimate failure record needs normal exit code 1. A
/// signal or any other code is an unconfirmed completion, never success.
#[cfg(target_os = "linux")]
fn terminal_consistent(record: TerminalRecord, exit: SupervisorExit) -> bool {
    let SupervisorExit::Code(code) = exit else {
        return false;
    };
    let success = record.cleanup == CleanupCompletion::Confirmed
        && matches!(
            record.cli,
            CliCompletion::Exited { .. } | CliCompletion::Signaled { .. }
        );
    if success { code == 0 } else { code == 1 }
}

#[cfg(target_os = "linux")]
fn record_result(record: TerminalRecord) -> Result<TerminalRecord, CleanupFailure> {
    if record.cleanup == CleanupCompletion::Failed
        || matches!(record.cli, CliCompletion::StatusLost)
    {
        Err(CleanupFailure {
            status: Some(record.cli),
        })
    } else {
        Ok(record)
    }
}
