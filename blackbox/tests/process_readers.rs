//! A reader that stops reading does not hold up the other requests of its
//! Application (CONTRACT.md, "Each Application's code runs in a process of
//! its own: What the boundary does not change for a request"; ADR 0024, "A
//! body never crosses whole ... held to the channel's window"; review of
//! stage 2, finding 2).
//!
//! One request opens 16 Storage files of 1 MiB each (a request may hold 16
//! open), reads one piece of each and waits 10 seconds without reading more.
//! The bodies the host was feeding are then not read, and what is in flight
//! on the channel to the engine process for them must not use up what the
//! other requests of the Application need: 20 plain requests, one after
//! another, each making one `whoami`, are each answered `200` within 2
//! seconds, and the slow one is answered `200` in the end. The same with 8
//! outbound answers of 1 MiB left unread.
//!
//! Each test bounds itself: its requests are given 60 seconds at most.
//! Worst case while red: the 20 plain requests each wait until the slow one
//! ends (10 seconds); nothing allocates beyond the files and the answers
//! (16 MiB and 8 MiB) in the program's and the engine process's buffers.
//! The program is ended by the rig at its own cap (4 GiB) and by the harness
//! whatever the test did.

use std::time::{Duration, Instant};

use blackbox::User;
use blackbox::outbound::{APP, Reply, listed};
use blackbox::people::{bob, wanda};
use blackbox::storage::{FILE_WRITERS, MARKETING, STREAM_READ, Storage, place};
use serde_json::json;

/// How long the slow request waits without reading.
const HOLD: Duration = Duration::from_secs(10);
/// How long after the slow request began the plain ones begin.
const LATER: Duration = Duration::from_secs(1);
/// What each plain request is given.
const QUICK: Duration = Duration::from_secs(2);
const PLAIN: usize = 20;

/// Red now: not known; finding 2 of the review says one 1 MiB window of the
/// channel is shared by every exchange of it, and 16 streams with a reader
/// parked use it all, so the plain requests would wait until the slow one
/// ends. Passes if the program holds a window per stream that cannot starve
/// the others.
#[test]
fn sixteen_storage_files_read_one_piece_and_left_do_not_hold_up_the_applications_other_requests() {
    let s = Storage::ready_streams();
    let keys: Vec<String> = (0..16).map(|n| format!("held/file-{n:02}.bin")).collect();
    for key in &keys {
        place(&s.dir(MARKETING).join(key), &vec![b'x'; 1024 * 1024]);
    }

    let (slow, quick) = std::thread::scope(|scope| {
        let slow = scope.spawn(|| {
            s.vm.request(STREAM_READ, "/hold-pieces")
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .method("POST")
                .json(&json!({
                    "resource": MARKETING,
                    "keys": keys,
                    "holdMs": HOLD.as_millis(),
                }))
                .timeout(Duration::from_secs(60))
                .try_send()
        });
        std::thread::sleep(LATER);
        let quick: Vec<(Duration, Result<u16, String>)> = (0..PLAIN)
            .map(|_| {
                let began = Instant::now();
                let answered =
                    s.vm.request(STREAM_READ, "/whoami-one")
                        .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                        .method("POST")
                        .json(&json!({}))
                        .timeout(Duration::from_secs(60))
                        .try_send()
                        .map(|r| r.status);
                (began.elapsed(), answered)
            })
            .collect();
        (slow.join().expect("the slow request's thread"), quick)
    });

    let late: Vec<String> = quick
        .iter()
        .enumerate()
        .filter_map(|(n, (took, answered))| match answered {
            Ok(200) if *took <= QUICK => None,
            other => Some(format!("request {n}: {other:?} after {took:?}")),
        })
        .collect();
    assert!(
        late.is_empty(),
        "expected each of the {PLAIN} plain requests, made while another request of the Application held 16 open files with one piece of each read, to be answered `200` within {QUICK:?}, these were not:\n{}",
        late.join("\n")
    );
    let slow = slow.unwrap_or_else(|e| panic!("expected the slow request to be answered: {e}"));
    assert_eq!(slow.status, 200, "the slow request: {}", slow.describe());
    assert_eq!(
        slow.json()["held"],
        16,
        "expected the slow request to have held 16 files, got {}",
        slow.text()
    );
}

/// Red now: as above, for the answers of outbound calls (8 calls at once is
/// what a request may hold, "Outbound calls: Bounds"). Not known.
#[test]
fn eight_outbound_answers_read_one_piece_and_left_do_not_hold_up_the_applications_other_requests() {
    let (o, origin) = listed();
    origin.script(|_| {
        Reply::new(200)
            .header("content-type", "application/octet-stream")
            .pattern(1024 * 1024)
    });
    let target = origin.url("/answer");

    let (slow, quick) = std::thread::scope(|scope| {
        let slow = scope.spawn(|| {
            o.vm.request(
                APP,
                &format!("/hold-pieces?url={target}&n=8&ms={}", HOLD.as_millis()),
            )
            .as_user(&bob())
            .timeout(Duration::from_secs(60))
            .try_send()
        });
        std::thread::sleep(LATER);
        let quick: Vec<(Duration, Result<u16, String>)> = (0..PLAIN)
            .map(|_| {
                let began = Instant::now();
                let answered =
                    o.vm.request(APP, "/whoami")
                        .as_user(&User::new("bob"))
                        .timeout(Duration::from_secs(60))
                        .try_send()
                        .map(|r| r.status);
                (began.elapsed(), answered)
            })
            .collect();
        (slow.join().expect("the slow request's thread"), quick)
    });

    let late: Vec<String> = quick
        .iter()
        .enumerate()
        .filter_map(|(n, (took, answered))| match answered {
            Ok(200) if *took <= QUICK => None,
            other => Some(format!("request {n}: {other:?} after {took:?}")),
        })
        .collect();
    assert!(
        late.is_empty(),
        "expected each of the {PLAIN} plain requests, made while another request of the Application held 8 outbound answers with one piece of each read, to be answered `200` within {QUICK:?}, these were not:\n{}",
        late.join("\n")
    );
    let slow = slow.unwrap_or_else(|e| panic!("expected the slow request to be answered: {e}"));
    assert_eq!(slow.status, 200, "the slow request: {}", slow.describe());
    assert_eq!(
        slow.json()["held"],
        8,
        "expected the slow request to have held 8 answers, got {}",
        slow.text()
    );
}
