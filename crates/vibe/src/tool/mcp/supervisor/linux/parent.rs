//! MCP parent-side owner of one supervisor process: spawns the hidden
//! supervisor with its private control pair, retains all cancellation/reentry
//! state (single deadline, at-most-one stop byte, partial terminal record,
//! child and force-reap state), and validates the terminal record together
//! with the supervisor's exit status.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::process::ExitStatus;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use super::super::record::{
    CleanupCompletion, CliCompletion, RecordBuffer, RecordProgress, STOP_BYTE, TerminalRecord,
};
use super::super::{CleanupFailure, within};
use super::{
    CLEANUP_WAIT, FINISH_WAIT, FORCE_REAP_WAIT, REPORT_MARGIN, SUPERVISOR_ARGUMENT,
    SUPERVISOR_GRACE_ARGUMENT,
};

/// The completion bound for one stop request: the CLI's grace, the
/// supervisor's cleanup bound, and `REPORT_MARGIN` for its terminal record and
/// exit. This parent deadline is authoritative: at this bound it may force-stop
/// the supervisor without extending its wait, while the child's bounded
/// terminal send is only a standalone backstop.
pub(crate) fn stop_limit(grace: Duration) -> Duration {
    grace + CLEANUP_WAIT + REPORT_MARGIN
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopRequest {
    NotSent,
    Sent,
    Failed,
}

impl StopRequest {
    /// Records the outcome of the one control write. A zero/partial write or
    /// an error other than `Interrupted` marks the request failed without
    /// resending; an incomplete record cannot survive a failed write, while an
    /// already complete record is kept for reading. `Interrupted` leaves the
    /// request unsent so the next iteration can try the one byte again.
    fn accept_write(&mut self, record: &mut RecordBuffer, result: io::Result<usize>) {
        match result {
            Ok(1) => *self = Self::Sent,
            Ok(_) => {
                *self = Self::Failed;
                record.fail_incomplete();
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => *self = Self::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Deadline {
    Unset,
    Waiting(tokio::time::Instant),
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SupervisorExit {
    Code(i32),
    Signal(i32),
    Unknown,
}

fn supervisor_exit(status: ExitStatus) -> SupervisorExit {
    use std::os::unix::process::ExitStatusExt;
    if let Some(code) = status.code() {
        SupervisorExit::Code(code)
    } else if let Some(signal) = status.signal() {
        SupervisorExit::Signal(signal)
    } else {
        SupervisorExit::Unknown
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildState {
    Owned,
    Exited(SupervisorExit),
    Lost,
    Unreaped,
}

enum StopMode {
    Stop,
    Finish,
}

/// One MCP-owned supervisor process and its private control connection.
/// Everything that must survive cancellation lives in these fields.
pub(crate) struct Supervised {
    child: tokio::process::Child,
    reader: tokio::net::unix::OwnedReadHalf,
    writer: tokio::net::unix::OwnedWriteHalf,
    stop: StopRequest,
    record: RecordBuffer,
    child_state: ChildState,
    deadline: Deadline,
    force_deadline: Option<tokio::time::Instant>,
}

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
            record: RecordBuffer::new(),
            child_state: ChildState::Owned,
            deadline: Deadline::Unset,
            force_deadline: None,
        })
    }

    pub(crate) fn stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.stdout.take()
    }

    /// Waits for the terminal record and reaping after output closed, within
    /// the parent's authoritative `FINISH_WAIT` deadline.
    pub(crate) async fn finish(&mut self) -> Result<TerminalRecord, CleanupFailure> {
        self.drive(StopMode::Finish, FINISH_WAIT).await
    }

    /// Sends the one stop request if needed, then waits for the terminal
    /// record, cleanup confirmation and reaping within one persistent parent
    /// deadline. This deadline remains authoritative and may force-stop the
    /// supervisor without extending its wait for the child-side send backstop.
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
            if let RecordProgress::Complete(record) = self.record.progress()
                && let ChildState::Exited(exit) = self.child_state
            {
                if terminal_consistent(record, exit) {
                    return record_result(record);
                }
                return Err(CleanupFailure::with_status(Some(record.cli)));
            }
            if matches!(self.record.progress(), RecordProgress::Failed)
                || matches!(self.child_state, ChildState::Lost | ChildState::Unreaped)
            {
                let status = self.record.status();
                self.force_stop_supervisor().await;
                return Err(CleanupFailure::with_status(status));
            }
            let deadline = match self.deadline {
                Deadline::Waiting(deadline) => deadline,
                Deadline::Expired => {
                    let status = self.record.status();
                    self.force_stop_supervisor().await;
                    return Err(CleanupFailure::with_status(status));
                }
                Deadline::Unset => return Err(CleanupFailure::with_status(None)),
            };
            let reserve_stop = matches!(mode, StopMode::Stop) && self.stop == StopRequest::NotSent;
            let read_record = self.record.needs_read();
            let child_owned = self.child_state == ChildState::Owned;
            let mut deadline_fired = false;
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => {
                    self.deadline = Deadline::Expired;
                    deadline_fired = true;
                }
                () = self.record.read_step(&mut self.reader), if read_record => {}
                result = self.writer.write(&[STOP_BYTE]), if reserve_stop => {
                    StopRequest::accept_write(&mut self.stop, &mut self.record, result);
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
                let status = self.record.status();
                self.force_stop_supervisor().await;
                return Err(CleanupFailure::with_status(status));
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
fn terminal_consistent(record: TerminalRecord, exit: SupervisorExit) -> bool {
    let SupervisorExit::Code(code) = exit else {
        return false;
    };
    code == i32::from(record.expected_exit().code())
}

fn record_result(record: TerminalRecord) -> Result<TerminalRecord, CleanupFailure> {
    if record.cleanup == CleanupCompletion::Failed
        || matches!(record.cli, CliCompletion::StatusLost)
    {
        Err(CleanupFailure::with_status(Some(record.cli)))
    } else {
        Ok(record)
    }
}
