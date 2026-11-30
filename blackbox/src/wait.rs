//! Waiting in the rig for something outside the test: a record in the
//! program's log, an entry of the Operation log, a process that ends, a
//! server that answers, a file that appears (AGENTS.md, rule 7, for the
//! rig). `tests/structure_rig.rs` fails on a loop that sleeps anywhere else.
//!
//! There is one loop, [`probe`]: look, and while the answer is "not yet",
//! pause and look again, until the thing is there, the look gives up, or the
//! time is over. The look is called at least once (a `within` of zero is one
//! look), the time is looked at after each look, and the last pause is not
//! cut short: the waits this replaced did the same. The pause is the
//! caller's, as the time is: callers differ in both, and keep theirs.
//!
//! The others are thin wrappers over it, by what the caller does with what
//! it found:
//!
//! - [`until`]: the thing must come; a test that waited in vain fails,
//!   naming what it waited for and for how long;
//! - [`within`]: `Err` with what the last look saw, for a caller that says
//!   its own words (or for a test that a thing does *not* come);
//! - [`poll_until`]: what the last look gave, done or not;
//! - [`eventually`] and [`eventually_every`]: whether a condition came to
//!   hold;
//! - [`forever`]: no time of its own, for a sampler that its caller ends
//!   (a flag it sets, a thread it joins).
//!
//! A time that began before the call (one deadline over several steps) is
//! passed as what is [`left`] of it.
//!
//! Its other side is [`rounds`]: a thing that must *hold* for a while (every
//! request meanwhile is the `503`), asserted in rounds a pause apart. That a
//! thing does not *come* within a time is [`poll_until`] or
//! [`eventually_every`] with the time, and an assertion on what they give.

use std::fmt;
use std::time::{Duration, Instant};

/// What one look at the thing waited for found.
#[derive(Debug, PartialEq, Eq)]
pub enum Probe<T, S> {
    /// It is there, with this.
    Done(T),
    /// Not yet, and this is what the look saw: pause and look again.
    Again(S),
    /// It will not come (the process ended, the error is final), and this is
    /// what the look saw: stop now.
    GiveUp(S),
}

/// Why a [`probe`] ended without the thing, with what the last look saw.
#[derive(Debug, PartialEq, Eq)]
pub enum Missed<S> {
    /// The time was over.
    TimedOut(S),
    /// The look gave up.
    GaveUp(S),
}

impl<S> Missed<S> {
    /// What the last look saw, whichever way the wait ended.
    pub fn seen(self) -> S {
        match self {
            Self::TimedOut(seen) | Self::GaveUp(seen) => seen,
        }
    }
}

/// The rig's one loop of look, pause, look again: looks with `look` until it
/// says [`Probe::Done`] or [`Probe::GiveUp`], or until `within` has passed
/// since the call, pausing `every` between looks.
pub fn probe<T, S>(
    within: Duration,
    every: Duration,
    mut look: impl FnMut() -> Probe<T, S>,
) -> Result<T, Missed<S>> {
    // A time too long to add ([`forever`]'s) has no end.
    let deadline = Instant::now().checked_add(within);
    loop {
        match look() {
            Probe::Done(found) => return Ok(found),
            Probe::GiveUp(seen) => return Err(Missed::GaveUp(seen)),
            Probe::Again(seen) => {
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    return Err(Missed::TimedOut(seen));
                }
            }
        }
        std::thread::sleep(every);
    }
}

/// Looks with `look` until it gives `Ok`, or until `within` has passed:
/// `Err` with what the last look saw, for the caller to say in its own words.
pub fn within<T, S>(
    within: Duration,
    every: Duration,
    mut look: impl FnMut() -> Result<T, S>,
) -> Result<T, S> {
    probe(within, every, || match look() {
        Ok(found) => Probe::Done(found),
        Err(seen) => Probe::Again(seen),
    })
    .map_err(Missed::seen)
}

/// Looks with `look` until it gives `Some`, and fails the test, naming
/// `what` it waited for and how long, when it has not within `within`.
pub fn until<T>(
    what: impl fmt::Display,
    within: Duration,
    every: Duration,
    mut look: impl FnMut() -> Option<T>,
) -> T {
    self::within(within, every, || look().ok_or(()))
        .unwrap_or_else(|()| panic!("waited {within:?} for {what}, and it did not come"))
}

/// Calls `look` until `done` holds for what it gave, or until `within` has
/// passed, pausing `every` between looks. Returns what the last look gave,
/// done or not: the caller says what to do (and what to say) when it is not.
pub fn poll_until<T>(
    within: Duration,
    every: Duration,
    mut look: impl FnMut() -> T,
    done: impl Fn(&T) -> bool,
) -> T {
    let last = probe(within, every, || {
        let seen = look();
        if done(&seen) {
            Probe::Done(seen)
        } else {
            Probe::Again(seen)
        }
    });
    last.unwrap_or_else(Missed::seen)
}

/// Whether `condition` came to hold within `within`, looked at every 100 ms.
pub fn eventually(within: Duration, condition: impl FnMut() -> bool) -> bool {
    eventually_every(within, Duration::from_millis(100), condition)
}

/// Whether `condition` came to hold within `within`, looked at every `every`.
pub fn eventually_every(
    within: Duration,
    every: Duration,
    mut condition: impl FnMut() -> bool,
) -> bool {
    poll_until(within, every, &mut condition, |held| *held)
}

/// Looks with `look` every `every` until it gives `Some`. There is no time
/// here: the caller ends it (a sampler that stops when a flag it reads is
/// set, a thread that is joined).
pub fn forever<T>(every: Duration, mut look: impl FnMut() -> Option<T>) -> T {
    let ended: Result<T, Missed<()>> = probe(Duration::MAX, every, || match look() {
        Some(found) => Probe::Done(found),
        None => Probe::Again(()),
    });
    ended.unwrap_or_else(|_| unreachable!("a wait with no end does not time out"))
}

/// A thing that must hold for a while, looked at in `count` rounds, `every`
/// apart (the pause comes after each round, the last one too). `each` is
/// given the round's number and asserts what must hold in it.
pub fn rounds(count: usize, every: Duration, mut each: impl FnMut(usize)) {
    for round in 0..count {
        each(round);
        std::thread::sleep(every);
    }
}

/// What is left of a time that ends at `deadline` (zero once it has passed):
/// a `within` for a wait that is one step of several under one deadline.
pub fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const PAUSE: Duration = Duration::from_millis(5);

    #[test]
    fn it_answers_the_first_look_that_finds_it() {
        let looks = Cell::new(0);
        let found = until("the fourth look", Duration::from_secs(30), PAUSE, || {
            looks.set(looks.get() + 1);
            (looks.get() == 4).then_some("there")
        });
        assert_eq!(found, "there");
        assert_eq!(looks.get(), 4);
    }

    #[test]
    fn a_zero_time_is_one_look_and_the_last_seen_is_given_back() {
        let looks = Cell::new(0);
        let seen = within(Duration::ZERO, Duration::from_secs(60), || {
            looks.set(looks.get() + 1);
            Err::<(), _>(looks.get())
        });
        assert_eq!(seen, Err(1));
        assert_eq!(poll_until(Duration::ZERO, PAUSE, || 7, |n| *n == 8), 7);
    }

    #[test]
    fn it_stops_at_the_time_after_the_look_that_passes_it() {
        let started = Instant::now();
        let looks = Cell::new(0);
        let held = eventually_every(Duration::from_millis(30), PAUSE, || {
            looks.set(looks.get() + 1);
            false
        });
        assert!(!held);
        assert!(looks.get() >= 2);
        assert!(started.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn a_look_that_gives_up_ends_it_at_once() {
        let started = Instant::now();
        let ended: Result<(), _> = probe(Duration::from_secs(60), Duration::from_secs(60), || {
            Probe::GiveUp("ended")
        });
        assert_eq!(ended, Err(Missed::GaveUp("ended")));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    #[should_panic(expected = "waited 0ns for the thing, and it did not come")]
    fn until_names_what_it_waited_for() {
        until("the thing", Duration::ZERO, PAUSE, || None::<()>);
    }

    #[test]
    fn forever_looks_until_its_look_says_stop() {
        let looks = Cell::new(0);
        let n = forever(PAUSE, || {
            looks.set(looks.get() + 1);
            (looks.get() == 3).then_some(looks.get())
        });
        assert_eq!(n, 3);
    }

    #[test]
    fn rounds_are_each_looked_at_once_a_pause_apart() {
        let started = Instant::now();
        let mut seen = Vec::new();
        rounds(3, PAUSE, |round| seen.push(round));
        assert_eq!(seen, [0, 1, 2]);
        assert!(started.elapsed() >= PAUSE * 3);
    }

    #[test]
    fn what_is_left_of_a_past_deadline_is_zero() {
        assert_eq!(left(Instant::now()), Duration::ZERO);
        assert!(left(Instant::now() + Duration::from_secs(60)) > Duration::from_secs(50));
    }
}
