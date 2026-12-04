//! `notFound: "single-page-application"` (CONTRACT.md, "Static files:
//! Serving"; ticket "Static files", the default taken for the fallback): a
//! `GET` or `HEAD` that matches no file and is a navigation (`Sec-Fetch-Mode`
//! `navigate`, or no such header and an `Accept` that names `text/html`) is
//! answered with `/index.html`, status `200`; every other request that
//! matches no file reaches the handler, so that `/api/...` calls still do.
//!
//! Time: a second each. Worst case while red: nothing allocates.

use blackbox::http::Response;
use blackbox::people::alice;
use blackbox::static_files::{
    APP, DATA_FETCH, File, NAVIGATION, ask, assert_file_answer, assert_file_headers, carried, file,
    is_handler_answer, publish, site, vm_with_site,
};
use blackbox::vm::vm;

fn assert_handler(response: &Response, context: &str) {
    assert!(
        is_handler_answer(response),
        "{context}: expected the handler's answer\n{}",
        response.describe()
    );
}

#[test]
fn a_navigation_to_a_path_with_no_file_is_answered_with_the_index_page_and_status_200() {
    let vm = vm_with_site("single-page-application");
    let index = file(&site(), "index.html");
    for target in [
        "/some/deep/route",
        "/nothing",
        "/missing.js",
        "/docs",
        "/x?y=1",
    ] {
        // Sec-Fetch-Mode: navigate, with and without an Accept.
        assert_file_answer(
            &ask(&vm, "GET", target, &[("sec-fetch-mode", "navigate")]),
            &index,
            &format!("{target}: navigate"),
        );
        assert_file_answer(
            &ask(&vm, "GET", target, NAVIGATION),
            &index,
            &format!("{target}: a browser's navigation"),
        );
        // No Sec-Fetch-Mode, an Accept that names text/html.
        assert_file_answer(
            &ask(&vm, "GET", target, &[("accept", "text/html")]),
            &index,
            &format!("{target}: Accept text/html"),
        );
        assert_file_answer(
            &ask(
                &vm,
                "GET",
                target,
                &[("accept", "application/json, text/html;q=0.5")],
            ),
            &index,
            &format!("{target}: Accept names text/html among others"),
        );
    }
    // HEAD is the same with no body.
    let head = ask(&vm, "HEAD", "/some/route", NAVIGATION);
    assert_eq!(head.status, 200, "{}", head.describe());
    assert!(head.body().is_empty());
    assert_file_headers(&head, &index, index.bytes.len(), "HEAD of a navigation");
}

#[test]
fn what_is_not_a_navigation_reaches_the_handler() {
    let vm = vm_with_site("single-page-application");
    // Fetches of data, scripts and the rest.
    assert_handler(&ask(&vm, "GET", "/api/items", DATA_FETCH), "a cors fetch");
    assert_handler(&ask(&vm, "GET", "/api/items", &[]), "no header at all");
    for accept in [
        "application/json",
        "*/*",
        "text/*",
        "image/png",
        "text/plain",
    ] {
        assert_handler(
            &ask(&vm, "GET", "/api/items", &[("accept", accept)]),
            &format!("Accept {accept}"),
        );
    }
    for mode in ["cors", "no-cors", "same-origin", "websocket"] {
        assert_handler(
            &ask(
                &vm,
                "GET",
                "/api/items",
                &[("sec-fetch-mode", mode), ("accept", "text/html")],
            ),
            &format!("Sec-Fetch-Mode {mode} with Accept text/html"),
        );
    }
    // A Sec-Fetch-Mode that says navigate wins over an Accept that does not.
    assert_file_answer(
        &ask(
            &vm,
            "GET",
            "/api/items",
            &[
                ("sec-fetch-mode", "navigate"),
                ("accept", "application/json"),
            ],
        ),
        &file(&site(), "index.html"),
        "navigate with Accept json",
    );
    // A method other than GET and HEAD, a navigation or not.
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        assert_handler(
            &ask(&vm, method, "/some/route", NAVIGATION),
            &format!("{method} of a navigation"),
        );
    }
}

#[test]
fn a_path_with_a_file_is_its_file_whatever_the_headers_and_a_folder_keeps_its_own_index() {
    let vm = vm_with_site("single-page-application");
    assert_file_answer(
        &ask(&vm, "GET", "/app.js", NAVIGATION),
        &file(&site(), "app.js"),
        "a navigation to a file",
    );
    assert_file_answer(
        &ask(&vm, "GET", "/app.js", DATA_FETCH),
        &file(&site(), "app.js"),
        "a fetch of a file",
    );
    assert_file_answer(
        &ask(&vm, "GET", "/docs/", NAVIGATION),
        &file(&site(), "docs/index.html"),
        "/docs/ is docs/index.html",
    );
    // A request that is not a navigation to a path no file has is the
    // handler's, and a POST to a file's path too.
    assert_handler(&ask(&vm, "POST", "/app.js", &[]), "POST /app.js");
}

#[test]
fn with_no_index_page_at_the_root_a_navigation_reaches_the_handler() {
    let vm = vm();
    let api = vm.api_as(&alice());
    let only_docs: Vec<File> = carried(&site())
        .into_iter()
        .filter(|f| f.path != "index.html")
        .collect();
    publish(&api, APP, "handler", "single-page-application", &only_docs);
    assert_handler(
        &ask(&vm, "GET", "/some/route", NAVIGATION),
        "no root index.html",
    );
    // docs/index.html is not the root's.
    assert_handler(
        &ask(&vm, "GET", "/nothing", &[("accept", "text/html")]),
        "Accept html",
    );
}

#[test]
fn not_found_handler_never_falls_back() {
    let vm = vm_with_site("handler");
    assert_handler(
        &ask(&vm, "GET", "/some/route", NAVIGATION),
        "notFound handler",
    );
}

#[test]
fn the_fallback_answers_range_and_conditions_as_the_index_file_does() {
    let vm = vm_with_site("single-page-application");
    let index = file(&site(), "index.html");
    let ranged = ask(
        &vm,
        "GET",
        "/some/route",
        &[("sec-fetch-mode", "navigate"), ("range", "bytes=0-4")],
    );
    assert_eq!(ranged.status, 206, "{}", ranged.describe());
    assert_eq!(ranged.body(), index.bytes.get(..5).unwrap_or_default());
    let etag = format!("\"{}\"", index.sha256());
    let held = ask(
        &vm,
        "GET",
        "/some/route",
        &[("sec-fetch-mode", "navigate"), ("if-none-match", &etag)],
    );
    assert_eq!(held.status, 304, "{}", held.describe());
}

#[test]
fn the_fallback_has_its_request_record_say_static_and_runs_no_code() {
    let vm = vm_with_site("single-page-application");
    let answer = ask(&vm, "GET", "/some/route", NAVIGATION);
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let records = vm.records_of(&answer);
    records.assert_no_application_code_ran();
    assert_eq!(records.request["static"], true, "{}", records.request);
    assert_eq!(records.request["path"], "/some/route");
    assert_eq!(records.request["status"], 200);
}
