//! The process-group guard for commands an MCP session owns.
//!
//! The guard is the same executable started with the hidden flag
//! `--vibe-process-guard`. It is started inheriting the command's process
//! group, refuses if it is already a group leader (so a misinvoked guard
//! never signals an existing caller group), creates a new private group of
//! its own, verifies that it leads it, and sends one ready byte to the
//! parent over a private readiness socket. The parent then starts the real
//! tool or Postgres in the guard's group. The parent keeps the write end of
//! a separate lifeline socket as the guard's standard input; if the parent
//! dies, the lifeline closes, the guard verifies it still leads the group
//! it created, and kills only that group.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{ExitCode, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use rustix::process::{Pid, Signal, getpgid, kill_process_group, setpgid};
use tokio::io::AsyncReadExt;

use super::{BoundedWait, pid_of, wait_bounded};

/// How long the parent waits for the guard's ready byte and the guard's
/// group to be verified.
const READY_WAIT: Duration = Duration::from_secs(10);

/// How long cleanup waits for a guard it killed (or whose lifeline it
/// closed) to be reaped before dropping the handle to tokio's reap queue.
const GUARD_REAP_WAIT: Duration = Duration::from_secs(5);

/// The one byte the guard sends on the private readiness socket.
const READY_BYTE: u8 = b'R';

/// The hidden root flag `main` uses to start the program as a process guard.
pub const PROCESS_GUARD_FLAG: &str = "vibe-process-guard";
/// The same flag as the guard's one argument.
pub const PROCESS_GUARD_ARGUMENT: &str = "--vibe-process-guard";
/// The hidden global flag `vibe mcp` adds to the commands it starts.
pub const GUARD_CHILDREN_FLAG: &str = "vibe-guard-children";
/// The same flag as the argument `vibe mcp` adds.
pub(crate) const GUARD_CHILDREN_ARGUMENT: &str = "--vibe-guard-children";

/// Whether child commands in this process get a guard leader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildGuards {
    Ordinary,
    McpSession,
}

static CHILD_GUARDS: OnceLock<ChildGuards> = OnceLock::new();

/// Marks this process as a command started by an MCP session: each child
/// process group it starts gets a guard leader.
pub fn guard_children_in_this_process() {
    let _set = CHILD_GUARDS.set(ChildGuards::McpSession);
}

fn child_guards() -> ChildGuards {
    CHILD_GUARDS.get().copied().unwrap_or(ChildGuards::Ordinary)
}

/// Runs the hidden process-guard entry.
///
/// A process already leading a group cannot know whether that group is its
/// own private group or a caller's, so it refuses: it creates no group,
/// sends no readiness, and signals nothing, waiting only for its lifeline to
/// close before exiting with failure. Otherwise it creates a new private
/// group with `setpgid` and verifies it leads that group before sending the
/// one ready byte on standard output (the private readiness socket). Only
/// after that does it wait for its standard-input lifeline to close, and
/// then kills only the group it created, after verifying again that it
/// still leads it. No argument names a pid or a group.
pub fn run_process_guard() -> ExitCode {
    let me = rustix::process::getpid();
    if rustix::process::getpgrp() == me {
        wait_for_lifeline();
        return ExitCode::FAILURE;
    }
    if setpgid(Some(me), Some(me)).is_err() {
        return ExitCode::FAILURE;
    }
    if rustix::process::getpgrp() != me {
        return ExitCode::FAILURE;
    }
    if write_ready().is_err() {
        return ExitCode::FAILURE;
    }
    wait_for_lifeline();
    let me = rustix::process::getpid();
    let group = rustix::process::getpgrp();
    if group != me {
        return ExitCode::FAILURE;
    }
    kill_process_group(group, Signal::KILL).ok();
    ExitCode::SUCCESS
}

/// Sends the one fixed ready record on the private readiness socket that is
/// this process's standard output.
fn write_ready() -> io::Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    out.write_all(&[READY_BYTE])?;
    out.flush()
}

/// Reads standard input to its end (or error), however long that takes.
fn wait_for_lifeline() {
    use std::io::{ErrorKind, Read};
    let mut stdin = std::io::stdin().lock();
    let mut bytes = [0u8; 64];
    loop {
        match stdin.read(&mut bytes) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// The verified guard leader of one child process group. It is started in
/// the parent's group, creates and verifies its own private group, and
/// holds the read end of the lifeline socket as standard input; this
/// process keeps the write end.
pub(crate) struct Guard {
    child: tokio::process::Child,
    group: Pid,
    lifeline: Option<UnixStream>,
    state: GuardState,
}

/// Ownership of a guard child handle and therefore of its group id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardState {
    /// The guard is unreaped, so its pid is still our child and its group id
    /// cannot have been reused.
    Owned,
    /// `wait` returned `Ok(Ok(_))`: the guard was reaped; never signal again.
    Reaped,
    /// `wait` failed or could not confirm a reap; ownership is no longer
    /// proven, so its pid/group is never signalled again.
    Lost,
    /// A bounded reap timed out: the guard is unreaped, but no further
    /// signal is sent; dropping hands the handle only to the orphan reaper.
    Unreaped,
    /// An unready guard handed its ownership to the handshaken guard.
    Disarmed,
}

/// The owner of an unready guard child from spawn through the readiness
/// handshake and failure cleanup. While it exists, cancellation or drop
/// closes the parent lifeline and readiness ends and stops only the still
/// owned, unreaped child process through `start_kill`; it never signals a
/// process group. Only after the ready byte and group verification does it
/// disarm into a handshaken [`Guard`].
struct StartingGuard {
    child: Option<tokio::process::Child>,
    group: Option<Pid>,
    lifeline: Option<UnixStream>,
    ready: Option<tokio::net::UnixStream>,
    state: GuardState,
}

impl StartingGuard {
    fn new(
        child: tokio::process::Child,
        group: Option<Pid>,
        lifeline: UnixStream,
        ready: tokio::net::UnixStream,
    ) -> Self {
        Self {
            child: Some(child),
            group,
            lifeline: Some(lifeline),
            ready: Some(ready),
            state: GuardState::Owned,
        }
    }

    fn close_pipes(&mut self) {
        drop(self.lifeline.take());
        drop(self.ready.take());
    }

    /// Stops and reaps an unready guard. Only the guard process itself is
    /// signalled through its still-owned child handle, never a group. Only
    /// `Ok(Ok(_))` is a reap; a failed wait loses ownership and a timeout
    /// stops further signals. If this cleanup future is cancelled, dropping
    /// this owner closes the pipes and calls `start_kill` while the child is
    /// still owned and unreaped.
    async fn stop_and_reap(mut self) {
        self.close_pipes();
        if self.state != GuardState::Owned {
            return;
        }
        let Some(child) = self.child.as_mut() else {
            self.state = GuardState::Disarmed;
            return;
        };
        child.start_kill().ok();
        match wait_bounded(child, GUARD_REAP_WAIT).await {
            BoundedWait::Reaped => self.state = GuardState::Reaped,
            BoundedWait::Lost => self.state = GuardState::Lost,
            BoundedWait::StillRunning => self.state = GuardState::Unreaped,
        }
    }

    async fn handshake(mut self) -> io::Result<Guard> {
        let Some(group) = self.group else {
            self.stop_and_reap().await;
            return Err(io::Error::other("the process guard has no process id"));
        };
        let result = match self.ready.as_mut() {
            Some(ready) => read_ready(ready).await,
            None => Err(io::Error::other(
                "the process guard has no readiness socket",
            )),
        };
        let failure = match result {
            Ok(()) if getpgid(Some(group)).ok() == Some(group) => {
                let Some(child) = self.child.take() else {
                    return Err(io::Error::other("the process guard child handle was lost"));
                };
                let lifeline = self.lifeline.take();
                drop(self.ready.take());
                self.state = GuardState::Disarmed;
                return Ok(Guard {
                    child,
                    group,
                    lifeline,
                    state: GuardState::Owned,
                });
            }
            Ok(()) => io::Error::other("the process guard did not lead its own process group"),
            Err(error) => error,
        };
        self.stop_and_reap().await;
        Err(failure)
    }
}

impl Drop for StartingGuard {
    fn drop(&mut self) {
        self.close_pipes();
        if self.state == GuardState::Owned
            && let Some(child) = &mut self.child
        {
            // Tokio will not kill on drop (`kill_on_drop(false)`); stop the
            // still-owned, unreaped guard process only, never its group.
            child.start_kill().ok();
        }
    }
}

impl Guard {
    async fn start() -> io::Result<Self> {
        let (lifeline, lifeline_reader) = UnixStream::pair()?;
        let lifeline_reader: OwnedFd = lifeline_reader.into();
        let (ready_reader, ready_writer) = UnixStream::pair()?;
        ready_reader.set_nonblocking(true)?;
        let ready_reader = tokio::net::UnixStream::from_std(ready_reader)?;
        let ready_writer: OwnedFd = ready_writer.into();

        // The command is dropped right after spawning so this process keeps
        // neither the guard's standard input nor its readiness writer open.
        // The guard inherits this process's group until it creates its own.
        let child = {
            let mut command = tokio::process::Command::new(std::env::current_exe()?);
            command
                .arg(PROCESS_GUARD_ARGUMENT)
                .stdin(Stdio::from(lifeline_reader))
                .stdout(Stdio::from(ready_writer))
                .stderr(Stdio::null())
                // Guard cleanup and owned reaping are explicit below; a
                // dropped handle must not signal a possibly reused bare pid.
                .kill_on_drop(false);
            command.spawn()?
        };
        let group = pid_of(child.id());
        StartingGuard::new(child, group, lifeline, ready_reader)
            .handshake()
            .await
    }

    /// The guard's process-group id. This process is its parent and has not
    /// reaped it while this is used as a target.
    pub(crate) fn group(&self) -> Pid {
        self.group
    }

    /// The same id as `process_group` takes on a command.
    pub(crate) fn group_raw(&self) -> i32 {
        self.group.as_raw_nonzero().get()
    }

    /// Closes this process's end of the lifeline: the guard then sees EOF.
    pub(crate) fn close_lifeline(&mut self) {
        drop(self.lifeline.take());
    }

    /// Sends `SIGKILL` to the guard's group only while the guard is still
    /// an unreaped owned child, so its group id cannot have been reused.
    pub(crate) fn kill_group(&self) {
        if self.state == GuardState::Owned {
            kill_process_group(self.group, Signal::KILL).ok();
        }
    }

    /// Waits for the guard process after its group was stopped (or its
    /// lifeline closed), reaping it within [`GUARD_REAP_WAIT`]. Only
    /// `Ok(Ok(_))` marks it reaped. On `Ok(Err(_))` ownership is lost and
    /// the group is never signalled again. If the wait times out, the guard
    /// is unreaped but no further signal is sent: `kill_on_drop(false)`
    /// means dropping the handle never kills it; Tokio's orphan reaper only
    /// waits and reaps, and this code does not signal it again.
    pub(crate) async fn reap(&mut self) {
        if self.state != GuardState::Owned {
            return;
        }
        self.kill_group();
        self.close_lifeline();
        match wait_bounded(&mut self.child, GUARD_REAP_WAIT).await {
            BoundedWait::Reaped => self.state = GuardState::Reaped,
            BoundedWait::Lost => self.state = GuardState::Lost,
            BoundedWait::StillRunning => self.state = GuardState::Unreaped,
        }
    }

    /// Ends the guard and its group after the real command could not start.
    pub(crate) async fn abort(mut self) {
        self.reap().await;
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Only an owned, unreaped guard has a safe group id to signal. A
        // reaped, lost or timed-out guard is never signalled again: with
        // `kill_on_drop(false)`, dropping its handle only leaves it to
        // Tokio's orphan reaper (wait/reap, never signal).
        if self.state == GuardState::Owned {
            self.kill_group();
            self.close_lifeline();
        }
    }
}

/// Reads the one-byte ready record within [`READY_WAIT`].
async fn read_ready(reader: &mut tokio::net::UnixStream) -> io::Result<()> {
    let mut byte = [0u8; 1];
    tokio::time::timeout(READY_WAIT, reader.read_exact(&mut byte))
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "the process guard was not ready in time",
            )
        })?
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("the process guard was not ready: {error}"),
            )
        })?;
    if byte == [READY_BYTE] {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the process guard sent an unexpected readiness record",
        ))
    }
}

/// A guard for this child command when an MCP session owns the program run,
/// and none for an ordinary command.
pub(crate) async fn guard_for_command() -> io::Result<Option<Guard>> {
    match child_guards() {
        ChildGuards::Ordinary => Ok(None),
        ChildGuards::McpSession => Guard::start().await.map(Some),
    }
}
