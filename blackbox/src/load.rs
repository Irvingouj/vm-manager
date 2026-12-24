//! The load of a Version's bundle (CONTRACT.md, "A Version is made only of a
//! bundle that loads"): a bundle that loads at the deploy and fails at load
//! in a request, for the tests of "a load that fails in a request".
//!
//! Its timing: the bundle loads until a moment [`FAILS_AFTER`] after it is
//! made, and throws at its top level (`fixtures/throws-at-load.js`) at every
//! load from then on. The Version must be sent within that time (a deploy
//! of a small bundle takes well under it on the machines the tests run on),
//! and the test waits past the moment with [`LoadsThenFails::wait_past`]
//! before its first request.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::http::Response;
use crate::vm::{Vm, fixture_bundle};
use crate::wait;

/// The members of the error of a refused load, besides `reason`,
/// `message` and `printed` (in every refusal), for each `reason`
/// (CONTRACT.md, "A Version is made only of a bundle that loads: The
/// refusal").
pub fn members_of(reason: &str) -> &'static [&'static str] {
    match reason {
        "load-syntax-error" | "load-threw" => &["column", "error", "line"],
        "load-not-defined" => &["column", "error", "line", "name"],
        "load-not-finished" => &["limit"],
        "load-no-handler" => &[],
        other => panic!("the harness's own check: {other:?} is no reason of a refused load"),
    }
}

/// Fails unless `response` is the `422` refusal of a load with `reason`
/// and exactly its members; returns its `error`.
pub fn assert_refused(response: &Response, reason: &str) -> Value {
    crate::api::assert_api_error(response, 422, reason);
    let error = response.json()["error"].clone();
    let mut want: Vec<&str> = ["message", "printed", "reason"].to_vec();
    want.extend(members_of(reason));
    want.sort_unstable();
    let mut got: Vec<String> = error
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    got.sort();
    assert_eq!(
        got, want,
        "expected exactly the members of `{reason}` in the error, got {error}"
    );
    assert!(error["printed"].is_array(), "`printed` is a list: {error}");
    error
}

/// How long after it is made the bundle starts to throw at load.
pub const FAILS_AFTER: Duration = Duration::from_secs(5);

/// A bundle that loads until a moment and throws at load from then on.
pub struct LoadsThenFails {
    fails_from: SystemTime,
}

impl LoadsThenFails {
    /// One that throws at load from [`FAILS_AFTER`] from now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            fails_from: SystemTime::now() + FAILS_AFTER,
        }
    }

    /// The bundle: `fixtures/throws-at-load.js` with the moment written
    /// before it (the bundle's lines are one further down than the file's).
    pub fn bundle(&self) -> String {
        self.bundle_of("throws-at-load.js")
    }

    /// As [`LoadsThenFails::bundle`], of another fixture that reads
    /// `LOAD_FAILS_FROM_MS` the same way (`throws-long-at-load.js`).
    pub fn bundle_of(&self, fixture: &str) -> String {
        let millis = self
            .fails_from
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default();
        format!(
            "const LOAD_FAILS_FROM_MS = {millis};\n{}",
            fixture_bundle(fixture)
        )
    }

    /// Installs it in `vm` as the fixture Application `name` (which must
    /// be taken: it loads at the deploy), then waits past the moment.
    pub fn install(&self, vm: &Vm, name: &str) {
        self.install_of(vm, name, "throws-at-load.js");
    }

    /// As [`LoadsThenFails::install`], of [`LoadsThenFails::bundle_of`]
    /// `fixture`.
    pub fn install_of(&self, vm: &Vm, name: &str, fixture: &str) {
        vm.install(name, &self.bundle_of(fixture));
        assert!(
            SystemTime::now() < self.fails_from,
            "the harness's own timing: the Version was sent after the moment its bundle starts to throw"
        );
        self.wait_past();
    }

    /// Waits until the moment has passed (and a little more: the program's
    /// clock and the test's are one machine's).
    pub fn wait_past(&self) {
        let past = self.fails_from + Duration::from_millis(200);
        wait::until(
            "the moment the bundle starts to throw at load",
            FAILS_AFTER + Duration::from_secs(1),
            Duration::from_millis(100),
            || (SystemTime::now() >= past).then_some(()),
        );
    }
}

impl Default for LoadsThenFails {
    fn default() -> Self {
        Self::new()
    }
}

/// The members of a `load` problem of `vibe check` (and of the tool's
/// refusal of a load) for each `reason`: `check`, `reason`, `message`,
/// `file`, `line`, `column` and `printed` always, and the refusal's own
/// members, its `line` and `column` kept as `bundle_line` and
/// `bundle_column` (CONTRACT.md, "A Version is made only of a bundle that
/// loads: `vibe check`"). Sorted.
pub fn problem_members_of(reason: &str) -> Vec<&'static str> {
    let mut members = vec![
        "check", "column", "file", "line", "message", "printed", "reason",
    ];
    match reason {
        "load-syntax-error" | "load-threw" => {
            members.extend(["bundle_column", "bundle_line", "error"]);
        }
        "load-not-defined" => members.extend(["bundle_column", "bundle_line", "error", "name"]),
        "load-not-finished" => members.push("limit"),
        "load-no-handler" => {}
        other => panic!("the harness's own check: {other:?} is no reason of a refused load"),
    }
    members.sort_unstable();
    members
}

/// Fails unless `problem` has exactly the members of a `load` problem of
/// `reason`, with `check` `load`.
pub fn assert_problem_members(problem: &Value, reason: &str) {
    let mut got: Vec<String> = problem
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    got.sort();
    assert_eq!(
        got,
        problem_members_of(reason),
        "expected exactly the members of a `load` problem `{reason}`, got {problem}"
    );
    assert_eq!(problem["check"], "load", "{problem}");
    assert_eq!(problem["reason"], reason, "{problem}");
    assert!(problem["printed"].is_array(), "{problem}");
}

/// The head of a project's `src/index.ts` (the checked project's): the
/// SDK and the Manifest imported.
pub const INDEX_HEAD: &str =
    "import { defineApp } from \"@vm/sdk\";\nimport manifest from \"../manifest.ts\";\n";

/// The tail of a project's `src/index.ts`: a handler registered.
pub const INDEX_TAIL: &str = "\nexport default defineApp(manifest, {\n  async fetch() {\n    return new Response(\"loaded\");\n  },\n});\n";

/// `src/index.ts` with `top` at its top level between [`INDEX_HEAD`] and
/// [`INDEX_TAIL`]; `top` starts at line 3.
pub fn index_with_top_level(top: &str) -> String {
    format!("{INDEX_HEAD}{top}{INDEX_TAIL}")
}

/// `src/lib/boom.ts`: a function whose throw is at line 4, column 9.
pub const BOOM_TS: &str = "// A function that throws, for the tests of the load.\n\nexport function boom(): void {\n  throw new Error(\"BOOM-IN-LIB-5e1\");\n}\n";

/// `src/index.ts` that prints a line, then calls [`BOOM_TS`]'s `boom` at
/// its top level.
pub fn index_calling_boom() -> String {
    format!(
        "{INDEX_HEAD}import {{ boom }} from \"./lib/boom.ts\";\n\nconsole.log(\"BEFORE-BOOM\");\nboom();\n{INDEX_TAIL}"
    )
}

/// The position `:<line>:<column>` right after a `<anonymous>`, and nothing
/// after it but the frame's `)`; `None` when it is not exactly that.
fn position_after(rest: &str) -> Option<(usize, usize)> {
    let rest = rest.strip_prefix(':')?;
    let (line, rest) = rest.split_once(':')?;
    let column = rest.strip_suffix(')').unwrap_or(rest);
    let digits = |t: &str| {
        (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
            .then(|| t.parse().ok())
            .flatten()
    };
    Some((digits(line)?, digits(column)?))
}

/// Fails unless every frame of `stack` (a line `at ...`) that names
/// `<anonymous>` says exactly `<anonymous>:<line>:<column>` in `bundle` (its
/// line one of the bundle's, its column within that line), and the frame of
/// the error's making is there at `line`:`column`. A frame of the platform's
/// own code around the bundle names no position and says `platform code`
/// (`at start (platform code)`; CONTRACT.md, "A Version is made only of a
/// bundle that loads: The refusal"), so no frame names `<anonymous>`
/// outside the bundle or with no position; whether the stack has such a
/// frame is not required here.
pub fn assert_frames_in_bundle(stack: &str, bundle: &str, line: usize, column: usize) {
    let lines: Vec<usize> = bundle.lines().map(|l| l.chars().count()).collect();
    let mut positions = Vec::new();
    for frame in stack
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("at "))
    {
        for rest in frame.split("<anonymous>").skip(1) {
            let Some((l, c)) = position_after(rest) else {
                panic!(
                    "the frame {frame:?} names `<anonymous>` with no position (the platform's own code is `platform code`): {stack}"
                );
            };
            let width = l.checked_sub(1).and_then(|i| lines.get(i)).copied();
            assert!(
                width.is_some_and(|w| (1..=w.max(1)).contains(&c)),
                "the frame {frame:?} is not in the bundle ({} lines; line {l}'s length {width:?}): {stack}",
                lines.len()
            );
            positions.push((l, c));
        }
    }
    assert!(
        positions.contains(&(line, column)),
        "the frame of the throw at <anonymous>:{line}:{column}: {stack}"
    );
}

/// The frames of `stack` in the function `start`, the platform's wrapper
/// around the bundle (`at start (...)`).
pub fn wrapper_frames(stack: &str) -> Vec<&str> {
    stack
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("at start ") || *l == "at start")
        .collect()
}
