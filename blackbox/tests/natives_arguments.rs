//! No argument lets an Application stop the program (CONTRACT.md, "No
//! argument and no native of the runtime lets an Application stop the
//! program": "Arguments").
//!
//! The fixture `natives-walk.js` finds the functions its code can reach by
//! walking (own property names and symbols of `globalThis` and of what it
//! reaches through own properties to three levels, getters' functions
//! included, each function once, in the order of their paths) and calls each
//! one, as a function and with `new`, with the contract's battery as each of
//! the first four arguments and with none. The only thing asserted about a
//! hostile request is nothing: it may answer, be the fixed `500` or end at a
//! limit. What is asserted: the program is the same process and serves
//! afterwards (every so often, and at the end: another User's request to
//! another Application, and a plain request to the hostile Application, which
//! starts clean), and its log has no panic.
//!
//! The functions are walked in four slices, one `#[test]` each (they run side
//! by side), two programs for each slice; a slice's requests go on one after
//! another, `count` calls or one second at a time. A request that does not
//! answer `200` is made again with `trace=1`, which prints the pair before each
//! call; the last pair printed is the one that was running.
//!
//! `NATIVES_WALK_EXPLORE=1` goes on after a pair that ended the program, on a
//! fresh program, and lists every one found; without it a slice stops at the
//! first and the test names it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::time::Instant;

use blackbox::natives::{self, End, GROUPS, Item, Tally};

const SLICES: u64 = 4;
const PROGRAMS_PER_SLICE: usize = 2;

/// How many functions the heavy groups walk in one item (each function of a
/// heavy group is called about ten times, and the heavy value is built once
/// for a request).
const HEAVY_ITEM: u64 = 60;
/// And the light group's.
const LIGHT_ITEM: u64 = 8;

fn items_of(slice: u64, total: u64) -> Vec<Item> {
    let first = total * slice / SLICES;
    let last = total * (slice + 1) / SLICES;
    let mut items = Vec::new();
    for group in GROUPS {
        let step = if group == 0 { LIGHT_ITEM } else { HEAVY_ITEM };
        let mut at = first;
        while at < last {
            let to = (at + step).min(last);
            items.push(Item {
                group,
                first: at,
                last: to,
            });
            at = to;
        }
    }
    items
}

fn report(slice: u64, tally: &Tally, took: std::time::Duration) -> String {
    let mut text = format!(
        "slice {slice}: {} functions found, {} calls made in {} requests, {} program restarts, took {took:?}\n",
        tally.functions, tally.calls, tally.requests, tally.restarts
    );
    for e in &tally.ended {
        let how = match &e.end {
            End::Program(log) => format!("ENDED THE PROGRAM: {log}"),
            End::Request(why) => format!("ended its request ({why})"),
        };
        match &e.pair {
            Some(pair) => text.push_str(&format!("  {pair}: {how}\n")),
            None => text.push_str(&format!(
                "  (pair not named; slice at {:?}): {how}\n",
                e.slice_at
            )),
        }
    }
    for n in &tally.not_reproduced {
        text.push_str(&format!("  not reproduced when traced: {n}\n"));
    }
    text
}

fn walk_slice(slice: u64) {
    let started = Instant::now();
    let total = {
        let vm = natives::start();
        natives::count_functions(&vm)
    };
    assert!(
        total >= 500,
        "expected the walk to find some hundreds of functions, found {total}"
    );
    let tally = natives::walk(items_of(slice, total), PROGRAMS_PER_SLICE, 25);
    let text = report(slice, &tally, started.elapsed());
    eprintln!("{text}");
    let deaths = tally.program_deaths();
    assert!(
        deaths.is_empty(),
        "expected no call to end the program, {} did:\n{text}",
        deaths.len()
    );
    assert!(
        tally.problems.is_empty(),
        "expected the program to be the same process, serving, with no panic in its log, found {:?}\n{text}",
        tally.problems
    );
}

#[test]
fn walking_the_functions_slice_0_of_4_no_call_ends_the_program() {
    walk_slice(0);
}

#[test]
fn walking_the_functions_slice_1_of_4_no_call_ends_the_program() {
    walk_slice(1);
}

#[test]
fn walking_the_functions_slice_2_of_4_no_call_ends_the_program() {
    walk_slice(2);
}

#[test]
fn walking_the_functions_slice_3_of_4_no_call_ends_the_program() {
    walk_slice(3);
}

#[test]
fn the_walk_finds_the_same_functions_in_the_same_order_in_every_request_and_every_program() {
    // The slices rely on the order being stable: two requests, two programs.
    let a = natives::start();
    let b = natives::start();
    let first = natives::function_paths(&a);
    let second = natives::function_paths(&a);
    let other = natives::function_paths(&b);
    assert_eq!(
        first, second,
        "the walk's order changed between two requests"
    );
    assert_eq!(
        first, other,
        "the walk's order differs between two programs"
    );
    let mut sorted = first.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), first.len(), "a path was found twice");
    // The paths the contract names are among them.
    for wanted in [
        "globalThis.crypto.subtle.deriveBits",
        "globalThis.__ow.compressionFinish",
        "globalThis.JSON.parse",
        "globalThis.Function.prototype.call",
    ] {
        assert!(
            first.iter().any(|p| p == wanted),
            "expected the walk to reach {wanted}, among {} functions",
            first.len()
        );
    }
}
