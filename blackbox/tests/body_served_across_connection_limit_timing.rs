//! A request in flight when its connection reaches its 60 seconds is served
//! to its end, its body read whole (CONTRACT.md, "Outbound calls", "Time":
//! "From that ticket the limit does not run while an Application's code is
//! answering a request on the connection ... A request in flight when a
//! connection reaches its 60 seconds is served to its end, its body read
//! whole"; "Limits per request: When a request ends, what it left under way
//! is ended": "a kept connection that is 50 seconds old serves a request of
//! 20 seconds whole ...; after the answer the connection has its 60 seconds
//! again"). Until stage B of the ticket on limits per request the platform
//! closed the connection under the request at its 60 seconds and the body
//! failed (the sentence this file tested before, as
//! `body_connection_limit.rs`).
//!
//! One kept connection (HTTP/1.1 keep-alive) a round, brought to about 48 s
//! by two requests (`GET /wait?ms=24000`, the request's own limit is 30);
//! then, at once, request 3 on the same connection: a `POST` whose body of
//! 1 MiB is sent in pieces of 16 KiB, one every 250 ms (about 16 s, so
//! across the connection's 60 seconds and ended before the request's own
//! 30). Each request 3 is answered `200` after the connection is more than
//! 60 seconds old.
//!
//! Three kinds of request 3, each with the body's length said both ways
//! (chunked; `content-length: 1048576`), two connections each, 12 in all,
//! at the same time on threads of their own:
//!
//! - the code reads the body itself (`/read-own-body`, both forms): its
//!   `printed` record says `read whole 1048576` or `stream done 1048576`;
//! - the body given to a put that is awaited, a file already at the key: its
//!   entry `allowed`; the file is the new body; `.vibe-staging/` empty;
//! - the body passed on to a `fetch` that is awaited: the far server has the
//!   round's path with `body_complete` true.
//!
//! And after the answer the connection is not kept for ever: on one of the
//! twelve, with nothing more sent on it, the platform closes it at the
//! latest 60 seconds after the answer (asserted within 70 s; no earliest
//! time is promised: a run of 2026-12-04, log k1-served.log, saw 10 s).
//! The test takes about 75 s to 2.5 minutes (48 s of waits, 16 s of
//! sending, up to 70 s of the one connection's wait).
//!
//! Collected: one failure at the end with every failed connection in full.
//!
//! Red on the committed program (the connection closed under request 3 at
//! about 60 s); expected green on the worktree's. Worst case while red: no
//! memory at stake (1 MiB a connection). Cap 768 MiB for the program and
//! its engine processes; the far servers and the program are ended when
//! dropped, whatever happens. One program. The name says `timing` so that
//! the runner runs it alone.

use std::time::{Duration, Instant};

use blackbox::User;
use blackbox::body::{Framing, Raw, pattern_block};
use blackbox::outbound::{APP, OPEN_LOOPBACK, Origin, Seen, Setup, allow_on, segment};
use blackbox::records::{event, user_of};
use blackbox::storage::{
    FILE_WRITERS, MARKETING, Place, STREAM_PUT, Storage, place, staging_sizes,
};
use blackbox::wait::{eventually, poll_until, rounds};
use serde_json::json;

/// One reading of the Operation log at a time among the connections'
/// threads: the program answers `503` with `retry-after` to a third
/// administrator reading while two run (CONTRACT.md, "Bounds and costs:
/// Readings at once": "at most 2 readings of every Application and of the
/// Operation log run at once"), and twelve threads would read at once.
static ONE_READING: std::sync::Mutex<()> = std::sync::Mutex::new(());

const PIECE: usize = 16 * 1024;
const PACE: Duration = Duration::from_millis(250);
const PIECES: usize = 64;
/// The body of request 3: [`PIECES`] pieces of [`PIECE`].
const BODY: usize = PIECE * PIECES;
const HOLD_MS: u64 = 24_000;
const NOTICED_WITHIN: Duration = Duration::from_secs(15);
/// The platform closes an idle kept connection at the latest 60 seconds
/// after an answer, with room; no earliest time is promised.
const CLOSED_WITHIN: Duration = Duration::from_secs(70);
/// How long request 3 may take to be answered after its body's end.
const ANSWERED_WITHIN: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug)]
enum Kind {
    ReadsItself,
    Put,
    Call,
}

#[derive(Clone, Copy, Debug)]
struct Variant {
    kind: Kind,
    framing: Framing,
}

/// A User of this number, in the Groups that may write.
fn goer(n: usize) -> User {
    User::new(&format!("limit-{n}")).in_groups(&[FILE_WRITERS])
}

/// What the client saw, counted from when the connection was opened: when
/// each of the three answers came, and, on the one connection that waits
/// for it, how long after the third answer the platform closed it.
#[derive(Debug)]
struct Times {
    answers: Vec<Duration>,
    closed_after_answer: Option<Duration>,
}

/// Whether this connection waits, after its answer, for the platform to
/// close it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterAnswer {
    WaitForTheClose,
    Leave,
}

fn the_client(
    s: &Storage,
    host: &str,
    target: &str,
    user: &User,
    framing: Framing,
    after: AfterAnswer,
) -> Result<Times, String> {
    let opened = Instant::now();
    let mut raw = Raw::connect_keep_alive(s.vm.address());
    let mut answers = Vec::new();
    for n in 1..=2 {
        raw.send_head(
            "GET",
            &format!("/wait?ms={HOLD_MS}"),
            host,
            Some(user),
            Framing::None,
            &[],
        );
        let head = raw
            .try_read_head(Duration::from_secs(40))
            .map_err(|e| format!("request {n} got no answer ({e}) at {:?}", opened.elapsed()))?;
        if head.status != 200 {
            return Err(format!(
                "request {n} was answered {} at {:?}, not `200`",
                head.status,
                opened.elapsed()
            ));
        }
        raw.drain_body(Duration::from_secs(40), |_| {});
        answers.push(opened.elapsed());
    }
    raw.send_head("POST", target, host, Some(user), framing, &[]);
    let piece = pattern_block(PIECE);
    let mut failed = None;
    rounds(PIECES, PACE, |_| {
        if failed.is_none() {
            let sent = match framing {
                Framing::Chunked => raw.send_chunk(&piece),
                _ => raw.write(&piece),
            };
            if let Err(e) = sent {
                failed = Some(format!("{e} at {:?}", opened.elapsed()));
            }
        }
    });
    if failed.is_none() && matches!(framing, Framing::Chunked) {
        failed = raw
            .finish_chunks()
            .err()
            .map(|e| format!("the last chunk: {e} at {:?}", opened.elapsed()));
    }
    if let Some(failed) = failed {
        return Err(format!(
            "request 3's body could not be sent whole: {failed}; the answers of requests 1 and 2 at {answers:?}"
        ));
    }
    let head = raw.try_read_head(ANSWERED_WITHIN).map_err(|e| {
        format!(
            "request 3 got no answer ({e}) at {:?}; the answers of requests 1 and 2 at {answers:?}",
            opened.elapsed()
        )
    })?;
    let answered = opened.elapsed();
    answers.push(answered);
    if head.status != 200 || answered <= Duration::from_secs(60) {
        return Err(format!(
            "expected request 3 answered `200` after the connection was more than 60 s old, it was answered {} at {answered:?} (the answers at {answers:?})",
            head.status
        ));
    }
    raw.drain_body(Duration::from_secs(10), |_| {});
    let closed_after_answer = match after {
        AfterAnswer::Leave => None,
        AfterAnswer::WaitForTheClose => {
            // Not closed before the answer: request 3 was answered on it.
            let closed = raw.wait_closed_without_taking(CLOSED_WITHIN);
            match closed {
                Some(after) => Some(after),
                None => {
                    return Err(format!(
                        "expected the platform to close the connection within {CLOSED_WITHIN:?} after request 3's answer, with nothing sent on it, it was still open; the answers at {answers:?}"
                    ));
                }
            }
        }
    };
    let times = Times {
        answers,
        closed_after_answer,
    };
    // What the run report says (the times are the test's to report).
    println!(
        "{target}: answers at {:?}, closed {:?} after the third",
        times.answers, times.closed_after_answer
    );
    Ok(times)
}

fn printed_by(s: &Storage, user: &User) -> Option<String> {
    poll_until(
        NOTICED_WITHIN,
        Duration::from_millis(100),
        || {
            s.vm.records().into_iter().find_map(|r| {
                let message = r["message"].as_str()?;
                (event(&r) == "printed"
                    && user_of(&r) == Some(user.id.as_str())
                    && (message.starts_with("read ") || message.starts_with("stream ")))
                .then(|| message.to_owned())
            })
        },
        Option::is_some,
    )
}

fn records_of(origin: &Origin, path: &str) -> Vec<Seen> {
    let mine = || {
        origin
            .requests()
            .into_iter()
            .filter(|r| r.path() == path)
            .collect::<Vec<Seen>>()
    };
    poll_until(
        Duration::from_secs(5),
        Duration::from_millis(50),
        mine,
        |found| !found.is_empty(),
    )
}

fn the_entries_of(
    s: &Storage,
    user: &User,
    operation: &str,
    statement: Option<&str>,
) -> Vec<serde_json::Value> {
    poll_until(
        NOTICED_WITHIN,
        Duration::from_millis(100),
        || {
            let _reading = ONE_READING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.log()
                .into_iter()
                .filter(|e| {
                    e["user"].as_str() == Some(user.id.as_str())
                        && e["operation"] == operation
                        && statement.is_none_or(|text| e["statement"] == json!(text))
                })
                .collect::<Vec<_>>()
        },
        |found| !found.is_empty() && found.iter().all(|e| e["outcome"] != "unfinished"),
    )
}

/// One connection, whole: the client, then what the program did.
fn a_connection(s: &Storage, variant: Variant, n: usize, origin: &Origin) -> Result<(), String> {
    let user = goer(n);
    let before = b"already here, placed by hand";
    let after = if n == 0 {
        AfterAnswer::WaitForTheClose
    } else {
        AfterAnswer::Leave
    };
    match variant.kind {
        Kind::ReadsItself => {
            let (form, whole) = if n.is_multiple_of(2) {
                ("buffer", format!("read whole {BODY}"))
            } else {
                ("reader", format!("stream done {BODY}"))
            };
            let times = the_client(
                s,
                &s.vm.host_of(APP),
                &format!("/read-own-body?form={form}"),
                &user,
                variant.framing,
                after,
            )?;
            match printed_by(s, &user) {
                Some(message) if message == whole => Ok(()),
                other => Err(format!(
                    "expected the code to print {whole:?}, it printed {other:?}; the client saw {times:?}"
                )),
            }
        }
        Kind::Put => {
            let key = format!("limit-{n}.bin");
            place(&s.dir(MARKETING).join(&key), before);
            let times = the_client(
                s,
                &s.vm.host_of(STREAM_PUT),
                &format!("/put-request-body?resource={MARKETING}&key={key}"),
                &user,
                variant.framing,
                after,
            )?;
            let statement = format!("put \"{key}\"");
            let entries = the_entries_of(s, &user, "storage.put", Some(&statement));
            match entries.as_slice() {
                [one] if one["outcome"] == "allowed" => {}
                _ => {
                    return Err(format!(
                        "expected one entry, `allowed`, got {} :\n{}\nthe client saw {times:?}",
                        entries.len(),
                        blackbox::scenario::lines(&entries)
                    ));
                }
            }
            let written = std::fs::read(s.dir(MARKETING).join(&key)).unwrap_or_default();
            if written != pattern_block(PIECE).repeat(PIECES) {
                return Err(format!(
                    "expected the file at the key to be the new body of {BODY} bytes, it has {} bytes; the client saw {times:?}",
                    written.len()
                ));
            }
            if !eventually(Duration::from_secs(5), || {
                staging_sizes(&s.dir(MARKETING)).is_empty()
            }) {
                return Err("expected `.vibe-staging/` to be empty within 5 s".to_owned());
            }
            Ok(())
        }
        Kind::Call => {
            let path = format!("/limit-{n}");
            let times = the_client(
                s,
                &s.vm.host_of(APP),
                &format!(
                    "/send-request-body?url={}&method=POST",
                    segment(&origin.url(&path))
                ),
                &user,
                variant.framing,
                after,
            )?;
            let records = records_of(origin, &path);
            if records.iter().any(|r| r.body_complete) {
                Ok(())
            } else {
                Err(format!(
                    "expected the far server to have {path} with its body complete; its records:\n{}\nthe client saw {times:?}",
                    records
                        .iter()
                        .map(Seen::describe)
                        .collect::<Vec<_>>()
                        .join("\n")
                ))
            }
        }
    }
}

#[test]
fn a_request_in_flight_when_its_connection_reaches_its_60_seconds_is_served_whole() {
    // About 2.5 minutes (the 12 connections run at the same time: 48 s of
    // waits, 16 s of sending, then one connection waits up to 75 s for its
    // close). Red on the committed program, see the header.
    let mut setup = Setup::new(&OPEN_LOOPBACK);
    setup.options = setup.options.clone().memory_cap_mib(768);
    let place_of_files = Place::new("connection-limit");
    let root = place_of_files.root();
    let s = Storage::start_on(place_of_files, Some(&root), &setup.options);
    s.register(MARKETING);
    s.grant(MARKETING, FILE_WRITERS, "write");
    s.install(APP, "outbound.js", &[(MARKETING, "storage", "write")]);
    s.install(
        STREAM_PUT,
        "storage-stream-put.js",
        &[(MARKETING, "storage", "write")],
    );
    let mut variants = Vec::new();
    for kind in [Kind::ReadsItself, Kind::Put, Kind::Call] {
        for framing in [
            Framing::Chunked,
            Framing::Length(u64::try_from(BODY).unwrap()),
        ] {
            for _ in 0..2 {
                variants.push(Variant { kind, framing });
            }
        }
    }
    let origins: Vec<Origin> = variants
        .iter()
        .map(|_| {
            let origin = Origin::start(setup.cert().wire());
            allow_on(&s.vm, &origin.host());
            origin
        })
        .collect();
    let failures: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = variants
            .iter()
            .zip(&origins)
            .enumerate()
            .map(|(n, (variant, origin))| {
                let s = &s;
                scope.spawn(move || {
                    a_connection(s, *variant, n, origin)
                        .err()
                        .map(|e| format!("{variant:?}, connection {n}: {e}"))
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| {
                h.join()
                    .unwrap_or_else(|_| Some("a connection's thread panicked".to_owned()))
            })
            .collect()
    });
    assert!(
        failures.is_empty(),
        "{} of {} connections failed:\n\n{}",
        failures.len(),
        variants.len(),
        failures.join("\n\n")
    );
}
