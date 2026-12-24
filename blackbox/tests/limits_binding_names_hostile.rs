//! Direct binding calls at the 1 KiB boundary. At most 1,025 bytes while red.
//! One program at a time under the 768 MiB watchdog.

use blackbox::body::collect;
use blackbox::engine_memory::{assert_binding_threw, assert_served, start_hostile};
use blackbox::limits::Limited;
use blackbox::memory_cap::locked;
use serde_json::Value;

/// The distinct outcomes of `/binding-name?<query>`, which must be served.
fn outcomes(h: &Limited, query: &str) -> Vec<Value> {
    let response = h.get(&format!("/binding-name?{query}"));
    assert_served(&response, query);
    let body = response.json();
    println!("{query}: {body}");
    body["distinct"].as_array().cloned().unwrap_or_default()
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

#[test]
fn a_binding_name_or_a_command_past_1_kib_throws() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let mut failures = Vec::new();
    for query in ["binding=len:1025", "binding=VM&command=len:1025"] {
        collect(&mut failures, query, || {
            assert_binding_threw(&outcomes(&h, query), query);
        });
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A name of exactly 1 KiB that names nothing is refused as a short name
/// that names nothing is (`NOSUCH`), and a command of exactly 1 KiB as the
/// short command `nonesuch`: the same kind of outcome.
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
