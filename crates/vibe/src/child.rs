//! A tool run by the commands that work on a project (`vibe check`, `vibe
//! generate`, `vibe deploy`; blackbox/CONTRACT.md, "Checking a project",
//! "Deploying"): a program from the `PATH` (`node`, `git`) with the
//! arguments given, in the project's folder, with the command's own folder
//! as its `TMPDIR` and nothing on its standard input.
//!
//! - **Its own process group.** The tool is started as the leader of a new
//!   group, and the whole group is sent `SIGKILL` as soon as the tool has
//!   ended (before its leader is reaped: see `Group::stop`), and again (through [`Group`]'s `Drop`) if the run is given up
//!   before that, as when the check's time is up and its future is dropped.
//!   So nothing it started is left running, whichever way the check ends.
//!   (A process that leaves the group on purpose is not followed.) The
//!   child handles use `kill_on_drop(false)`: the group is stopped before
//!   the handles drop, and Tokio's orphan reaper only waits and reaps the
//!   unreaped handles afterwards, never sending its own kill-on-drop signal.
//! - **When an MCP session owns the command**, each group also has a guard
//!   leader of its own (the program itself, started with the hidden flag
//!   `--vibe-process-guard`). The guard inherits the CLI's group, refuses
//!   if already a leader, creates and verifies its own private group, and
//!   sends one bounded readiness byte; only then is the tool started in
//!   that group. The program keeps the write end of the guard's private
//!   lifeline; if the program dies without stopping the group, the lifeline
//!   closes, the guard checks that it leads the group it created, and kills
//!   that group. Ordinary commands started outside an MCP session start no
//!   guard and keep the exact earlier path.
//! - **Bounded reading.** Standard output and standard error are read to
//!   their end, at the same time as the tool is waited for, so that a full
//!   pipe never stalls it; what is kept of them is a [`Sink`]'s to bound.
//!   Reading goes on, and what is past the bound is dropped, until the
//!   pipes close (at the latest when the group is stopped).
//! - **No wait of its own.** The run has no end of its own: it is always
//!   inside the check's whole timeout, which drops it.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use tokio::io::{AsyncRead, AsyncReadExt};

mod guard;

pub(crate) use guard::{GUARD_CHILDREN_ARGUMENT, Guard, guard_for_command};
pub use guard::{
    GUARD_CHILDREN_FLAG, PROCESS_GUARD_FLAG, guard_children_in_this_process, run_process_guard,
};

/// How much of a pipe is read at a time.
const CHUNK_BYTES: usize = 8 * 1024;

/// A process id as `rustix` uses it; `None` when it is zero or does not fit.
fn pid_of(id: Option<u32>) -> Option<Pid> {
    id.and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
}

/// What is kept of what a tool writes on one of its pipes.
pub trait Sink {
    /// The next bytes the tool wrote.
    fn take(&mut self, bytes: &[u8]);
    /// The pipe has closed.
    fn end(&mut self) {}
}

/// The first `cap` bytes written; the rest is dropped and counted as over.
pub struct Kept {
    bytes: Vec<u8>,
    cap: usize,
    pub over: bool,
}

impl Kept {
    pub fn up_to(cap: usize) -> Self {
        Self {
            bytes: Vec::new(),
            cap,
            over: false,
        }
    }

    /// What was kept, as text (what is not UTF-8 replaced).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// What was kept, handed over.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl Sink for Kept {
    fn take(&mut self, bytes: &[u8]) {
        let room = self.cap.saturating_sub(self.bytes.len());
        if bytes.len() > room {
            self.over = true;
        }
        self.bytes
            .extend_from_slice(bytes.get(..room.min(bytes.len())).unwrap_or_default());
    }
}

/// Bytes cut into lines at each line end (or into records at each NUL); a
/// line longer than `max` bytes is kept to its first `max` (the rest of it
/// dropped).
pub struct Lines {
    line: Vec<u8>,
    max: usize,
    /// What ends a line: `\n` (a `\r` before it is dropped too), or NUL.
    end: u8,
}

impl Lines {
    pub fn of_at_most(max: usize) -> Self {
        Self {
            line: Vec::new(),
            max,
            end: b'\n',
        }
    }

    /// Records ended by NUL (as `git ... -z` writes them), each kept as it
    /// is, to its first `max` bytes.
    pub fn records_of_at_most(max: usize) -> Self {
        Self {
            line: Vec::new(),
            max,
            end: 0,
        }
    }

    /// The line kept so far, as text.
    fn text(&self) -> std::borrow::Cow<'_, str> {
        let text = String::from_utf8_lossy(&self.line);
        if self.end == b'\n' && text.ends_with('\r') {
            std::borrow::Cow::Owned(text.trim_end_matches('\r').to_owned())
        } else {
            text
        }
    }

    /// Feeds `bytes`, handing each line that ends in them to `each`.
    pub fn feed(&mut self, bytes: &[u8], mut each: impl FnMut(&str)) {
        for &byte in bytes {
            if byte == self.end {
                each(&self.text());
                self.line.clear();
            } else if self.line.len() < self.max {
                self.line.push(byte);
            }
        }
    }

    /// Hands the last line, if it had no line end, to `each`.
    pub fn finish(&mut self, mut each: impl FnMut(&str)) {
        if !self.line.is_empty() {
            each(&self.text());
            self.line.clear();
        }
    }
}

/// How a tool ended, and what was kept of what it wrote.
pub struct Ran<O, E> {
    pub status: ExitStatus,
    pub out: O,
    pub err: E,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupState {
    Armed,
    Stopped,
    Released,
}

/// A process group to stop: the one a tool leads, or the one a guard leads
/// for a command started by an MCP session.
pub(super) struct Group {
    /// The command's own process, watched for exiting without reaping.
    leader: Option<Pid>,
    /// The group to signal: the command itself, or its guard leader.
    group: Option<Pid>,
    /// The guard leader, when this group has one.
    guard: Option<Guard>,
    state: GroupState,
}

impl Group {
    pub(super) fn led_by(id: Option<u32>) -> Self {
        let leader = pid_of(id);
        Self {
            leader,
            group: leader,
            guard: None,
            state: GroupState::Armed,
        }
    }

    fn guarded(guard: Guard, id: Option<u32>) -> Self {
        Self {
            leader: pid_of(id),
            group: Some(guard.group()),
            guard: Some(guard),
            state: GroupState::Armed,
        }
    }

    /// Sends `SIGKILL` to every process of the group, once. A group with
    /// no process left is no error.
    ///
    /// Why the id is still the group's: a group's id is its leader's process
    /// id, and the kernel gives that number to no other process while any
    /// process of the group lives, the leader's zombie included. So `stop`
    /// is safe while the leader runs or has exited and is not yet reaped:
    /// that is when [`run`] calls it (it learns of the exit with a `waitid`
    /// that does not reap, then signals, then reaps), and when a run given
    /// up is dropped: `Group` is declared after the child handle, so its
    /// `Drop` stops the group before the child handle drops. Child handles
    /// have `kill_on_drop(false)`, so Tokio never sends its own kill when
    /// they drop; it only waits and reaps them through its orphan reaper.
    /// If `waitid` reports lost ownership, an unguarded group clears its id
    /// and is not signalled; a guarded group's leader is the guard, which
    /// [`Group::wait`] reaps only after `stop` has signalled the group.
    pub(super) fn stop(&mut self) {
        if self.state == GroupState::Armed {
            self.state = GroupState::Stopped;
            if let Some(group) = self.group {
                kill_process_group(group, Signal::KILL).ok();
            }
            if let Some(guard) = &mut self.guard {
                guard.close_lifeline();
            }
        }
    }

    /// Whether sign-in released the browser's group: it must never be
    /// signalled or killed by cleanup.
    pub(super) fn released(&self) -> bool {
        self.state == GroupState::Released
    }

    /// Project commands catch TERM and clean up their own nested groups.
    pub(super) fn interrupt(&self) {
        if self.state == GroupState::Armed
            && let Some(leader) = self.leader
        {
            rustix::process::kill_process(leader, Signal::TERM).ok();
        }
    }

    /// After sign-in the browser belongs to the person who opened it.
    /// Disarm only after waiting for the command itself.
    pub(super) fn release_browser(&mut self) {
        if self.state == GroupState::Armed {
            self.state = GroupState::Released;
        }
    }

    /// The child's ownership is no longer proven: for an unguarded group
    /// the bare leader id is the group id and must not be used as a target.
    /// A guarded group stays owned through its unreaped guard handle.
    pub(super) fn lost_child(&mut self) {
        self.leader = None;
        if self.guard.is_none() {
            self.group = None;
        }
    }

    pub(super) async fn wait(
        &mut self,
        child: &mut tokio::process::Child,
    ) -> io::Result<ExitStatus> {
        // `leader_state` polls with `WNOWAIT`: it returns only once the
        // leader is an unreaped exited child, or once ownership of its bare
        // pid can no longer be proven. `EINTR` and `StillRunning` are
        // retried by it.
        let status = match leader_state(self.leader).await {
            LeaderOutcome::Exited => {
                // The leader is still unreaped, so its group id (the bare
                // leader for an unguarded group, the guard for a guarded
                // one) is safe to signal now, before `child.wait()` reaps
                // it. Child handles have `kill_on_drop(false)`; reaping is
                // explicit here (or Tokio's orphan reaper reaps a handle
                // left by cancellation, without a kill signal).
                self.stop();
                child.wait().await
            }
            LeaderOutcome::Lost => {
                // Never signal an unowned bare leader id as a group. For a
                // guarded group the guard is still unreaped and owns its
                // group, so `stop` safely releases that group instead.
                self.lost_child();
                self.stop();
                child.wait().await
            }
        };
        if let Some(guard) = &mut self.guard {
            guard.reap().await;
        }
        status
    }
}

/// What one check of the child leader with `waitid` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaderCheck {
    /// The leader has exited and is still unreaped (`WNOWAIT`).
    Exited,
    /// The leader has not exited yet.
    StillRunning,
    /// `waitid` was interrupted; check again.
    Retryable,
    /// `waitid` failed other than by interruption (including `ECHILD`): the
    /// kernel no longer proves the bare leader pid is our unreaped child.
    LostOwnership,
}

/// What polling `waitid` settled on: an unreaped exit or lost ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaderOutcome {
    Exited,
    Lost,
}

/// How cleanup waits for a child: only `Ok(Ok(_))` is a successful reap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoundedWait {
    /// `child.wait()` returned `Ok(Ok(status))`; the child is reaped.
    Reaped,
    /// The time limit passed before the child was reaped.
    StillRunning,
    /// `child.wait()` returned `Ok(Err(_))`; the child's wait failed and is
    /// not proven reaped (for example `ECHILD` after lost ownership).
    Lost,
}

/// Waits for `child` within `limit`, distinguishing a successful reap from
/// a timeout and from a failed wait.
pub(crate) async fn wait_bounded(
    child: &mut tokio::process::Child,
    limit: Duration,
) -> BoundedWait {
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(_status)) => BoundedWait::Reaped,
        Ok(Err(_error)) => BoundedWait::Lost,
        Err(_elapsed) => BoundedWait::StillRunning,
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How often a running tool is asked whether it has exited.
const EXIT_POLL: Duration = Duration::from_millis(10);

/// One non-blocking check of the process `leader`: `waitid(WEXITED |
/// WNOWAIT | WNOHANG)` reports an exit without reaping, leaving the leader
/// waitable for tokio's `wait`. An interruption is retried; `ECHILD` or
/// any other failure means the bare pid is not proven ours (`LostOwnership`).
fn check_leader(leader: Option<Pid>) -> LeaderCheck {
    let Some(leader) = leader else {
        return LeaderCheck::LostOwnership;
    };
    match waitid(
        WaitId::Pid(leader),
        WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
    ) {
        Ok(Some(_)) => LeaderCheck::Exited,
        Ok(None) => LeaderCheck::StillRunning,
        Err(rustix::io::Errno::INTR) => LeaderCheck::Retryable,
        Err(_) => LeaderCheck::LostOwnership,
    }
}

/// Waits until the process `leader` has exited, without reaping it, or
/// until its check reports lost ownership. `StillRunning` and `Retryable`
/// are polled again every [`EXIT_POLL`]; this never blocks the thread.
async fn leader_state(leader: Option<Pid>) -> LeaderOutcome {
    crate::wait::forever(EXIT_POLL, move || {
        std::future::ready(match check_leader(leader) {
            LeaderCheck::StillRunning | LeaderCheck::Retryable => None,
            LeaderCheck::Exited => Some(LeaderOutcome::Exited),
            LeaderCheck::LostOwnership => Some(LeaderOutcome::Lost),
        })
    })
    .await
}

/// Runs `<program> <args>` (`program` a path, or a name found on the
/// `PATH`) in `cwd`, with
/// `tmpdir` as its `TMPDIR`, and reads its pipes into `out` and `err`. The
/// error is the one of starting it (`NotFound`: no such program on the
/// `PATH`).
pub async fn run<P: AsRef<OsStr>, O: Sink, E: Sink>(
    program: P,
    cwd: &Path,
    tmpdir: &Path,
    args: &[&OsStr],
    out: O,
    err: E,
) -> io::Result<Ran<O, E>> {
    let mut command = tokio::process::Command::new(program);
    command.args(args).current_dir(cwd).env("TMPDIR", tmpdir);
    run_command(command, out, err).await
}

/// The same lifetime and pipe bounds for commands with a private environment.
pub(super) async fn run_command<O: Sink, E: Sink>(
    mut command: tokio::process::Command,
    out: O,
    err: E,
) -> io::Result<Ran<O, E>> {
    run_input(&mut command, None, out, err).await
}

/// A bounded caller-owned input, drained concurrently with both outputs.
pub(crate) async fn run_input<O: Sink, E: Sink>(
    command: &mut tokio::process::Command,
    input: Option<bytes::Bytes>,
    out: O,
    err: E,
) -> io::Result<Ran<O, E>> {
    use tokio::io::AsyncWriteExt;
    // For an MCP-owned command the guard exists and leads its verified new
    // group before the tool joins it; an ordinary command is its own
    // group's leader.
    let guard = guard_for_command().await?;
    let process_group = guard.as_ref().map_or(0, Guard::group_raw);
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(process_group)
        // `Group` owns stopping the group before this child handle is
        // dropped; do not let tokio signal a bare pid after lost ownership.
        .kill_on_drop(false);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            if let Some(guard) = guard {
                guard.abort().await;
            }
            return Err(error);
        }
    };
    // Declared after the child, so dropped before it: on cancellation the
    // group is stopped first, then the child handle drops with
    // `kill_on_drop(false)` and Tokio's orphan reaper only waits and reaps
    // it. On the normal path `Group::wait` stops the group before reaping.
    let mut group = match guard {
        Some(guard) => Group::guarded(guard, child.id()),
        None => Group::led_by(child.id()),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    let write = async move {
        if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
            pipe.write_all(&bytes).await?;
        }
        io::Result::Ok(())
    };
    let waited = group.wait(&mut child);
    let (status, out, err, written) =
        tokio::join!(waited, drain(stdout, out), drain(stderr, err), write);
    written?;
    Ok(Ran {
        status: status?,
        out,
        err,
    })
}

/// Reads `pipe` to its end into `sink`. A pipe that fails to read is taken
/// as ended.
async fn drain<S: Sink>(pipe: Option<impl AsyncRead + Unpin>, mut sink: S) -> S {
    if let Some(mut pipe) = pipe {
        let mut chunk = vec![0u8; CHUNK_BYTES];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => sink.take(chunk.get(..n).unwrap_or_default()),
            }
        }
    }
    sink.end();
    sink
}
