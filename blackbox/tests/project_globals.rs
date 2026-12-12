//! A project is type-checked against what the platform serves, not against
//! a browser (CONTRACT.md, "A project is type-checked against what the
//! platform serves: What `vibe check` says"): in a new project, code that
//! names what a browser has and the platform does not serve fails `vibe
//! check` with the compiler's own error; code that uses what is served
//! passes; a project made before, whose `tsconfig.json` still names `DOM`,
//! checks as it did, with one note.
//!
//! The template's `tsconfig.json` and `AGENTS.md` are in
//! `project_template.rs`; the deploy's refusal in `deploy_checks.rs`; the
//! declarations against the running program in `sdk_globals.rs`. That a
//! new project passes with no note at all is
//! `project_template.rs`'s `a_new_project_passes_the_check_untouched`.

use blackbox::http::keys_of;
use blackbox::project::{
    OLD_TSCONFIG, Report, Tree, check, check_in_words, holds_number, new_project_in_repository,
    sdk_before_the_declarations, signed_in, type_errors,
};
use serde_json::json;

const NAME: &str = "served-only";

/// What a browser has and the platform does not serve, each named by a
/// file of its own at its line 2.
const NOT_SERVED: [&str; 6] = [
    "WebSocket",
    "localStorage",
    "document",
    "window",
    "XMLHttpRequest",
    "indexedDB",
];

/// A module that uses every name the chapter says passes: `fetch`,
/// `Request`, `Response`, `Headers`, `ReadableStream`, `TransformStream`,
/// `crypto.subtle`, `crypto.randomUUID`, `URL`, `URLSearchParams`,
/// `TextEncoder`, `setTimeout`, `AbortController`, `structuredClone` and
/// `console`.
const SERVED_TS: &str = r#"// Uses what the platform serves.
export async function served(): Promise<string> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 1000);
  const request = new Request("https://example.test/a?b=c", {
    headers: new Headers({ accept: "text/plain" }),
    signal: controller.signal,
  });
  const answer: Response = await fetch(request);
  clearTimeout(timer);
  const url = new URL(request.url);
  const query = new URLSearchParams(url.search);
  const bytes = new TextEncoder().encode(query.toString());
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  const id: string = crypto.randomUUID();
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(bytes);
      controller.close();
    },
  });
  const piped = stream.pipeThrough(new TransformStream<Uint8Array, Uint8Array>());
  const copy = structuredClone({ id, size: digest.byteLength, status: answer.status });
  console.log(copy, piped.locked);
  return id;
}
"#;

/// The file that names `name`.
fn file_naming(name: &str) -> String {
    format!("src/browser-{}.ts", name.to_lowercase())
}

/// The module that names `name` at its line 2, as a value.
fn naming(name: &str) -> String {
    format!("// A name a browser has.\nexport const used: unknown = {name};\n")
}

#[test]
fn what_a_browser_has_and_the_platform_does_not_serve_fails_the_check_at_its_file_and_line() {
    // Red now: the template's `lib` has `DOM`, so all six names type-check
    // and the check passes.
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    for name in NOT_SERVED {
        project.write(&file_naming(name), &naming(name));
    }
    let report = Report::failed(&check(&machine, &project.dir));
    let types = report.of_check("types");
    let mut missing = Vec::new();
    for name in NOT_SERVED {
        let file = file_naming(name);
        let found = types
            .iter()
            .find(|p| p["file"].as_str().is_some_and(|f| f.ends_with(&file)));
        let Some(problem) = found else {
            missing.push(format!("{name}: no problem at {file}"));
            continue;
        };
        let message = problem["message"].as_str().unwrap_or_default();
        if problem["reason"] != "type-error"
            || problem["line"] != json!(2)
            || !message.contains(&format!("Cannot find name '{name}'"))
            || !message.contains(&file)
            || !holds_number(message, 2)
        {
            missing.push(format!(
                "{name}: expected `type-error` at {file} line 2 with the compiler's `Cannot find name '{name}'`, got {problem}"
            ));
        }
    }
    assert!(
        missing.is_empty(),
        "each name a browser has fails the check where it is named:\n{}\n{}",
        missing.join("\n"),
        report.run.describe()
    );
    assert_eq!(
        types.len(),
        NOT_SERVED.len(),
        "expected one problem a name, and no other\n{}",
        report.run.describe()
    );
    // In words, the same: exit code 1, each name on standard error.
    let words = check_in_words(&machine, &project.dir);
    let said = words.text_error(1);
    for name in NOT_SERVED {
        assert!(
            said.contains(&format!("Cannot find name '{name}'")),
            "expected the words to say the compiler's error for {name}\n{}",
            words.describe()
        );
    }
}

#[test]
fn what_the_platform_serves_passes_the_check() {
    // Passes now (the template's `DOM` declares them too); pins that the
    // declarations served keep each of the chapter's names.
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    project.write("src/served.ts", SERVED_TS);
    Report::clean(&check(&machine, &project.dir));
}

#[test]
fn a_project_made_before_still_checks_and_is_told_once_that_it_is_checked_as_a_browser() {
    // Red now: there is no note `browser-types`.
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    project.write("tsconfig.json", OLD_TSCONFIG);
    project.write("src/served.ts", SERVED_TS);
    let report = Report::passed(&check(&machine, &project.dir));
    assert!(
        report.warnings().is_empty(),
        "expected no warning\n{}",
        report.run.describe()
    );
    let notes = report.notes();
    assert_eq!(
        notes.len(),
        1,
        "expected one note, about the browser's types\n{}",
        report.run.describe()
    );
    let note = &notes[0];
    assert_browser_types(note, "in-sdk");
    let message = note["message"].as_str().unwrap_or_default().to_lowercase();
    assert!(
        message.contains("browser") && message.contains("tsconfig.json"),
        "expected the note to say that the project is checked against a browser and what to change in tsconfig.json, got {note}"
    );
    let words = check_in_words(&machine, &project.dir);
    let said = words.ok_text().to_lowercase();
    assert!(
        said.contains("browser") && said.contains("tsconfig.json") && said.contains("lib"),
        "expected the check in words to say the note: a browser's types, and the lines of tsconfig.json to change\n{}",
        words.describe()
    );
}

/// Fails unless `note` is the note `browser-types` of a note's shape with
/// its own member: exactly `{ declarations, file, message, reason }`, its
/// `declarations` this.
fn assert_browser_types(note: &serde_json::Value, declarations: &str) {
    assert_eq!(
        keys_of(note),
        ["declarations", "file", "message", "reason"],
        "expected the note's shape, {{ reason, message, file, declarations }}, got {note}"
    );
    assert_eq!(note["reason"], json!("browser-types"), "{note}");
    assert_eq!(note["file"], json!("tsconfig.json"), "{note}");
    assert_eq!(note["declarations"], json!(declarations), "{note}");
}

/// Fails unless the check's report has exactly one `type-error` in
/// each of these files, at line 2, its message holding each of the words
/// given for it; says every file that does not at once.
fn assert_each_refused(report: &Report, expected: &[(&str, Vec<String>)]) {
    let types = report.of_check("types");
    let mut wrong = Vec::new();
    for (file, words) in expected {
        let found: Vec<&serde_json::Value> = types
            .iter()
            .filter(|p| p["file"].as_str().is_some_and(|f| f.ends_with(file)))
            .collect();
        let [problem] = found.as_slice() else {
            wrong.push(format!("{file}: expected one problem, got {found:?}"));
            continue;
        };
        let message = problem["message"].as_str().unwrap_or_default();
        if problem["reason"] != "type-error"
            || problem["line"] != json!(2)
            || !words.iter().all(|w| message.contains(w.as_str()))
        {
            wrong.push(format!(
                "{file}: expected `type-error` at line 2 holding {words:?}, got {problem}"
            ));
        }
    }
    assert!(
        wrong.is_empty() && types.len() == expected.len(),
        "{}\n{}",
        wrong.join("\n"),
        report.run.describe()
    );
}

#[test]
fn a_member_the_program_lacks_is_an_error_of_the_check() {
    // Red now: the declarations give `console.table`, `crypto.subtle.deriveKey`
    // and `performance.mark`, which the running program lacks (CONTRACT.md,
    // "Members": left out of the declarations, so `Property '...' does not
    // exist on type '...'`, TS2339).
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    let calls = [
        ("src/table.ts", "table", "console.table([1]);"),
        (
            "src/derive.ts",
            "deriveKey",
            "void crypto.subtle.deriveKey({ name: \"PBKDF2\", salt: new Uint8Array(16), iterations: 1, hash: \"SHA-256\" }, key, { name: \"AES-GCM\", length: 256 }, false, [\"encrypt\"]);\ndeclare const key: CryptoKey;",
        ),
        ("src/mark.ts", "mark", "performance.mark(\"a\");"),
    ];
    for (file, _, call) in calls {
        project.write(
            file,
            &format!("// A member the platform does not serve.\n{call}\nexport {{}};\n"),
        );
    }
    let report = Report::failed(&check(&machine, &project.dir));
    let expected: Vec<(&str, Vec<String>)> = calls
        .iter()
        .map(|(file, member, _)| {
            (
                *file,
                vec![
                    "TS2339".to_owned(),
                    format!("Property '{member}' does not exist on type"),
                ],
            )
        })
        .collect();
    assert_each_refused(&report, &expected);
}

#[test]
fn the_members_that_stay_pass_the_check() {
    // Passes now; pins that leaving members out keeps `console.log`,
    // `crypto.subtle.digest`, `crypto.randomUUID` and `performance.now`.
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    project.write(
        "src/stays.ts",
        r#"// Members the platform serves.
export async function stays(): Promise<number> {
  console.log("a");
  const digest = await crypto.subtle.digest("SHA-256", new Uint8Array([1]));
  const id: string = crypto.randomUUID();
  return performance.now() + digest.byteLength + id.length;
}
"#,
    );
    Report::clean(&check(&machine, &project.dir));
}

#[test]
fn a_canvas_or_webgl_named_as_a_type_fails_the_check() {
    // Red now: the declarations bring in `OffscreenCanvas` and
    // `WebGL2RenderingContext` through unions over what is not served
    // (CONTRACT.md, "Members": "The declarations hold no interface of WebGL,
    // of a canvas, ...").
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    for (file, name) in [
        ("src/canvas.ts", "OffscreenCanvas"),
        ("src/webgl.ts", "WebGL2RenderingContext"),
    ] {
        project.write(
            file,
            &format!("// A type of what is not served.\nexport type Drawn = {name} | undefined;\n"),
        );
    }
    let report = Report::failed(&check(&machine, &project.dir));
    let expected: Vec<(&str, Vec<String>)> = ["OffscreenCanvas", "WebGL2RenderingContext"]
        .iter()
        .zip(["src/canvas.ts", "src/webgl.ts"])
        .map(|(name, file)| (file, vec![format!("Cannot find name '{name}'")]))
        .collect();
    assert_each_refused(&report, &expected);
}

#[test]
fn a_project_whose_sdk_is_from_before_the_declarations_gets_the_note_too() {
    // Red now: the note is not given to a project whose SDK has no
    // declarations, and has no `declarations` (CONTRACT.md, "It does not
    // depend on the project's SDK"). The project has an SDK of its own in
    // its `node_modules` (`project::sdk_before_the_declarations`), which no
    // other project sees.
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    project.write("tsconfig.json", OLD_TSCONFIG);
    sdk_before_the_declarations(&project.dir);
    let before = Tree::of(&project.dir);
    let report = Report::passed(&check(&machine, &project.dir));
    let notes = report.notes_for("browser-types");
    assert_eq!(notes.len(), 1, "{}", report.run.describe());
    assert_browser_types(&notes[0], "not-in-sdk");
    let message = notes[0]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("vibe sdk update")
            && message.contains(".vibe/packages/")
            && !message.contains("vibe new")
            && !message.contains("npm install"),
        "expected the note to give `vibe sdk update` in place of the manual steps, got {message:?}"
    );
    assert_eq!(
        before.differences(&Tree::of(&project.dir)),
        Vec::<String>::new(),
        "expected the check to change nothing in the project"
    );
}

/// Whether [`old_tsconfig_with`] keeps `target`.
#[derive(Clone, Copy)]
enum Target {
    Kept,
    None,
}

/// [`OLD_TSCONFIG`] with its `lib` line replaced by `lib` (none: taken
/// out), and its `target` line taken out with [`Target::None`].
fn old_tsconfig_with(lib: Option<&str>, target: Target) -> String {
    let lib_line = "    \"lib\": [\"ES2022\", \"DOM\", \"DOM.Iterable\"],\n";
    let target_line = "    \"target\": \"ES2022\",\n";
    assert!(OLD_TSCONFIG.contains(lib_line) && OLD_TSCONFIG.contains(target_line));
    let text = OLD_TSCONFIG.replacen(
        lib_line,
        &lib.map(|l| format!("    \"lib\": {l},\n"))
            .unwrap_or_default(),
        1,
    );
    match target {
        Target::Kept => text,
        Target::None => text.replacen(target_line, "", 1),
    }
}

/// The ways a browser's library comes into a project's type check, each
/// with what it writes into a new project.
fn browser_library_cases() -> Vec<(&'static str, Vec<(&'static str, String)>)> {
    vec![
        (
            "lib naming WebWorker",
            vec![(
                "tsconfig.json",
                old_tsconfig_with(Some("[\"ES2022\", \"WebWorker\"]"), Target::Kept),
            )],
        ),
        (
            "no lib and no target",
            vec![("tsconfig.json", old_tsconfig_with(None, Target::None))],
        ),
        (
            "no lib, target ES2022",
            vec![("tsconfig.json", old_tsconfig_with(None, Target::Kept))],
        ),
        (
            "extends a file that names DOM",
            vec![
                ("tsconfig.base.json", OLD_TSCONFIG.to_owned()),
                (
                    "tsconfig.json",
                    "{ \"extends\": \"./tsconfig.base.json\" }\n".to_owned(),
                ),
            ],
        ),
        (
            "a reference to the DOM library in a source file",
            vec![(
                "src/browser.ts",
                "/// <reference lib=\"dom\" />\nexport const here = 1;\n".to_owned(),
            )],
        ),
    ]
}

#[test]
fn the_note_is_given_whatever_brings_a_browsers_library_into_the_type_check() {
    // Red now for the `/// <reference lib="dom" />` case at least (the note
    // was read off `lib`); the others may be green already (CONTRACT.md,
    // "The note is given from what the type check itself loaded"). Five new
    // projects, one check each, every case said at once.
    let (_vm, machine) = signed_in();
    let mut missing = Vec::new();
    for (what, files) in browser_library_cases() {
        let project = new_project_in_repository(&machine, NAME);
        for (file, text) in &files {
            project.write(file, text);
        }
        let run = check(&machine, &project.dir);
        let notes: Vec<serde_json::Value> = run.json()["notes"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|n| n["reason"] == "browser-types")
            .collect();
        if !matches!(run.code, Some(0 | 1)) || notes.len() != 1 {
            missing.push(format!(
                "{what}: expected the note once\n{}",
                run.describe()
            ));
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

#[test]
fn a_project_with_no_lib_at_all_gets_no_note() {
    // Not run before this round. CONTRACT.md: a project with `noLib` loads
    // no library, a browser's neither, so it gets no note. The check may
    // fail on types; only the notes are asserted.
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    let config = OLD_TSCONFIG.replacen(
        "    \"lib\": [\"ES2022\", \"DOM\", \"DOM.Iterable\"],\n",
        "    \"lib\": [\"ES2022\", \"DOM\", \"DOM.Iterable\"],\n    \"noLib\": true,\n",
        1,
    );
    assert!(
        config.contains("\"noLib\": true"),
        "the harness's own check"
    );
    project.write("tsconfig.json", &config);
    project.write("src/served.ts", SERVED_TS);
    let run = check(&machine, &project.dir);
    let notes: Vec<serde_json::Value> = run.json()["notes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|n| n["reason"] == "browser-types")
        .collect();
    assert!(
        notes.is_empty(),
        "expected no note `browser-types` with `noLib`\n{}",
        run.describe()
    );
}

#[test]
fn a_project_checked_as_a_browser_with_a_type_error_gets_the_problem_and_the_note_once() {
    // Red now: the note has no `declarations` (CONTRACT.md: "It is given
    // whether the code type-checks or not, once").
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, NAME);
    project.write("tsconfig.json", OLD_TSCONFIG);
    project.write("src/wrong.ts", &type_errors(1));
    let report = Report::failed(&check(&machine, &project.dir));
    assert_eq!(
        report.problems_for("type-error").len(),
        1,
        "{}",
        report.run.describe()
    );
    let notes = report.notes_for("browser-types");
    assert_eq!(notes.len(), 1, "the note once\n{}", report.run.describe());
    assert_browser_types(&notes[0], "in-sdk");
}
