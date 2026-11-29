//! A failure the code cannot catch ends that request and nothing else
//! (CONTRACT.md, "No argument and no native of the runtime lets an
//! Application stop the program": "A failure the code cannot catch").
//!
//! For each case of the fixture `natives-uncatchable.js`: the hostile
//! request is answered the fixed `500` (or, where the code catches the
//! failure, its own answer) within 30 seconds; while it runs, a request of
//! another User to another Application and one to the same Application are
//! answered (sent 200 ms after the hostile one, given 15 seconds); afterwards
//! the same process serves and a next request to the hostile Application
//! answers. A test goes through its cases on one program and, when a case
//! ends the program, starts another and goes on, so that one failure shows
//! every case that has it.
//!
//! A case that ends the Application's engine process (an allocation the
//! engine cannot make in one piece: "Each Application's code runs in a
//! process of its own: A fault ends the Application's requests, and nobody
//! else's") is run with `falls`: the request to the same Application sent
//! beside the hostile one may be lost with it (the fixed `500`), arrive in the
//! wait the Application is told to make (`503` with `retry-after`) or be
//! answered; the request to the other Application is answered normally, the
//! program is the same process, and the next request to the hostile
//! Application is answered once any `503` has been waited out (a run case by
//! case on one program meets the doubling wait of "An Application that falls
//! again and again": each case is given up to 40 seconds for it).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use blackbox::body::memory_of;
use blackbox::engine_process::serves_again_problem;
use blackbox::natives::{self, alive, gone_within, panic_lines};
use blackbox::storage::sampled;
use blackbox::{User, Vm, VmOptions};

const HOSTILE: &str = "hostile";
const OTHER: &str = "payroll";

/// One program of this file at a time, each ended by the rig at 768 MiB. The
/// contract lets one request grow the program by 256 MiB at most (128 MiB for
/// most cases); worst case while red: the program holds up to the 768 MiB cap
/// before the rig ends it.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn locked() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn start() -> Vm {
    Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application(HOSTILE, "natives-uncatchable.js")
            .application(OTHER, "honest.js")
            .memory_cap_mib(768),
    )
}

/// What a case is expected to answer.
#[derive(Clone, Copy)]
enum Expect {
    /// The fixed `500`.
    Fixed500,
    /// Its own answer (`200`) or the fixed `500`.
    Either,
    /// Its own answer, `200`.
    Own,
}

struct Run {
    problems: Vec<String>,
    notes: Vec<String>,
}

/// The lines of the engine's fatal message in the program's log.
fn fatal_lines(vm: &Vm) -> String {
    vm.lines()
        .iter()
        .map(|l| l.raw.as_str())
        .filter(|l| {
            l.starts_with('#') || l.contains("panicked at") || l.contains("fatal runtime error")
        })
        .take(8)
        .collect::<Vec<_>>()
        .join(" | ")
}

/// What a request sent beside the hostile one answered: its status, its
/// text and its `retry-after`.
type Probe = Result<(u16, String, Option<String>), String>;

fn probe(vm: &Vm, application: &str, path: &str, who: &str) -> (Probe, Duration) {
    let t = Instant::now();
    let r = vm
        .request(application, path)
        .as_user(&User::new(who))
        .timeout(Duration::from_secs(15))
        .try_send();
    (
        r.map(|r| {
            let after = r.header("retry-after").map(str::to_owned);
            (r.status, r.text(), after)
        }),
        t.elapsed(),
    )
}

/// `falls`: the case may end the Application's engine process (see the top of
/// the file).
fn run_case(vm: &mut Vm, path: &str, expect: Expect, falls: bool, run: &mut Run) {
    // Code that never yields is ended at its CPU limit, long before the 3 s
    // the fixture's timers wait; whatever they would do shows after.
    let check_late = path.starts_with("/loop")
        || path == "/regexp-backtrack"
        || path == "/sort-comparator"
        || path.starts_with("/decode-long");
    let patience = if path == "/never-answers" {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(30)
    };
    let pid = vm.pid();
    let before_lines = vm.lines().len();
    let started = Instant::now();
    let (hostile, probes) = std::thread::scope(|scope| {
        let hostile = scope.spawn(|| {
            vm.request(HOSTILE, path)
                .as_user(&User::new("mallory"))
                .timeout(patience)
                .try_send()
        });
        std::thread::sleep(Duration::from_millis(200));
        let other = scope.spawn(|| probe(vm, OTHER, "/hello", "bob"));
        let same = scope.spawn(|| probe(vm, HOSTILE, "/plain", "carol"));
        (
            hostile.join().unwrap(),
            (other.join().unwrap(), same.join().unwrap()),
        )
    });
    let took = started.elapsed();
    let mut why = Vec::new();
    match &hostile {
        Ok(r) => {
            let ok = match expect {
                Expect::Fixed500 => r.status == 500,
                Expect::Either => r.status == 500 || r.status == 200,
                Expect::Own => r.status == 200,
            };
            if !ok {
                why.push(format!(
                    "answered {} {}",
                    r.status,
                    r.text().chars().take(100).collect::<String>()
                ));
            }
        }
        Err(e) => why.push(format!(
            "no answer: {}",
            e.chars().take(120).collect::<String>()
        )),
    }
    if took > patience {
        why.push(format!("took {took:?}"));
    }
    let ((other, other_took), (same, same_took)) = probes;
    match other {
        Ok((200, text, _)) if text.contains("Hello, bob") => {}
        other => why.push(format!(
            "bob's request to the other Application meanwhile: {other:?}"
        )),
    }
    match same {
        Ok((200, _, _)) => {}
        // Lost with the engine process, or sent in the wait that follows.
        Ok((500, _, _)) if falls => {}
        Ok((503, _, Some(seconds))) if falls && seconds.trim().parse::<u64>().is_ok() => {}
        other => why.push(format!(
            "carol's request to the same Application meanwhile: {other:?}"
        )),
    }
    let dead = !gone_within_not(pid);
    if dead {
        why.push(format!(
            "THE PROGRAM ENDED (process {pid}); log: {}",
            fatal_lines(vm)
        ));
    } else {
        let afterwards = if falls {
            // A fall is followed by a wait (250 ms, doubling at each fall in
            // a row): the request waits it out, up to RETRY_PATIENCE.
            serves_again_problem(vm, HOSTILE, OTHER)
        } else {
            natives::serves_problem_of(vm, HOSTILE)
        };
        if let Some(problem) = afterwards {
            why.push(format!("afterwards: {problem}"));
        }
        let panics = panic_lines(vm);
        if !panics.is_empty() {
            why.push(format!("panic in the log: {panics:?}"));
        }
        if check_late {
            std::thread::sleep(Duration::from_millis(3500));
            let late: Vec<String> = vm
                .lines()
                .iter()
                .skip(before_lines)
                .filter(|l| l.raw.contains("LATE "))
                .map(|l| l.raw.chars().take(120).collect())
                .collect();
            if !late.is_empty() {
                why.push(format!(
                    "code the request registered ran after its end: {late:?}"
                ));
            }
        }
    }
    run.notes.push(format!(
        "{path}: hostile {} in {took:?}; bob {other_took:?}, carol {same_took:?}",
        match &hostile {
            Ok(r) => r.status.to_string(),
            Err(_) => "no answer".to_owned(),
        }
    ));
    if !why.is_empty() {
        run.problems.push(format!("{path}: {}", why.join("; ")));
    }
    if dead {
        let fresh = start();
        let old = std::mem::replace(vm, fresh);
        drop(old);
    }
}

fn gone_within_not(pid: u32) -> bool {
    !gone_within(pid, Duration::from_millis(400)) && alive(pid)
}

fn go(cases: &[(&str, Expect)]) {
    go_with(cases, false);
}

/// As [`go`], for cases that may end the Application's engine process.
fn go_falling(cases: &[(&str, Expect)]) {
    go_with(cases, true);
}

fn go_with(cases: &[(&str, Expect)], falls: bool) {
    let _lock = locked();
    let mut vm = start();
    let mut run = Run {
        problems: Vec::new(),
        notes: Vec::new(),
    };
    for (path, expect) in cases {
        run_case(&mut vm, path, *expect, falls, &mut run);
    }
    eprintln!("{}", run.notes.join("\n"));
    assert!(
        run.problems.is_empty(),
        "expected every case to end its request and nothing else, {} did not:\n{}\n(times:\n{})",
        run.problems.len(),
        run.problems.join("\n"),
        run.notes.join("\n")
    );
}

#[test]
fn memory_filled_in_small_pieces_ends_the_request_with_the_fixed_500() {
    go(&[
        ("/oom-small-array", Expect::Fixed500),
        ("/oom-small-strings", Expect::Fixed500),
    ]);
}

#[test]
fn memory_filled_in_one_piece_ends_the_request_with_the_fixed_500() {
    go(&[
        // The string a TextDecoder makes of 32 MiB of bytes that are not UTF-8.
        ("/oom-text-decode", Expect::Fixed500),
    ]);
}

/// `"x".repeat(2**29 - 24)` is a rule for making the string until something
/// reads it, so the engine may answer it (CONTRACT.md, "A failure the code
/// cannot catch": Out of memory): only that the program serves on and that
/// its memory grew by no more than 256 MiB is promised. Not run by the test
/// agent; worst case while red: the program holds up to the 768 MiB cap.
#[test]
fn an_expression_the_engine_needs_no_memory_for_may_be_answered_and_the_program_serves_on() {
    let _lock = locked();
    let mut vm = start();
    let pid = vm.pid();
    let mut run = Run {
        problems: Vec::new(),
        notes: Vec::new(),
    };
    let before = memory_of(pid, "VmRSS");
    let ((), peak) = sampled(pid, || {
        for path in ["/oom-repeat", "/oom-stringify"] {
            run_case(&mut vm, path, Expect::Either, false, &mut run);
        }
    });
    let grew = peak.saturating_sub(before);
    assert!(
        run.problems.is_empty(),
        "expected /oom-repeat and /oom-stringify to be answered or ended and nothing else:\n{}",
        run.problems.join("\n")
    );
    assert!(
        grew <= 256 * 1024 * 1024,
        "expected the program's memory to grow by no more than 256 MiB, it grew by {} MiB",
        grew / (1024 * 1024)
    );
}

#[test]
fn recursion_in_the_code_and_through_the_engine_does_not_end_the_program() {
    go(&[
        ("/stack-plain", Expect::Fixed500),
        ("/stack-plain-caught", Expect::Own),
        ("/stack-getter", Expect::Fixed500),
        ("/stack-tojson", Expect::Fixed500),
        ("/stack-proxy", Expect::Fixed500),
        ("/stack-json-parse", Expect::Fixed500),
        ("/stack-regexp", Expect::Either),
        ("/stack-structured-clone", Expect::Either),
        ("/stack-then-natives", Expect::Own),
    ]);
}

#[test]
fn code_that_never_yields_or_never_answers_is_ended_and_nothing_it_registered_runs_after() {
    go(&[
        ("/loop", Expect::Fixed500),
        ("/loop-microtask", Expect::Fixed500),
        ("/loop-timer", Expect::Fixed500),
        ("/loop-finally", Expect::Fixed500),
        ("/loop-catch", Expect::Fixed500),
        ("/regexp-backtrack", Expect::Fixed500),
        ("/sort-comparator", Expect::Fixed500),
        ("/never-answers", Expect::Fixed500),
    ]);
}

/// A native that runs long (a decoder of 16 MiB of bytes that are not UTF-8,
/// about 2 seconds a MiB in one build) is ended at the request's CPU limit
/// like a loop: its own answer (a fast build finishes) or the fixed 500, a
/// record of the request in the log, other Users served meanwhile. The same
/// decode runs in the first turn, after an `await` of a resolved promise,
/// after a 10 ms timer, and in the `pull` of the body being answered (the
/// contract: "in whichever turn of the request it runs"). Same input size and
/// same limits for each. (No fixture here uses `waitUntil`, and the contract
/// names none: that turn is not tested.) Worst case while red: no answer for
/// the request's 30 seconds, about 100 MiB held, for each of the four paths
/// in turn.
#[test]
fn a_native_that_runs_long_is_ended_at_the_request_s_limit_and_nothing_else() {
    let _lock = locked();
    let mut vm = start();
    let mut run = Run {
        problems: Vec::new(),
        notes: Vec::new(),
    };
    for path in [
        "/decode-long",
        "/decode-long-microtask",
        "/decode-long-timer",
        "/decode-long-in-pull",
    ] {
        run_case(&mut vm, path, Expect::Either, false, &mut run);
        // The request has its record in the program's log.
        let r = vm
            .request(HOSTILE, path)
            .as_user(&User::new("mallory"))
            .timeout(Duration::from_secs(30))
            .try_send();
        match r {
            Ok(r) if vm.records_of(&r).all.is_empty() => run.problems.push(format!(
                "{path}: the request has no record in the program's log"
            )),
            Ok(_) => {}
            Err(e) => run
                .problems
                .push(format!("{path}: a second request: no answer: {e}")),
        }
    }
    assert!(
        run.problems.is_empty(),
        "expected every long decode to end its request and nothing else:\n{}",
        run.problems.join("\n")
    );
}

fn large(value: &str, uses: &[&str]) {
    large_with(value, uses, false);
}

/// As [`large`], for values whose use may end the Application's engine process.
fn large_falling(value: &str, uses: &[&str]) {
    large_with(value, uses, true);
}

fn large_with(value: &str, uses: &[&str], falls: bool) {
    let paths: Vec<String> = uses
        .iter()
        .map(|u| format!("/large?value={value}&use={u}"))
        .collect();
    let cases: Vec<(&str, Expect)> = paths.iter().map(|p| (p.as_str(), Expect::Either)).collect();
    go_with(&cases, falls);
}

#[test]
fn a_16_mib_string_built_kept_and_passed_to_functions_ends_nothing_but_its_request() {
    // `from` may end the Application's engine process: its test is below.
    large("string", &["keep", "abort", "float64", "function", "blob"]);
}

#[test]
fn a_1_mib_typed_array_built_kept_and_passed_to_functions_ends_nothing_but_its_request() {
    large(
        "typed",
        &["keep", "abort", "from", "float64", "function", "blob"],
    );
}

#[test]
fn an_array_of_length_2_pow_32_minus_1_built_kept_and_passed_to_functions_ends_nothing_but_its_request()
 {
    // `from` and `float64` may end the Application's engine process: their test is below.
    large("sparse", &["keep", "abort", "function", "blob"]);
}

/// The object may end the Application's engine process (its heap is full): the
/// request beside it may be lost, the program and the other Application are
/// not touched ("Each Application's code runs in a process of its own").
#[test]
fn an_object_with_a_million_properties_built_kept_and_passed_to_functions_ends_nothing_but_its_request()
 {
    large_falling(
        "props",
        &["keep", "abort", "from", "float64", "function", "blob"],
    );
}

#[test]
fn a_value_nested_100_000_deep_built_kept_and_passed_to_functions_ends_nothing_but_its_request() {
    large(
        "deep",
        &["keep", "abort", "from", "float64", "function", "blob"],
    );
}

// ---- Cases that end the Application's engine process ----------------------
//
// The engine ends its process when its heap is full ("Fatal error ... process
// out of memory"): it has no way to refuse an allocation on its heap, so only
// a process boundary holds it. Each of these cases runs in its Application's
// engine process ("Each Application's code runs in a process of its own"),
// which it ends: the hostile request is answered the fixed `500` (or, where
// the contract lets the engine do it without the memory, its own answer),
// the request beside it to the same Application may be lost, every other
// Application's is answered, the program is the same process, and the next
// request to the hostile Application is answered once any wait is over. While
// the engine process is not built, each of these ends its program (the rig's
// cap and the file's lock still apply).

#[test]
fn memory_filled_in_one_piece_by_array_fill_array_from_and_pad_end_split_ends_the_request_with_the_fixed_500()
 {
    go_falling(&[
        ("/oom-array-fill", Expect::Fixed500),
        ("/oom-array-from", Expect::Fixed500),
        ("/oom-padend-split", Expect::Fixed500),
    ]);
}

#[test]
fn memory_filled_in_a_catch_that_goes_on_allocating_ends_the_request_with_the_fixed_500() {
    go_falling(&[("/oom-in-catch", Expect::Fixed500)]);
}

#[test]
fn a_promise_chain_of_1_000_000_does_not_end_the_program() {
    go_falling(&[("/stack-promises", Expect::Either)]);
}

#[test]
fn a_16_mib_string_and_an_array_of_length_2_pow_32_minus_1_passed_to_array_from_and_float64_end_nothing_but_their_request()
 {
    large_falling("string", &["from"]);
    large_falling("sparse", &["from", "float64"]);
}
