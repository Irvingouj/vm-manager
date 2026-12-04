//! The local run makes a local Version only of a bundle that loads
//! (CONTRACT.md, "A Version is made only of a bundle that loads: The local
//! run"): `vibe request` on a project that does not load ends with exit
//! code `1` and the reason, no request made; `vibe dev` answers the request
//! that found it with the local run's own `500` page (the reason, the
//! message, the error, `file:line:column`), prints `rebuild-failed`, and
//! serves again once the file is corrected. Beside `local_request.rs` and
//! `local_dev_rebuild.rs`.
//!
//! Red now: the bundle is taken and the throw is the request's (the fixed
//! `500` of a request, not a refusal of the load).

use std::fs;
use std::time::Duration;

use blackbox::dev::{Dev, html_unescaped};
use blackbox::load::BOOM_TS;
use blackbox::local::{Local, OUTSIDER, local_project};
use blackbox::sdk::TempProject;

const NAME: &str = "loading-board";

/// Makes the project's `src/index.ts` call `boom()` of `src/lib/boom.ts`
/// at its top level; returns the good `src/index.ts`.
fn break_the_load(project: &TempProject) -> String {
    let good = fs::read_to_string(project.path("src/index.ts")).unwrap();
    project.write("src/lib/boom.ts", BOOM_TS);
    project.write(
        "src/index.ts",
        &format!("import {{ boom }} from \"./lib/boom.ts\";\nboom();\n{good}"),
    );
    good
}

#[test]
fn vm_request_on_a_project_that_does_not_load_ends_1_with_the_reason_and_makes_no_request() {
    let local = Local::new();
    let project = local_project(&local.machine, NAME, &[]);
    break_the_load(&project);
    let run = local.request(&project.dir, "/", OUTSIDER, &["--timeout", "60"]);
    run.json_error(1, "load-threw");
    let body = run.json();
    let keys: Vec<&String> = body
        .as_object()
        .map(|o| o.keys().collect())
        .unwrap_or_default();
    assert_eq!(keys, ["error"], "no request made: {body}");
    let error = &body["error"];
    assert!(
        error["file"]
            .as_str()
            .is_some_and(|f| f.ends_with("src/lib/boom.ts")),
        "{error}"
    );
    assert_eq!(error["line"], 4, "{error}");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|e| e.contains("BOOM-IN-LIB-5e1")),
        "{error}"
    );
}

#[test]
fn vm_dev_answers_its_own_500_page_with_the_reason_and_the_place_until_corrected() {
    let local = Local::new();
    let project = local_project(&local.machine, NAME, &[]);
    let dev = Dev::start(&local, &project.dir, NAME);
    let mut browser = dev.browser();
    browser.choose(OUTSIDER);
    assert_eq!(browser.get("/").status, 200);
    let good = break_the_load(&project);
    let failed = browser.get("/");
    assert_eq!(failed.status, 500, "{}", failed.describe());
    assert!(
        failed
            .header("content-type")
            .is_some_and(|t| t.starts_with("text/html")),
        "the local run's own page\n{}",
        failed.describe()
    );
    let plain = html_unescaped(&failed.text());
    for wanted in ["load-threw", "BOOM-IN-LIB-5e1", "src/lib/boom.ts:4"] {
        assert!(plain.contains(wanted), "{wanted:?} on the page\n{plain}");
    }
    let run = local.request(&project.dir, "/", OUTSIDER, &["--timeout", "60"]);
    let message = run.json_error(1, "load-threw");
    assert!(
        plain.contains(&message),
        "the message of `vibe request`, {message:?}\n{plain}"
    );
    let line = dev.wait_for_line("a `rebuild-failed` line", Duration::from_secs(10), |l| {
        l["event"] == "rebuild-failed"
    });
    assert_eq!(line["error"]["reason"], "load-threw", "{line}");
    assert_eq!(browser.get("/").status, 500, "no earlier Version served");
    project.write("src/index.ts", &good);
    let fixed = browser.get("/");
    assert_eq!(fixed.status, 200, "{}", fixed.describe());
    dev.stop("INT").expect_code(0);
}
