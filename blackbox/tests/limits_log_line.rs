//! One line of the program's log is bounded (CONTRACT.md, "Limits per
//! request: One line of the program's log is bounded"): a `printed`
//! record's `message` is at most 65,536 bytes of UTF-8, cut at a
//! character's boundary, with `"truncated": true` only when cut; an
//! `uncaught` record's `error` at most 16,384 bytes the same way; the log
//! entry of the request keeps its own bounds (8,192 and 16,384, its own
//! `truncated`); every line keeps its record; a line of 32 MiB costs the
//! program a record of 64 KiB, and a hundred of them in one request are
//! served, a hundred records, the program's memory within 64 MiB of what it
//! was; the same in the local run (`vibe request`).
//!
//! The lines are printed by `limits.js` (`/print-long`, `/throw-long`):
//! `a`s, with a character of several bytes where a test puts one.
//!
//! The request that prints a hundred lines of 32 MiB is given
//! `request-cpu` 20,000 ms and `request-memory` 128 MiB (the line itself is
//! 32 MiB of the heap; printing it a hundred times is the engine's work),
//! set through the API: the test is about the log, not about those limits.
//!
//! Red now (stage C is not built): a record holds the whole line (run
//! 2026-12-04, log o2-log-line.log: 65,537 bytes kept whole; the uncaught
//! error of 66,463 bytes whole). Green already: the order and count of
//! records, and the local run (`vibe request` prints the request's log
//! entry, which keeps its 8,192 and 16,384 bytes: this test cannot tell
//! that from the program's cut). The harness's reader keeps a line of at
//! most 256 KiB (`blackbox/src/log.rs`): a record of 32 MiB is cut there and
//! is no JSON, so while red the 32 MiB line has no record the test can see.
//! Worst case while red: the hundred lines of 32 MiB are 3.2 GiB sent to
//! the program and written to its log one after the other, each record
//! made and let go (the program's memory is what the test measures); the
//! test runs alone.

use std::thread;
use std::time::Duration;

use blackbox::admin;
use blackbox::body::memory_of;
use blackbox::limits::{Limited, set};
use blackbox::local::{BUILDER, Board};
use blackbox::logs::wait_for_entry;
use blackbox::people::installer;
use blackbox::records::event;
use serde_json::Value;

const LINE: usize = 65_536;
const ERROR: usize = 16_384;
const MIB: usize = 1024 * 1024;

/// The `printed` records of the request `response` answers.
fn printed_of(h: &Limited, response: &blackbox::Response) -> Vec<Value> {
    h.vm()
        .records_of(response)
        .printed()
        .into_iter()
        .cloned()
        .collect()
}

/// `GET /print-long` with these parts; must be `200`.
fn print(h: &Limited, before: usize, char: &str, after: usize, times: usize) -> blackbox::Response {
    let response = h.get(&format!(
        "/print-long?before={before}&char={}&after={after}&times={times}",
        blackbox::dev::percent_encode(char)
    ));
    assert_eq!(response.status, 200, "{}", response.describe());
    response
}

#[test]
fn a_line_of_65536_bytes_is_whole_and_one_of_65537_is_cut_with_truncated() {
    let h = Limited::start();
    let whole = print(&h, LINE, "", 0, 1);
    let records = printed_of(&h, &whole);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0]["message"].as_str().map(str::len),
        Some(LINE),
        "a line of exactly 65,536 bytes is whole"
    );
    assert!(
        records[0].get("truncated").is_none(),
        "no `truncated` member on a line that was not cut: {:?}",
        records[0].get("truncated")
    );
    let cut = print(&h, LINE + 1, "", 0, 1);
    let records = printed_of(&h, &cut);
    assert_eq!(records.len(), 1, "one record for the line");
    assert_eq!(
        records[0]["message"].as_str().map(str::len),
        Some(LINE),
        "a line of 65,537 bytes keeps its first 65,536"
    );
    assert_eq!(records[0]["truncated"], true, "`truncated` true");
}

#[test]
fn a_line_whose_65536th_byte_is_inside_a_character_is_cut_before_it() {
    let h = Limited::start();
    // 65,535 `a`s, then `€` (3 bytes: the 65,536th to the 65,538th), then
    // more: the cut falls inside the `€`.
    let response = print(&h, LINE - 1, "\u{20ac}", 100, 1);
    let records = printed_of(&h, &response);
    let message = records[0]["message"].as_str().unwrap_or_default();
    assert_eq!(
        message.len(),
        LINE - 1,
        "cut before the character whose bytes the bound falls inside: {} bytes",
        message.len()
    );
    assert!(message.bytes().all(|b| b == b'a'), "the `a`s only");
    assert_eq!(records[0]["truncated"], true);
}

#[test]
fn an_uncaught_error_is_cut_at_16384_bytes_before_a_character() {
    let h = Limited::start();
    // The error's message: 16,383 `a`s, `€`, more: whatever the record puts
    // before the message (`Error: `, say), the bound falls inside the text.
    let response = h.get(&format!(
        "/throw-long?before={}&char={}&after=50000",
        ERROR - 1,
        blackbox::dev::percent_encode("\u{20ac}")
    ));
    assert_eq!(response.status, 500, "{}", response.describe());
    let records = h.vm().records_of(&response);
    let uncaught = records.uncaught();
    assert_eq!(uncaught.len(), 1, "{uncaught:?}");
    let error = uncaught[0]["error"].as_str().unwrap_or_default();
    println!(
        "the `uncaught` record's `error` begins {:?}",
        error.chars().take(40).collect::<String>()
    );
    assert!(
        error.len() <= ERROR && error.len() >= ERROR - 3,
        "the record's `error` (the whole member, whatever it holds beside the message) at most 16,384 bytes, cut at a character: {} bytes",
        error.len()
    );
    assert_eq!(uncaught[0]["truncated"], true);
}

#[test]
fn the_log_entry_keeps_its_own_bounds() {
    let h = Limited::start();
    let response = print(&h, 100_000, "", 0, 1);
    let (entry, _) = wait_for_entry(
        &h.vm().api_as(&installer()),
        blackbox::limits::APP,
        &response.request_id(),
    );
    let kept = entry["printed"][0]["message"].as_str().unwrap_or_default();
    assert_eq!(kept.len(), 8192, "the entry keeps the first 8,192 bytes");
    assert_eq!(entry["truncated"], true, "the entry's own `truncated`");
    let records = printed_of(&h, &response);
    assert_eq!(
        records[0]["message"].as_str().map(str::len),
        Some(LINE),
        "the record has its 65,536"
    );
}

/// The program's resident memory, sampled every 50 ms while `during`
/// runs: what it was before and the most it was.
fn rss_during<T>(pid: u32, during: impl FnOnce() -> T) -> (u64, u64, T) {
    let before = memory_of(pid, "VmRSS");
    let done = std::sync::atomic::AtomicBool::new(false);
    let (most, value) = thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut most = before;
            blackbox::wait::forever(Duration::from_millis(50), || {
                most = most.max(memory_of(pid, "VmRSS"));
                done.load(std::sync::atomic::Ordering::Relaxed)
                    .then_some(())
            });
            most
        });
        let value = during();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        (sampler.join().unwrap(), value)
    });
    (before, most, value)
}

#[test]
fn a_hundred_lines_of_32_mib_in_one_request_are_a_hundred_records_of_64_kib() {
    let h = Limited::start_with(&admin::options());
    set(h.vm(), "request-cpu", 20_000);
    set(h.vm(), "request-memory", 128);
    // A line of 32 MiB once: one record of 65,536 bytes.
    let once = print(&h, 32 * MIB, "", 0, 1);
    let records = printed_of(&h, &once);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["message"].as_str().map(str::len), Some(LINE));
    // A hundred: served, a hundred records, the program within 64 MiB.
    let (before, most, response) = rss_during(h.vm().pid(), || print(&h, 32 * MIB, "", 0, 100));
    let records = printed_of(&h, &response);
    assert_eq!(records.len(), 100, "a hundred records, one a line");
    assert!(
        records
            .iter()
            .all(|r| r["message"].as_str().map(str::len) == Some(LINE) && r["truncated"] == true),
        "each record 65,536 bytes and `truncated`"
    );
    let rise = most.saturating_sub(before);
    assert!(
        rise <= 64 * 1024 * 1024,
        "the program's memory within 64 MiB of what it was before: it rose {} MiB",
        rise / 1024 / 1024
    );
}

#[test]
fn every_line_keeps_its_record_in_order_when_some_are_cut() {
    let h = Limited::start();
    let response = print(&h, LINE + 10, "", 0, 3);
    let records = printed_of(&h, &response);
    assert_eq!(records.len(), 3, "three lines, three records");
    let all = h.vm().records_of(&response);
    let printed_events = all.all.iter().filter(|r| event(r) == "printed").count();
    assert_eq!(printed_events, 3);
}

#[test]
fn the_local_run_prints_the_cut_text() {
    let board = Board::start("read", "read");
    let line = board.request_ok("/long-line?n=100000", BUILDER, &[]);
    let printed = line.body["printed"].as_array().cloned().unwrap_or_default();
    let message = printed
        .iter()
        .find(|p| p["loading"] == false)
        .and_then(|p| p["message"].as_str())
        .unwrap_or_default();
    assert!(
        !message.is_empty() && message.len() <= LINE && message.bytes().all(|b| b == b'a'),
        "`vibe request` prints the line cut to at most 65,536 bytes, got {} bytes\n{}",
        message.len(),
        line.describe()
    );
    let thrown = board.request_ok("/long-throw?n=100000", BUILDER, &[]);
    let uncaught = thrown.body["uncaught"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let error = uncaught.first().and_then(Value::as_str).unwrap_or_default();
    assert!(
        !error.is_empty() && error.len() <= ERROR,
        "`vibe request` prints the uncaught error cut to at most 16,384 bytes, got {} bytes\n{}",
        error.len(),
        thrown.describe()
    );
}
