//! Reading on a condition (CONTRACT.md, "Storage: Reading part of a file,
//! and reading on a condition"; ticket: Storage: read a file by range, and
//! answer a browser's Range request without reading the whole file).
//!
//! `etag` and `httpEtag` on every `FileInfo` (the same for every read of an
//! unchanged file, new after every put, also of the same bytes, and after a
//! change in place by another hand); `onlyIf` through the SDK and through
//! the raw interface, each member and each header, RFC 9110 section
//! 13.2.2's order and precedence, `notServed`, `If-Range`; a file replaced
//! between two ranged reads never given as a mix; and the Operation log
//! entry of a read that was not served.
//!
//! A file's times are whole seconds: a test that needs a time before or
//! after the file's takes the file's own `lastModified` plus or minus 10
//! seconds.

use std::time::{Duration, SystemTime};

use blackbox::people::{rita, wanda};
use blackbox::storage::{FILE_READERS, FILE_WRITERS, MARKETING, Storage, assert_etag, place};
use blackbox::storage_range::{
    APP, assert_entry_says, assert_raw_range, etag_of, http_date, modified_of, ranged, raw_bytes,
    raw_get, rfc3339, sdk_get,
};
use serde_json::{Value, json};

const KEY: &str = "cond/a.txt";

/// A file of 1000 bytes of `fill` put through the raw interface: its
/// metadata.
fn put_file(s: &Storage, key: &str, fill: u8) -> Value {
    s.put_hex_ok(key, &[fill; 1000], Some("application/octet-stream"))
}

/// What a read came to: `file`, `null`, or the word of `notServed`.
fn came_to(read: &blackbox::storage_range::Read) -> String {
    match read.resolved["kind"].as_str() {
        Some("unserved") => read.resolved["notServed"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        Some(kind) => kind.to_owned(),
        None => format!("rejected {}", read.error),
    }
}

/// `GET /read` as the writer with the request's own headers as `onlyIf`.
fn with_headers(s: &Storage, headers: &[(&str, &str)]) -> blackbox::storage_range::Read {
    sdk_get(
        s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[("only-if", "request")],
        headers,
    )
}

#[test]
fn every_info_has_an_etag_and_an_http_etag_that_is_the_same_for_every_read_of_an_unchanged_file() {
    let s = ranged();
    let put = put_file(&s, KEY, b'A');
    assert_etag(&put["etag"], "the put's answer");
    let etag = put["etag"].as_str().unwrap_or_default().to_owned();
    // The raw interface: head, get and list say the one the put said.
    let headed = s.as_writer(&blackbox::storage::head(MARKETING, KEY));
    assert_eq!(headed["ok"]["etag"], json!(etag), "head: {headed}");
    let got = raw_get(&s, KEY, &json!({}));
    assert_eq!(got["ok"]["etag"], json!(etag), "get: {got}");
    let listed = s.as_writer(&blackbox::storage::list(
        MARKETING,
        &json!({ "prefix": "cond/" }),
    ));
    assert_eq!(
        listed["ok"]["files"][0]["etag"],
        json!(etag),
        "list: {listed}"
    );
    // The SDK: `httpEtag` is the etag in double quotes, on get, and on list
    // and head through `/list` and `/head`.
    let read = sdk_get(&s, &wanda().in_groups(&[FILE_WRITERS]), KEY, &[], &[]);
    assert_eq!(read.info()["etag"], json!(etag));
    assert_eq!(read.info()["httpEtag"], json!(format!("\"{etag}\"")));
    for path in [format!("/head?key={KEY}"), "/list?prefix=cond/".to_owned()] {
        let response =
            s.vm.request(APP, &path)
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .send();
        let json = response.json();
        let info = if path.starts_with("/head") {
            &json["info"]
        } else {
            &json["files"][0]
        };
        assert_eq!(info["etag"], json!(etag), "{path}: {json}");
        assert_eq!(
            info["httpEtag"],
            json!(format!("\"{etag}\"")),
            "{path}: {json}"
        );
    }
    // A second read of the unchanged file says the same.
    let again = sdk_get(&s, &wanda().in_groups(&[FILE_WRITERS]), KEY, &[], &[]);
    assert_eq!(etag_of(again.info()), etag);
}

#[test]
fn every_put_makes_a_new_etag_also_of_the_same_bytes_and_so_does_a_delete_then_a_put() {
    let s = ranged();
    let first = put_file(&s, KEY, b'A');
    let same_bytes = put_file(&s, KEY, b'A');
    assert_ne!(
        first["etag"], same_bytes["etag"],
        "expected a put of the same bytes to make a new etag (not a hash of the bytes): {first} {same_bytes}"
    );
    let deleted = s.as_writer(&blackbox::storage::delete(MARKETING, KEY));
    assert!(deleted["ok"].is_object(), "{deleted}");
    let third = put_file(&s, KEY, b'A');
    for earlier in [&first, &same_bytes] {
        assert_ne!(
            third["etag"], earlier["etag"],
            "expected a delete followed by a put to make a new etag: {third} {earlier}"
        );
    }
    let other = put_file(&s, "cond/b.txt", b'B');
    assert_etag(&other["etag"], "another file");
}

#[test]
fn a_file_changed_in_place_by_another_hand_has_a_new_etag_once_its_size_or_time_changed() {
    let s = ranged();
    let path = s.dir(MARKETING).join("cond/by-hand.bin");
    place(&path, &[1_u8; 100]);
    let first = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        "cond/by-hand.bin",
        &[],
        &[],
    );
    let again = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        "cond/by-hand.bin",
        &[],
        &[],
    );
    assert_eq!(
        etag_of(first.info()),
        etag_of(again.info()),
        "an unchanged file keeps its etag"
    );
    // The same size, another time of modification.
    place(&path, &[2_u8; 100]);
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(600))
        .unwrap();
    let by_time = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        "cond/by-hand.bin",
        &[],
        &[],
    );
    assert_ne!(
        etag_of(first.info()),
        etag_of(by_time.info()),
        "expected a new etag once the modification time changed"
    );
    // Another size.
    place(&path, &[3_u8; 150]);
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(600))
        .unwrap();
    let by_size = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        "cond/by-hand.bin",
        &[],
        &[],
    );
    assert_ne!(
        etag_of(by_time.info()),
        etag_of(by_size.info()),
        "expected a new etag once the size changed"
    );
    assert_etag(&by_size.info()["etag"], "a file placed by hand");
}

#[test]
fn only_if_given_as_its_members_holds_or_does_not_through_the_sdk() {
    let s = ranged();
    let put = put_file(&s, KEY, b'A');
    let etag = put["etag"].as_str().unwrap_or_default().to_owned();
    let at = modified_of(&json!({ "lastModified": put["last_modified"] }));
    let read = |query: &[(&str, String)], range: bool| {
        let mut q: Vec<(&str, &str)> = vec![("only-if", "explicit")];
        for (n, v) in query {
            q.push((n, v.as_str()));
        }
        if range {
            q.extend([("range", "explicit"), ("offset", "5000")]);
        }
        came_to(&sdk_get(
            &s,
            &wanda().in_groups(&[FILE_WRITERS]),
            KEY,
            &q,
            &[],
        ))
    };
    let t = |seconds: i64| rfc3339(at + seconds);
    let cases: Vec<(Vec<(&str, String)>, &str)> = vec![
        (vec![("etag-matches", etag.clone())], "file"),
        (
            vec![("etag-matches", "0123".to_owned())],
            "precondition-failed",
        ),
        (vec![("etag-does-not-match", etag.clone())], "not-modified"),
        (vec![("etag-does-not-match", "0123".to_owned())], "file"),
        (vec![("uploaded-before", t(0))], "file"),
        (vec![("uploaded-before", t(10))], "file"),
        (vec![("uploaded-before", t(-10))], "precondition-failed"),
        (vec![("uploaded-after", t(0))], "not-modified"),
        (vec![("uploaded-after", t(10))], "not-modified"),
        (vec![("uploaded-after", t(-10))], "file"),
        // RFC 9110 13.2.2: If-Unmodified-Since is ignored beside If-Match,
        // and If-Modified-Since beside If-None-Match.
        (
            vec![("etag-matches", etag.clone()), ("uploaded-before", t(-10))],
            "file",
        ),
        (
            vec![
                ("etag-matches", "0123".to_owned()),
                ("uploaded-before", t(10)),
            ],
            "precondition-failed",
        ),
        (
            vec![
                ("etag-does-not-match", "0123".to_owned()),
                ("uploaded-after", t(10)),
            ],
            "file",
        ),
        (
            vec![
                ("etag-does-not-match", etag.clone()),
                ("uploaded-after", t(-10)),
            ],
            "not-modified",
        ),
        // The If-Match pair is decided before the If-None-Match pair.
        (
            vec![
                ("etag-matches", "0123".to_owned()),
                ("etag-does-not-match", etag.clone()),
            ],
            "precondition-failed",
        ),
        (
            vec![
                ("etag-matches", etag.clone()),
                ("etag-does-not-match", etag.clone()),
            ],
            "not-modified",
        ),
        (
            vec![
                ("uploaded-before", t(-10)),
                ("etag-does-not-match", etag.clone()),
            ],
            "precondition-failed",
        ),
    ];
    for (query, want) in &cases {
        assert_eq!(&read(query, false), want, "onlyIf {query:?}");
        // A condition that is not held is decided before the range: never refused for it.
        if *want != "file" {
            assert_eq!(
                &read(query, true),
                want,
                "onlyIf {query:?} beside a range past the end"
            );
        }
    }
    // Not served: the file's info, no body, no range.
    let unserved = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[("only-if", "explicit"), ("etag-matches", "0123")],
        &[],
    );
    assert_eq!(
        unserved.resolved["kind"],
        json!("unserved"),
        "{}",
        unserved.resolved
    );
    assert_eq!(
        unserved.info()["etag"],
        json!(etag),
        "the metadata of the file is answered"
    );
    assert_eq!(unserved.info()["size"], json!(1000));
    assert!(
        unserved.resolved.get("range").is_none() && unserved.resolved.get("bytesB64").is_none()
    );
    // A key with no file answers null, whatever the conditions.
    let none = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        "cond/none.txt",
        &[("only-if", "explicit"), ("etag-matches", "0123")],
        &[],
    );
    assert_eq!(came_to(&none), "null");
}

#[test]
fn only_if_given_as_the_requests_headers_follows_rfc_9110_section_13_2_2() {
    let s = ranged();
    let put = put_file(&s, KEY, b'A');
    let etag = put["etag"].as_str().unwrap_or_default().to_owned();
    let at = modified_of(&json!({ "lastModified": put["last_modified"] }));
    let quoted = format!("\"{etag}\"");
    let weak = format!("W/\"{etag}\"");
    let list_with = format!("\"0123\", {quoted}");
    let now = http_date(at);
    let earlier = http_date(at - 10);
    let later = http_date(at + 10);
    let cases: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![], "file"),
        (vec![("if-match", &quoted)], "file"),
        (vec![("if-match", "\"0123\"")], "precondition-failed"),
        (vec![("if-match", "*")], "file"),
        (vec![("if-match", &list_with)], "file"),
        (vec![("if-match", &weak)], "precondition-failed"),
        (vec![("if-none-match", &quoted)], "not-modified"),
        (vec![("if-none-match", "\"0123\"")], "file"),
        (vec![("if-none-match", "*")], "not-modified"),
        (vec![("if-none-match", &weak)], "not-modified"),
        (vec![("if-none-match", &list_with)], "not-modified"),
        (vec![("if-unmodified-since", &now)], "file"),
        (vec![("if-unmodified-since", &later)], "file"),
        (
            vec![("if-unmodified-since", &earlier)],
            "precondition-failed",
        ),
        (vec![("if-unmodified-since", "not a date")], "file"),
        (vec![("if-modified-since", &now)], "not-modified"),
        (vec![("if-modified-since", &later)], "not-modified"),
        (vec![("if-modified-since", &earlier)], "file"),
        (vec![("if-modified-since", "not a date")], "file"),
        (vec![("if-modified-since", "")], "file"),
        // Precedence.
        (
            vec![("if-match", &quoted), ("if-unmodified-since", &earlier)],
            "file",
        ),
        (
            vec![("if-match", "\"0123\""), ("if-unmodified-since", &later)],
            "precondition-failed",
        ),
        (
            vec![("if-none-match", "\"0123\""), ("if-modified-since", &now)],
            "file",
        ),
        (
            vec![("if-none-match", &quoted), ("if-modified-since", &earlier)],
            "not-modified",
        ),
        (
            vec![("if-match", "\"0123\""), ("if-none-match", &quoted)],
            "precondition-failed",
        ),
        (
            vec![
                ("if-unmodified-since", &earlier),
                ("if-none-match", &quoted),
            ],
            "precondition-failed",
        ),
        (
            vec![("if-modified-since", &now), ("if-unmodified-since", &later)],
            "not-modified",
        ),
    ];
    for (headers, want) in &cases {
        let read = with_headers(&s, headers);
        assert_eq!(
            &came_to(&read),
            want,
            "headers {headers:?}: {} {}",
            read.resolved,
            read.error
        );
    }
    // The same headers given as a Headers the code made.
    let made = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[("only-if", "headers"), ("h-if-none-match", &quoted)],
        &[],
    );
    assert_eq!(came_to(&made), "not-modified");
}

#[test]
fn if_range_ignores_the_range_when_its_validator_does_not_match_and_never_refuses_for_it() {
    let s = ranged();
    let put = put_file(&s, KEY, b'A');
    let etag = put["etag"].as_str().unwrap_or_default().to_owned();
    let at = modified_of(&json!({ "lastModified": put["last_modified"] }));
    let quoted = format!("\"{etag}\"");
    let weak = format!("W/\"{etag}\"");
    let date = http_date(at);
    let other_date = http_date(at + 10);
    let query = [("range", "request"), ("only-if", "request")];
    // (headers, the range read, or None for the whole file)
    type Pairs<'a> = Vec<(&'a str, &'a str)>;
    type Case<'a> = (Pairs<'a>, Option<(u64, u64)>, &'a str);
    let cases: Vec<Case> = vec![
        (
            vec![("range", "bytes=10-19"), ("if-range", &quoted)],
            Some((10, 10)),
            "the etag matches",
        ),
        (
            vec![("range", "bytes=10-19"), ("if-range", "\"0123\"")],
            None,
            "the etag differs",
        ),
        (
            vec![("range", "bytes=10-19"), ("if-range", &weak)],
            None,
            "a weak tag never matches",
        ),
        (
            vec![("range", "bytes=10-19"), ("if-range", &date)],
            Some((10, 10)),
            "the date is the file's",
        ),
        (
            vec![("range", "bytes=10-19"), ("if-range", &other_date)],
            None,
            "the date is not the file's",
        ),
        (
            vec![("range", "bytes=10-19"), ("if-range", "garbage")],
            None,
            "neither a tag nor a date",
        ),
        (
            vec![("range", "bytes=5000-"), ("if-range", "\"0123\"")],
            None,
            "a range past the end is ignored, not refused",
        ),
        (vec![("if-range", &quoted)], None, "If-Range without Range"),
        (
            vec![("if-range", "\"0123\"")],
            None,
            "If-Range without Range, not matching",
        ),
        (
            vec![("range", "bytes=10-19")],
            Some((10, 10)),
            "no If-Range",
        ),
    ];
    for (headers, want, what) in cases {
        let read = sdk_get(
            &s,
            &wanda().in_groups(&[FILE_WRITERS]),
            KEY,
            &query,
            &headers,
        );
        assert_eq!(
            read.resolved["kind"],
            json!("file"),
            "{what}: {} {}",
            read.resolved,
            read.error
        );
        let (offset, length) = want.unwrap_or((0, 1000));
        assert_eq!(
            read.range(),
            (Some(offset), Some(length)),
            "{what}: {}",
            read.resolved
        );
        assert_eq!(
            read.bytes().len(),
            usize::try_from(length).unwrap_or(0),
            "{what}"
        );
    }
    // Two Headers objects: the Range of one, the If-Range of the other.
    let apart = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[
            ("range", "header"),
            ("range-text", "bytes=10-19"),
            ("only-if", "headers"),
            ("h-if-range", &quoted),
        ],
        &[],
    );
    assert_eq!(apart.range(), (Some(10), Some(10)), "{}", apart.resolved);
    let apart = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[
            ("range", "header"),
            ("range-text", "bytes=10-19"),
            ("only-if", "headers"),
            ("h-if-range", "\"0123\""),
        ],
        &[],
    );
    assert_eq!(apart.range(), (Some(0), Some(1000)), "{}", apart.resolved);
    // The other four headers are decided first.
    let held_back = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &query,
        &[
            ("range", "bytes=10-19"),
            ("if-range", &quoted),
            ("if-none-match", &quoted),
        ],
    );
    assert_eq!(came_to(&held_back), "not-modified");
    // An explicit onlyIf has no If-Range: a range with it is read as asked.
    let explicit = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[
            ("range", "explicit"),
            ("offset", "10"),
            ("length", "10"),
            ("only-if", "explicit"),
            ("etag-matches", &etag),
        ],
        &[],
    );
    assert_eq!(
        explicit.range(),
        (Some(10), Some(10)),
        "{}",
        explicit.resolved
    );
}

#[test]
fn a_file_replaced_between_two_ranged_reads_is_never_given_as_a_mix() {
    let s = ranged();
    put_file(&s, KEY, b'A');
    let first = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[("range", "explicit"), ("offset", "0"), ("length", "500")],
        &[],
    );
    let etag = etag_of(first.info());
    assert_eq!(first.bytes(), vec![b'A'; 500]);
    // Unchanged: the second range is served, from the same file.
    let second = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[
            ("range", "explicit"),
            ("offset", "500"),
            ("length", "500"),
            ("only-if", "explicit"),
            ("etag-matches", &etag),
        ],
        &[],
    );
    assert_eq!(second.bytes(), vec![b'A'; 500], "{}", second.resolved);
    // Replaced.
    put_file(&s, KEY, b'B');
    let quoted = format!("\"{etag}\"");
    let by_members = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[
            ("range", "explicit"),
            ("offset", "500"),
            ("length", "500"),
            ("only-if", "explicit"),
            ("etag-matches", &etag),
        ],
        &[],
    );
    assert_eq!(
        came_to(&by_members),
        "precondition-failed",
        "{}",
        by_members.resolved
    );
    assert!(
        by_members.resolved.get("bytesB64").is_none(),
        "no body, so no byte of the new file"
    );
    let by_if_match = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[("range", "request"), ("only-if", "request")],
        &[("range", "bytes=500-999"), ("if-match", &quoted)],
    );
    assert_eq!(came_to(&by_if_match), "precondition-failed");
    // With If-Range the whole new file is read, never the new file's range.
    let by_if_range = sdk_get(
        &s,
        &wanda().in_groups(&[FILE_WRITERS]),
        KEY,
        &[("range", "request"), ("only-if", "request")],
        &[("range", "bytes=500-999"), ("if-range", &quoted)],
    );
    assert_eq!(
        by_if_range.range(),
        (Some(0), Some(1000)),
        "{}",
        by_if_range.resolved
    );
    assert_eq!(by_if_range.bytes(), vec![b'B'; 1000]);
}

#[test]
fn a_read_that_was_not_served_is_logged_as_conditional_and_not_served() {
    let s = ranged();
    let put = put_file(&s, KEY, b'A');
    let etag = put["etag"].as_str().unwrap_or_default().to_owned();
    let quoted = format!("\"{etag}\"");
    let statement = |word: &str| format!("get {} {word}", blackbox::storage::json_key(KEY));
    let plain = format!("get {}", blackbox::storage::json_key(KEY));
    // (the request's headers, the statement, how it ended)
    let cases: Vec<(Vec<(&str, &str)>, String)> = vec![
        (vec![("if-none-match", &quoted)], statement("not-modified")),
        (
            vec![("if-match", "\"0123\"")],
            statement("precondition-failed"),
        ),
        // A range asked and not served is said as not served.
        (
            vec![("range", "bytes=10-19"), ("if-none-match", &quoted)],
            statement("not-modified"),
        ),
        // An If-Range that does not match is the whole file: the usual statement.
        (
            vec![("range", "bytes=10-19"), ("if-range", "\"0123\"")],
            plain.clone(),
        ),
        (vec![("if-match", &quoted)], plain),
    ];
    for (headers, want) in cases {
        let read = sdk_get(
            &s,
            &wanda().in_groups(&[FILE_WRITERS]),
            KEY,
            &[("range", "request"), ("only-if", "request")],
            &headers,
        );
        let entry = s.entry_of(&read.response);
        assert_entry_says(
            &entry,
            "storage.get",
            &want,
            "allowed",
            None,
            Some(1),
            &format!("{headers:?}"),
        );
    }
}

#[test]
fn through_the_raw_interface_a_condition_that_does_not_hold_answers_the_metadata_with_not_served_and_no_body()
 {
    let s = ranged();
    let put = put_file(&s, KEY, b'A');
    let etag = put["etag"].as_str().unwrap_or_default().to_owned();
    let at = modified_of(&json!({ "lastModified": put["last_modified"] }));
    let quoted = format!("\"{etag}\"");
    let cases: Vec<(Value, &str)> = vec![
        (json!({ "etag_matches": etag }), "served"),
        (json!({ "etag_matches": "0123" }), "precondition-failed"),
        (json!({ "etag_does_not_match": etag }), "not-modified"),
        (json!({ "etag_does_not_match": "0123" }), "served"),
        (
            json!({ "uploaded_before": rfc3339(at - 10) }),
            "precondition-failed",
        ),
        (json!({ "uploaded_before": rfc3339(at) }), "served"),
        (json!({ "uploaded_after": rfc3339(at) }), "not-modified"),
        (json!({ "uploaded_after": rfc3339(at - 10) }), "served"),
        (json!({ "headers": { "if_match": quoted } }), "served"),
        (
            json!({ "headers": { "if_match": "\"0123\"" } }),
            "precondition-failed",
        ),
        (
            json!({ "headers": { "if_none_match": quoted } }),
            "not-modified",
        ),
        (
            json!({ "headers": { "if_none_match": "*" } }),
            "not-modified",
        ),
        (
            json!({ "headers": { "if_unmodified_since": http_date(at - 10) } }),
            "precondition-failed",
        ),
        (
            json!({ "headers": { "if_unmodified_since": "not a date" } }),
            "served",
        ),
        (
            json!({ "headers": { "if_modified_since": http_date(at) } }),
            "not-modified",
        ),
        (
            json!({ "headers": { "if_modified_since": http_date(at - 10) } }),
            "served",
        ),
        (
            json!({ "headers": { "if_match": quoted, "if_unmodified_since": http_date(at - 10) } }),
            "served",
        ),
        (
            json!({ "headers": { "if_match": "\"0123\"", "if_none_match": quoted } }),
            "precondition-failed",
        ),
    ];
    let bytes = vec![b'A'; 1000];
    for (only_if, want) in cases {
        let answer = raw_get(&s, KEY, &json!({ "only_if": only_if }));
        if want == "served" {
            assert_raw_range(
                &answer,
                &bytes,
                1000,
                0,
                1000,
                &format!("only_if {only_if}"),
            );
        } else {
            assert_eq!(
                answer["ok"]["not_served"],
                json!(want),
                "only_if {only_if}: {answer}"
            );
            assert_eq!(answer["hasBody"], json!(false), "no body: {answer}");
            assert!(answer["ok"].get("range").is_none(), "no range: {answer}");
            assert_eq!(
                answer["ok"]["etag"],
                json!(etag),
                "the metadata is answered: {answer}"
            );
            assert_eq!(answer["ok"]["size"], json!(1000), "{answer}");
        }
    }
    // If-Range beside a range, as headers.
    let kept = raw_get(
        &s,
        KEY,
        &json!({ "range": { "header": "bytes=10-19" }, "only_if": { "headers": { "if_range": quoted } } }),
    );
    assert_raw_range(&kept, &bytes, 1000, 10, 10, "If-Range that matches");
    let dropped = raw_get(
        &s,
        KEY,
        &json!({ "range": { "header": "bytes=10-19" }, "only_if": { "headers": { "if_range": "\"0123\"" } } }),
    );
    assert_raw_range(
        &dropped,
        &bytes,
        1000,
        0,
        1000,
        "If-Range that does not match",
    );
    let past = raw_get(
        &s,
        KEY,
        &json!({ "range": { "header": "bytes=9000-" }, "only_if": { "headers": { "if_range": "\"0123\"" } } }),
    );
    assert_raw_range(
        &past,
        &bytes,
        1000,
        0,
        1000,
        "an unsatisfiable range that If-Range drops",
    );
    // The explicit range is read as asked beside explicit conditions.
    let explicit = raw_get(
        &s,
        KEY,
        &json!({ "range": { "offset": 10, "length": 10 }, "only_if": { "etag_matches": etag } }),
    );
    assert_eq!(raw_bytes(&explicit), vec![b'A'; 10], "{explicit}");
}

#[test]
fn only_if_of_the_wrong_shape_is_a_type_error_and_nothing_is_sent_to_the_host() {
    let s = ranged();
    for case in [
        "number",
        "null",
        "string",
        "etag-number",
        "etag-null",
        "date-string",
        "date-number",
        "date-invalid",
        "unknown-member",
    ] {
        let response =
            s.vm.request(APP, &format!("/range-type-error?what=only-if&case={case}"))
                .as_user(&wanda().in_groups(&[FILE_WRITERS]))
                .timeout(blackbox::sdk::SDK_REQUEST_TIMEOUT)
                .send();
        assert_eq!(response.status, 200, "{case}: {}", response.describe());
        let answer = response.json();
        assert_eq!(
            answer["error"]["isTypeError"],
            json!(true),
            "{case}: {answer}"
        );
        blackbox::storage::assert_host_calls(&s.vm, &response, &[], case);
    }
}

#[test]
fn a_reader_of_a_read_only_grant_can_read_on_a_condition_and_a_range_too() {
    let s = ranged();
    let put = put_file(&s, KEY, b'A');
    let etag = put["etag"].as_str().unwrap_or_default().to_owned();
    let reader = rita().in_groups(&[FILE_READERS]);
    let read = sdk_get(
        &s,
        &reader,
        KEY,
        &[
            ("range", "explicit"),
            ("offset", "1"),
            ("length", "2"),
            ("only-if", "explicit"),
            ("etag-matches", &etag),
        ],
        &[],
    );
    assert_eq!(read.bytes(), vec![b'A'; 2], "{}", read.resolved);
}
