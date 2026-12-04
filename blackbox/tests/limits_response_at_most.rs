//! A response within `response-size` is served whole whatever the limit is
//! set to (CONTRACT.md, "Limits per request: A response's body is refused
//! before it is copied"): with `response-size` 64 (its most) and
//! `request-memory` 128, a body of exactly 64 MiB the code made whole is
//! answered `200` with every byte, and one of a byte more is `500` with
//! `x-vm-limit: response-size`; the same for a body the code streams. "The
//! boundary's bound on one message, 64 MiB, is not a second bound on a
//! response."
//!
//! The body is `limits.js`'s `/answer-pattern`: byte i is i % 251, so the
//! test checks the length and every byte against the pattern in one pass
//! over the answer (no second copy of 64 MiB to compare with).
//!
//! The rig reads the answer whole (`answer_up_to`): 64 MiB and its head in
//! the rig, as much in the program and in the engine process at most a few
//! times over. One program at a time, alone, capped at 2 GiB (more than
//! 256 MiB may be held at once). Worst case while red: the body of 64 MiB is
//! refused (`500`) or the answer cut; the rig holds at most 64 MiB of it.

use blackbox::admin;
use blackbox::limits::{Limited, set};
use blackbox::memory_cap::locked;

const MIB: usize = 1024 * 1024;

/// The first byte at which `body` is not the pattern, if any.
fn first_wrong(body: &[u8]) -> Option<usize> {
    body.iter()
        .enumerate()
        .position(|(i, b)| usize::from(*b) != i % 251)
}

fn answers_at_the_most(kind: &str) {
    let _lock = locked();
    let h = Limited::start_with(&admin::options().memory_cap_mib(2048));
    set(h.vm(), "response-size", 64);
    set(h.vm(), "request-memory", 128);
    // The harness's own check of the fixture: 8 MiB of the pattern, whole.
    let small = h.get_large(
        &format!("/answer-pattern?bytes={}&kind={kind}", 8 * MIB),
        9 * MIB,
    );
    assert!(
        small.status == 200 && small.body().len() == 8 * MIB && first_wrong(small.body()).is_none(),
        "the harness's own check: 8 MiB of the pattern ({kind}): {}",
        small.describe()
    );
    drop(small);
    let whole = h.get_large(
        &format!("/answer-pattern?bytes={}&kind={kind}", 64 * MIB),
        65 * MIB,
    );
    println!(
        "{kind}: 64 MiB answered {} with {} bytes, x-vm-limit {:?}",
        whole.status,
        whole.body().len(),
        whole.header("x-vm-limit")
    );
    assert_eq!(
        (whole.status, whole.header("x-vm-limit")),
        (200, None),
        "{kind}: a body of exactly 64 MiB is served: {}",
        whole.describe()
    );
    assert_eq!(whole.body().len(), 64 * MIB, "{kind}: every byte");
    assert_eq!(
        first_wrong(whole.body()),
        None,
        "{kind}: every byte is the code's"
    );
    drop(whole);
    let past = h.get_large(
        &format!("/answer-pattern?bytes={}&kind={kind}", 64 * MIB + 1),
        65 * MIB,
    );
    assert_eq!(
        (past.status, past.header("x-vm-limit")),
        (500, Some("response-size")),
        "{kind}: a byte more is `response-size`: {}",
        past.describe()
    );
}

/// Red now (2026-12-04, logs p1-limits_response_at_most.log and
/// p2-at-most.log): 8 MiB of the pattern is served whole, but 64 MiB is
/// answered `500` `The Application failed.`, no `x-vm-limit`; the engine
/// process ended, `application-process-ended` `reason` `fault`, signal 9.
#[test]
fn a_body_made_whole_of_exactly_64_mib_is_served_and_a_byte_more_is_response_size() {
    answers_at_the_most("whole");
}

/// Red now, the same as the body made whole (same logs).
#[test]
fn a_streamed_body_of_exactly_64_mib_is_served_and_a_byte_more_is_response_size() {
    answers_at_the_most("stream");
}
