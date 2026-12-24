//! A request's timers, one table (vendor/VENDORED.md, patch 60).
//!
//! The natives change it where they are called, synchronously, before the
//! code's turn goes on: a set past [`MAX_TIMERS`] pending is refused there
//! and nothing is kept; a clear takes the timer out there and then; a clear
//! of what is not pending finds nothing and does nothing. The scheduler reads
//! it: it sleeps until the earliest time in it, and is woken by
//! [`TimerTable::changed`] (a `Notify`, whose one stored permit coalesces any
//! number of changes into one wake) when a set makes a time earlier than the
//! one it sleeps for. No message is sent for a set or a clear, so a million
//! of them in a turn that does not yield leave nothing behind.
//!
//! A timer stays in the table from its set until its callback is run (a
//! timeout) or until it is cleared (either). The scheduler takes a timer
//! that is due out of the order, marks it `queued` and sends one message for
//! it, which names the timer's generation; the dispatch runs the callback
//! only when the table still holds that generation and it is queued. A timer
//! that is queued is not in the order: an interval goes back into it when its
//! callback is run ([`TimerTable::run`]), at the later of its next tick and
//! now, so the order holds only timers waiting for their time, and an
//! interval of 0 costs one message, one callback and one round of the
//! scheduler each time it fires. So a timer has at most one message waiting
//! at a time, and a timer cleared, or set again under its id, after its
//! message was sent is never run by that message.
//!
//! A timer cleared, or set again under its id, while its message waits gives
//! its place back where it is cleared, and its message goes on waiting,
//! stale, until the dispatch reaches it and runs nothing. So the table counts
//! the messages it sent that the dispatch has not reached (`out`, stale ones
//! included) and sends none while [`MAX_MESSAGES`] are out: a timer due then
//! stays in the order, and the scheduler waits for [`TimerTable::changed`],
//! which [`TimerTable::run`] wakes when the count goes below the bound,
//! instead of sleeping until a time already past. Without it a turn could
//! clear its queued timers and set as many again, each turn, behind messages
//! not yet run, and the stale messages would have no bound.
//!
//! The waits for room in a stream (`__nativeScheduleWritable`) are not
//! timers and are not counted among them: one at a time for each stream
//! ([`TimerTable::begin_writable`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use super::CallbackId;
use super::stream_manager::StreamId;

/// The most timers a request has pending at once (blackbox/CONTRACT.md,
/// "Limits per request: What the engine process holds for a request beside
/// its memory is bounded"; the number chosen by the agent).
pub const MAX_TIMERS: usize = 10_000;

/// The most messages of timers sent and not yet reached by the dispatch, stale
/// ones (of a timer cleared or set again since) included: the bound of the
/// timers' messages on the callbacks' channel.
pub const MAX_MESSAGES: usize = MAX_TIMERS;

/// The `RangeError`'s message for a set past [`MAX_TIMERS`]: it names the
/// bound.
pub const FULL_MESSAGE: &str =
    "a request has at most 10,000 timers pending at once; this one would be one more";

/// What the scheduler is to send for a timer that is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    Timeout,
    Interval,
}

/// Why a set was refused.
#[derive(Debug, PartialEq, Eq)]
pub struct Full;

/// One timer pending.
struct Pending {
    /// When it is next due; `None` while it is queued (then it is not in
    /// the order).
    at: Option<Instant>,
    /// When it was last due: an interval's next tick is a period after
    /// this, not after the time its callback ran, so its cadence does not
    /// drift.
    tick: Instant,
    /// The generation of this set of the id: unique in the table's life.
    generation: u64,
    /// The period of an interval.
    every: Option<Duration>,
    /// Whether its message waits for the dispatch.
    queued: bool,
}

#[derive(Default)]
struct Timers {
    pending: HashMap<CallbackId, Pending>,
    /// The timers by when they are due, then by the order they were set.
    order: BTreeSet<(Instant, u64, CallbackId)>,
    next_generation: u64,
    /// The messages sent that the dispatch has not reached ([`TimerTable::run`]
    /// not yet called for them), stale ones included.
    out: usize,
    /// The streams with a wait for room under way.
    writable: HashSet<StreamId>,
}

impl Timers {
    /// Takes a timer that left `pending` out of the order (a queued one is
    /// not in it; its message, stale now, still counts in `out`).
    fn forget(&mut self, id: CallbackId, was: &Pending) {
        if let Some(at) = was.at {
            self.order.remove(&(at, was.generation, id));
        }
    }
}

/// The timers of one request's context.
#[derive(Default)]
pub struct TimerTable {
    timers: Mutex<Timers>,
    changed: Notify,
}

impl TimerTable {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Timers> {
        self.timers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets timer `id` to be due after `delay`, and then every `every` for
    /// an interval. An id that is pending is replaced (no second timer); a
    /// new one past [`MAX_TIMERS`] pending is refused and nothing changes.
    pub fn set(
        &self,
        id: CallbackId,
        delay: Duration,
        every: Option<Duration>,
    ) -> Result<(), Full> {
        let at = Instant::now().checked_add(delay).unwrap_or_else(far_future);
        let mut timers = self.lock();
        let replaced = timers.pending.remove(&id);
        if replaced.is_none() && timers.pending.len() >= MAX_TIMERS {
            return Err(Full);
        }
        if let Some(was) = replaced {
            timers.forget(id, &was);
        }
        let generation = timers.next_generation;
        timers.next_generation = generation.wrapping_add(1);
        timers.order.insert((at, generation, id));
        timers.pending.insert(
            id,
            Pending {
                at: Some(at),
                tick: at,
                generation,
                every,
                queued: false,
            },
        );
        let earliest = timers.order.first() == Some(&(at, generation, id));
        drop(timers);
        if earliest {
            self.changed.notify_one();
        }
        Ok(())
    }

    /// Takes timer `id` out, if it is pending; nothing otherwise.
    pub fn clear(&self, id: CallbackId) {
        let mut timers = self.lock();
        if let Some(was) = timers.pending.remove(&id) {
            timers.forget(id, &was);
        }
    }

    /// When the earliest timer is due.
    /// None while [`MAX_MESSAGES`] are out: nothing would be sent then.
    pub fn next_due(&self) -> Option<Instant> {
        let timers = self.lock();
        if timers.out >= MAX_MESSAGES {
            return None;
        }
        timers.order.first().map(|(at, _, _)| *at)
    }

    /// Wakes the scheduler when a set made a time earlier than any before.
    pub fn changed(&self) -> &Notify {
        &self.changed
    }

    /// Takes every timer due at `now` out of the order, in the order of their
    /// times, marks it queued and calls `send` for it. A queued timer is not
    /// in the order, so each is sent once; an interval comes back into the
    /// order when its callback is run ([`TimerTable::run`]).
    pub fn take_due(&self, now: Instant, mut send: impl FnMut(CallbackId, u64, Due)) {
        let mut timers = self.lock();
        while let Some(&(at, generation, id)) = timers.order.first() {
            if at > now || timers.out >= MAX_MESSAGES {
                break;
            }
            timers.order.pop_first();
            let Some(timer) = timers.pending.get_mut(&id) else {
                continue;
            };
            if timer.generation != generation || timer.queued {
                continue;
            }
            timer.queued = true;
            timer.at = None;
            timer.tick = at;
            let due = if timer.every.is_some() {
                Due::Interval
            } else {
                Due::Timeout
            };
            timers.out = timers.out.saturating_add(1);
            send(id, generation, due);
        }
    }

    /// Called by the dispatch before the callback of timer `id` runs:
    /// whether its message still names it (the same generation, queued). A
    /// timeout leaves the table here; an interval goes back into the order
    /// at the later of its next tick (a period after the tick it was due at)
    /// and now, and the scheduler is woken if that is the earliest.
    pub fn run(&self, id: CallbackId, generation: u64) -> bool {
        let now = Instant::now();
        let mut timers = self.lock();
        let was_full = timers.out >= MAX_MESSAGES;
        timers.out = timers.out.saturating_sub(1);
        // Below the bound again: what is due may be sent.
        let wake = was_full && !timers.order.is_empty();
        let Some(timer) = timers.pending.get_mut(&id) else {
            drop(timers);
            if wake {
                self.changed.notify_one();
            }
            return false;
        };
        if timer.generation != generation || !timer.queued {
            drop(timers);
            if wake {
                self.changed.notify_one();
            }
            return false;
        }
        let Some(every) = timer.every else {
            timers.pending.remove(&id);
            drop(timers);
            if wake {
                self.changed.notify_one();
            }
            return true;
        };
        let next = timer
            .tick
            .checked_add(every)
            .unwrap_or_else(far_future)
            .max(now);
        timer.queued = false;
        timer.at = Some(next);
        timers.order.insert((next, generation, id));
        let earliest = timers.order.first() == Some(&(next, generation, id));
        drop(timers);
        if earliest || wake {
            self.changed.notify_one();
        }
        true
    }

    /// Whether no timer is pending.
    pub fn is_empty(&self) -> bool {
        self.lock().pending.is_empty()
    }

    /// How many timers are pending.
    pub fn len(&self) -> usize {
        self.lock().pending.len()
    }

    /// Begins a wait for room in `stream`: false when one is under way.
    pub fn begin_writable(&self, stream: StreamId) -> bool {
        self.lock().writable.insert(stream)
    }

    /// Ends the wait for room in `stream`, before its callback runs.
    pub fn end_writable(&self, stream: StreamId) {
        self.lock().writable.remove(&stream);
    }

    /// Forgets every timer and wait (a context reused for the next request).
    pub fn reset(&self) {
        let mut timers = self.lock();
        timers.pending = HashMap::new();
        timers.order.clear();
        timers.out = 0;
        timers.writable = HashSet::new();
    }
}

/// A time no timer reaches (a delay too large to add to now).
fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400 * 365 * 30)
}
