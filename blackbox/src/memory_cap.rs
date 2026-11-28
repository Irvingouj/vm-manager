//! The rig's own cap on the memory of a program it starts.
//!
//! Many tests here ask the program to survive code that allocates without
//! bound. While such a test is red the program does allocate without bound,
//! and without a cap it takes the machine the tests run on with it (it did:
//! a `vibe` under test reached 23 GiB and the machine had to be restarted).
//! So every program the rig starts is watched: when its resident memory and
//! swap together pass the cap, the rig ends it and says so on standard
//! error. To the test, the program ended; that is the failure it reports.
//!
//! The cap is [`DEFAULT_CAP_MIB`], or `VIBE_TEST_MEMORY_CAP_MIB`. It reads
//! `/proc`, so it watches on Linux only; elsewhere it does nothing.

use std::fs;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Far above what any test of the contract lets the program take (the
/// largest measured is about 1.4 GiB, after a burst of large puts), far
/// below a development machine's memory.
pub const DEFAULT_CAP_MIB: u64 = 4096;

/// How often the program's memory is read. A process touches a few GiB a
/// second at most, so it is ended within a few hundred MiB of the cap.
const EVERY: Duration = Duration::from_millis(50);

/// Watches one process until dropped, or until the process is gone. It
/// knows the process by its id and the moment it started, so a process id
/// given again to another process is never taken for it.
pub struct Watch {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// Starts watching the process `pid`, with the rig's cap.
    pub fn start(pid: u32) -> Self {
        Self::with_cap(pid, cap_bytes())
    }

    /// Starts watching the process `pid`, with a cap of `mib` MiB.
    pub fn start_capped(pid: u32, mib: u64) -> Self {
        Self::with_cap(pid, mib.saturating_mul(1024 * 1024))
    }

    fn with_cap(pid: u32, cap: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let started = started_at(pid);
        let thread = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || watch(pid, started, cap, &stop))
        };
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

fn cap_bytes() -> u64 {
    std::env::var("VIBE_TEST_MEMORY_CAP_MIB")
        .ok()
        .and_then(|stated| stated.parse::<u64>().ok())
        .filter(|mib| *mib > 0)
        .unwrap_or(DEFAULT_CAP_MIB)
        .saturating_mul(1024 * 1024)
}

fn watch(pid: u32, started: Option<u64>, cap: u64, stop: &AtomicBool) {
    // No `/proc` here, or the process was gone at once: nothing to watch.
    if started.is_none() {
        return;
    }
    while !stop.load(Ordering::Relaxed) {
        let Some(held) = held_by(pid) else { return };
        // Another process has the id now: the one watched is gone.
        if started_at(pid) != started {
            return;
        }
        if held > cap {
            eprintln!(
                "the test rig ended the program (process {pid}): it held {} MiB, past the rig's cap of {} MiB (VIBE_TEST_MEMORY_CAP_MIB)",
                held / (1024 * 1024),
                cap / (1024 * 1024)
            );
            drop(Command::new("kill").args(["-9", &pid.to_string()]).status());
            return;
        }
        thread::sleep(EVERY);
    }
}

/// Resident memory and swap of `pid` together, in bytes; `None` when the
/// process's status cannot be read. A process that has ended and was not
/// yet waited for holds nothing.
fn held_by(pid: u32) -> Option<u64> {
    let text = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|kb| kb.parse::<u64>().ok())
            .unwrap_or(0)
    };
    Some((field("VmRSS:") + field("VmSwap:")).saturating_mul(1024))
}

/// When `pid` started, in the kernel's clock ticks since boot (the 22nd
/// field of `/proc/<pid>/stat`, counted after the command's name, which may
/// itself hold spaces and brackets).
fn started_at(pid: u32) -> Option<u64> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_name) = text.rsplit_once(')')?;
    after_name.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_holds_something_and_a_process_that_is_not_there_holds_nothing() {
        if !std::path::Path::new("/proc/self/status").exists() {
            return;
        }
        assert!(held_by(std::process::id()).is_some_and(|held| held > 0));
        assert_eq!(held_by(u32::MAX), None);
        assert!(started_at(std::process::id()).is_some());
        assert_eq!(
            started_at(std::process::id()),
            started_at(std::process::id())
        );
        assert_eq!(started_at(u32::MAX), None);
    }

    /// A process that holds more than the cap is ended by the rig. The
    /// stand-in holds 96 MiB and no more (one buffer of `dd`), so the test
    /// takes little whatever happens.
    #[test]
    fn a_process_past_the_cap_is_ended_and_one_within_it_is_not() {
        use std::os::unix::process::ExitStatusExt;
        use std::time::Instant;

        if !std::path::Path::new("/proc/self/status").exists() {
            return;
        }
        let stand_in = || {
            Command::new("dd")
                .args(["if=/dev/zero", "of=/dev/null", "bs=96M"])
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("dd starts")
        };

        let mut past = stand_in();
        let watch = Watch::with_cap(past.id(), 32 * 1024 * 1024);
        let deadline = Instant::now() + Duration::from_secs(10);
        let ended = loop {
            if let Some(status) = past.try_wait().expect("the stand-in can be asked") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                break None;
            }
            thread::sleep(Duration::from_millis(20));
        };
        drop(watch);
        drop(past.kill());
        drop(past.wait());
        assert_eq!(
            ended.and_then(|status| status.signal()),
            Some(9),
            "expected the rig to end a process holding 96 MiB under a cap of 32 MiB, within 10 seconds"
        );

        let mut within = stand_in();
        let watch = Watch::with_cap(within.id(), 512 * 1024 * 1024);
        thread::sleep(Duration::from_millis(500));
        let still_running = within
            .try_wait()
            .expect("the stand-in can be asked")
            .is_none();
        drop(watch);
        drop(within.kill());
        drop(within.wait());
        assert!(
            still_running,
            "expected a process holding 96 MiB under a cap of 512 MiB to be left alone"
        );
    }
}
