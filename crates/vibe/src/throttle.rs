//! "At most once in this time": the one type for it (AGENTS.md, rule 24;
//! docs/adr/0033).
//!
//! A [`Throttle`] remembers when it was last marked. The period is the
//! caller's at each question, not the type's, because the callers differ in
//! it and one of them in what it asks (a mention of a problem once a
//! minute, a comparison of an own database every so often, a replacement
//! tried at most once in a while, a count of dropped requests reported at
//! most every so often).
//!
//! The clock is tokio's `Instant`, which is the system's (the code that
//! this replaced used it).

use std::time::Duration;

use parking_lot::Mutex;
use tokio::time::Instant;

/// When something was last done. Shared: every method takes `&self`.
#[derive(Debug, Default)]
pub struct Throttle {
    last: Mutex<Option<Instant>>,
}

impl Throttle {
    /// Whether it was never marked, or `every` has passed since.
    pub fn is_due(&self, every: Duration) -> bool {
        self.last.lock().is_none_or(|at| at.elapsed() >= every)
    }

    /// Whether it was never marked.
    pub fn is_unmarked(&self) -> bool {
        self.last.lock().is_none()
    }

    /// Marks it now.
    pub fn mark(&self) {
        *self.last.lock() = Some(Instant::now());
    }

    /// Whether it is due, and if it is, marks it now, as one step: of two
    /// callers at once only one is told yes.
    pub fn claim(&self, every: Duration) -> bool {
        self.claim_unless_forced(false, every)
    }

    /// [`Throttle::claim`], or yes and marked now when `force`.
    pub fn claim_unless_forced(&self, force: bool, every: Duration) -> bool {
        let mut last = self.last.lock();
        if !force && last.is_some_and(|at| at.elapsed() < every) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = Duration::from_millis(80);

    #[test]
    fn a_claim_is_given_once_in_the_period() {
        let throttle = Throttle::default();
        assert!(throttle.is_unmarked());
        assert!(throttle.is_due(EVERY));
        assert!(throttle.claim(EVERY));
        assert!(!throttle.is_unmarked());
        assert!(!throttle.is_due(EVERY));
        assert!(!throttle.claim(EVERY));
        std::thread::sleep(EVERY + Duration::from_millis(20));
        assert!(throttle.is_due(EVERY));
        assert!(throttle.claim(EVERY));
        assert!(!throttle.claim(EVERY));
    }

    #[test]
    fn force_claims_and_marks() {
        let throttle = Throttle::default();
        assert!(throttle.claim_unless_forced(true, EVERY));
        assert!(!throttle.claim_unless_forced(false, EVERY));
        assert!(throttle.claim_unless_forced(true, EVERY));
        assert!(!throttle.claim(EVERY));
    }

    #[test]
    fn is_due_does_not_mark_and_mark_does() {
        let throttle = Throttle::default();
        assert!(throttle.is_due(EVERY));
        assert!(throttle.is_due(EVERY));
        throttle.mark();
        assert!(!throttle.is_due(EVERY));
        // The period is the caller's at each question.
        assert!(throttle.is_due(Duration::ZERO));
    }

    #[test]
    fn of_two_callers_at_once_one_is_told_yes() {
        let throttle = std::sync::Arc::new(Throttle::default());
        let wins: usize = (0..8)
            .map(|_| {
                let throttle = std::sync::Arc::clone(&throttle);
                std::thread::spawn(move || usize::from(throttle.claim(Duration::from_secs(60))))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .sum();
        assert_eq!(wins, 1);
    }
}
