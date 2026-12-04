//! A binding's name and its command are names (CONTRACT.md, "Limits per
//! request: What the engine process holds for a request beside its memory
//! is bounded": "A name the host reads ... is at most 1 KiB, as the other
//! names are; past it the call throws and nothing is copied"; "No argument
//! and no native of the runtime lets an Application stop the program": a
//! name past its bound is a `TypeError` or `RangeError`).
//!
//! The call is made through the native that makes a host call,
//! `__nativeBindingInvoke(binding, command, args, resolve, reject)`, called
//! directly (`limits.js`, `/binding-name`; the way `host-call-bounds.js`'s
//! `/native` calls it). 1 KiB is 1,024 bytes: a name of 1,025 is past it.
//!
//! Hostile: one program at a time (`locked`), the rig's cap 3,072 MiB on the
//! program and its engine processes. Worst case while red: twenty names of
//! 32 MiB copied out of the engine process and sent to the program, which
//! refuses a call for its size before it takes it ("A call the program
//! refuses for its size crosses as a size only"); 640 MiB at most, one
//! after the other.

use blackbox::body::collect;
use blackbox::engine_memory::{
    around_get, assert_same_process_serves, assert_served, start_hostile, warm,
};
use blackbox::limits::Limited;
use blackbox::memory_cap::{held_by, locked};
use serde_json::Value;

const MIB: u64 = 1024 * 1024;

/// The distinct outcomes of `/binding-name?<query>`, which must be served.
fn outcomes(h: &Limited, query: &str) -> Vec<Value> {
    let response = h.get(&format!("/binding-name?{query}"));
    assert_served(&response, query);
    let body = response.json();
    println!("{query}: {body}");
    body["distinct"].as_array().cloned().unwrap_or_default()
}

/// Fails unless every call threw a `TypeError` or a `RangeError`.
fn assert_threw(outcomes: &[Value], what: &str) {
    assert_eq!(
        outcomes.len(),
        1,
        "{what}: one outcome for every call: {outcomes:?}"
    );
    let name = outcomes[0]["threw"]["name"].as_str();
    assert!(
        matches!(name, Some("TypeError" | "RangeError")),
        "{what}: expected the call to throw a `TypeError` or `RangeError`, got {outcomes:?}"
    );
}

/// The kind of an outcome: thrown (and the error's name), resolved or
/// rejected (and what the fixture made of the answer: whether `ok`, its
/// error's `kind`, its refusal's `reason`; the names are left out).
fn kind_of(outcome: &Value) -> String {
    if let Some(threw) = outcome.get("threw") {
        return format!("threw {}", threw["name"]);
    }
    if let Some(resolved) = outcome.get("resolved") {
        return format!("resolved {resolved}");
    }
    if let Some(rejected) = outcome.get("rejected") {
        return format!("rejected {} {}", rejected["name"], outcome["refused"]);
    }
    format!("{outcome}")
}

/// Red now: none throws; each is answered as a call of an unknown name is,
/// `{ refused: { refusal: { reason: "unknown-operation" } } }` (run
/// 2026-12-04, r5b).
#[test]
fn a_binding_name_or_a_command_past_1_kib_throws() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let mut failures = Vec::new();
    for query in [
        "binding=len:1025",
        "binding=len:2048",
        "binding=VM&command=len:1025",
        "binding=VM&command=len:2048",
    ] {
        collect(&mut failures, query, || {
            assert_threw(&outcomes(&h, query), query);
        });
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Twenty calls with a binding's name of 32 MiB, and twenty with a command
/// of 32 MiB: each throws; the engine process within its bound, and the
/// program's own memory not 32 MiB above what it was (nothing copied to
/// it).
///
/// Red now: none throws; each is answered `{ error: { kind: "unavailable" } }`;
/// the engine process rose about 160 MiB (49 to 211 MiB) and came back; the
/// program's memory did not move (run 2026-12-04, r5b).
#[test]
fn a_name_of_32_mib_throws_and_nothing_is_copied() {
    let _lock = locked();
    let h = start_hostile(&[]);
    warm(&h);
    let mut failures = Vec::new();
    for query in [
        format!("binding=len:{}&times=20", 32 * MIB),
        format!("binding=VM&command=len:{}&times=20", 32 * MIB),
    ] {
        collect(&mut failures, &query, || {
            let program_before = held_by(h.vm().pid()).unwrap_or(0);
            let (response, held) = around_get(&h, &format!("/binding-name?{query}"));
            let program_after = held_by(h.vm().pid()).unwrap_or(0);
            assert_served(&response, &query);
            let body = response.json();
            println!(
                "{} (program {} -> {} MiB)",
                body,
                program_before / MIB,
                program_after / MIB
            );
            assert_threw(
                body["distinct"].as_array().map_or(&[][..], Vec::as_slice),
                &query,
            );
            held.assert_bounded(&query);
            assert!(
                program_after <= program_before + 32 * MIB,
                "the program's own memory not 32 MiB above what it was: {} -> {} MiB",
                program_before / MIB,
                program_after / MIB
            );
            assert_same_process_serves(&h, held.process);
        });
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A name of exactly 1 KiB that names nothing is refused as a short name
/// that names nothing is (`NOSUCH`), and a command of exactly 1 KiB as the
/// short command `nonesuch`: the same kind of outcome.
///
/// Passes now; pins the promise: (run 2026-12-04, r5b) both are answered
/// `unknown-operation`.
#[test]
fn a_name_of_exactly_1_kib_that_names_nothing_is_refused_as_an_unknown_name_is() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let mut failures = Vec::new();
    for (exact, short) in [
        ("binding=len:1024", "binding=NOSUCH"),
        ("binding=VM&command=len:1024", "binding=VM&command=nonesuch"),
    ] {
        collect(&mut failures, exact, || {
            let exact_kinds: Vec<String> = outcomes(&h, exact).iter().map(kind_of).collect();
            let short_kinds: Vec<String> = outcomes(&h, short).iter().map(kind_of).collect();
            println!("{exact}: {exact_kinds:?}; {short}: {short_kinds:?}");
            assert_eq!(exact_kinds, short_kinds, "{exact} is refused as {short} is");
            assert!(
                !exact_kinds.iter().any(|k| k.contains("pending")),
                "{exact}: answered: {exact_kinds:?}"
            );
        });
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
