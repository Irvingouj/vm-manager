//! The restart delay of each Application after an early fall.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::time::Instant;

use super::{End, EngineProcess, left};
use crate::boundary::EngineApplication;

/// The wait after an early fall: 250 ms, doubling, to at most 30 seconds.
const FAULT_WAIT_MIN: Duration = Duration::from_millis(250);
const FAULT_WAIT_MAX: Duration = Duration::from_secs(30);
/// A process that lived this long ends the count of early falls.
const FAULT_STABLE: Duration = Duration::from_secs(60);
/// The most Applications whose early falls are remembered (the oldest go).
const FAULT_TABLE_LIMIT: usize = 1024;

struct Backoff {
    failures: u8,
    until: Instant,
}

#[derive(Default)]
pub(super) struct Restarts {
    faults: HashMap<EngineApplication, Backoff>,
}

impl Restarts {
    /// An early fall of `application`: the wait before it is started again.
    pub(super) fn note_early_fall(&mut self, application: &EngineApplication) -> Duration {
        let now = Instant::now();
        // A fall is forgotten once its wait and the time a process must live
        // to be stable after it have passed.
        self.faults
            .retain(|_, backoff| !left(backoff.until + FAULT_STABLE).is_zero());
        if self.faults.len() >= FAULT_TABLE_LIMIT
            && let Some(oldest) = self
                .faults
                .iter()
                .min_by_key(|(_, backoff)| backoff.until)
                .map(|(name, _)| name.clone())
        {
            self.faults.remove(&oldest);
        }
        let failures = self.faults.get(application).map_or(0, |b| b.failures);
        let wait = FAULT_WAIT_MIN
            .saturating_mul(1u32 << u32::from(failures.min(7)))
            .min(FAULT_WAIT_MAX);
        self.faults.insert(
            EngineApplication::clone(application),
            Backoff {
                failures: failures.saturating_add(1).min(7),
                until: now + wait,
            },
        );
        wait
    }

    /// The early fall of `process`, counted once however many places see it
    /// (the start that saw it end, the watcher that recorded its end): the
    /// wait before the Application is started again.
    pub(super) fn note_fall_of(&mut self, process: &EngineProcess) -> Duration {
        if process.fall_counted.swap(true, Ordering::AcqRel) {
            return self.after_fall(&process.application);
        }
        self.note_early_fall(&process.application)
    }

    pub(super) fn wait(&self, application: &EngineApplication) -> Option<Duration> {
        let backoff = self.faults.get(application)?;
        let remaining = backoff.until.saturating_duration_since(Instant::now());
        (!remaining.is_zero()).then_some(remaining)
    }

    pub(super) fn after_fall(&self, application: &EngineApplication) -> Duration {
        self.wait(application).unwrap_or(FAULT_WAIT_MIN)
    }

    pub(super) fn ended(&mut self, process: &EngineProcess, end: End) {
        if left(process.started_at + FAULT_STABLE).is_zero() {
            self.faults.remove(&process.application);
        } else if end.lost().is_some() && process.hello.load(Ordering::Acquire) {
            // A process that never said its first word is the starter's to count.
            self.note_fall_of(process);
        }
    }
}
