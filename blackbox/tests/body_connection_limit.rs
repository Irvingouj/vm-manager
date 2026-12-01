//! The platform closes a connection at its limit while the client is still
//! sending the body: the body has failed, not ended (CONTRACT.md, "Outbound
//! calls", "Time", the end of the paragraph on a body the platform reads for
//! the code: "And it holds when it is the platform that closes the connection
//! while the client is still sending the body: a connection is open for at
//! most 60 seconds under `vibe serve` ("What an Application is handed": the
//! limit on one connection's life), and a request in flight on it when that
//! time passes loses its client as if the client had gone away: the code runs
//! on, and its request's body has failed, not ended"; ticket #100).
//!
//! One kept connection (HTTP/1.1 keep-alive) a round. Its 60 seconds count
//! from when it was accepted, whatever was served on it, so it is kept busy:
//! request 1 and request 2 each `GET /wait?ms=24000` (answered after 24 s,
//! the request's own limit is 30), which brings it to about 48 s; then, at
//! once, request 3 on the same connection: a `POST` whose body is sent in
//! pieces of 16 KiB, one every 250 ms, for up to 25 s, never whole (the
//! connection is closed under it at about 60 s). A write that fails, or an
//! end of the connection read, is the expected end of the client's part. For
//! every connection the test asserts that the platform did close it between
//! 55 and 70 seconds after it was opened, while request 3 was in flight
//! (otherwise it did not test what it says: `the connection was not closed
//! under the request`, with the times).
//!
//! Three kinds of request 3, each with the body's length said both ways
//! (chunked; `content-length: 4194304`), two connections each, 12 in all,
//! at the same time on threads of their own (the test takes about 80
//! seconds):
//!
//! - the code reads the body itself (`/read-own-body`, both forms): its
//!   `printed` record says `rejected`, never `read whole <n>` or `stream
//!   done <n>`;
//! - the body given to a put that is awaited, a file already at the key: its
//!   entry `failed` with `error` `body-failed` within 15 s of the
//!   connection's end, never `allowed`; the file as it was; `.vibe-staging/`
//!   empty;
//! - the body passed on to a `fetch` that is awaited: the entry `failed`
//!   with `error` `body-failed`, never `allowed`; the far server has no
//!   record of the round's path with `body_complete` true.
//!
//! Collected: one failure at the end with every failed connection in full
//! (what the client saw and when, the record or entries found).
//!
//! Red now: expected for the reading (the end of the connection may end the
//! body as a clean end of what was read). Worst case while red: a put that
//! lands about 0.7 MiB as a whole file, a far server that records them as
//! complete; no memory at stake. Cap 768 MiB for the program and its engine
//! processes; the far servers and the program are ended when dropped,
//! whatever happens. One program.

use std::time::{Duration, Instant};

use blackbox::User;
use blackbox::body::{Framing, MIB, Raw, pattern_block};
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
const PIECES: usize = 100;
const HOLD_MS: u64 = 24_000;
const NOTICED_WITHIN: Duration = Duration::from_secs(15);
const SIXTY: (Duration, Duration) = (Duration::from_secs(55), Duration::from_secs(70));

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

/// What the client saw: when each of the two answers came, when the
/// connection was found closed, counted from when it was opened.
#[derive(Debug)]
struct Times {
    answers: Vec<Duration>,
    closed: Option<Duration>,
}

fn the_client(
    s: &Storage,
    host: &str,
    target: &str,
    user: &User,
    framing: Framing,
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
    let mut closed = None;
    rounds(PIECES, PACE, |_| {
        if closed.is_none() {
            let sent = match framing {
                Framing::Chunked => raw.send_chunk(&piece),
                _ => raw.write(&piece),
            };
            if sent.is_err() || raw.peer_closed() {
                closed = Some(opened.elapsed());
            }
        }
    });
    let times = Times { answers, closed };
    match times.closed {
        Some(at) if (SIXTY.0..=SIXTY.1).contains(&at) => Ok(times),
        _ => Err(format!(
            "the connection was not closed under the request: it should have been closed between {:?} and {:?} after it was opened, the client saw the answers of requests 1 and 2 at {:?} and the connection closed at {:?}",
            SIXTY.0, SIXTY.1, times.answers, times.closed
        )),
    }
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
    match variant.kind {
        Kind::ReadsItself => {
            let form = if n.is_multiple_of(2) {
                "buffer"
            } else {
                "reader"
            };
            let times = the_client(
                s,
                &s.vm.host_of(APP),
                &format!("/read-own-body?form={form}"),
                &user,
                variant.framing,
            )?;
            match printed_by(s, &user) {
                Some(message) if message.ends_with("rejected") => Ok(()),
                other => Err(format!(
                    "expected the read to reject, the code printed {other:?}; the client saw {times:?}"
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
            )?;
            let statement = format!("put \"{key}\"");
            let entries = the_entries_of(s, &user, "storage.put", Some(&statement));
            match entries.as_slice() {
                [one] if one["outcome"] == "failed" && one["error"] == "body-failed" => {}
                _ => {
                    return Err(format!(
                        "expected one entry, `failed` with `error` `body-failed` within {NOTICED_WITHIN:?} of the connection's end, never `allowed`, got {} :\n{}\nthe client saw {times:?}",
                        entries.len(),
                        blackbox::scenario::lines(&entries)
                    ));
                }
            }
            if std::fs::read(s.dir(MARKETING).join(&key)).ok().as_deref() != Some(before.as_slice())
            {
                return Err(format!(
                    "expected the file at the key to be as it was; the client saw {times:?}"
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
            )?;
            let entries = the_entries_of(s, &user, "fetch", None);
            let records = records_of(origin, &path);
            let described = records
                .iter()
                .map(Seen::describe)
                .collect::<Vec<_>>()
                .join("\n");
            match entries.as_slice() {
                [one] if one["outcome"] == "failed" && one["error"] == "body-failed" => {}
                _ => {
                    return Err(format!(
                        "expected one `fetch` entry, `failed` with `error` `body-failed`, never `allowed`, got {} :\n{}\nthe far server's records of {path}:\n{described}\nthe client saw {times:?}",
                        entries.len(),
                        blackbox::scenario::lines(&entries)
                    ));
                }
            }
            if records.iter().any(|r| r.body_complete) {
                return Err(format!(
                    "expected the far server to see the body cut, never complete; its records of {path}:\n{described}\nthe client saw {times:?}"
                ));
            }
            Ok(())
        }
    }
}

#[test]
fn a_request_in_flight_when_the_platform_closes_the_connection_at_its_limit_has_its_body_failed_not_ended()
 {
    // Red now: expected for the reading. About 80 seconds (the 12
    // connections run at the same time: 48 s of waits, then up to 25 s of
    // sending, then up to 15 s to look). Worst case and cleanup: see the
    // header.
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
        for framing in [Framing::Chunked, Framing::Length(4 * MIB)] {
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
