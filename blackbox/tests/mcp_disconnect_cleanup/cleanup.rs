//! RAII cleanup guards for the test's own processes. Every signal goes only
//! through a verified pidfd; a lost or unverified process is never signalled
//! by number.

use std::path::Path;
use std::process::{Child, ChildStdin, ExitStatus};
use std::time::Duration;

use blackbox::wait;
use rustix::process::{Signal, pidfd_send_signal};

use super::chain::{ProcessChain, SessionGroups, VerifiedProcesses};
use super::process::ProcessHandle;
use super::{CLEANUP_WAIT, POLL, PROCESS_APPEAR_WAIT};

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
                "the MCP session at {mcp_pid} did not show a verified CLI -> node -> child chain (with any guard leader) within {PROCESS_APPEAR_WAIT:?}: {error}"
            )
        });
        let index = self.sessions.len();
        self.sessions.push(verified);
        index
    }

    pub(super) fn session(&self, index: usize) -> &VerifiedProcesses {
        self.sessions.get(index).expect("a verified session")
    }

    pub(super) fn stop_cli(&self, index: usize) {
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

pub(super) struct SpawnedGuard {
    child: Option<Child>,
    pub(super) input: Option<ChildStdin>,
    pub(super) leader: Option<ProcessHandle>,
    pub(super) companion: Option<ProcessHandle>,
}

impl SpawnedGuard {
    pub(super) fn new(child: Child, input: ChildStdin) -> Self {
        Self {
            child: Some(child),
            input: Some(input),
            leader: None,
            companion: None,
        }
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
