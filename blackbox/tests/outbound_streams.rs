//! Bodies are streams in both directions (CONTRACT.md, "Outbound calls: What
//! Application code does"; "What an Application is handed"; "Storage: A file
//! is a handle"): an answer's body is a stream the host feeds in chunks of
//! at most 64 KiB, and `return fetch(url)` passes the bytes from the other
//! side to the client natively; `request.body` and a stored file's `body`
//! given as a call's `body` go from their source to the other side natively;
//! an answer's body put into Storage goes as it comes. Nothing of a body is in
//! the Application's memory: the program's resident memory, sampled while
//! 64 MiB passes, rises by far less.

use std::time::Duration;

use blackbox::body::{
    BodyEnd, CHUNK, Checksum, Framing, MIB, Raw, memory_of, pattern_block, peak_rss_during,
};
use blackbox::outbound::listed;
use blackbox::outbound::{
    APP, OPEN_LOOPBACK, Origin, Outbound, Reply, Setup, allow_on, assert_resolved,
    host_call_records, pattern_sha256,
};
use blackbox::people::{bob, wanda};
use blackbox::storage::{FILE_WRITERS, MARKETING, Place, Storage};
use serde_json::{Value, json};

/// 64 MiB, the size of the bodies that pass.
const BIG: u64 = 64 * MIB;

/// What the program's resident memory may rise by while 64 MiB passes: far
/// less than the body (about 4 MiB for a call under way, "Bounds").
const MEMORY_SLACK: u64 = 32 * MIB;

/// Passes one small answer first, so that what the program allocates the
/// first time is in the baseline; returns the resident memory then.
fn warm(o: &Outbound, origin: &Origin, route: &str) -> u64 {
    let response =
        o.vm.request(APP, &format!("{route}?url={}", origin.url("/warm")))
            .as_user(&bob())
            .send();
    response.expect_status(200);
    memory_of(o.vm.pid(), "VmRSS")
}

/// Reads the answer's body to its end, hashing it; (bytes, sha256, end).
fn checksum_of(raw: &mut Raw, within: Duration) -> (u64, String, BodyEnd) {
    let mut sha = Checksum::new();
    let mut total = 0_u64;
    let end = raw.drain_body(within, |piece| {
        sha.take(piece);
        total += u64::try_from(piece.len()).unwrap();
    });
    (total, sha.hex(), end)
}

#[test]
fn an_answer_of_64_mib_given_back_as_the_response_arrives_whole_without_entering_the_memory() {
    for route in ["/pass", "/pass-new"] {
        let (o, origin) = listed();
        origin.script(|seen| {
            if seen.path() == "/warm" {
                Reply::ok(b"warm").header("content-type", "text/plain")
            } else {
                Reply::new(200)
                    .header("content-type", "application/octet-stream")
                    .pattern(BIG)
            }
        });
        let before = warm(&o, &origin, route);
        let mut raw = Raw::connect(o.vm.address());
        raw.send_head(
            "GET",
            &format!("{route}?url={}", origin.url("/big")),
            &o.vm.host_of(APP),
            Some(&bob()),
            Framing::None,
            &[],
        );
        let ((head, (total, sha, end)), peak) = peak_rss_during(o.vm.pid(), || {
            let head = raw.read_head(Duration::from_secs(30));
            let body = checksum_of(&mut raw, Duration::from_secs(60));
            (head, body)
        });
        assert_eq!(head.status, 200, "{route}: {head:?}");
        assert_eq!(
            end,
            BodyEnd::Whole,
            "{route}: expected the whole body, got {end:?} after {total} bytes"
        );
        assert_eq!(total, BIG, "{route}: expected 64 MiB");
        assert_eq!(
            sha,
            pattern_sha256(BIG),
            "{route}: expected the bytes as the other side sent them"
        );
        eprintln!(
            "MEASURED streams {}: the program's memory rose by {} bytes ({} MiB)",
            std::thread::current().name().unwrap_or("test"),
            peak.saturating_sub(before),
            peak.saturating_sub(before) / MIB
        );
        assert!(
            peak.saturating_sub(before) < MEMORY_SLACK,
            "{route}: expected the program's memory to rise by far less than 64 MiB, it rose from {before} to {peak} bytes"
        );
    }
}

#[test]
fn request_body_of_64_mib_given_as_a_calls_body_arrives_whole_whatever_the_clients_framing() {
    for chunked in [false, true] {
        let (o, origin) = listed();
        origin.always(Reply::ok(b"received"));
        // A first small upload, for the baseline.
        let mut warm = Raw::connect(o.vm.address());
        let (head, _, _) = warm.exchange(
            "POST",
            &format!("/send-request-body?url={}", origin.url("/warm")),
            &o.vm.host_of(APP),
            Some(&bob()),
            Some(&pattern_block(CHUNK)),
            Duration::from_secs(20),
        );
        assert_eq!(head.status, 200, "{head:?}");
        let before = memory_of(o.vm.pid(), "VmRSS");
        let mut raw = Raw::connect(o.vm.address());
        raw.send_head(
            "POST",
            &format!(
                "/send-request-body?url={}&method=PUT&type=application/octet-stream",
                origin.url("/up")
            ),
            &o.vm.host_of(APP),
            Some(&bob()),
            if chunked {
                Framing::Chunked
            } else {
                Framing::Length(BIG)
            },
            &[("content-type", "application/octet-stream")],
        );
        let block = pattern_block(CHUNK);
        let (head, peak) = peak_rss_during(o.vm.pid(), || {
            for _ in 0..(BIG / u64::try_from(CHUNK).unwrap()) {
                if chunked {
                    raw.send_chunk(&block).unwrap();
                } else {
                    raw.write(&block).unwrap();
                }
            }
            if chunked {
                raw.finish_chunks().unwrap();
            }
            raw.read_head(Duration::from_secs(60))
        });
        assert_eq!(head.status, 200, "chunked {chunked}: {head:?}");
        let seen = origin
            .wait_requests(2, Duration::from_secs(30))
            .pop()
            .unwrap();
        assert_eq!(seen.method, "PUT", "{}", seen.describe());
        assert_eq!(seen.body_len, BIG, "chunked {chunked}: {}", seen.describe());
        assert_eq!(
            seen.body_sha256,
            pattern_sha256(BIG),
            "chunked {chunked}: expected the body as the client sent it"
        );
        assert!(seen.body_complete);
        assert_eq!(
            seen.header("content-type"),
            Some("application/octet-stream")
        );
        eprintln!(
            "MEASURED streams {}: the program's memory rose by {} bytes ({} MiB)",
            std::thread::current().name().unwrap_or("test"),
            peak.saturating_sub(before),
            peak.saturating_sub(before) / MIB
        );
        assert!(
            peak.saturating_sub(before) < MEMORY_SLACK,
            "chunked {chunked}: expected the program's memory to rise by far less than 64 MiB, it rose from {before} to {peak} bytes"
        );
    }
}

/// The program with Storage and outbound calls, `marketing` writable by the
/// writers, the fixture installed declaring it, and an origin listed.
struct WithStorage {
    s: Storage,
    origin: Origin,
    _setup: Setup,
}

fn with_storage() -> WithStorage {
    let setup = Setup::new(&OPEN_LOOPBACK);
    let place = Place::new("outbound");
    let root = place.root();
    let s = Storage::start_on(place, Some(&root), &setup.options);
    s.register(MARKETING);
    s.grant(MARKETING, FILE_WRITERS, "write");
    s.install(APP, "outbound.js", &[(MARKETING, "storage", "write")]);
    let origin = Origin::start(setup.cert().wire());
    allow_on(&s.vm, &origin.host());
    WithStorage {
        s,
        origin,
        _setup: setup,
    }
}

#[test]
fn a_stored_files_body_given_as_a_calls_body_goes_from_the_directory_to_the_other_side() {
    let w = with_storage();
    let len = 24 * MIB;
    let mut bytes = Vec::new();
    let block = pattern_block(CHUNK);
    while u64::try_from(bytes.len()).unwrap() < len {
        bytes.extend_from_slice(&block);
    }
    std::fs::write(w.s.dir(MARKETING).join("big.bin"), &bytes).unwrap();
    w.origin.always(Reply::ok(b"stored and sent"));
    let before = memory_of(w.s.vm.pid(), "VmRSS");
    let (response, peak) = peak_rss_during(w.s.vm.pid(), || {
        w.s.vm
            .request(APP, "/send-file")
            .as_user(&wanda().in_groups(&[FILE_WRITERS]))
            .method("POST")
            .json(&json!({
                "url": w.origin.url("/upload"), "method": "PUT",
                "resource": MARKETING, "key": "big.bin",
            }))
            .timeout(Duration::from_secs(60))
            .send()
    });
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_eq!(response.json()["status"], 200, "{}", response.describe());
    let seen = w.origin.the_request();
    assert_eq!(seen.method, "PUT");
    assert_eq!(
        seen.body_len,
        u64::try_from(bytes.len()).unwrap(),
        "{}",
        seen.describe()
    );
    assert_eq!(
        seen.body_sha256,
        blackbox::body::sha256_hex(&bytes),
        "{}",
        seen.describe()
    );
    eprintln!(
        "MEASURED streams {}: the program's memory rose by {} bytes ({} MiB)",
        std::thread::current().name().unwrap_or("test"),
        peak.saturating_sub(before),
        peak.saturating_sub(before) / MIB
    );
    assert!(
        peak.saturating_sub(before) < MEMORY_SLACK,
        "expected the file not to enter the memory: it rose from {before} to {peak} bytes"
    );
}

#[test]
fn an_answers_body_put_into_storage_lands_as_it_came_without_entering_the_memory() {
    let w = with_storage();
    let len = 24 * MIB;
    w.origin.always(Reply::new(200).pattern(len));
    let before = memory_of(w.s.vm.pid(), "VmRSS");
    let (response, peak) = peak_rss_during(w.s.vm.pid(), || {
        w.s.vm
            .request(APP, "/put-answer")
            .as_user(&wanda().in_groups(&[FILE_WRITERS]))
            .method("POST")
            .json(&json!({
                "url": w.origin.url("/download"), "resource": MARKETING, "key": "from-outside.bin",
            }))
            .timeout(Duration::from_secs(60))
            .send()
    });
    assert_eq!(response.status, 200, "{}", response.describe());
    let report = response.json();
    assert!(
        report["put"]["ok"].is_object(),
        "expected the put to land, got {report}"
    );
    let landed = std::fs::read(w.s.dir(MARKETING).join("from-outside.bin")).unwrap();
    assert_eq!(u64::try_from(landed.len()).unwrap(), len, "{report}");
    assert_eq!(
        blackbox::body::sha256_hex(&landed),
        pattern_sha256(len),
        "expected the file to hold the answer's bytes"
    );
    eprintln!(
        "MEASURED streams {}: the program's memory rose by {} bytes ({} MiB)",
        std::thread::current().name().unwrap_or("test"),
        peak.saturating_sub(before),
        peak.saturating_sub(before) / MIB
    );
    assert!(
        peak.saturating_sub(before) < MEMORY_SLACK,
        "expected the answer not to enter the memory: it rose from {before} to {peak} bytes"
    );
}

#[test]
fn an_answers_body_read_by_the_code_comes_in_chunks_of_at_most_64_kib() {
    let (o, origin) = listed();
    origin.always(Reply::new(200).pattern(2 * MIB));
    let report = o.call(&json!({ "url": origin.url("/chunks") }));
    assert_resolved(&report, 200, "a body of 2 MiB");
    let answer = &report["resolved"];
    assert_eq!(answer["length"].as_u64(), Some(2 * MIB), "{report}");
    assert!(
        answer["maxChunk"].as_u64().unwrap() <= 64 * 1024,
        "expected chunks of at most 64 KiB, got {report}"
    );
    assert!(answer["chunks"].as_u64().unwrap() >= 32, "{report}");
    assert_eq!(answer["bodyIsStream"], true, "{report}");
}

#[test]
fn a_body_read_to_its_end_and_named_to_a_call_again_sends_nothing_of_another_body() {
    // Worst case: two files of 100 KiB, one answer of 100 KiB, two calls.
    let small = 100 * 1024;
    for source in ["file", "answer"] {
        let w = with_storage();
        let a = vec![b'A'; small];
        std::fs::write(w.s.dir(MARKETING).join("a"), &a).unwrap();
        std::fs::write(w.s.dir(MARKETING).join("b"), vec![b'B'; small]).unwrap();
        w.origin.script(move |seen| {
            if seen.path() == "/first" {
                Reply::ok(&vec![b'A'; 100 * 1024])
                    .header("content-type", "application/octet-stream")
            } else {
                Reply::ok(b"received")
            }
        });
        let response =
            w.s.vm
                .request(APP, "/send-drained")
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .method("POST")
                .json(&json!({
                    "url": w.origin.url(""), "resource": MARKETING, "source": source,
                }))
                .timeout(Duration::from_secs(45))
                .send();
        assert_eq!(response.status, 200, "{source}: {}", response.describe());
        let report = response.json();
        println!("MEASURED {source}: the call named a drained body: {report}");
        let uploads: Vec<_> = w
            .origin
            .requests()
            .into_iter()
            .filter(|seen| seen.path() == "/upload")
            .collect();
        for seen in &uploads {
            assert!(
                !seen.body_head.contains(&b'B'),
                "{source}: expected the server to receive no byte of `b`, {}",
                seen.describe()
            );
        }
        let b_read = &report["bRead"];
        assert!(
            b_read["length"] == small && b_read["bs"] == small && b_read["others"] == 0,
            "{source}: expected `b`'s body, held unread beside, to read whole afterwards, got {report}"
        );
    }
}

/// One request of `/order`: the answer the code got and the `host-call`
/// record's `operation`, `outcome`, `reason` and `host` (null when there is
/// none). Pushes a problem and answers nulls when the request is not 200.
fn order(
    w: &WithStorage,
    host: &Origin,
    kind: &str,
    marker: &Value,
    case: &str,
    problems: &mut Vec<String>,
) -> (Value, Value) {
    let response =
        w.s.vm
            .request(APP, "/order")
            .as_user(&wanda().in_groups(&[FILE_WRITERS]))
            .method("POST")
            .json(&json!({
                "url": host.url(""), "resource": MARKETING, "kind": kind, "marker": marker,
            }))
            .timeout(Duration::from_secs(45))
            .send();
    if response.status != 200 {
        problems.push(format!(
            "{case}: expected the request answered 200, got {}",
            response.describe()
        ));
        return (Value::Null, Value::Null);
    }
    let answer = response.json()["answer"].clone();
    let records = host_call_records(&w.s.vm, &response);
    let record = records.first().map_or(Value::Null, |r| {
        json!({
            "operation": r["operation"], "outcome": r["outcome"],
            "reason": r["reason"], "host": r["host"],
        })
    });
    println!(
        "MEASURED {case}: answer {answer}; record {record} ({} record(s))",
        records.len()
    );
    (answer, record)
}

/// Pushes a problem unless the two cases were answered alike.
fn same(
    case: &str,
    reference: &str,
    got: &(Value, Value),
    want: &(Value, Value),
    problems: &mut Vec<String>,
) {
    if got != want {
        problems.push(format!(
            "{case}: expected the answer and the record of {reference}\n  want {} / {}\n  got  {} / {}",
            want.0, want.1, got.0, got.1
        ));
    }
}

#[test]
fn what_a_call_answers_does_not_depend_on_a_body_that_cannot_be_sent() {
    // Worst case: one file of 1 KiB, two origins, 14 requests of one small
    // call each.
    let w = with_storage();
    std::fs::write(w.s.dir(MARKETING).join("a"), vec![b'A'; 1024]).unwrap();
    let unlisted = Origin::start(w._setup.cert().wire());
    unlisted.always(Reply::ok(b"unlisted"));
    w.origin.always(Reply::ok(b"received"));
    let mut problems = Vec::new();
    let none = Value::Null;

    // A host that is not on the list: the refusal comes before the body.
    let reference = order(
        &w,
        &unlisted,
        "string",
        &none,
        "refused, string",
        &mut problems,
    );
    for kind in ["drained", "cancelled"] {
        let case = format!("refused, body {kind}");
        let got = order(&w, &unlisted, kind, &none, &case, &mut problems);
        same(&case, "a string body", &got, &reference, &mut problems);
    }
    for marker in [
        json!({ "$native": 7 }),
        json!({ "$pumped": 7 }),
        json!({ "$unknown": true }),
        json!({ "$unknown": 7 }),
    ] {
        // Measured, not compared: the binding answers in its own shape.
        order(
            &w,
            &unlisted,
            "hand",
            &marker,
            &format!("refused, hand {marker}"),
            &mut problems,
        );
    }

    // A host on the list: an unusable body is one answer, however it became so.
    let a1 = order(
        &w,
        &w.origin,
        "hand",
        &json!({ "$native": 9999 }),
        "allowed, hand $native 9999",
        &mut problems,
    );
    let drained = order(
        &w,
        &w.origin,
        "drained",
        &none,
        "allowed, body drained",
        &mut problems,
    );
    println!(
        "MEASURED allowed: hand-written {} / {}; drained {} / {}",
        a1.0, a1.1, drained.0, drained.1
    );
    for part in ["outcome", "reason", "host"] {
        if drained.1[part] != a1.1[part] {
            problems.push(format!(
                "allowed, body drained: expected the record's `{part}` of the hand-written marker's ({}), got {}",
                a1.1[part], drained.1[part]
            ));
        }
    }
    // The fault itself: the binding's raw `resolved.error` against `fetch`'s
    // `rejected.failure`; both are { kind, message }.
    let fault_hand = &a1.0["resolved"]["error"];
    let fault_drained = &drained.0["rejected"]["failure"];
    let (kind, message) = (&fault_drained["kind"], &fault_drained["message"]);
    if fault_hand != fault_drained {
        problems.push(format!(
            "allowed, body drained: expected the fault of the hand-written marker's ({fault_hand}), got {fault_drained}"
        ));
    }
    if kind != "malformed" || message != "`body` names a stream that is not one of this request's" {
        problems.push(format!(
            "allowed, body drained: expected kind `malformed` and the message \"`body` names a stream that is not one of this request's\", got {fault_drained}"
        ));
    }
    for marker in [json!({ "$unknown": true }), json!({ "$unknown": 7 })] {
        order(
            &w,
            &w.origin,
            "hand",
            &marker,
            &format!("allowed, hand {marker}"),
            &mut problems,
        );
    }

    // Nothing reached the unlisted host, and nothing of the file went anywhere.
    if !unlisted.requests().is_empty() {
        problems.push(format!(
            "expected nothing to reach the unlisted host, got {:?}",
            unlisted
                .requests()
                .iter()
                .map(|r| r.describe())
                .collect::<Vec<_>>()
        ));
    }
    for seen in w.origin.requests() {
        if seen.body_head.contains(&b'A') {
            problems.push(format!(
                "expected no byte of the file to reach the listed host, got {}",
                seen.describe()
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

// ---- A marker of two keys, and a body named a second time ------------------
//
// What the program answers today, which the split of the runner must keep.
// Worst case of each test while red: a file of 100 KiB or a request of
// 5,000 bytes, at most 28 small calls, one request each.

const REQUEST_BYTES: usize = 5000;

fn spec_path(path: &str, spec: &Value) -> String {
    format!(
        "{path}?spec={}",
        blackbox::outbound::segment(&spec.to_string())
    )
}

#[test]
fn a_marker_of_two_keys_given_to_a_call_is_refused_alike_whether_its_stream_was_begun_or_not() {
    let w = with_storage();
    std::fs::write(w.s.dir(MARKETING).join("a"), vec![b'A'; 100 * 1024]).unwrap();
    w.origin.always(Reply::ok(b"received"));
    let request_bytes = vec![b'R'; REQUEST_BYTES];
    let mut problems = Vec::new();
    for source in ["request", "file"] {
        for variant in ["pumped", "same", "length", "extra"] {
            let mut runs: Vec<(&str, Value, Value)> = Vec::new();
            for (run, read, reference) in [
                ("unread", false, false),
                ("begun", true, false),
                ("nothing", false, true),
            ] {
                let spec = json!({
                    "source": source, "resource": MARKETING, "url": w.origin.url(""),
                    "variant": variant, "read": read, "ref": reference,
                });
                let response =
                    w.s.vm
                        .request(APP, &spec_path("/hand-two-keys", &spec))
                        .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                        .method("POST")
                        .body(&request_bytes)
                        .timeout(Duration::from_secs(45))
                        .send();
                if response.status != 200 {
                    problems.push(format!(
                        "{source}/{variant}/{run}: expected the request answered 200, got {}",
                        response.describe()
                    ));
                    continue;
                }
                let report = response.json();
                if report["noId"] == true {
                    println!(
                        "MEASURED {source}/{variant}/{run}: the stream has no `_nativeStreamId`"
                    );
                    if source == "request" {
                        problems.push(format!(
                            "{source}/{variant}/{run}: expected the request's body to have a number"
                        ));
                    }
                    break;
                }
                let records: Vec<Value> = host_call_records(&w.s.vm, &response)
                    .iter()
                    .map(|r| {
                        json!({
                            "operation": r["operation"], "outcome": r["outcome"],
                            "reason": r["reason"], "host": r["host"],
                        })
                    })
                    .collect();
                println!(
                    "MEASURED {source}/{variant}/{run}: answer {}; host-calls {}",
                    report["answer"],
                    Value::Array(records.clone())
                );
                runs.push((run, report["answer"].clone(), Value::Array(records)));
            }
            if let Some((first_run, answer, records)) = runs.first() {
                for (run, other, other_records) in &runs[1..] {
                    if other != answer {
                        problems.push(format!(
                            "{source}/{variant}: expected the answer for `{run}` ({other}) to be the answer for `{first_run}` ({answer})"
                        ));
                    }
                    if other_records != records {
                        problems.push(format!(
                            "{source}/{variant}: expected the host-call records for `{run}` ({other_records}) to be those for `{first_run}` ({records})"
                        ));
                    }
                }
                if !answer["resolved"]["ok"].is_null() || answer["timeout"] == true {
                    problems.push(format!(
                        "{source}/{variant}: expected the marker refused, got {answer}"
                    ));
                }
            }
        }
    }
    if !w.origin.requests().is_empty() {
        problems.push(format!(
            "expected nothing sent, the origin saw {} request(s)",
            w.origin.requests().len()
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

const ALREADY_CALL: &str =
    "`body` is a stream that was already given to another call of this request";
const NOT_ONE: &str = "`body` names a stream that is not one of this request's";

/// The fault of a call by hand (`resolved.error`) or of a `fetch`
/// (`rejected.failure`), as { kind, message }; null when there is none.
fn fault_of(answer: &Value) -> Value {
    if answer["resolved"]["error"].is_object() {
        answer["resolved"]["error"].clone()
    } else {
        answer["rejected"]["failure"].clone()
    }
}

#[test]
fn a_body_sent_by_its_stream_and_named_again_by_its_number_by_hand_is_not_sent_a_second_time() {
    let w = with_storage();
    let file = vec![b'A'; 100 * 1024];
    std::fs::write(w.s.dir(MARKETING).join("a"), &file).unwrap();
    w.origin.always(Reply::ok(b"received"));
    let request_bytes = vec![b'R'; REQUEST_BYTES];
    let mut problems = Vec::new();
    // (source, own bytes, read, the fault of the first call, of the second
    // and of the one naming 9999: None is a call that went through)
    let cases = [
        (
            "request",
            &request_bytes,
            "none",
            [None, Some(ALREADY_CALL), Some(NOT_ONE)],
        ),
        (
            "request",
            &request_bytes,
            "end",
            [Some(ALREADY_CALL), Some(ALREADY_CALL), Some(NOT_ONE)],
        ),
        ("file", &file, "none", [None, Some(NOT_ONE), Some(NOT_ONE)]),
        (
            "file",
            &file,
            "end",
            [Some(NOT_ONE), Some(NOT_ONE), Some(NOT_ONE)],
        ),
    ];
    for (source, own, read, expected) in cases {
        let case = format!("{source}, read {read}");
        let before = w.origin.requests().len();
        let spec = json!({
            "source": source, "resource": MARKETING, "url": w.origin.url(""), "read": read,
        });
        let response =
            w.s.vm
                .request(APP, &spec_path("/given-twice", &spec))
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .method("POST")
                .body(&request_bytes)
                .timeout(Duration::from_secs(45))
                .send();
        if response.status != 200 {
            problems.push(format!(
                "{case}: expected the request answered 200, got {}",
                response.describe()
            ));
            continue;
        }
        let report = response.json();
        if report["noId"] == true {
            if source == "request" {
                problems.push(format!(
                    "{case}: expected the request's body to have a number"
                ));
            }
            continue;
        }
        for (name, want) in ["first", "second", "nothing"].into_iter().zip(expected) {
            let fault = fault_of(&report[name]);
            match want {
                Some(message) => {
                    if fault["kind"] != "malformed" || fault["message"] != message {
                        problems.push(format!(
                            "{case}: expected the {name} call `malformed` with {message:?}, got {}",
                            report[name]
                        ));
                    }
                }
                None => {
                    if report[name]["status"] != 200 {
                        problems.push(format!(
                            "{case}: expected the {name} call answered 200, got {}",
                            report[name]
                        ));
                    }
                }
            }
        }
        let seen: Vec<_> = w.origin.requests().into_iter().skip(before).collect();
        let own_sha = blackbox::body::sha256_hex(own);
        for request in &seen {
            if request.path() != "/first" || request.body_sha256 != own_sha {
                problems.push(format!(
                    "{case}: expected nothing sent but the first call's whole body, got {}",
                    request.describe()
                ));
            }
        }
        if seen.len() != usize::from(read == "none") {
            problems.push(format!(
                "{case}: expected {} call(s) to reach the origin, {} did",
                usize::from(read == "none"),
                seen.len()
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

// ---- What a refused call does to the body it was given ----------------------
//
// Pins what the program does today, which the split of the runner must keep
// (see the same section of storage_stream_put.rs). Worst case: a file of
// 100 KiB, 24 requests of one or two calls.

const HEAD_OF_ALL: &str = "000102030405060708090a0b0c0d0e0f";
const HEAD_AFTER_FIRST_CHUNK: &str = "191a1b1c1d1e1f202122232425262728";

/// What the code reads afterwards from the stream a refused call was given
/// (main's behaviour): (bytes, first 16 as hex, words in the error, locked).
/// A body the host feeds is as it was; a stream the code made is locked when
/// the refusal came from `locks` (the Resource, the host), else empty.
fn expected_after(
    source: &str,
    state: &str,
    locks: bool,
) -> (usize, &'static str, Option<&'static str>, bool) {
    match (source, state) {
        ("request", "unread") => (5000, HEAD_OF_ALL, None, false),
        ("request", _) => (0, "", None, false),
        ("file", "unread") => (102_400, HEAD_OF_ALL, None, false),
        ("file", _) => (36_864, HEAD_AFTER_FIRST_CHUNK, None, false),
        (_, _) if locks => (0, "", Some("ReadableStream is locked to a reader"), true),
        _ => (0, "", None, false),
    }
}

/// Pushes a problem naming the case unless the two are equal.
fn expect_eq(case: &str, what: &str, expected: &Value, got: &Value, problems: &mut Vec<String>) {
    if expected != got {
        problems.push(format!("{case}: {what}: expected {expected}, got {got}"));
    }
}

/// Pushes a problem unless the text of `got` holds `words`.
fn expect_words(case: &str, what: &str, words: &str, got: &Value, problems: &mut Vec<String>) {
    if !got.as_str().is_some_and(|text| text.contains(words)) {
        problems.push(format!(
            "{case}: {what}: expected words {words:?}, got {got}"
        ));
    }
}

/// Checks what the code read after the refusal.
fn check_after(
    case: &str,
    report: &Value,
    expected: (usize, &str, Option<&str>, bool),
    problems: &mut Vec<String>,
) {
    let after = &report["afterwards"];
    expect_eq(
        case,
        "bytes read",
        &json!(expected.0),
        &after["bytes"],
        problems,
    );
    expect_eq(
        case,
        "first 16 bytes",
        &json!(expected.1),
        &after["firstBytes"],
        problems,
    );
    match expected.2 {
        None => expect_eq(case, "error", &Value::Null, &after["error"], problems),
        Some(words) => expect_words(case, "error", words, &after["error"], problems),
    }
    expect_eq(
        case,
        "locked",
        &json!(expected.3),
        &after["locked"],
        problems,
    );
    expect_eq(
        case,
        "locked before",
        &json!(expected.3),
        &after["lockedBefore"],
        problems,
    );
}

fn pattern_of(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

#[test]
fn a_refused_call_leaves_the_body_it_was_given_as_it_was() {
    let w = with_storage();
    let file = pattern_of(100 * 1024);
    std::fs::write(w.s.dir(MARKETING).join("a"), &file).unwrap();
    w.origin.always(Reply::ok(b"received"));
    let unlisted = Origin::start(w._setup.cert().wire());
    unlisted.always(Reply::ok(b"unlisted"));
    let request_bytes = pattern_of(REQUEST_BYTES);
    let mut problems = Vec::new();
    for source in ["request", "file", "own"] {
        for state in ["unread", "begun"] {
            for refuse in ["host", "url"] {
                for then in ["read", "put"] {
                    let case = format!("call {source}/{state}/refused {refuse}/then {then}");
                    let before = w.origin.requests().len();
                    let spec = json!({
                        "source": source, "state": state, "refuse": refuse, "then": then,
                        "resource": MARKETING, "url": w.origin.url(""), "bad": unlisted.url(""),
                    });
                    let response =
                        w.s.vm
                            .request(APP, &spec_path("/refused-then", &spec))
                            .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                            .method("POST")
                            .body(&request_bytes)
                            .timeout(Duration::from_secs(45))
                            .send();
                    if response.status != 200 {
                        problems.push(format!(
                            "{case}: expected the request answered 200, got {}",
                            response.describe()
                        ));
                        continue;
                    }
                    let report = response.json();
                    let reason = if refuse == "host" {
                        "host-not-listed"
                    } else {
                        "not-https"
                    };
                    expect_eq(
                        &case,
                        "refusal reason",
                        &json!(reason),
                        &report["refusedAnswer"]["rejected"]["refused"]["refusal"]["reason"],
                        &mut problems,
                    );
                    let locks = refuse == "host";
                    if then == "read" {
                        check_after(
                            &case,
                            &report,
                            expected_after(source, state, locks),
                            &mut problems,
                        );
                    } else {
                        let message = &report["second"]["rejected"]["message"];
                        if source == "own" {
                            expect_words(
                                &case,
                                "second call",
                                "the body is a stream that was read or is locked",
                                message,
                                &mut problems,
                            );
                            expect_eq(
                                &case,
                                "locked after",
                                &json!(locks),
                                &report["lockedAfter"],
                                &mut problems,
                            );
                        } else {
                            expect_eq(
                                &case,
                                "second call's message",
                                &json!("Cannot redefine property: cancel"),
                                message,
                                &mut problems,
                            );
                            expect_eq(
                                &case,
                                "locked after",
                                &json!(false),
                                &report["lockedAfter"],
                                &mut problems,
                            );
                        }
                    }
                    let received = w.origin.requests().len() - before;
                    if received != 0 || !unlisted.requests().is_empty() {
                        problems.push(format!(
                            "{case}: expected nothing to reach either host, the listed host saw {received} and the unlisted {}",
                            unlisted.requests().len()
                        ));
                    }
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

// ---- A large stream given to a call that is refused ------------------------
//
// CONTRACT.md, "A stream given to a call that is refused is the call's all
// the same": a stream of the code's own is locked after a refusal with an
// Operation log entry whatever its size, and a refusal known before anything
// is taken cancels it, unlocked, and takes nothing more. The small stream (5 chunks) is pinned above;
// this is the one of 64 chunks of 64 KiB.
// Worst case while red: the code makes 4 MiB in chunks of 64 KiB, and the
// second call, which today takes the stream, sends those 4 MiB to the listed
// origin; four requests, one at a time.

const LARGE_CHUNKS: usize = 64;
const LARGE_CHUNK_BYTES: usize = 64 * 1024;

/// How often the source's `pull` may have been called by the end of the
/// request after a refusal that locks: far below the stream's 64 chunks.
/// What the platform took before the refusal came is its own matter (the
/// contract: "It does not depend on how much of the stream the platform had
/// taken"; 17 pulls today, read in this session); nothing of the stream
/// reaches any host, so after the refusal nothing more is taken (at most one
/// pull more, the stream refilling its queue). The exact numbers are the
/// platform's; these bounds (half the stream, one pull) only say it is not
/// read on to its end.
const MOST_PULLS_BY_THE_END: u64 = 32;
const MOST_PULLS_AFTER_THE_REFUSAL: u64 = 1;

#[test]
fn a_large_stream_of_the_codes_own_given_to_a_call_refused_for_its_host_is_locked_and_sent_nowhere()
{
    let w = with_storage();
    w.origin.always(Reply::ok(b"received"));
    let unlisted = Origin::start(w._setup.cert().wire());
    unlisted.always(Reply::ok(b"unlisted"));
    let mut problems = Vec::new();
    for state in ["unread", "begun"] {
        let case = format!("own stream of 64 x 64 KiB/{state}/refused host");
        let before = w.origin.requests().len();
        let spec = json!({
            "state": state, "refuse": "host", "then": "put",
            "chunks": LARGE_CHUNKS, "chunkBytes": LARGE_CHUNK_BYTES,
            "url": w.origin.url(""), "bad": unlisted.url(""),
        });
        let response =
            w.s.vm
                .request(APP, &spec_path("/refused-large", &spec))
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .method("POST")
                .timeout(Duration::from_secs(60))
                .send();
        if response.status != 200 {
            problems.push(format!(
                "{case}: expected the request answered 200, got {}",
                response.describe()
            ));
            continue;
        }
        let report = response.json();
        expect_eq(
            &case,
            "refusal reason",
            &json!("host-not-listed"),
            &report["refusedAnswer"]["rejected"]["refused"]["refusal"]["reason"],
            &mut problems,
        );
        expect_eq(
            &case,
            "locked after",
            &json!(true),
            &report["lockedAfter"],
            &mut problems,
        );
        expect_words(
            &case,
            "second call",
            "the body is a stream that was read or is locked",
            &report["second"]["rejected"]["message"],
            &mut problems,
        );
        expect_eq(
            &case,
            "second call's error",
            &json!("TypeError"),
            &report["second"]["rejected"]["name"],
            &mut problems,
        );
        check_after(
            &case,
            &report,
            expected_after("own", state, true),
            &mut problems,
        );
        match (
            report["pulledAtRefusal"].as_u64(),
            report["pulledAtEnd"].as_u64(),
        ) {
            (Some(at_refusal), Some(at_end))
                if at_end <= MOST_PULLS_BY_THE_END
                    && at_end <= at_refusal + MOST_PULLS_AFTER_THE_REFUSAL => {}
            _ => problems.push(format!(
                "{case}: expected the source pulled at most {MOST_PULLS_BY_THE_END} times by the end and at most {MOST_PULLS_AFTER_THE_REFUSAL} more after the refusal, got {} by the end and {} at the refusal",
                report["pulledAtEnd"], report["pulledAtRefusal"]
            )),
        }
        let received = w.origin.requests().len() - before;
        if received != 0 || !unlisted.requests().is_empty() {
            problems.push(format!(
                "{case}: expected nothing to reach either host, the listed host saw {received} and the unlisted {}",
                unlisted.requests().len()
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_large_stream_of_the_codes_own_given_to_a_call_that_is_not_https_is_cancelled_and_not_taken_from()
 {
    let w = with_storage();
    w.origin.always(Reply::ok(b"received"));
    let mut problems = Vec::new();
    for state in ["unread", "begun"] {
        let case = format!("own stream of 64 x 64 KiB/{state}/not https");
        let spec = json!({
            "state": state, "refuse": "url", "then": "read",
            "chunks": LARGE_CHUNKS, "chunkBytes": LARGE_CHUNK_BYTES,
            "url": w.origin.url(""), "bad": w.origin.url(""),
        });
        let response =
            w.s.vm
                .request(APP, &spec_path("/refused-large", &spec))
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .method("POST")
                .timeout(Duration::from_secs(60))
                .send();
        if response.status != 200 {
            problems.push(format!(
                "{case}: expected the request answered 200, got {}",
                response.describe()
            ));
            continue;
        }
        let report = response.json();
        expect_eq(
            &case,
            "refusal reason",
            &json!("not-https"),
            &report["refusedAnswer"]["rejected"]["refused"]["refusal"]["reason"],
            &mut problems,
        );
        expect_eq(
            &case,
            "locked after",
            &json!(false),
            &report["lockedAfter"],
            &mut problems,
        );
        // The refusal cancels the stream: a read of it ends at once with no
        // bytes and no error, and it is not locked.
        check_after(&case, &report, (0, "", None, false), &mut problems);
        // How often the source was pulled before the refusal is the
        // platform's (and the stream's own); after it, nothing more is taken.
        match (
            report["pulledAtRefusal"].as_u64(),
            report["pulledAtEnd"].as_u64(),
        ) {
            (Some(at_refusal), Some(at_end)) if at_end == at_refusal => {}
            _ => problems.push(format!(
                "{case}: expected no pull after the refusal, got {} at the refusal and {} by the end",
                report["pulledAtRefusal"], report["pulledAtEnd"]
            )),
        }
    }
    if !w.origin.requests().is_empty() {
        problems.push(format!(
            "expected nothing to reach the origin, it saw {}",
            w.origin.requests().len()
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

// ---- A body given onward and read at once -----------------------------------
//
// The code starts a call and does not await it; in the same turn it reads the
// same stream. What the program does today, which the split must keep: the
// call takes the stream at once, so the code's read gets no byte and an error
// ("not found or already being read") and the stream is locked afterwards;
// an unread body is sent whole and answered 200; a body begun is rejected
// (`unreachable`, `why` `protocol`) and the upstream never has a complete
// request for it (a cut one may be there: what was written before the
// shortfall was found).
// Whatever else, a call answered 200 sent exactly the rest of the body and no
// byte was both read by the code and sent. Worst case: a file and a request
// of 300 KiB, 80 requests of one call.

#[test]
fn a_body_given_to_a_call_and_read_at_once_is_sent_whole_or_rejected_and_the_read_gets_nothing() {
    const BIG: usize = 300 * 1024;
    let w = with_storage();
    let body = pattern_of(BIG);
    std::fs::write(w.s.dir(MARKETING).join("a"), &body).unwrap();
    w.origin.always(Reply::ok(b"received"));
    let mut problems = Vec::new();
    for source in ["request", "file"] {
        for state in ["unread", "begun"] {
            for run in 0..20 {
                let case = format!("call {source}/{state}/run {run}");
                // The case before may have left a request cut short that the
                // origin records only when it sees the connection go: it is
                // that case's, and counted before this one's.
                w.origin.wait_settled(Duration::from_secs(10));
                let before = w.origin.requests().len();
                let spec = json!({
                    "source": source, "state": state, "resource": MARKETING,
                    "url": w.origin.url(""),
                });
                let response =
                    w.s.vm
                        .request(APP, &spec_path("/give-and-read", &spec))
                        .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                        .method("POST")
                        .body(&body)
                        .timeout(Duration::from_secs(45))
                        .send();
                if response.status != 200 {
                    problems.push(format!(
                        "{case}: expected the request answered 200, got {}",
                        response.describe()
                    ));
                    continue;
                }
                let report = response.json();
                let begun = usize::try_from(report["begun"].as_u64().unwrap_or(0)).unwrap();
                let expected = &body[begun..];
                let seen: Vec<_> = w.origin.requests().into_iter().skip(before).collect();
                let read = &report["read"];
                let ok = report["call"]["status"] == 200;
                let exact = seen.len() == 1
                    && seen[0].body_len == u64::try_from(expected.len()).unwrap()
                    && seen[0].body_sha256 == blackbox::body::sha256_hex(expected);
                if ok && !exact {
                    problems.push(format!(
                        "{case}: the call answered 200, expected exactly the {} bytes from byte {begun} received, got {:?} (the read got {} bytes in {} chunks)",
                        expected.len(),
                        seen.iter().map(|r| r.body_len).collect::<Vec<_>>(),
                        read["bytes"],
                        read["chunks"]
                    ));
                }
                if ok && read["bytes"].as_u64().unwrap_or(0) > 0 {
                    problems.push(format!(
                        "{case}: expected no byte both read by the code and sent, the read got {} bytes",
                        read["bytes"]
                    ));
                }
                // What main does.
                expect_eq(
                    &case,
                    "bytes the read got",
                    &json!(0),
                    &read["bytes"],
                    &mut problems,
                );
                expect_eq(
                    &case,
                    "chunks the read got",
                    &json!(0),
                    &read["chunks"],
                    &mut problems,
                );
                expect_words(
                    &case,
                    "the read's error",
                    "not found or already being read",
                    &read["error"],
                    &mut problems,
                );
                expect_eq(
                    &case,
                    "locked after",
                    &json!(true),
                    &report["lockedAfter"],
                    &mut problems,
                );
                if state == "unread" {
                    if !ok || !exact {
                        problems.push(format!(
                            "{case}: expected 200 and the whole {BIG} bytes received, got {} and {:?}",
                            report["call"],
                            seen.iter().map(|r| r.body_len).collect::<Vec<_>>()
                        ));
                    }
                } else {
                    let failure = &report["call"]["rejected"]["failure"];
                    expect_eq(
                        &case,
                        "failure kind",
                        &json!("unreachable"),
                        &failure["kind"],
                        &mut problems,
                    );
                    expect_eq(
                        &case,
                        "failure why",
                        &json!("protocol"),
                        &failure["why"],
                        &mut problems,
                    );
                    // A request the upstream has may be cut, never whole.
                    if seen.iter().any(|r| r.body_complete) {
                        problems.push(format!(
                            "{case}: expected the upstream to have no complete request, got {:?}",
                            seen.iter()
                                .map(|r| (r.body_len, r.body_complete))
                                .collect::<Vec<_>>()
                        ));
                    }
                }
            }
        }
    }
    // A stored file of 2 MiB, begun: some of the request may be written
    // before the shortfall is found, so the upstream may hold a cut request.
    // The line printed for each run (to standard error, in passing runs too)
    // lets the driving session see with `--nocapture` whether main writes one.
    let big = pattern_of(2 * 1024 * 1024);
    std::fs::write(w.s.dir(MARKETING).join("a"), &big).unwrap();
    for run in 0..5 {
        let case = format!("call file-2mib/begun/run {run}");
        let before = w.origin.requests().len();
        let spec = json!({
            "source": "file", "state": "begun", "resource": MARKETING, "url": w.origin.url(""),
        });
        let response =
            w.s.vm
                .request(APP, &spec_path("/give-and-read", &spec))
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .method("POST")
                .body(&body)
                .timeout(Duration::from_secs(45))
                .send();
        if response.status != 200 {
            problems.push(format!(
                "{case}: expected the request answered 200, got {}",
                response.describe()
            ));
            continue;
        }
        let report = response.json();
        let seen: Vec<_> = w.origin.requests().into_iter().skip(before).collect();
        eprintln!(
            "MEASURED call file-2mib/begun/run {run}: recorded {:?}",
            seen.iter()
                .map(|r| format!("{} bytes complete={}", r.body_len, r.body_complete))
                .collect::<Vec<_>>()
        );
        let failure = &report["call"]["rejected"]["failure"];
        expect_eq(
            &case,
            "failure kind",
            &json!("unreachable"),
            &failure["kind"],
            &mut problems,
        );
        expect_eq(
            &case,
            "failure why",
            &json!("protocol"),
            &failure["why"],
            &mut problems,
        );
        if seen.iter().any(|r| r.body_complete) {
            problems.push(format!(
                "{case}: expected the upstream to have no complete request, got {:?}",
                seen.iter()
                    .map(|r| (r.body_len, r.body_complete))
                    .collect::<Vec<_>>()
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
