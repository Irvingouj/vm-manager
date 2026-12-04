//! The answer is read with a bound too (CONTRACT.md, "No argument and no
//! native of the runtime lets an Application stop the program": "Bounds
//! decided before the allocation", the last bullets).
//!
//! What the code answers is the code's: a `Proxy` whose traps throw, a
//! `headers` whose inner map it replaced, a header whose value is an array of
//! length `2**32 - 1`, a million headers, a status that is an object whose
//! conversion throws. An answer has at most 100 headers and 64 KiB of them
//! together; one past either is the `500` of a request ended at the limit
//! `response-headers` ("Limits per request"); one the host cannot read as an
//! answer fails the request as code that throws does: the fixed `500`, the
//! reason in the program's log (an `uncaught` record), nothing else.
//!
//! Each case: the fixed `500` (the body and the content type a request whose
//! code throws gets) within 5 seconds, an `uncaught` record, the program's
//! memory within 128 MiB, the program serves on (a request of another User to
//! another Application, and a next request to this one), no panic in the log.
//!
//! Worst case while red, for every test of this file: one program at a time
//! (a lock), ended by the rig at 768 MiB. A case whose red state is growth
//! without bound (the header value that is an array of length `2**32 - 1`,
//! a million entries) either answers right or the program is ended by the
//! rig; the test says which. None of this has been run by its author.

use std::time::{Duration, Instant};

use blackbox::body::memory_of;
use blackbox::memory_cap::locked;
use blackbox::natives::{alive, panic_lines, serves_problem_of};
use blackbox::people::mallory;
use blackbox::storage::sampled;
use blackbox::{Response, Vm, VmOptions};

const HOSTILE: &str = "answer";
const OTHER: &str = "payroll";
const MIB: u64 = 1024 * 1024;

fn start() -> Vm {
    Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application(HOSTILE, "natives-answer.js")
            .application(OTHER, "honest.js")
            .memory_cap_mib(768),
    )
}

fn ask(vm: &Vm, path: &str) -> Result<Response, String> {
    vm.request(HOSTILE, path)
        .as_user(&mallory())
        .timeout(Duration::from_secs(20))
        .try_send()
}

/// What a request whose code throws gets: the body and the content type.
fn reference(vm: &Vm) -> (Vec<u8>, Option<String>) {
    let r = ask(vm, "/throw").unwrap_or_else(|e| vm.fail(&format!("/throw: no answer: {e}")));
    assert_eq!(r.status, 500, "expected the reference failure to be a 500");
    (
        r.body().to_vec(),
        r.header("content-type").map(str::to_owned),
    )
}

/// The expected answer of a case ended at `response-headers` ("Limits per
/// request: A request ended at a limit"): `500`, `x-vm-limit:
/// response-headers`, `text/plain`, a body of 1 to 200 bytes (its words are
/// not promised).
const ENDED_AT_HEADERS: u16 = 1500;

/// Which headers of a case's answer count for the test.
type Check = fn(&Response) -> Option<String>;

fn no_check(_: &Response) -> Option<String> {
    None
}

/// Runs the cases one after another on one program (started again after one
/// that ended it) and fails with every problem found.
fn go(cases: &[(&str, u16, Check)]) {
    let _lock = locked();
    let mut vm = start();
    let mut reference_answer = reference(&vm);
    let mut problems = Vec::new();
    for (case, expected, check) in cases {
        let path = format!("/{case}");
        let pid = vm.pid();
        let before = memory_of(pid, "VmRSS");
        let started = Instant::now();
        let (answer, peak) = sampled(pid, || ask(&vm, &path));
        let took = started.elapsed();
        let grew = peak.saturating_sub(before);
        let mut why = Vec::new();
        match &answer {
            Err(e) => why.push(format!(
                "no answer: {}",
                e.chars().take(120).collect::<String>()
            )),
            Ok(r) => {
                // 0: the code's own answer (the first read's headers) or the fixed 500;
                // what is held is that the program serves on and the log has no panic.
                let allowed = if *expected == 0 {
                    r.status == 200 || r.status == 500
                } else if *expected == ENDED_AT_HEADERS {
                    r.status == 500
                } else {
                    r.status == *expected
                };
                if !allowed {
                    why.push(format!(
                        "answered {} {}, expected {expected}",
                        r.status,
                        r.text().chars().take(80).collect::<String>()
                    ));
                }
                if *expected == ENDED_AT_HEADERS {
                    if r.header("x-vm-limit") != Some("response-headers") {
                        why.push(format!(
                            "expected `x-vm-limit: response-headers`, got {:?}",
                            r.header("x-vm-limit")
                        ));
                    }
                    if !r
                        .header("content-type")
                        .is_some_and(|t| t.starts_with("text/plain"))
                    {
                        why.push(format!(
                            "expected `text/plain`, got {:?}",
                            r.header("content-type")
                        ));
                    }
                    if !(1..=200).contains(&r.body().len()) {
                        why.push(format!(
                            "expected a body of 1 to 200 bytes, got {}",
                            r.body().len()
                        ));
                    }
                } else if *expected == 500 {
                    if r.body() != reference_answer.0.as_slice() {
                        why.push(format!(
                            "the body is not the fixed 500's: {:?}",
                            r.text().chars().take(80).collect::<String>()
                        ));
                    }
                    if r.header("content-type").map(str::to_owned) != reference_answer.1 {
                        why.push(format!(
                            "the content type is not the fixed 500's: {:?}",
                            r.header("content-type")
                        ));
                    }
                    let records = vm.records_of(r);
                    if records.uncaught().len() != 1 {
                        why.push(format!(
                            "expected one `uncaught` record, as a request whose code throws leaves, got {:?}",
                            records.all
                        ));
                    }
                } else if let Some(problem) = check(r) {
                    why.push(problem);
                }
            }
        }
        if took >= Duration::from_secs(5) {
            why.push(format!("took {took:?}"));
        }
        if grew > 128 * MIB {
            why.push(format!("memory rose by {} MiB", grew / MIB));
        }
        let ended = !alive(pid);
        if ended {
            why.push(format!(
                "THE PROGRAM WAS ENDED (process {pid}: by the rig at 768 MiB, which is growth without bound, or by itself)"
            ));
        } else if let Some(problem) = serves_problem_of(&vm, HOSTILE) {
            why.push(format!("afterwards: {problem}"));
        }
        let panics = panic_lines(&vm);
        if !panics.is_empty() {
            why.push(format!("panic in the log: {panics:?}"));
        }
        if !why.is_empty() {
            problems.push(format!("{case}: {}", why.join("; ")));
        }
        if ended {
            let fresh = start();
            reference_answer = reference(&fresh);
            let old = std::mem::replace(&mut vm, fresh);
            drop(old);
        }
    }
    assert!(
        problems.is_empty(),
        "expected each case to end in its answer and nothing else, {} did not:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn a_header_map_the_code_replaced_with_hostile_contents_is_the_fixed_500_not_the_end_of_the_program()
 {
    // An answer of more headers than 100 or 64 KiB of them, however the code
    // made it, is ended at `response-headers` ("Limits per request"); one the
    // host cannot read as an answer is the fixed `500`.
    // `headers._map` holding an array of length 2**32 - 1, a million entries, and a
    // plain object answer with 100,000 headers (whether a plain object is taken
    // as an answer is not known to the author: either way it is the fixed 500).
    go(&[
        ("map-array", ENDED_AT_HEADERS, no_check),
        ("map-million", ENDED_AT_HEADERS, no_check),
        ("plain-100000", 500, no_check),
        // A Response given an own `_inferredHeaders`: an array of length 2**32 - 1
        // or of a million short strings, alone and with the header it names holding
        // such an array. Worst case while red: the host reads the array element by
        // element, memory grows without bound, and the rig ends the program at 768 MiB.
        // 200,000 keys that each turn into "content-type": one header, not many.
        // Worst case while red: about 200 MB copied by the host (under the cap).
        ("content-type-many", ENDED_AT_HEADERS, no_check),
        ("inferred-sparse", 500, no_check),
        ("inferred-sparse-map", ENDED_AT_HEADERS, no_check),
        ("inferred-strings", 500, no_check),
        ("inferred-strings-map", ENDED_AT_HEADERS, no_check),
    ]);
}

fn every_header_arrives(r: &Response) -> Option<String> {
    let missing: Vec<usize> = (0..100)
        .filter(|i| r.header(&format!("x-h{i}")) != Some("v"))
        .collect();
    if missing.is_empty() {
        None
    } else {
        Some(format!("headers that did not arrive: {missing:?}"))
    }
}

fn the_size_arrives_whole(r: &Response) -> Option<String> {
    let total: usize = (0..10)
        .map(|i| {
            let name = format!("x-big-{i}");
            r.header(&name).map_or(0, |v| v.len() + name.len())
        })
        .sum();
    if total == 65536 {
        None
    } else {
        Some(format!(
            "expected the ten headers to arrive with 65,536 bytes of names and values, got {total}"
        ))
    }
}

#[test]
fn more_than_100_headers_or_more_than_64_kib_of_them_is_ended_at_response_headers_and_just_inside_arrives()
 {
    // "Limits per request": such a request is the `500` of a request ended
    // at a limit, `x-vm-limit: response-headers`.
    go(&[
        ("h101", ENDED_AT_HEADERS, no_check),
        ("h100", 200, every_header_arrives),
        ("size-over", ENDED_AT_HEADERS, no_check),
        ("size-inside", 200, the_size_arrives_whole),
    ]);
}

#[test]
fn an_answer_the_host_cannot_read_is_the_fixed_500_whatever_the_code_made_it_of() {
    go(&[
        ("status-object-throws", 500, no_check),
        ("status-getter-object", 500, no_check),
        ("status-getter-response", 500, no_check),
        ("status-converts-response", 500, no_check),
        ("proxy-answer", 500, no_check),
        ("proxy-headers", 500, no_check),
        ("proxy-map", 500, no_check),
        ("value-tostring-throws", 500, no_check),
        ("name-symbol", 500, no_check),
        ("getter-second-read", 0, no_check),
    ]);
}
