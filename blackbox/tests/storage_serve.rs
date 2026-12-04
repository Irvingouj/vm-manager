//! Answering a browser's `GET` or `HEAD` of a file in one call (CONTRACT.md,
//! "Storage: Reading part of a file, and reading on a condition";
//! ticket: Storage: read a file by range, and answer a browser's Range
//! request without reading the whole file): `serve(request, key, init?)` of
//! a Storage handle, driven with the HTTP requests a player sends (a probe
//! `bytes=0-1`, `bytes=0-`, a seek, `HEAD`, conditions, an unsatisfiable
//! range, a missing key, another method), the status and every header of
//! each answer, `init.headers`, one operation logged as the `get` or `head`
//! it made, the operation's refusals rejecting as `get`'s do, a handle
//! declared at `read`, and a file of 12 MiB answered whole and by
//! `bytes=0-` (past the 8 MiB of a body the code generates).
//!
//! A file of 100 MiB and the memory of the program and its engine are
//! `storage_serve_big.rs`, alone.

use blackbox::http::{Request, Response, User};
use blackbox::people::{nobody, rita, wanda};
use blackbox::storage::{FILE_READERS, FILE_WRITERS, MARKETING, Storage, place};
use blackbox::storage_range::{
    APP, ARCHIVE, assert_entry_says, http_date, modified_of, pattern, ranged, statement_for,
};
use serde_json::json;

const KEY: &str = "media/memo.m4a";
const SIZE: usize = 100_000;

struct Memo {
    s: Storage,
    bytes: Vec<u8>,
    etag: String,
    modified: i64,
}

fn memo() -> Memo {
    let s = ranged();
    let bytes = pattern(SIZE);
    let put = s.put_hex_ok(KEY, &bytes, Some("audio/mp4"));
    let etag = put["etag"].as_str().unwrap_or_default().to_owned();
    let modified = modified_of(&json!({ "lastModified": put["last_modified"] }));
    // An empty file, and a missing one is just a key.
    place(&s.dir(MARKETING).join("media/empty.m4a"), b"");
    Memo {
        s,
        bytes,
        etag,
        modified,
    }
}

impl Memo {
    fn quoted(&self) -> String {
        format!("\"{}\"", self.etag)
    }

    fn request(
        &self,
        user: &User,
        method: &str,
        key: &str,
        headers: &[(&str, &str)],
        more: &str,
    ) -> Response {
        let mut request: Request = self
            .s
            .vm
            .request(
                APP,
                &format!("/serve-it?key={}{more}", blackbox::http::form_encode(key)),
            )
            .as_user(user)
            .method(method)
            .timeout(blackbox::sdk::SDK_REQUEST_TIMEOUT);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        request.send()
    }

    fn get(&self, headers: &[(&str, &str)]) -> Response {
        self.request(&rita().in_groups(&[FILE_READERS]), "GET", KEY, headers, "")
    }
}

fn assert_header(response: &Response, name: &str, want: &str) {
    assert_eq!(
        response.header(name),
        Some(want),
        "expected the header {name}: {want} in\n{}",
        response.describe()
    );
}

fn assert_no_header(response: &Response, name: &str) {
    assert_eq!(
        response.header(name),
        None,
        "expected no {name} header in\n{}",
        response.describe()
    );
}

/// Fails unless `response` is the `206` of `bytes[first..=last]` of the memo.
fn assert_partial(m: &Memo, response: &Response, first: usize, last: usize, context: &str) {
    assert_eq!(response.status, 206, "{context}: {}", response.describe());
    assert_eq!(
        response.body(),
        m.bytes.get(first..=last).unwrap_or_default(),
        "{context}: the bytes of the range"
    );
    assert_header(
        response,
        "content-range",
        &format!("bytes {first}-{last}/{SIZE}"),
    );
    assert_header(response, "content-length", &(last - first + 1).to_string());
    assert_header(response, "accept-ranges", "bytes");
    assert_header(response, "content-type", "audio/mp4");
    assert_header(response, "etag", &m.quoted());
    assert_header(response, "last-modified", &http_date(m.modified));
}

#[test]
fn a_players_probe_then_an_open_range_then_a_seek_are_answered_206_with_content_range() {
    let m = memo();
    // Safari's first probe.
    assert_partial(&m, &m.get(&[("range", "bytes=0-1")]), 0, 1, "the probe");
    // Then the rest.
    assert_partial(
        &m,
        &m.get(&[("range", "bytes=0-")]),
        0,
        SIZE - 1,
        "bytes=0-",
    );
    // A seek.
    assert_partial(
        &m,
        &m.get(&[("range", "bytes=50000-")]),
        50_000,
        SIZE - 1,
        "a seek",
    );
    assert_partial(
        &m,
        &m.get(&[("range", "bytes=1234-5678")]),
        1234,
        5678,
        "a closed range",
    );
    assert_partial(
        &m,
        &m.get(&[("range", "bytes=-100")]),
        SIZE - 100,
        SIZE - 1,
        "a suffix",
    );
    assert_partial(
        &m,
        &m.get(&[("range", "bytes=99990-9999999")]),
        99_990,
        SIZE - 1,
        "a last byte past the end",
    );
    // A range that is no range is the file whole, with its `200`.
    for header in ["items=0-1", "bytes=abc", "bytes=0-1,5-6"] {
        let response = m.get(&[("range", header)]);
        assert_eq!(response.status, 200, "{header}: {}", response.describe());
        assert_eq!(response.body(), m.bytes.as_slice(), "{header}");
        assert_no_header(&response, "content-range");
    }
}

#[test]
fn a_get_with_no_range_is_a_200_of_the_whole_file_with_the_headers_a_player_needs() {
    let m = memo();
    let response = m.get(&[]);
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_eq!(response.body(), m.bytes.as_slice());
    assert_header(&response, "content-type", "audio/mp4");
    assert_header(&response, "content-length", &SIZE.to_string());
    assert_header(&response, "accept-ranges", "bytes");
    assert_header(&response, "etag", &m.quoted());
    assert_header(&response, "last-modified", &http_date(m.modified));
    assert_no_header(&response, "content-range");
}

#[test]
fn head_answers_what_get_would_with_no_body_and_is_one_head_operation_when_it_has_no_condition() {
    let m = memo();
    let response = m.request(&rita().in_groups(&[FILE_READERS]), "HEAD", KEY, &[], "");
    assert_eq!(response.status, 200, "{}", response.describe());
    assert!(response.body().is_empty(), "a HEAD has no body");
    assert_header(&response, "content-type", "audio/mp4");
    assert_header(&response, "content-length", &SIZE.to_string());
    assert_header(&response, "accept-ranges", "bytes");
    assert_header(&response, "etag", &m.quoted());
    assert_header(&response, "last-modified", &http_date(m.modified));
    blackbox::storage::assert_host_calls(
        &m.s.vm,
        &response,
        &["storage.head"],
        "a HEAD with no condition",
    );
    let entry = m.s.entry_of(&response);
    assert_entry_says(
        &entry,
        "storage.head",
        &format!("head {}", blackbox::storage::json_key(KEY)),
        "allowed",
        None,
        Some(1),
        "the HEAD",
    );
    // With a Range, or a condition, it is one get whose body is never read.
    let ranged = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "HEAD",
        KEY,
        &[("range", "bytes=0-1")],
        "",
    );
    assert_eq!(ranged.status, 206, "{}", ranged.describe());
    assert!(ranged.body().is_empty());
    assert_header(&ranged, "content-range", &format!("bytes 0-1/{SIZE}"));
    assert_header(&ranged, "content-length", "2");
    blackbox::storage::assert_host_calls(&m.s.vm, &ranged, &["storage.get"], "a HEAD with a Range");
    let entry = m.s.entry_of(&ranged);
    assert_entry_says(
        &entry,
        "storage.get",
        &statement_for(KEY, 0, 2),
        "allowed",
        None,
        Some(1),
        "the HEAD with a range",
    );
    let conditional = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "HEAD",
        KEY,
        &[("if-none-match", &m.quoted())],
        "",
    );
    assert_eq!(conditional.status, 304, "{}", conditional.describe());
    blackbox::storage::assert_host_calls(
        &m.s.vm,
        &conditional,
        &["storage.get"],
        "a HEAD with a condition",
    );
    let unsatisfiable = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "HEAD",
        KEY,
        &[("range", "bytes=999999-")],
        "",
    );
    assert_eq!(unsatisfiable.status, 416, "{}", unsatisfiable.describe());
    assert_header(&unsatisfiable, "content-range", &format!("bytes */{SIZE}"));
    let missing = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "HEAD",
        "media/none.m4a",
        &[],
        "",
    );
    assert_eq!(missing.status, 404, "{}", missing.describe());
}

#[test]
fn conditions_answer_304_and_412_with_no_body_and_if_range_chooses_between_206_and_200() {
    let m = memo();
    let quoted = m.quoted();
    let now = http_date(m.modified);
    let earlier = http_date(m.modified - 10);
    let later = http_date(m.modified + 10);
    // 304: what a player's cache sends.
    for headers in [
        vec![("if-none-match", quoted.as_str())],
        vec![("if-none-match", "*")],
        vec![("if-modified-since", now.as_str())],
        vec![("if-modified-since", later.as_str())],
        vec![("range", "bytes=0-1"), ("if-none-match", quoted.as_str())],
    ] {
        let response = m.get(&headers);
        assert_eq!(response.status, 304, "{headers:?}: {}", response.describe());
        assert!(response.body().is_empty(), "{headers:?}");
        assert_header(&response, "etag", &quoted);
        assert_header(&response, "last-modified", &now);
        assert_header(&response, "accept-ranges", "bytes");
        assert_no_header(&response, "content-type");
        assert_no_header(&response, "content-length");
    }
    // The condition holds: the file.
    for headers in [
        vec![("if-none-match", "\"0123\"")],
        vec![("if-modified-since", earlier.as_str())],
        vec![("if-match", quoted.as_str())],
        vec![("if-unmodified-since", now.as_str())],
    ] {
        let response = m.get(&headers);
        assert_eq!(response.status, 200, "{headers:?}: {}", response.describe());
        assert_eq!(response.body(), m.bytes.as_slice(), "{headers:?}");
    }
    // 412.
    for headers in [
        vec![("if-match", "\"0123\"")],
        vec![("if-unmodified-since", earlier.as_str())],
        vec![("range", "bytes=0-1"), ("if-match", "\"0123\"")],
    ] {
        let response = m.get(&headers);
        assert_eq!(response.status, 412, "{headers:?}: {}", response.describe());
        assert!(response.body().is_empty(), "{headers:?}");
    }
    // If-Range: the range when the validator matches, the whole file when not.
    assert_partial(
        &m,
        &m.get(&[("range", "bytes=10-19"), ("if-range", &quoted)]),
        10,
        19,
        "If-Range, etag",
    );
    assert_partial(
        &m,
        &m.get(&[("range", "bytes=10-19"), ("if-range", &now)]),
        10,
        19,
        "If-Range, date",
    );
    for validator in ["\"0123\"", later.as_str(), "garbage"] {
        let response = m.get(&[("range", "bytes=10-19"), ("if-range", validator)]);
        assert_eq!(
            response.status,
            200,
            "If-Range {validator}: {}",
            response.describe()
        );
        assert_eq!(response.body(), m.bytes.as_slice(), "If-Range {validator}");
    }
    // A range past the end beside a failed If-Range is the whole file, not 416.
    let whole = m.get(&[("range", "bytes=999999-"), ("if-range", "\"0123\"")]);
    assert_eq!(whole.status, 200, "{}", whole.describe());
}

#[test]
fn a_range_that_cannot_be_satisfied_is_416_with_content_range_star_and_the_size() {
    let m = memo();
    for header in [
        "bytes=100000-",
        "bytes=999999-",
        "bytes=100000-100010",
        "bytes=-0",
    ] {
        let response = m.get(&[("range", header)]);
        assert_eq!(response.status, 416, "{header}: {}", response.describe());
        assert_header(&response, "content-range", &format!("bytes */{SIZE}"));
        assert!(response.body().is_empty(), "{header}");
    }
    // Any range of an empty file.
    let response = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        "media/empty.m4a",
        &[("range", "bytes=0-")],
        "",
    );
    assert_eq!(response.status, 416, "{}", response.describe());
    assert_header(&response, "content-range", "bytes */0");
    let whole = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        "media/empty.m4a",
        &[],
        "",
    );
    assert_eq!(
        whole.status,
        200,
        "an empty file is a 200 of no bytes: {}",
        whole.describe()
    );
    assert_header(&whole, "content-length", "0");
}

#[test]
fn a_missing_key_is_404_in_plain_text_and_another_method_is_405_with_allow() {
    let m = memo();
    for method in ["GET", "HEAD"] {
        let response = m.request(
            &rita().in_groups(&[FILE_READERS]),
            method,
            "media/none.m4a",
            &[],
            "",
        );
        assert_eq!(response.status, 404, "{method}: {}", response.describe());
        assert!(
            response
                .header("content-type")
                .is_some_and(|t| t.starts_with("text/plain")),
            "{method}: {}",
            response.describe()
        );
    }
    let text = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        "media/none.m4a",
        &[],
        "",
    );
    assert!(!text.body().is_empty(), "a short text");
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let response = m.request(&wanda().in_groups(&[FILE_WRITERS]), method, KEY, &[], "");
        assert_eq!(response.status, 405, "{method}: {}", response.describe());
        assert_header(&response, "allow", "GET, HEAD");
        assert!(
            response
                .header("content-type")
                .is_some_and(|t| t.starts_with("text/plain")),
            "{method}: {}",
            response.describe()
        );
    }
    // A file that a POST named was not touched, and nothing was read for it.
    let ok = m.get(&[]);
    assert_eq!(ok.status, 200);
}

#[test]
fn init_headers_are_added_to_every_answer_and_win_over_none_of_the_headers_the_platform_names() {
    let m = memo();
    let quoted = m.quoted();
    let extra = "&extra=x-served-by:files";
    type Pairs<'a> = Vec<(&'a str, &'a str)>;
    let cases: Vec<(&str, &str, &str, Pairs, u16)> = vec![
        ("GET", KEY, extra, vec![], 200),
        ("GET", KEY, extra, vec![("range", "bytes=0-1")], 206),
        (
            "GET",
            KEY,
            extra,
            vec![("if-none-match", quoted.as_str())],
            304,
        ),
        ("GET", KEY, extra, vec![("if-match", "\"0123\"")], 412),
        ("GET", KEY, extra, vec![("range", "bytes=999999-")], 416),
        ("GET", "media/none.m4a", extra, vec![], 404),
        ("POST", KEY, extra, vec![], 405),
        ("HEAD", KEY, extra, vec![], 200),
    ];
    for (method, key, more, headers, status) in cases {
        let response = m.request(
            &wanda().in_groups(&[FILE_WRITERS]),
            method,
            key,
            &headers,
            more,
        );
        assert_eq!(
            response.status,
            status,
            "{method} {headers:?}: {}",
            response.describe()
        );
        assert_header(&response, "x-served-by", "files");
    }
    let cache = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        KEY,
        &[],
        "&extra=cache-control:no-store",
    );
    assert_header(&cache, "cache-control", "no-store");
    // An init header of a name the platform sets is not used.
    for (name, value, kept) in [
        ("content-type", "text/evil", "audio/mp4"),
        ("etag", "\"zzz\"", quoted.as_str()),
        ("accept-ranges", "none", "bytes"),
        ("content-length", "7", SIZE.to_string().as_str()),
    ] {
        let response = m.request(
            &rita().in_groups(&[FILE_READERS]),
            "GET",
            KEY,
            &[],
            &format!("&extra={name}:{}", blackbox::http::form_encode(value)),
        );
        assert_eq!(response.status, 200, "{name}: {}", response.describe());
        assert_header(&response, name, kept);
        assert_eq!(response.body().len(), SIZE, "{name}");
    }
    let partial = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        KEY,
        &[("range", "bytes=0-1")],
        "&extra=content-range:bytes%205-6/9",
    );
    assert_header(&partial, "content-range", &format!("bytes 0-1/{SIZE}"));
    let refused = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        KEY,
        &[("range", "bytes=999999-")],
        "&extra=content-range:bytes%205-6/9",
    );
    assert_header(&refused, "content-range", &format!("bytes */{SIZE}"));
    let post = m.request(
        &wanda().in_groups(&[FILE_WRITERS]),
        "POST",
        KEY,
        &[],
        "&extra=allow:DELETE",
    );
    assert_header(&post, "allow", "GET, HEAD");
}

#[test]
fn serve_is_one_host_operation_recorded_as_the_get_or_head_it_made() {
    let m = memo();
    let quoted = m.quoted();
    let plain = format!("get {}", blackbox::storage::json_key(KEY));
    type Pairs<'a> = Vec<(&'a str, &'a str)>;
    let cases: Vec<(Pairs, &str, String, &str)> = vec![
        (vec![], "storage.get", plain.clone(), "a 200"),
        (
            vec![("range", "bytes=0-1")],
            "storage.get",
            statement_for(KEY, 0, 2),
            "a 206",
        ),
        (
            vec![("range", "bytes=-100")],
            "storage.get",
            statement_for(KEY, SIZE - 100, 100),
            "a suffix",
        ),
        (
            vec![("if-none-match", &quoted)],
            "storage.get",
            format!("{plain} not-modified"),
            "a 304",
        ),
        (
            vec![("if-match", "\"0123\"")],
            "storage.get",
            format!("{plain} precondition-failed"),
            "a 412",
        ),
        (
            vec![("range", "bytes=0-1"), ("if-range", "\"0123\"")],
            "storage.get",
            plain.clone(),
            "a 200 by If-Range",
        ),
    ];
    for (headers, operation, statement, what) in cases {
        let response = m.request(&rita().in_groups(&[FILE_READERS]), "GET", KEY, &headers, "");
        blackbox::storage::assert_host_calls(&m.s.vm, &response, &[operation], what);
        let entry = m.s.entry_of(&response);
        assert_entry_says(
            &entry,
            operation,
            &statement,
            "allowed",
            None,
            Some(1),
            what,
        );
    }
    let unsatisfiable = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        KEY,
        &[("range", "bytes=999999-")],
        "",
    );
    let entry = m.s.entry_of(&unsatisfiable);
    assert_entry_says(
        &entry,
        "storage.get",
        &plain,
        "failed",
        Some("range-not-satisfiable"),
        None,
        "a 416",
    );
    let missing = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        "media/none.m4a",
        &[],
        "",
    );
    let entry = m.s.entry_of(&missing);
    assert_entry_says(
        &entry,
        "storage.get",
        &format!("get {}", blackbox::storage::json_key("media/none.m4a")),
        "allowed",
        None,
        Some(0),
        "a 404",
    );
    // A 405 asks the host nothing.
    let post = m.request(&wanda().in_groups(&[FILE_WRITERS]), "POST", KEY, &[], "");
    assert_eq!(post.status, 405);
    blackbox::storage::assert_host_calls(&m.s.vm, &post, &[], "a 405");
}

#[test]
fn the_operations_refusals_and_failures_reject_serve_as_they_reject_get() {
    let m = memo();
    // No Grant: the refusal escapes `fetch` as the 403 with { refusal, fix }.
    let refused = m.request(&nobody(), "GET", KEY, &[], "");
    assert_eq!(refused.status, 403, "{}", refused.describe());
    assert_eq!(
        refused.json()["refusal"]["reason"],
        json!("no-grant"),
        "{}",
        refused.describe()
    );
    // An invalid key: a failure, `PlatformError`, caught by the code.
    let caught =
        m.s.vm
            .request(APP, "/serve-caught?key=..%2Fx")
            .as_user(&wanda().in_groups(&[FILE_WRITERS]))
            .send()
            .json();
    assert_eq!(
        caught["error"]["errorCode"],
        json!("invalid-key"),
        "{caught}"
    );
    // Escaping `fetch`, a failure is the fixed 500.
    let escaped = m.request(&wanda().in_groups(&[FILE_WRITERS]), "GET", "../x", &[], "");
    assert_eq!(escaped.status, 500, "{}", escaped.describe());
    // What serve turns into a Response is only the outcomes of the table.
    let ok =
        m.s.vm
            .request(APP, &format!("/serve-caught?key={KEY}"))
            .as_user(&rita().in_groups(&[FILE_READERS]))
            .send()
            .json();
    assert_eq!(ok["resolved"], json!(200), "{ok}");
}

#[test]
fn serve_is_on_a_handle_declared_at_read_and_answers_a_file_placed_by_hand() {
    let m = memo();
    place(&m.s.dir(ARCHIVE).join("media/clip.png"), &pattern(5000));
    let response = m.request(
        &rita().in_groups(&[FILE_READERS]),
        "GET",
        "media/clip.png",
        &[("range", "bytes=10-19")],
        "&resource=archive",
    );
    assert_eq!(response.status, 206, "{}", response.describe());
    assert_eq!(
        response.body(),
        pattern(5000).get(10..20).unwrap_or_default()
    );
    assert_header(&response, "content-type", "image/png");
    assert_header(&response, "content-range", "bytes 10-19/5000");
    assert!(
        response
            .header("etag")
            .is_some_and(|t| t.starts_with('"') && t.ends_with('"')),
        "{}",
        response.describe()
    );
}

#[test]
fn a_file_of_12_mib_is_answered_whole_and_by_bytes_0_dash_past_the_8_mib_of_a_generated_body() {
    // Worst case while red: `serve` is not on the handle, the route throws
    // and answers 500; nothing is read.
    const SIZE: usize = 12 * 1024 * 1024;
    let m = memo();
    let bytes = pattern(SIZE);
    place(&m.s.dir(MARKETING).join("media/long.m4a"), &bytes);
    let ask = |headers: &[(&str, &str)]| {
        let mut request =
            m.s.vm
                .request(APP, "/serve-it?key=media%2Flong.m4a")
                .as_user(&rita().in_groups(&[FILE_READERS]))
                .answer_up_to(SIZE + 4096)
                .timeout(std::time::Duration::from_secs(60));
        for (name, value) in headers {
            request = request.header(name, value);
        }
        request.send()
    };
    let whole = ask(&[]);
    assert_eq!(
        whole.status,
        200,
        "{}",
        whole.describe().chars().take(600).collect::<String>()
    );
    assert_header(&whole, "content-length", &SIZE.to_string());
    assert!(whole.body() == bytes.as_slice(), "the 12 MiB file, whole");
    let open = ask(&[("range", "bytes=0-")]);
    assert_eq!(
        open.status,
        206,
        "{}",
        open.describe().chars().take(600).collect::<String>()
    );
    assert_header(
        &open,
        "content-range",
        &format!("bytes 0-{}/{SIZE}", SIZE - 1),
    );
    assert!(
        open.body() == bytes.as_slice(),
        "the 12 MiB file, by bytes=0-"
    );
    let seek = ask(&[("range", "bytes=9000000-")]);
    assert_eq!(seek.status, 206);
    assert!(
        seek.body() == bytes.get(9_000_000..).unwrap_or_default(),
        "a seek past 8 MiB"
    );
}
