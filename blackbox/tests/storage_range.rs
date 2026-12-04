//! Reading part of a file (CONTRACT.md, "Storage: Reading part of a file,
//! and reading on a condition"; ticket: Storage: read a file by range, and
//! answer a browser's Range request without reading the whole file).
//!
//! `get(key, { range })` through the SDK (`fixtures/sdk/files`, the route
//! `/read`) and through the raw interface (`fixtures/storage-stream-read.js`,
//! the route `/read-with`): the exact bytes, the file's whole `size`, the
//! `range` read and a body that ends after `range.length` bytes, for each
//! explicit form and every edge (suffix, open, zero length, `offset` at the
//! size, past the end, an empty file); the `Range` header read by the
//! platform (RFC 9110: whole file for no header, another unit, a malformed
//! value or several ranges; one range; a refusal `range-not-satisfiable`
//! carrying the file's size); arguments of the wrong shape (a `TypeError`
//! with nothing sent, `malformed` with no entry); the Operation log entry
//! that says the range read and never the bytes; and a range read of a
//! file of a gibibyte that asks the kernel for no more than the range.
//!
//! Time: seconds each. Worst case while red, the 1 GiB sparse file: the
//! fixture's route does not know `range`, so the program reads the file
//! whole, one request at a time, 1 GiB through its pipes at most.

use blackbox::http::User;
use blackbox::people::{nobody, rita, wanda};
use blackbox::scenario::assert_malformed;
use blackbox::storage::{
    FILE_READERS, FILE_WRITERS, FILES, MARKETING, Storage, assert_etag, assert_host_calls, op,
    place, place_sparse, sparse_pattern,
};
use blackbox::storage_range::{
    APP, assert_entry_says, assert_raw_range, assert_unsatisfiable, explicit, pattern, ranged,
    raw_bytes, raw_get, read_chars, sdk_get, sdk_get_owned, statement_for,
};
use serde_json::{Value, json};

/// The file most tests read: 1000 bytes that tell where they are.
const KEY: &str = "range/data.bin";
const SIZE: usize = 1000;

fn with_data() -> (Storage, Vec<u8>) {
    let s = ranged();
    let bytes = pattern(SIZE);
    place(&s.dir(MARKETING).join(KEY), &bytes);
    place(&s.dir(MARKETING).join("range/empty.bin"), b"");
    (s, bytes)
}

/// Fails unless `read` is a `file` answer of exactly the range `offset`,
/// `length` of `bytes`, with the file's whole size.
fn assert_read_range(
    read: &blackbox::storage_range::Read,
    bytes: &[u8],
    offset: usize,
    length: usize,
    context: &str,
) {
    assert_eq!(
        read.resolved["kind"],
        json!("file"),
        "{context}: expected a StoredFile, got {} {}",
        read.resolved,
        read.error
    );
    assert_eq!(
        read.range(),
        (u64::try_from(offset).ok(), u64::try_from(length).ok()),
        "{context}: the `range` the answer says: {}",
        read.resolved
    );
    assert_eq!(
        read.info()["size"].as_u64(),
        u64::try_from(bytes.len()).ok(),
        "{context}: `size` stays the whole file's"
    );
    assert_eq!(
        read.bytes(),
        bytes.get(offset..offset + length).unwrap_or_default(),
        "{context}: the bytes of the range"
    );
}

#[test]
fn each_explicit_range_reads_exactly_those_bytes_and_says_the_range_through_the_sdk() {
    let (s, bytes) = with_data();
    // (offset, length, suffix) as asked; the range that is read.
    type Asked = (Option<u64>, Option<u64>, Option<u64>);
    let cases: &[(Asked, (usize, usize))] = &[
        ((Some(100), Some(50), None), (100, 50)),
        ((Some(900), None, None), (900, 100)),
        ((None, Some(10), None), (0, 10)),
        ((None, None, Some(100)), (900, 100)),
        ((None, None, Some(1000)), (0, 1000)),
        ((None, None, Some(5000)), (0, 1000)),
        ((None, None, Some(0)), (1000, 0)),
        ((Some(0), Some(0), None), (0, 0)),
        ((Some(500), Some(0), None), (500, 0)),
        ((Some(990), Some(500), None), (990, 10)),
        ((Some(0), Some(1000), None), (0, 1000)),
        ((Some(0), Some(5000), None), (0, 1000)),
        ((Some(1000), None, None), (1000, 0)),
        ((Some(1000), Some(5), None), (1000, 0)),
        ((Some(999), Some(1), None), (999, 1)),
    ];
    for ((offset, length, suffix), (want_offset, want_length)) in cases {
        let query = explicit(*offset, *length, *suffix);
        let read = sdk_get_owned(&s, KEY, &query, &[]);
        assert_read_range(
            &read,
            &bytes,
            *want_offset,
            *want_length,
            &format!("offset {offset:?} length {length:?} suffix {suffix:?}"),
        );
    }
}

#[test]
fn a_get_with_no_range_says_the_whole_file_as_its_range_and_every_info_has_an_etag() {
    let (s, bytes) = with_data();
    let read = sdk_get(&s, &rita().in_groups(&[FILE_READERS]), KEY, &[], &[]);
    assert_read_range(&read, &bytes, 0, SIZE, "no options");
    let info = read.info();
    assert_etag(&info["etag"], "a get's etag");
    assert_eq!(
        info["httpEtag"],
        json!(format!("\"{}\"", info["etag"].as_str().unwrap_or_default())),
        "expected `httpEtag` the etag in double quotes: {info}"
    );
    // An empty options object is no range either.
    let empty = sdk_get(
        &s,
        &rita().in_groups(&[FILE_READERS]),
        KEY,
        &[("range", "none")],
        &[],
    );
    assert_read_range(&empty, &bytes, 0, SIZE, "an empty options object");
}

#[test]
fn a_range_of_an_empty_file_is_empty_and_an_offset_past_it_is_refused() {
    let (s, _) = with_data();
    for (offset, length, suffix, what) in [
        (Some(0), None, None, "offset 0"),
        (Some(0), Some(10), None, "offset 0 length 10"),
        (None, None, Some(5), "suffix 5"),
        (None, None, Some(0), "suffix 0"),
        (None, Some(3), None, "length 3"),
    ] {
        let read = sdk_get_owned(
            &s,
            "range/empty.bin",
            &explicit(offset, length, suffix),
            &[],
        );
        assert_read_range(&read, b"", 0, 0, &format!("the empty file, {what}"));
    }
    let refused = sdk_get_owned(&s, "range/empty.bin", &explicit(Some(1), None, None), &[]);
    assert_eq!(
        refused.error["errorCode"],
        json!("range-not-satisfiable"),
        "{}",
        refused.error
    );
    assert_eq!(
        refused.error["detail"]["size"],
        json!(0),
        "{}",
        refused.error
    );
    // No Range header reads the empty file whole; any range of it is refused.
    let whole = sdk_get_owned(
        &s,
        "range/empty.bin",
        &[("range".into(), "request".into())],
        &[],
    );
    assert_read_range(&whole, b"", 0, 0, "the empty file, no Range header");
    for header in ["bytes=0-0", "bytes=0-", "bytes=-5", "bytes=0-10"] {
        let refused = sdk_get_owned(
            &s,
            "range/empty.bin",
            &[("range".into(), "request".into())],
            &[("range", header)],
        );
        assert_eq!(
            refused.error["errorCode"],
            json!("range-not-satisfiable"),
            "any range of an empty file ({header}) is refused: {}",
            refused.error
        );
    }
}

#[test]
fn an_offset_past_the_end_rejects_with_a_platform_error_that_carries_the_size_and_is_logged_failed()
{
    let (s, _) = with_data();
    let read = sdk_get_owned(&s, KEY, &explicit(Some(1001), None, None), &[]);
    let error = &read.error;
    assert_eq!(error["isPlatformError"], json!(true), "{error}");
    assert_eq!(
        error["isRefused"],
        json!(false),
        "a failure, not a refusal: {error}"
    );
    assert_eq!(error["isOperationFailed"], json!(true), "{error}");
    assert_eq!(
        error["errorCode"],
        json!("range-not-satisfiable"),
        "{error}"
    );
    assert_eq!(error["kind"], json!("range-not-satisfiable"), "{error}");
    assert_eq!(
        error["detail"]["kind"],
        json!("range-not-satisfiable"),
        "{error}"
    );
    assert_eq!(
        error["detail"]["size"],
        json!(SIZE),
        "expected the failure to carry the whole size, so that code can write `Content-Range: bytes */{SIZE}`: {error}"
    );
    let entry = s.entry_of(&read.response);
    assert_entry_says(
        &entry,
        "storage.get",
        &format!("get {}", blackbox::storage::json_key(KEY)),
        "failed",
        Some("range-not-satisfiable"),
        None,
        "the refused range",
    );
    // An offset at the size is an empty range, not a refusal.
    let at_end = sdk_get_owned(&s, KEY, &explicit(Some(1000), None, None), &[]);
    assert_eq!(at_end.resolved["kind"], json!("file"), "{}", at_end.error);
    // A key with no file answers null, whatever the range.
    let none = sdk_get_owned(&s, "range/none.bin", &explicit(Some(5000), None, None), &[]);
    assert_eq!(none.resolved["kind"], json!("null"), "{}", none.error);
}

/// What a `Range` header does to a file of 1000 bytes.
enum Outcome {
    Range(usize, usize),
    Whole,
    Refused,
}

fn header_cases() -> Vec<(Option<&'static str>, Outcome)> {
    vec![
        (None, Outcome::Whole),
        (Some("bytes=0-0"), Outcome::Range(0, 1)),
        (Some("bytes=0-1"), Outcome::Range(0, 2)),
        (Some("bytes=2-5"), Outcome::Range(2, 4)),
        (Some("bytes=900-"), Outcome::Range(900, 100)),
        (Some("bytes=0-"), Outcome::Range(0, 1000)),
        (Some("bytes=-100"), Outcome::Range(900, 100)),
        (Some("bytes=-5000"), Outcome::Range(0, 1000)),
        (Some("bytes=990-5000"), Outcome::Range(990, 10)),
        (Some("bytes=999-999"), Outcome::Range(999, 1)),
        (Some("items=0-1"), Outcome::Whole),
        (Some("bytes=abc"), Outcome::Whole),
        (Some("bytes=5-2"), Outcome::Whole),
        (Some("bytes="), Outcome::Whole),
        (Some("garbage"), Outcome::Whole),
        (Some("bytes=0-1,5-6"), Outcome::Whole),
        (Some("bytes=0-1, 10-"), Outcome::Whole),
        (Some("bytes=1000-"), Outcome::Refused),
        (Some("bytes=1000-1010"), Outcome::Refused),
        (Some("bytes=5000-"), Outcome::Refused),
        (Some("bytes=-0"), Outcome::Refused),
    ]
}

#[test]
fn the_range_header_is_read_by_the_platform_as_rfc_9110_says_through_the_sdk() {
    let (s, bytes) = with_data();
    for (header, outcome) in header_cases() {
        let headers: Vec<(&str, &str)> = header.map(|h| ("range", h)).into_iter().collect();
        let context = format!("Range: {header:?}");
        // The request's own headers, and a Headers made by the code.
        let from_request = sdk_get(
            &s,
            &wanda().in_groups(&[FILE_WRITERS]),
            KEY,
            &[("range", "request")],
            &headers,
        );
        let made: Vec<(&str, &str)> = header
            .map(|h| vec![("range", "header"), ("range-text", h)])
            .unwrap_or_else(|| vec![("range", "header"), ("range-text", "")]);
        let from_made = sdk_get(&s, &wanda().in_groups(&[FILE_WRITERS]), KEY, &made, &[]);
        for (read, how) in [
            (&from_request, "the request's headers"),
            (&from_made, "a Headers"),
        ] {
            let context = format!("{context}, {how}");
            match outcome {
                Outcome::Range(offset, length) => {
                    assert_read_range(read, &bytes, offset, length, &context);
                }
                Outcome::Whole => assert_read_range(read, &bytes, 0, SIZE, &context),
                Outcome::Refused => {
                    assert_eq!(
                        read.error["errorCode"],
                        json!("range-not-satisfiable"),
                        "{context}: expected the refusal, got {} {}",
                        read.resolved,
                        read.error
                    );
                    assert_eq!(
                        read.error["detail"]["size"],
                        json!(SIZE),
                        "{context}: {}",
                        read.error
                    );
                }
            }
        }
    }
}

#[test]
fn arguments_that_are_no_range_are_a_type_error_and_nothing_is_sent_to_the_host() {
    let (s, _) = with_data();
    for case in [
        "offset-negative",
        "offset-fraction",
        "offset-nan",
        "offset-infinity",
        "offset-unsafe",
        "offset-string",
        "length-negative",
        "length-fraction",
        "suffix-negative",
        "suffix-fraction",
        "suffix-string",
        "empty",
        "suffix-and-offset",
        "suffix-and-length",
        "unknown-member",
        "number",
        "null",
        "string",
        "array",
    ] {
        let response =
            s.vm.request(APP, &format!("/range-type-error?what=range&case={case}"))
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .timeout(blackbox::sdk::SDK_REQUEST_TIMEOUT)
                .send();
        assert_eq!(response.status, 200, "{case}: {}", response.describe());
        let answer = response.json();
        assert_eq!(
            answer["error"]["isTypeError"],
            json!(true),
            "{case}: expected a TypeError before the host is asked, got {answer}"
        );
        assert_host_calls(&s.vm, &response, &[], case);
    }
}

#[test]
fn through_the_raw_interface_a_range_answers_exactly_its_bytes_its_range_the_size_and_an_etag() {
    let (s, bytes) = with_data();
    let cases: Vec<(Value, usize, usize)> = vec![
        (json!({ "offset": 100, "length": 50 }), 100, 50),
        (json!({ "offset": 900 }), 900, 100),
        (json!({ "length": 50 }), 0, 50),
        (json!({ "offset": 0, "length": 0 }), 0, 0),
        (json!({ "offset": 1000 }), 1000, 0),
        (json!({ "offset": 990, "length": 500 }), 990, 10),
        (json!({ "suffix": 100 }), 900, 100),
        (json!({ "suffix": 5000 }), 0, 1000),
        (json!({ "suffix": 0 }), 1000, 0),
        (json!({ "header": "bytes=10-19" }), 10, 10),
        (json!({ "header": "bytes=990-" }), 990, 10),
        (json!({ "header": "bytes=-5" }), 995, 5),
        (json!({ "header": "bytes=0-" }), 0, 1000),
        (json!({ "header": "items=1-2" }), 0, 1000),
        (json!({ "header": "bytes=1-2,4-5" }), 0, 1000),
        (json!({ "header": "bytes=abc" }), 0, 1000),
        (json!({ "header": "" }), 0, 1000),
    ];
    for (range, offset, length) in cases {
        let answer = raw_get(&s, KEY, &json!({ "range": range }));
        assert_raw_range(
            &answer,
            &bytes,
            SIZE,
            offset,
            length,
            &format!("range {range}"),
        );
        assert_etag(&answer["ok"]["etag"], &format!("range {range}"));
        assert!(
            answer["ok"].get("not_served").is_none(),
            "a read that was served has no `not_served`: {answer}"
        );
    }
    // No range: the whole file, `range` always there.
    let whole = raw_get(&s, KEY, &json!({}));
    assert_raw_range(&whole, &bytes, SIZE, 0, SIZE, "no range");
}

#[test]
fn through_the_raw_interface_a_range_that_cannot_be_satisfied_is_a_failure_that_carries_the_size() {
    let (s, _) = with_data();
    for range in [
        json!({ "offset": 1001 }),
        json!({ "offset": 5000, "length": 1 }),
        json!({ "header": "bytes=1000-" }),
        json!({ "header": "bytes=1000-1010" }),
        json!({ "header": "bytes=-0" }),
    ] {
        let answer = raw_get(&s, KEY, &json!({ "range": range }));
        assert_unsatisfiable(&answer, SIZE, &format!("range {range}"));
        assert!(
            answer["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty()),
            "expected a message: {answer}"
        );
    }
    let empty = raw_get(
        &s,
        "range/empty.bin",
        &json!({ "range": { "header": "bytes=0-0" } }),
    );
    assert_unsatisfiable(&empty, 0, "any range of an empty file");
    let empty = raw_get(&s, "range/empty.bin", &json!({ "range": { "offset": 1 } }));
    assert_unsatisfiable(&empty, 0, "an offset past an empty file");
    // A key with no file answers null first.
    let none = raw_get(
        &s,
        "range/none.bin",
        &json!({ "range": { "offset": 1001 } }),
    );
    assert!(
        none["ok"].is_null() && none.get("error").is_none(),
        "{none}"
    );
}

#[test]
fn a_range_or_a_condition_of_the_wrong_shape_is_malformed_with_no_entry_and_nothing_touched() {
    let (s, _) = with_data();
    let long = "x".repeat(4097);
    let exactly_4_kib = "x".repeat(4096);
    let wrong: Vec<(Value, &str)> = vec![
        (json!({ "range": { "offset": -1 } }), "a negative offset"),
        (json!({ "range": { "offset": 1.5 } }), "a fractional offset"),
        (
            json!({ "range": { "offset": "1" } }),
            "an offset that is a string",
        ),
        (json!({ "range": { "length": -1 } }), "a negative length"),
        (json!({ "range": { "suffix": -1 } }), "a negative suffix"),
        (json!({ "range": { "suffix": 1.5 } }), "a fractional suffix"),
        (
            json!({ "range": { "suffix": 1, "offset": 1 } }),
            "suffix beside offset",
        ),
        (
            json!({ "range": { "suffix": 1, "length": 1 } }),
            "suffix beside length",
        ),
        (
            json!({ "range": { "header": "bytes=0-1", "offset": 1 } }),
            "header beside offset",
        ),
        (json!({ "range": {} }), "an empty range"),
        (json!({ "range": 5 }), "a range that is a number"),
        (json!({ "range": null }), "a null range"),
        (json!({ "range": "bytes=0-1" }), "a range that is a string"),
        (
            json!({ "range": { "header": 5 } }),
            "a header that is a number",
        ),
        (
            json!({ "range": { "header": long } }),
            "a Range header of more than 4 KiB",
        ),
        (
            json!({ "range": { "offset": 1, "whence": "end" } }),
            "an unknown member of a range",
        ),
        (json!({ "only_if": 5 }), "an only_if that is a number"),
        (json!({ "only_if": null }), "a null only_if"),
        (json!({ "only_if": {} }), "an empty only_if"),
        (
            json!({ "only_if": { "headers": {} } }),
            "an only_if with no header",
        ),
        (
            json!({ "only_if": { "etag_matches": 1 } }),
            "an etag that is a number",
        ),
        (
            json!({ "only_if": { "uploaded_before": "yesterday" } }),
            "a time that is no RFC 3339",
        ),
        (
            json!({ "only_if": { "uploaded_after": 1_764_843_330 } }),
            "a time that is a number",
        ),
        (
            json!({ "only_if": { "etag_matches": "a", "headers": { "if_match": "\"a\"" } } }),
            "conditions beside headers",
        ),
        (
            json!({ "only_if": { "headers": { "if_foo": "x" } } }),
            "an unknown header",
        ),
        (
            json!({ "only_if": { "headers": { "if_match": 1 } } }),
            "a header text that is a number",
        ),
        (
            json!({ "only_if": { "headers": { "if_match": long } } }),
            "an If-Match of more than 4 KiB",
        ),
        (
            json!({ "only_if": { "headers": { "if_range": long } } }),
            "an If-Range of more than 4 KiB",
        ),
        (
            json!({ "only_if": { "etag_matches": "a", "whence": 1 } }),
            "an unknown member of only_if",
        ),
    ];
    let before = s.log().len();
    for (arguments, what) in &wrong {
        let mut call = json!({ "resource": MARKETING, "key": KEY });
        if let (Some(into), Some(from)) = (call.as_object_mut(), arguments.as_object()) {
            for (name, value) in from {
                into.insert(name.clone(), value.clone());
            }
        }
        let answer = s.as_writer(&op("storage.get", &call));
        assert_malformed(&answer, what);
    }
    // `range` and `only_if` are `get`'s alone.
    for operation in ["storage.head", "storage.delete", "storage.list"] {
        let answer = s.as_writer(&op(
            operation,
            &json!({ "resource": MARKETING, "key": KEY, "prefix": "", "range": { "offset": 0 } }),
        ));
        assert_malformed(&answer, &format!("a range given to {operation}"));
    }
    assert_eq!(
        s.log().len(),
        before,
        "expected no Operation log entry for a malformed call"
    );
    // The edge that is taken: a header text of exactly 4 KiB.
    let taken = s.as_writer(&op(
        "storage.get",
        &json!({ "resource": MARKETING, "key": KEY, "range": { "header": exactly_4_kib } }),
    ));
    assert!(
        taken["ok"].is_object(),
        "a Range header of exactly 4 KiB is taken (read as no range): {taken}"
    );
}

#[test]
fn the_operation_log_says_the_range_that_was_read_and_never_the_bytes() {
    let s = ranged();
    let secret = "THE-BYTES-OF-THE-RANGE-MUST-NOT-BE-LOGGED";
    let mut bytes = pattern(1000);
    bytes.splice(100..100 + secret.len(), secret.bytes());
    place(&s.dir(MARKETING).join(KEY), &bytes);
    let writer_user: User = wanda().in_groups(&[FILE_WRITERS]);
    // (the arguments of the get, the statement, outcome, error, rows)
    type Logged = (
        Value,
        String,
        &'static str,
        Option<&'static str>,
        Option<u64>,
    );
    let cases: Vec<Logged> = vec![
        (
            json!({}),
            format!("get {}", blackbox::storage::json_key(KEY)),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "offset": 100, "length": 50 } }),
            statement_for(KEY, 100, 50),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "suffix": 100 } }),
            statement_for(KEY, 900, 100),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "offset": 990, "length": 500 } }),
            statement_for(KEY, 990, 10),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "offset": 1000 } }),
            statement_for(KEY, 1000, 0),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "header": "bytes=0-" } }),
            statement_for(KEY, 0, 1000),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "header": "bytes=-5" } }),
            statement_for(KEY, 995, 5),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "header": "items=1-2" } }),
            format!("get {}", blackbox::storage::json_key(KEY)),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "header": "bytes=1-2,4-5" } }),
            format!("get {}", blackbox::storage::json_key(KEY)),
            "allowed",
            None,
            Some(1),
        ),
        (
            json!({ "range": { "offset": 1001 } }),
            format!("get {}", blackbox::storage::json_key(KEY)),
            "failed",
            Some("range-not-satisfiable"),
            None,
        ),
    ];
    for (arguments, statement, outcome, error, rows) in cases {
        let mut call = json!({ "resource": MARKETING, "key": KEY });
        if let (Some(into), Some(from)) = (call.as_object_mut(), arguments.as_object()) {
            for (name, value) in from {
                into.insert(name.clone(), value.clone());
            }
        }
        let (response, _) = s.one(&writer_user, FILES, &op("storage.get", &call));
        let entry = s.entry_of(&response);
        assert_entry_says(
            &entry,
            "storage.get",
            &statement,
            outcome,
            error,
            rows,
            &format!("a get with {arguments}"),
        );
        assert!(
            !entry.to_string().contains(secret),
            "expected no byte of the file in the entry: {entry}"
        );
    }
    // No file: the statement is as before, and no row.
    let (response, _) = s.one(
        &writer_user,
        FILES,
        &op(
            "storage.get",
            &json!({ "resource": MARKETING, "key": "range/none.bin", "range": { "offset": 5 } }),
        ),
    );
    let entry = s.entry_of(&response);
    assert_entry_says(
        &entry,
        "storage.get",
        &format!("get {}", blackbox::storage::json_key("range/none.bin")),
        "allowed",
        None,
        Some(0),
        "a ranged get of a key with no file",
    );
    // Refused for want of a Grant: the usual entry, `refused`, no range said.
    let (response, _) = s.one(
        &nobody(),
        FILES,
        &op(
            "storage.get",
            &json!({ "resource": MARKETING, "key": KEY, "range": { "offset": 5 } }),
        ),
    );
    let entry = s.entry_of(&response);
    assert_eq!(entry["outcome"], json!("refused"), "{entry}");
    assert_eq!(entry["reason"], json!("no-grant"), "{entry}");
    assert!(
        !entry["statement"]
            .as_str()
            .unwrap_or_default()
            .contains("range 5"),
        "a refused call has read no range: {entry}"
    );
}

#[test]
fn a_range_at_the_end_of_a_file_of_a_gibibyte_asks_the_kernel_for_the_range_and_not_the_file() {
    // A sparse file of 1 GiB (16 patterned blocks of 64 KiB, the rest holes).
    // The range crosses the start of the block at 512 MiB: 100 zero bytes,
    // then 100 bytes of that block's pattern. `rchar` of the program and its
    // engine processes (what they asked the kernel to read) must rise by
    // much less than the file: a program that reads the file to find the
    // range reads 1 GiB.
    const GIB: u64 = 1024 * 1024 * 1024;
    let s = ranged();
    let path = s.dir(MARKETING).join("big/gib.bin");
    place_sparse(&path, GIB);
    let at = 8 * 64 * 1024 * 1024_usize; // block 8
    let pid = s.vm.pid();
    // Warm up: whatever the route allocates and reads the first time.
    let warm = raw_get(&s, KEY, &json!({}));
    assert!(warm["ok"].is_null(), "{warm}");
    let before = read_chars(pid);
    let began = std::time::Instant::now();
    let answer = raw_get(
        &s,
        "big/gib.bin",
        &json!({ "range": { "offset": at - 100, "length": 200 } }),
    );
    let took = began.elapsed();
    let after = read_chars(pid);
    let mut want = vec![0_u8; 100];
    want.extend(sparse_pattern(8, 100));
    assert_eq!(answer["ok"]["size"], json!(GIB), "{answer}");
    assert_eq!(
        answer["ok"]["range"],
        json!({ "offset": at - 100, "length": 200 }),
        "{answer}"
    );
    assert_eq!(raw_bytes(&answer), want, "the bytes of the range");
    assert!(
        after.saturating_sub(before) <= 8 * 1024 * 1024,
        "expected the program and its engines to ask the kernel for at most 8 MiB to read 200 bytes at the end of a file of 1 GiB, they asked for {} MiB",
        after.saturating_sub(before) / (1024 * 1024)
    );
    assert!(
        took < std::time::Duration::from_secs(5),
        "expected a range of 200 bytes of a file of 1 GiB in well under 5 s, it took {took:?}"
    );
    // The same through a suffix and a Range header.
    for range in [json!({ "suffix": 200 }), json!({ "header": "bytes=-200" })] {
        let answer = raw_get(&s, "big/gib.bin", &json!({ "range": range }));
        assert_eq!(
            answer["ok"]["range"],
            json!({ "offset": GIB - 200, "length": 200 }),
            "{answer}"
        );
        assert_eq!(raw_bytes(&answer).len(), 200, "{answer}");
    }
}
