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
//! The program runs each Application's code in a child of itself (an engine
//! process, ADR 0024), and that is where hostile code allocates. So what is
//! held to the cap is the program together with every process of the same
//! executable it started, directly or not; when they pass it, all of them
//! are ended. Other children (the local run's Postgres, a build's `node`)
//! are not counted: their resident memory is mostly pages they share.
//!
//! The cap is [`DEFAULT_CAP_MIB`], or `VIBE_TEST_MEMORY_CAP_MIB`. It reads
//! `/proc`, so it watches on Linux only; elsewhere it does nothing.

use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// What the tests of a file that start a hostile program hold for their
/// whole run, so that one program of the file is under the cap at a time.
/// One for each test binary.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Takes [`ONE_AT_A_TIME`], waiting for the test that holds it; a test that
/// failed holding it does not stop the next.
pub fn locked() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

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
    crate::wait::forever(EVERY, || {
        if stop.load(Ordering::Relaxed) {
            return Some(());
        }
        let Some(own) = held_by(pid) else {
            return Some(());
        };
        // Another process has the id now: the one watched is gone.
        if started_at(pid) != started {
            return Some(());
        }
        let engines = engines_of(pid);
        let held = engines
            .iter()
            .filter_map(|(engine, _)| held_by(*engine))
            .fold(own, u64::saturating_add);
        if held > cap {
            eprintln!(
                "the test rig ended the program (process {pid}) and the {} engine processes it started: together they held {} MiB, past the rig's cap of {} MiB (VIBE_TEST_MEMORY_CAP_MIB)",
                engines.len(),
                held / (1024 * 1024),
                cap / (1024 * 1024)
            );
            // The program first, so that it starts nothing more; then what
            // it had started, each only if it is still the process seen.
            end(pid);
            for (engine, engine_started) in engines {
                if started_at(engine) == engine_started {
                    end(engine);
                }
            }
            return Some(());
        }
        None
    });
}

pub fn end(pid: u32) {
    // It may be gone already: then there is nothing to say.
    drop(
        Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status(),
    );
}

/// The most processes counted with one program: far more than it starts.
const MOST_ENGINES: usize = 1024;

/// The processes `pid` started, directly or not, that run the same
/// executable as it does, each with the moment it started. Read from the
/// kernel's own list of each thread's children, so a process is found
/// however it was started.
pub fn engines_of(pid: u32) -> Vec<(u32, Option<u64>)> {
    let Ok(executable) = fs::read_link(format!("/proc/{pid}/exe")) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, Option<u64>)> = Vec::new();
    let mut to_ask = vec![pid];
    let mut asked = 0usize;
    while let Some(parent) = to_ask.pop() {
        asked += 1;
        if asked > MOST_ENGINES {
            break;
        }
        for child in children_of(parent) {
            if found.len() >= MOST_ENGINES || found.iter().any(|(known, _)| *known == child) {
                continue;
            }
            // Only the program's own executable: its engine processes, and
            // what they start in turn.
            if fs::read_link(format!("/proc/{child}/exe")).is_ok_and(|path| path == executable) {
                found.push((child, started_at(child)));
                to_ask.push(child);
            }
        }
    }
    found
}

/// The children of every thread of `pid`.
fn children_of(pid: u32) -> Vec<u32> {
    let Ok(threads) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    threads
        .filter_map(Result::ok)
        .filter_map(|thread| fs::read_to_string(thread.path().join("children")).ok())
        .flat_map(|children| {
            children
                .split_whitespace()
                .filter_map(|child| child.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Resident memory and swap of `pid` together, in bytes; `None` when the
/// process's status cannot be read. A process that has ended and was not
/// yet waited for holds nothing.
pub fn held_by(pid: u32) -> Option<u64> {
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
pub fn started_at(pid: u32) -> Option<u64> {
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
        let ended = crate::wait::within(Duration::from_secs(10), Duration::from_millis(20), || {
            past.try_wait()
                .expect("the stand-in can be asked")
                .ok_or(())
        })
        .ok();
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

    /// What a program's child of the same executable holds counts against
    /// the program's cap, and both are ended. The stand-in is a shell that
    /// starts a shell holding about 100 MB in a variable, and no more.
    #[test]
    fn a_child_of_the_same_executable_counts_and_is_ended_with_its_parent() {
        use std::os::unix::process::ExitStatusExt;

        if !std::path::Path::new("/proc/self/task").exists()
            || !std::path::Path::new("/bin/bash").exists()
        {
            return;
        }
        let mut parent = Command::new("/bin/bash")
            .args([
                "-c",
                "/bin/bash -c 'held=$(head -c 100000000 /dev/zero | tr \\\\0 x); sleep 30' & wait",
            ])
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("bash starts");
        // The child is there once the parent has started it.
        let every = Duration::from_millis(20);
        let child = crate::wait::within(Duration::from_secs(10), every, || {
            engines_of(parent.id())
                .first()
                .map(|(child, _)| *child)
                .ok_or(())
        })
        .ok();
        let watch = Watch::with_cap(parent.id(), 48 * 1024 * 1024);
        let ended = crate::wait::within(Duration::from_secs(15), every, || {
            parent
                .try_wait()
                .expect("the stand-in can be asked")
                .ok_or(())
        })
        .ok();
        drop(watch);
        drop(parent.kill());
        drop(parent.wait());
        let child = child.expect("the shell's child of the same executable is found");
        // Ended by the rig too: gone, or no longer the process it was.
        crate::wait::eventually_every(Duration::from_secs(5), every, || {
            !held_by(child).is_some_and(|held| held > 0)
        });
        let child_left = held_by(child).unwrap_or(0);
        end(child);
        assert_eq!(
            ended.and_then(|status| status.signal()),
            Some(9),
            "expected the rig to end a shell whose child holds about 100 MB under a cap of 48 MiB, within 15 seconds"
        );
        assert_eq!(
            child_left, 0,
            "expected the child to be ended with its parent; it still held {child_left} bytes"
        );
    }
}
