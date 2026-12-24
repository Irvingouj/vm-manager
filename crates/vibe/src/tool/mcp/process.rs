//! The session owns both child handles outside the cancellable RPC future.

use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

use super::super::child::{GUARD_CHILDREN_ARGUMENT, Group};
use super::wire::Output;
use crate::open;
use crate::task::OwnedTask;

const MAX_OUTPUT: u64 = 64 * 1024 * 1024;
// Allow the full one-hour project timeout plus sending and cleanup.
const CALL_LIMIT: Duration = Duration::from_secs(75 * 60);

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
            return Output::failure(
                "Could not start the command. Check argument sizes and the installation.",
            );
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
                stop(&mut self.foreground).await;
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

    pub(super) async fn shutdown(&mut self) {
        tokio::join!(stop(&mut self.foreground), stop(&mut self.dev));
    }
}

// Keep the handle in its slot throughout: EOF may also interrupt a stop.
async fn stop(slot: &mut Option<Running>) {
    if let Some(running) = slot {
        running.group.interrupt();
        // The private Postgres can take three 15 s stages to stop.
        let grace = match running.mode {
            Mode::Dev | Mode::Local => Duration::from_secs(50),
            Mode::SignIn | Mode::Once => Duration::from_secs(10),
        };
        let _stopped = timeout(grace, running.group.wait(&mut running.child)).await;
        // Group drops before the child and escalates to KILL on timeout.
        *slot = None;
    }
}

struct Running {
    mode: Mode,
    group: Group,
    child: Child,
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
    #[error("could not run command")]
    Io(#[from] std::io::Error),
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Started {
    Listening,
}

impl Running {
    fn start<'a>(argv: impl Iterator<Item = &'a str>, mode: Mode) -> std::io::Result<Self> {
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
            group: Group::led_by(child.id()),
            child,
            drain: None,
        })
    }

    async fn output(&mut self) -> Result<Outcome, Failure> {
        let pipe = self.child.stdout.take().ok_or(Failure::Invalid)?;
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
        let status = if self.mode == Mode::SignIn {
            match self.child.wait().await {
                Ok(status) => {
                    self.group.release_browser();
                    status
                }
                Err(error) => {
                    // Wait failed: ownership of the bare leader id is not
                    // proven, so do not signal its old group on drop.
                    self.group.lost_child();
                    return Err(error.into());
                }
            }
        } else {
            self.group.wait(&mut self.child).await?
        };
        let code = status.code().ok_or(Failure::Invalid)?;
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
