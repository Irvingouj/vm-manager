//! The local run serves the static folder from the project's disk
//! (CONTRACT.md, "Static files: The local run"; ticket "Static files": "A
//! file in the named directory is served at its path ... deployed and
//! locally"): `vibe request` and `vibe dev`, the same matching, statuses and
//! headers as an installation, a file edited showing at the next request
//! without a restart and without a rebuild, and the folder's refusals at
//! the start and at a request.
//!
//! Time: a local run starts a private Postgres: seconds each.

use std::fs;

use blackbox::dev::Dev;
use blackbox::local::{Local, OUTSIDER};
use blackbox::sdk::TempProject;
use blackbox::static_files::{
    HANDLER_TS, STATIC_PUBLIC, STATIC_SPA, content_type_of, file, manifest_with, recording,
    sha256_hex, site, write_files,
};
use serde_json::{Value, json};

const NAME: &str = "local-site";

/// A project made by `vibe new`, its Manifest with `static_literal`, the
/// marker handler, and the fixture site in `public/`.
fn project(local: &Local, static_literal: &str) -> TempProject {
    let project = blackbox::local::local_project(&local.machine, NAME, &[]);
    project.write("manifest.ts", &manifest_with(NAME, Some(static_literal)));
    project.write("src/index.ts", HANDLER_TS);
    write_files(&project.dir, "public", &site());
    project
}

/// The first value of a response header of a `vibe request`'s output.
fn header_of(body: &Value, name: &str) -> Option<String> {
    body["headers"][name][0].as_str().map(str::to_owned)
}

#[test]
fn a_file_is_answered_by_the_local_run_with_its_type_etag_and_range_and_a_miss_reaches_the_handler()
{
    let local = Local::new();
    let project = project(&local, STATIC_PUBLIC);
    let dir = &project.dir;
    let page = file(&site(), "index.html");
    let asked = local.request_ok(dir, "/", OUTSIDER, &[]);
    assert_eq!(asked.status(), 200, "{}", asked.describe());
    assert_eq!(
        asked.body["body"],
        String::from_utf8_lossy(&page.bytes).as_ref(),
        "{}",
        asked.describe()
    );
    assert_eq!(
        header_of(&asked.body, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        header_of(&asked.body, "etag"),
        Some(format!("\"{}\"", page.sha256()))
    );
    assert_eq!(
        header_of(&asked.body, "cache-control").as_deref(),
        Some("private, no-cache")
    );
    assert_eq!(
        header_of(&asked.body, "accept-ranges").as_deref(),
        Some("bytes")
    );
    assert_eq!(asked.body["printed"], json!([]), "no code ran for a file");
    assert_eq!(asked.body["operations"], json!([]));
    // A file that is not text comes as base64, whole.
    let clip = local.request_ok(dir, "/audio/clip.m4a", OUTSIDER, &[]);
    assert_eq!(clip.body["body"], Value::Null, "{}", clip.describe());
    assert_eq!(
        header_of(&clip.body, "content-type").as_deref(),
        Some(content_type_of("a.m4a").as_str())
    );
    assert!(clip.body["body_base64"].is_string(), "{}", clip.describe());
    assert_eq!(
        header_of(&clip.body, "content-length"),
        Some(recording().len().to_string())
    );
    // A range is answered 206.
    let part = local.request_ok(dir, "/app.js", OUTSIDER, &["--header", "range: bytes=0-6"]);
    assert_eq!(part.status(), 206, "{}", part.describe());
    assert_eq!(part.body["body"], "console", "{}", part.describe());
    assert_eq!(
        header_of(&part.body, "content-range").as_deref(),
        Some("bytes 0-6/20")
    );
    // A condition that holds back the file: 304.
    let etag = format!("\"{}\"", file(&site(), "app.js").sha256());
    let held = local.request_ok(
        dir,
        "/app.js",
        OUTSIDER,
        &["--header", &format!("if-none-match: {etag}")],
    );
    assert_eq!(held.status(), 304, "{}", held.describe());
    // HEAD: the headers, no body.
    let head = local.request_ok(dir, "/app.js", OUTSIDER, &["--method", "HEAD"]);
    assert_eq!(head.status(), 200, "{}", head.describe());
    assert!(
        head.body["body"].is_null() || head.body["body"] == "",
        "{}",
        head.describe()
    );
    assert_eq!(
        header_of(&head.body, "content-length").as_deref(),
        Some("20")
    );
    // A miss, a dotfile and a POST to a file's path reach the handler.
    for (target, method) in [
        ("/nothing", "GET"),
        ("/.hidden", "GET"),
        ("/app.js", "POST"),
        ("/%2e%2e/manifest.ts", "GET"),
    ] {
        let missed = local.request_ok(dir, target, OUTSIDER, &["--method", method]);
        assert!(
            missed.body["body"]
                .as_str()
                .is_some_and(|b| b.starts_with(&format!("handler:{method}:"))),
            "{method} {target}: expected the handler\n{}",
            missed.describe()
        );
        assert!(header_of(&missed.body, "etag").is_none(), "{target}");
    }
    // A single-page-application Manifest answers a navigation with the index.
    project.write("manifest.ts", &manifest_with(NAME, Some(STATIC_SPA)));
    let nav = local.request_ok(
        dir,
        "/some/route",
        OUTSIDER,
        &[
            "--header",
            "sec-fetch-mode: navigate",
            "--header",
            "accept: text/html",
        ],
    );
    assert_eq!(nav.status(), 200);
    assert_eq!(
        nav.body["body"],
        String::from_utf8_lossy(&page.bytes).as_ref()
    );
}

#[test]
fn a_folder_the_run_refuses_ends_a_request_with_the_checks_reason_and_no_request_is_made() {
    let local = Local::new();
    let project = project(&local, STATIC_PUBLIC);
    let dir = &project.dir;
    std::os::unix::fs::symlink("index.html", dir.join("public/alias.html")).unwrap();
    let run = local.request(dir, "/", OUTSIDER, &[]);
    run.json_error(1, "static-file-refused");
    assert_eq!(
        run.json()["error"]["path"],
        "alias.html",
        "{}",
        run.describe()
    );
    fs::remove_file(dir.join("public/alias.html")).unwrap();
    local.request_ok(dir, "/", OUTSIDER, &[]);
    // The folder is not there.
    project.write(
        "manifest.ts",
        &manifest_with(NAME, Some("{ directory: \"nope\" }")),
    );
    local
        .request(dir, "/", OUTSIDER, &[])
        .json_error(1, "static-directory");
    // The Manifest's own faults are the Manifest's.
    project.write(
        "manifest.ts",
        &manifest_with(NAME, Some("{ directory: \"../up\" }")),
    );
    let run = local.request(dir, "/", OUTSIDER, &[]);
    assert_eq!(
        run.expect_code(1).json()["error"]["reason"],
        "check-failed",
        "{}",
        run.describe()
    );
}

#[test]
fn vibe_dev_serves_a_file_as_it_is_on_disk_at_each_request_with_no_restart_and_no_rebuild() {
    let local = Local::new();
    let project = project(&local, STATIC_PUBLIC);
    let dev = Dev::start(&local, &project.dir, NAME);
    let mut browser = dev.browser();
    browser.choose(OUTSIDER);
    let at = |browser: &mut blackbox::dev::Browser, target: &str| browser.get(target);
    let first = at(&mut browser, "/app.js");
    assert_eq!(first.status, 200, "{}", first.describe());
    assert_eq!(first.text(), "console.log(\"app\");\n");
    assert_eq!(
        first.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    // An edit shows at the next request.
    fs::write(
        project.dir.join("public/app.js"),
        "console.log(\"edited\");\n",
    )
    .unwrap();
    assert_eq!(
        at(&mut browser, "/app.js").text(),
        "console.log(\"edited\");\n"
    );
    // A new file shows, a removed one is the handler's.
    fs::write(project.dir.join("public/new.txt"), "brand new\n").unwrap();
    assert_eq!(at(&mut browser, "/new.txt").text(), "brand new\n");
    fs::remove_file(project.dir.join("public/new.txt")).unwrap();
    let gone = at(&mut browser, "/new.txt");
    assert!(
        gone.text().starts_with("handler:GET:/new.txt"),
        "{}",
        gone.describe()
    );
    // The new bytes have their own etag.
    let after = at(&mut browser, "/style.css");
    assert_eq!(
        after.header("etag"),
        Some(format!("\"{}\"", sha256_hex(b"body { margin: 0 }\n")).as_str())
    );
    // No rebuild was made for any of it.
    assert!(
        dev.events("rebuilt").is_empty(),
        "a change of a static file alone is no rebuild\n{}",
        dev.stdout()
    );
    // A range, by the request a player sends.
    let request = browser
        .build("GET", "/audio/clip.m4a")
        .header("range", "bytes=10-19");
    let ranged = browser.send(&request);
    assert_eq!(ranged.status, 206, "{}", ranged.describe());
    assert_eq!(ranged.header("content-range"), Some("bytes 10-19/5000"));
    assert_eq!(ranged.body(), recording().get(10..20).unwrap_or_default());
    // A change of the Manifest's `notFound` is a rebuild, and is read.
    project.write("manifest.ts", &manifest_with(NAME, Some(STATIC_SPA)));
    let nav = browser
        .build("GET", "/some/route")
        .header("sec-fetch-mode", "navigate");
    let index = browser.send(&nav);
    assert_eq!(index.status, 200, "{}", index.describe());
    assert!(
        index.text().contains("<title>home</title>"),
        "{}",
        index.describe()
    );
    assert_eq!(dev.events("rebuilt").len(), 1, "{}", dev.stdout());
}

#[test]
fn vibe_dev_gives_no_file_to_a_request_with_no_chosen_test_user() {
    let local = Local::new();
    let project = project(&local, STATIC_PUBLIC);
    let dev = Dev::start(&local, &project.dir, NAME);
    let mut browser = dev.browser();
    let asked = browser
        .build("GET", "/app.js")
        .header("accept", "text/html");
    let page = browser.send(&asked);
    assert_eq!(page.status, 303, "{}", page.describe());
    assert!(
        page.header("location")
            .is_some_and(|l| l.starts_with("/_vm/test-user?next="))
    );
    // Not a page: a browser's own `Accept` begins `text/html`, which the
    // local run answers with the redirect above.
    browser.accept = "application/json".to_owned();
    let other = browser.build("GET", "/app.js");
    let refused = browser.send(&other);
    assert_eq!(refused.status, 401, "{}", refused.describe());
    assert!(refused.header("etag").is_none() && !refused.text().contains("console.log"));
    // The same for a path with no file.
    let nothing = browser.send(&browser.build("GET", "/nothing"));
    assert_eq!(nothing.status, refused.status);
}

#[test]
fn vibe_dev_answers_a_refused_folder_with_its_page_until_it_is_corrected() {
    let local = Local::new();
    let project = project(&local, STATIC_PUBLIC);
    let dev = Dev::start(&local, &project.dir, NAME);
    let mut browser = dev.browser();
    browser.choose(OUTSIDER);
    assert_eq!(browser.get("/app.js").status, 200);
    let link = project.dir.join("public/alias.html");
    std::os::unix::fs::symlink("index.html", &link).unwrap();
    let refused = browser.get("/app.js");
    assert_eq!(refused.status, 500, "{}", refused.describe());
    assert!(
        refused.text().contains("static-file-refused") && refused.text().contains("alias.html"),
        "expected the page to give the reason and the path\n{}",
        refused.describe()
    );
    let other = browser.get("/nothing");
    assert_eq!(
        other.status, 500,
        "every request is answered so until the folder is corrected"
    );
    fs::remove_file(&link).unwrap();
    assert_eq!(browser.get("/app.js").status, 200);
}
