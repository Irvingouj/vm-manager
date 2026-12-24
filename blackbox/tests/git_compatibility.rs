//! Deployment against older installations and local Git executables.
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

use blackbox::deploy::{
    BUILDERS, Deployed, commit_all, deploy, deploy_project, deploy_with_env, git_binary, git_ok,
    head, path_without_git, signed_in,
};
use blackbox::http::{Acceptor, Request, read_head_lossy};
use blackbox::people::dana;
use blackbox::tls::requests;
use blackbox::tool::{Machine, refs, set_mode, sign_in_args};
use blackbox::vm::vm;
use blackbox::{DOMAIN, Vm};

const APP: &str = "compat-board";
const APPROVED: &[&str] = &["--allow-source-upload"];

fn absent(vm: &Vm) {
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .get_application(APP)
        .expect_status(404);
}

#[test]
fn signed_in_resources_advertises_hosted_source() {
    let vm = vm();
    let response = vm
        .api_request("/v1/resources")
        .as_user(&dana().in_groups(&[BUILDERS]))
        .send();
    response.expect_status(200);
    assert_eq!(response.headers_named("vibe-source"), ["1"]);
}

#[test]
fn the_same_release_without_the_capability_never_receives_a_write_after_sign_in() {
    let vm = vm();
    let address = vm.address();
    let (seen, trace) = sync_channel(32);
    // Relay the real installation's version and sign-in. Strip just the
    // capability; reject and record any attempt to create or upload.
    let proxy = Acceptor::start(move |mut stream| {
        let timeout = Some(Duration::from_secs(5));
        stream.set_read_timeout(timeout).unwrap();
        stream.set_write_timeout(timeout).unwrap();
        let bytes = read_head_lossy(&mut stream);
        let incoming = requests(&bytes).remove(0);
        let mut words = incoming.line.split_whitespace();
        let method = words.next().unwrap();
        let path = words.next().unwrap();
        seen.try_send(format!("{method} {path}")).unwrap();
        if method != "GET" && (method, path) != ("POST", "/v1/tool-credentials") {
            return;
        }
        let mut request = Request::new(address, path, &format!("api.{DOMAIN}")).method(method);
        let mut length = 0;
        for (name, value) in incoming.headers {
            match name.to_ascii_lowercase().as_str() {
                "host" | "connection" => (),
                "content-length" => length = value.parse::<usize>().unwrap(),
                _ => request = request.header(&name, value),
            }
        }
        assert!(length <= 4096);
        let start = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let mut body = vec![0; length];
        (&bytes[start..])
            .chain(&mut stream)
            .read_exact(&mut body)
            .unwrap();
        let response = request.body(body).send();
        write!(stream, "HTTP/1.1 {} Reply\r\n", response.status).unwrap();
        for (name, value) in response.headers() {
            match name.to_ascii_lowercase().as_str() {
                "connection" | "content-length" | "transfer-encoding" => (),
                "vibe-source" if path == "/v1/resources" => (),
                _ => write!(stream, "{name}: {value}\r\n").unwrap(),
            }
        }
        write!(
            stream,
            "Connection: close\r\nContent-Length: {}\r\n\r\n",
            response.body().len()
        )
        .unwrap();
        stream.write_all(response.body()).unwrap();
    });
    let machine = Machine::new();
    let args = sign_in_args(proxy.address(), &dana().in_groups(&[BUILDERS]));
    machine.run(&refs(&args)).ok_text();
    let project = deploy_project("legacy-server", APP);
    let result = deploy(&machine, &project.dir, APPROVED);
    drop(proxy);
    let calls: Vec<_> = trace.into_iter().collect();
    assert!(
        calls.iter().any(|line| line == "GET /v1/resources"),
        "{calls:?}"
    );
    absent(&vm);
    assert!(
        calls
            .iter()
            .all(|line| line.starts_with("GET ") || line == "POST /v1/tool-credentials"),
        "{calls:?}"
    );
    let message = result.json_error(1, "source-unavailable").to_lowercase();
    assert!(
        message.contains("upgrade") && message.contains("installation"),
        "{message}"
    );
}

fn isolated_git(machine: &Machine, script: &str) -> String {
    let path = path_without_git(machine);
    let dir = Path::new(&path);
    symlink(git_binary(), dir.join("real-git")).unwrap();
    let shim = dir.join("git");
    fs::write(&shim, script).unwrap();
    set_mode(&shim, 0o700);
    path
}

#[test]
fn git_must_accept_the_option_even_if_it_reports_a_recent_version() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("legacy-git", APP);
    let path = path_without_git(&machine);
    deploy_with_env(&machine, &project.dir, APPROVED, &[("PATH", &path)])
        .json_error(1, "git-missing");
    absent(&vm);
    let path = isolated_git(
        &machine,
        r#"#!/bin/sh
for arg do
    case "$arg" in
        --no-lazy-fetch)
            : > "${0%/*}/probed"
            echo "unknown option: --no-lazy-fetch" >&2
            exit 129 ;;
    esac
done
exec "${0%/*}/real-git" "$@"
"#,
    );
    let result = deploy_with_env(&machine, &project.dir, APPROVED, &[("PATH", &path)]);
    assert!(Path::new(&path).join("probed").is_file());
    absent(&vm);
    result.json_error(1, "git-too-old");
}

#[cfg(target_os = "linux")]
#[test]
fn no_git_runs_without_prlimit() {
    use blackbox::deploy::{DEPLOY_TIMEOUT, deploy_args, node_binary};
    use blackbox::program::{run_to_exit, vm_binary};
    use std::process::Command;

    // Construct a fresh root with no /usr/bin/prlimit. Mount only into
    // that root, in an unprivileged private namespace as in local_offline.
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("no-prlimit", APP);
    let root = machine.root().join("root");
    fs::create_dir(&root).unwrap();
    let git = machine.root().join("git");
    fs::write(
        &git,
        "#!/bin/sh\n: > /home/ran-git\nexec /bin/real-git \"$@\"\n",
    )
    .unwrap();
    set_mode(&git, 0o700);
    let mut command = Command::new("unshare");
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin")
        .current_dir(&root)
        .args(["-rm", "--propagation", "private", "sh", "-ec"])
        .arg(
            r#"
mkdir -p bin dev home config project tmp usr/bin
for lib in /lib /lib64 /usr/lib /usr/lib64; do
    if [ -d "$lib" ]; then
        mkdir -p ".$lib"
        mount --bind "$lib" ".$lib"
    fi
done
touch bin/sh bin/vibe bin/git bin/real-git bin/node dev/null dev/urandom
mount --bind /bin/sh bin/sh
mount --bind "$1" bin/vibe
mount --bind "$2" bin/node
mount --bind ../git bin/git
mount --bind "$4" bin/real-git
mount --bind /dev/null dev/null
mount --bind /dev/urandom dev/urandom
mount --bind ../home home
mount --bind ../config config
mount --bind "$3" project
shift 4
HOME=/home XDG_CONFIG_HOME=/config exec chroot . /bin/vibe "$@"
"#,
        )
        .arg("without-prlimit")
        .arg(vm_binary())
        .arg(node_binary())
        .arg(&project.dir)
        .arg(git_binary())
        .args(deploy_args("/project", APPROVED));
    let result = run_to_exit(command, DEPLOY_TIMEOUT).unwrap();
    assert_eq!(
        result.status.and_then(|s| s.code()),
        Some(1),
        "{}",
        result.stderr
    );
    let body: serde_json::Value = serde_json::from_str(&result.stdout)
        .unwrap_or_else(|e| panic!("expected a deployment refusal: {e}; {}", result.stderr));
    assert_eq!(body["error"]["reason"], "prlimit-missing", "{body}");
    assert!(!machine.home().join("ran-git").exists());
    absent(&vm);
}

const LIMIT: usize = 5 * 1024 * 1024;

// Deterministic, poorly compressible bytes; never more than one 5 MiB
// historical blob and 128 KiB of padding per candidate. Only the small
// padding changes between candidates. The historical blob is gone at HEAD.
fn history(dir: &Path, target: usize) {
    let mut state = 13_u32;
    let mut bytes = |count| -> Vec<u8> {
        (0..count)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect()
    };
    let past = dir.join("past.bin");
    fs::write(&past, bytes(LIMIT - 65536)).unwrap();
    commit_all(dir, "Archive");
    fs::remove_file(past).unwrap();
    commit_all(dir, "Remove archive");

    // A bundle of HEAD is a short textual header and a self-contained Git
    // pack. Disable delta search so similar trees are packed independently.
    // Measure the latter, including the pack header and checksum.
    let bundle = dir.join(".git/history.bundle");
    let pad = bytes(128 * 1024);
    let mut size = 62_000;
    for attempt in 0..64 {
        fs::write(dir.join("tail.bin"), &pad[..size]).unwrap();
        git_ok(dir, &["add", "tail.bin"]);
        git_ok(
            dir,
            &[
                "commit",
                "--amend",
                "-qm",
                &format!("Remove archive {attempt}"),
            ],
        );
        git_ok(
            dir,
            &[
                "-c",
                "pack.window=0",
                "bundle",
                "create",
                "--version=2",
                bundle.to_str().unwrap(),
                "HEAD",
            ],
        );
        let data = fs::read(&bundle).unwrap();
        let offset = data.windows(2).position(|w| w == b"\n\n").unwrap() + 2;
        assert!(data[offset..].starts_with(b"PACK"));
        let actual = data.len() - offset;
        if actual == target {
            return;
        }
        size = (size + target).checked_sub(actual).unwrap();
        assert!(size <= pad.len());
    }
    panic!("could not calibrate the compressed Git pack to {target} bytes");
}

fn deploy_history(target: usize) {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("pack-bound", APP);
    history(&project.dir, target);
    // Check the length of the actual pack emitted to the tool as well.
    // Even while red the output is bounded by this tiny local repository.
    let path = isolated_git(
        &machine,
        r#"#!/bin/sh
for arg do
    if [ "$arg" = pack-objects ]; then
        "${0%/*}/real-git" "$@" > "${0%/*}/pack" || exit $?
        exec /usr/bin/cat "${0%/*}/pack"
    fi
done
exec "${0%/*}/real-git" "$@"
"#,
    );
    let result = deploy_with_env(&machine, &project.dir, APPROVED, &[("PATH", &path)]);
    let actual = fs::metadata(Path::new(&path).join("pack")).unwrap().len();
    assert_eq!(actual, u64::try_from(target).unwrap());
    if target == LIMIT {
        assert_eq!(Deployed::of(&result).git_commit, head(&project.dir));
    } else {
        absent(&vm);
        result.expect_code(1);
        assert!(result.json()["error"]["reason"].is_string());
    }
}

#[test]
fn a_five_mib_pack_deploys() {
    deploy_history(LIMIT);
}

#[test]
fn one_extra_byte_of_history_stops_deployment_before_creation() {
    deploy_history(LIMIT + 1);
}
