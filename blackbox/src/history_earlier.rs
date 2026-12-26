//! What the test of an own database from before ticket #62 shares
//! (CONTRACT.md, "The Change history in the platform database: Where it is
//! kept": "An own database from before this ticket is brought to this form
//! when the program starts, before it serves").
//!
//! An own database "from before this ticket" is one made and written by
//! the program as it was when ticket #57 closed: commit [`EARLIER_COMMIT`]
//! on `main`. That program is got as a binary without reading its source:
//!
//! - [`earlier_binary`] checks the commit out in a git worktree of its own
//!   under `target/t62-earlier/src-<commit>` (with a link to this
//!   checkout's `.tools`, where `scripts/fetch-libclang.sh` puts libclang),
//!   builds `vm` there into `target/t62-earlier/target`, and keeps the
//!   binary as `target/t62-earlier/vm-<commit>`. When that file is there
//!   nothing is built. `rm -rf target/t62-earlier && git worktree prune`
//!   clears the cache.
//!
//! The harness starts every program with [`crate::program::vm_binary`],
//! which is fixed for the whole test process (`VIBE_BIN`, read once). So the
//! test runs itself again ([`with_both_programs`]): the outer process gets
//! both binaries, writes a small script that runs one or the other, and
//! starts its own test binary again for that one test with `VIBE_BIN` naming
//! the script. The inner process chooses, before each start, which program
//! the script runs ([`Programs::use_earlier`], [`Programs::use_current`]);
//! everything else (the harness's Postgres, [`crate::own_database::Own`],
//! the helpers of the other tests) is the harness as it is.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::own_database::{OwnDatabase, literal};
use crate::program::{manifest_dir, run_to_exit, vm_binary};

/// The commit of the program "from before this ticket": `main` when ticket
/// #57 closed, every gate green there.
pub const EARLIER_COMMIT: &str = "81f7016";

/// An earlier program: the commit it is built from and its package (and
/// binary) there.
#[derive(Clone, Copy, Debug)]
pub struct Earlier {
    pub commit: &'static str,
    pub package: &'static str,
}

/// The program from before ticket #62: [`EARLIER_COMMIT`], still called `vm`.
pub const BEFORE_T62: Earlier = Earlier {
    commit: EARLIER_COMMIT,
    package: "vm",
};

/// Form 4 with sharing and the stored capture baseline.
pub const FORM_FOUR: Earlier = Earlier {
    commit: "1bf23aeaedc55d85c916e02738ffc4cffb3e67c5",
    package: "vibe",
};

/// Form 5 can save incomplete capture as its baseline during a form 4 upgrade.
pub const FORM_FIVE: Earlier = Earlier {
    commit: "aa8b658efe76252afd3b24416aeba5b090525490",
    package: "vibe",
};

/// Form 6: an earlier program whose ready databases are brought to the
/// current form (form 10).
pub const FORM_SIX: Earlier = Earlier {
    commit: "cc772feae313a52f382f3899e0248a09df54e90e",
    package: "vibe",
};

/// Form 7: an earlier program whose ready databases are brought to the
/// current form (form 10). It has no strict partition audit.
pub const FORM_SEVEN: Earlier = Earlier {
    commit: "33423fbd6581b2a5a057f7d6365c1724c3336d71",
    package: "vibe",
};

/// Form 9: an earlier program whose ready databases are brought to the
/// current form (form 10). It has no key generations or retired-key history.
pub const FORM_NINE: Earlier = Earlier {
    commit: "eef9e91d612ac83c07ff26d7fe7b16fd0fb0d778",
    package: "vibe",
};

/// The own database form this program brings a ready database to.
pub const CURRENT_FORM: i32 = 10;

/// These fixtures each have one ready own database.
pub fn assert_form(db: &OwnDatabase, expected: i32) {
    let forms =
        crate::history::platform_sql(db).batch("SELECT form FROM own_databases WHERE ready");
    assert_eq!(forms, [vec![Some(expected.to_string())]]);
}

/// The environment variable that tells the inner run where the script
/// reads which program to run; set only in the inner run.
const SELECT_VAR: &str = "VIBE_BLACKBOX_T62_SELECT";

/// How long building the earlier program may take (a cold build compiles
/// the execution core).
const BUILD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// How long the inner run of a test may take.
const INNER_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// The columns a change has in both forms (CONTRACT.md, "Change history"),
/// compared between `vm.history` before and `change_history` after.
pub const CHANGE_COLUMNS: [&str; 13] = [
    "id",
    "at",
    "schema_name",
    "table_name",
    "kind",
    "key",
    "old",
    "new",
    "changed",
    "user_id",
    "actor",
    "request",
    "migration",
];

/// The checkout's root: the `blackbox` crate's parent.
fn workspace() -> PathBuf {
    let manifest = manifest_dir();
    manifest
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| panic!("the blackbox crate {} has no parent", manifest.display()))
}

/// `target/t62-earlier` of this checkout: the cache of the earlier program.
pub fn cache_dir() -> PathBuf {
    workspace().join("target").join("t62-earlier")
}

/// Runs `git` with these arguments in `dir`; its standard output, or the
/// failure.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.current_dir(dir).args(args);
    let finished = run_to_exit(command, Duration::from_secs(120))?;
    if finished.status.is_some_and(|s| s.success()) {
        Ok(finished.stdout.trim().to_owned())
    } else {
        Err(format!(
            "`git {}` in {} failed ({}): {}",
            args.join(" "),
            dir.display(),
            finished.status_text(),
            finished.stderr
        ))
    }
}

/// The `vm` binary at [`EARLIER_COMMIT`], built once and kept (see the
/// module's comment). Says on standard error how long a build took.
pub fn earlier_binary() -> PathBuf {
    binary_of(&BEFORE_T62)
}

/// The binary of this earlier program, built once and kept as
/// `target/t62-earlier/<package>-<commit>` (see the module's comment). Says
/// on standard error how long a build took.
pub fn binary_of(earlier: &Earlier) -> PathBuf {
    let Earlier { commit, package } = *earlier;
    let cache = cache_dir();
    let kept = cache.join(format!("{package}-{commit}"));
    if kept.is_file() {
        eprintln!(
            "the earlier program ({commit}): kept at {}, not built",
            kept.display()
        );
        return kept;
    }
    let started = Instant::now();
    // Different test executables can request the same cold checkout. Hold
    // the file lock only through the build and atomic publication.
    std::fs::create_dir_all(&cache).unwrap();
    let lock = std::fs::File::create(cache.join(format!("build-{commit}.lock"))).unwrap();
    let acquired = crate::wait::poll_until(
        BUILD_TIMEOUT,
        Duration::from_millis(250),
        || lock.try_lock(),
        |result| !matches!(result, Err(std::fs::TryLockError::WouldBlock)),
    );
    acquired.expect("lock the earlier checkout for a bounded build");
    if kept.is_file() {
        return kept;
    }
    build_earlier(&cache, &kept, earlier)
        .unwrap_or_else(|problem| panic!("cannot build the program at {commit}: {problem}"));
    eprintln!(
        "the earlier program ({commit}): built in {} s, kept at {}",
        started.elapsed().as_secs(),
        kept.display()
    );
    kept
}

fn build_earlier(cache: &Path, kept: &Path, earlier: &Earlier) -> Result<(), String> {
    let Earlier { commit, package } = *earlier;
    let root = workspace();
    std::fs::create_dir_all(cache).map_err(|e| format!("cannot make {}: {e}", cache.display()))?;
    let full = git(&root, &["rev-parse", &format!("{commit}^{{commit}}")])?;
    let tree = cache.join(format!("src-{commit}"));
    if tree.is_dir() {
        let head = git(&tree, &["rev-parse", "HEAD"])?;
        if head != full {
            return Err(format!(
                "{} is checked out at {head}, not {full}; remove it (`git worktree remove --force {}`)",
                tree.display(),
                tree.display()
            ));
        }
    } else {
        let tree_text = tree.to_string_lossy().into_owned();
        git(&root, &["worktree", "add", "--detach", &tree_text, &full])?;
    }
    // libclang for the statement parser's build, as scripts/fetch-libclang.sh
    // left it in this checkout (the worktree has no `.tools` of its own).
    let tools = root.join(".tools");
    let tree_tools = tree.join(".tools");
    if tools.is_dir() && std::fs::symlink_metadata(&tree_tools).is_err() {
        std::os::unix::fs::symlink(&tools, &tree_tools)
            .map_err(|e| format!("cannot link {}: {e}", tree_tools.display()))?;
    }
    let target = cache.join("target");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(&tree)
        .args([
            "build",
            "-p",
            package,
            "--bin",
            package,
            "--message-format=json-render-diagnostics",
        ])
        .env("CARGO_TARGET_DIR", &target)
        // What the worktree's own `.cargo/config.toml` gives, set here
        // because cargo gives the test process this checkout's values, and
        // `[env]` does not replace a variable that is already set.
        .env(
            "RUNTIME_SNAPSHOT_PATH",
            tree.join("target").join("runtime-snapshot.bin"),
        )
        .env("LIBRARY_PATH", tree_tools.join("libclang"))
        .env("CLANG_PATH", tree_tools.join("libclang").join("system-cc"));
    let finished = run_to_exit(command, BUILD_TIMEOUT)?;
    if !finished.status.is_some_and(|s| s.success()) {
        return Err(format!(
            "`cargo build -p {package} --bin {package}` in {} failed ({}):\n{}",
            tree.display(),
            finished.status_text(),
            finished.stderr
        ));
    }
    let built = finished
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == package)
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| format!("cargo built no `{package}` executable"))?;
    // Copied through a child, under a name of its own, and renamed into
    // place: never open for writing in this process, so never "Text file
    // busy" when it is started while other threads start children.
    crate::program::copy_program(&built, kept)
}

/// Whether the program the harness starts now is the earlier one (the
/// inner run of [`with_both_programs`] chose it). The earlier program knows
/// nothing of sharing: the harness does not ask it to share what it makes.
pub fn earlier_program_chosen() -> bool {
    std::env::var_os(SELECT_VAR)
        .and_then(|select| std::fs::read_to_string(select).ok())
        .is_some_and(|which| which.trim() == "earlier")
}

/// Whether this process is the inner run of [`with_both_programs`]: the
/// earlier program may have made what the harness looks at.
pub fn in_run_with_earlier_program() -> bool {
    std::env::var_os(SELECT_VAR).is_some()
}

/// The comment the earlier program, still called `vm`, gave an own
/// database (CONTRACT.md as it was at [`EARLIER_COMMIT`]). The program
/// under test gives `vibe application <name>`
/// ([`crate::own_database::comment_of`]).
pub fn earlier_comment_of(application: &str) -> String {
    format!("vm application {application}")
}

/// The inner run's choice of program.
pub struct Programs {
    select: PathBuf,
}

impl Programs {
    fn choose(&self, which: &str) {
        std::fs::write(&self.select, which)
            .unwrap_or_else(|e| panic!("cannot write {}: {e}", self.select.display()));
    }

    /// The programs started from now on are the one at [`EARLIER_COMMIT`].
    pub fn use_earlier(&self) {
        self.choose("earlier");
    }

    /// The programs started from now on are the one under test.
    pub fn use_current(&self) {
        self.choose("current");
    }

    /// Run a third program between the original installation and the
    /// current program. The outer test has already built this binary.
    pub fn use_intermediate(&self, program: &Earlier) {
        std::os::unix::fs::symlink(binary_of(program), self.select.with_extension("middle"))
            .unwrap();
        self.choose("middle");
    }
}

/// Quotes a path for the script; fails on a path the script cannot hold.
fn quoted(path: &Path) -> String {
    let text = path.to_string_lossy();
    assert!(
        !text.contains('\''),
        "the harness's own check: a path with a quote in it cannot go into the script: {text}"
    );
    format!("'{text}'")
}

/// Runs `body` with both programs at hand. In the outer run (the test as
/// cargo starts it) this gets both binaries, writes the script, runs this
/// test (`test`, its name as libtest knows it) again in a process of its
/// own with `VIBE_BIN` naming the script, and fails unless that run passed
/// it. In that inner run it calls `body`, which starts the program it
/// chose before each start; the earlier one first.
pub fn with_both_programs(test: &str, body: impl FnOnce(&Programs)) {
    with_programs(test, &BEFORE_T62, body);
}

/// As [`with_both_programs`], with this earlier program in place of the one
/// from before ticket #62.
pub fn with_programs(test: &str, earlier: &Earlier, body: impl FnOnce(&Programs)) {
    if let Some(select) = std::env::var_os(SELECT_VAR) {
        let programs = Programs {
            select: PathBuf::from(select),
        };
        programs.use_earlier();
        body(&programs);
        return;
    }
    let current = vm_binary().to_path_buf();
    let commit = earlier.commit;
    let earlier = binary_of(earlier);
    let dir = std::env::temp_dir().join(format!("vm-blackbox-t62-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot make {}: {e}", dir.display()));
    let select = dir.join("select");
    let script = dir.join("vibe");
    std::fs::write(&select, "earlier")
        .unwrap_or_else(|e| panic!("cannot write {}: {e}", select.display()));
    crate::program::write_program(
        &script,
        format!(
            // The earlier program is still called `vm` and reads
            // `VM_DATABASE_URL` (the only variable of its contract); the
            // harness sets `VIBE_DATABASE_URL`, so the script hands it on.
            "#!/bin/sh\n# Runs the selected program.\nwhich=$(cat {select})\nif [ \"$which\" = earlier ]; then\n  if [ -n \"${{VIBE_DATABASE_URL+set}}\" ]; then VM_DATABASE_URL=\"$VIBE_DATABASE_URL\"; export VM_DATABASE_URL; else unset VM_DATABASE_URL; fi\n  exec {earlier} \"$@\"\nfi\nif [ \"$which\" = middle ]; then exec {select}.middle \"$@\"; fi\nexec {current} \"$@\"\n",
            select = quoted(&select),
            earlier = quoted(&earlier),
            current = quoted(&current),
        )
        .as_bytes(),
    )
    .unwrap_or_else(|problem| panic!("cannot write {}: {problem}", script.display()));
    let me =
        std::env::current_exe().unwrap_or_else(|e| panic!("cannot find this test binary: {e}"));
    let mut command = Command::new(me);
    command
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env("VIBE_BIN", &script)
        .env(SELECT_VAR, &select);
    let finished = run_to_exit(command, INNER_TIMEOUT);
    drop(std::fs::remove_dir_all(&dir));
    let finished = finished.unwrap_or_else(|problem| panic!("cannot run {test} again: {problem}"));
    let passed = finished.status.is_some_and(|s| s.success())
        && finished.stdout.contains("test result: ok. 1 passed");
    assert!(
        passed,
        "{test}, run with the earlier program ({commit}, {}) and then the one under test ({}), failed ({}).\n--- its standard output ---\n{}\n--- its standard error ---\n{}",
        earlier.display(),
        current.display(),
        finished.status_text(),
        finished.stdout,
        finished.stderr
    );
}

/// Every row of `vm.history` in `db`, oldest first, as `to_jsonb` of the
/// row, read as the harness's superuser: the record the earlier form kept.
pub fn earlier_history(db: &OwnDatabase) -> Vec<Value> {
    json_rows(
        &db.superuser()
            .batch("SELECT to_jsonb(h)::text FROM vm.history h ORDER BY h.id"),
    )
}

/// The rows of `change_history` of `db`'s Application, oldest first, as
/// `to_jsonb` of the row, read now as the harness's superuser in the
/// platform database; the failure when they cannot be read.
pub fn change_history_now(db: &OwnDatabase) -> Result<Vec<Value>, String> {
    crate::history::platform_sql(db)
        .try_batch(&format!(
            "SELECT to_jsonb(h)::text FROM change_history h WHERE h.application = {} ORDER BY h.id",
            literal(&db.application)
        ))
        .map(|rows| json_rows(&rows))
}

fn json_rows(rows: &[Vec<Option<String>>]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let text = row.first().cloned().flatten().unwrap_or_default();
            serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("a row read as to_jsonb is not JSON ({e}): {text}"))
        })
        .collect()
}

/// A row's `id` as a number.
pub fn id_of(row: &Value) -> i64 {
    row["id"]
        .as_i64()
        .or_else(|| row["id"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or_else(|| panic!("expected a row with an integer `id`, got {row}"))
}

/// What is wrong with `after` (rows of `change_history`) as the record of
/// `before` (rows of `vm.history`): each earlier change must be there
/// exactly once, with the same `id` and the same [`CHANGE_COLUMNS`], the
/// Application's name, and `structure` null. Empty when nothing is.
pub fn differences(application: &str, before: &[Value], after: &[Value]) -> Vec<String> {
    let mut wrong = Vec::new();
    for earlier in before {
        let id = id_of(earlier);
        let found: Vec<&Value> = after.iter().filter(|r| id_of(r) == id).collect();
        let [row] = found.as_slice() else {
            wrong.push(format!(
                "the change with id {id} is in change_history {} times, not once: {earlier}",
                found.len()
            ));
            continue;
        };
        for column in CHANGE_COLUMNS {
            if earlier[column] != row[column] {
                wrong.push(format!(
                    "the change with id {id}: `{column}` was {} in vm.history, is {} in change_history",
                    earlier[column], row[column]
                ));
            }
        }
        if row["application"] != application {
            wrong.push(format!(
                "the change with id {id}: `application` is {}, not {application:?}",
                row["application"]
            ));
        }
        if !row["structure"].is_null() {
            wrong.push(format!(
                "the change with id {id}: `structure` is {}, not null",
                row["structure"]
            ));
        }
    }
    wrong
}

/// The ids that are in `rows` more than once.
pub fn duplicate_ids(rows: &[Value]) -> Vec<i64> {
    let mut ids: Vec<i64> = rows.iter().map(id_of).collect();
    ids.sort_unstable();
    let mut twice: Vec<i64> = ids
        .windows(2)
        .filter_map(|w| match w {
            [a, b] if a == b => Some(*a),
            _ => None,
        })
        .collect();
    twice.dedup();
    twice
}
