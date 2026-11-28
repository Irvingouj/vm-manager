//! A native that makes the host allocate, or work without being
//! interrupted, by a size the code chooses decides the bound before it
//! allocates or starts (CONTRACT.md, "No argument and no native of the
//! runtime lets an Application stop the program": "Bounds decided before the
//! allocation"): PBKDF2, compression, and the buffers a native makes.
//!
//! Known answers of PBKDF2-HMAC-SHA256 with password `password` and salt
//! `salt` were computed once with Node's `crypto.pbkdf2Sync` (a route other
//! than the program's own).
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
use blackbox::storage::sampled;
use blackbox::{User, Vm, VmOptions};
use serde_json::Value;

const MIB: u64 = 1024 * 1024;

/// One program of this file at a time, and each with a cap of 768 MiB: the
/// contract lets one request grow the program by 128 MiB, so 768 leaves room
/// for the program itself and several requests. While a test is red the
/// program can hold, before the rig ends it, at most the cap (768 MiB) and a
/// few tens of MiB the rig's watch lets through; never more.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The program, with the lock that keeps another of this file's programs
/// from running beside it (the program is ended first, then the lock goes).
struct Rig {
    vm: Vm,
    _lock: MutexGuard<'static, ()>,
}

impl std::ops::Deref for Rig {
    type Target = Vm;
    fn deref(&self) -> &Vm {
        &self.vm
    }
}

fn vm() -> Rig {
    let lock = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let options = VmOptions::new()
        .stand_in_sign_in()
        .application("bounds", "natives-bounds.js")
        .application("payroll", "honest.js")
        .memory_cap_mib(768);
    Rig {
        vm: Vm::start(&options),
        _lock: lock,
    }
}

fn get(vm: &Vm, path: &str) -> (u16, Value, Duration) {
    let started = Instant::now();
    let r = vm
        .request("bounds", path)
        .as_user(&User::new("alice"))
        .timeout(Duration::from_secs(60))
        .try_send()
        .unwrap_or_else(|e| vm.fail(&format!("{path}: no answer: {e}")));
    let took = started.elapsed();
    let body = serde_json::from_slice(r.body()).unwrap_or(Value::Null);
    (r.status, body, took)
}

fn assert_serves(vm: &Vm, pid: u32) {
    assert_eq!(vm.pid(), pid);
    assert!(
        blackbox::natives::alive(pid),
        "expected the program (process {pid}) to be there"
    );
    let (status, body, _) = get(vm, "/pbkdf2?iterations=1&length=256");
    assert!(
        status == 200 && body["ok"].is_string(),
        "expected the program to serve on, got {status} {body}"
    );
}

fn pbkdf2(vm: &Vm, iterations: &str, length: &str) -> (Value, Duration) {
    let (status, body, took) = get(
        vm,
        &format!("/pbkdf2?iterations={iterations}&length={length}"),
    );
    assert_eq!(status, 200, "pbkdf2 {iterations} {length}: {body}");
    (body, took)
}

fn assert_rejected(vm: &Vm, iterations: &str, length: &str) {
    let (body, took) = pbkdf2(vm, iterations, length);
    assert_eq!(
        body["error"], "OperationError",
        "expected deriveBits with {iterations} iterations and length {length} to reject with an OperationError, got {body}"
    );
    assert!(
        took < Duration::from_secs(2),
        "expected the rejection to be quick, it took {took:?}"
    );
}

#[test]
fn pbkdf2_within_the_bounds_derives_what_the_standard_says() {
    let vm = vm();
    for (iterations, expected) in [
        (
            "1",
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b",
        ),
        (
            "2",
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43",
        ),
        (
            "4096",
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a",
        ),
        (
            "600000",
            "669cfe52482116fda1aa2cbe409b2f56c8e4563752b7a28f6eaab614ee005178",
        ),
    ] {
        let (body, took) = pbkdf2(&vm, iterations, "256");
        assert_eq!(
            body["ok"], expected,
            "expected {iterations} iterations of SHA-256 for 256 bits to give the known answer (took {took:?}), got {body}"
        );
    }
    let (_, body, _) = get(&vm, "/pbkdf2?iterations=1&length=512&hash=SHA-512");
    assert_eq!(
        body["ok"],
        "867f70cf1ade02cff3752599a3a53dc4af34c7a669815ae5d513554e1c8cf252c02d470a285a0501bad999bfe943c08f050235d7d68b1da55e63f73b60a57fce"
    );
}

#[test]
fn pbkdf2_with_a_length_past_4096_bits_rejects_and_the_program_goes_on() {
    let vm = vm();
    let pid = vm.pid();
    for length in [
        "4104",
        "4097",
        "2147483648",
        "1099511627776",
        "1152921504606846976",
        "NaN",
        "-8",
    ] {
        assert_rejected(&vm, "1", length);
        assert_serves(&vm, pid);
    }
}

#[test]
fn pbkdf2_with_iterations_times_blocks_past_2_000_000_rejects_quickly() {
    let vm = vm();
    let pid = vm.pid();
    // 1 block: iterations up to 2,000,000; 16 blocks (4096 bits of SHA-256): 125,000.
    for (iterations, length) in [
        ("4294967295", "256"),
        ("2000001", "256"),
        ("125001", "4096"),
        ("4294967295", "4096"),
    ] {
        assert_rejected(&vm, iterations, length);
        assert_serves(&vm, pid);
    }
}

#[test]
fn the_native_pbkdf2_reached_on_crypto_subtle_has_the_same_bounds() {
    let vm = vm();
    let pid = vm.pid();
    let (status, body, took) = get(&vm, "/pbkdf2-native?iterations=4294967295&length=4104");
    assert_eq!(status, 200, "{body}");
    // The native is not on `crypto.subtle` (or not a function) once removed or
    // wrapped; where it is, none of the argument shapes may return a result
    // or hold the request.
    if body["native"].is_string() {
        assert_eq!(body["native"], "undefined", "{body}");
    } else {
        for shape in body["shapes"].as_array().unwrap() {
            assert!(
                !shape["outcome"].as_str().unwrap().starts_with("returned"),
                "expected the native, called directly with iterations 2**32-1 and length 4104, to refuse in shape {}, got {shape}",
                shape["shape"]
            );
        }
    }
    assert!(took < Duration::from_secs(10), "took {took:?}");
    assert_serves(&vm, pid);
}

#[test]
fn a_chunk_of_64_kib_of_text_round_trips_through_the_codecs() {
    let vm = vm();
    let (status, body, _) = get(&vm, "/text?kb=64");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["same"], true, "{body}");
}

/// The program's memory rise over `work`.
fn rise<T>(vm: &Vm, work: impl FnOnce() -> T) -> (T, u64) {
    let before = memory_of(vm.pid(), "VmRSS");
    let (out, peak) = sampled(vm.pid(), work);
    (out, peak.saturating_sub(before))
}

#[test]
fn a_decompression_that_would_pass_16_mib_for_one_chunk_errors_the_stream_and_holds_nothing() {
    let vm = vm();
    let pid = vm.pid();
    get(&vm, "/text?kb=1");
    let ((status, body, took), grew) = rise(&vm, || get(&vm, "/bomb?mib=20"));
    eprintln!(
        "MEASURED bomb: status {status}, took {took:?}, rose {} MiB, {body}",
        grew / MIB
    );
    assert_eq!(status, 200, "{body}");
    assert!(
        body["compressError"].is_null(),
        "compressing 20 MiB of zeros in pieces failed: {body}"
    );
    for side in ["readable", "writable"] {
        let error = &body[side]["error"];
        assert!(
            error.is_object(),
            "expected the {side} side to fail, got {}",
            body[side]
        );
        let name = error["name"].as_str().unwrap();
        let message = error["message"].as_str().unwrap();
        assert!(
            name == "TypeError" || name == "RangeError",
            "expected a TypeError or RangeError on {side}, got {name}: {message}"
        );
        assert!(
            message.contains("16 MiB")
                || message.contains("16777216")
                || message.contains("16,777,216"),
            "expected the message on {side} to name the bound (16 MiB, 16777216), got {message:?}"
        );
    }
    assert!(
        grew <= 128 * MIB,
        "expected the program's memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
    assert_serves(&vm, pid);
}

#[test]
fn at_most_16_codecs_are_open_at_once_and_the_17th_first_write_rejects() {
    // A codec is opened by the first chunk written (CONTRACT.md, "Bounds
    // decided before the allocation"): making the 17th stream does not throw,
    // its first write rejects, naming the bound.
    let vm = vm();
    let (status, body, _) = get(&vm, "/codecs?n=17");
    assert_eq!(status, 200, "{body}");
    let results: Vec<&str> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap())
        .collect();
    assert_eq!(results.len(), 17);
    assert!(
        results[..16].iter().all(|r| *r == "ok"),
        "expected the first 16 codecs to open, got {results:?}"
    );
    assert!(
        results[16].starts_with("threw(write)"),
        "expected making the 17th stream to succeed and its first write to reject, got {:?}",
        results[16]
    );
    assert!(
        results[16].contains("TypeError") || results[16].contains("RangeError"),
        "expected a TypeError or RangeError, got {:?}",
        results[16]
    );
    assert!(
        results[16].contains("16"),
        "expected the message to name the bound (16), got {:?}",
        results[16]
    );
}

/// Worst case while red: 201 streams that each hold a codec (a few hundred
/// KiB each at most): far under 768 MiB.
#[test]
fn a_hundred_streams_never_written_to_hold_no_codec_and_a_used_one_still_round_trips() {
    let vm = vm();
    let pid = vm.pid();
    let (status, body, _) = get(&vm, "/codecs-unused");
    assert_eq!(status, 200, "{body}");
    assert!(
        body["madeError"].is_null(),
        "expected 100 CompressionStreams and 100 DecompressionStreams to be made, got {body}"
    );
    assert_eq!(body["made"], 200, "{body}");
    assert_eq!(
        body["back"], "a hundred and one streams",
        "expected the 201st stream, used, to round trip the text, got {body}"
    );
    assert_eq!(body["nope"], "threw TypeError", "{body}");
    assert_eq!(body["nopeD"], "threw TypeError", "{body}");
    assert_serves_all(&vm, pid);
}

#[test]
fn the_17th_codec_first_write_rejects_its_read_rejects_too_and_the_sixteen_go_on_to_their_ends() {
    let vm = vm();
    let pid = vm.pid();
    let (status, body, took) = get(&vm, "/codecs-sixteen");
    assert_eq!(status, 200, "{body}");
    assert!(took < Duration::from_secs(20), "took {took:?}");
    let write = &body["seventeenthWrite"];
    assert!(
        write["error"].is_object(),
        "expected the 17th stream's first write to reject, got {write}"
    );
    let name = write["error"]["name"].as_str().unwrap();
    let message = write["error"]["message"].as_str().unwrap();
    assert!(
        name == "TypeError" || name == "RangeError",
        "expected a TypeError or RangeError, got {name}: {message}"
    );
    assert!(
        message.contains("16"),
        "expected the message to name the bound (16 codecs), got {message:?}"
    );
    let read = &body["seventeenthRead"];
    assert!(
        read["error"].is_object(),
        "expected reading the 17th stream's readable to reject (not wait for ever), got {read}"
    );
    assert!(
        !body["afterEnd"]["ok"].is_null(),
        "expected a new stream's first write to be taken after one codec ended, got {}",
        body["afterEnd"]
    );
    assert!(
        body["endError"].is_null(),
        "expected the sixteen to go on to their ends, got {body}"
    );
    assert_eq!(
        body["backs"], body["expected"],
        "expected the sixteen streams to end with the right bytes, got {body}"
    );
    assert_eq!(body["backs"].as_array().map(Vec::len), Some(16), "{body}");
    assert_serves_all(&vm, pid);
}

#[test]
fn a_codec_that_ended_or_was_cancelled_gives_its_place_back() {
    let vm = vm();
    let (status, body, _) = get(&vm, "/codecs?n=16");
    assert_eq!(status, 200, "{body}");
    assert!(
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r == "ok"),
        "expected 16 codecs to open, got {body}"
    );
    assert!(
        body["gaveBack"].as_str().unwrap().starts_with("ok"),
        "expected a codec ended to give its place back, got {}",
        body["gaveBack"]
    );
    assert_eq!(
        body["afterCancel"], "ok",
        "expected a cancelled codec to give its place back, got {body}"
    );
}

/// The answer's status and body (null for a request the platform ended) and
/// how much the program's memory rose.
fn kept(vm: &Vm, path: &str) -> (u16, Value, u64) {
    let pid = vm.pid();
    get(vm, "/text?kb=1");
    let ((status, body, took), grew) = rise(vm, || get(vm, path));
    eprintln!(
        "MEASURED {path}: status {status}, took {took:?}, rose {} MiB, {body}",
        grew / MIB
    );
    assert!(status == 200 || status == 500, "{path}: {status} {body}");
    assert!(blackbox::natives::alive(pid), "{path}: the program ended");
    (status, body, grew)
}

#[test]
fn keeping_ten_results_of_text_encoder_encode_of_8_mib_is_refused_before_the_ten_are_held() {
    let vm = vm();
    let (status, body, grew) = kept(&vm, "/encode-keep?mib=8&times=10");
    assert!(
        status == 500
            || (body["error"]["name"] == "RangeError" && body["kept"].as_u64().unwrap() < 10),
        "expected a RangeError before the ten were held, got {body}"
    );
    assert!(
        grew <= 128 * MIB,
        "expected memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
}

#[test]
fn keeping_ten_outputs_of_a_decompression_of_15_mib_is_refused_before_the_ten_are_held() {
    let vm = vm();
    let (status, body, grew) = kept(&vm, "/decode-keep?mib=15&times=10");
    assert!(
        status == 500 || (body["kept"].as_u64().unwrap() < 10 && !body["error"].is_null()),
        "expected an error (a RangeError) before the ten outputs were held, got {body}"
    );
    assert!(
        grew <= 128 * MIB,
        "expected memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
}

#[test]
fn keeping_ten_digests_of_8_mib_buffers_ends_in_a_refusal_and_holds_nothing_past_the_bound() {
    let vm = vm();
    let (status, body, grew) = kept(&vm, "/digest-keep?mib=8&times=10");
    // The buffers the code makes for the digest's input count too: 64 MiB for
    // the request.
    assert!(
        status == 500
            || body["error"]["name"] == "RangeError"
            || body["kept"].as_u64().unwrap() < 10,
        "expected the request's buffers to be bounded at 64 MiB, got {body}"
    );
    assert!(
        grew <= 128 * MIB,
        "expected memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
}

/// The program serves: the same process, a plain request to the hostile
/// Application and a request of another User to another Application.
fn assert_serves_all(vm: &Vm, pid: u32) {
    assert_eq!(vm.pid(), pid, "expected the same program");
    assert!(
        blackbox::natives::alive(pid),
        "expected the program (process {pid}) to be there"
    );
    if let Some(problem) = blackbox::natives::serves_problem_of(vm, "bounds") {
        panic!("expected the program to serve on: {problem}");
    }
    let panics = blackbox::natives::panic_lines(vm);
    assert!(panics.is_empty(), "panic in the log: {panics:?}");
}

// ---- A: a native that copies what it is given ----------------------------
//
// A view on a `WebAssembly.Memory` of 1,041 pages (about 65 MiB, just past
// the 64 MiB the contract names) is the largest any test here makes. Worst
// case while red: each native copies the view once (about 65 MiB, and a
// string or a buffer of that size made from it), one native after another in
// one program: well under the 768 MiB cap.

/// What a view of `pages` pages given to `case` ends in, as the answer's body
/// and how much the program's memory rose.
fn copy_problem(vm: &Vm, case: &str, pages: u64) -> Option<String> {
    let (status, body, _) = get(vm, &format!("/copy?case={case}&pages={pages}"));
    if status != 200 {
        return Some(format!("{case}: answered {status} {body}"));
    }
    if !body["noMemory"].is_null() {
        return Some(format!(
            "{case}: the engine refused a memory of {pages} pages: {body}"
        ));
    }
    let outcome = body["outcome"].as_str().unwrap_or("");
    if outcome != "threw" && outcome != "rejected" {
        return Some(format!(
            "{case}: expected a refusal for a view of {pages} pages, got {body}"
        ));
    }
    if body["name"] != "RangeError" {
        return Some(format!("{case}: expected a RangeError, got {body}"));
    }
    None
}

#[test]
fn a_view_just_past_64_mib_given_to_the_interfaces_that_copy_is_refused_with_a_range_error() {
    let vm = vm();
    let pid = vm.pid();
    get(&vm, "/text?kb=1");
    let (problems, grew) = rise(&vm, || {
        let mut problems = Vec::new();
        for case in [
            "digest",
            "sign",
            "verify",
            "verify-signature",
            "import",
            "decode",
            "compress",
            "decompress",
        ] {
            problems.extend(copy_problem(&vm, case, 1041));
        }
        problems
    });
    eprintln!("MEASURED copy interfaces: rose {} MiB", grew / MIB);
    assert!(
        problems.is_empty(),
        "expected a RangeError from each interface on a view of 1,041 pages:\n{}",
        problems.join("\n")
    );
    assert!(
        grew <= 128 * MIB,
        "expected the program's memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
    assert_serves_all(&vm, pid);
}

/// One request of the program, as it ended: its answer, or the reason it
/// has none (a limit the request ended at is told as that, with the reason
/// the program logged).
fn one_request(vm: &Vm, path: &str) -> Result<Value, String> {
    let r = vm
        .request("bounds", path)
        .as_user(&User::new("alice"))
        .timeout(Duration::from_secs(60))
        .try_send()
        .map_err(|e| format!("no answer: {e}"))?;
    if r.status != 200 {
        let records = vm.records_of(&r);
        let why: Vec<String> = records
            .uncaught()
            .iter()
            .map(|u| u["error"].to_string().chars().take(160).collect())
            .collect();
        return Err(format!("the request ended with {} ({why:?})", r.status));
    }
    Ok(serde_json::from_slice(r.body()).unwrap_or(Value::Null))
}

fn refused(outcome: &Value) -> bool {
    (outcome["outcome"] == "threw" || outcome["outcome"] == "rejected")
        && outcome["name"] == "RangeError"
}

/// Worst case while red: each request makes one view of 65 MiB and a native
/// copies it (and may make a 65 MiB string or buffer of it); one request at a
/// time, so under 300 MiB beside the program itself, below the 768 MiB cap.
#[test]
fn a_view_just_past_64_mib_given_to_the_natives_called_directly_is_refused_with_a_range_error() {
    let vm = vm();
    let pid = vm.pid();
    get(&vm, "/text?kb=1");
    let (problems, grew) = rise(&vm, || {
        let mut problems = Vec::new();
        for case in [
            "native-digest",
            "native-hmac-sign",
            "native-hmac-verify",
            "native-text-decode",
        ] {
            let base = format!("/copy?case={case}");
            let first = match one_request(&vm, &format!("{base}&order=0&pages=1")) {
                Ok(v) => v,
                Err(e) => {
                    problems.push(format!("{case}: {e}"));
                    continue;
                }
            };
            if first["native"].is_string() {
                // Not there (removed): nothing to copy.
                if first["native"] != "undefined" {
                    problems.push(format!("{case}: {first}"));
                }
                continue;
            }
            let count = first["count"].as_u64().unwrap_or(0);
            let mut valid = 0;
            for order in 0..count {
                // An order counts as reading the bytes when its result for the
                // right bytes of the role differs from its result for zeros.
                let good = one_request(&vm, &format!("{base}&order={order}&pages=1&probe=good"));
                let bad = one_request(&vm, &format!("{base}&order={order}&pages=1&probe=bad"));
                let (good, bad) = match (good, bad) {
                    (Ok(g), Ok(b)) => (g, b),
                    (Err(e), _) | (_, Err(e)) => {
                        problems.push(format!("{case} order {order} (small view): {e}"));
                        continue;
                    }
                };
                if good["outcome"] != "returned" || good["result"] == bad["result"] {
                    continue;
                }
                valid += 1;
                match one_request(&vm, &format!("{base}&order={order}&pages=1041")) {
                    Ok(big) if refused(&big) => {}
                    Ok(big) => problems.push(format!(
                        "{case} with arguments ({}): expected a RangeError, got {big}",
                        big["args"]
                    )),
                    Err(e) => {
                        problems.push(format!("{case} with arguments ({}): {e}", good["args"]))
                    }
                }
            }
            // The orders that read the view as bytes: digest (name, view); sign (name,
            // key, data) with the view as key or as data; verify with the view as key,
            // signature or data; textDecode (view).
            let at_least = match case {
                "native-hmac-sign" => 2,
                "native-hmac-verify" => 3,
                _ => 1,
            };
            if valid < at_least {
                problems.push(format!(
                    "{case}: found {valid} orders of arguments that read the view as bytes, expected at least {at_least}"
                ));
            }
        }
        for side in ["compress", "decompress"] {
            match one_request(&vm, &format!("/copy-ow-compression?side={side}&pages=1041")) {
                Ok(v) if v["outcome"] == "threw" && v["name"] == "RangeError" => {}
                Ok(v) => problems.push(format!(
                    "compressionPush ({side}): expected a RangeError, got {v}"
                )),
                Err(e) => problems.push(format!("compressionPush ({side}): {e}")),
            }
        }
        problems
    });
    eprintln!("MEASURED copy natives: rose {} MiB", grew / MIB);
    assert!(
        problems.is_empty(),
        "expected a RangeError from each native on a view of 1,041 pages:\n{}",
        problems.join("\n")
    );
    assert!(
        grew <= 128 * MIB,
        "expected the program's memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
    assert_serves_all(&vm, pid);
}

/// A view of 65 MiB put where a name belongs (an algorithm, a format, a label):
/// the contract bounds a name at 1 KiB, and a typed array there is not turned
/// into a string of its numbers. One request for each place. Worst case while
/// red: a string of the view's numbers is several hundred MiB for each
/// request; the 768 MiB cap ends the program, and the failure says so.
#[test]
fn a_view_just_past_64_mib_put_where_a_name_belongs_is_refused_and_nothing_is_copied() {
    let vm = vm();
    let pid = vm.pid();
    get(&vm, "/text?kb=1");
    let (problems, grew) = rise(&vm, || {
        let mut problems = Vec::new();
        let count = match one_request(&vm, "/name?i=9999&pages=1") {
            Ok(v) => v["count"].as_u64().unwrap_or(0),
            Err(e) => {
                problems.push(format!("counting the places: {e}"));
                0
            }
        };
        for i in 0..count {
            match one_request(&vm, &format!("/name?i={i}&pages=1041")) {
                Ok(v) => {
                    let name = v["name"].as_str().unwrap_or("");
                    let refused = (v["outcome"] == "threw" || v["outcome"] == "rejected")
                        && (name == "TypeError" || name == "RangeError");
                    if !refused {
                        problems.push(format!(
                            "{}: expected a TypeError or RangeError, got {v}",
                            v["label"]
                        ));
                    }
                }
                Err(e) => problems.push(format!("place {i}: {e}")),
            }
            if !blackbox::natives::alive(pid) {
                problems.push("THE PROGRAM WAS ENDED (by the rig's cap)".to_owned());
                break;
            }
        }
        problems
    });
    eprintln!("MEASURED names: rose {} MiB", grew / MIB);
    assert!(
        problems.is_empty(),
        "expected each call to refuse a view where a name belongs:\n{}",
        problems.join("\n")
    );
    assert!(
        grew <= 128 * MIB,
        "expected the program's memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
    assert_serves_all(&vm, pid);
}

/// Worst case while red: 56 MiB held and one copy of 32 MiB on top, about
/// 100 MiB: far below the 768 MiB cap.
#[test]
fn a_copy_counts_against_the_room_that_is_left_and_a_digest_that_fits_still_succeeds() {
    let vm = vm();
    let pid = vm.pid();
    get(&vm, "/text?kb=1");
    let ((status, body, took), grew) = rise(&vm, || get(&vm, "/room"));
    eprintln!(
        "MEASURED room: status {status}, took {took:?}, rose {} MiB, {body}",
        grew / MIB
    );
    assert_eq!(status, 200, "expected the request's own report: {body}");
    assert!(
        body["error"].is_null() && body["held"] == 3,
        "expected the code to hold 24 MiB of host-made buffers, got {body}"
    );
    // Either outcome can be right: a copy of 32 MiB onto 56 MiB held is refused
    // (88 MiB are past the bound), or the key is made without a counted copy.
    let import = &body["importKey"];
    assert!(
        import["outcome"] == "returned"
            || (import["outcome"] == "rejected" && import["name"] == "RangeError"),
        "expected importKey to succeed or reject with a RangeError, got {import}"
    );
    // A digest's result is 32 bytes and fits: it must succeed with the right value.
    assert!(
        body["digestError"].is_null(),
        "expected the digest to succeed, got {body}"
    );
    assert_eq!(
        body["digestAfter"], body["digestBefore"],
        "expected the same digest as before the buffers were held, got {body}"
    );
    assert!(
        grew <= 128 * MIB,
        "expected the program's memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
    assert_serves_all(&vm, pid);
}

#[test]
fn a_view_of_1_mib_on_a_wasm_memory_is_digested_like_the_same_bytes_in_an_ordinary_array() {
    let vm = vm();
    let (status, body, _) = get(&vm, "/copy-ok");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["same"], true, "expected the same digest, got {body}");
    assert_eq!(body["a"].as_str().unwrap().len(), 64, "{body}");
}

// ---- B: a value the host reads whole -------------------------------------

const READ_OPS: [&str; 9] = [
    "urlpattern-new",
    "urlpattern-base",
    "urlpattern-test",
    "urlpattern-exec",
    "urlpattern-test-base",
    "ow-parse",
    "ow-parse-base",
    "ow-process",
    "ow-process-base",
];

/// The operations of `__ow` that take an object (found by calling each with
/// `{}` and with a string: these two answer differently, `urlPatternParse`
/// and `urlPatternProcessInput`; `textEncode` and `textDecode` take strings
/// and buffers).
fn takes_an_object(op: &str) -> bool {
    op.starts_with("ow-")
}

/// Worst case while red: the host reads the value whole, as its own value
/// (a hundred thousand properties or numbers: tens to a few hundred MiB; an array of
/// length 2**32 - 1 read element by element could grow without bound, and
/// the rig ends the program at 768 MiB, which the test reports as the
/// program ended).
fn read_value(value: &str) {
    let vm = vm();
    let mut pid = vm.pid();
    let mut problems = Vec::new();
    get(&vm, "/text?kb=1");
    for op in READ_OPS {
        let ((status, body, took), grew) =
            rise(&vm, || get(&vm, &format!("/read?op={op}&value={value}")));
        eprintln!(
            "MEASURED read {op} {value}: status {status}, took {took:?}, rose {} MiB, {body}",
            grew / MIB
        );
        let mut why = Vec::new();
        if status != 200 {
            why.push(format!("answered {status}"));
        }
        if body["built"] != true {
            why.push(format!("the code could not build the value: {body}"));
        }
        if took >= Duration::from_secs(5) {
            why.push(format!("took {took:?}"));
        }
        if grew > 128 * MIB {
            why.push(format!("memory rose by {} MiB", grew / MIB));
        }
        if body["outcome"] == "threw" {
            let name = body["name"].as_str().unwrap_or("");
            if name != "TypeError" && name != "RangeError" {
                why.push(format!("threw {name}, not a TypeError or a RangeError"));
            }
        }
        if takes_an_object(op)
            && (value == "props" || value == "numbers")
            && body["outcome"] != "threw"
        {
            why.push(format!(
                "expected the operation of __ow that takes an object to throw for a value of 100,000 values (the bound is 65,536), got {body}"
            ));
        }
        if !blackbox::natives::alive(pid) {
            why.push("THE PROGRAM ENDED".to_owned());
            problems.push(format!("{op}: {}", why.join("; ")));
            break;
        }
        if let Some(problem) = blackbox::natives::serves_problem_of(&vm, "bounds") {
            why.push(format!("afterwards: {problem}"));
        }
        if !why.is_empty() {
            problems.push(format!("{op}: {}", why.join("; ")));
        }
        pid = vm.pid();
    }
    let panics = blackbox::natives::panic_lines(&vm);
    assert!(panics.is_empty(), "panic in the log: {panics:?}");
    assert!(
        problems.is_empty(),
        "expected each call with the {value} value to end well inside its limits:\n{}",
        problems.join("\n")
    );
}

#[test]
fn an_object_with_100_000_properties_given_to_url_pattern_and_the_natives_under_it_is_bounded() {
    read_value("props");
}

#[test]
fn an_array_of_length_2_pow_32_minus_1_given_to_url_pattern_and_the_natives_under_it_is_bounded() {
    read_value("sparse");
}

#[test]
fn an_array_of_100_000_numbers_given_to_url_pattern_and_the_natives_under_it_is_bounded() {
    read_value("numbers");
}

#[test]
fn an_object_nested_1_000_deep_with_100_properties_a_level_given_to_url_pattern_is_bounded() {
    read_value("deep");
}

#[test]
fn a_url_pattern_made_from_an_ordinary_init_still_matches() {
    let vm = vm();
    let (status, body, _) = get(&vm, "/urlpattern-ok");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["test"], true, "{body}");
    assert_eq!(body["miss"], false, "{body}");
    assert_eq!(body["b"], "1", "{body}");
}

// ---- E: only what is still held counts -------------------------------------

/// Worst case while red: a hundred buffers of 1 MiB that are counted and
/// never given back are refused at 64 MiB, so at most about 100 MiB of
/// them are made: under 768 MiB.
fn loop_case(path: &str) {
    let vm = vm();
    let pid = vm.pid();
    get(&vm, "/text?kb=1");
    let ((status, body, took), grew) = rise(&vm, || get(&vm, path));
    eprintln!(
        "MEASURED {path}: status {status}, took {took:?}, rose {} MiB, {body}",
        grew / MIB
    );
    assert_eq!(status, 200, "{path}: {body}");
    assert!(
        body["error"].is_null(),
        "expected every call to return when none of the results is kept, got {body}"
    );
    assert_eq!(body["n"], 100, "{path}: {body}");
    assert!(
        grew <= 128 * MIB,
        "expected the program's memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
    assert_serves_all(&vm, pid);
}

#[test]
fn a_loop_that_encodes_1_mib_a_hundred_times_and_keeps_none_is_served() {
    loop_case("/loop-encode");
}

#[test]
fn a_hundred_chunks_of_1_mib_written_through_a_compression_stream_and_dropped_are_served() {
    loop_case("/loop-compress");
}

/// Green today as far as this agent knows (not run): what the contract says.
#[test]
fn a_hundred_results_of_get_random_values_dropped_are_served() {
    loop_case("/loop-random");
}

/// Worst case while red: the code holds buffers up to the bound (about
/// 64 MiB) and the body of 4 MiB is held on top: under 768 MiB.
#[test]
fn a_body_read_while_the_buffers_are_full_arrives_whole_or_the_read_rejects_never_short_with_no_error()
 {
    let vm = vm();
    let pid = vm.pid();
    let posted: u64 = 4 * MIB;
    let payload = vec![b'z'; usize::try_from(posted).unwrap()];
    let ((status, body), grew) = rise(&vm, || {
        let r = vm
            .request("bounds", "/hold-then-read")
            .method("POST")
            .as_user(&User::new("alice"))
            .body(&payload)
            .timeout(Duration::from_secs(60))
            .try_send()
            .unwrap_or_else(|e| vm.fail(&format!("hold-then-read: no answer: {e}")));
        (
            r.status,
            serde_json::from_slice::<Value>(r.body()).unwrap_or(Value::Null),
        )
    });
    eprintln!(
        "MEASURED hold-then-read: status {status}, rose {} MiB, {body}",
        grew / MIB
    );
    assert_eq!(status, 200, "expected the request's own answer: {body}");
    assert!(
        body["heldMiB"].as_f64().unwrap_or(0.0) >= 56.0,
        "expected the code to hold buffers up to just under 64 MiB, got {body}"
    );
    let counted = body["counted"].as_u64().unwrap();
    let errored = body["error"].is_object();
    assert!(
        errored || (body["ended"] == true && counted == posted),
        "expected the body to be counted whole ({posted} bytes) or a read to reject, never done with {counted} bytes and no error: {body}"
    );
    assert!(
        grew <= 128 * MIB,
        "expected the program's memory to rise by no more than 128 MiB, it rose by {} MiB",
        grew / MIB
    );
    assert_serves_all(&vm, pid);
}

// A stored file's body read with the buffers full (the same sentence) is not
// written: it needs the Storage rig (a registered Resource, a Grant and an
// Application with a declared Storage Resource, `storage_stream_get.rs`),
// which is not cheap to add to a file whose programs run one at a time with
// a cap, and it cannot be tried here. Said in the report.

// ---- F: a TransformStream whose transform throws ---------------------------

fn transform(kind: &str) -> Value {
    let vm = vm();
    let pid = vm.pid();
    let (status, body, took) = get(&vm, &format!("/transform?kind={kind}"));
    assert_eq!(
        status, 200,
        "expected the request to answer 200 and not end at its time limit, got {status} {body}"
    );
    assert!(took < Duration::from_secs(4), "took {took:?}");
    assert_serves_all(&vm, pid);
    body
}

fn assert_boom(side: &Value, what: &str, body: &Value) {
    assert!(
        side["error"].is_object(),
        "expected {what} to reject (within a second), got {side} in {body}"
    );
    assert_eq!(side["error"]["message"], "boom", "{what}: {body}");
}

#[test]
fn a_transform_that_throws_rejects_the_write_and_the_read_with_its_error_within_a_second() {
    let body = transform("throws");
    assert_boom(&body["write"], "writer.write", &body);
    assert_boom(&body["read"], "reader.read", &body);
}

#[test]
fn a_transform_that_returns_a_rejected_promise_rejects_the_write_and_the_read_with_its_error() {
    let body = transform("rejects");
    assert_boom(&body["write"], "writer.write", &body);
    assert_boom(&body["read"], "reader.read", &body);
}

#[test]
fn a_transform_that_works_still_passes_its_chunks() {
    let body = transform("works");
    assert!(!body["write"]["ok"].is_null(), "{body}");
    assert!(!body["write2"]["ok"].is_null(), "{body}");
    assert_eq!(body["read"]["ok"]["value"], "A", "{body}");
    assert_eq!(body["read2"]["ok"]["value"], "B", "{body}");
}

// ---- a TextDecoder gives back the whole text ---------------------------------
//
// Honest cases, one program. Worst case while red: nothing grows (the texts
// are under 1 MiB); a case that gives back too little fails with its lengths.

fn decoded(vm: &Vm, case: &str) -> Value {
    let (status, body, _) = get(vm, &format!("/decode?case={case}"));
    assert_eq!(status, 200, "{case}: {body}");
    assert!(body["error"].is_null(), "{case}: {body}");
    body
}

fn cps(body: &Value) -> Vec<u32> {
    body["cps"]
        .as_array()
        .unwrap_or_else(|| panic!("expected code points, got {body}"))
        .iter()
        .map(|v| u32::try_from(v.as_u64().unwrap()).unwrap())
        .collect()
}

fn cps_of(text: &str) -> Vec<u32> {
    text.chars().map(u32::from).collect()
}

/// The summary the fixture makes: length, FNV of the code points, the last three.
fn summary(points: &[u32]) -> (u64, u32, Vec<u32>) {
    let mut h: u32 = 2_166_136_261;
    for cp in points {
        h = (h ^ cp).wrapping_mul(16_777_619);
    }
    let tail = points[points.len().saturating_sub(3)..].to_vec();
    (u64::try_from(points.len()).unwrap(), h, tail)
}

fn assert_summary(body: &Value, expected: &[u32], what: &str) {
    let (length, fnv, tail) = summary(expected);
    assert_eq!(
        body["length"], length,
        "{what}: expected {length} characters, got {body}"
    );
    assert_eq!(body["fnv"], fnv, "{what}: the text differs: {body}");
    assert_eq!(body["tail"], serde_json::json!(tail), "{what}: {body}");
}

#[test]
fn a_text_decoder_gives_back_the_whole_text_for_bytes_that_are_not_utf_8() {
    let vm = vm();
    assert_eq!(
        cps(&decoded(&vm, "ffff")),
        vec![0xFFFD; 4],
        "four 0xFF bytes"
    );
    assert_eq!(
        cps(&decoded(&vm, "pdf")),
        cps_of("%PDF binary \u{FFFD}\u{FFFD} through the SDK"),
        "a text with two bytes that are not UTF-8"
    );
    assert_eq!(
        cps(&decoded(&vm, "incomplete")),
        vec![0x61, 0xFFFD],
        "a final incomplete sequence gives one U+FFFD"
    );
}

#[test]
fn a_text_decoder_of_windows_1252_and_utf_16le_gives_every_character() {
    let vm = vm();
    let w = cps(&decoded(&vm, "windows-1252"));
    assert_eq!(w.len(), 128, "128 bytes are 128 characters: {w:?}");
    for (byte, expected) in [
        (0x80_usize, 0x20AC_u32),
        (0x82, 0x201A),
        (0x85, 0x2026),
        (0x99, 0x2122),
        (0xE9, 0xE9),
        (0xFF, 0xFF),
    ] {
        assert_eq!(w[byte - 0x80], expected, "byte {byte:#x}");
    }
    let u: Vec<u32> = (0..1000).map(|i| 0x4E00 + i).collect();
    assert_eq!(
        cps(&decoded(&vm, "utf-16le")),
        u,
        "1,000 CJK characters in UTF-16LE"
    );
}

#[test]
fn a_text_decoder_gives_back_a_long_text_across_every_64_kib_boundary() {
    let vm = vm();
    let three: Vec<u32> = (0..200_000_u32).map(|i| 0x4E00 + i % 1000).collect();
    assert_summary(
        &decoded(&vm, "three-byte"),
        &three,
        "200,000 three-byte characters",
    );
    let mut straddle = vec![0x61_u32; 65_534];
    straddle.push(0x1F600);
    straddle.extend(std::iter::repeat_n(0x62_u32, 70_000 - 65_534 - 4));
    assert_summary(
        &decoded(&vm, "straddle"),
        &straddle,
        "a four-byte character across byte 65,536",
    );
}

#[test]
fn a_text_decoder_fatal_bom_and_stream_options_hold() {
    let vm = vm();
    assert_eq!(decoded(&vm, "fatal-first")["threw"], "TypeError");
    assert_eq!(
        decoded(&vm, "fatal-late")["threw"],
        "TypeError",
        "an invalid byte after byte 100,000"
    );
    let bom = decoded(&vm, "bom");
    assert_eq!(
        cps(&serde_json::json!({ "cps": bom["dropped"] })),
        vec![0x61, 0x62]
    );
    assert_eq!(
        cps(&serde_json::json!({ "cps": bom["kept"] })),
        vec![0xFEFF, 0x61, 0x62]
    );
    let stream = decoded(&vm, "stream");
    assert_eq!(
        cps(&stream),
        vec![0x20AC],
        "a split character appears once: {stream}"
    );
}

// ---- what the code lets go is given back ------------------------------------

/// Worst case while red: nothing grows; the second call throws.
#[test]
fn what_the_code_lets_go_of_is_given_back_in_the_same_request() {
    let vm = vm();
    let (status, body, _) = get(&vm, "/release");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["first"]["name"], "RangeError",
        "expected 40 MiB held and 30 MiB more (70 > 64) to be refused, got {body}"
    );
    assert_eq!(
        body["second"]["length"],
        30 * MIB,
        "expected the same call to succeed once the 40 MiB were let go, got {body}"
    );
}

// ---- What is taken as a name (CONTRACT.md, "A native that copies what it is given") ----

/// One case of the fixture's `/names` route, or the problem of getting its answer
/// (a `500` is a problem: a name never ends a request).
fn name_case(vm: &Vm, case: &str, problems: &mut Vec<String>) -> Value {
    match one_request(vm, &format!("/names?case={case}")) {
        Ok(v) => v,
        Err(e) => {
            problems.push(format!("{case}: {e}"));
            Value::Null
        }
    }
}

fn threw_as(v: &Value, names: &[&str]) -> bool {
    v["outcome"] == "threw" && names.iter().any(|n| v["name"] == *n)
}

fn same_as_plain(case: &str, object: &Value, plain: &Value, key: &str, problems: &mut Vec<String>) {
    if object["outcome"] != "returned" || object[key] != plain[key] || plain[key].is_null() {
        problems.push(format!(
            "{case}: expected what the plain string gives ({key} {}), got {object}",
            plain[key]
        ));
    }
}

/// A `String` object, a label that is a number, a boolean, `null` or
/// `undefined`, and a `String` object of more than 1 KiB, each beside what the
/// plain string does in the same program. Worst case while red: a few KiB per
/// request (the longest name is 2,000 characters); nothing grows.
#[test]
fn a_string_object_is_a_name_as_the_string_it_holds_and_the_labels_are_as_the_standard_has_them() {
    let vm = vm();
    let pid = vm.pid();
    let mut problems = Vec::new();
    let mut case = |c: &str| name_case(&vm, c, &mut problems);

    // Plain strings first: what the objects are compared with.
    let gzip_plain = case("gzip-plain");
    let gzip_object = case("gzip-object");
    let decoder_plain = case("decoder-plain");
    let decoder_object = case("decoder-object");
    let d1252_plain = case("decoder-1252-plain");
    let d1252_object = case("decoder-1252-object");
    let digest_plain = case("digest-plain");
    let digest_object = case("digest-object");
    let digest_dict = case("digest-dict-object");
    let hmac_plain = case("hmac-plain");
    let hmac_name = case("hmac-name-object");
    let hmac_hash = case("hmac-hash-object");
    let null = case("decoder-null");
    let undefined = case("decoder-undefined");
    let none = case("decoder-none");
    let one = case("decoder-1");
    let truth = case("decoder-true");
    let long: Vec<(&str, Value, Value)> = [
        ("TextDecoder", "long-decoder-plain", "long-decoder-object"),
        (
            "CompressionStream",
            "long-compression-plain",
            "long-compression-object",
        ),
        ("digest", "long-digest-plain", "long-digest-object"),
    ]
    .iter()
    .map(|(what, plain, object)| (*what, case(plain), case(object)))
    .collect();

    // The plain strings do work (the baseline is sound).
    if gzip_plain["same"] != true || gzip_plain["magic"] != "1f8b" {
        problems.push(format!("baseline gzip-plain: {gzip_plain}"));
    }
    if hmac_plain["hex"].is_null() || digest_plain["hex"].is_null() {
        problems.push(format!("baseline: {hmac_plain} {digest_plain}"));
    }

    // new String(...) is the string it holds.
    if gzip_object["outcome"] != "returned"
        || gzip_object["same"] != true
        || gzip_object["magic"] != "1f8b"
    {
        problems.push(format!(
            "CompressionStream/DecompressionStream(new String(\"gzip\")): expected a gzip round trip that gives the text back, got {gzip_object}"
        ));
    }
    if decoder_object["outcome"] != "returned"
        || decoder_object["encoding"] != "utf-8"
        || decoder_object["text"] != decoder_plain["text"]
    {
        problems.push(format!(
            "TextDecoder(new String(\"utf-8\")): expected encoding utf-8 and the plain string's text {}, got {decoder_object}",
            decoder_plain["text"]
        ));
    }
    if d1252_object["outcome"] != "returned" || d1252_object["text"] != "\u{e9}" {
        problems.push(format!(
            "TextDecoder(new String(\"windows-1252\")) of byte 0xE9: expected \"\u{e9}\" (plain: {d1252_plain}), got {d1252_object}"
        ));
    }
    same_as_plain(
        "digest(new String(\"SHA-256\"), data)",
        &digest_object,
        &digest_plain,
        "hex",
        &mut problems,
    );

    // The contract does not name an algorithm's `name` or `hash` member that
    // is a String object: the same as the plain string, or a TypeError; never
    // a hang or a 500 (the route's 4 s wait and `one_request` say so).
    for (what, got, plain) in [
        (
            "digest({ name: new String(...) })",
            &digest_dict,
            &digest_plain,
        ),
        (
            "importKey HMAC { name: new String(...) }",
            &hmac_name,
            &hmac_plain,
        ),
        (
            "importKey HMAC { hash: new String(...) }",
            &hmac_hash,
            &hmac_plain,
        ),
    ] {
        if got["outcome"] == "returned" && got["hex"] == plain["hex"] {
            println!("MEASURED {what}: works as the plain string");
        } else if threw_as(got, &["TypeError"]) {
            println!("MEASURED {what}: TypeError");
        } else {
            problems.push(format!(
                "{what}: expected the plain string's result or a TypeError, got {got}"
            ));
        }
    }

    // The labels of an encoding, as the standard has them.
    for (what, got) in [("null", &null), ("1", &one), ("true", &truth)] {
        if !threw_as(got, &["RangeError"]) {
            problems.push(format!(
                "new TextDecoder({what}): expected a RangeError (no encoding has that label), got {got}"
            ));
        }
    }
    for (what, got) in [("undefined", &undefined), ("no argument", &none)] {
        if got["outcome"] != "returned" || got["encoding"] != "utf-8" {
            problems.push(format!(
                "new TextDecoder({what}): expected the encoding utf-8, got {got}"
            ));
        }
    }

    // More than 1 KiB where a name belongs.
    for (what, plain, object) in &long {
        if !threw_as(object, &["TypeError", "RangeError"]) {
            problems.push(format!(
                "{what}(new String(\"a\".repeat(2000))): expected a TypeError or RangeError, got {object} (the plain string of that length gives {plain})"
            ));
        }
    }

    assert!(
        problems.is_empty(),
        "expected a String object to be the string it holds, and the labels to be as the standard has them; {} did not:\n{}",
        problems.len(),
        problems.join("\n")
    );
    assert_serves(&vm, pid);
}

/// Any other object where a name belongs is a `TypeError` and the code's own
/// conversion is not run; a `String` object whose conversions the code
/// replaced (on the object, in a subclass, on `String.prototype`) is still the
/// string it holds and the replacement is not run. The cases that change
/// `String.prototype` are last. Worst case while red: the engine makes the
/// string a conversion asks for (a replaced `toString` here returns 1,000,000
/// characters, about 1 MB, once); nothing else grows.
#[test]
fn an_object_that_is_not_a_string_is_refused_as_a_name_and_the_code_s_conversions_are_never_run() {
    let vm = vm();
    let pid = vm.pid();
    let mut problems = Vec::new();
    let mut case = |c: &str| name_case(&vm, c, &mut problems);

    let refused: Vec<(&str, Value)> = [
        ("new TextDecoder({ toString })", "refuse-decoder-spy"),
        (
            "new CompressionStream({ toString })",
            "refuse-compression-spy",
        ),
        ("new TextDecoder([\"utf-8\"])", "refuse-decoder-array"),
        (
            "new CompressionStream(new Uint8Array(4))",
            "refuse-compression-view",
        ),
        (
            "crypto.subtle.digest({ toString }, data)",
            "refuse-digest-spy",
        ),
    ]
    .iter()
    .map(|(what, c)| (*what, case(c)))
    .collect();
    let replaced = case("replaced-conversions");
    let subclass = case("subclass");
    // Last: these change String.prototype for the rest of the program.
    let proto_value_of = case("proto-valueOf");
    let proto_to_string = case("proto-toString");

    for (what, got) in &refused {
        // The contract says "a `TypeError`" (a thrown one, or the promise's
        // rejection for digest).
        if !threw_as(got, &["TypeError"]) {
            problems.push(format!("{what}: expected a TypeError, got {got}"));
        }
        if got["n"] != 0 {
            problems.push(format!(
                "{what}: expected the object's own conversion not to run, it ran {} times",
                got["n"]
            ));
        }
    }
    for (what, got) in [
        (
            "a String object with its own toString and valueOf",
            &replaced,
        ),
        ("String.prototype.valueOf replaced", &proto_value_of),
        ("String.prototype.toString replaced", &proto_to_string),
    ] {
        if got["outcome"] != "returned" || got["same"] != true || got["magic"] != "1f8b" {
            problems.push(format!(
                "{what}: expected gzip (a round trip that gives the text back, header 1f8b), got {got}"
            ));
        }
        if got["n"] != 0 {
            problems.push(format!(
                "{what}: expected the replacement not to run, it ran {} times",
                got["n"]
            ));
        }
    }
    if subclass["outcome"] != "returned" || subclass["encoding"] != "utf-8" || subclass["n"] != 0 {
        problems.push(format!(
            "new TextDecoder(new S(\"utf-8\")) with S extends String: expected encoding utf-8 and no conversion run, got {subclass}"
        ));
    }

    assert!(
        problems.is_empty(),
        "expected a non-string object to be refused without its conversion run, and a String object to be read as the string it holds; {} did not:\n{}",
        problems.len(),
        problems.join("\n")
    );
    assert_serves(&vm, pid);
}
