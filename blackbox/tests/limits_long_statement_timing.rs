//! A statement the code awaits is answered whatever `statement-time` is set
//! to, up to the request's own time (CONTRACT.md, "Limits per request:
//! When a request ends, what it left under way is ended"): nothing of the
//! program's cuts an awaited statement before its limits do. Until stage B
//! a wait of the program's own, 60 seconds, answered `unavailable` to a
//! statement that ran longer under a `statement-time` set above it.
//!
//! Slow: one test of about 70 seconds, in a file of its own whose name the
//! runner's "alone" pattern takes (`timing`).
//!
//! Red now (run 2026-12-04, log j6-limits_long_statement_timing.log): about
//! 60 s after the request was sent the program closed the connection with
//! no answer at all (no status line), and its log has no `request` record
//! of it; the harness waits 90 s.

use std::time::{Duration, Instant};

use blackbox::admin;
use blackbox::limits::{Limited, set};

#[test]
fn a_statement_awaited_past_60_seconds_under_a_statement_time_of_90_is_answered_its_row() {
    let h = Limited::start_with(&admin::options());
    set(h.vm(), "statement-time", 90);
    set(h.vm(), "request-time", 120);
    let started = Instant::now();
    let answer = h.sql("select 1 as one from pg_sleep(65)");
    let took = started.elapsed();
    assert_eq!(
        answer["ok"]["rows"], 1,
        "expected the statement's one row (not `unavailable` at 60 s), got {answer} after {took:?}"
    );
    assert!(
        took >= Duration::from_secs(64),
        "the harness's own check: the statement slept its 65 s, took {took:?}"
    );
}
