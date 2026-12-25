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

/// A test-only marker standing for an inherited npm credential. Never
/// printed: the wrappers record only whether it reached a child.
const SENTINEL: &str = "vibe-blackbox-npm-credential-sentinel";

/// The network-free, non-matching npm configuration used as a sentinel;
/// it contains only fixture values and a fake registry.
const SENTINEL_NPMRC: &str = "registry=http://registry.example.invalid/\n//registry.example.invalid/:_authToken=vibe-blackbox-npm-credential-sentinel\n";

#[derive(Clone, Copy, Debug)]
enum NpmScenario {
    Working,
    MissingLicences,
    InstallFailure,
    VersionMismatch,
    InstallDirCdFailure,
}

/// The outer environment's npm settings and sentinel credentials. The
/// wrappers never print their values; they record only whether a child
/// inherited them.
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

fn write_bash_env(machine: &Machine) {
    let fixture = machine.dir("fixture");
    fs::create_dir_all(&fixture).unwrap();
    fs::write(
        fixture.join("cd-failure.bash"),
        r#"cd() {
    local last=""
    for arg in "$@"; do
        last="$arg"
    done
    case "$last" in
        */npm-install|*/npm-install/|npm-install|npm-install/) return 1 ;;
    esac
    builtin cd "$@"
}
"#,
    )
    .unwrap();
}

fn write_npm_fixture(machine: &Machine, sentinels: &NpmSentinels, scenario: NpmScenario) {
    let version = package_version();
    write_rehearsal_tools(machine, &version, "ready");
    let mismatch = match scenario {
        NpmScenario::VersionMismatch => "yes\n",
        _ => "no\n",
    };
    fs::write(machine.dir("calls/mismatch"), mismatch).unwrap();
    let npm_mode = match scenario {
        NpmScenario::InstallFailure => "fail-install\n",
        NpmScenario::InstallDirCdFailure => "cd-failure\n",
        _ => "working\n",
    };
    fs::write(machine.dir("calls/npm_mode"), npm_mode).unwrap();
    if matches!(scenario, NpmScenario::InstallDirCdFailure) {
        write_bash_env(machine);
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
mode=$(/usr/bin/cat "$trace/npm_mode" 2>/dev/null || echo working)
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
case " $* " in
    *".tgz"*)
        if [ "$ignore" != yes ]; then
            echo 'npm wrapper: private npm install did not disable lifecycle scripts' >&2
            exit 26
        fi
        if [ "$mode" = cd-failure ]; then
            printf '%s\t%s\n' "$PWD" "$*" >> "$trace/npm_install_attempts"
            echo 'vibe-test: private npm install intercepted after cd failure' >&2
            exit 23
        fi
        if [ "$mode" = fail-install ]; then
            printf 'install-failed\n' >> "$trace/npm_observed"
            echo 'vibe-test: npm install failed by fixture' >&2
            exit 23
        fi ;;
esac
# The packing step runs in the work folder and needs real `npm pack`; every
# private install is intercepted above and never reaches real npm.
exec {real_npm} "$@"
"#,
        real_npm = shell_quote(&real_npm.display().to_string()),
    );
    write_program(&machine.dir("bin/npm"), npm.as_bytes()).unwrap();

    let node = format!(
        r#"#!/bin/bash
trace={trace}
if [ "$*" = '-p (process.hrtime.bigint() / 1000000n).toString()' ]; then
    /usr/bin/cat "$trace/ms"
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
    write_fake_vibe(&native, &package_version(), VibeTrace::Embedded(&trace));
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

fn setup_npm(scenario: NpmScenario) -> (Machine, NpmSentinels, PathBuf) {
    let machine = Machine::new();
    let sentinels = NpmSentinels::new(&machine);
    write_npm_fixture(&machine, &sentinels, scenario);
    let archive = npm_archive(&machine, scenario);
    (machine, sentinels, archive)
}

fn run_npm(
    machine: &Machine,
    sentinels: &NpmSentinels,
    archive: &Path,
    scenario: NpmScenario,
) -> Ran {
    let mut env = sentinels.env();
    if matches!(scenario, NpmScenario::InstallDirCdFailure) {
        env.push((
            "BASH_ENV",
            machine.dir("fixture/cd-failure.bash").display().to_string(),
        ));
    }
    machine.try_tool_with(archive, &["--npm"], NPM_TIMEOUT, &env)
}

struct NativeCall {
    path: String,
    args: String,
}

impl NativeCall {
    fn command(&self) -> Option<&str> {
        self.args.split_whitespace().next()
    }

    fn is_version(&self) -> bool {
        self.args.trim() == "--version"
    }
}

struct NpmCall {
    args: String,
    flags: String,
}

impl NpmCall {
    fn is_install(&self) -> bool {
        self.args.split_whitespace().any(|word| word == "install") || self.args.contains(".tgz")
    }

    fn is_pack(&self) -> bool {
        self.args.split_whitespace().any(|word| word == "pack")
    }

    fn offline(&self) -> bool {
        self.flags.contains("offline=yes")
    }

    fn ignores_scripts(&self) -> bool {
        self.flags.contains("ignore=yes")
    }

    fn disposable_home(&self) -> bool {
        self.flags.contains("home_set=yes")
            && self.flags.contains("home_outer=no")
            && self.flags.contains("home_under_outer=no")
    }
}

struct InstallAttempt {
    cwd: String,
    args: String,
}

struct Observed {
    private: Vec<NpmCall>,
    config_inherited: Vec<String>,
    credential_leaks: Vec<String>,
    project_calls: Vec<String>,
    node_calls: Vec<String>,
    native: Vec<NativeCall>,
    events: Vec<String>,
    server: Vec<String>,
    pg: Vec<String>,
    pids: Vec<String>,
    path_vibe: Vec<String>,
    install_attempts: Vec<InstallAttempt>,
    install_failed: bool,
    mismatch_served: bool,
}

impl Observed {
    fn read(machine: &Machine) -> Self {
        let call_lines = machine.calls("npm_private");
        let flag_lines = machine.calls("npm_flags");
        assert_eq!(
            call_lines.len(),
            flag_lines.len(),
            "the fixture expected one flag record per private npm call"
        );
        let private = call_lines
            .into_iter()
            .zip(flag_lines)
            .map(|(line, flags)| NpmCall {
                args: line
                    .strip_prefix("call ")
                    .unwrap_or_else(|| panic!("unexpected private npm trace line: {line}"))
                    .to_owned(),
                flags,
            })
            .collect();
        let install_attempts = machine
            .calls("npm_install_attempts")
            .into_iter()
            .filter_map(|line| {
                line.split_once('\t').map(|(cwd, args)| InstallAttempt {
                    cwd: cwd.to_owned(),
                    args: args.to_owned(),
                })
            })
            .collect();
        let native = machine
            .calls("native")
            .into_iter()
            .filter_map(|line| {
                line.split_once('\t').map(|(path, args)| NativeCall {
                    path: path.to_owned(),
                    args: args.to_owned(),
                })
            })
            .collect();
        Self {
            private,
            config_inherited: machine
                .calls("npm_config")
                .into_iter()
                .filter(|line| line.ends_with("=outer"))
                .collect(),
            credential_leaks: machine.calls("npm_leaks"),
            project_calls: machine.calls("npm_project"),
            node_calls: machine.calls("node_calls"),
            native,
            events: machine.calls("events"),
            server: machine.calls("server"),
            pg: machine.calls("pg"),
            pids: machine.calls("pids"),
            path_vibe: machine.calls("vibe_path"),
            install_attempts,
            install_failed: machine
                .calls("npm_observed")
                .iter()
                .any(|line| line == "install-failed"),
            mismatch_served: machine
                .calls("mismatch_served")
                .iter()
                .any(|line| line == "served"),
        }
    }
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

fn assert_npm_cleanup(machine: &Machine, ran: &Ran, seen: &Observed, scenario: NpmScenario) {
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
    match scenario {
        NpmScenario::Working => {
            assert!(
                !seen.pids.is_empty(),
                "expected the fake server to record its PID for the cleanup check\n{}",
                ran.describe()
            );
            assert_pids_gone(&seen.pids);
        }
        _ => assert!(
            seen.pids.is_empty(),
            "expected no fake server before project creation, saw {:?}\n{}",
            seen.pids,
            ran.describe()
        ),
    }
}

fn assert_npm_refused(
    machine: &Machine,
    ran: &Ran,
    seen: &Observed,
    sentinels: &NpmSentinels,
    scenario: NpmScenario,
) {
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
    assert!(
        seen.path_vibe.is_empty(),
        "expected never to call a vibe on PATH, it was called as {:?}\n{}",
        seen.path_vibe,
        ran.describe()
    );
    let non_version: Vec<&NativeCall> = seen.native.iter().filter(|c| !c.is_version()).collect();
    assert!(
        non_version.is_empty(),
        "expected no tool command (such as `vibe new`) before the --npm failure, saw {:?}\n{}",
        non_version
            .iter()
            .map(|c| format!("{} {}", c.path, c.args))
            .collect::<Vec<_>>(),
        ran.describe()
    );
    assert!(
        seen.project_calls.is_empty(),
        "expected no Application project npm install before the --npm failure\n{}",
        ran.describe()
    );
    assert_npm_cleanup(machine, ran, seen, scenario);
    sentinels.assert_untouched(ran);
}

fn assert_private_npm_isolation(seen: &Observed, ran: &Ran) {
    let packs: Vec<&NpmCall> = seen.private.iter().filter(|call| call.is_pack()).collect();
    assert!(
        !packs.is_empty(),
        "expected pack.mjs to invoke npm pack, private npm calls were {:?}\n{}",
        seen.private
            .iter()
            .map(|call| &call.args)
            .collect::<Vec<_>>(),
        ran.describe()
    );
    let installs: Vec<&NpmCall> = seen
        .private
        .iter()
        .filter(|call| call.is_install())
        .collect();
    assert_eq!(
        installs.len(),
        1,
        "expected exactly one private npm install of both local tarballs together, saw {:?}\n{}",
        installs.iter().map(|call| &call.args).collect::<Vec<_>>(),
        ran.describe()
    );
    let install = installs[0];
    assert!(
        install.args.contains("tool.tgz") && install.args.contains("native.tgz"),
        "expected the one private npm install to name both local tarballs together, got {}\n{}",
        install.args,
        ran.describe()
    );
    assert!(
        seen.private
            .iter()
            .filter(|call| !call.is_install())
            .all(|call| !call.args.contains(".tgz")),
        "expected no additional private tarball installation\n{}",
        ran.describe()
    );
    assert!(
        seen.private.iter().all(NpmCall::offline),
        "expected every private npm call to be offline\n{}",
        ran.describe()
    );
    assert!(
        seen.private.iter().all(NpmCall::disposable_home),
        "expected every private npm call to get a disposable HOME\n{}",
        ran.describe()
    );
    assert!(
        install.ignores_scripts(),
        "expected the private npm install to disable lifecycle scripts\n{}",
        ran.describe()
    );
    assert!(
        seen.credential_leaks.is_empty(),
        "expected no inherited npm credential to reach private npm\n{}",
        ran.describe()
    );
    assert!(
        seen.config_inherited.is_empty(),
        "expected no inherited npm configuration to reach private npm, saw {:?}\n{}",
        seen.config_inherited,
        ran.describe()
    );
    assert!(
        seen.node_calls.iter().any(|line| line.contains("pack.mjs")),
        "expected pack.mjs to run through Node, node calls were {:?}\n{}",
        seen.node_calls,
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
    let (machine, sentinels, archive) = setup_npm(NpmScenario::Working);
    let ran = run_npm(&machine, &sentinels, &archive, NpmScenario::Working);
    ran.expect_ok();
    let seen = Observed::read(&machine);
    assert_private_npm_isolation(&seen, &ran);
    assert_npm_cleanup(&machine, &ran, &seen, NpmScenario::Working);
    sentinels.assert_untouched(&ran);
    assert!(
        !seen.project_calls.is_empty(),
        "expected the Application project's npm install to go through the project flow\n{}",
        ran.describe()
    );

    let version = package_version();
    let archive_folder = format!("vibe-{version}-{TARGET}");
    let installed_prefix = format!("node_modules/@vibe-local/{}/", installed_native_package());
    assert!(
        seen.native
            .iter()
            .any(|call| call.is_version() && !call.path.contains(&installed_prefix)),
        "expected the archive's own vibe to be asked its version first: {:?}\n{}",
        seen.native
            .iter()
            .map(|c| format!("{} {}", c.path, c.args))
            .collect::<Vec<_>>(),
        ran.describe()
    );
    assert!(
        seen.native
            .iter()
            .any(|call| call.is_version() && call.path.contains(&installed_prefix)),
        "expected the installed launcher to be asked its version: {:?}\n{}",
        seen.native
            .iter()
            .map(|c| format!("{} {}", c.path, c.args))
            .collect::<Vec<_>>(),
        ran.describe()
    );
    for command in ["new", "request", "serve", "sign-in", "check"] {
        let calls: Vec<&NativeCall> = seen
            .native
            .iter()
            .filter(|call| call.command() == Some(command))
            .collect();
        assert!(
            !calls.is_empty(),
            "expected the rehearsal to run `vibe {command}`: {:?}\n{}",
            seen.native
                .iter()
                .map(|c| format!("{} {}", c.path, c.args))
                .collect::<Vec<_>>(),
            ran.describe()
        );
        for call in calls {
            assert!(
                call.path.contains(&installed_prefix),
                "expected `vibe {command}` to run through the installed native package, got {} ({})\n{}",
                call.path,
                call.args,
                ran.describe()
            );
            assert!(
                !call.path.contains(&archive_folder),
                "expected `vibe {command}` not to fall back to the archive executable {}\n{}",
                call.path,
                ran.describe()
            );
        }
    }
    let installed_calls = seen
        .native
        .iter()
        .filter(|call| call.path.contains(&installed_prefix))
        .count();
    let launcher_calls = seen
        .node_calls
        .iter()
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
        seen.path_vibe.is_empty(),
        "expected no fallback to a vibe on PATH"
    );
    assert_eq!(seen.events, ["probe", "sign-in", "check"]);
    assert_eq!(seen.server, ["stopped"]);
    assert!(
        seen.pg.last().is_some_and(|args| args.contains("stop")),
        "expected Postgres to be stopped: {:?}\n{}",
        seen.pg,
        ran.describe()
    );
}

#[test]
fn npm_packing_failure_is_refused_before_project_creation() {
    let (machine, sentinels, archive) = setup_npm(NpmScenario::MissingLicences);
    let ran = run_npm(&machine, &sentinels, &archive, NpmScenario::MissingLicences);
    let seen = Observed::read(&machine);
    assert_npm_refused(
        &machine,
        &ran,
        &seen,
        &sentinels,
        NpmScenario::MissingLicences,
    );
    let said = ran.said().to_ascii_lowercase();
    assert!(
        said.contains("license") || said.contains("missing"),
        "expected packing to refuse the missing licence files\n{}",
        ran.describe()
    );
    assert!(
        seen.private.iter().all(|call| !call.is_install()),
        "expected no private installation after packing failed: {:?}\n{}",
        seen.private.iter().map(|c| &c.args).collect::<Vec<_>>(),
        ran.describe()
    );
}

#[test]
fn npm_install_failure_is_refused_before_project_creation() {
    let (machine, sentinels, archive) = setup_npm(NpmScenario::InstallFailure);
    let ran = run_npm(&machine, &sentinels, &archive, NpmScenario::InstallFailure);
    let seen = Observed::read(&machine);
    assert_npm_refused(
        &machine,
        &ran,
        &seen,
        &sentinels,
        NpmScenario::InstallFailure,
    );
    assert!(
        seen.install_failed,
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
    let (machine, sentinels, archive) = setup_npm(NpmScenario::VersionMismatch);
    let ran = run_npm(&machine, &sentinels, &archive, NpmScenario::VersionMismatch);
    let seen = Observed::read(&machine);
    assert_npm_refused(
        &machine,
        &ran,
        &seen,
        &sentinels,
        NpmScenario::VersionMismatch,
    );
    assert!(
        seen.mismatch_served,
        "expected the installed launcher version check to run and see the wrong version\n{}",
        ran.describe()
    );
    let installed_version = seen
        .native
        .iter()
        .any(|call| call.path.contains("node_modules/@vibe-local/") && call.is_version());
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
fn failed_private_install_directory_cd_does_not_run_npm_in_repository() {
    let (machine, sentinels, archive) = setup_npm(NpmScenario::InstallDirCdFailure);
    let ran = run_npm(
        &machine,
        &sentinels,
        &archive,
        NpmScenario::InstallDirCdFailure,
    );
    let seen = Observed::read(&machine);
    assert_npm_refused(
        &machine,
        &ran,
        &seen,
        &sentinels,
        NpmScenario::InstallDirCdFailure,
    );
    let root = repository_root().display().to_string();
    let attempts: Vec<String> = seen
        .install_attempts
        .iter()
        .map(|attempt| format!("npm {} in {}", attempt.args, attempt.cwd))
        .collect();
    assert!(
        !seen
            .install_attempts
            .iter()
            .any(|attempt| attempt.cwd == root),
        "expected npm never to be invoked from the repository root after the private install directory cd failed; saw {attempts:?}\n{}",
        ran.describe()
    );
    assert!(
        seen.install_attempts.is_empty(),
        "expected no private npm invocation after the install-directory cd failed; saw {attempts:?}\n{}",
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
