//! The local run (CONTRACT.md, "Each Application's code runs in a process of
//! its own: The local run"; ticket #100, stage 2): `vibe dev` and `vibe
//! request` run the project's code in an engine process too. A request whose
//! code ends the process (`new Array(2**27).fill(0)`) is answered with the
//! fixed `500` and the reason, as deployed; `vibe dev` serves the next
//! request, and `vibe request` ends as it does for any failed request (`0`,
//! the response with its status `500` printed, and the reason in `uncaught`:
//! "a 500 is a result"); ending either ends its engine process, however it
//! ends.
//!
//! The project's code is the harness's own (`blackbox/src/local.rs`) with
//! three routes: `/oom` (`new Array(2**27).fill(0)`), `/slow?ms=<n>` and
//! `/` (`{ user }`).
//!
//! The program here is the Builder's `vibe` of the harness's `Local` machine
//! (`Running`, which has the rig's watch: its cap is the rig's own,
//! 4,096 MiB, or `VIBE_TEST_MEMORY_CAP_MIB`). The rig ends a `vibe` it
//! drops, kills at its timeout or has sent a signal, together with its engine
//! processes (`Running`'s drop). Worst case while red: **the first assertion
//! of each hostile test is that an engine process exists after a plain
//! request**, which fails while it is not built, before `/oom` is sent; if it
//! were sent with the code in the local program itself it would hold about
//! 1 GiB before the engine ends it, as today.
//!
//! Each test makes a project and a private Postgres: about half a minute.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::path::Path;
use std::time::{Duration, Instant};

use blackbox::dev::Dev;
use blackbox::engine_process::{Engines, alive, engines_of, note_engines};
use blackbox::local::{Local, OUTSIDER, local_project};
use blackbox::sdk::TempProject;

const NAME: &str = "engine-local";

const REASON: &str = "the Application's process ended: out of memory";

/// The project's code: the routes above.
const CODE: &str = r#"import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const url = new URL(request.url);
    switch (url.pathname) {
      case "/oom":
        return Response.json({ length: new Array(2 ** 27).fill(0).length });
      case "/slow":
        await sleep(Number(url.searchParams.get("ms") ?? "0"));
        return new Response("slow");
      default:
        return Response.json({ user: ctx.user().id });
    }
  },
});
"#;

fn project(local: &Local) -> TempProject {
    let project = local_project(&local.machine, NAME, &[]);
    project.write("src/index.ts", CODE);
    project
}

/// The engine processes of `program` once there is one, at most 5 seconds.
fn engines_found(program: u32, what: &str) -> Engines {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let found = note_engines(program);
        if !found.pids().is_empty() {
            return found;
        }
        assert!(
            Instant::now() < until,
            "expected {what} to have an engine process (a descendant of process {program} running the same executable); it has none"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Ends the engine processes it holds when dropped.
struct EndOnDrop(Engines);

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        self.0.end();
    }
}

fn dev_request(dev: &Dev<'_>, path: &str) -> blackbox::Response {
    let mut browser = dev.browser();
    browser.choose(OUTSIDER);
    browser.get(path)
}

// ---- vibe dev ------------------------------------------------------------

/// Red now: the project's code runs in `vibe dev` itself, which has no
/// engine process.
#[test]
fn vibe_dev_runs_the_projects_code_in_an_engine_process_and_ending_it_ends_the_process() {
    let local = Local::new();
    let project = project(&local);
    let dev = Dev::start(&local, &project.dir, NAME);
    let program = dev.pid();
    let served = dev_request(&dev, "/");
    assert_eq!(served.status, 200, "{}", served.describe());
    let engines = EndOnDrop(engines_found(program, "`vibe dev`"));
    assert_eq!(
        engines.0.pids().len(),
        1,
        "expected one engine process for the one Application"
    );

    let run = dev.stop("INT");
    run.expect_code(0);
    assert!(
        engines.0.gone_within(Duration::from_secs(5)),
        "expected `vibe dev`'s engine process to be gone within 5 seconds of it ending"
    );
}

/// Red now: as above (no engine process, which is asserted before `/oom`).
#[test]
fn vibe_dev_answers_a_request_that_ends_the_process_with_the_fixed_500_and_serves_the_next() {
    let local = Local::new();
    let project = project(&local);
    let dev = Dev::start(&local, &project.dir, NAME);
    let program = dev.pid();
    assert_eq!(dev_request(&dev, "/").status, 200);
    let engines = EndOnDrop(engines_found(program, "`vibe dev`"));
    let process = engines.0.pids()[0];

    // The request that ends the process; `vibe request` is answered by the
    // running `vibe dev` ("the same output"), so it shows the reason.
    let run = local.request(&project.dir, "/oom", OUTSIDER, &[]);
    let body = run.ok_json();
    assert_eq!(body["status"].as_u64(), Some(500), "{}", run.describe());
    let uncaught = body["uncaught"].to_string();
    assert!(
        uncaught.contains(REASON),
        "expected `uncaught` to say {REASON:?}\n{}",
        run.describe()
    );
    assert!(
        dev.lines()
            .iter()
            .any(|l| l["event"] == "request" && l["path"] == "/oom" && l["status"] == 500),
        "expected a `request` line with status 500 for /oom\n{}",
        dev.stdout()
    );

    // `vibe dev` is the same process and serves the next request (after any
    // `503` with `retry-after`, at most 40 seconds).
    let until = Instant::now() + Duration::from_secs(40);
    let next = loop {
        let r = dev_request(&dev, "/");
        if r.status != 503 {
            break r;
        }
        assert!(
            Instant::now() < until,
            "expected `vibe dev` to serve again within 40 seconds"
        );
        let seconds = r
            .header("retry-after")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1);
        let wait_until = Instant::now() + Duration::from_secs(seconds.max(1));
        while Instant::now() < wait_until {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    assert_eq!(
        next.status,
        200,
        "expected the next request to be served, got\n{}",
        next.describe()
    );
    assert!(
        alive(program),
        "expected `vibe dev` to be the same process, still there"
    );
    let now = engines_of(program);
    assert!(
        !now.is_empty() && !now.contains(&process),
        "expected another engine process than {process}, found {now:?}"
    );

    let ended = dev.stop("INT");
    ended.expect_code(0);
    drop(engines);
    let left = engines_of(program);
    assert!(
        left.iter().all(|p| !alive(*p)),
        "expected no engine process left, found {left:?}"
    );
}

// ---- vibe request --------------------------------------------------------

/// Red now: the code runs in `vibe request` itself.
///
/// A request that waits 4 seconds lets the test look while it runs.
#[test]
fn vibe_request_has_an_engine_process_while_it_runs_and_none_when_it_has_ended() {
    let local = Local::new();
    let project = project(&local);
    let running = local.spawn_request(&project.dir, "/slow?ms=4000", OUTSIDER, &[]);
    let engines = EndOnDrop(engines_found(running.pid(), "`vibe request`"));
    let run = running.wait(Duration::from_secs(120));
    run.expect_code(0);
    assert!(
        engines.0.gone_within(Duration::from_secs(5)),
        "expected no engine process of `vibe request` within 5 seconds of its end"
    );
}

/// Red now: as above (the assertion about the process comes first, in the
/// request that waits).
#[test]
fn vibe_request_of_code_that_ends_the_process_prints_a_500_with_the_reason_and_exits_0() {
    let local = Local::new();
    let project = project(&local);
    // First, that it has an engine process at all.
    let waiting = local.spawn_request(&project.dir, "/slow?ms=4000", OUTSIDER, &[]);
    let _engines = EndOnDrop(engines_found(waiting.pid(), "`vibe request`"));
    waiting.wait(Duration::from_secs(120)).expect_code(0);

    let run = local.request(&project.dir, "/oom", OUTSIDER, &[]);
    let body = run.ok_json();
    assert_eq!(
        body["status"].as_u64(),
        Some(500),
        "expected the fixed 500 as a result\n{}",
        run.describe()
    );
    assert!(
        body["uncaught"].to_string().contains(REASON),
        "expected `uncaught` to say {REASON:?}\n{}",
        run.describe()
    );
}

/// Red now: as above.
#[test]
fn vibe_request_killed_outright_mid_request_leaves_no_engine_process() {
    let local = Local::new();
    let project = project(&local);
    let running = local.spawn_request(&project.dir, "/slow?ms=30000", OUTSIDER, &[]);
    let engines = EndOnDrop(engines_found(running.pid(), "`vibe request`"));
    running.signal("KILL");
    assert!(
        engines.0.gone_within(Duration::from_secs(5)),
        "expected `vibe request`'s engine process to end by itself within 5 seconds of the command being killed"
    );
    drop(running.wait(Duration::from_secs(30)));
    let _: &Path = &project.dir;
}
