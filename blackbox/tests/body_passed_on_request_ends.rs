//! A body the platform reads for the code and the code passes on is never
//! ended as whole by its request's end (CONTRACT.md, "Outbound calls",
//! "Bounds: Time", after "Everything ends with the request.": "A body the
//! platform reads for the code (the request's own, a stored file's) and the
//! code passes on is never ended as whole by its request's end: when the
//! request ends before that body was read to its end, the other side of a call
//! it was given to sees the body cut (the connection closed before the body's
//! end, whatever way the body's length was said), never a clean end of fewer
//! bytes than the body has; and a put it was given to lands nothing"; ticket
//! #100).
//!
//! Each round: the code starts the call (or the put) with the body and does
//! not await it, and answers `200` after 200 ms while the body is still being
//! read (the client's, 1 MiB in 64 pieces of 16 KiB, one every 20 ms, about
//! 1.3 s; or a stored file of 8 MiB that the far server reads 64 KiB at a
//! time, 20 ms apart). The far server's records are looked at by a path of
//! the round's own, on an origin of the round's own, for up to 5 seconds after
//! the answer (until its record or its connection's end comes).
//!
//! - T5a: the request's body, chunked (no length stated), passed to `fetch`:
//!   the client is answered `200`; no record of the round's path has
//!   `body_complete` true (a complete body of 1,048,576 bytes cannot be, the
//!   request ended first; a complete body of fewer bytes is the defect).
//!   Passes now; pins the promise (run green on 2026-12-01).
//! - T5b: the same with `content-length: 1048576`. Passes now; pins the
//!   promise (a stated length cannot be ended short cleanly: expected, not
//!   verified).
//! - T5c: the request's body, chunked, given to a put not awaited: nothing
//!   lands under the key, `.vibe-staging/` is empty within 5 s, the put's
//!   entry is `failed` with `error` `request-ended`. Not known (models:
//!   `storage_stream_ends.rs`).
//! - T5d: a stored file's body of 8 MiB given to `fetch` against a far server
//!   that reads 64 KiB every 20 ms: no record of the round's path has
//!   `body_complete` true with fewer than 8 MiB. Passes now; pins the promise
//!   (a stored file's length is known: expected, not verified).
//!
//! Every test collects its rounds (20, 20, 10, 10), failing once at the end
//! with the count and the first three in full, each with the far server's
//! records of the round. Worst case while red: a body of 1 MiB (8 MiB for the
//! file) passes through the program in a request that has ended; nothing
//! allocates without bound. Cap 768 MiB for the program and its engine
//! processes together; the far servers, the program and its processes are
//! ended when dropped, whatever happens. One program a test, the tests one
//! after the other.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use blackbox::body::{Framing, MIB, Raw, pattern_block};
use blackbox::outbound::{APP, OPEN_LOOPBACK, Origin, Outbound, Seen, Setup, allow_on, segment};
use blackbox::people::{bob, wanda};
use blackbox::records::{event, user_of};
use blackbox::storage::{
    FILE_WRITERS, MARKETING, Place, STREAM_PUT, Storage, entries_by_request, staging_sizes,
};
use blackbox::wait::{poll_until, rounds};
use blackbox::{User, VmOptions};
use serde_json::json;

const PIECES: usize = 64;
const PIECE: usize = 16 * 1024;
const PACE: Duration = Duration::from_millis(20);
const PATIENCE: Duration = Duration::from_secs(60);
/// How long the far server's record, or its connection's end, is waited for.
const FAR_SERVER_WITHIN: Duration = Duration::from_secs(5);

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn locked() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn options() -> VmOptions {
    VmOptions::new().memory_cap_mib(768)
}

fn finish(what: &str, rounds: usize, failures: &[String]) {
    assert!(
        failures.is_empty(),
        "{what}: {} of {rounds} rounds failed; the first {} in full:\n\n{}",
        failures.len(),
        failures.len().min(3),
        failures
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n")
    );
}

/// The far server's records of `path`, waiting until one is there or its
/// connection has ended (then a moment more for the record), at most
/// [`FAR_SERVER_WITHIN`].
fn records_of(origin: &Origin, path: &str) -> Vec<Seen> {
    let mine = || {
        origin
            .requests()
            .into_iter()
            .filter(|s| s.path() == path)
            .collect::<Vec<Seen>>()
    };
    let _ = poll_until(
        FAR_SERVER_WITHIN,
        Duration::from_millis(50),
        || {
            (
                mine().len(),
                origin
                    .connections()
                    .iter()
                    .any(|c| c.peer_closed_at.is_some()),
            )
        },
        |(records, closed)| *records > 0 || *closed,
    );
    poll_until(
        Duration::from_millis(300),
        Duration::from_millis(50),
        mine,
        |found| !found.is_empty(),
    )
}

fn describe(records: &[Seen]) -> String {
    if records.is_empty() {
        "the far server has no record of the path".to_owned()
    } else {
        records
            .iter()
            .map(Seen::describe)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// What the client got: the status and the request's id.
struct Answered {
    status: u16,
    request: String,
}

/// A `POST` with the 1 MiB sent in 64 pieces of 16 KiB, one every 20 ms, on a
/// thread of its own while the answer is read; the writes that fail (the
/// program closed the connection) end the sending quietly.
fn send_slowly(
    vm: &blackbox::Vm,
    target: &str,
    host: &str,
    user: &User,
    framing: Framing,
) -> Result<Answered, String> {
    let mut raw = Raw::connect(vm.address());
    raw.send_head("POST", target, host, Some(user), framing, &[]);
    let mut writer = raw.split_writer();
    let piece = pattern_block(PIECE);
    std::thread::scope(|scope| {
        let sender = scope.spawn(move || {
            let mut open = true;
            rounds(PIECES, PACE, |_| {
                if open {
                    let sent = match framing {
                        Framing::Chunked => writer.send_chunk(&piece),
                        _ => writer.write(&piece),
                    };
                    open = sent.is_ok();
                }
            });
            if open && let Framing::Chunked = framing {
                drop(writer.finish_chunks());
            }
        });
        let head = raw.try_read_head(PATIENCE);
        sender
            .join()
            .map_err(|_| "the sending thread panicked".to_owned())?;
        let head = head?;
        Ok(Answered {
            status: head.status,
            request: head.request_id(),
        })
    })
}

// ---- T5a, T5b: the request's body passed on to `fetch` -------------------

fn a_pass_on_round(o: &Outbound, kind: &str, framing: Framing, round: usize) -> Result<(), String> {
    let origin = o.origin();
    o.allow(&origin.host());
    let path = format!("/{kind}-{round}");
    let target = format!(
        "/pass-on-unawaited?url={}&method=POST&ms=200",
        segment(&origin.url(&path))
    );
    let answered = send_slowly(&o.vm, &target, &o.vm.host_of(APP), &bob(), framing)?;
    if answered.status != 200 {
        return Err(format!(
            "expected the client to be answered `200`, got {}",
            answered.status
        ));
    }
    let records = records_of(&origin, &path);
    if records.iter().any(|r| r.body_complete) {
        return Err(format!(
            "expected the far server to see the body cut (or no request), never a clean end of fewer than 1,048,576 bytes; its records of {path}:\n{}",
            describe(&records)
        ));
    }
    Ok(())
}

fn the_pass_on_rounds(kind: &str, framing: Framing, count: usize) {
    let _lock = locked();
    let mut setup = Setup::new(&OPEN_LOOPBACK);
    setup.options = setup.options.clone().memory_cap_mib(768);
    let o = setup.start(&[]);
    let failures: Vec<String> = (0..count)
        .filter_map(|round| {
            a_pass_on_round(&o, kind, framing, round)
                .err()
                .map(|e| format!("round {round}: {e}"))
        })
        .collect();
    finish(
        &format!("the request's body passed on ({kind})"),
        count,
        &failures,
    );
}

#[test]
fn a_request_body_with_no_stated_length_passed_on_to_a_call_is_cut_not_ended_clean_when_the_request_ends_first()
 {
    // Passes now; pins the promise (run green on 2026-12-01). 20 rounds, a
    // fresh far server and path each; the sending of the client is 1.3 s
    // each. Worst case and cleanup: see the header.
    the_pass_on_rounds("chunked", Framing::Chunked, 20);
}

#[test]
fn a_request_body_with_a_stated_length_passed_on_to_a_call_is_cut_not_ended_clean_when_the_request_ends_first()
 {
    // Passes now; pins the promise (a stated length cannot be ended short
    // cleanly: expected, not verified). 20 rounds.
    the_pass_on_rounds(
        "length",
        Framing::Length(u64::try_from(PIECES * PIECE).unwrap_or(0)),
        20,
    );
}

// ---- T5c: the request's body given to a put ------------------------------

fn a_put_round(s: &Storage, round: usize) -> Result<(), String> {
    let key = format!("ended-{round}.bin");
    let target = format!("/put-request-body-unawaited?resource={MARKETING}&key={key}");
    let writer = wanda().in_groups(&[FILE_WRITERS]);
    let answered = send_slowly(
        &s.vm,
        &target,
        &s.vm.host_of(STREAM_PUT),
        &writer,
        Framing::Chunked,
    )?;
    if answered.status != 200 {
        return Err(format!(
            "expected the client to be answered `200`, got {}",
            answered.status
        ));
    }
    let entries = poll_until(
        Duration::from_secs(5),
        Duration::from_millis(100),
        || entries_by_request(s, &answered.request),
        |found| !found.is_empty() && found.iter().all(|e| e["outcome"] != "unfinished"),
    );
    match entries.as_slice() {
        [one]
            if one["operation"] == "storage.put"
                && one["outcome"] == "failed"
                && one["error"] == "request-ended" => {}
        _ => {
            return Err(format!(
                "expected one entry, `storage.put` `failed` with `error` `request-ended`, got {} :\n{}",
                entries.len(),
                blackbox::scenario::lines(&entries)
            ));
        }
    }
    let staged = poll_until(
        Duration::from_secs(5),
        Duration::from_millis(100),
        || staging_sizes(&s.dir(MARKETING)),
        Vec::is_empty,
    );
    if !staged.is_empty() {
        return Err(format!(
            "expected `.vibe-staging/` to be empty within 5 s, got files of {staged:?} bytes"
        ));
    }
    if s.dir(MARKETING).join(&key).exists() {
        return Err(format!("expected nothing to land under {key:?}"));
    }
    Ok(())
}

#[test]
fn a_request_body_given_to_a_put_that_is_not_awaited_lands_nothing_when_the_request_ends_first() {
    // Not known: whether the put is given up (`request-ended`) with nothing
    // landed or staged. 10 rounds, a key each, the sending 1.3 s each.
    let _lock = locked();
    let s = Storage::ready_streams_with(&options());
    let failures: Vec<String> = (0..10)
        .filter_map(|round| {
            a_put_round(&s, round)
                .err()
                .map(|e| format!("round {round}: {e}"))
        })
        .collect();
    finish("the request's body given to a put", 10, &failures);
}

// ---- T5d: a stored file's body passed on to `fetch` ----------------------

#[test]
fn a_stored_files_body_passed_on_to_a_call_is_cut_not_ended_clean_when_the_request_ends_first() {
    // Passes now; pins the promise (a stored file's length is known, so the
    // body cannot be ended short cleanly: expected, not verified). The far
    // server reads 64 KiB every 20 ms, so 8 MiB would take about 2.6 s; the
    // code answers after 200 ms. 10 rounds.
    let _lock = locked();
    let mut setup = Setup::new(&OPEN_LOOPBACK);
    setup.options = setup.options.clone().memory_cap_mib(768);
    let place = Place::new("passed-on");
    let root = place.root();
    let s = Storage::start_on(place, Some(&root), &setup.options);
    s.register(MARKETING);
    s.grant(MARKETING, FILE_WRITERS, "write");
    s.install(APP, "outbound.js", &[(MARKETING, "storage", "write")]);
    let eight = 8 * MIB;
    let bytes = pattern_block(64 * 1024).repeat(usize::try_from(eight / (64 * 1024)).unwrap_or(0));
    std::fs::write(s.dir(MARKETING).join("eight.bin"), &bytes)
        .unwrap_or_else(|e| panic!("cannot place the file: {e}"));
    let failures: Vec<String> = (0..10)
        .filter_map(|round| {
            let origin = Origin::start(setup.cert().wire());
            allow_on(&s.vm, &origin.host());
            origin.reads_slowly(PACE);
            let path = format!("/file-{round}");
            let response = s
                .vm
                .request(APP, "/send-file-held")
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .method("POST")
                .json(&json!({
                    "url": origin.url(&path), "method": "PUT",
                    "resource": MARKETING, "key": "eight.bin", "holdMs": 200,
                }))
                .timeout(PATIENCE)
                .try_send();
            let outcome = match response {
                Err(e) => Err(format!("expected the request to be answered: {e}")),
                Ok(r) if r.status != 200 => Err(format!("expected `200`, got\n{}", r.describe())),
                Ok(_) => {
                    let records = records_of(&origin, &path);
                    if records
                        .iter()
                        .any(|r| r.body_complete && r.body_len < eight)
                    {
                        Err(format!(
                            "expected the far server to see the body cut, never a clean end of fewer than {eight} bytes; its records of {path}:\n{}",
                            describe(&records)
                        ))
                    } else {
                        Ok(())
                    }
                }
            };
            outcome.err().map(|e| format!("round {round}: {e}"))
        })
        .collect();
    finish("a stored file's body passed on", 10, &failures);
}

// ---- T6: the client goes away before it sent its body whole --------------
//
// "The same holds of a request's body whose client goes away before it has
// sent it whole, however the client goes (it closes its side, or its
// connection is reset) and whether or not the body's length was stated: the
// body is never ended as whole. The code's read of it rejects, a put it was
// given to answers `body-failed` and lands nothing, and a call it was passed
// on to fails `body-failed` and its other side sees the body cut." (CONTRACT.md,
// "Outbound calls", "Time"; "What an Application is handed": "A client that
// goes away while the code runs does not end the code".)
//
// The client sends a `POST` in pieces of 16 KiB, one every 10 ms; after 24
// pieces (384 KiB) it goes away, the rest never sent. Six variants: chunked
// (no length) or `content-length: 1048576`, each going three ways: (1) its
// side closed with the connection kept open for reading for 3 s more (on a
// thread that is not waited for) and then dropped, (2) `shutdown(Both)`
// (`Raw::go_away`), (3) a reset (`SO_LINGER` zero and the socket dropped:
// `Raw::reset`). Each variant 10 rounds, a User of its own each round (the
// client is gone, so what the request did is found by its User in the log),
// collected: the test fails once, with the count of failed rounds per variant
// and the first three in full. Several rounds because what is looked for is a
// race between two things that happen when the client goes. Time: a round is
// 0.25 s of sending and what the program takes to notice, under 2 s when
// green; 60 rounds a test, about two minutes a test, five at most. Worst
// case while red: a put that lands 384 KiB, a far server that records 384 KiB
// as complete; no memory at stake (cap 768 MiB; ended when dropped).

use std::thread::JoinHandle;

use blackbox::wait::eventually;

const GOES_AFTER: usize = 24;
const GOES_PACE: Duration = Duration::from_millis(10);
const HOLD_OPEN: Duration = Duration::from_secs(3);
const NOTICED_WITHIN: Duration = Duration::from_secs(15);
const WHOLE_BODY: u64 = 1_048_576;
const ROUNDS_EACH: usize = 10;

#[derive(Clone, Copy, Debug)]
enum Goes {
    ClosesItsSide,
    ClosesBoth,
    Resets,
}

#[derive(Clone, Copy, Debug)]
struct Variant {
    framing: Framing,
    goes: Goes,
}

fn variants() -> Vec<Variant> {
    let mut all = Vec::new();
    for framing in [Framing::Chunked, Framing::Length(WHOLE_BODY)] {
        for goes in [Goes::ClosesItsSide, Goes::ClosesBoth, Goes::Resets] {
            all.push(Variant { framing, goes });
        }
    }
    all
}

/// A User of this number, in the Groups that may write.
fn goer(n: usize) -> User {
    User::new(&format!("goer-{n}")).in_groups(&[FILE_WRITERS])
}

/// Sends the head and 24 pieces, then goes away as the variant says. A
/// thread that holds a connection open is given back to be joined later.
fn the_client_goes(
    vm: &blackbox::Vm,
    target: &str,
    host: &str,
    user: &User,
    variant: Variant,
) -> Result<Option<JoinHandle<()>>, String> {
    let mut raw = Raw::connect(vm.address());
    raw.send_head("POST", target, host, Some(user), variant.framing, &[]);
    let piece = pattern_block(PIECE);
    let mut failed: Option<String> = None;
    rounds(GOES_AFTER, GOES_PACE, |_| {
        if failed.is_none() {
            let sent = match variant.framing {
                Framing::Chunked => raw.send_chunk(&piece),
                _ => raw.write(&piece),
            };
            failed = sent.err();
        }
    });
    if let Some(e) = failed {
        return Err(format!(
            "the program stopped taking the body before the client went: {e}"
        ));
    }
    match variant.goes {
        Goes::ClosesItsSide => {
            raw.close_write();
            Ok(Some(std::thread::spawn(move || {
                let mut held = raw;
                held.bytes_within(HOLD_OPEN);
            })))
        }
        Goes::ClosesBoth => {
            raw.go_away();
            Ok(None)
        }
        Goes::Resets => {
            raw.reset();
            Ok(None)
        }
    }
}

/// Runs every variant [`ROUNDS_EACH`] times through `round` (given the
/// variant, a number never used before, and the User of the round) and fails
/// once with what each variant lost.
fn every_variant(
    what: &str,
    round: impl Fn(Variant, usize, &User) -> Result<Option<JoinHandle<()>>, String>,
) {
    let mut lines = Vec::new();
    let mut failures = Vec::new();
    let mut n = 0;
    for variant in variants() {
        let mut lost = 0;
        let mut holders = Vec::new();
        for _ in 0..ROUNDS_EACH {
            n += 1;
            match round(variant, n, &goer(n)) {
                Ok(held) => holders.extend(held),
                Err(e) => {
                    lost += 1;
                    failures.push(format!("{variant:?}, round {n}: {e}"));
                }
            }
        }
        for held in holders {
            drop(held.join());
        }
        lines.push(format!(
            "{variant:?}: {lost} of {ROUNDS_EACH} rounds failed"
        ));
    }
    assert!(
        failures.is_empty(),
        "{what}:\n{}\n\nthe first {} in full:\n\n{}",
        lines.join("\n"),
        failures.len().min(3),
        failures
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n")
    );
}

/// The message of the `printed` record of this User that starts with one of
/// these, waiting up to [`NOTICED_WITHIN`].
fn printed_by(vm: &blackbox::Vm, user: &User, starts: &[&str]) -> Option<String> {
    poll_until(
        NOTICED_WITHIN,
        Duration::from_millis(100),
        || {
            vm.records().into_iter().find_map(|r| {
                let message = r["message"].as_str()?;
                (event(&r) == "printed"
                    && user_of(&r) == Some(user.id.as_str())
                    && starts.iter().any(|s| message.starts_with(s)))
                .then(|| message.to_owned())
            })
        },
        Option::is_some,
    )
}

#[test]
fn the_code_that_reads_a_request_body_whose_client_went_away_before_its_end_has_its_read_rejected()
{
    // Passes now; pins the promise (run green on 2026-12-01). A read that is
    // ended as whole would print `read whole 393216` or `stream done
    // 393216`, the defect. Both forms in turn over the rounds.
    let _lock = locked();
    let mut setup = Setup::new(&OPEN_LOOPBACK);
    setup.options = setup.options.clone().memory_cap_mib(768);
    let o = setup.start(&[]);
    every_variant("the code's own read", |variant, n, user| {
        let form = if n % 2 == 0 { "buffer" } else { "reader" };
        let held = the_client_goes(
            &o.vm,
            &format!("/read-own-body?form={form}"),
            &o.vm.host_of(APP),
            user,
            variant,
        )?;
        match printed_by(&o.vm, user, &["read ", "stream "]) {
            Some(message) if message.ends_with("rejected") => Ok(held),
            Some(message) => Err(format!(
                "expected the read to reject, the code printed {message:?}"
            )),
            None => Err(format!(
                "expected the code to print how its read ended within {NOTICED_WITHIN:?}, it printed nothing"
            )),
        }
    });
}

#[test]
fn a_put_given_a_request_body_whose_client_went_away_before_its_end_fails_body_failed_and_lands_nothing()
 {
    // Passes now; pins the promise (run green on 2026-12-01). A file is at
    // each key, placed by hand; the put is awaited by the code.
    let _lock = locked();
    let s = Storage::ready_streams_with(&options());
    let before = b"already here, placed by hand";
    every_variant("the put", |variant, n, user| {
        let key = format!("goes-{n}.bin");
        blackbox::storage::place(&s.dir(MARKETING).join(&key), before);
        let held = the_client_goes(
            &s.vm,
            &format!("/put-request-body?resource={MARKETING}&key={key}"),
            &s.vm.host_of(STREAM_PUT),
            user,
            variant,
        )?;
        let statement = json!(format!("put \"{key}\""));
        let entries = poll_until(
            NOTICED_WITHIN,
            Duration::from_millis(100),
            || {
                s.log()
                    .into_iter()
                    .filter(|e| e["operation"] == "storage.put" && e["statement"] == statement)
                    .collect::<Vec<_>>()
            },
            |found| !found.is_empty() && found.iter().all(|e| e["outcome"] != "unfinished"),
        );
        match entries.as_slice() {
            [one] if one["outcome"] == "failed" && one["error"] == "body-failed" => {}
            _ => {
                return Err(format!(
                    "expected one entry, `failed` with `error` `body-failed` within {NOTICED_WITHIN:?}, never `allowed`, got {} :\n{}",
                    entries.len(),
                    blackbox::scenario::lines(&entries)
                ));
            }
        }
        if std::fs::read(s.dir(MARKETING).join(&key)).ok().as_deref() != Some(before.as_slice()) {
            return Err("expected the file at the key to be as it was".to_owned());
        }
        let clean = eventually(Duration::from_secs(5), || {
            staging_sizes(&s.dir(MARKETING)).is_empty()
        });
        if !clean {
            return Err("expected `.vibe-staging/` to be empty within 5 s".to_owned());
        }
        Ok(held)
    });
}

#[test]
fn a_call_given_a_request_body_whose_client_went_away_before_its_end_fails_body_failed_and_its_other_side_sees_it_cut()
 {
    // Passes now; pins the promise (run green on 2026-12-01). The call is
    // awaited by the code; the far server is a fresh one a round, a path of
    // the round's own.
    let _lock = locked();
    let mut setup = Setup::new(&OPEN_LOOPBACK);
    setup.options = setup.options.clone().memory_cap_mib(768);
    let o = setup.start(&[]);
    every_variant("the call", |variant, n, user| {
        let origin = o.origin();
        o.allow(&origin.host());
        let path = format!("/goes-{n}");
        let held = the_client_goes(
            &o.vm,
            &format!(
                "/send-request-body?url={}&method=POST",
                segment(&origin.url(&path))
            ),
            &o.vm.host_of(APP),
            user,
            variant,
        )?;
        let entries = poll_until(
            NOTICED_WITHIN,
            Duration::from_millis(100),
            || {
                o.entries()
                    .into_iter()
                    .filter(|e| {
                        e["user"].as_str() == Some(user.id.as_str()) && e["operation"] == "fetch"
                    })
                    .collect::<Vec<_>>()
            },
            |found| !found.is_empty() && found.iter().all(|e| e["outcome"] != "unfinished"),
        );
        let records = records_of(&origin, &path);
        match entries.as_slice() {
            [one] if one["outcome"] == "failed" && one["error"] == "body-failed" => {}
            _ => {
                return Err(format!(
                    "expected one `fetch` entry, `failed` with `error` `body-failed` within {NOTICED_WITHIN:?}, never `allowed`, got {} :\n{}\nthe far server's records of {path}:\n{}",
                    entries.len(),
                    blackbox::scenario::lines(&entries),
                    describe(&records)
                ));
            }
        }
        if records.iter().any(|r| r.body_complete) {
            return Err(format!(
                "expected the far server to see the body cut, never complete; its records of {path}:\n{}",
                describe(&records)
            ));
        }
        Ok(held)
    });
}
