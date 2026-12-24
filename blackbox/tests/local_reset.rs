//! `vibe local reset`: the local databases started over (CONTRACT.md, "The
//! local loop, kept running: the browser, test rows and reset": "Starting
//! over"; ticket "Local loop in the browser, with test rows, reset and
//! working offline": reset empties the local own database and applies the
//! migrations again).
//!
//! A project declaring `devops` (pulled), whose own database has `notes`,
//! with a file of test rows for each.

use std::io::Write;
use std::path::Path;
use std::thread;
use std::time::Duration;

use blackbox::body::{BodyEnd, Framing, Raw};
use blackbox::dev::Dev;
use blackbox::generate::{Generated, generate};
use blackbox::local::{
    APP, BUILDER, Board, DEVOPS, Local, Mirror, OUTSIDER, Serving, handler, local_postgres_bin,
    local_project,
};
use blackbox::project::{NOTES_SCHEMA_TS, Tree, stand_ins};
use blackbox::storage::mkfifo;
use blackbox::wait;
use serde_json::{Value, json};

const DEVOPS_ROWS: &str = "test-rows/devops.sql";
const OWN_ROWS: &str = "test-rows/own-database.sql";

/// The fields of what `vibe local reset --json` prints, sorted.
const RESET_KEYS: [&str; 9] = [
    "application",
    "migrations_applied",
    "notes",
    "reset",
    "standins",
    "storages",
    "test_rows",
    "version",
    "warnings",
];

/// Makes the project of `board` one whose own database has `notes`, with a
/// file of test rows for `devops` and one for the own database.
fn with_notes_and_rows(board: &Board) {
    board.project.write("src/db/schema.ts", NOTES_SCHEMA_TS);
    board.project.write("src/index.ts", &handler(true, true));
    Generated::made(
        &generate(&board.local.machine, board.dir(), &["--name", "add_notes"]),
        board.dir(),
    );
    board.project.write(
        DEVOPS_ROWS,
        "INSERT INTO incidents (id, title, open, severity, reported_at) VALUES\n  (1, 'Printer on fire', true, 2, '2026-11-01 09:00:00+00');\n",
    );
    board.project.write(
        OWN_ROWS,
        "INSERT INTO notes (body) VALUES ('from the file');\n",
    );
}

/// The project's files and folders, without `.vibe/` and `node_modules/`
/// (neither the folders' contents nor their own times): what a reset must
/// leave as it was.
fn project_files(dir: &Path) -> Tree {
    let mut tree = Tree::of_skipping(dir, &[".vibe", "node_modules"]);
    tree.0.remove(".vibe");
    tree.0.remove("node_modules");
    tree
}

/// What `vibe local reset --json` printed, which must end with `0` and have
/// exactly the contract's fields.
fn reset_ok(local: &Local, dir: &Path, extra: &[&str]) -> Value {
    let run = local.reset(dir, extra);
    let body = run.ok_json();
    let mut keys: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, RESET_KEYS, "{}", run.describe());
    assert_eq!(body["reset"], json!(true), "{}", run.describe());
    body
}

fn note_bodies(value: &Value) -> Vec<String> {
    value["notes"]
        .as_array()
        .unwrap_or_else(|| panic!("expected notes, got {value}"))
        .iter()
        .map(|n| n["body"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn reset_starts_the_local_databases_over_and_leaves_the_project_and_postgres_alone() {
    let mirror = Mirror::start(Serving::Archive);
    let board = Board::on(
        Local::new().without_bin().with_mirror(&mirror.base_url()),
        APP,
        "write",
        "write",
        "",
    );
    with_notes_and_rows(&board);
    let first = board.request_ok("/notes", BUILDER, &["--data", "written by a run"]);
    assert_eq!(first.status(), 200, "{}", first.describe());
    board.request_ok(
        "/add-incident",
        BUILDER,
        &["--data", "written into the stand-in"],
    );
    // A second local Version.
    let index = board.project.path("src/index.ts");
    let code = std::fs::read_to_string(&index).unwrap();
    let changed = code.replace(
        "return new Response(\"slow\");",
        "return new Response(\"slow, a second Version\");",
    );
    assert_ne!(code, changed, "the harness's own check");
    std::fs::write(&index, changed).unwrap();
    assert_eq!(board.request_ok("/notes", BUILDER, &[]).version(), 2);
    let downloads = mirror.requests().len();
    assert!(
        downloads >= 1,
        "the harness's own check: Postgres was downloaded"
    );
    let postgres_before = Tree::of(&board.local.postgres_folder());
    let project_before = project_files(board.dir());

    let body = reset_ok(&board.local, board.dir(), &[]);
    assert_eq!(body["application"], json!(APP));
    assert_eq!(
        body["version"],
        json!(1),
        "expected the Version numbered from 1"
    );
    assert_eq!(body["migrations_applied"], json!(["0000_add_notes"]));
    assert_eq!(
        body["standins"],
        json!([{ "resource": DEVOPS, "made": true }])
    );
    assert_eq!(
        body["test_rows"],
        json!([
            { "file": DEVOPS_ROWS, "rows": 1 },
            { "file": OWN_ROWS, "rows": 1 }
        ])
    );

    assert_eq!(
        mirror.requests().len(),
        downloads,
        "expected nothing downloaded again"
    );
    assert_eq!(
        postgres_before.differences(&Tree::of(&board.local.postgres_folder())),
        Vec::<String>::new(),
        "expected the programs of Postgres in the user's own folder untouched"
    );
    assert_eq!(
        project_before.differences(&project_files(board.dir())),
        Vec::<String>::new(),
        "expected vibe.dev.json, the test rows and every other file of the project untouched"
    );

    // The local records of the earlier runs are gone.
    let entries = board.local.operation_log(board.dir(), &[]).ok_json()["entries"].clone();
    assert_eq!(entries, json!([]), "expected the local Operation log empty");
    let changes = board.local.change_history(board.dir(), &[]).ok_json()["changes"].clone();
    assert!(
        changes
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["user_id"] == "test-rows"),
        "expected only the test rows' changes in the local Change history, got {changes:#}"
    );

    let notes = board.request_ok("/notes", BUILDER, &[]);
    assert_eq!(
        note_bodies(&notes.json()),
        ["from the file"],
        "expected the own database empty but for its test rows\n{}",
        notes.describe()
    );
    assert_eq!(notes.version(), 1, "expected Version 1 again");
    assert_eq!(notes.migrations_applied(), Vec::<String>::new());
    let incidents = board.request_ok("/incidents", BUILDER, &[]);
    assert_eq!(
        incidents.json()["incidents"],
        json!([{ "id": 1, "title": "Printer on fire" }]),
        "expected the stand-in made again with its test rows, and what the Application wrote gone"
    );
    let left = board.local.processes_after(Duration::from_secs(5));
    assert!(
        left.is_empty(),
        "expected nothing left running, found {left:#?}"
    );
}

#[test]
fn in_words_reset_says_what_it_did() {
    let board = Board::start("read", "read");
    with_notes_and_rows(&board);
    board.request_ok("/notes", BUILDER, &[]);
    board.local.watch(board.dir());
    let words = board
        .local
        .run(
            &["local", "reset", "--project", board.dir().to_str().unwrap()],
            &[],
        )
        .ok_text();
    for said in ["0000_add_notes", DEVOPS_ROWS, OWN_ROWS, DEVOPS] {
        assert!(
            words.contains(said),
            "expected the words to name {said}, got\n{words}"
        );
    }
}

#[test]
fn reset_in_a_project_that_never_ran_does_a_first_run_from_nothing() {
    let local = Local::new();
    let project = local_project(&local.machine, "fresh-board", &[]);
    project.write("src/db/schema.ts", NOTES_SCHEMA_TS);
    project.write("src/index.ts", &handler(false, true));
    Generated::made(
        &generate(&local.machine, &project.dir, &["--name", "add_notes"]),
        &project.dir,
    );
    assert!(!project.dir.join(".vibe/local").exists());
    let body = reset_ok(&local, &project.dir, &[]);
    assert_eq!(body["application"], json!("fresh-board"));
    assert_eq!(body["version"], json!(1));
    assert_eq!(body["migrations_applied"], json!(["0000_add_notes"]));
    assert_eq!(body["standins"], json!([]));
    assert_eq!(body["test_rows"], json!([]));
    let next = local.request_ok(&project.dir, "/notes", OUTSIDER, &[]);
    assert_eq!(next.version(), 1);
    assert_eq!(next.migrations_applied(), Vec::<String>::new());
    assert_eq!(next.json()["notes"], json!([]));
}

#[test]
fn a_reset_that_fails_fails_as_a_run_fails() {
    let local = Local::new();
    let project = local_project(&local.machine, "broken-board", &[]);
    std::fs::write(project.dir.join("vibe.dev.json"), "{ \"users\": 7 }\n").unwrap();
    local
        .reset(&project.dir, &[])
        .json_error(1, "test-users-file");
    let elsewhere = local.machine.root().join("not-a-project");
    std::fs::create_dir_all(&elsewhere).unwrap();
    local.reset(&elsewhere, &[]).json_error(1, "not-a-project");
}

/// A reset makes a new private Postgres. Hold its initdb until the test
/// has written the whole request. Pass version checks and startup through.
fn board_with_reset_barrier() -> Board {
    let local = Local::new();
    let root = local.machine.root();
    let real = local_postgres_bin();
    let initdb = format!(
        r#"for arg in "$@"; do
  case "$arg" in
    --pwfile=*)
      if test -p '{root}/hold-reset'; then
        touch '{root}/reset-started' || exit 1
        /bin/bash -c 'read -r -t 30 release' <>'{root}/hold-reset' || exit 1
      fi
      ;;
  esac
done
exec '{real}/initdb' "$@""#,
        root = root.display()
    );
    let bin = stand_ins(
        &root.join("bin"),
        &[
            ("postgres", &format!("exec '{real}/postgres' \"$@\"")),
            ("pg_ctl", &format!("exec '{real}/pg_ctl' \"$@\"")),
            ("initdb", &initdb),
        ],
    );
    let board = Board::on(
        local.with_bin(bin.to_str().unwrap()),
        APP,
        "read",
        "read",
        "",
    );
    with_notes_and_rows(&board);
    let code = handler(true, true).replace(
        r#"case "/slow":"#,
        r#"case "/slow":
        await ctx.user().ownDb().insert(notes).values({ body: "slow started" });"#,
    );
    board.project.write("src/index.ts", &code);
    board
}

#[test]
fn while_vm_dev_runs_the_reset_is_done_by_it_and_it_goes_on_serving_the_same_user() {
    let board = board_with_reset_barrier();
    let dev = Dev::start(&board.local, board.dir(), APP);
    let mut browser = dev.browser();
    browser.choose(BUILDER);
    let request = browser.build("POST", "/notes").body("before the reset");
    assert_eq!(browser.send(&request).status, 200);
    assert_eq!(
        note_bodies(&browser.get("/notes").json()),
        ["from the file", "before the reset"]
    );

    let root = board.local.machine.root();
    let hold = root.join("hold-reset");
    mkfifo(&hold);
    // Keep both ends open so neither side waits for the other to open it,
    // even if the request is sent before the stand-in reaches its read.
    let mut release = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&hold)
        .unwrap();
    let slow = browser.build("GET", "/slow?ms=6000");
    let limit = Duration::from_secs(120);
    let (slow, body, mut late) = thread::scope(|scope| {
        let slow = scope.spawn(|| slow.send());
        wait::until(
            "the slow handler to write its note",
            Duration::from_secs(30),
            Duration::from_millis(50),
            || {
                note_bodies(&browser.get("/notes").json())
                    .iter()
                    .any(|body| body == "slow started")
                    .then_some(())
            },
        );
        assert!(!slow.is_finished(), "expected /slow still under way");
        let reset = scope.spawn(|| reset_ok(&board.local, board.dir(), &["--timeout", "120"]));
        wait::until(
            "vibe dev to start the reset's initdb",
            limit,
            Duration::from_millis(50),
            || {
                assert!(!reset.is_finished(), "reset ended before the barrier");
                root.join("reset-started").exists().then_some(())
            },
        );
        let mut late = Raw::connect(dev.address());
        let cookie = format!("vm_test_user={}", browser.cookie("vm_test_user").unwrap());
        late.send_head(
            "GET",
            "/notes",
            &dev.host(),
            None,
            Framing::None,
            &[("Cookie", &cookie)],
        );
        writeln!(release, "continue").unwrap();
        (slow.join().unwrap(), reset.join().unwrap(), late)
    });
    assert_eq!(
        slow.status,
        200,
        "expected the request under way finished\n{}",
        slow.describe()
    );
    assert_eq!(slow.text(), "slow");
    assert_eq!(body["version"], json!(1));
    assert_eq!(body["migrations_applied"], json!(["0000_add_notes"]));
    let head = late.read_head(limit);
    assert_eq!(
        head.status, 200,
        "expected the request sent meanwhile answered after the reset\n{head:?}"
    );
    let mut bytes = Vec::new();
    assert_eq!(
        late.drain_body(limit, |chunk| bytes.extend_from_slice(chunk)),
        BodyEnd::Whole
    );
    assert_eq!(
        note_bodies(&serde_json::from_slice(&bytes).unwrap()),
        ["from the file"],
        "expected the request sent meanwhile to have waited for the reset"
    );
    // The same address, the same User.
    let after = browser.get("/me");
    assert_eq!(
        after.status,
        200,
        "expected the chosen test User still chosen\n{}",
        after.describe()
    );
    assert_eq!(after.json()["id"], json!(BUILDER));
    assert!(!dev.events("listening").is_empty());
    dev.stop("INT").expect_code(0);
}
