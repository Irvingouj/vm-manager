//! An answer that comes before the call's own body is sent whole does not
//! end the sending (CONTRACT.md, "Outbound calls", "Bounds: Time": "An
//! answer whose status and headers arrive while the call's own body is still
//! being sent does not end the sending: the call is answered, and its own
//! body goes on to its end, to its failure or to its request's end, as if the
//! answer had not come yet"; ticket #100).
//!
//! The far server is [`Origin::answers_at_the_head`]: it answers `200` and
//! its headers at once, when the request's head arrives, before reading the
//! request's body; reads the body to its end; then writes the answer's body,
//! `<bytes it read> <sha256 of them>`, and ends it. The code `fetch`es it
//! with a body of 1 MiB given in 64 pieces of 16 KiB, one every 5 ms (so that
//! the answer's head is there long before the body is sent), awaits the
//! answer and reads its body whole. Expected: `200` to the client; the far
//! server read 1,048,576 bytes with the right checksum, the body whole; the
//! answer's body the code read says the same; the call's entry `allowed`.
//! Two variants: the body a stream of the code's own, and the request's own
//! body passed on (the test sends it in the same 64 pieces, 5 ms apart).
//! Three rounds each, collected.
//!
//! Red now: a program that ends the sending when the answer's head comes
//! leaves the far server a body that is cut (fewer bytes, `body_complete`
//! false) and the code's answer with another count. Worst case while red: a
//! call that fails; nothing allocates. Cap 768 MiB (program and engine
//! processes together). Time: a few seconds a round; each request is given
//! 60 seconds. Far servers, program and processes are ended when dropped,
//! whatever happens. One program a test.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use blackbox::body::{Framing, pattern_block, sha256_hex};
use blackbox::outbound::{APP, OPEN_LOOPBACK, Outbound, Setup, segment};
use blackbox::people::bob;
use blackbox::wait::{poll_until, rounds};
use serde_json::{Value, json};

const PIECES: usize = 64;
const PIECE: usize = 16 * 1024;
const PAUSE: Duration = Duration::from_millis(5);
const ROUNDS: usize = 3;
const PATIENCE: Duration = Duration::from_secs(60);

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn locked() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn start() -> Outbound {
    let mut setup = Setup::new(&OPEN_LOOPBACK);
    setup.options = setup.options.clone().memory_cap_mib(768);
    setup.start(&[])
}

/// The 1 MiB the code sends: 64 pieces of 16 KiB, each [`pattern_block`].
fn whole() -> Vec<u8> {
    pattern_block(PIECE).repeat(PIECES)
}

/// What the far server wrote as the answer's body, and what the code read
/// of it, must say.
fn said() -> String {
    format!("{} {}", PIECES * PIECE, sha256_hex(&whole()))
}

enum Sent {
    /// A stream of the code's own.
    Own,
    /// The request's own body passed on.
    Request,
}

fn a_round(o: &Outbound, how: &Sent) -> Result<(), String> {
    let origin = o.origin();
    o.allow(&origin.host());
    origin.answers_at_the_head();
    let url = origin.url("/early");

    // The status, and the answer's text the code read.
    let (status, text, request) = match how {
        Sent::Own => {
            let response = o.call_response(&json!({
                "url": url, "method": "POST",
                "body": { "kind": "stream", "size": PIECE, "count": PIECES, "pauseMs": 5 },
            }));
            if response.status != 200 {
                return Err(format!(
                    "expected `200` to the client, got\n{}",
                    response.describe()
                ));
            }
            let report = response.json();
            let resolved = &report["resolved"];
            (
                resolved["status"].as_u64(),
                resolved["text"].as_str().map(str::to_owned),
                response.request_id(),
            )
        }
        Sent::Request => {
            let mut raw = blackbox::body::Raw::connect(o.vm.address());
            raw.send_head(
                "POST",
                &format!("/send-request-body?url={}&method=POST", segment(&url)),
                &o.vm.host_of(APP),
                Some(&bob()),
                Framing::Length(u64::try_from(PIECES * PIECE).unwrap_or(0)),
                &[],
            );
            let piece = pattern_block(PIECE);
            let mut failed: Option<String> = None;
            rounds(PIECES, PAUSE, |_| {
                if failed.is_none()
                    && let Err(e) = raw.write(&piece)
                {
                    failed = Some(e);
                }
            });
            if let Some(e) = failed {
                return Err(format!(
                    "the program stopped taking the request's body: {e}"
                ));
            }
            let head = raw.try_read_head(PATIENCE)?;
            if head.status != 200 {
                return Err(format!("expected `200` to the client, got {}", head.status));
            }
            let mut body = Vec::new();
            raw.drain_body(PATIENCE, |piece| body.extend_from_slice(piece));
            let report: Value = serde_json::from_slice(&body)
                .map_err(|e| format!("expected the fixture's JSON, got {e}"))?;
            (
                report["status"].as_u64(),
                report["text"].as_str().map(str::to_owned),
                head.request_id(),
            )
        }
    };
    if status != Some(200) {
        return Err(format!("expected the call answered `200`, got {status:?}"));
    }
    if text.as_deref() != Some(said().as_str()) {
        return Err(format!(
            "expected the answer's body the code read to say {:?}, got {text:?}",
            said()
        ));
    }

    // The far server: the whole body, once.
    let seen = origin.wait_requests(1, Duration::from_secs(10));
    let [one] = seen.as_slice() else {
        return Err(format!(
            "expected one request at the far server, got {}",
            seen.len()
        ));
    };
    if one.body_len != u64::try_from(PIECES * PIECE).unwrap_or(0)
        || one.body_sha256 != sha256_hex(&whole())
        || !one.body_complete
    {
        return Err(format!(
            "expected the far server to read the {} bytes (1 MiB), whole and with the right checksum, got {}",
            PIECES * PIECE,
            one.describe()
        ));
    }

    // The call's entry.
    let entries = poll_until(
        Duration::from_secs(5),
        Duration::from_millis(100),
        || {
            o.entries()
                .into_iter()
                .filter(|e| {
                    e["request"].as_str() == Some(request.as_str()) && e["operation"] == "fetch"
                })
                .collect::<Vec<Value>>()
        },
        |found| !found.is_empty() && found.iter().all(|e| e["outcome"] != "unfinished"),
    );
    match entries.as_slice() {
        [entry] if entry["outcome"] == "allowed" => Ok(()),
        _ => Err(format!(
            "expected one `fetch` entry, `allowed`, got {} :{entries:?}",
            entries.len()
        )),
    }
}

fn the_rounds(how: &Sent, what: &str) {
    let _lock = locked();
    let o = start();
    let failures: Vec<String> = (0..ROUNDS)
        .filter_map(|round| {
            a_round(&o, how)
                .err()
                .map(|e| format!("round {round}: {e}"))
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{what}: {} of {ROUNDS} rounds failed:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn an_answer_before_the_end_of_a_body_of_the_codes_own_does_not_end_its_sending() {
    // Red now: see the header.
    the_rounds(&Sent::Own, "a body of the code's own");
}

#[test]
fn an_answer_before_the_end_of_the_requests_body_passed_on_does_not_end_its_sending() {
    // Red now: see the header; the client sends the 1 MiB in 64 pieces 5 ms
    // apart.
    the_rounds(&Sent::Request, "the request's body passed on");
}
