//! The memory limit of an engine process (CONTRACT.md, "The memory limit"),
//! held by one owner for every process: one thread that reads the memory of
//! each process as often as its distance from the limit asks, and says so
//! when one is past it.
//!
//! The limit is held on Linux, where `/proc` says what a process holds. On
//! macOS, where only the local run exists, it is not held in this version
//! (the contract says so): [`Reader::start`] starts nothing there, and this
//! is the one place that says it.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::Mutex;
use std::thread;
use std::time::{Duration, Instant};

/// What an engine process may hold, resident memory and swap together.
pub(super) const LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The least time between two readings of one process: the one nearest the
/// limit. A reading is one small file of `/proc`, some tens of microseconds.
const LEAST_GAP: Duration = Duration::from_millis(1);
/// The most time between two readings: a process far from the limit.
const MOST_GAP: Duration = Duration::from_millis(250);
/// How much memory the code of one engine thread may take in a millisecond, as
/// far as the reading is concerned: 8 MiB, 8 GiB a second, which is past what
/// one core does touching pages (zeroing them for the first time is some
/// 3 to 4 GiB a second a core, and filling a `WebAssembly.Memory` that is
/// already there is a store loop at memory speed, at most 10 GiB a second).
const MIB_PER_MILLISECOND_A_THREAD: u64 = 8;

/// Said when a process is past the limit.
pub(super) type PastLimit = Arc<dyn Fn() + Send + Sync>;

struct Watched {
    process: u32,
    /// The engine threads of the process: what its rate of taking memory is
    /// counted over.
    threads: u64,
    past_limit: PastLimit,
    next_reading: Instant,
    said: bool,
}

struct Shared {
    watched: Mutex<HashMap<u64, Watched>>,
    stop: AtomicBool,
    next_registration: AtomicU64,
}

/// The reader: its thread ends when this is dropped.
pub(super) struct Reader {
    shared: Arc<Shared>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Reader {
    /// Starts the reader, where the limit is held; `None` where it is not
    /// (macOS) or no thread could be made.
    pub(super) fn start() -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let shared = Arc::new(Shared {
            watched: Mutex::new(HashMap::new()),
            stop: AtomicBool::new(false),
            next_registration: AtomicU64::new(0),
        });
        let reading = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("vibe-memory".to_owned())
            .spawn(move || read_until_stopped(&reading))
            .ok()?;
        Some(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Starts watching `process`; it is watched until the returned value is
    /// dropped.
    pub(super) fn watch(&self, process: u32, threads: usize, past_limit: PastLimit) -> Watch {
        let id = self
            .shared
            .next_registration
            .fetch_add(1, Ordering::Relaxed);
        self.shared.watched.lock().insert(
            id,
            Watched {
                process,
                threads: u64::try_from(threads).unwrap_or(u64::MAX).max(1),
                past_limit,
                next_reading: Instant::now(),
                said: false,
            },
        );
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
        Watch {
            shared: Arc::clone(&self.shared),
            id,
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            // The thread does nothing but read files of `/proc` between its
            // sleeps, and wakes at once: this is a moment, not a wait.
            let _joined = thread.join();
        }
    }
}

/// A process being watched.
pub(super) struct Watch {
    shared: Arc<Shared>,
    id: u64,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.shared.watched.lock().remove(&self.id);
    }
}

fn read_until_stopped(shared: &Shared) {
    while !shared.stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let mut next = now + MOST_GAP;
        let mut past = Vec::new();
        {
            let mut watched = shared.watched.lock();
            for process in watched.values_mut() {
                if process.said {
                    continue;
                }
                // Due when no time is left before its reading.
                if process
                    .next_reading
                    .saturating_duration_since(now)
                    .is_zero()
                {
                    let gap = match held_by(process.process) {
                        Some(bytes) if bytes > LIMIT_BYTES => {
                            process.said = true;
                            past.push(Arc::clone(&process.past_limit));
                            MOST_GAP
                        }
                        Some(bytes) => gap_after(bytes, process.threads),
                        None => MOST_GAP,
                    };
                    process.next_reading = now + gap;
                }
                next = next.min(process.next_reading);
            }
        }
        // Said outside the lock: it wakes a task, which may drop a `Watch`.
        for past_limit in past {
            past_limit();
        }
        thread::park_timeout(
            next.saturating_duration_since(Instant::now())
                .max(LEAST_GAP),
        );
    }
}

/// The time to the next reading of a process of `threads` engine threads that
/// holds `bytes`. Why it is what it is: a process runs up to 8
/// engine threads (`child.rs`, from the configuration), and every one of them
/// may be running a request that fills memory at the same time, so the
/// process takes up to `threads` times the rate above: 64 MiB a millisecond
/// for 8. The gap is the distance to the limit over that, so that a process
/// taking memory at that rate is at the limit, not past it, when it is read;
/// the contract allows 256 MiB past it. What is past the limit when a reading
/// finds it is at most the rate times [`LEAST_GAP`] (64 MiB for 8 threads),
/// and what the process takes between that reading and its end (the signal to
/// its group and the system's work, a few milliseconds at most) is the rest
/// of the 256 MiB at that rate. `process_memory` holds it: it fills memory
/// with 8 requests at once and asserts the peak within the bound.
fn gap_after(bytes: u64, threads: u64) -> Duration {
    let room_mib = LIMIT_BYTES.saturating_sub(bytes) / (1024 * 1024);
    let rate = MIB_PER_MILLISECOND_A_THREAD.saturating_mul(threads).max(1);
    Duration::from_millis(room_mib / rate).clamp(LEAST_GAP, MOST_GAP)
}

/// What the process holds, resident memory and swap together; `None` when
/// there is no such process or the system does not say.
#[cfg(target_os = "linux")]
fn held_by(process: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{process}/status")).ok()?;
    let mut kibibytes = 0u64;
    for line in status.lines() {
        let Some(value) = line
            .strip_prefix("VmRSS:")
            .or_else(|| line.strip_prefix("VmSwap:"))
        else {
            continue;
        };
        let number = value
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u64>().ok())?;
        kibibytes = kibibytes.saturating_add(number);
    }
    kibibytes.checked_mul(1024)
}

#[cfg(not(target_os = "linux"))]
fn held_by(_process: u32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_near_the_limit_is_read_often_and_one_far_from_it_rarely() {
        assert_eq!(gap_after(LIMIT_BYTES, 1), LEAST_GAP);
        assert_eq!(
            gap_after(LIMIT_BYTES - 64 * 1024 * 1024, 1),
            Duration::from_millis(8)
        );
        assert_eq!(gap_after(0, 1), MOST_GAP);
        // Eight threads take eight times as much: the gap is an eighth.
        assert_eq!(
            gap_after(LIMIT_BYTES - 64 * 1024 * 1024, 8),
            Duration::from_millis(1)
        );
        assert_eq!(gap_after(0, 8), Duration::from_millis(32));
    }
}
