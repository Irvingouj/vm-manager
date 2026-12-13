//! Sign-in, sharing and a disabled Application come before a static file
//! (CONTRACT.md, "Static files: Serving"; ticket "Static files": "A person
//! who is not signed in or not shared with cannot fetch a static file").
//!
//! Each case asks for a path with a file and for one with none (and, in the
//! single-page mode, for a navigation that would be answered with the
//! index page); the two answers are the same, byte for byte but for
//! `x-vm-request-id`, so that nobody learns whether a file is there. A
//! person who may open gets the file.
//!
//! Time: a second or two each. Worst case while red: nothing allocates.

use blackbox::admin::{self, assert_disabled_plain, disable_ok, enable_ok};
use blackbox::http::Response;
use blackbox::people::{alice, bob, carol};
use blackbox::sharing::{add, group, share_ok};
use blackbox::static_files::{
    APP, NAVIGATION, assert_file_answer, carried, file, get, is_handler_answer, put_file,
    send_site, site, vm_with_site,
};
use blackbox::vm::Vm;

/// The answer without the member that differs from one request to the next.
fn same_but_the_id(a: &Response, b: &Response, context: &str) {
    assert_eq!(
        a.status,
        b.status,
        "{context}\n{}\n---\n{}",
        a.describe(),
        b.describe()
    );
    assert_eq!(
        a.body(),
        b.body(),
        "{context}\n{}\n---\n{}",
        a.describe(),
        b.describe()
    );
    let comparable = |r: &Response| {
        let mut headers: Vec<(String, String)> = r
            .headers()
            .iter()
            .filter(|(n, _)| n != "x-vm-request-id" && n != "date")
            .cloned()
            .collect();
        headers.sort();
        headers
    };
    assert_eq!(comparable(a), comparable(b), "{context}: the headers");
}

/// `APP` made by alice with the fixture site and shared with nobody.
fn unshared() -> Vm {
    let vm = admin::start();
    let api = vm.api_as(&alice());
    api.create_application(APP).expect_status(201);
    send_site(
        &api,
        APP,
        "handler",
        "single-page-application",
        &carried(&site()),
    )
    .expect_status(201);
    vm
}

#[test]
fn someone_not_signed_in_gets_the_same_refusal_for_a_file_and_for_a_path_with_none() {
    let vm = vm_with_site("single-page-application");
    let ask = |target: &str, method: &str, headers: &[(&str, &str)]| {
        let mut request = vm.request(APP, target).method(method);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        request.send()
    };
    for (method, headers) in [
        ("GET", &[][..]),
        ("HEAD", &[][..]),
        ("GET", &[("range", "bytes=0-3")][..]),
        ("GET", NAVIGATION),
    ] {
        let with_file = ask("/audio/clip.m4a", method, headers);
        let without = ask("/nothing/at/all", method, headers);
        assert_eq!(with_file.status, 401, "{}", with_file.describe());
        assert!(with_file.header("etag").is_none() && with_file.body().len() <= 200);
        same_but_the_id(&with_file, &without, &format!("{method} {headers:?}: 401"));
    }
}

#[test]
fn someone_the_application_is_not_shared_with_gets_the_same_403_for_every_path() {
    let vm = unshared();
    let stranger = carol();
    // alice, a Contributor, opens it; the file is served.
    let opened = blackbox::static_files::ask_as(&vm, &alice(), "GET", "/app.js", &[]);
    assert_file_answer(&opened, &file(&site(), "app.js"), "a Contributor");
    for (method, headers) in [
        ("GET", &[][..]),
        ("HEAD", &[][..]),
        ("GET", &[("range", "bytes=0-3")][..]),
        ("GET", &[("if-none-match", "*")][..]),
        ("GET", NAVIGATION),
        ("GET", &[("accept", "text/html")][..]),
    ] {
        let with_file =
            blackbox::static_files::ask_as(&vm, &stranger, method, "/audio/clip.m4a", headers);
        let without =
            blackbox::static_files::ask_as(&vm, &stranger, method, "/nothing/at/all", headers);
        assert_eq!(
            with_file.status,
            403,
            "{method} {headers:?}\n{}",
            with_file.describe()
        );
        assert!(
            with_file.header("etag").is_none() && with_file.header("accept-ranges").is_none(),
            "{}",
            with_file.describe()
        );
        assert!(!is_handler_answer(&with_file));
        same_but_the_id(&with_file, &without, &format!("{method} {headers:?}: 403"));
    }
    // Neither the file's bytes nor its name is in the refusal.
    let refusal = blackbox::static_files::ask_as(&vm, &stranger, "GET", "/index.html", &[]);
    assert!(
        !refusal.text().contains("<title>"),
        "{}",
        refusal.describe()
    );
}

#[test]
fn sharing_opens_the_files_and_unsharing_closes_them_at_the_next_request() {
    let vm = unshared();
    let alice_api = vm.api_as(&alice());
    let staff = bob().in_groups(&["staff"]);
    let outsider = carol().in_groups(&["elsewhere"]);
    let target = "/style.css";
    let read = |who| blackbox::static_files::ask_as(&vm, who, "GET", target, &[]);
    assert_eq!(read(&staff).status, 403);
    share_ok(&alice_api, &vm, APP, &add(&[group("staff")]));
    assert_file_answer(
        &read(&staff),
        &file(&site(), "style.css"),
        "shared with staff",
    );
    assert_eq!(
        read(&outsider).status,
        403,
        "{}",
        read(&outsider).describe()
    );
    alice_api
        .change_sharing(
            APP,
            &serde_json::json!({ "remove": [ { "group": "staff" } ] }),
        )
        .expect_status(200);
    assert_eq!(read(&staff).status, 403);
}

#[test]
fn a_disabled_application_answers_for_a_file_as_for_any_path_and_serves_it_again_once_enabled() {
    let vm = vm_with_site("single-page-application");
    assert_eq!(get(&vm, "/app.js").status, 200);
    disable_ok(&vm, APP);
    for (method, headers) in [
        ("GET", &[][..]),
        ("HEAD", &[][..]),
        ("GET", &[("range", "bytes=0-3")][..]),
        ("GET", NAVIGATION),
    ] {
        let with_file = blackbox::static_files::ask(&vm, method, "/app.js", headers);
        let without = blackbox::static_files::ask(&vm, method, "/nothing", headers);
        assert!(
            with_file.header("etag").is_none(),
            "{}",
            with_file.describe()
        );
        same_but_the_id(
            &with_file,
            &without,
            &format!("{method} {headers:?}: disabled"),
        );
        if method == "GET" && headers.is_empty() {
            assert_disabled_plain(&with_file, APP, "a file of a disabled Application");
        }
    }
    enable_ok(&vm, APP);
    assert_file_answer(
        &get(&vm, "/app.js"),
        &file(&site(), "app.js"),
        "enabled again",
    );
}

#[test]
fn an_address_that_is_no_application_is_answered_the_same_for_any_path() {
    let vm = vm_with_site("handler");
    let ghost = |target: &str| {
        vm.request("ghost", target)
            .as_user(&blackbox::people::rita())
            .send()
    };
    let a = ghost("/app.js");
    assert_eq!(a.status, 404, "{}", a.describe());
    same_but_the_id(&a, &ghost("/nothing"), "an unknown Application");
}

#[test]
fn a_file_sent_for_a_name_does_not_make_the_application_serve_it_before_a_version_lists_it() {
    // Files are stored for a name; only a Version makes them served.
    let vm = admin::start();
    let api = vm.api_as(&alice());
    api.create_application(APP).expect_status(201);
    api.share_with_everyone(APP);
    let page = file(&site(), "index.html");
    put_file(&api, APP, &page.bytes).expect_status(201);
    // No Version at all: nothing serves, whatever has been sent.
    let before = get(&vm, "/index.html");
    assert_eq!(before.status, 404, "{}", before.describe());
}

#[test]
fn a_static_path_with_an_unsent_body_stops_at_the_first_admission_decision() {
    use blackbox::body::{BodyEnd, Framing, REQUEST_BODY_BOUND, Raw};
    use blackbox::engine_process::processes_started;
    use std::time::Duration;

    let vm = unshared();
    let started = processes_started(&vm, APP);
    // Send only headers. Reading even one byte would send 100 Continue.
    // The largest stated length is one byte past the limit.
    let check = |who: &blackbox::User, method: &str, length, status, version| {
        let mut raw = Raw::connect(vm.address());
        raw.send_head(
            method,
            "/app.js",
            &vm.host_of(APP),
            Some(who),
            Framing::Length(length),
            &[("Expect", "100-continue")],
        );
        let head = raw.read_head(Duration::from_secs(5));
        assert_eq!(
            head.status, status,
            "{method} as {} with {length} bytes",
            who.id
        );
        assert_eq!(raw.interims(), 0);
        let records = vm.records_of_id(&head.request_id());
        records.assert_no_application_code_ran();
        let record = &records.request;
        assert_eq!(record["method"], method);
        assert_eq!(record["path"], "/app.js");
        assert_eq!(record["application"], APP);
        assert_eq!(record["user"], who.id);
        assert_eq!(record["version"], serde_json::json!(version), "{record}");
        assert_eq!(record["status"], status);
        if status == 200 {
            assert_eq!(record["static"], true);
            let mut body = Vec::new();
            assert_eq!(
                raw.drain_body(Duration::from_secs(5), |chunk| body
                    .extend_from_slice(chunk)),
                BodyEnd::Whole
            );
            assert_eq!(body, file(&site(), "app.js").bytes);
        } else {
            assert!(head.header("etag").is_none());
            assert!(record.get("static").is_none());
        }
    };
    let over = REQUEST_BODY_BOUND + 1;
    disable_ok(&vm, APP);
    check(&carol(), "PURGE", over, 403, None);
    check(&alice(), "PURGE", over, 503, None);
    enable_ok(&vm, APP);
    check(&alice(), "PURGE", over, 405, Some(1));
    check(&alice(), "GET", over, 413, Some(1));
    check(&alice(), "GET", REQUEST_BODY_BOUND, 200, Some(1));
    assert_eq!(processes_started(&vm, APP), started);
}
