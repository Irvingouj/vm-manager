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

/// How long a refusal may take: nothing is downloaded or installed first.
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a run that packs and installs the private tool, or refuses
/// during that, may take on a busy single-core machine.
const NPM_TIMEOUT: Duration = Duration::from_secs(240);

const TARGET: &str = "x86_64-unknown-linux-gnu";

/// A test-only marker standing for an inherited npm credential. Never
/// printed: the wrappers record only whether it reached a child.
const SENTINEL: &str = "vibe-blackbox-npm-credential-sentinel";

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

    /// `scripts/try-tool.sh --archive <archive> --npm` with the sentinel
    /// environment of the private-install isolation check.
    fn try_tool_npm(&self, archive: &Path, env: &[(&str, String)]) -> Ran {
        self.try_tool_with(archive, &["--npm"], NPM_TIMEOUT, env)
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

fn readiness(case: &str, failure: Option<&str>) {
    let machine = Machine::new();
    let (folder, name) = names();
    fs::write(machine.dir("calls/ms"), "0\n").unwrap();
    fs::write(machine.dir("calls/case"), case).unwrap();
    for (tool, body) in [
        ("npm", "exit 0"),
        (
            "node",
            r#"case "$*" in
                *process.hrtime.bigint*) cat "$TRACE/ms" ;;
                *) echo port >> "$TRACE/ports"; echo $((32123 + $(wc -l < "$TRACE/ports"))) ;;
            esac"#,
        ),
        (
            "vibe",
            r#"case "$1" in
                --version) echo "vibe $VERSION" ;;
                new) mkdir -p "$2" ;;
                request)
                    bin="$XDG_DATA_HOME/vibe/postgres/fake/bin"
                    mkdir -p "$bin"
                    cp "$TRACE/../bin/"{initdb,pg_ctl} "$bin/"
                    echo 'Hello, outsider!' ;;
                serve)
                    trap 'echo stopped > "$TRACE/server"' EXIT
                    trap 'exit' TERM
                    echo server-diagnostic >&2
                    touch "$TRACE/started"
                    [ "$(cat "$TRACE/case")" != exit ] || exit 1
                    for i in {1..1500}; do /bin/sleep .02; done ;;
                sign-in|check) echo "$1" >> "$TRACE/events" ;;
            esac"#,
        ),
        ("initdb", "exit 0"),
        (
            "pg_ctl",
            r#"echo "$*" >> "$TRACE/pg"
            if [[ $* == *start* ]]; then
                [[ $1 == -D && $2 == */pg ]] || exit 1
                mkdir -p "$2"
                touch "$2/postmaster.pid"
                dirname "$2" > "$TRACE/work"
            fi"#,
        ),
        (
            "curl",
            r#"for i in {1..100}; do [[ -f $TRACE/started ]] && break; /bin/sleep .01; done
            [[ -f $TRACE/started ]] || exit 1
            echo probe >> "$TRACE/events"
            scenario=$(cat "$TRACE/case")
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
            exit 28"#,
        ),
        ("sleep", r#"advance "$1""#),
    ] {
        let program = format!(
            r#"#!/bin/bash
VERSION={}
advance() {{
    read -r ms < "$TRACE/ms"
    awk -v ms="$ms" -v secs="$1" 'BEGIN {{printf "%.0f\n", ms + secs * 1000}}' > "$TRACE/ms"
}}
{body}
"#,
            package_version()
        );
        write_program(&machine.dir("bin").join(tool), program.as_bytes()).unwrap();
    }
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

/// The outer environment's npm settings and sentinel credentials. The
/// wrappers below never print their values; they record only whether the
/// private npm invocation inherited them.
struct NpmSentinels {
    home: PathBuf,
    userconfig: PathBuf,
    globalconfig: PathBuf,
    cache: PathBuf,
    npmrc: String,
}

impl NpmSentinels {
    fn new(machine: &Machine) -> Self {
        let npmrc = format!(
            "registry=http://registry.example.invalid/\n//registry.example.invalid/:_authToken={SENTINEL}\n"
        );
        let home = machine.dir("home");
        let npmrc_path = home.join(".npmrc");
        fs::write(&npmrc_path, &npmrc).unwrap();
        let outer = machine.dir("outer");
        fs::create_dir_all(outer.join("cache")).unwrap();
        let userconfig = outer.join("user.npmrc");
        let globalconfig = outer.join("global.npmrc");
        fs::write(&userconfig, &npmrc).unwrap();
        fs::write(&globalconfig, &npmrc).unwrap();
        Self {
            home,
            userconfig,
            globalconfig,
            cache: outer.join("cache"),
            npmrc,
        }
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("NPM_TOKEN", SENTINEL.to_owned()),
            ("NODE_AUTH_TOKEN", SENTINEL.to_owned()),
            (
                "npm_config_//registry.example.invalid/:_authToken",
                SENTINEL.to_owned(),
            ),
            (
                "npm_config_userconfig",
                self.userconfig.display().to_string(),
            ),
            (
                "npm_config_globalconfig",
                self.globalconfig.display().to_string(),
            ),
            ("npm_config_cache", self.cache.display().to_string()),
            ("npm_config_offline", "false".to_owned()),
            ("npm_config_ignore_scripts", "false".to_owned()),
        ]
    }

    fn assert_untouched(&self, ran: &Ran) {
        assert_eq!(
            names_in(&self.home),
            vec![".npmrc".to_owned()],
            "expected the outer home to hold only its untouched sentinel\n{}",
            ran.describe()
        );
        assert_eq!(
            fs::read_to_string(self.home.join(".npmrc")).unwrap(),
            self.npmrc,
            "expected the outer .npmrc to be unchanged\n{}",
            ran.describe()
        );
        assert_eq!(
            fs::read_to_string(&self.userconfig).unwrap(),
            self.npmrc,
            "expected the outer user npmrc to be unchanged\n{}",
            ran.describe()
        );
        assert_eq!(
            fs::read_to_string(&self.globalconfig).unwrap(),
            self.npmrc,
            "expected the outer global npmrc to be unchanged\n{}",
            ran.describe()
        );
        assert!(
            names_in(&self.cache).is_empty(),
            "expected the outer npm cache to stay empty\n{}",
            ran.describe()
        );
    }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn real_program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if !candidate.is_file() {
            continue;
        }
        // The mise shim needs the caller's home to know its install; resolve
        // it now so the fixture runs under the isolated HOME of the packer.
        if let Ok(resolved) = fs::canonicalize(&candidate)
            && resolved.file_name().is_some_and(|file| file == "mise")
        {
            let mut command = Command::new(&resolved);
            command.args(["which", name]);
            let ran = run(command, Duration::from_secs(20));
            if ran.ok() {
                let actual = PathBuf::from(ran.stdout.trim());
                if actual.is_file() {
                    return actual;
                }
            }
        }
        return candidate;
    }
    panic!(
        "the npm tool rehearsal tests need the real `{name}` on PATH \
         (Node.js ^22.15.0 or >=23.11.0 and its npm)"
    );
}

fn check_node_runtime(node: &Path) {
    let mut command = Command::new(node);
    command.args([
        "-e",
        "if (typeof process.execve !== 'function') process.exit(1)",
    ]);
    let ran = run(command, Duration::from_secs(20));
    if !ran.ok() {
        panic!(
            "the npm tool rehearsal tests need Node.js ^22.15.0 or >=23.11.0 \
             with process.execve on PATH\n{}",
            ran.describe()
        );
    }
}

fn native_stand_in(version: &str, trace: &str) -> String {
    let trace = shell_quote(trace);
    format!(
        r#"#!/bin/bash
VERSION={version}
trace={trace}
self=$0
case "$self" in
    /*) ;;
    *) self="$PWD/$self" ;;
esac
printf '%s\t%s\n' "$self" "$*" >> "$trace/native"
if [ "${{1:-}}" = "--version" ]; then
    case "$self" in
        *node_modules/@vibe-local/*)
            if [ "$(/usr/bin/cat "$trace/mismatch" 2>/dev/null || echo no)" = yes ]; then
                printf 'served\n' >> "$trace/mismatch_served"
                echo 'vibe 0.0.0-blackbox'
                exit 0
            fi ;;
    esac
    echo "vibe $VERSION"
    exit 0
fi
case "${{1:-}}" in
    new)
        mkdir -p "$2"
        : > "$2/.vibe-blackbox-project" ;;
    request)
        bin="$XDG_DATA_HOME/vibe/postgres/fake/bin"
        mkdir -p "$bin"
        cp "$trace/../bin/{{initdb,pg_ctl}}" "$bin/"
        echo 'Hello, outsider!' ;;
    serve)
        echo $$ >> "$trace/pids"
        trap 'echo stopped > "$trace/server"' EXIT
        trap 'exit' TERM
        echo server-diagnostic >&2
        touch "$trace/started"
        [ "$(/usr/bin/cat "$trace/case" 2>/dev/null)" != exit ] || exit 1
        for i in {{1..1500}}; do /bin/sleep .02; done ;;
    sign-in|check) echo "$1" >> "$trace/events" ;;
esac
"#
    )
}

fn write_npm_rehearsal_shims(
    machine: &Machine,
    sentinels: &NpmSentinels,
    mismatch: bool,
    fail_install: bool,
) {
    fs::write(machine.dir("calls/ms"), "0\n").unwrap();
    fs::write(machine.dir("calls/case"), "ready\n").unwrap();
    fs::write(
        machine.dir("calls/mismatch"),
        if mismatch { "yes\n" } else { "no\n" },
    )
    .unwrap();
    fs::write(
        machine.dir("calls/npm_mode"),
        if fail_install {
            "fail-install\n"
        } else {
            "positive\n"
        },
    )
    .unwrap();

    let real_npm = real_program("npm");
    let real_node = real_program("node");
    check_node_runtime(&real_node);
    let home = shell_quote(&sentinels.home.display().to_string());
    let userconfig = shell_quote(&sentinels.userconfig.display().to_string());
    let globalconfig = shell_quote(&sentinels.globalconfig.display().to_string());
    let cache = shell_quote(&sentinels.cache.display().to_string());
    let sentinel = shell_quote(SENTINEL);
    let trace = shell_quote(&machine.dir("calls").display().to_string());

    let npm = format!(
        r#"#!/bin/bash
set -u
trace={trace}
mode=$(/usr/bin/cat "$trace/npm_mode" 2>/dev/null || echo positive)
is_project=no
dir="$PWD"
while :; do
    if [ -e "$dir/.vibe-blackbox-project" ]; then is_project=yes; break; fi
    if [ "$dir" = "/" ]; then break; fi
    dir=$(/usr/bin/dirname "$dir")
done
if [ "$is_project" = no ]; then
    case " $* " in
        *".tgz"*|*" pack "*) ;;
        *) is_project=yes ;;
    esac
fi
if [ "$is_project" = yes ]; then
    printf 'project %s\n' "$*" >> "$trace/npm_project"
    exit 0
fi
printf 'call %s\n' "$*" >> "$trace/npm_private"
printf 'cwd %s\n' "$PWD" >> "$trace/npm_cwd"
offline=no
case " $* " in *" --offline "*) offline=yes ;; esac
case "${{npm_config_offline:-}}" in true|TRUE|1|yes) offline=yes ;; esac
ignore=no
case " $* " in *" --ignore-scripts "*) ignore=yes ;; esac
case "${{npm_config_ignore_scripts:-}}" in true|TRUE|1|yes) ignore=yes ;; esac
home_set=no
if [ -n "${{HOME:-}}" ]; then home_set=yes; fi
home_outer=no
if [ "${{HOME:-}}" = {home} ]; then home_outer=yes; fi
home_under=no
case "${{HOME:-}}" in
    {home}|{home}/*) home_under=yes ;;
esac
printf 'flags offline=%s ignore=%s home_set=%s home_outer=%s home_under_outer=%s\n' \
    "$offline" "$ignore" "$home_set" "$home_outer" "$home_under" >> "$trace/npm_flags"
for key in npm_config_userconfig NPM_CONFIG_USERCONFIG \
    npm_config_globalconfig NPM_CONFIG_GLOBALCONFIG \
    npm_config_cache NPM_CONFIG_CACHE; do
    if value=$(/usr/bin/printenv "$key" 2>/dev/null); then
        state=other
        case "$value" in
            {userconfig}|{globalconfig}|{cache}|{home}|{home}/*) state=outer ;;
        esac
        printf 'config %s=%s\n' "$key" "$state" >> "$trace/npm_config"
        if [ "$state" = outer ]; then
            echo "npm wrapper: private npm inherited configuration ($key)" >&2
            exit 25
        fi
    else
        printf 'config %s=unset\n' "$key" >> "$trace/npm_config"
    fi
done
for key in NPM_TOKEN NODE_AUTH_TOKEN 'npm_config_//registry.example.invalid/:_authToken'; do
    if value=$(/usr/bin/printenv "$key" 2>/dev/null); then
        if [ "$value" = {sentinel} ]; then
            printf 'leak %s\n' "$key" >> "$trace/npm_leaks"
            echo "npm wrapper: private npm inherited a credential ($key)" >&2
            exit 24
        fi
    fi
done
if [ "$home_set" != yes ] || [ "$home_outer" = yes ] || [ "$home_under" = yes ]; then
    echo 'npm wrapper: private npm did not get a disposable home' >&2
    exit 25
fi
if [ "$offline" != yes ]; then
    echo 'npm wrapper: private npm was not offline' >&2
    exit 26
fi
case "$*" in
    *".tgz"*)
        if [ "$ignore" != yes ]; then
            echo 'npm wrapper: private npm install did not disable lifecycle scripts' >&2
            exit 26
        fi
        if [ "$mode" = fail-install ]; then
            printf 'install-failed\n' >> "$trace/npm_observed"
            echo 'vibe-test: npm install failed by fixture' >&2
            exit 23
        fi ;;
esac
exec {real_npm} "$@"
"#,
        real_npm = shell_quote(&real_npm.display().to_string()),
    );
    write_program(&machine.dir("bin/npm"), npm.as_bytes()).unwrap();

    let node = format!(
        r#"#!/bin/bash
trace={trace}
case "$*" in
    *process.hrtime.bigint*) /usr/bin/cat "$trace/ms"; exit 0 ;;
esac
for arg in "$@"; do
    case "$arg" in
        -e|--eval|-p|--print)
            echo port >> "$trace/ports"
            echo $((32123 + $(/usr/bin/wc -l < "$trace/ports")))
            exit 0 ;;
    esac
done
printf '%s\n' "$*" >> "$trace/node_calls"
exec {real_node} "$@"
"#,
        real_node = shell_quote(&real_node.display().to_string()),
    );
    write_program(&machine.dir("bin/node"), node.as_bytes()).unwrap();

    write_program(
        &machine.dir("bin/vibe"),
        br#"#!/bin/sh
printf 'path-vibe %s\n' "$*" >> "$TRACE/vibe_path"
exit 91
"#,
    )
    .unwrap();
    write_program(&machine.dir("bin/initdb"), b"#!/bin/sh\nexit 0\n").unwrap();
    write_program(
        &machine.dir("bin/pg_ctl"),
        br#"#!/bin/bash
echo "$*" >> "$TRACE/pg"
if [[ $* == *start* ]]; then
    [[ $1 == -D && $2 == */pg ]] || exit 1
    mkdir -p "$2"
    touch "$2/postmaster.pid"
    dirname "$2" > "$TRACE/work"
fi
"#,
    )
    .unwrap();
    write_program(
        &machine.dir("bin/curl"),
        br#"#!/bin/bash
for i in {1..100}; do
    [[ -f $TRACE/started ]] && break
    /bin/sleep .01
done
[[ -f $TRACE/started ]] || exit 1
echo probe >> "$TRACE/events"
exit 0
"#,
    )
    .unwrap();
    write_program(
        &machine.dir("bin/sleep"),
        br#"#!/bin/bash
advance() {
    read -r ms < "$TRACE/ms"
    awk -v ms="$ms" -v secs="$1" 'BEGIN {printf "%.0f\n", ms + secs * 1000}' > "$TRACE/ms"
}
advance "$1"
"#,
    )
    .unwrap();
    machine.record_mktemp("mktemp_work");
}

fn npm_archive(machine: &Machine, with_licences: bool) -> PathBuf {
    let (folder, name) = names();
    let native = machine.dir("made/native-vibe");
    let trace = machine.dir("calls").display().to_string();
    write_program(
        &native,
        native_stand_in(&package_version(), &trace).as_bytes(),
    )
    .unwrap();
    let mut files: Vec<(String, PathBuf)> = vec![(format!("{folder}/vibe"), native)];
    if with_licences {
        let licence = machine.dir("made/LICENSE");
        fs::write(&licence, "vibe blackbox test licence\n").unwrap();
        let notices = machine.dir("made/THIRD-PARTY-LICENSES");
        fs::write(&notices, "## fixture 1.0.0\nLicense: MIT\n").unwrap();
        files.push((format!("{folder}/LICENSE"), licence));
        files.push((format!("{folder}/THIRD-PARTY-LICENSES"), notices));
    }
    let refs: Vec<(&str, &Path)> = files
        .iter()
        .map(|(inside, path)| (inside.as_str(), path.as_path()))
        .collect();
    machine.pack(&name, &refs)
}

fn native_calls(machine: &Machine) -> Vec<(String, String)> {
    machine
        .calls("native")
        .into_iter()
        .filter_map(|line| {
            line.split_once('\t')
                .map(|(path, args)| (path.to_owned(), args.to_owned()))
        })
        .collect()
}

fn installed_native_package() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "tool-linux-x64",
        ("macos", "aarch64") => "tool-darwin-arm64",
        ("windows", "x86_64") => "tool-win32-x64",
        (os, arch) => panic!("unsupported host {os}-{arch} for the npm tool rehearsal"),
    }
}

fn is_usage(ran: &Ran) -> bool {
    ran.code == Some(2) || ran.said().to_ascii_lowercase().contains("usage")
}

fn assert_npm_cleanup(machine: &Machine, ran: &Ran) {
    let folders = machine.calls("mktemp_work");
    assert!(
        !folders.is_empty(),
        "mktemp recorded no work folder for the npm rehearsal\n{}",
        ran.describe()
    );
    let mut made_work = folders;
    made_work.extend(machine.calls("work"));
    for folder in made_work {
        assert!(
            Path::new(&folder).is_absolute()
                && fs::symlink_metadata(&folder)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
            "expected every work folder to be gone: {folder:?}\n{}",
            ran.describe()
        );
    }
    for dir in ["tmp", "config", "data"] {
        let left = names_in(&machine.dir(dir));
        assert!(
            left.is_empty(),
            "expected nothing left in the test's {dir} folder, found {left:?}\n{}",
            ran.describe()
        );
    }
    let pids = machine.calls("pids");
    if !pids.is_empty() {
        let _ = blackbox::wait::until(
            format!("no leftover fake server process among {pids:?}"),
            Duration::from_secs(5),
            Duration::from_millis(20),
            || {
                pids.iter()
                    .all(|pid| !Path::new(&format!("/proc/{pid}")).exists())
                    .then_some(())
            },
        );
    }
}

fn assert_npm_refused(machine: &Machine, ran: &Ran, sentinels: &NpmSentinels) {
    assert!(
        ran.code.is_some_and(|code| code != 0),
        "expected try-tool.sh --npm to fail (an exit code other than 0)\n{}",
        ran.describe()
    );
    assert!(
        !is_usage(ran),
        "expected the intended --npm failure, not a usage refusal\n{}",
        ran.describe()
    );
    assert!(
        !ran.said().trim().is_empty(),
        "expected the --npm failure to say why\n{}",
        ran.describe()
    );
    let path_calls = machine.calls("vibe_path");
    assert!(
        path_calls.is_empty(),
        "expected never to call a vibe on PATH, it was called as {path_calls:?}\n{}",
        ran.describe()
    );
    let non_version: Vec<(String, String)> = native_calls(machine)
        .into_iter()
        .filter(|(_, args)| args.trim() != "--version")
        .collect();
    assert!(
        non_version.is_empty(),
        "expected no tool command (such as `vibe new`) before the --npm failure, saw {non_version:?}\n{}",
        ran.describe()
    );
    assert!(
        machine.calls("npm_project").is_empty(),
        "expected no Application project npm install before the --npm failure\n{}",
        ran.describe()
    );
    assert_npm_cleanup(machine, ran);
    sentinels.assert_untouched(ran);
}

fn assert_private_npm_isolation(machine: &Machine, ran: &Ran) {
    let calls = machine.calls("npm_private");
    assert!(
        calls.iter().any(|line| line.contains("pack")),
        "expected pack.mjs to invoke npm pack, private npm calls were {calls:?}\n{}",
        ran.describe()
    );
    let installs: Vec<&String> = calls
        .iter()
        .filter(|line| line.contains("tool.tgz") && line.contains("native.tgz"))
        .collect();
    assert!(
        installs.iter().any(|line| line.contains("install")),
        "expected one npm install of both local tarballs, private npm calls were {calls:?}\n{}",
        ran.describe()
    );
    let flags = machine.calls("npm_flags");
    assert_eq!(
        flags.len(),
        calls.len(),
        "expected one flag record per private npm call\n{}",
        ran.describe()
    );
    for (call, flags) in calls.iter().zip(&flags) {
        assert!(
            flags.contains("offline=yes"),
            "expected private npm call {call:?} to be offline: {flags}\n{}",
            ran.describe()
        );
        assert!(
            flags.contains("home_set=yes")
                && flags.contains("home_outer=no")
                && flags.contains("home_under_outer=no"),
            "expected private npm call {call:?} to get a disposable HOME: {flags}\n{}",
            ran.describe()
        );
        if call.contains(".tgz") {
            assert!(
                flags.contains("ignore=yes"),
                "expected private npm install {call:?} to disable lifecycle scripts: {flags}\n{}",
                ran.describe()
            );
        }
    }
    assert!(
        machine.calls("npm_leaks").is_empty(),
        "expected no inherited npm credential to reach private npm\n{}",
        ran.describe()
    );
    let inherited: Vec<String> = machine
        .calls("npm_config")
        .into_iter()
        .filter(|line| line.ends_with("=outer"))
        .collect();
    assert!(
        inherited.is_empty(),
        "expected no inherited npm configuration to reach private npm, saw {inherited:?}\n{}",
        ran.describe()
    );
    let node_calls = machine.calls("node_calls");
    assert!(
        node_calls.iter().any(|line| line.contains("pack.mjs")),
        "expected pack.mjs to run through Node, node calls were {node_calls:?}\n{}",
        ran.describe()
    );
}

#[test]
fn npm_rehearsal_runs_every_tool_command_through_the_installed_launcher() {
    let machine = Machine::new();
    let sentinels = NpmSentinels::new(&machine);
    write_npm_rehearsal_shims(&machine, &sentinels, false, false);
    let archive = npm_archive(&machine, true);
    let env = sentinels.env();
    let ran = machine.try_tool_npm(&archive, &env);
    ran.expect_ok();
    assert_private_npm_isolation(&machine, &ran);
    assert_npm_cleanup(&machine, &ran);
    sentinels.assert_untouched(&ran);
    assert!(
        machine
            .calls("npm_project")
            .iter()
            .any(|line| line.starts_with("project ")),
        "expected the Application project's npm install to go through the project flow\n{}",
        ran.describe()
    );

    let native = native_calls(&machine);
    let version = package_version();
    let archive_folder = format!("vibe-{version}-{TARGET}");
    let installed_prefix = format!("node_modules/@vibe-local/{}/", installed_native_package());
    assert!(
        native.iter().any(|(path, args)| {
            args.trim() == "--version" && !path.contains(&installed_prefix)
        }),
        "expected the archive's own vibe to be asked its version first: {native:?}\n{}",
        ran.describe()
    );
    assert!(
        native
            .iter()
            .any(|(path, args)| { args.trim() == "--version" && path.contains(&installed_prefix) }),
        "expected the installed launcher to be asked its version: {native:?}\n{}",
        ran.describe()
    );
    for command in ["new", "request", "serve", "sign-in", "check"] {
        let calls: Vec<&(String, String)> = native
            .iter()
            .filter(|(_, args)| args.split_whitespace().next() == Some(command))
            .collect();
        assert!(
            !calls.is_empty(),
            "expected the rehearsal to run `vibe {command}`: {native:?}\n{}",
            ran.describe()
        );
        for (path, args) in calls {
            assert!(
                path.contains(&installed_prefix),
                "expected `vibe {command}` to run through the installed native package, got {path} ({args})\n{}",
                ran.describe()
            );
            assert!(
                !path.contains(&archive_folder),
                "expected `vibe {command}` not to fall back to the archive executable {path}\n{}",
                ran.describe()
            );
        }
    }
    let installed_calls = native
        .iter()
        .filter(|(path, _)| path.contains(&installed_prefix))
        .count();
    let launcher_calls = machine
        .calls("node_calls")
        .into_iter()
        .filter(|line| {
            line.contains("node_modules/.bin/vibe")
                || line.contains("node_modules/@vibe-local/tool")
        })
        .count();
    assert!(
        launcher_calls >= installed_calls,
        "expected every installed tool invocation to go through the Node launcher: \
         {launcher_calls} launcher calls for {installed_calls} native calls\n{}",
        ran.describe()
    );
    assert!(
        machine.calls("vibe_path").is_empty(),
        "expected no fallback to a vibe on PATH"
    );

    assert_eq!(machine.calls("events"), ["probe", "sign-in", "check"]);
    assert_eq!(machine.calls("server"), ["stopped"]);
    let pg = machine.calls("pg");
    assert!(
        pg.last().is_some_and(|args| args.contains("stop")),
        "expected Postgres to be stopped: {pg:?}\n{}",
        ran.describe()
    );
}

#[test]
fn npm_packing_failure_is_refused_before_project_creation() {
    let machine = Machine::new();
    let sentinels = NpmSentinels::new(&machine);
    write_npm_rehearsal_shims(&machine, &sentinels, false, false);
    let archive = npm_archive(&machine, false);
    let env = sentinels.env();
    let ran = machine.try_tool_npm(&archive, &env);
    assert_npm_refused(&machine, &ran, &sentinels);
    let said = ran.said().to_ascii_lowercase();
    assert!(
        said.contains("license") || said.contains("missing"),
        "expected packing to refuse the missing licence files\n{}",
        ran.describe()
    );
    let private_calls = machine.calls("npm_private");
    assert!(
        !private_calls
            .iter()
            .any(|line| line.contains("tool.tgz") && line.contains("native.tgz")),
        "expected no private installation after packing failed: {private_calls:?}\n{}",
        ran.describe()
    );
}

#[test]
fn npm_install_failure_is_refused_before_project_creation() {
    let machine = Machine::new();
    let sentinels = NpmSentinels::new(&machine);
    write_npm_rehearsal_shims(&machine, &sentinels, false, true);
    let archive = npm_archive(&machine, true);
    let env = sentinels.env();
    let ran = machine.try_tool_npm(&archive, &env);
    assert_npm_refused(&machine, &ran, &sentinels);
    assert_eq!(
        machine.calls("npm_observed"),
        ["install-failed"],
        "expected the private npm installation to be reached and fail\n{}",
        ran.describe()
    );
    let said = ran.said().to_ascii_lowercase();
    assert!(
        said.contains("install") || said.contains("npm") || said.contains("vibe-test"),
        "expected the refusal to say the private npm installation failed\n{}",
        ran.describe()
    );
}

#[test]
fn installed_launcher_version_failure_is_refused_before_project_creation() {
    let machine = Machine::new();
    let sentinels = NpmSentinels::new(&machine);
    write_npm_rehearsal_shims(&machine, &sentinels, true, false);
    let archive = npm_archive(&machine, true);
    let env = sentinels.env();
    let ran = machine.try_tool_npm(&archive, &env);
    assert_npm_refused(&machine, &ran, &sentinels);
    assert_eq!(
        machine.calls("mismatch_served"),
        ["served"],
        "expected the installed launcher version check to run and see the wrong version\n{}",
        ran.describe()
    );
    let installed_version = native_calls(&machine).into_iter().any(|(path, args)| {
        path.contains("node_modules/@vibe-local/") && args.trim() == "--version"
    });
    assert!(
        installed_version,
        "expected the installed launcher to be asked its version\n{}",
        ran.describe()
    );
    let said = ran.said().to_ascii_lowercase();
    assert!(
        said.contains("version") || ran.said().contains("0.0.0-blackbox"),
        "expected the refusal to say the installed launcher's version was wrong\n{}",
        ran.describe()
    );
}

#[test]
fn an_unknown_option_is_a_usage_refusal() {
    let machine = Machine::new();
    let (folder, name) = names();
    let program = machine.stand_in(&format!("vibe {}", package_version()));
    let archive = machine.pack(&name, &[(&format!("{folder}/vibe"), &program)]);
    let ran = machine.try_tool_with(&archive, &["--not-a-real-option"], REFUSAL_TIMEOUT, &[]);
    assert!(
        !ran.ok() && is_usage(&ran),
        "expected an unknown option to be a usage refusal\n{}",
        ran.describe()
    );
}
