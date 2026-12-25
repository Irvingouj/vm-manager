//! `scripts/try-tool.sh --archive <file> --npm`: the private npm rehearsal
//! (CONTRACT.md, "The tool as a local npm package"). The archive version
//! check, packing, installing both local tarballs into an empty private
//! project, the installed launcher's version check, and every tool command
//! in the existing rehearsal go through the private launcher. Failures in
//! packing, installing or that version check are refused before the
//! Application project is made, with no fallback to the archive executable
//! or a vibe on PATH, and leave nothing behind.

use super::*;
use blackbox::wait;

/// How long a run that packs and installs the private tool, or refuses
/// during that, may take on a busy single-core machine.
const NPM_TIMEOUT: Duration = Duration::from_secs(240);

/// Test-only markers standing for inherited npm credentials. Never printed:
/// the wrappers record only a short failure event.
const SENTINEL: &str = "vibe-blackbox-npm-credential-sentinel";
const SENTINEL_NPMRC: &str = "registry=http://registry.example.invalid/\n//registry.example.invalid/:_authToken=vibe-blackbox-npm-credential-sentinel\n";

#[derive(Clone, Copy, Debug)]
enum NpmScenario {
    Working,
    MissingLicences,
    MissingMode,
    InstallFailure,
    VersionMismatch,
    InstallDirCdFailure,
}

struct NpmSentinels {
    home: PathBuf,
    userconfig: PathBuf,
    globalconfig: PathBuf,
    cache: PathBuf,
}

impl NpmSentinels {
    fn new(machine: &Machine) -> Self {
        let home = machine.dir("home");
        fs::write(home.join(".npmrc"), SENTINEL_NPMRC).unwrap();
        let outer = machine.dir("outer");
        fs::create_dir_all(outer.join("cache")).unwrap();
        let userconfig = outer.join("user.npmrc");
        let globalconfig = outer.join("global.npmrc");
        fs::write(&userconfig, SENTINEL_NPMRC).unwrap();
        fs::write(&globalconfig, SENTINEL_NPMRC).unwrap();
        Self {
            home,
            userconfig,
            globalconfig,
            cache: outer.join("cache"),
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
            SENTINEL_NPMRC,
            "expected the outer .npmrc to be unchanged\n{}",
            ran.describe()
        );
        assert_eq!(
            fs::read_to_string(&self.userconfig).unwrap(),
            SENTINEL_NPMRC,
            "expected the outer user npmrc to be unchanged\n{}",
            ran.describe()
        );
        assert_eq!(
            fs::read_to_string(&self.globalconfig).unwrap(),
            SENTINEL_NPMRC,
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

fn real_program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if !candidate.is_file() {
            continue;
        }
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

fn write_cd_failure_bash_env(machine: &Machine) {
    let fixture = machine.dir("fixture");
    fs::create_dir_all(&fixture).unwrap();
    let trace = shell_quote(&machine.dir("calls").display().to_string());
    fs::write(
        fixture.join("cd-failure.bash"),
        format!(
            r#"cd() {{
    local last=""
    for arg in "$@"; do
        last="$arg"
    done
    case "$last" in
        */npm-install|*/npm-install/|npm-install|npm-install/)
            printf 'cd-refused\n' >> {trace}/cd_events
            return 1 ;;
    esac
    builtin cd "$@"
}}
"#
        ),
    )
    .unwrap();
}

fn write_npm_fixture(machine: &Machine, sentinels: &NpmSentinels, scenario: NpmScenario) {
    write_rehearsal_tools(machine, &package_version(), "ready");
    let mismatch = match scenario {
        NpmScenario::VersionMismatch => "yes\n",
        _ => "no\n",
    };
    fs::write(machine.dir("calls/mismatch"), mismatch).unwrap();
    match scenario {
        NpmScenario::MissingMode => {}
        NpmScenario::InstallFailure => {
            fs::write(machine.dir("calls/npm_mode"), "fail-install\n").unwrap()
        }
        NpmScenario::InstallDirCdFailure => {
            fs::write(machine.dir("calls/npm_mode"), "cd-failure\n").unwrap()
        }
        _ => fs::write(machine.dir("calls/npm_mode"), "working\n").unwrap(),
    }
    if matches!(scenario, NpmScenario::InstallDirCdFailure) {
        write_cd_failure_bash_env(machine);
    }

    let real_npm = real_program("npm");
    let real_node = real_program("node");
    check_node_runtime(&real_node);
    let trace = shell_quote(&machine.dir("calls").display().to_string());
    let home = shell_quote(&sentinels.home.display().to_string());
    let userconfig = shell_quote(&sentinels.userconfig.display().to_string());
    let globalconfig = shell_quote(&sentinels.globalconfig.display().to_string());
    let cache = shell_quote(&sentinels.cache.display().to_string());
    let sentinel = shell_quote(SENTINEL);

    let npm = format!(
        r#"#!/bin/bash
set -u
trace={trace}
events="$trace/npm_events"
if [ ! -r "$trace/npm_mode" ]; then
    printf 'scenario-missing\n' >> "$events" 2>/dev/null || true
    echo 'npm wrapper: missing scenario file' >&2
    exit 27
fi
IFS= read -r mode < "$trace/npm_mode" || mode=""
case "$mode" in
    working|fail-install|cd-failure) ;;
    *)
        printf 'scenario-invalid\n' >> "$events" 2>/dev/null || true
        echo 'npm wrapper: invalid scenario file' >&2
        exit 27 ;;
esac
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
    printf 'project\n' >> "$events"
    exit 0
fi
is_pack=no
case " $* " in
    *" pack "*) is_pack=yes ;;
esac
if [ "$is_pack" = no ] && [ "$mode" = cd-failure ]; then
    printf 'install-attempt\n' >> "$events"
    echo 'vibe-test: private npm install intercepted after cd failure' >&2
    exit 23
fi
bad=no
offline=no
case " $* " in *" --offline "*) offline=yes ;; esac
case "${{npm_config_offline:-}}" in true|TRUE|1|yes) offline=yes ;; esac
if [ "$offline" != yes ]; then bad=yes; fi
if [ "$is_pack" = no ]; then
    ignore=no
    case " $* " in *" --ignore-scripts "*) ignore=yes ;; esac
    case "${{npm_config_ignore_scripts:-}}" in true|TRUE|1|yes) ignore=yes ;; esac
    if [ "$ignore" != yes ]; then bad=yes; fi
fi
case "${{HOME:-}}" in
    ''|{home}|{home}/*) bad=yes ;;
esac
for key in npm_config_userconfig NPM_CONFIG_USERCONFIG \
    npm_config_globalconfig NPM_CONFIG_GLOBALCONFIG \
    npm_config_cache NPM_CONFIG_CACHE; do
    if value=$(/usr/bin/printenv "$key" 2>/dev/null); then
        case "$value" in
            {userconfig}|{globalconfig}|{cache}|{home}|{home}/*) bad=yes ;;
        esac
    fi
done
for key in NPM_TOKEN NODE_AUTH_TOKEN 'npm_config_//registry.example.invalid/:_authToken'; do
    if value=$(/usr/bin/printenv "$key" 2>/dev/null); then
        if [ "$value" = {sentinel} ]; then bad=yes; fi
    fi
done
if [ "$bad" = yes ]; then
    printf 'isolation-failed\n' >> "$events"
    echo 'npm wrapper: private npm isolation check failed' >&2
    exit 25
fi
if [ "$is_pack" = yes ]; then
    printf 'pack\n' >> "$events"
    exec {real_npm} "$@"
fi
if [ "$mode" = fail-install ]; then
    printf 'install-failed\n' >> "$events"
    echo 'vibe-test: npm install failed by fixture' >&2
    exit 23
fi
has_tool=no
case " $* " in *tool.tgz*) has_tool=yes ;; esac
has_native=no
case " $* " in *native.tgz*) has_native=yes ;; esac
if [ "$has_tool" = yes ] && [ "$has_native" = yes ]; then
    printf 'install-both\n' >> "$events"
else
    printf 'install-other\n' >> "$events"
fi
exec {real_npm} "$@"
"#,
        real_npm = shell_quote(&real_npm.display().to_string()),
    );
    write_program(&machine.dir("bin/npm"), npm.as_bytes()).unwrap();

    let node = format!(
        r#"#!/bin/bash
trace={trace}
if [ "$*" = '-p (process.hrtime.bigint() / 1000000n).toString()' ]; then
    if [ ! -r "$trace/ms" ]; then
        echo 'node fixture: missing ms file' >&2
        exit 1
    fi
    ms=$(<"$trace/ms")
    printf '%s\n' "$ms"
    exit 0
fi
if [ "$*" = '-e const s = require("net").createServer(); s.listen(0, "127.0.0.1", () => {{ console.log(s.address().port); s.close(); }});' ]; then
    echo port >> "$trace/ports"
    echo $((32123 + $(/usr/bin/wc -l < "$trace/ports")))
    exit 0
fi
printf '%s\n' "$*" >> "$trace/node_calls"
exec {real_node} "$@"
"#,
        real_node = shell_quote(&real_node.display().to_string()),
    );
    write_program(&machine.dir("bin/node"), node.as_bytes()).unwrap();

    write_program(
        &machine.dir("bin/vibe"),
        format!("#!/bin/sh\nprintf 'path-vibe %s\\n' \"$*\" >> {trace}/vibe_path\nexit 91\n")
            .as_bytes(),
    )
    .unwrap();
    machine.record_mktemp("mktemp_work");
}

fn npm_archive(machine: &Machine, scenario: NpmScenario) -> PathBuf {
    let (folder, name) = names();
    let native = machine.dir("made/native-vibe");
    let trace = machine.dir("calls").display().to_string();
    write_fake_vibe(&native, &package_version(), &VibeTrace::Embedded(&trace));
    let mut files: Vec<(String, PathBuf)> = vec![(format!("{folder}/vibe"), native)];
    if !matches!(scenario, NpmScenario::MissingLicences) {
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

struct Case {
    machine: Machine,
    ran: Ran,
}

fn is_usage(ran: &Ran) -> bool {
    ran.code == Some(2) || ran.said().to_ascii_lowercase().contains("usage")
}

fn process_alive(pid: &str) -> bool {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid]);
    run(command, Duration::from_secs(5)).ok()
}

fn assert_pids_gone(pids: &[String]) {
    wait::until(
        format!("no leftover fake server process among {pids:?}"),
        Duration::from_secs(5),
        Duration::from_millis(20),
        || pids.iter().all(|pid| !process_alive(pid)).then_some(()),
    );
}

fn assert_cleanup(machine: &Machine, ran: &Ran) {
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
    assert_eq!(
        names_in(&machine.dir("archives")).len(),
        1,
        "expected nothing unpacked beside the archive\n{}",
        ran.describe()
    );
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

fn run_case(scenario: NpmScenario) -> Case {
    let machine = Machine::new();
    let sentinels = NpmSentinels::new(&machine);
    write_npm_fixture(&machine, &sentinels, scenario);
    let archive = npm_archive(&machine, scenario);
    let mut env = sentinels.env();
    if matches!(scenario, NpmScenario::InstallDirCdFailure) {
        env.push((
            "BASH_ENV",
            machine.dir("fixture/cd-failure.bash").display().to_string(),
        ));
    }
    let ran = machine.try_tool_with(&archive, &["--npm"], NPM_TIMEOUT, &env);
    let pids = machine.calls("pids");
    match scenario {
        NpmScenario::Working => {
            assert!(
                !pids.is_empty(),
                "expected the fake server to record its PID for the cleanup check\n{}",
                ran.describe()
            );
            assert_pids_gone(&pids);
        }
        _ => assert!(
            pids.is_empty(),
            "expected no fake server before project creation, saw {pids:?}\n{}",
            ran.describe()
        ),
    }
    assert_cleanup(&machine, &ran);
    sentinels.assert_untouched(&ran);
    if matches!(scenario, NpmScenario::Working) {
        ran.expect_ok();
    } else {
        assert!(
            ran.code.is_some_and(|code| code != 0),
            "expected try-tool.sh --npm to fail (an exit code other than 0)\n{}",
            ran.describe()
        );
        assert!(
            !is_usage(&ran),
            "expected the intended --npm failure, not a usage refusal\n{}",
            ran.describe()
        );
        assert!(
            !ran.said().trim().is_empty(),
            "expected the --npm failure to say why\n{}",
            ran.describe()
        );
        assert!(
            machine.calls("vibe_path").is_empty(),
            "expected never to call a vibe on PATH\n{}",
            ran.describe()
        );
        let non_version: Vec<(String, String)> = native_calls(&machine)
            .into_iter()
            .filter(|(_, args)| args.trim() != "--version")
            .collect();
        assert!(
            non_version.is_empty(),
            "expected no tool command before the --npm failure, saw {non_version:?}\n{}",
            ran.describe()
        );
        assert!(
            !machine
                .calls("npm_events")
                .iter()
                .any(|event| event == "project"),
            "expected no Application project npm install before the --npm failure\n{}",
            ran.describe()
        );
    }
    Case { machine, ran }
}

fn assert_private_npm_events(events: &[String], ran: &Ran) {
    assert!(
        events.iter().any(|event| event == "pack"),
        "expected pack.mjs to invoke npm pack, events were {events:?}\n{}",
        ran.describe()
    );
    let installs: Vec<&String> = events
        .iter()
        .filter(|event| event.starts_with("install"))
        .collect();
    assert_eq!(
        installs.len(),
        1,
        "expected exactly one private npm install, got {events:?}\n{}",
        ran.describe()
    );
    assert_eq!(
        installs[0],
        "install-both",
        "expected the one private npm install to name both local tarballs together, got {events:?}\n{}",
        ran.describe()
    );
    assert!(
        events.iter().any(|event| event == "project"),
        "expected the Application project's npm install to go through the project flow\n{}",
        ran.describe()
    );
    assert!(
        !events.iter().any(|event| event == "isolation-failed"),
        "expected the private npm isolation and flag checks to pass\n{}",
        ran.describe()
    );
}

fn installed_native_package() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "tool-linux-x64",
        ("macos", "aarch64") => "tool-darwin-arm64",
        ("windows", "x86_64") => "tool-win32-x64",
        (os, arch) => panic!("unsupported host {os}-{arch} for the npm tool rehearsal"),
    }
}

#[test]
fn npm_rehearsal_runs_every_tool_command_through_the_installed_launcher() {
    let case = run_case(NpmScenario::Working);
    let events = case.machine.calls("npm_events");
    assert_private_npm_events(&events, &case.ran);
    assert!(
        case.machine
            .calls("node_calls")
            .iter()
            .any(|line| line.contains("pack.mjs")),
        "expected pack.mjs to run through Node\n{}",
        case.ran.describe()
    );

    let native = native_calls(&case.machine);
    let version = package_version();
    let archive_folder = format!("vibe-{version}-{TARGET}");
    let installed_prefix = format!("node_modules/@vibe-local/{}/", installed_native_package());
    assert!(
        native
            .iter()
            .any(|(path, args)| args.trim() == "--version" && !path.contains(&installed_prefix)),
        "expected the archive's own vibe to be asked its version first: {native:?}\n{}",
        case.ran.describe()
    );
    assert!(
        native
            .iter()
            .any(|(path, args)| args.trim() == "--version" && path.contains(&installed_prefix)),
        "expected the installed launcher to be asked its version: {native:?}\n{}",
        case.ran.describe()
    );
    for command in ["new", "request", "serve", "sign-in", "check"] {
        let calls: Vec<&(String, String)> = native
            .iter()
            .filter(|(_, args)| args.split_whitespace().next() == Some(command))
            .collect();
        assert!(
            !calls.is_empty(),
            "expected the rehearsal to run `vibe {command}`: {native:?}\n{}",
            case.ran.describe()
        );
        for (path, args) in calls {
            assert!(
                path.contains(&installed_prefix),
                "expected `vibe {command}` to run through the installed native package, got {path} ({args})\n{}",
                case.ran.describe()
            );
            assert!(
                !path.contains(&archive_folder),
                "expected `vibe {command}` not to fall back to the archive executable {path}\n{}",
                case.ran.describe()
            );
        }
    }
    let installed_calls = native
        .iter()
        .filter(|(path, _)| path.contains(&installed_prefix))
        .count();
    let launcher_calls = case
        .machine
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
        case.ran.describe()
    );
    assert!(
        case.machine.calls("vibe_path").is_empty(),
        "expected no fallback to a vibe on PATH"
    );
    assert_eq!(case.machine.calls("events"), ["probe", "sign-in", "check"]);
    assert_eq!(case.machine.calls("server"), ["stopped"]);
    let pg = case.machine.calls("pg");
    assert!(
        pg.last().is_some_and(|args| args.contains("stop")),
        "expected Postgres to be stopped: {pg:?}\n{}",
        case.ran.describe()
    );
}

#[test]
fn npm_packing_failure_is_refused_before_project_creation() {
    let case = run_case(NpmScenario::MissingLicences);
    let events = case.machine.calls("npm_events");
    assert!(
        events.iter().all(|event| !event.starts_with("install")),
        "expected no private installation after packing failed: {events:?}\n{}",
        case.ran.describe()
    );
    let said = case.ran.said().to_ascii_lowercase();
    assert!(
        said.contains("license") || said.contains("missing"),
        "expected packing to refuse the missing licence files\n{}",
        case.ran.describe()
    );
}

#[test]
fn npm_install_failure_is_refused_before_project_creation() {
    let case = run_case(NpmScenario::InstallFailure);
    let events = case.machine.calls("npm_events");
    assert!(
        events.iter().any(|event| event == "install-failed"),
        "expected the private npm installation to be reached and fail: {events:?}\n{}",
        case.ran.describe()
    );
    let said = case.ran.said().to_ascii_lowercase();
    assert!(
        said.contains("install") || said.contains("npm") || said.contains("vibe-test"),
        "expected the refusal to say the private npm installation failed\n{}",
        case.ran.describe()
    );
}

#[test]
fn installed_launcher_version_failure_is_refused_before_project_creation() {
    let case = run_case(NpmScenario::VersionMismatch);
    assert_eq!(
        case.machine.calls("mismatch_served"),
        ["served"],
        "expected the installed launcher version check to run and see the wrong version\n{}",
        case.ran.describe()
    );
    let installed_version = native_calls(&case.machine).into_iter().any(|(path, args)| {
        path.contains("node_modules/@vibe-local/") && args.trim() == "--version"
    });
    assert!(
        installed_version,
        "expected the installed launcher to be asked its version\n{}",
        case.ran.describe()
    );
    let said = case.ran.said().to_ascii_lowercase();
    assert!(
        said.contains("version") || case.ran.said().contains("0.0.0-blackbox"),
        "expected the refusal to say the installed launcher's version was wrong\n{}",
        case.ran.describe()
    );
}

#[test]
fn failed_private_install_directory_cd_does_not_run_npm_in_repository() {
    let case = run_case(NpmScenario::InstallDirCdFailure);
    let cd_events = case.machine.calls("cd_events");
    let npm_events = case.machine.calls("npm_events");
    assert!(
        cd_events.iter().any(|event| event == "cd-refused"),
        "expected the private install directory cd to be refused: {cd_events:?}\n{}",
        case.ran.describe()
    );
    assert!(
        npm_events.iter().all(|event| !event.starts_with("install")),
        "expected no private npm install attempt after the install-directory cd failed: {npm_events:?}\n{}",
        case.ran.describe()
    );
    assert!(
        !npm_events.iter().any(|event| event == "isolation-failed"),
        "expected the packing step not to fail its isolation checks\n{}",
        case.ran.describe()
    );

    let missing = run_case(NpmScenario::MissingMode);
    let missing_events = missing.machine.calls("npm_events");
    assert!(
        missing_events
            .iter()
            .any(|event| event == "scenario-missing"),
        "expected a missing npm_mode file to fail explicitly, events were {missing_events:?}\n{}",
        missing.ran.describe()
    );
    assert!(
        missing_events
            .iter()
            .all(|event| event != "pack" && !event.starts_with("install")),
        "expected a missing npm_mode file to stop before any real npm ran, events were {missing_events:?}\n{}",
        missing.ran.describe()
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
