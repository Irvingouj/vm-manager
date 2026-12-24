//! RAII cleanup guards for the test's own processes. Every signal goes only
//! through a verified pidfd; a lost or unverified process is never signalled
//! by number.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::{Child, ChildStdin, ExitStatus};
use std::time::Duration;

use blackbox::wait;
use rustix::process::{Signal, pidfd_send_signal};

use super::chain::{ProcessChain, SessionGroups, VerifiedProcesses};
use super::process::ProcessHandle;
use super::{CLEANUP_WAIT, CLI_STOP_WAIT, POLL, PROCESS_APPEAR_WAIT};

pub(super) struct KillGuard {
    sessions: Vec<VerifiedProcesses>,
}

impl KillGuard {
    pub(super) fn new() -> Self {
        Self {
            sessions: Vec::new(),
        }
    }

    pub(super) fn verify_session(
        &mut self,
        mcp_pid: u32,
        records: &Path,
        shell: &Path,
        sleep: &Path,
        other: Option<SessionGroups>,
    ) -> usize {
        let verified = wait::within(PROCESS_APPEAR_WAIT, POLL, || {
            ProcessChain::verify(mcp_pid, records, shell, sleep, other)
        })
        .unwrap_or_else(|error| {
            panic!(
                "the MCP session at {mcp_pid} did not show a verified (optional) supervisor -> CLI -> node -> child chain (with any guard leader) within {PROCESS_APPEAR_WAIT:?}: {error}"
            )
        });
        let index = self.sessions.len();
        self.sessions.push(verified);
        index
    }

    pub(super) fn session(&self, index: usize) -> &VerifiedProcesses {
        self.sessions.get(index).expect("a verified session")
    }
}

/// Stops the real verified CLI through its pidfd and waits bounded for the
/// kernel to show it stopped. `what` names the check; `context` carries any
/// caller diagnostics appended to failures.
pub(super) fn stop_cli_and_wait_stopped(cli: &ProcessHandle, what: &str, context: &str) {
    let context = if context.is_empty() {
        String::new()
    } else {
        format!("; {context}")
    };
    pidfd_send_signal(&cli.pidfd, Signal::STOP).unwrap_or_else(|error| {
        panic!(
            "cannot stop the verified CLI child {} with SIGSTOP via its pidfd: {error}{context}",
            cli.id.pid
        )
    });
    wait::within(CLI_STOP_WAIT, POLL, || {
        cli.stopped().then_some(()).ok_or(())
    })
    .unwrap_or_else(|()| {
        panic!(
            "the verified CLI child {} did not show stopped within {CLI_STOP_WAIT:?} ({what}){context}",
            cli.id.pid
        )
    });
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
            if let Some(supervisor) = &session.supervisor {
                let _sent = pidfd_send_signal(&supervisor.pidfd, Signal::KILL);
            }
            if let Some(leader) = &session.guard_leader {
                let _sent = pidfd_send_signal(&leader.pidfd, Signal::KILL);
            }
        }
    }
}

pub(super) struct SpawnedGuard {
    child: Option<Child>,
    pub(super) input: Option<ChildStdin>,
    /// The test's end of the wrapper's release gate. Kept open until the
    /// wrapper has been released or the guard is dropped, so the wrapper's
    /// initial read-open of the FIFO cannot block and a cancel/drop can
    /// always deliver a line (or EOF) to a wrapper still waiting.
    gate: Option<File>,
    pub(super) leader: Option<ProcessHandle>,
    pub(super) companion: Option<ProcessHandle>,
}

impl SpawnedGuard {
    pub(super) fn new(mut child: Child, gate: File) -> Self {
        let input = child.stdin.take();
        Self {
            child: Some(child),
            input,
            gate: Some(gate),
            leader: None,
            companion: None,
        }
    }

    /// Releases the wrapper to `exec` the hidden guard, with one line it
    /// requires, and closes the test's gate end. The wrapper has already
    /// opened its own read end before publishing the companion pid, so
    /// closing this end cannot discard the buffered line. Its stdin lifeline
    /// is a separate pipe and stays as it is.
    pub(super) fn release_gate(&mut self) -> Result<(), String> {
        let mut gate = self
            .gate
            .take()
            .ok_or_else(|| "the release gate was already used or closed".to_owned())?;
        gate.write_all(b"go\n")
            .map_err(|error| format!("cannot release the guard wrapper: {error}"))?;
        Ok(())
    }

    pub(super) fn wait_exit(&mut self, limit: Duration) -> Result<ExitStatus, String> {
        let status = {
            let child = self
                .child
                .as_mut()
                .ok_or_else(|| "the process guard was already reaped".to_owned())?;
            wait::within(limit, POLL, || {
                child
                    .try_wait()
                    .map_err(|error| format!("cannot wait for the process guard: {error}"))?
                    .ok_or_else(|| "the process guard is still running".to_owned())
            })
        };
        match status {
            Ok(status) => {
                self.child = None;
                Ok(status)
            }
            Err(error) => Err(error),
        }
    }
}

impl Drop for SpawnedGuard {
    fn drop(&mut self) {
        drop(self.input.take());
        // If the wrapper has not been released, give its gate a line that is
        // not the release word. The gate stays open while reaping: the
        // wrapper opens its gate fd before publishing the companion pid, so
        // while this end is an O_RDWR holder it cannot block on the FIFO and
        // reads either this line or EOF.
        if self.leader.is_none()
            && let Some(gate) = self.gate.as_mut()
        {
            let _written = gate.write_all(b"cancel\n");
            let _flushed = gate.flush();
        }
        if let Some(handle) = &self.leader {
            let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
        }
        if let Some(handle) = &self.companion {
            let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
        }
        if let Some(child) = self.child.as_mut() {
            let _reaped = wait::within(CLEANUP_WAIT, POLL, || {
                child.try_wait().ok().flatten().ok_or(())
            });
        }
        drop(self.gate.take());
        if let Some(companion) = &self.companion {
            let _gone = wait::within(CLEANUP_WAIT, POLL, || {
                (!companion.running()).then_some(()).ok_or(())
            });
        }
    }
}

pub(super) struct DevCleanupGuard {
    handles: Vec<(&'static str, ProcessHandle)>,
}

impl DevCleanupGuard {
    pub(super) fn new() -> Self {
        Self {
            handles: Vec::new(),
        }
    }

    pub(super) fn keep(&mut self, label: &'static str, handle: ProcessHandle) -> usize {
        let index = self.handles.len();
        self.handles.push((label, handle));
        index
    }

    pub(super) fn handle(&self, index: usize) -> &ProcessHandle {
        &self
            .handles
            .get(index)
            .expect("a verified process handle")
            .1
    }

    /// Every verified process guard kept by this cleanup owner, with its
    /// label, for direct readiness checks.
    pub(super) fn kept(&self) -> Vec<(&'static str, &ProcessHandle)> {
        self.handles
            .iter()
            .map(|(label, handle)| (*label, handle))
            .collect()
    }

    pub(super) fn all_gone(&self) -> bool {
        self.handles.iter().all(|(_, handle)| !handle.running())
    }

    pub(super) fn state_summary(&self) -> String {
        self.handles
            .iter()
            .map(|(label, handle)| {
                let state = if handle.running() { "running" } else { "gone" };
                format!(
                    "{label} pid {} (started {}, {state})",
                    handle.id.pid, handle.id.started
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

impl Drop for DevCleanupGuard {
    fn drop(&mut self) {
        for (_, handle) in &self.handles {
            let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
        }
        let _gone = wait::within(CLEANUP_WAIT, POLL, || {
            self.all_gone().then_some(()).ok_or(())
        });
    }
}
