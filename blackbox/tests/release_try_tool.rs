//! `scripts/try-tool.sh --archive <file>`'s refusals (CONTRACT.md, "The
//! first release: The scripts that make it"): an archive that is not there,
//! one that holds no `vibe-<v>-<target>/vibe`, and one whose `vibe` does not
//! say the package's version are refused (an exit code other than 0, saying
//! why) before anything is started, and nothing of the script's own is left
//! behind.
//!
//! "Before anything is started" is held, from outside, to: the run ends
//! within [`REFUSAL_TIMEOUT`]; an `npm` of the test's own, first on the
//! path, is never called; the archive's `vibe` (a stand-in of the test's
//! that records how it is called) is asked for nothing but its version, so
//! no `vibe new` and no `vibe request`; and `HOME`, `XDG_CONFIG_HOME` and
//! `XDG_DATA_HOME`, folders of the test's own, stay empty (no download, no
//! credential). "Nothing left behind" is held to: the test's `TMPDIR` is
//! empty afterwards, the work folder recorded by this run's `mktemp` is
//! gone, and the archive's folder holds the archive alone.
//!
//! Readiness uses stand-ins and a simulated monotonic clock. The whole
//! run (a download of Postgres, `npm install` from the registry)
//! is not in the gate: the release workflow runs it on each system.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use blackbox::program::write_program;
use blackbox::release::{Folder, Ran, names_in, package_version, repository_root, run, script};

#[path = "release_try_tool/npm.rs"]
mod npm;

/// How long a refusal may take: nothing is downloaded or installed first.
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(30);

const TARGET: &str = "x86_64-unknown-linux-gnu";

/// The folders one run is given, all of the test's own.
struct Machine {
    folder: Folder,
}

impl Machine {
    fn new() -> Self {
        let machine = Self {
            folder: Folder::new("try"),
        };
        for dir in [
            "tmp", "home", "config", "data", "bin", "archives", "made", "calls",
        ] {
            fs::create_dir_all(machine.dir(dir)).unwrap();
        }
        // An npm that records that it was called, and fails.
        let calls = machine.dir("calls").join("npm");
        write_program(
            &machine.dir("bin").join("npm"),
            format!(
                "#!/bin/sh\necho \"npm $*\" >> '{}'\nexit 1\n",
                calls.display()
            )
            .as_bytes(),
        )
        .unwrap();
        machine
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// The script uses a short path outside TMPDIR. Observe its allocation
    /// without changing the path or inspecting other runs in shared /tmp.
    fn record_work(&self) {
        self.record_mktemp("work");
    }

    fn record_mktemp(&self, trace_name: &str) {
        write_program(
            &self.dir("bin/mktemp"),
            format!(
                r#"#!/bin/sh
set -eu
work=$(/usr/bin/mktemp "$@")
printf '%s\n' "$work" >> "$TRACE/{trace_name}"
printf '%s\n' "$work"
"#
            )
            .as_bytes(),
        )
        .unwrap();
    }

    /// A program standing for `vibe` that records each call's arguments
    /// and says `first_line` first.
    fn stand_in(&self, first_line: &str) -> PathBuf {
        let path = self.dir("made").join("vibe");
        let calls = self.dir("calls").join("vibe");
        write_program(
            &path,
            format!(
                "#!/bin/sh\necho \"vibe $*\" >> '{}'\nprintf '%s\\n' '{first_line}'\n",
                calls.display()
            )
            .as_bytes(),
        )
        .unwrap();
        path
    }

    /// Packs `files` (path inside the archive, file on this machine) by
    /// hand with the system's `tar` into `archives/<name>`.
    fn pack(&self, name: &str, files: &[(&str, &Path)]) -> PathBuf {
        let staging = self.dir("staging");
        for (inside, from) in files {
            let to = staging.join(inside);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(from, &to).unwrap();
        }
        let tops: BTreeSet<String> = files
            .iter()
            .map(|(inside, _)| inside.split('/').next().unwrap().to_owned())
            .collect();
        let archive = self.dir("archives").join(name);
        let mut command = Command::new("tar");
        command.arg("-czf").arg(&archive).arg("-C").arg(&staging);
        command.args(&tops);
        run(command, REFUSAL_TIMEOUT).expect_ok();
        fs::remove_dir_all(&staging).unwrap();
        archive
    }

    /// `scripts/try-tool.sh --archive <archive>` with this machine's
    /// folders, ended at [`REFUSAL_TIMEOUT`].
    fn try_tool(&self, archive: &Path) -> Ran {
        self.try_tool_with(archive, &[], REFUSAL_TIMEOUT, &[])
    }

    fn try_tool_with(
        &self,
        archive: &Path,
        extra_args: &[&str],
        timeout: Duration,
        env: &[(&str, String)],
    ) -> Ran {
        let path = script(&repository_root(), "try-tool.sh");
        let mut command = Command::new(&path);
        command
            .env_clear()
            .arg("--archive")
            .arg(archive)
            .args(extra_args)
            .current_dir(repository_root());
        let search = format!(
            "{}:{}",
            self.dir("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        command
            .env("PATH", search)
            .env("TRACE", self.dir("calls"))
            .env("TMPDIR", self.dir("tmp"))
            .env("HOME", self.dir("home"))
            .env("XDG_CONFIG_HOME", self.dir("config"))
            .env("XDG_DATA_HOME", self.dir("data"));
        for (key, value) in env {
            command.env(key, value);
        }
        let mut ran = run(command, timeout);
        let mut shown = format!("scripts/try-tool.sh --archive {}", archive.display());
        for arg in extra_args {
            shown.push(' ');
            shown.push_str(arg);
        }
        ran.command = shown;
        ran
    }

    fn calls(&self, program: &str) -> Vec<String> {
        fs::read_to_string(self.dir("calls").join(program))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn rehearsal_program(version: &str, body: &str) -> String {
    format!(
        r#"#!/bin/bash
VERSION={version}
advance() {{
    if [ ! -r "$TRACE/ms" ]; then
        echo 'fixture: missing ms file' >&2
        return 1
    fi
    read -r ms < "$TRACE/ms"
    awk -v ms="$ms" -v secs="$1" 'BEGIN {{printf "%.0f\n", ms + secs * 1000}}' > "$TRACE/ms"
}}
{body}
"#
    )
}

fn write_rehearsal_program(machine: &Machine, version: &str, tool: &str, body: &str) {
    write_program(
        &machine.dir("bin").join(tool),
        rehearsal_program(version, body).as_bytes(),
    )
    .unwrap();
}

const FAKE_PG_CTL: &str = r#"echo "$*" >> "$TRACE/pg"
if [[ $* == *start* ]]; then
    [[ $1 == -D && $2 == */pg ]] || exit 1
    mkdir -p "$2"
    touch "$2/postmaster.pid"
    dirname "$2" > "$TRACE/work"
fi"#;

const FAKE_CURL: &str = r#"for i in {1..100}; do [[ -f $TRACE/started ]] && break; /bin/sleep .01; done
[[ -f $TRACE/started ]] || exit 1
if [ ! -r "$TRACE/case" ] || [ ! -r "$TRACE/ms" ]; then
    echo 'curl fixture: missing case or ms file' >&2
    exit 1
fi
echo probe >> "$TRACE/events"
scenario=$(<"$TRACE/case")
case "$scenario" in
    ready) exit 0 ;;
    slow) [ "$(grep -c probe "$TRACE/events")" -lt 3 ] || exit 0 ;;
    exit) /bin/sleep .02; exit 1 ;;
esac
while (($#)) && [[ $1 != --max-time ]]; do shift; done
# With 2s probes and 1s delays, two .75s responses leave .5s for the last delay.
if [[ $scenario == delay && $(<"$TRACE/ms") -lt 2000 ]]; then advance .75
elif [[ $(<"$TRACE/ms") == 0 ]]; then advance .375
else advance "${2:-999}"; fi
exit 28"#;

fn write_rehearsal_tools(machine: &Machine, version: &str, case: &str) {
    fs::write(machine.dir("calls/ms"), "0\n").unwrap();
    fs::write(machine.dir("calls/case"), case).unwrap();
    for (tool, body) in [
        ("initdb", "exit 0"),
        ("pg_ctl", FAKE_PG_CTL),
        ("curl", FAKE_CURL),
        ("sleep", r#"advance "$1""#),
    ] {
        write_rehearsal_program(machine, version, tool, body);
    }
}

enum VibeTrace<'a> {
    Inherited,
    Embedded(&'a str),
}

fn fake_vibe_body(trace: &VibeTrace<'_>) -> String {
    let trace_setup = match trace {
        VibeTrace::Inherited => r#"trace="$TRACE""#.to_owned(),
        VibeTrace::Embedded(path) => format!("trace={}", shell_quote(path)),
    };
    format!(
        r#"{trace_setup}
set -e
self=$0
case "$self" in
    /*) ;;
    *) self="$PWD/$self" ;;
esac
printf '%s\t%s\n' "$self" "$*" >> "$trace/native"
case "${{1:-}}" in
    --version)
        case "$self" in
            *node_modules/@vibe-local/*)
                mismatch=no
                if [ -r "$trace/mismatch" ]; then
                    IFS= read -r mismatch < "$trace/mismatch" || mismatch=no
                fi
                if [ "$mismatch" = yes ]; then
                    printf 'served\n' >> "$trace/mismatch_served"
                    echo 'vibe 0.0.0-blackbox'
                    exit 0
                fi ;;
        esac
        echo "vibe $VERSION" ;;
    new)
        mkdir -p "$2"
        : > "$2/.vibe-blackbox-project" ;;
    request)
        bin="$XDG_DATA_HOME/vibe/postgres/fake/bin"
        mkdir -p "$bin"
        cp "$trace/../bin/initdb" "$bin/"
        cp "$trace/../bin/pg_ctl" "$bin/"
        echo 'Hello, outsider!' ;;
    serve)
        echo $$ >> "$trace/pids"
        trap 'echo stopped > "$trace/server"' EXIT
        trap 'exit' TERM
        echo server-diagnostic >&2
        touch "$trace/started"
        if [ ! -r "$trace/case" ]; then
            echo 'vibe fixture: missing case file' >&2
            exit 1
        fi
        case_mode=$(<"$trace/case")
        [ "$case_mode" != exit ] || exit 1
        for i in {{1..1500}}; do /bin/sleep .02; done ;;
    sign-in|check) echo "$1" >> "$trace/events" ;;
esac
"#
    )
}

fn write_fake_vibe(path: &Path, version: &str, trace: &VibeTrace<'_>) {
    write_program(
        path,
        rehearsal_program(version, &fake_vibe_body(trace)).as_bytes(),
    )
    .unwrap();
}

fn readiness(case: &str, failure: Option<&str>) {
    let machine = Machine::new();
    let (folder, name) = names();
    let version = package_version();
    write_rehearsal_tools(&machine, &version, case);
    for (tool, body) in [
        ("npm", "exit 0"),
        (
            "node",
            r#"case "$*" in
                *process.hrtime.bigint*)
                    if [ ! -r "$TRACE/ms" ]; then
                        echo 'node fixture: missing ms file' >&2
                        exit 1
                    fi
                    ms=$(<"$TRACE/ms")
                    printf '%s\n' "$ms" ;;
                *) echo port >> "$TRACE/ports"; echo $((32123 + $(wc -l < "$TRACE/ports"))) ;;
            esac"#,
        ),
    ] {
        write_rehearsal_program(&machine, &version, tool, body);
    }
    write_fake_vibe(&machine.dir("bin/vibe"), &version, &VibeTrace::Inherited);
    let archive = machine.pack(
        &name,
        &[(&format!("{folder}/vibe"), &machine.dir("bin/vibe"))],
    );
    let ran = machine.try_tool(&archive);
    let events = machine.calls("events");
    let elapsed = machine.calls("ms")[0].parse::<u64>().unwrap();
    assert_eq!(machine.calls("server"), ["stopped"], "{}", ran.describe());
    let pg = machine.calls("pg");
    assert!(!Path::new(&machine.calls("work")[0]).exists());
    assert!(
        pg.last().is_some_and(|args| args.contains("stop")),
        "{pg:?}"
    );
    assert!(names_in(&machine.dir("tmp")).is_empty());
    if let Some(reason) = failure {
        assert!(ran.code.is_some_and(|c| c != 0), "{}", ran.describe());
        for word in [reason, "server-diagnostic"] {
            assert!(ran.stderr.contains(word), "{}", ran.describe());
        }
        assert!(events.iter().all(|e| e == "probe"));
        if case == "exit" {
            assert!(elapsed < 120_000);
        } else {
            assert_eq!(elapsed, 120_000, "{} probes", events.len());
        }
    } else {
        ran.expect_ok();
        let probes = if case == "ready" { 1 } else { 3 };
        let mut expected = vec!["probe"; probes];
        expected.extend(["sign-in", "check"]);
        assert_eq!(events, expected);
        assert!(elapsed <= 120_000);
    }
}

#[test]
fn first_success_goes_straight_to_sign_in() {
    readiness("ready", None);
}

#[test]
fn slow_probes_can_recover() {
    readiness("slow", None);
}

#[test]
fn early_server_exit_shows_the_log() {
    readiness("exit", Some("vibe serve ended"));
}

#[test]
fn probes_and_delays_share_the_readiness_deadline() {
    readiness(
        "timeout",
        Some("vibe serve did not answer within 120 seconds"),
    );
}

#[test]
fn final_retry_delay_stays_within_the_deadline() {
    readiness(
        "delay",
        Some("vibe serve did not answer within 120 seconds"),
    );
}

/// Runs the script on `archive` and fails unless it refused, saying why
/// (each of `words` in what it said), before anything was started, leaving
/// nothing behind.
fn assert_refused(machine: &Machine, archive: &Path, words: &[&str]) {
    // A missing archive is refused before the script calls mktemp.
    let expects_work = archive.is_file();
    machine.record_work();
    let ran = machine.try_tool(archive);
    assert!(
        ran.code.is_some_and(|c| c != 0),
        "expected try-tool.sh to refuse (an exit code other than 0) within {REFUSAL_TIMEOUT:?}\n{}",
        ran.describe()
    );
    assert!(
        !ran.said().trim().is_empty(),
        "expected try-tool.sh to say why it refused\n{}",
        ran.describe()
    );
    for word in words {
        assert!(
            ran.said().contains(word),
            "expected the refusal to name {word:?}\n{}",
            ran.describe()
        );
    }
    assert_eq!(
        machine.calls("npm"),
        Vec::<String>::new(),
        "expected nothing started before the refusal: npm was called\n{}",
        ran.describe()
    );
    let vibe_calls: Vec<String> = machine
        .calls("vibe")
        .into_iter()
        .filter(|c| c.trim() != "vibe --version")
        .collect();
    assert!(
        vibe_calls.is_empty(),
        "expected the archive's vibe asked for its version only before the refusal, it was called as {vibe_calls:?}\n{}",
        ran.describe()
    );
    for dir in ["home", "config", "data", "tmp"] {
        let left = names_in(&machine.dir(dir));
        assert!(
            left.is_empty(),
            "expected nothing made in the test's {dir} folder by a refused run, found {left:?}\n{}",
            ran.describe()
        );
    }
    let folders = machine.calls("work");
    assert!(
        !expects_work || !folders.is_empty(),
        "mktemp recorded no work folder for an existing archive\n{}",
        ran.describe()
    );
    for folder in folders {
        assert!(
            Path::new(&folder).is_absolute()
                && fs::symlink_metadata(&folder)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
            "expected the refused run's work folder to be gone: {folder:?}\n{}",
            ran.describe()
        );
    }
    if let Some(parent) = archive.parent().filter(|p| p.is_dir()) {
        let beside: Vec<String> = names_in(parent);
        let expected: Vec<String> = archive
            .file_name()
            .filter(|_| archive.exists())
            .map(|n| n.to_string_lossy().into_owned())
            .into_iter()
            .collect();
        assert_eq!(
            beside,
            expected,
            "expected nothing unpacked beside the archive\n{}",
            ran.describe()
        );
    }
}

#[test]
fn an_archive_that_is_not_there_is_refused_before_anything_is_started() {
    let machine = Machine::new();
    let version = package_version();
    let missing = machine
        .dir("archives")
        .join(format!("vibe-{version}-{TARGET}.tar.gz"));
    assert_refused(
        &machine,
        &missing,
        &[&format!("vibe-{version}-{TARGET}.tar.gz")],
    );
}

/// The archive's name and its one folder's, for the package's version.
fn names() -> (String, String) {
    let folder = format!("vibe-{}-{TARGET}", package_version());
    let name = format!("{folder}.tar.gz");
    (folder, name)
}

#[test]
fn an_archive_whose_folder_holds_no_vibe_is_refused_before_anything_is_started() {
    let (folder, name) = names();
    let machine = Machine::new();
    let notices = machine.dir("made").join("THIRD-PARTY-LICENSES");
    fs::write(&notices, "## serde 1.0.0\nLicense: MIT\n").unwrap();
    let archive = machine.pack(
        &name,
        &[(&format!("{folder}/THIRD-PARTY-LICENSES"), &notices)],
    );
    assert_refused(&machine, &archive, &[]);
}

#[test]
fn an_archive_holding_vibe_outside_its_folder_is_refused_before_anything_is_started() {
    let (_, name) = names();
    let machine = Machine::new();
    let program = machine.stand_in(&format!("vibe {}", package_version()));
    let archive = machine.pack(&name, &[("vibe", &program)]);
    assert_refused(&machine, &archive, &[]);
}

#[test]
fn an_archive_holding_vibe_in_a_folder_of_another_name_is_refused_before_anything_is_started() {
    let (_, name) = names();
    let machine = Machine::new();
    let program = machine.stand_in(&format!("vibe {}", package_version()));
    let archive = machine.pack(&name, &[("vibe-other/vibe", &program)]);
    assert_refused(&machine, &archive, &[]);
}

#[test]
fn a_file_that_is_not_an_archive_is_refused_before_anything_is_started() {
    let (_, name) = names();
    let machine = Machine::new();
    let archive = machine.dir("archives").join(&name);
    fs::write(&archive, "not a gzip'd tar\n").unwrap();
    assert_refused(&machine, &archive, &[]);
}

#[test]
fn an_archive_whose_vibe_says_another_version_is_refused_before_anything_is_started() {
    let version = package_version();
    for said in ["vibe 9.9.9", "something else"] {
        let machine = Machine::new();
        let program = machine.stand_in(said);
        let folder = format!("vibe-{version}-{TARGET}");
        let archive = machine.pack(
            &format!("{folder}.tar.gz"),
            &[(&format!("{folder}/vibe"), &program)],
        );
        let words: &[&str] = if said == "vibe 9.9.9" {
            &["9.9.9"]
        } else {
            &[]
        };
        assert_refused(&machine, &archive, words);
    }
}

/// The stand-in or rm shim records the one folder it leaves for inspection.
/// Check ownership again on unwind before removing anything in shared /tmp.
struct LeftBehind<'a>(&'a Machine);

impl LeftBehind<'_> {
    fn path(&self) -> Option<PathBuf> {
        let trace = self.0.dir("calls");
        let recorded = fs::read_to_string(trace.join("left")).ok()?;
        let path = PathBuf::from(recorded.trim_end());
        let suffix = path.to_str()?.strip_prefix("/tmp/vibe-try.")?;
        if suffix.len() != 6 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        (fs::read_link(path.join("fixture")).ok()? == trace).then_some(path)
    }
}

impl Drop for LeftBehind<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.path()
            && let Err(error) = fs::remove_dir_all(&path)
            && !std::thread::panicking()
        {
            panic!("failed to remove {}: {error}", path.display());
        }
    }
}

fn wrong_version_archive(machine: &Machine, during_version: &str) -> PathBuf {
    let (folder, name) = names();
    let program = machine.dir("made/vibe");
    let body = format!(
        r#"#!/bin/sh
set -eu
echo "vibe $*" >> "$TRACE/vibe"
{during_version}
echo 'vibe 9.9.9'
"#
    );
    write_program(&program, body.as_bytes()).unwrap();
    machine.pack(&name, &[(&format!("{folder}/vibe"), &program)])
}

#[test]
fn a_refusal_ignores_an_unrelated_folder_created_during_the_version_check() {
    let machine = Machine::new();
    let unrelated = LeftBehind(&machine);
    // Bypass PATH so a recorder of the script's mktemp calls cannot see ours.
    let archive = wrong_version_archive(
        &machine,
        r#"other=$(/usr/bin/mktemp -d /tmp/vibe-try.XXXXXX)
ln -s "$TRACE" "$other/fixture"
echo "$other" > "$TRACE/left""#,
    );
    assert_refused(&machine, &archive, &["9.9.9"]);
    assert!(
        unrelated.path().is_some(),
        "the unrelated folder must survive"
    );
}

#[test]
fn a_refusal_reports_the_exact_work_folder_left_outside_tmpdir() {
    let machine = Machine::new();
    let retained = LeftBehind(&machine);
    let archive = wrong_version_archive(
        &machine,
        r#"case "$0" in
    /*) echo "$0" ;;
    *) echo "$PWD/$0" ;;
esac > "$TRACE/executable""#,
    );
    write_program(
        &machine.dir("bin/rm"),
        br#"#!/bin/sh
set -eu
for arg do
    case "$arg" in
        /tmp/vibe-try.??????)
            ln -s "$TRACE" "$arg/fixture"
            echo "$arg" > "$TRACE/left"
            exit 0 ;;
    esac
done
exec /bin/rm "$@"
"#,
    )
    .unwrap();
    let result = std::panic::catch_unwind(|| assert_refused(&machine, &archive, &["9.9.9"]));
    let work = retained.path().expect("rm must retain the work folder");
    let executable = PathBuf::from(&machine.calls("executable")[0]);
    assert!(executable.starts_with(&work) && executable.is_file());
    let panic = result.expect_err("the cleanup assertion missed the retained work folder");
    let message = panic
        .downcast_ref::<String>()
        .expect("expected a diagnostic");
    assert!(message.contains(work.to_str().unwrap()), "{message}");
}
