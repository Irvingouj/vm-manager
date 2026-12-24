//! Direct pidfd exit-readiness of the test's verified processes.
//!
//! Every process was already verified and has a pidfd opened at its start
//! identity. The MCP session's pidfd is watched through Tokio's epoll
//! reactor; at the first turn in which it reports that pidfd readable, every
//! other pidfd registered in the same reactor is probed synchronously with a
//! no-wait readiness poll (no fixed sleep and no `/proc` scan). A process
//! that has exited (or is a zombie awaiting its parent) is readable on its
//! pidfd; one still running is pending.
//!
//! On Linux the pidfd poll interface is available from Linux 5.3 together
//! with `pidfd_open`; the rest of this test file already requires it. There
//! is no silent skip: failure to open, register or probe a pidfd fails the
//! test with the exact error.

use std::os::fd::OwnedFd;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

use super::process::ProcessHandle;

/// Waits until the MCP session's verified pidfd becomes exit-ready, then
/// probes the exit-readiness of every owned process's verified pidfd without
/// waiting, and returns the labels and pids that are not yet exit-ready.
pub(super) fn wait_for_mcp_exit_and_probe_owned(
    mcp: &ProcessHandle,
    owned: &[(&'static str, &ProcessHandle)],
    limit: Duration,
) -> Result<Vec<String>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the pidfd readiness runtime: {error}"))?;
    runtime.block_on(async {
        let mcp_fd = readiness_fd(mcp, "MCP")?;
        let mut owned_fds = Vec::with_capacity(owned.len());
        for &(label, handle) in owned {
            owned_fds.push((label, handle.id.pid, readiness_fd(handle, label)?));
        }
        match tokio::time::timeout(limit, mcp_fd.ready(Interest::READABLE)).await {
            Ok(Ok(_ready)) => {}
            Ok(Err(error)) => {
                return Err(format!(
                    "cannot wait on the MCP pidfd for readiness: {error}"
                ));
            }
            Err(_) => {
                return Err(format!(
                    "the MCP session did not become exit-ready on its pidfd within {limit:?}"
                ));
            }
        }
        // All pidfds were registered with the same reactor. Its readiness
        // turn dispatches every event in that epoll batch before this task
        // resumes, so each other AsyncFd already holds its readiness state;
        // this poll is the zero-wait probe of the state at the MCP exit
        // observation. Readiness is never cleared, so an earlier-exited
        // process is still ready here.
        let mut context = Context::from_waker(Waker::noop());
        let mut not_ready = Vec::new();
        for (label, pid, fd) in &owned_fds {
            match fd.poll_read_ready(&mut context) {
                Poll::Ready(Ok(_ready)) => {}
                Poll::Ready(Err(error)) => {
                    return Err(format!(
                        "cannot probe the {label} pid {pid} pidfd readiness: {error}"
                    ));
                }
                Poll::Pending => not_ready.push(format!("{label} pid {pid}")),
            }
        }
        Ok(not_ready)
    })
}

#[expect(
    deprecated,
    reason = "Tokio 1.54's safe AsyncFd registration constructors are deprecated in favor of unsafe ones; the duplicate pidfd is owned by the AsyncFd and never closed or replaced before it drops"
)]
fn readiness_fd(handle: &ProcessHandle, label: &str) -> Result<AsyncFd<OwnedFd>, String> {
    let fd = handle
        .pidfd
        .try_clone()
        .map_err(|error| format!("cannot duplicate the {label} pidfd: {error}"))?;
    AsyncFd::try_with_interest(fd, Interest::READABLE).map_err(|error| {
        format!("cannot register the {label} pidfd for exit-readiness on this kernel: {error}")
    })
}
