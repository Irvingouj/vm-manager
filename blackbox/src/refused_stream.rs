//! What the tests of a refused call share about the stream it was given
//! (`outbound_streams.rs` for an outbound call, `storage_stream_put.rs` for
//! a put): what the code reads from the stream afterwards, as the program
//! does today, and the problems a case collects instead of stopping at the
//! first.
//!
//! A body the host feeds (the request's, a stored file's) is as it was after
//! the refusal, and the code reads what was left of it; a stream the code
//! made is empty, or locked when the refusal came from what locks it (the
//! Resource, the host).

use serde_json::{Value, json};

/// The first 16 bytes of a [`crate::body::pattern_block`], as hex.
pub const HEAD_OF_ALL: &str = "000102030405060708090a0b0c0d0e0f";

/// The 16 bytes of a [`crate::body::pattern_block`] after its first 64 KiB
/// chunk, as hex.
pub const HEAD_AFTER_FIRST_CHUNK: &str = "191a1b1c1d1e1f202122232425262728";

/// Where a refusal came from, as the stream the code made sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// From what takes the stream first (the Resource, the host): the
    /// stream is left locked to its reader.
    Locks,
    /// From a check made before the stream is taken: the stream is left
    /// empty and not locked.
    Leaves,
}

/// What the code reads afterwards from the stream a refused call was given.
#[derive(Clone, Copy, Debug)]
pub struct After {
    /// How many bytes it reads.
    pub bytes: usize,
    /// The first 16 of them, as hex.
    pub first: &'static str,
    /// Words in the error a read throws, if one does.
    pub error: Option<&'static str>,
    /// Whether the stream is locked, before the read and after.
    pub locked: bool,
}

impl After {
    /// Nothing read, no error, not locked.
    pub const NOTHING: Self = Self {
        bytes: 0,
        first: "",
        error: None,
        locked: false,
    };
}

/// What the code reads afterwards from a stream of `source` (`request`,
/// `file` or the code's `own`), `unread` or begun before the call, when the
/// call was refused as `refusal` says.
pub fn expected_after(source: &str, state: &str, refusal: Refusal) -> After {
    match (source, state) {
        ("request", "unread") => After {
            bytes: 5000,
            first: HEAD_OF_ALL,
            ..After::NOTHING
        },
        ("file", "unread") => After {
            bytes: 102_400,
            first: HEAD_OF_ALL,
            ..After::NOTHING
        },
        ("file", _) => After {
            bytes: 36_864,
            first: HEAD_AFTER_FIRST_CHUNK,
            ..After::NOTHING
        },
        ("request", _) => After::NOTHING,
        _ if refusal == Refusal::Locks => After {
            error: Some("ReadableStream is locked to a reader"),
            locked: true,
            ..After::NOTHING
        },
        _ => After::NOTHING,
    }
}

/// Pushes a problem naming the case unless the two are equal.
pub fn expect_eq(
    case: &str,
    what: &str,
    expected: &Value,
    got: &Value,
    problems: &mut Vec<String>,
) {
    if expected != got {
        problems.push(format!("{case}: {what}: expected {expected}, got {got}"));
    }
}

/// Pushes a problem unless the text of `got` holds `words`.
pub fn expect_words(case: &str, what: &str, words: &str, got: &Value, problems: &mut Vec<String>) {
    if !got.as_str().is_some_and(|text| text.contains(words)) {
        problems.push(format!(
            "{case}: {what}: expected words {words:?}, got {got}"
        ));
    }
}

/// Checks what the code read after the refusal (`report["afterwards"]`)
/// against `expected`.
pub fn check_after(case: &str, report: &Value, expected: After, problems: &mut Vec<String>) {
    let after = &report["afterwards"];
    expect_eq(
        case,
        "bytes read",
        &json!(expected.bytes),
        &after["bytes"],
        problems,
    );
    expect_eq(
        case,
        "first 16 bytes",
        &json!(expected.first),
        &after["firstBytes"],
        problems,
    );
    match expected.error {
        None => expect_eq(case, "error", &Value::Null, &after["error"], problems),
        Some(words) => expect_words(case, "error", words, &after["error"], problems),
    }
    expect_eq(
        case,
        "locked",
        &json!(expected.locked),
        &after["locked"],
        problems,
    );
    expect_eq(
        case,
        "locked before",
        &json!(expected.locked),
        &after["lockedBefore"],
        problems,
    );
}
