//! A file of the serving Version is served at its path (CONTRACT.md,
//! "Static files: Serving" and "A file's answer"; ticket "Static files":
//! "A file in the named directory is served at its path with the right
//! content type", "A path outside the directory cannot be reached", "A
//! request that matches no file reaches the Application's handler").
//!
//! The Version is sent straight to the platform's API with its files
//! (`blackbox::static_files`), the handler being `fixtures/which-version.js`,
//! which answers a JSON object with `marker` and calls the host (`whoami`),
//! so that a request the handler took leaves a `host-call` record.
//!
//! Time: a second each. Worst case while red: nothing allocates; every
//! test ends at the first `404`-like answer.

use blackbox::engine_process::processes_started;
use blackbox::http::Response;
use blackbox::people::{administrator, alice, rita};
use blackbox::static_files::{
    APP, CONTENT_TYPES, File, NAVIGATION, ask, assert_file_answer, assert_file_headers, carried,
    content_type_of, file, get, is_handler_answer, pattern, publish, site, vm_with_site,
};
use blackbox::vm::vm;
use serde_json::Value;

/// Fails unless the answer is the handler's, which ran.
fn assert_handler(response: &Response, context: &str) {
    assert!(
        is_handler_answer(response),
        "{context}: expected the handler's answer (a JSON object with `marker`)\n{}",
        response.describe()
    );
}

#[test]
fn every_carried_file_is_served_at_its_path_with_its_type_length_etag_and_cache_headers() {
    let vm = vm_with_site("handler");
    for f in carried(&site()) {
        let path = format!("/{}", f.path);
        // A path with a space or non-Latin letters is sent percent-encoded.
        let target = blackbox::dev::percent_encode(&path).replace("%2F", "/");
        let response = get(&vm, &target);
        assert_file_answer(&response, &f, &target);
    }
}

#[test]
fn the_content_type_is_by_the_last_extension_in_any_letter_case() {
    let vm = vm();
    let api = vm.api_as(&alice());
    let mut files: Vec<File> = CONTENT_TYPES
        .iter()
        .map(|(extension, _)| File::new(&format!("t/file.{extension}"), format!("x{extension}")))
        .collect();
    files.push(File::new("t/UPPER.CSS", "x"));
    files.push(File::new("t/Mixed.Mjs", "x"));
    files.push(File::new("t/noextension", "x"));
    files.push(File::new("t/unknown.xyz", "x"));
    files.push(File::new("t/archive.tar.gz", "x"));
    files.push(File::new("t/dot.", "x"));
    publish(&api, APP, "handler", "handler", &files);
    for f in &files {
        let response = get(&vm, &format!("/{}", f.path));
        assert_eq!(response.status, 200, "{}", response.describe());
        assert_eq!(
            response.header("content-type"),
            Some(content_type_of(&f.path).as_str()),
            "{}: expected the type of the table\n{}",
            f.path,
            response.describe()
        );
    }
    // The table's own words, for the ones the tests of other tickets know.
    let expected = [
        ("t/file.webmanifest", "application/manifest+json"),
        ("t/file.mjs", "text/javascript; charset=utf-8"),
        ("t/file.wasm", "application/wasm"),
        ("t/file.m4a", "audio/mp4"),
        ("t/noextension", "application/octet-stream"),
        ("t/unknown.xyz", "application/octet-stream"),
        ("t/archive.tar.gz", "application/octet-stream"),
        ("t/UPPER.CSS", "text/css; charset=utf-8"),
    ];
    for (path, content_type) in expected {
        let response = get(&vm, &format!("/{path}"));
        assert_eq!(
            response.header("content-type"),
            Some(content_type),
            "{path}"
        );
    }
}

#[test]
fn the_root_and_a_folder_ending_in_a_slash_are_their_index_html_and_nothing_else_is_rewritten() {
    let vm = vm_with_site("handler");
    let index = file(&site(), "index.html");
    let docs = file(&site(), "docs/index.html");
    assert_file_answer(&get(&vm, "/"), &index, "/");
    assert_file_answer(&get(&vm, "/index.html"), &index, "/index.html");
    assert_file_answer(&get(&vm, "/docs/"), &docs, "/docs/");
    assert_file_answer(&get(&vm, "/docs/index.html"), &docs, "/docs/index.html");
    // The query is no part of the path.
    assert_file_answer(&get(&vm, "/?a=1"), &index, "/?a=1");
    assert_file_answer(
        &get(&vm, "/app.js?v=3&x=%ff"),
        &file(&site(), "app.js"),
        "a query is ignored",
    );
    // No `.html` is added, there is no redirect to or from a trailing slash.
    for target in [
        "/docs",
        "/docs/guide",
        "/audio/",
        "/audio",
        "/style",
        "/nothing/",
    ] {
        let response = get(&vm, target);
        assert_handler(&response, target);
    }
    assert_file_answer(
        &get(&vm, "/docs/guide.html"),
        &file(&site(), "docs/guide.html"),
        "/docs/guide.html",
    );
}

#[test]
fn a_path_that_names_no_file_reaches_the_handler_and_nothing_outside_the_folder_is_reached() {
    let vm = vm_with_site("handler");
    let app = file(&site(), "app.js");
    let cases = [
        "/nothing.js",
        "/App.js",
        "/APP.JS",
        "/readme.txt",
        // not carried
        "/.hidden",
        "/.env",
        "/.git/config",
        // empty segments, dot segments, written or encoded
        "//app.js",
        "/docs//index.html",
        "/./app.js",
        "/docs/./index.html",
        "/../app.js",
        "/docs/../app.js",
        "/%2e%2e/app.js",
        "/%2E%2E/app.js",
        "/%2e%2e%2fapp.js",
        "/%2E%2E%2Fapp.js",
        "/docs/%2e%2e/app.js",
        "/%2e/app.js",
        "/docs/..%2fapp.js",
        // bytes that do not decode, a NUL, a decoded `%`
        "/%ff",
        "/app.js%00",
        "/%00",
        "/app.js%00.txt",
        "/%252e%252e/app.js",
        "/%2561pp.js",
        // out of the folder, the project's other files
        "/../manifest.ts",
        "/../src/index.ts",
        "/%2e%2e/manifest.ts",
        "/..%2fmanifest.ts",
        "/..%5cmanifest.ts",
        "/docs/..%5c..%5cmanifest.ts",
        "/%5c..%5capp.js",
    ];
    for target in cases {
        let response = get(&vm, target);
        assert!(
            response.header("etag").is_none() && response.header("accept-ranges").is_none(),
            "{target}: expected no file\n{}",
            response.describe()
        );
        assert_handler(&response, target);
    }
    // An encoded slash decodes once to the path of a file; a letter written
    // as `%61` is that letter.
    assert_file_answer(
        &get(&vm, "/docs%2Findex.html"),
        &file(&site(), "docs/index.html"),
        "%2F is a slash",
    );
    assert_file_answer(&get(&vm, "/%61pp.js"), &app, "%61 is a");
    assert_file_answer(
        &get(&vm, "/.well-known/x.txt"),
        &file(&site(), ".well-known/x.txt"),
        ".well-known is carried",
    );
    assert_file_answer(
        &get(&vm, "/Readme.txt"),
        &file(&site(), "Readme.txt"),
        "case-sensitive",
    );
}

#[test]
fn a_method_other_than_get_and_head_reaches_the_handler_even_when_a_file_has_the_path() {
    let vm = vm_with_site("handler");
    for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
        for target in ["/index.html", "/", "/app.js", "/docs/"] {
            let response = ask(&vm, method, target, &[]);
            assert_handler(&response, &format!("{method} {target}"));
        }
    }
}

#[test]
fn head_answers_what_get_does_with_no_body() {
    let vm = vm_with_site("handler");
    for f in carried(&site()) {
        let target = blackbox::dev::percent_encode(&format!("/{}", f.path)).replace("%2F", "/");
        let got = get(&vm, &target);
        let head = ask(&vm, "HEAD", &target, &[]);
        assert_eq!(head.status, 200, "{target}: {}", head.describe());
        assert!(head.body().is_empty(), "{target}: {}", head.describe());
        assert_file_headers(&head, &f, f.bytes.len(), &format!("HEAD {target}"));
        assert_eq!(head.header("content-type"), got.header("content-type"));
    }
    // A HEAD with no file is the handler's.
    let missing = ask(&vm, "HEAD", "/nothing", &[]);
    assert!(missing.header("etag").is_none(), "{}", missing.describe());
}

#[test]
fn the_etag_is_the_sha_256_of_the_bytes_the_same_across_paths_and_versions() {
    let vm = vm();
    let api = vm.api_as(&alice());
    let same = pattern(300);
    let first = [
        File::new("a.bin", same.clone()),
        File::new("b.bin", same.clone()),
    ];
    publish(&api, APP, "one", "handler", &first);
    let a = get(&vm, "/a.bin");
    let b = get(&vm, "/b.bin");
    assert_eq!(a.header("etag"), b.header("etag"), "{}", a.describe());
    let second = [File::new("a.bin", same), File::new("c.bin", "different")];
    blackbox::static_files::send_site(&api, APP, "two", "handler", &second).expect_status(201);
    let after = get(&vm, "/a.bin");
    assert_eq!(
        after.header("etag"),
        a.header("etag"),
        "{}",
        after.describe()
    );
    let c = get(&vm, "/c.bin");
    assert_ne!(c.header("etag"), a.header("etag"));
    // A path the second Version lacks is the handler's.
    assert_handler(&get(&vm, "/b.bin"), "b.bin is not in Version 2");
}

#[test]
fn a_file_is_answered_with_no_code_run_no_engine_process_started_and_no_entry_in_any_log() {
    let vm = vm_with_site("handler");
    // One request to the handler first, so that its record is the model.
    let handled = get(&vm, "/nothing");
    assert_handler(&handled, "/nothing");
    let handled_records = vm.records_of(&handled);
    assert!(
        handled_records.request.get("static").is_none(),
        "expected no `static` member on a request the handler took: {}",
        handled_records.request
    );
    let started = processes_started(&vm, APP);
    let alice_api = vm.api_as(&alice());
    let administrators = vm.api_as(&administrator());
    let entries_before = administrators.operation_log_entries().len();
    let answers: Vec<Response> = ["/index.html", "/app.js", "/audio/clip.m4a", "/"]
        .iter()
        .map(|t| get(&vm, t))
        .collect();
    for answer in &answers {
        assert_eq!(answer.status, 200, "{}", answer.describe());
        let records = vm.records_of(answer);
        records.assert_no_application_code_ran();
        let record = &records.request;
        assert_eq!(record["static"], Value::Bool(true), "{record}");
        assert_eq!(record["application"], APP, "{record}");
        assert_eq!(record["user"], rita().id, "{record}");
        assert_eq!(record["method"], "GET", "{record}");
        assert_eq!(record["status"], 200, "{record}");
        assert_eq!(record["version"], 1, "{record}");
        assert!(
            record.get("limit").is_none(),
            "expected no engine's member on a file's record: {record}"
        );
        assert!(
            answer.header("x-vm-limit").is_none(),
            "{}",
            answer.describe()
        );
        // No log entry of the Application for the request.
        let logs = alice_api
            .get(&format!(
                "/v1/applications/{APP}/logs?request={}",
                answer.request_id()
            ))
            .expect_status(200)
            .json();
        assert_eq!(
            logs["entries"].as_array().map(Vec::len),
            Some(0),
            "expected no log entry for a file's request: {logs}"
        );
    }
    assert_eq!(
        processes_started(&vm, APP),
        started,
        "expected no engine process started for a file"
    );
    assert_eq!(
        administrators.operation_log_entries().len(),
        entries_before,
        "expected no Operation log entry for a file"
    );
}

#[test]
fn what_ingress_adds_to_the_handlers_answer_is_on_a_files_answer_too() {
    let vm = vm_with_site("handler");
    let handled = get(&vm, "/nothing");
    assert_handler(&handled, "/nothing");
    let served = get(&vm, "/app.js");
    // The names the handler's own code sets are not Ingress's.
    let by_the_code = ["content-type", "content-length", "date"];
    for (name, _) in handled.headers() {
        if by_the_code.contains(&name.as_str()) {
            continue;
        }
        assert!(
            served.header(name).is_some(),
            "expected the header `{name}` Ingress puts on the handler's answer on a file's\n{}\n--- the file's\n{}",
            handled.describe(),
            served.describe()
        );
    }
    assert_ne!(handled.request_id(), served.request_id());
}

#[test]
fn a_navigation_to_a_path_with_no_file_reaches_the_handler_when_not_found_is_handler() {
    let vm = vm_with_site("handler");
    let response = ask(&vm, "GET", "/some/route", NAVIGATION);
    assert_handler(&response, "a navigation, notFound handler");
}

/// Fails unless `response` is a `206` of `bytes[first..=last]` of `file`,
/// `Content-Range: bytes first-last/size`.
fn assert_partial(response: &Response, f: &File, first: usize, last: usize, context: &str) {
    assert_eq!(response.status, 206, "{context}\n{}", response.describe());
    assert_eq!(
        response.body(),
        f.bytes.get(first..=last).unwrap_or_default(),
        "{context}: the bytes of the range"
    );
    assert_eq!(
        response.header("content-range"),
        Some(format!("bytes {first}-{last}/{}", f.bytes.len()).as_str()),
        "{context}\n{}",
        response.describe()
    );
    assert_file_headers(response, f, last - first + 1, context);
}

#[test]
fn a_range_is_answered_206_and_the_ranges_that_are_none_read_the_whole_file() {
    let vm = vm_with_site("handler");
    let clip = file(&site(), "audio/clip.m4a");
    let target = "/audio/clip.m4a";
    let range = |value: &str| ask(&vm, "GET", target, &[("range", value)]);
    assert_partial(&range("bytes=0-99"), &clip, 0, 99, "bytes=0-99");
    assert_partial(&range("bytes=100-199"), &clip, 100, 199, "bytes=100-199");
    assert_partial(&range("bytes=4900-"), &clip, 4900, 4999, "bytes=4900-");
    assert_partial(&range("bytes=-100"), &clip, 4900, 4999, "bytes=-100");
    assert_partial(
        &range("bytes=4990-9999"),
        &clip,
        4990,
        4999,
        "cut to the end",
    );
    assert_partial(
        &range("bytes=-99999"),
        &clip,
        0,
        4999,
        "a suffix past the size",
    );
    assert_partial(
        &range("bytes=0-"),
        &clip,
        0,
        4999,
        "the whole file by bytes=0-",
    );
    // A HEAD of a range: the same status and headers, no body.
    let head = ask(&vm, "HEAD", target, &[("range", "bytes=0-9")]);
    assert_eq!(head.status, 206, "{}", head.describe());
    assert!(head.body().is_empty());
    assert_eq!(head.header("content-range"), Some("bytes 0-9/5000"));
    assert_eq!(head.header("content-length"), Some("10"));
    // No range, another unit, malformed, several: the whole file, 200.
    for value in [
        "items=0-9",
        "bytes=abc",
        "bytes=5-2",
        "bytes=",
        "bytes=0-1,5-6",
        "bytes=0-1, 10-20, 30-",
    ] {
        let response = range(value);
        assert_file_answer(&response, &clip, value);
        assert!(response.header("content-range").is_none(), "{value}");
    }
    // A range that cannot be satisfied.
    for value in ["bytes=5000-", "bytes=9999-10000", "bytes=-0"] {
        let response = range(value);
        assert_eq!(response.status, 416, "{value}\n{}", response.describe());
        assert_eq!(
            response.header("content-range"),
            Some("bytes */5000"),
            "{value}"
        );
        assert!(response.body().is_empty(), "{value}");
    }
    // A file of no bytes is never 206 and has no satisfiable range.
    let empty = ask(&vm, "GET", "/empty.txt", &[("range", "bytes=0-")]);
    assert_eq!(
        empty.status,
        416,
        "any range of an empty file: {}",
        empty.describe()
    );
    assert_eq!(empty.header("content-range"), Some("bytes */0"));
}

#[test]
fn conditions_answer_304_and_412_by_the_files_etag_and_dates_are_ignored() {
    let vm = vm_with_site("handler");
    let clip = file(&site(), "audio/clip.m4a");
    let etag = format!("\"{}\"", clip.sha256());
    let other = format!("\"{}\"", "0".repeat(64));
    let target = "/audio/clip.m4a";
    let with = |name: &str, value: &str| ask(&vm, "GET", target, &[(name, value)]);
    // If-None-Match that holds back the file: 304 with no body.
    for value in [
        etag.clone(),
        format!("W/{etag}"),
        "*".to_owned(),
        format!("{other}, {etag}"),
    ] {
        let response = with("if-none-match", &value);
        assert_eq!(response.status, 304, "{value}\n{}", response.describe());
        assert!(response.body().is_empty(), "{value}");
        assert_eq!(response.header("etag"), Some(etag.as_str()), "{value}");
        assert_eq!(response.header("accept-ranges"), Some("bytes"), "{value}");
        assert_eq!(
            response.header("cache-control"),
            Some("private, no-cache"),
            "{value}"
        );
        assert!(response.header("content-length").is_none(), "{value}");
    }
    let head = ask(&vm, "HEAD", target, &[("if-none-match", &etag)]);
    assert_eq!(head.status, 304, "{}", head.describe());
    // One that does not: the file.
    assert_file_answer(&with("if-none-match", &other), &clip, "another tag");
    // If-Match that fails: 412; one that holds: the file.
    for value in [other.clone(), format!("W/{etag}")] {
        let response = with("if-match", &value);
        assert_eq!(response.status, 412, "{value}\n{}", response.describe());
        assert!(response.body().is_empty(), "{value}");
    }
    assert_file_answer(&with("if-match", &etag), &clip, "If-Match holds");
    assert_file_answer(&with("if-match", "*"), &clip, "If-Match *");
    assert_eq!(
        ask(&vm, "HEAD", target, &[("if-match", &other)]).status,
        412
    );
    // If-Match is decided before If-None-Match.
    let both = ask(
        &vm,
        "GET",
        target,
        &[("if-match", &other), ("if-none-match", &etag)],
    );
    assert_eq!(both.status, 412, "{}", both.describe());
    // The file has no Last-Modified: the date conditions are ignored.
    for (name, value) in [
        ("if-modified-since", "Sun, 06 Nov 2039 08:49:37 GMT"),
        ("if-modified-since", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ("if-unmodified-since", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ("if-unmodified-since", "Sun, 06 Nov 2039 08:49:37 GMT"),
    ] {
        assert_file_answer(&with(name, value), &clip, &format!("{name}: {value}"));
    }
    // If-Range: a tag that matches keeps the range, one that does not reads
    // the whole file; a date is ignored as a validator (no match).
    let ranged = |validator: &str| {
        ask(
            &vm,
            "GET",
            target,
            &[("range", "bytes=0-9"), ("if-range", validator)],
        )
    };
    assert_partial(&ranged(&etag), &clip, 0, 9, "If-Range matches");
    assert_file_answer(&ranged(&other), &clip, "If-Range does not match");
    assert_file_answer(
        &ranged("Sun, 06 Nov 2039 08:49:37 GMT"),
        &clip,
        "If-Range with a date",
    );
    assert_file_answer(&ranged(&format!("W/{etag}")), &clip, "If-Range weak");
    // If-Range without a Range is ignored.
    assert_file_answer(&with("if-range", &other), &clip, "If-Range alone");
    // A condition that holds back is decided before the range is refused.
    let held = ask(
        &vm,
        "GET",
        target,
        &[("range", "bytes=9000-"), ("if-none-match", &etag)],
    );
    assert_eq!(held.status, 304, "{}", held.describe());
}
