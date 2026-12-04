//! What the User is answered when the platform ends a request at a limit
//! (CONTRACT.md, "Limits per request": "A request ended at a limit: what
//! the User is answered"): the fixed `500` with `x-vm-limit` naming the
//! limit, for each row of the table but `memory`
//! (`limits_memory_hostile.rs`); none for any other failure and none on a
//! response of the code's own; `limit` in the program's `request` record;
//! the next requests served; the same in the local run.
//!
//! Red now: no `500` has `x-vm-limit` and no `request` record has `limit`
//! (the tests of "none" pass now: they pin it).

use std::fs;
use std::time::Duration;

use blackbox::engine_process::{engine_of, signal_engine, wait_for_ended};
use blackbox::limits::{APP, Limited, assert_ended_at, assert_no_limit_header, set};
use blackbox::local::{Local, OUTSIDER, local_project};
use blackbox::records::event;
use blackbox::{Response, wait};

/// The program's `request` record of `response`.
fn request_record(h: &Limited, response: &Response) -> serde_json::Value {
    let id = response.request_id();
    h.vm()
        .wait_for_record("the request's `request` record", |r| {
            event(r) == "request" && r["request"] == id.as_str()
        })
}

#[test]
fn each_limit_s_end_says_its_word_and_the_request_record_has_it() {
    let h = Limited::start();
    let cases: [(&str, &str, Option<u64>); 3] = [
        ("/spin?ms=60000", "cpu", Some(2000)),
        ("/body?mib=9", "response-size", Some(8)),
        ("/headers?n=101&bytes=1", "response-headers", None),
    ];
    for (path, word, number) in cases {
        let answer = h.get(path);
        assert_ended_at(&answer, word, number);
        assert_eq!(request_record(&h, &answer)["limit"], word, "{path}");
        h.assert_still_served();
    }
    // More than 64 KiB of headers, in fewer than 100.
    let answer = h.get("/headers?n=20&bytes=4000");
    assert_ended_at(&answer, "response-headers", None);
    set(h.vm(), "request-time", 2);
    let answer = h.get("/never");
    assert_ended_at(&answer, "time", Some(2));
    assert_eq!(request_record(&h, &answer)["limit"], "time");
    h.assert_still_served();
}

/// Passes now: there is no `x-vm-limit` at all; pins that none comes for a
/// failure that is not a limit, nor from the code.
#[test]
fn a_failure_that_is_no_limit_and_the_code_s_own_answers_have_no_x_vm_limit() {
    let h = Limited::start();
    for path in ["/throw", "/reject", "/not-a-response"] {
        let answer = h.get(path);
        assert_eq!(answer.status, 500, "{path}\n{}", answer.describe());
        assert_no_limit_header(&answer, path);
        assert!(
            request_record(&h, &answer).get("limit").is_none(),
            "{path}: no `limit` in the `request` record"
        );
    }
    let own = h.get("/set-limit-header");
    assert_eq!(own.status, 200, "{}", own.describe());
    assert_no_limit_header(&own, "a 200 of the code's own that set the header");
    let own = h.get("/own-500");
    assert_eq!(own.status, 500, "{}", own.describe());
    assert_eq!(own.text(), "my own failure");
    assert_no_limit_header(&own, "a 500 of the code's own that set the header");
    let plain = h.get("/spin?ms=1");
    assert!(request_record(&h, &plain).get("limit").is_none());
}

/// Passes now (no `x-vm-limit` exists): pins that a fault is not a limit.
#[test]
fn a_request_whose_engine_process_ended_by_a_fault_has_no_x_vm_limit() {
    let h = Limited::start();
    h.get("/spin?ms=1").expect_status(200);
    std::thread::scope(|scope| {
        let under_way = scope.spawn(|| h.get("/wait?ms=20000&say=faulted"));
        wait::until(
            "the request given to the code",
            Duration::from_secs(30),
            Duration::from_millis(50),
            || {
                h.vm()
                    .records()
                    .iter()
                    .any(|r| event(r) == "printed" && r["message"] == "waiting faulted")
                    .then_some(())
            },
        );
        let pid = engine_of(h.vm(), APP);
        signal_engine(h.vm(), pid, "KILL");
        wait_for_ended(h.vm(), APP, 1, Duration::from_secs(10));
        let answer = under_way.join().unwrap();
        assert_eq!(answer.status, 500, "{}", answer.describe());
        assert_no_limit_header(&answer, "an engine process killed");
    });
}

/// Red now: the local run's `500` has no `x-vm-limit`.
#[test]
fn vm_request_of_a_loop_says_cpu_and_of_a_throw_says_nothing() {
    let local = Local::new();
    let project = local_project(&local.machine, "local-limits", &[]);
    let good = fs::read_to_string(project.path("src/index.ts")).unwrap();
    let changed = good.replace(
        "async fetch(request, ctx) {",
        "async fetch(request, ctx) {\n    const path = new URL(request.url).pathname;\n    if (path === \"/spin\") { for (;;) {} }\n    if (path === \"/throw\") { throw new Error(\"thrown\"); }",
    );
    assert_ne!(changed, good, "the harness's own check: the handler's head");
    project.write("src/index.ts", &changed);
    let spun = local.request_ok(&project.dir, "/spin", OUTSIDER, &["--timeout", "60"]);
    assert_eq!(spun.status(), 500, "{}", spun.describe());
    assert_eq!(
        spun.body["headers"]["x-vm-limit"][0],
        "cpu",
        "{}",
        spun.describe()
    );
    let thrown = local.request_ok(&project.dir, "/throw", OUTSIDER, &["--timeout", "60"]);
    assert_eq!(thrown.status(), 500, "{}", thrown.describe());
    assert!(
        thrown.body["headers"].get("x-vm-limit").is_none(),
        "{}",
        thrown.describe()
    );
}
