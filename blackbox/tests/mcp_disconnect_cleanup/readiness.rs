//! Direct pidfd exit-readiness of the test's verified processes.
//!
//! Every process was already verified and has a pidfd opened at its start
//! identity. `poll(2)` watches the MCP session's verified pidfd under one
//! total deadline (interruptions retry with the remaining time); once it
//! reports that pidfd readable, every already-verified owned pidfd is polled
//! together with a zero timeout and each must report `POLLIN`, with no error
//! flags. On Linux a pidfd reports `POLLIN` while the exited process is
//! unreaped and `POLLIN | POLLHUP` once its parent has successfully waited and
//! reaped it; both mean exit-ready. A lone `POLLHUP` (without `POLLIN`),
//! `POLLERR`, `POLLNVAL` or unexpected flags is an error, not readiness.
//! There is no fixed sleep, output/log wait or `/proc` scan.
//!
//! The owned `PollFd` list is constructed before waiting on the MCP pidfd,
//! so no allocation or list construction happens between observing MCP
//! readiness and the zero-timeout owned poll. On Linux the pidfd poll
//! interface is available from Linux 5.3 together with `pidfd_open`; the rest
//! of this test file already requires it. There is no silent skip: failure to
//! poll or a rejected event fails the test with the exact label, pid and
//! error/revents.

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
    // Build the owned poll list and zero timeout before observing the MCP
    // pidfd; the zero-timeout poll that follows must do no allocation or
    // list construction between the MCP observation and the owned poll.
    let mut owned_fds: Vec<PollFd<'_>> = Vec::with_capacity(owned.len());
    for &(_, handle) in owned {
        owned_fds.push(PollFd::new(&handle.pidfd, PollFlags::IN));
    }
    let zero = Timespec::default();
    wait_for_mcp_ready(mcp, deadline, limit)?;
    probe_owned(owned, &mut owned_fds, &zero, deadline, limit)
}

fn wait_for_mcp_ready(
    mcp: &ProcessHandle,
    deadline: Instant,
    limit: Duration,
) -> Result<(), String> {
    let mut fds = [PollFd::new(&mcp.pidfd, PollFlags::IN)];
    loop {
        fds[0].clear_revents();
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = Timespec::try_from(remaining).map_err(|error| {
            format!(
                "cannot wait {:?} for the MCP pid {} to be exit-ready: {error}",
                remaining, mcp.id.pid
            )
        })?;
        match poll(&mut fds, Some(&timeout)) {
            Ok(_) => {
                let revents = fds[0].revents();
                if classify_readiness("MCP", mcp.id.pid, revents)? {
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
    fds: &mut [PollFd<'_>],
    zero: &Timespec,
    deadline: Instant,
    limit: Duration,
) -> Result<Vec<String>, String> {
    loop {
        match poll(fds, Some(zero)) {
            Ok(_) => break,
            Err(Errno::INTR) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "polling owned pidfds for exit readiness was interrupted through the {limit:?} deadline"
                    ));
                }
                for fd in fds.iter_mut() {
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
        if classify_readiness(label, handle.id.pid, revents)? {
            continue;
        }
        not_ready.push(format!("{label} pid {}", handle.id.pid));
    }
    Ok(not_ready)
}

/// Classifies one pidfd `revents` set: `Ok(true)` is exit-ready (`POLLIN`
/// with or without `POLLHUP`), `Ok(false)` is a valid still-running fd with
/// no readiness events, and `Err` is any error flag or a lone `POLLHUP`.
pub(super) fn classify_readiness(
    label: &str,
    pid: u32,
    revents: PollFlags,
) -> Result<bool, String> {
    if revents.intersects(PollFlags::ERR | PollFlags::NVAL) {
        return Err(format!(
            "{label} pid {pid} pidfd readiness reported an error event: {revents:?}"
        ));
    }
    if revents.contains(PollFlags::HUP) && !revents.contains(PollFlags::IN) {
        return Err(format!(
            "{label} pid {pid} pidfd readiness reported POLLHUP without POLLIN: {revents:?}"
        ));
    }
    let unexpected = revents.difference(PollFlags::IN | PollFlags::HUP);
    if !unexpected.is_empty() {
        return Err(format!(
            "{label} pid {pid} pidfd readiness reported unexpected flags {revents:?} (unexpected {unexpected:?})"
        ));
    }
    Ok(revents.contains(PollFlags::IN))
}
