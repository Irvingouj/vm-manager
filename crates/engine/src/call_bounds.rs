//! Per-request call and byte reservations shared by the native and its host.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use vibe_protocol::boundary;

const REQUEST_CALLS: u64 = boundary::REQUEST_CALLS;
const REQUEST_BYTES: u64 = boundary::REQUEST_BYTES;

/// Counts the calls one request has not yet had answered by the program,
/// and the calls it made in all (`request-operations`).
pub(crate) struct RequestCallBounds {
    held: Mutex<HeldCalls>,
    /// The most calls the request may make in all.
    operations: u64,
}

#[derive(Default)]
struct HeldCalls {
    bytes: u64,
    calls: u64,
    next_reservation: u64,
    reservations: HashMap<u64, u64>,
    /// The calls of the code's own made in the request, answered or not,
    /// whatever they were answered.
    made: u64,
}

/// The native translates this decision to its reservation callback shape.
pub(crate) enum Reservation {
    Uncounted,
    Taken(u64),
    Refused(&'static str),
}

impl RequestCallBounds {
    pub(crate) fn new(operations: u64) -> Self {
        Self {
            held: Mutex::new(HeldCalls::default()),
            operations,
        }
    }

    /// Counts one call the request's code made (blackbox/CONTRACT.md, "One
    /// request's calls, in all"): the word `operations` when it is past the
    /// request's count, as it is for every later call.
    pub(crate) fn count_made(&self) -> Option<&'static str> {
        let mut held = self.held.lock();
        held.made = held.made.saturating_add(1);
        (held.made > self.operations).then_some(boundary::WORD_OPERATIONS)
    }

    /// Checks whether a size would fit without reserving it. The native asks
    /// with the text length before it copies or scans that text. The word is
    /// the vendored native's (`call_args::Precheck`).
    pub(crate) fn check(&self, binding: &str, size: u64) -> Option<&'static str> {
        if matches!(
            binding,
            boundary::PLATFORM_BINDING | boundary::FETCH_BINDING
        ) {
            return None;
        }
        let held = self.held.lock();
        Self::refusal(&held, size)
    }

    /// Reserves the exact size after the text is scanned and before it is
    /// parsed into the program-side value. Glue calls use their own bounds.
    pub(crate) fn reserve(&self, binding: &str, size: u64) -> Reservation {
        if matches!(
            binding,
            boundary::PLATFORM_BINDING | boundary::FETCH_BINDING
        ) {
            return Reservation::Uncounted;
        }
        let mut held = self.held.lock();
        if let Some(word) = Self::refusal(&held, size) {
            return Reservation::Refused(word);
        }
        let token = held.next_reservation;
        let Some(next_reservation) = token.checked_add(1) else {
            return Reservation::Refused(boundary::WORD_CALLS);
        };
        held.next_reservation = next_reservation;
        held.bytes = held.bytes.saturating_add(size);
        held.calls = held.calls.saturating_add(1);
        held.reservations.insert(token, size);
        Reservation::Taken(token)
    }

    fn refusal(held: &HeldCalls, size: u64) -> Option<&'static str> {
        let calls = held.calls.saturating_add(1);
        if calls > REQUEST_CALLS {
            return Some(boundary::WORD_CALLS);
        }
        let bytes = held.bytes.saturating_add(size);
        if bytes > REQUEST_BYTES {
            return Some(boundary::WORD_BYTES);
        }
        None
    }

    /// Associates the native's unique reservation token with its host call.
    /// Calls without a token have no reservation and therefore no hold.
    pub(crate) fn take_hold(self: &Arc<Self>, size: u64, token: u64) -> Option<RequestCallHold> {
        let mut held = self.held.lock();
        if held.reservations.get(&token) != Some(&size) {
            return None;
        }
        held.reservations.remove(&token);
        Some(RequestCallHold {
            bounds: Arc::clone(self),
            size,
        })
    }

    pub(crate) fn cancel_reservation(&self, token: u64) {
        let mut held = self.held.lock();
        if let Some(size) = held.reservations.remove(&token) {
            held.bytes = held.bytes.saturating_sub(size);
            held.calls = held.calls.saturating_sub(1);
        }
    }

    fn release(&self, size: u64) {
        let mut held = self.held.lock();
        held.bytes = held.bytes.saturating_sub(size);
        held.calls = held.calls.saturating_sub(1);
    }
}

pub(crate) struct RequestCallHold {
    bounds: Arc<RequestCallBounds>,
    size: u64,
}

impl Drop for RequestCallHold {
    fn drop(&mut self) {
        self.bounds.release(self.size);
    }
}
