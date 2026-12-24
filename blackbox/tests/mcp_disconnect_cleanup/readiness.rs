//! Direct pidfd exit-readiness of the test's verified processes.
//!
//! Every process was already verified and has a pidfd opened at its start
//! identity. `poll(2)` watches the MCP session's verified pidfd under one
//! total deadline (interruptions retry with the remaining time); once it
//! reports that pidfd readable, every already-verified owned pidfd is
//! polled together with a zero timeout and each must report `POLLIN`, with
//! no error flags. There is no fixed sleep, output/log wait or `/proc` scan.
//! A process that has exited (or is a zombie awaiting its parent) is
//! readable on its pidfd; one still running is pending.
//!
//! On Linux the pidfd poll interface is available from Linux 5.3 together
//! with `pidfd_open`; the rest of this test file already requires it. There
//! is no silent skip: failure to poll or a rejected readiness event fails
//! the test with the exact label, pid and error.

use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;

use super::process::ProcessHandle;

/// Waits until the MCP session's verified pidfd becomes exit-ready, then
/// probes the exit-readiness of every owned process's verified pidfd with
/// one zero-timeout poll, and returns the labels and pids that are not yet
/// exit-ready.
pub(super) fn wait_for_mcp_exit_and_probe_owned(
    mcp: &ProcessHandle,
    owned: &[(&'static str, &ProcessHandle)],
    limit: Duration,
) -> Result<Vec<String>, String> {
    let deadline = Instant::now()
        .checked_add(limit)
        .ok_or_else(|| format!("the MCP exit-readiness deadline {limit:?} overflows"))?;
    wait_for_mcp_ready(mcp, deadline, limit)?;
    probe_owned(owned, deadline, limit)
}

fn wait_for_mcp_ready(
    mcp: &ProcessHandle,
    deadline: Instant,
    limit: Duration,
) -> Result<(), String> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = Timespec::try_from(remaining).map_err(|error| {
            format!(
                "cannot wait {:?} for the MCP pid {} to be exit-ready: {error}",
                remaining, mcp.id.pid
            )
        })?;
        let mut fds = [PollFd::new(&mcp.pidfd, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(_) => {
                let revents = fds[0].revents();
                reject_readiness_error("MCP", mcp.id.pid, revents)?;
                if revents.contains(PollFlags::IN) {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "the MCP session pid {} did not become exit-ready on its pidfd within {limit:?} (last events {revents:?})",
                        mcp.id.pid
                    ));
                }
            }
            Err(Errno::INTR) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "the MCP session pid {} did not become exit-ready on its pidfd within {limit:?} (poll was interrupted through the deadline)",
                        mcp.id.pid
                    ));
                }
            }
            Err(error) => {
                return Err(format!(
                    "cannot poll the MCP pid {} for exit readiness: {error}",
                    mcp.id.pid
                ));
            }
        }
    }
}

fn probe_owned(
    owned: &[(&'static str, &ProcessHandle)],
    deadline: Instant,
    limit: Duration,
) -> Result<Vec<String>, String> {
    let mut fds: Vec<PollFd<'_>> = owned
        .iter()
        .map(|&(_, handle)| PollFd::new(&handle.pidfd, PollFlags::IN))
        .collect();
    let zero = Timespec::default();
    loop {
        match poll(&mut fds, Some(&zero)) {
            Ok(_) => break,
            Err(Errno::INTR) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "polling owned pidfds for exit readiness was interrupted through the {limit:?} deadline"
                    ));
                }
                for fd in &mut fds {
                    fd.clear_revents();
                }
            }
            Err(error) => {
                return Err(format!(
                    "cannot probe owned pidfds for exit readiness: {error}"
                ));
            }
        }
    }
    let mut not_ready = Vec::new();
    for ((label, handle), fd) in owned.iter().zip(fds.iter()) {
        let revents = fd.revents();
        reject_readiness_error(label, handle.id.pid, revents)?;
        if !revents.contains(PollFlags::IN) {
            not_ready.push(format!("{label} pid {}", handle.id.pid));
        }
    }
    Ok(not_ready)
}

fn reject_readiness_error(label: &str, pid: u32, revents: PollFlags) -> Result<(), String> {
    let rejected = PollFlags::NVAL | PollFlags::ERR | PollFlags::HUP;
    if revents.intersects(rejected) {
        return Err(format!(
            "{label} pid {pid} pidfd readiness reported an error event: {revents:?}"
        ));
    }
    Ok(())
}
