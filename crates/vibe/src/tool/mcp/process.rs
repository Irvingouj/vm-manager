//! The session owns both child handles outside the cancellable RPC future.

use std::io;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

use super::super::child::{GUARD_CHILDREN_ARGUMENT, Group};
#[cfg(target_os = "linux")]
use super::supervisor::{self, CleanupCompletion, CleanupFailure, CliCompletion};
use super::wire::Output;
use crate::open;
use crate::task::OwnedTask;

const MAX_OUTPUT: u64 = 64 * 1024 * 1024;
// Allow the full one-hour project timeout plus sending and cleanup.
const CALL_LIMIT: Duration = Duration::from_secs(75 * 60);
const START_FAILED: &str =
    "Could not start the command. Check argument sizes and the installation.";
const CLEANUP_UNCONFIRMED: &str =
    "The command's process cleanup could not be confirmed. Check its outcome before retrying.";
const DIRECT_FORCE_WAIT: Duration = Duration::from_secs(2);

#[derive(PartialEq, Eq)]
pub(super) enum Mode {
    Dev,
    Local,
    SignIn,
    Once,
}

#[derive(Default)]
pub(super) struct Work {
    foreground: Option<Running>,
    dev: Option<Running>,
}

impl Work {
    pub(super) async fn run<'a>(
        &mut self,
        argv: impl Iterator<Item = &'a str>,
        mode: Mode,
    ) -> Output {
        if mode == Mode::Dev && self.dev.is_some() {
            return Output::usage(
                "A local run already belongs to this session. Disconnect to end it.",
            );
        }
        let Ok(child) = Running::start(argv, mode) else {
            return Output::failure(START_FAILED);
        };
        let child = self.foreground.insert(child);
        match timeout(CALL_LIMIT, child.output()).await {
            Ok(Ok(Outcome::Listening(event))) => {
                self.dev = self.foreground.take();
                event
            }
            Ok(Ok(Outcome::Finished(output))) => {
                self.foreground = None;
                output
            }
            error => {
                let stopped = stop(&mut self.foreground).await;
                match error {
                    #[cfg(target_os = "linux")]
                    Ok(Err(Failure::Cleanup { status })) => {
                        return Output::failure(&cleanup_failed_message(status));
                    }
                    #[cfg(target_os = "linux")]
                    Ok(Err(Failure::Start)) => return Output::failure(START_FAILED),
                    _ => {}
                }
                #[cfg(target_os = "linux")]
                if let Err(failure) = stopped {
                    return Output::failure(&cleanup_failed_message(failure.status));
                }
                #[cfg(not(target_os = "linux"))]
                if stopped.is_err() {
                    return Output::failure(CLEANUP_UNCONFIRMED);
                }
                match error {
                    Err(_) => {
                        Output::failure("Command timed out. Check its outcome before retrying.")
                    }
                    Ok(Err(Failure::Overflow)) => {
                        Output::failure("Command output exceeded 64 MiB. Request less data.")
                    }
                    _ => Output::failure(
                        "Command produced no usable JSON. Check the arguments and the outcome before retrying.",
                    ),
                }
            }
        }
    }

    /// Stops both owned commands. False means some cleanup could not be
    /// confirmed, so an EOF session exits nonzero.
    pub(super) async fn shutdown(&mut self) -> bool {
        let (foreground, dev) = tokio::join!(stop(&mut self.foreground), stop(&mut self.dev));
        foreground.is_ok() && dev.is_ok()
    }
}

fn grace_of(mode: &Mode) -> Duration {
    match mode {
        // The private Postgres can take three 15 s stages to stop.
        Mode::Dev | Mode::Local => Duration::from_secs(50),
        Mode::SignIn | Mode::Once => Duration::from_secs(10),
    }
}

#[cfg(target_os = "linux")]
fn cleanup_failed_message(status: Option<CliCompletion>) -> String {
    match status {
        Some(CliCompletion::Exited { code }) => format!(
            "The command ended with exit code {code}, but its process cleanup could not be confirmed. Check its outcome before retrying."
        ),
        Some(CliCompletion::Signaled { signal }) => format!(
            "The command ended by signal {signal}, but its process cleanup could not be confirmed. Check its outcome before retrying."
        ),
        Some(CliCompletion::StartFailed | CliCompletion::StatusLost) | None => {
            CLEANUP_UNCONFIRMED.to_owned()
        }
    }
}

fn within(limit: Duration) -> tokio::time::Instant {
    tokio::time::Instant::now() + limit
}

#[cfg(target_os = "linux")]
fn direct_failure() -> CleanupFailure {
    CleanupFailure { status: None }
}

#[cfg(not(target_os = "linux"))]
fn direct_failure() {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectStop {
    NotStarted,
    Grace(tokio::time::Instant),
    Forced(tokio::time::Instant),
    Failed,
}

struct Direct {
    group: Group,
    child: Child,
    stop: DirectStop,
}

/// Stops a direct CLI child (sign-in, or the non-Linux fallback). A released
/// browser's group is never signalled. On grace expiry the owned group is
/// stopped explicitly and the child is bounded-reaped; an unconfirmed wait
/// or forced reap is an explicit failure.
async fn stop_direct(direct: &mut Direct, grace: Duration) -> StopOutcome {
    if direct.group.released() {
        return match direct.child.try_wait() {
            Ok(Some(_status)) => Ok(()),
            _ => {
                direct.stop = DirectStop::Failed;
                Err(direct_failure())
            }
        };
    }
    loop {
        match direct.stop {
            DirectStop::NotStarted => {
                direct.group.interrupt();
                direct.stop = DirectStop::Grace(within(grace));
            }
            DirectStop::Grace(deadline) => {
                match tokio::time::timeout_at(deadline, direct.group.wait(&mut direct.child)).await
                {
                    Ok(Ok(_status)) => return Ok(()),
                    Ok(Err(_error)) => {
                        direct.stop = DirectStop::Failed;
                        return Err(direct_failure());
                    }
                    Err(_) => {
                        if direct.group.released() {
                            direct.stop = DirectStop::Failed;
                            return Err(direct_failure());
                        }
                        direct.group.stop();
                        direct.stop = DirectStop::Forced(within(DIRECT_FORCE_WAIT));
                    }
                }
            }
            DirectStop::Forced(deadline) => {
                if direct.group.released() {
                    direct.stop = DirectStop::Failed;
                    return Err(direct_failure());
                }
                match tokio::time::timeout_at(deadline, direct.child.wait()).await {
                    Ok(Ok(_status)) => {
                        #[cfg(target_os = "linux")]
                        {
                            return Ok(());
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            // No subreaper on this platform: killing the
                            // direct group and reaping the CLI cannot prove
                            // detached descendants ended, so do not report
                            // confirmed completion from a forced timeout.
                            return Err(direct_failure());
                        }
                    }
                    Ok(Err(_)) | Err(_) => {
                        direct.stop = DirectStop::Failed;
                        return Err(direct_failure());
                    }
                }
            }
            DirectStop::Failed => return Err(direct_failure()),
        }
    }
}

#[cfg(target_os = "linux")]
type StopOutcome = Result<(), CleanupFailure>;
#[cfg(not(target_os = "linux"))]
type StopOutcome = Result<(), ()>;

// Keep the handle in its slot throughout: EOF may also interrupt a stop, and
// the supervised state (deadline, stop request, partial record, reaping) must
// survive for the retry.
async fn stop(slot: &mut Option<Running>) -> StopOutcome {
    let Some(running) = slot.as_mut() else {
        return Ok(());
    };
    let outcome = match &mut running.execution {
        Execution::Direct(direct) => stop_direct(direct, grace_of(&running.mode)).await,
        #[cfg(target_os = "linux")]
        Execution::Supervised(supervised) => {
            let limit = supervisor::stop_limit(grace_of(&running.mode));
            supervised.stop(limit).await
        }
    };
    *slot = None;
    outcome
}

enum Execution {
    Direct(Direct),
    #[cfg(target_os = "linux")]
    Supervised(supervisor::Supervised),
}

impl Execution {
    fn stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        match self {
            Self::Direct(direct) => direct.child.stdout.take(),
            #[cfg(target_os = "linux")]
            Self::Supervised(supervised) => supervised.stdout(),
        }
    }
}

struct Running {
    mode: Mode,
    execution: Execution,
    drain: Option<OwnedTask>,
}

enum Outcome {
    Listening(Output),
    Finished(Output),
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("output exceeded the limit")]
    Overflow,
    #[error("missing or invalid command output")]
    Invalid,
    #[cfg(target_os = "linux")]
    #[error("command could not be started")]
    Start,
    #[cfg(target_os = "linux")]
    #[error("command cleanup could not be confirmed")]
    Cleanup { status: Option<CliCompletion> },
    #[error("could not run command")]
    Io(#[from] io::Error),
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Started {
    Listening,
}

impl Running {
    fn start<'a>(argv: impl Iterator<Item = &'a str>, mode: Mode) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        if mode != Mode::SignIn {
            let supervised = supervisor::Supervised::spawn(argv, grace_of(&mode))?;
            return Ok(Self {
                mode,
                execution: Execution::Supervised(supervised),
                drain: None,
            });
        }
        let child = Command::new(std::env::current_exe()?)
            .arg(GUARD_CHILDREN_ARGUMENT)
            .args(argv)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0)
            // `Group` owns stopping the CLI's group before this handle is
            // dropped; never signal a bare pid after lost ownership.
            .kill_on_drop(false)
            .spawn()?;
        Ok(Self {
            mode,
            execution: Execution::Direct(Direct {
                group: Group::led_by(child.id()),
                child,
                stop: DirectStop::NotStarted,
            }),
            drain: None,
        })
    }

    async fn output(&mut self) -> Result<Outcome, Failure> {
        let pipe = self.execution.stdout().ok_or(Failure::Invalid)?;
        let mut reader = BufReader::new(pipe);
        let mut bytes = Vec::new();
        let mut limited = (&mut reader).take(MAX_OUTPUT + 1);
        if self.mode == Mode::Dev {
            limited.read_until(b'\n', &mut bytes).await?;
        } else {
            limited.read_to_end(&mut bytes).await?;
        }
        if limited.limit() == 0 {
            return Err(Failure::Overflow);
        }
        let text = String::from_utf8(bytes).map_err(|_| Failure::Invalid)?;
        if self.mode == Mode::Dev && open::read_str::<Started>(&text).is_ok() {
            // Later rebuild and request events must never fill the pipe.
            self.drain = Some(OwnedTask::spawn(async move {
                let _discarded = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
            }));
            return Ok(Outcome::Listening(Output::command(text, 0)));
        }
        let code = match &mut self.execution {
            Execution::Direct(direct) => {
                let Direct { group, child, .. } = direct;
                let status = if self.mode == Mode::SignIn {
                    match child.wait().await {
                        Ok(status) => {
                            group.release_browser();
                            status
                        }
                        Err(error) => {
                            // Wait failed: ownership of the bare leader id is
                            // not proven, so do not signal its old group on drop.
                            group.lost_child();
                            return Err(error.into());
                        }
                    }
                } else {
                    group.wait(child).await?
                };
                status.code().ok_or(Failure::Invalid)?
            }
            #[cfg(target_os = "linux")]
            Execution::Supervised(supervised) => match supervised.finish().await {
                Ok(record) => {
                    if record.cleanup == CleanupCompletion::Failed {
                        return Err(Failure::Cleanup {
                            status: Some(record.cli),
                        });
                    }
                    match record.cli {
                        CliCompletion::Exited { code } => code,
                        CliCompletion::StartFailed => return Err(Failure::Start),
                        CliCompletion::Signaled { .. } | CliCompletion::StatusLost => {
                            return Err(Failure::Invalid);
                        }
                    }
                }
                Err(failure) => {
                    return Err(Failure::Cleanup {
                        status: failure.status,
                    });
                }
            },
        };
        if code == 2 {
            return Ok(Outcome::Finished(Output::usage(
                "Check the arguments in the tool description.",
            )));
        }
        // Validate the CLI object without building a second copy of a large
        // result. Forward it intact, including details from a newer server.
        open::read_str::<super::wire::Empty>(&text).map_err(|_| Failure::Invalid)?;
        Ok(Outcome::Finished(Output::command(text, code)))
    }
}
