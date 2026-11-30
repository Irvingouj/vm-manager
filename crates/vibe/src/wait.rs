//! Waiting for something outside the program: a process to end, a server to
//! answer, a lock to be let go, a file to say it is ready (AGENTS.md, rule 7).
//!
//! The one loop is [`until`]: look, and when the answer is "not yet", pause
//! and look again, until the thing is there or the deadline is. [`forever`]
//! is the same with no deadline of its own, for a wait whose caller ends it
//! (by a timeout around it, or by dropping it). What is waited for *inside*
//! the program is never polled: it wakes the waiter
//! (`tokio::sync::{Notify, watch}`, a joined task).
//!
//! The pause is the caller's, as the deadline is: callers differ in both, and
//! the loop does not shorten a pause to end at the deadline (the waits it
//! replaced did not).

use std::time::Duration;

use tokio::time::Instant;

/// What one look at the thing waited for found.
#[derive(Debug, PartialEq, Eq)]
pub enum Probe<T> {
    /// It is there, with this.
    Done(T),
    /// Not yet: pause, and look again.
    Again,
    /// It will not come (the process ended, the error is final): stop now.
    GiveUp,
}

/// Looks with `probe`, and while it says [`Probe::Again`] pauses `pause` and
/// looks again; the deadline is looked at after each look. `Some(value)`
/// when it was there; `None` at the deadline or when the probe gave up.
pub async fn until<T>(
    deadline: Instant,
    pause: Duration,
    mut probe: impl AsyncFnMut() -> Probe<T>,
) -> Option<T> {
    loop {
        match probe().await {
            Probe::Done(value) => return Some(value),
            Probe::GiveUp => return None,
            Probe::Again => {}
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(pause).await;
    }
}

/// Looks with `probe` every `pause` until it finds something. There is no
/// deadline here: the caller bounds the wait or drops it.
pub async fn forever<T>(pause: Duration, mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    loop {
        if let Some(value) = probe().await {
            return value;
        }
        tokio::time::sleep(pause).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const PAUSE: Duration = Duration::from_millis(20);

    #[tokio::test]
    async fn it_answers_the_first_look_that_finds_it() {
        let looks = AtomicUsize::new(0);
        let found = until(
            Instant::now() + Duration::from_secs(30),
            PAUSE,
            async || {
                if looks.fetch_add(1, Ordering::SeqCst) == 3 {
                    Probe::Done("there")
                } else {
                    Probe::Again
                }
            },
        )
        .await;
        assert_eq!(found, Some("there"));
        assert_eq!(looks.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn it_stops_at_the_deadline_after_the_look_that_passes_it() {
        let started = Instant::now();
        let looks = AtomicUsize::new(0);
        let found: Option<()> = until(started + Duration::from_millis(50), PAUSE, async || {
            looks.fetch_add(1, Ordering::SeqCst);
            Probe::Again
        })
        .await;
        assert_eq!(found, None);
        // It looked at least at 0, 20 and 40 ms, then once past the
        // deadline, and the last pause was not cut short.
        assert!(looks.load(Ordering::SeqCst) >= 4);
        assert!(started.elapsed() >= Duration::from_millis(60));
    }

    #[tokio::test]
    async fn a_probe_that_gives_up_ends_it_at_once() {
        let started = Instant::now();
        let found: Option<()> = until(
            Instant::now() + Duration::from_secs(60),
            Duration::from_secs(60),
            async || Probe::GiveUp,
        )
        .await;
        assert_eq!(found, None);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn forever_looks_every_pause_and_keeps_its_own_state_between_looks() {
        let started = Instant::now();
        let mut seen = Vec::new();
        let found = forever(PAUSE, async || {
            seen.push(seen.len());
            (seen.len() == 3).then_some(seen.len())
        })
        .await;
        assert_eq!(found, 3);
        assert_eq!(seen, [0, 1, 2]);
        assert!(started.elapsed() >= Duration::from_millis(40));
    }
}
