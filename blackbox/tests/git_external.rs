//! External Git (#201). Only disposable repositories and loopback listeners.
//! Git itself unpacks and checks the objects; the proxy controls reply loss.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use blackbox::admin::{self, create_when_free, delete, expire_and_restart, platform_sql, restore};
use blackbox::deploy::{
    BUILDERS, DEPLOY_TIMEOUT, DataLossAtDeploy, commit_all, deploy_project, git, git_binary,
    git_ok, hand_written, head, notes_project, signed_in, versions_of,
};
use blackbox::outbound::{Origin, Reply, Seen, Wire};
use blackbox::people::{alice, dana};
use blackbox::program::{Finished, run_to_exit};
use blackbox::sdk::TempProject;
use blackbox::sharing::{add, contributors_ok, remove, share_ok, user};
use blackbox::tls::{Authority, Files, Front};
use blackbox::tool::{Machine, Run, set_mode, signed_in_as};
use blackbox::{Vm, VmOptions};
use serde_json::{Value, json};

const APP: &str = "board";
const TOKEN: &str = "external-test-only-3cfM19jWVx7Bq2";
const BINDINGS: &str = "VIBE_GIT_BINDINGS";
const UPLOAD: &str = "--allow-source-upload";
const LOSS: &str = "--allow-data-loss";
const WAIT: Duration = Duration::from_secs(15);
const REPO: &str = "team/board.git";

fn reference(sha: &str) -> String {
    format!("refs/heads/vibe/{sha}")
}

#[derive(Clone, Copy)]
enum Answer {
    Normal,
    Reject,
    DisconnectBefore,
    DisconnectAfter,
    HideAfter,
}

// Only these fixed CGI routes can reach Git. No request header, credential,
// URL component or client-supplied path becomes a process argument.
fn backend(root: &Path, request: &Seen) -> Reply {
    let (path, query) = match (request.method.as_str(), request.target.as_str()) {
        ("GET", "/team/board.git/info/refs?service=git-receive-pack") => {
            ("/team/board.git/info/refs", "service=git-receive-pack")
        }
        ("GET", "/team/board.git/info/refs?service=git-upload-pack") => {
            ("/team/board.git/info/refs", "service=git-upload-pack")
        }
        ("POST", "/team/board.git/git-receive-pack")
            if request.header("content-type") == Some("application/x-git-receive-pack-request") =>
        {
            ("/team/board.git/git-receive-pack", "")
        }
        ("POST", "/team/board.git/git-upload-pack")
            if request.header("content-type") == Some("application/x-git-upload-pack-request") =>
        {
            ("/team/board.git/git-upload-pack", "")
        }
        _ => return Reply::new(404),
    };
    if !request.body_complete || request.body_len != u64::try_from(request.body_head.len()).unwrap()
    {
        return Reply::new(413);
    }
    // Origin keeps at most 1 MiB per body; a larger body is refused above.
    // The script lock serializes this one scratch file. Read Git's CGI output
    // through the harness's bounded raw-byte runner so binary pack data in an
    // upload-pack response is never decoded as UTF-8 or truncated silently.
    let input = root.join("rpc");
    fs::write(&input, &request.body_head).unwrap();
    let mut cgi = Command::new(git_binary());
    cgi.env_clear()
        .current_dir(root)
        .args(["-c", "core.hooksPath=/dev/null", "http-backend"])
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REMOTE_USER", "fixture")
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("REQUEST_METHOD", &request.method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env(
            "CONTENT_TYPE",
            request.header("content-type").unwrap_or_default(),
        )
        .env("CONTENT_LENGTH", request.body_len.to_string());
    let result = blackbox::program::run_with_input_raw_stdout(
        cgi,
        fs::File::open(&input).unwrap().into(),
        WAIT,
    )
    .unwrap_or_else(|error| panic!("cannot run git http-backend: {error}"));
    assert!(
        result.status.is_some_and(|status| status.success()),
        "git http-backend exited unsuccessfully"
    );
    let stdout = result.stdout;
    let split = stdout
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("git http-backend output has no CGI header separator");
    let headers = String::from_utf8_lossy(stdout.get(..split).unwrap_or_default());
    let body = stdout.get(split + 4..).unwrap_or_default();
    let mime = headers
        .lines()
        .find_map(|line| line.strip_prefix("Content-Type: "))
        .unwrap();
    Reply::ok(body).header("content-type", mime)
}

struct CredentialOutput<'a> {
    stdout: &'a str,
    stderr: &'a str,
}

struct Remote {
    front: Front,
    origin: Origin,
    files: Files,
    url: String,
    bare: PathBuf,
}

impl Remote {
    fn new() -> Self {
        let files = Files::new();
        set_mode(files.dir(), 0o700);
        let ca = Authority::new("External Git test CA");
        files.authorities("ca.pem", &[&ca]);
        set_mode(&files.write("bearer", TOKEN.as_bytes()), 0o600);
        let origin = Origin::start_at([127, 0, 0, 1].into(), Wire::BehindFront);
        let front = Front::tls(
            &ca.issue(&["localhost"]),
            ([127, 0, 0, 1], origin.port()).into(),
        );
        let url = format!("https://localhost:{}/{REPO}", front.port());
        let bare = files.dir().join(REPO);
        git_ok(
            files.dir(),
            &["init", "--bare", "--template=", "-b", "main", REPO],
        );
        git_ok(&bare, &["config", "core.hooksPath", "/dev/null"]);
        let remote = Self {
            front,
            origin,
            files,
            url,
            bare,
        };
        remote.answer(Answer::Normal);
        remote
    }

    fn answer(&self, mode: Answer) {
        let root = self.files.dir().to_owned();
        let hidden = Mutex::new(false);
        self.origin.script(move |request| {
            let mut unavailable = hidden.lock().unwrap();
            if request.header_all("authorization") != [format!("Bearer {TOKEN}")] {
                return Reply::new(401);
            }
            if *unavailable {
                return Reply::new(503);
            }
            if request.method != "POST" {
                return backend(&root, request);
            }
            match mode {
                Answer::Reject => Reply::new(403).body(TOKEN.as_bytes()),
                Answer::DisconnectBefore => Reply::closes(),
                Answer::DisconnectAfter => {
                    let _reply = backend(&root, request);
                    Reply::closes()
                }
                Answer::HideAfter => {
                    let reply = backend(&root, request);
                    *unavailable = true;
                    reply
                }
                Answer::Normal => backend(&root, request),
            }
        });
    }

    fn binding(&self, id: i64) -> Value {
        json!({"application":APP,"application_id":id,"repository":self.url,
            "credential_file":self.files.dir().join("bearer")})
    }

    fn snapshot(&self, revision: i64, bindings: &Value) -> PathBuf {
        let path = self.files.write(
            "bindings.json",
            &serde_json::to_vec(&json!({"revision":revision,"bindings":bindings})).unwrap(),
        );
        set_mode(&path, 0o600);
        path
    }

    fn configure(&self, vm: &Vm, revision: i64, bindings: &Value) -> VmOptions {
        let path = self.snapshot(revision, bindings);
        vm.options()
            .clone()
            .platform(vm.platform())
            .env(BINDINGS, path.to_str().unwrap())
            .env(
                "VIBE_CA_FILE",
                self.files.dir().join("ca.pem").to_str().unwrap(),
            )
    }

    fn bind(&self, vm: Vm, revision: i64) -> Vm {
        let options = self.configure(&vm, revision, &json!([self.binding(id_of(&vm))]));
        drop(vm);
        Vm::start(&options)
    }

    fn refs(&self) -> String {
        git_ok(
            &self.bare,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        )
    }

    fn only(&self, sha: &str) {
        assert_eq!(self.refs(), format!("{sha} {}\n", reference(sha)));
        git_ok(&self.bare, &["fsck", "--strict"]);
    }

    fn posts(&self) -> usize {
        self.origin
            .requests()
            .iter()
            .filter(|r| r.method == "POST")
            .count()
    }

    fn verified(&self) {
        let requests = self.origin.requests();
        let post = requests
            .iter()
            .rposition(|r| r.method == "POST")
            .expect("no receive-pack");
        assert!(
            requests[post + 1..]
                .iter()
                .any(|r| r.method == "GET" && r.path() == "/team/board.git/info/refs"),
            "no fresh advertisement after receive-pack"
        );
    }

    fn check_credentials(
        &self,
        vm: &Vm,
        machine: &Machine,
        repos: &[&Path],
        outputs: &[CredentialOutput<'_>],
        extra: &[&str],
    ) {
        let platform = machine.kept_credential(vm);
        for connection in self.front.connections() {
            assert_eq!(connection.received_bytes, connection.received.len());
            assert!(
                !String::from_utf8_lossy(&connection.received).contains(&platform),
                "platform credential leaked in front TLS bytes"
            );
        }
        for request in self.origin.requests() {
            assert!(
                request.header_all("authorization") == [format!("Bearer {TOKEN}")],
                "external request did not carry the fixture bearer"
            );
            assert!(
                request.header("cookie").is_none(),
                "external request carried a cookie"
            );
            for (name, value) in &request.headers {
                assert!(
                    !value.contains(&platform),
                    "platform credential leaked in external request header {name}"
                );
            }
        }
        let lines = format!("{:?}", vm.lines());
        let recorded_args =
            fs::read_to_string(Path::new(vm.options().env_value("HOME").unwrap()).join("args"))
                .unwrap_or_default();
        let configs: Vec<String> = repos
            .iter()
            .map(|dir| git_ok(dir, &["config", "--local", "--list"]))
            .collect();
        let mut texts: Vec<&str> = vec![&lines, &recorded_args];
        texts.extend(configs.iter().map(String::as_str));
        for output in outputs {
            texts.push(output.stdout);
            texts.push(output.stderr);
        }
        texts.extend_from_slice(extra);
        for text in texts {
            assert!(
                !text.contains(TOKEN) && !text.contains(&platform),
                "credential leaked"
            );
        }
    }

    fn installation(&self) -> Vm {
        // Record short-lived Git arguments on both sides. No inherited
        // installation settings, helper configuration or proxy variables.
        let shim = self.files.write(
            "git",
            b"#!/bin/sh\n(ulimit -f 1024; printf '%s\\n' \"$@\" >> \"${0%/*}/args\") || exit 1\nexec \"${0%/*}/real\" \"$@\"\n",
        );
        set_mode(&shim, 0o700);
        std::os::unix::fs::symlink(git_binary(), self.files.dir().join("real")).unwrap();
        let path = format!("{}:/usr/bin:/bin", self.files.dir().display());
        let vm = Vm::start(
            &admin::options()
                .clear_environment()
                .env("HOME", self.files.dir().to_str().unwrap())
                .env("PATH", &path)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null"),
        );
        vm.api_as(&dana().in_groups(&[BUILDERS]))
            .create_application(APP)
            .expect_status(201);
        vm
    }
}

fn id_of(vm: &Vm) -> i64 {
    platform_sql(vm)
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap()
        .parse()
        .unwrap()
}

struct Builder<'a> {
    vm: &'a Vm,
    remote: &'a Remote,
    machine: Machine,
    dir: &'a Path,
}

impl<'a> Builder<'a> {
    fn new(vm: &'a Vm, remote: &'a Remote, project: &'a TempProject) -> Self {
        Self {
            vm,
            remote,
            machine: signed_in(vm),
            dir: &project.dir,
        }
    }

    fn run(&self, verb: &str, extra: &[&str]) -> Run {
        let mut args = vec![verb];
        if verb == "push" {
            args.push(APP);
        }
        args.extend(["--project", self.dir.to_str().unwrap(), "--json"]);
        args.extend_from_slice(extra);
        let run = self.machine.run_into_files(
            &args,
            &[
                ("PATH", self.vm.options().env_value("PATH").unwrap()),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
            ],
            DEPLOY_TIMEOUT,
        );
        self.remote.check_credentials(
            self.vm,
            &self.machine,
            &[self.dir],
            &[CredentialOutput {
                stdout: &run.stdout,
                stderr: &run.stderr,
            }],
            &[],
        );
        run
    }

    fn ask(&self, verb: &str, flags: &[&str]) -> String {
        let before = self.remote.front.accepted();
        let run = self.run(verb, flags);
        let message = run.json_error(3, "source-upload-confirmation-required");
        assert!(
            message.contains(&self.remote.url) && message.contains(&head(self.dir)),
            "{message}"
        );
        let words = message.to_lowercase();
        for word in [APP, "histor", "delet", "project", "read", "builder", "ask"] {
            assert!(words.contains(word), "missing {word}: {message}");
        }
        let confirmation = run.json()["error"]["confirmation"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!confirmation.is_empty());
        assert_eq!(self.remote.front.accepted(), before);
        confirmation
    }

    fn approved(&self, verb: &str, confirmation: &str) -> Run {
        self.run(verb, &[UPLOAD, "--confirm-source", confirmation])
    }

    fn pushes(&self) -> Value {
        let run = self.machine.run(&["pushes", APP, "--json"]);
        self.remote.check_credentials(
            self.vm,
            &self.machine,
            &[self.dir],
            &[CredentialOutput {
                stdout: &run.stdout,
                stderr: &run.stderr,
            }],
            &[],
        );
        run.ok_json()["pushes"].clone()
    }
}

fn refused(run: &Run) -> String {
    assert!(matches!(run.code, Some(1..=3)), "{}", run.describe());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(!message.is_empty());
    message
}

fn object_ids(dir: &Path) -> BTreeSet<String> {
    git_ok(
        dir,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

fn reachable_objects(dir: &Path, commit: &str) -> BTreeSet<String> {
    git_ok(dir, &["rev-list", "--objects", "--no-object-names", commit])
        .lines()
        .map(str::to_owned)
        .collect()
}

struct VersionSource {
    repository: String,
    ref_name: String,
}

fn recorded_version_source(vm: &Vm, remote: &Remote, selected: &str) -> VersionSource {
    let version = vm
        .api_as(&dana().in_groups(&[BUILDERS]))
        .get_version(APP, 1)
        .expect_status(200)
        .json();
    assert_eq!(version["git_commit"], selected);
    let source = &version["source"];
    assert_eq!(source["status"], "external");
    let repository = source["repository"]
        .as_str()
        .expect("expected the Version's recorded external repository")
        .to_owned();
    let ref_name = source["ref"]
        .as_str()
        .expect("expected the Version's recorded external ref")
        .to_owned();
    assert_eq!(repository, remote.url);
    assert_eq!(ref_name, reference(selected));
    VersionSource {
        repository,
        ref_name,
    }
}

struct FetchOutcome {
    dir: PathBuf,
    result: Finished,
    argv: Vec<String>,
}

fn fetch_recorded_source(
    machine: &Machine,
    vm: &Vm,
    remote: &Remote,
    source: &VersionSource,
) -> FetchOutcome {
    let fetch_dir = machine.root().join("recorded-source-fetch");
    fs::create_dir_all(&fetch_dir)
        .unwrap_or_else(|error| panic!("cannot make fetch repository folder: {error}"));
    git_ok(&fetch_dir, &["init", "-q", "-b", "main"]);
    assert_eq!(
        git_ok(&fetch_dir, &["for-each-ref", "--format=%(refname)"]).trim(),
        ""
    );
    assert!(object_ids(&fetch_dir).is_empty());

    let platform = machine.kept_credential(vm);
    let mut fetch = git_client(&fetch_dir);
    fetch
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_SSL_CAINFO", remote.files.dir().join("ca.pem"))
        .env("FIXTURE_HEADER", format!("Authorization: Bearer {TOKEN}"))
        .args([
            "fetch",
            "--no-tags",
            source.repository.as_str(),
            source.ref_name.as_str(),
        ]);
    let argv: Vec<String> = fetch
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    assert!(
        argv.iter().all(|argument| {
            !argument.contains(TOKEN)
                && !argument.contains(&platform)
                && !argument.contains("Authorization")
        }),
        "expected no credential or Authorization header in fetch arguments"
    );
    assert!(
        fetch
            .get_envs()
            .all(|(name, _)| !name.to_string_lossy().starts_with("VIBE_")),
        "expected the fresh fetch Git process to carry no installation environment"
    );
    let result = run_to_exit(fetch, WAIT)
        .unwrap_or_else(|problem| panic!("cannot start Git fetch: {problem}"));
    assert!(
        result.status.is_some_and(|status| status.success()),
        "expected the fresh Smart HTTPS fetch of the recorded external source to succeed"
    );
    FetchOutcome {
        dir: fetch_dir,
        result,
        argv,
    }
}

fn verify_fetch_requests(remote: &Remote, from: usize) {
    remote.origin.wait_settled(WAIT);
    let requests = remote.origin.requests();
    let fetched = &requests[from..];
    let discovery = fetched
        .iter()
        .position(|request| {
            request.method == "GET"
                && request.target == "/team/board.git/info/refs?service=git-upload-pack"
        })
        .expect("expected upload-pack discovery during the fresh fetch");
    let upload = fetched
        .iter()
        .position(|request| {
            request.method == "POST" && request.target == "/team/board.git/git-upload-pack"
        })
        .expect("expected the fresh fetch to POST /team/board.git/git-upload-pack");
    assert!(
        discovery < upload,
        "expected upload-pack discovery before the upload-pack POST"
    );
    assert!(
        fetched[upload].header("content-type") == Some("application/x-git-upload-pack-request"),
        "expected the fresh fetch upload-pack POST to carry the upload-pack content type"
    );
}

fn validate_fetched_history(
    fetch_dir: &Path,
    project_dir: &Path,
    selected: &str,
    parent: &str,
    other: &str,
) {
    let fetched_commit = git_ok(fetch_dir, &["rev-parse", "FETCH_HEAD^{commit}"])
        .trim()
        .to_owned();
    assert_eq!(fetched_commit, selected);
    let fetched_tree = git_ok(
        fetch_dir,
        &["rev-parse", &format!("{fetched_commit}^{{tree}}")],
    )
    .trim()
    .to_owned();
    let project_tree = git_ok(project_dir, &["rev-parse", &format!("{selected}^{{tree}}")])
        .trim()
        .to_owned();
    assert_eq!(fetched_tree, project_tree);
    assert_eq!(
        git_ok(fetch_dir, &["rev-parse", &format!("{fetched_commit}^")]).trim(),
        parent
    );
    assert_eq!(
        git_ok(fetch_dir, &["show", &format!("{parent}:deleted")]),
        "earlier"
    );
    git_ok(fetch_dir, &["fsck", "--full", "--strict"]);
    let expected = reachable_objects(project_dir, selected);
    assert!(
        !expected.contains(other),
        "expected the unrelated orphan commit not to be reachable from the approved commit"
    );
    let fetched = object_ids(fetch_dir);
    assert_eq!(
        fetched, expected,
        "expected the fetched repository to hold exactly the objects reachable from the approved commit"
    );
}

struct RemoteState {
    refs: String,
    objects: BTreeSet<String>,
}

impl RemoteState {
    fn capture(remote: &Remote, selected: &str) -> Self {
        let refs = remote.refs();
        assert_eq!(
            refs,
            format!("{selected} {}\n", reference(selected)),
            "expected only the approved ref before the fresh fetch"
        );
        Self {
            refs,
            objects: object_ids(&remote.bare),
        }
    }

    fn assert_unchanged(&self, remote: &Remote) {
        assert_eq!(
            remote.refs(),
            self.refs,
            "expected the fresh fetch not to change the remote refs"
        );
        assert_eq!(
            object_ids(&remote.bare),
            self.objects,
            "expected the fresh fetch not to change the remote objects"
        );
    }
}

#[test]
fn invalid_bindings_stop_startup_without_exposing_the_credential() {
    let remote = Remote::new();
    let vm = remote.installation();
    let id = id_of(&vm);
    let binding = remote.binding(id);
    let options = remote.configure(&vm, 1, &json!([binding]));
    drop(vm);
    let reject = |entries: Value| {
        remote.snapshot(1, &entries);
        let diagnostic = Vm::try_start(&options, WAIT)
            .err()
            .expect("invalid external binding was accepted");
        assert!(!diagnostic.contains(TOKEN));
        assert!(
            diagnostic.contains("exited (exit status:") && !diagnostic.contains("exit status: 0)"),
            "{diagnostic}"
        );
    };
    for url in [
        remote.url.replace("https:", "http:"),
        remote
            .url
            .replace("localhost", &format!("builder:{TOKEN}@localhost")),
        format!("{}?secret={TOKEN}", remote.url),
        format!("{}#{TOKEN}", remote.url),
    ] {
        let mut bad = binding.clone();
        bad["repository"] = json!(url);
        reject(json!([bad]));
    }
    reject(json!([binding, binding]));
    let mut wrong = binding.clone();
    wrong["application"] = json!("different");
    reject(json!([wrong]));
    reject(json!([{"application":APP}]));
    remote
        .files
        .write("bearer", format!("{TOKEN}\nsecond").as_bytes());
    reject(json!([binding]));
    assert_eq!(remote.front.accepted(), 0);
}

#[test]
fn only_the_approved_history_is_pushed_and_the_version_keeps_its_destination() {
    let remote = Remote::new();
    let vm = remote.bind(remote.installation(), 1);
    let project = deploy_project("external-history", APP);
    project.write("deleted", "earlier");
    let parent = commit_all(&project.dir, "earlier");
    fs::remove_file(project.path("deleted")).unwrap();
    let selected = commit_all(&project.dir, "selected");
    git_ok(&project.dir, &["switch", "--orphan", "elsewhere"]);
    project.write("other", "unrelated");
    let other = commit_all(&project.dir, "other");
    git_ok(&project.dir, &["switch", "main"]);
    let builder = Builder::new(&vm, &remote, &project);
    let approval = builder.ask("deploy", &[]);
    builder.ask("deploy", &[UPLOAD]);
    refused(&builder.run("deploy", &["--confirm-source", &approval]));
    assert_eq!(remote.front.accepted(), 0);
    let deployed = builder.approved("deploy", &approval).ok_json();
    assert_eq!(deployed["git_commit"], selected);
    remote.verified();
    remote.only(&selected);
    assert_eq!(
        git_ok(&remote.bare, &["show", &format!("{parent}:deleted")]),
        "earlier"
    );
    assert_ne!(git(&remote.bare, &["cat-file", "-e", &other]).code, Some(0));
    let rows = builder.pushes();
    assert_eq!(rows[0]["git_commit"], selected);
    assert_eq!(rows[0]["pushed_by"], "dana");
    assert!(remote.files.dir().join("args").metadata().unwrap().len() > 0);
    let check_version = |vm: &Vm| {
        let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
        let version = api.get_version(APP, 1).expect_status(200).json();
        assert!(!version.to_string().contains(TOKEN));
        assert_eq!(version["git_commit"], selected);
        let source = &version["source"];
        assert_eq!(source["status"], "external");
        assert_eq!(source["repository"], remote.url);
        assert_eq!(source["ref"], reference(&selected));
        assert_eq!(api.versions(APP)[0]["source"], *source);
        source.clone()
    };
    let original = check_version(&vm);
    let before = remote.front.accepted();
    let second = Remote::new();
    let vm = second.bind(vm, 2);
    assert_eq!(check_version(&vm), original);
    let builder = Builder::new(&vm, &second, &project);
    refused(&builder.approved("deploy", &approval));
    assert_eq!(remote.front.accepted(), before);
    assert_eq!(second.front.accepted(), 0);
    assert_eq!(versions_of(&vm, APP).0, 1);
    let fresh = builder.ask("push", &[]);
    assert_eq!(
        builder.approved("push", &fresh).ok_json()["git_commit"],
        selected
    );
    second.only(&selected);

    // A fresh Git client authorized only by the external host fetches the
    // Version's recorded external source into an empty repository.
    let source = recorded_version_source(&vm, &remote, &selected);
    remote.origin.wait_settled(WAIT);
    let remote_state = RemoteState::capture(&remote, &selected);
    let requests_before = remote.origin.requests().len();
    let accepted_before = remote.front.accepted();
    let fetched = fetch_recorded_source(&builder.machine, &vm, &remote, &source);
    assert!(
        remote.front.accepted() > accepted_before,
        "expected the fresh fetch to open a TLS connection to the external host"
    );
    verify_fetch_requests(&remote, requests_before);
    let fetch_argv = fetched.argv.join("\n");
    remote.check_credentials(
        &vm,
        &builder.machine,
        &[fetched.dir.as_path()],
        &[CredentialOutput {
            stdout: &fetched.result.stdout,
            stderr: &fetched.result.stderr,
        }],
        &[&fetch_argv],
    );
    validate_fetched_history(&fetched.dir, &project.dir, &selected, &parent, &other);
    remote_state.assert_unchanged(&remote);
}

#[test]
fn consent_does_not_survive_a_commit_change_or_authorize_another_user() {
    let remote = Remote::new();
    let vm = remote.bind(remote.installation(), 1);
    let project = deploy_project("external-access", APP);
    let builder = Builder::new(&vm, &remote, &project);
    let stale = builder.ask("push", &[UPLOAD]);
    commit_all(&project.dir, "new tip");
    assert_ne!(
        builder.ask("push", &[UPLOAD, "--confirm-source", &stale]),
        stale
    );
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let member = [user("alice")];
    share_ok(&owner, &vm, APP, &add(&member));
    let other = Builder {
        machine: signed_in_as(&vm, &alice().in_groups(&[BUILDERS])),
        ..Builder::new(&vm, &remote, &project)
    };
    let approval = builder.ask("push", &[]);
    other
        .approved("push", &approval)
        .json_error(3, "not-a-contributor");
    contributors_ok(&owner, &vm, APP, &add(&member));
    let own = other.ask("push", &[]);
    contributors_ok(&owner, &vm, APP, &remove(&member));
    other
        .approved("push", &own)
        .json_error(3, "not-a-contributor");
    assert_eq!(remote.front.accepted(), 0);
    assert_eq!(builder.pushes(), json!([]));
}

#[test]
fn redirects_refusals_and_loss_before_update_leave_no_version_or_push() {
    let remote = Remote::new();
    let vm = remote.bind(remote.installation(), 1);
    let project = deploy_project("external-failure", APP);
    let builder = Builder::new(&vm, &remote, &project);
    let approval = builder.ask("deploy", &[]);
    let trap = Front::tls(
        &Authority::new("trap").issue(&["localhost"]),
        remote.front.address(),
    );
    remote.origin.always(Reply::redirect(
        307,
        &format!("https://localhost:{}/trap", trap.port()),
    ));
    refused(&builder.approved("deploy", &approval));
    assert!(remote.front.accepted() > 0);
    assert_eq!(trap.accepted(), 0);
    for answer in [Answer::Reject, Answer::DisconnectBefore] {
        remote.answer(answer);
        let before = remote.posts();
        let message = refused(&builder.approved("deploy", &approval)).to_lowercase();
        assert!(remote.posts() > before);
        if matches!(answer, Answer::DisconnectBefore) {
            assert!(
                message.contains("may") || message.contains("might"),
                "{message}"
            );
            remote.verified();
        }
        assert_eq!(versions_of(&vm, APP).0, 0);
        assert_eq!(builder.pushes(), json!([]));
        assert!(remote.refs().is_empty());
    }
    remote.answer(Answer::Normal);
    builder.approved("deploy", &approval).ok_json();
    remote.only(&head(&project.dir));
    assert_eq!(versions_of(&vm, APP).0, 1);
}

#[test]
fn lost_success_is_verified_and_a_conflicting_ref_is_never_overwritten() {
    let remote = Remote::new();
    let vm = remote.bind(remote.installation(), 1);
    let project = deploy_project("external-disconnect", APP);
    let builder = Builder::new(&vm, &remote, &project);
    let first = head(&project.dir);
    let approval = builder.ask("deploy", &[]);
    remote.answer(Answer::DisconnectAfter);
    builder.approved("deploy", &approval).ok_json();
    remote.verified();
    remote.only(&first);
    assert_eq!(versions_of(&vm, APP).0, 1);
    remote.answer(Answer::Normal);
    let next = commit_all(&project.dir, "later");
    let target = reference(&next);
    git_ok(&remote.bare, &["update-ref", &target, &first]);
    let before = remote.refs();
    let approval = builder.ask("deploy", &[]);
    refused(&builder.approved("deploy", &approval));
    assert_eq!(remote.refs(), before);
    assert_eq!(versions_of(&vm, APP).0, 1);
    assert_eq!(builder.pushes().as_array().unwrap().len(), 1);
}

#[test]
fn even_a_successful_rpc_requires_readback_and_retry_reuses_the_exact_ref() {
    let remote = Remote::new();
    let vm = remote.bind(remote.installation(), 1);
    let project = deploy_project("external-readback", APP);
    let builder = Builder::new(&vm, &remote, &project);
    let sha = head(&project.dir);
    let approval = builder.ask("deploy", &[]);
    remote.answer(Answer::HideAfter);
    refused(&builder.approved("deploy", &approval));
    remote.only(&sha);
    remote.verified();
    assert_eq!(versions_of(&vm, APP).0, 0);
    assert_eq!(builder.pushes(), json!([]));
    remote.answer(Answer::Normal);
    let before = remote.posts();
    builder.approved("deploy", &approval).ok_json();
    assert_eq!(remote.posts(), before);
    assert_eq!(versions_of(&vm, APP).0, 1);
    assert_eq!(builder.pushes()[0]["git_commit"], sha);
    remote.only(&sha);
}

#[test]
fn removed_binding_fails_closed_and_preexisting_hosted_source_remains_readable() {
    let remote = Remote::new();
    let vm = remote.installation();
    let project = deploy_project("external-removed", APP);
    let original = head(&project.dir);
    assert!(native_push(&vm, &project.dir));
    let vm = remote.bind(vm, 1);
    commit_all(&project.dir, "not hosted");
    let builder = Builder::new(&vm, &remote, &project);
    let approval = builder.ask("push", &[]);
    assert!(!native_push(&vm, &project.dir));
    let unconfigured = vm
        .options()
        .clone()
        .platform(vm.platform())
        .without_env(BINDINGS);
    let read_only = |instance: &Vm| {
        let reader = Builder::new(instance, &remote, &project);
        refused(&reader.approved("push", &approval));
        for verb in ["push", "deploy"] {
            let response = reader.run(verb, &[UPLOAD]);
            refused(&response);
            if let Some(offered) = response.json()["error"]["confirmation"].as_str() {
                refused(&reader.approved(verb, offered));
            }
        }
        assert!(!native_push(instance, &project.dir));
        assert_eq!(reader.pushes().as_array().unwrap().len(), 1);
        let checkout = reader.machine.root().join("original");
        reader
            .machine
            .run(&["clone", APP, checkout.to_str().unwrap(), "--json"])
            .ok_json();
        assert_eq!(head(&checkout), original);
        assert_eq!(remote.front.accepted(), 0);
        assert_eq!(versions_of(instance, APP).0, 0);
    };
    // An unconfigured peer has no authority to remove the active binding.
    read_only(&Vm::start(&unconfigured));
    builder.ask("push", &[]);
    let removed = remote.configure(&vm, 2, &json!([]));
    drop(vm);
    read_only(&Vm::start(&removed));
}

#[test]
fn deletion_restore_and_name_reuse_never_touch_the_external_repository() {
    let remote = Remote::new();
    let vm = remote.bind(remote.installation(), 1);
    let id = id_of(&vm);
    let project = deploy_project("external-retention", APP);
    let sha = head(&project.dir);
    let builder = Builder::new(&vm, &remote, &project);
    let approval = builder.ask("push", &[]);
    builder.approved("push", &approval).ok_json();
    let rows = builder.pushes();
    let before = remote.front.accepted();
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    delete(&api, APP);
    refused(&builder.approved("push", &approval));
    refused(&builder.machine.run(&["pushes", APP, "--json"]));
    restore(&vm, APP);
    assert_eq!(id_of(&vm), id);
    assert_eq!(builder.pushes(), rows);
    builder.ask("push", &[]);
    delete(&api, APP);
    // Restart with revision 1 unchanged: the file still names the retired
    // id. The new Application must be hosted until explicitly bound.
    let vm = expire_and_restart(vm, APP);
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let sql = platform_sql(&vm);
    blackbox::wait::until(
        "previously bound name is available for creation",
        WAIT,
        Duration::from_millis(100),
        || {
            sql.value("SELECT id FROM applications WHERE name='board'")
                .is_none()
                .then_some(())
        },
    );
    let absent = Builder::new(&vm, &remote, &project);
    let denied = absent.approved("deploy", &approval);
    denied.json_error(3, "source-upload-confirmation-required");
    assert!(
        denied.json()["error"]["confirmation"]
            .as_str()
            .unwrap()
            .starts_with("create-")
    );
    assert!(
        sql.value("SELECT id FROM applications WHERE name='board'")
            .is_none()
    );
    assert_eq!(remote.front.accepted(), before);
    create_when_free(|| api.create_application(APP));
    assert_ne!(id_of(&vm), id);
    let replacement = Builder::new(&vm, &remote, &project);
    let rejected = replacement.approved("push", &approval);
    rejected.json_error(3, "source-upload-confirmation-required");
    assert_eq!(replacement.pushes(), json!([]));
    let ask = replacement.run("push", &[UPLOAD]);
    ask.json_error(3, "source-upload-confirmation-required");
    let answer = ask.json();
    let hosted = answer["error"]["confirmation"].as_str().unwrap();
    assert_ne!(hosted, approval);
    assert_eq!(rejected.json()["error"]["confirmation"], hosted);
    replacement.approved("push", hosted).ok_json();
    assert_eq!(remote.front.accepted(), before);
    remote.only(&sha);
    // Same URL and commit, newly bound id. Only a new confirmation can work.
    let vm = remote.bind(vm, 2);
    let replacement = Builder::new(&vm, &remote, &project);
    replacement
        .approved("push", &approval)
        .json_error(3, "source-upload-confirmation-required");
    replacement
        .approved("push", hosted)
        .json_error(3, "source-upload-confirmation-required");
    assert_eq!(remote.front.accepted(), before);
    let fresh = replacement.ask("push", &[]);
    replacement.approved("push", &fresh).ok_json();
    assert!(remote.front.accepted() > before);
    remote.only(&sha);
}

#[test]
fn later_migration_failure_cannot_undo_the_external_push() {
    let remote = Remote::new();
    let vm = remote.bind(remote.installation(), 1);
    let project = notes_project(&signed_in(&vm), "external-loss", APP);
    let builder = Builder::new(&vm, &remote, &project);
    let initial = builder.ask("deploy", &[]);
    builder.approved("deploy", &initial).ok_json();
    let first = head(&project.dir);
    hand_written(
        &builder.machine,
        &project,
        "empty_notes",
        "TRUNCATE \"notes\";\n",
    );
    let next = commit_all(&project.dir, "truncate");
    let before = remote.front.accepted();
    DataLossAtDeploy::of(&builder.run("deploy", &[UPLOAD]));
    let approval = builder.ask("deploy", &[LOSS]);
    DataLossAtDeploy::of(&builder.approved("deploy", &approval));
    assert_eq!(remote.front.accepted(), before);
    let failed = builder.run("deploy", &[LOSS, UPLOAD, "--confirm-source", &approval]);
    failed.json_error(1, "migration-failed");
    let words = failed.stdout.to_lowercase();
    assert!(
        words.contains("push")
            && (words.contains("remain") || words.contains("roll") || words.contains("undo")),
        "{words}"
    );
    assert_eq!(versions_of(&vm, APP).0, 1);
    assert_eq!(builder.pushes()[0]["git_commit"], next);
    for sha in [first, next] {
        assert_eq!(
            git_ok(&remote.bare, &["rev-parse", &reference(&sha)]).trim(),
            sha
        );
    }
}

fn git_client(dir: &Path) -> Command {
    let mut command = Command::new(git_binary());
    command
        .env_clear()
        .current_dir(dir)
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=5",
            "--config-env=http.extraHeader=FIXTURE_HEADER",
        ]);
    command
}

fn native_push(vm: &Vm, dir: &Path) -> bool {
    assert!(vm.address().ip().is_loopback());
    let credential = vm
        .api_as(&dana().in_groups(&[BUILDERS]))
        .tool_credential()
        .0;
    let mut command = git_client(dir);
    command
        .env(
            "FIXTURE_HEADER",
            format!("Authorization: Bearer {credential}"),
        )
        .env("GIT_ALLOW_PROTOCOL", "http")
        .args([
            "-c",
            &format!("http.extraHeader=Host: {}", vm.api_host()),
            "push",
            &format!(
                "http://{}/v1/applications/{APP}/git/{}",
                vm.address(),
                id_of(vm)
            ),
            "HEAD:refs/heads/main",
        ]);
    let result = run_to_exit(command, WAIT).unwrap_or_else(|_| panic!("cannot start Git"));
    assert!(!result.stderr.contains(&credential) && !result.stdout.contains(&credential));
    result.status.expect("Git timed out").success()
}

// Exercise the fixture independently even while the product lacks bindings.
#[test]
fn fixture_accepts_a_real_smart_https_pack() {
    let remote = Remote::new();
    let project = deploy_project("external-smoke", APP);
    let sha = head(&project.dir);
    let mut command = git_client(&project.dir);
    command
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_SSL_CAINFO", remote.files.dir().join("ca.pem"))
        .env("FIXTURE_HEADER", format!("Authorization: Bearer {TOKEN}"))
        .args(["push", &remote.url, &format!("HEAD:{}", reference(&sha))]);
    let result = run_to_exit(command, WAIT).unwrap();
    assert!(
        result.status.is_some_and(|s| s.success()),
        "{}",
        result.stderr
    );
    remote.only(&sha);
}
