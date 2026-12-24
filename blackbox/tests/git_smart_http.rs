//! Native Git Smart HTTP against a disposable installation. No Git identity
//! or repository on the machine participates in these exchanges.

use std::fs;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

use blackbox::Vm;
use blackbox::deploy::{AUTHOR, AUTHOR_EMAIL, BUILDERS, git_binary};
use blackbox::http::{Acceptor, Request, User, read_head_lossy};
use blackbox::people::{alice, dana};
use blackbox::program::{Finished, run_to_exit};
use blackbox::sharing::{add, contributors_ok, remove, share_ok, user};
use blackbox::tool::{Machine, windows_in};
use blackbox::vm::vm;
use serde_json::Value;

const APP: &str = "native-board";
const MAIN: &str = "HEAD:refs/heads/main";
const LIMIT: Duration = Duration::from_secs(15);

fn installation() -> Vm {
    let vm = vm();
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .create_application(APP)
        .expect_status(201);
    vm
}

fn endpoint(suffix: &str) -> String {
    format!("/v1/applications/{APP}/git/{suffix}")
}

fn url(address: SocketAddr) -> String {
    assert!(address.ip().is_loopback());
    format!("http://{address}/v1/applications/{APP}/git")
}

struct Client {
    machine: Machine,
    credential: Option<String>,
    host: String,
}

impl Client {
    fn new(vm: &Vm, who: Option<&User>) -> Self {
        let machine = Machine::new();
        fs::create_dir(machine.root().join("empty")).unwrap();
        Self {
            machine,
            credential: who.map(|person| vm.api_as(person).tool_credential().0),
            host: vm.api_host(),
        }
    }

    fn repo(&self) -> PathBuf {
        self.machine.cwd().join("repo")
    }

    fn git(&self, args: &[&str]) -> Finished {
        let mut command = Command::new(git_binary());
        let empty = self.machine.root().join("empty");
        command
            .env_clear()
            .current_dir(self.machine.cwd())
            .env("HOME", self.machine.home())
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TEMPLATE_DIR", &empty)
            .env("GIT_CEILING_DIRECTORIES", self.machine.root())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "http")
            .env("GIT_AUTHOR_NAME", AUTHOR)
            .env("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL)
            .env("GIT_COMMITTER_NAME", AUTHOR)
            .env("GIT_COMMITTER_EMAIL", AUTHOR_EMAIL)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env("GIT_CONFIG_VALUE_0", format!("Host: {}", self.host))
            .args([
                "-c",
                "credential.helper=",
                "-c",
                "http.followRedirects=false",
            ])
            .args(["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=5"])
            .args(["-c", &format!("core.hooksPath={}", empty.display())]);
        // Only HTTP invocations receive the ephemeral test sign-in.
        if matches!(
            args.first(),
            Some(&"push" | &"clone" | &"fetch" | &"ls-remote")
        ) && let Some(secret) = &self.credential
        {
            command
                .env("GIT_CONFIG_COUNT", "2")
                .env("GIT_CONFIG_KEY_1", "http.extraHeader")
                .env(
                    "GIT_CONFIG_VALUE_1",
                    format!("Authorization: Bearer {secret}"),
                );
        }
        if self.repo().exists() {
            command.current_dir(self.repo());
        }
        command.args(args);
        let result = run_to_exit(command, LIMIT).unwrap_or_else(|_| panic!("cannot start Git"));
        assert!(result.status.is_some(), "Git timed out: {args:?}");
        if let Some(secret) = &self.credential {
            let texts = [
                ("stdout".into(), result.stdout.clone()),
                ("stderr".into(), result.stderr.clone()),
                (
                    "config".into(),
                    fs::read_to_string(self.repo().join(".git/config")).unwrap_or_default(),
                ),
            ];
            assert!(
                windows_in(&texts, secret).is_empty(),
                "Git exposed a credential"
            );
        }
        result
    }

    fn ok(&self, args: &[&str]) -> String {
        let result = self.git(args);
        assert!(
            result.status.unwrap().success(),
            "git {args:?}: {}",
            result.stderr
        );
        result.stdout.trim().to_owned()
    }

    fn denied(&self, args: &[&str]) {
        let result = self.git(args);
        assert!(
            !result.status.unwrap().success(),
            "unexpected success: git {args:?}"
        );
    }

    fn init(&self) {
        self.ok(&["init", "-b", "main", "repo"]);
    }

    fn commit(&self, text: &str) -> String {
        fs::write(self.repo().join("file"), text).unwrap();
        self.ok(&["add", "file"]);
        self.ok(&["commit", "-m", text]);
        self.ok(&["rev-parse", "HEAD"])
    }

    fn tip(&self, vm: &Vm, expected: &str) {
        let refs = self.ok(&[
            "ls-remote",
            "--symref",
            &url(vm.address()),
            "HEAD",
            "refs/heads/main",
        ]);
        assert!(
            refs.lines()
                .any(|line| line == "ref: refs/heads/main\tHEAD"),
            "{refs}"
        );
        for name in ["HEAD", "refs/heads/main"] {
            assert!(
                refs.lines()
                    .any(|line| line == format!("{expected}\t{name}")),
                "{refs}"
            );
        }
        if let Some(secret) = &self.credential {
            assert!(
                windows_in(
                    &[("platform log".into(), format!("{:?}", vm.lines()))],
                    secret
                )
                .is_empty()
            );
        }
    }
}

fn audit(vm: &Vm, expected: &[(&str, &str)]) -> Value {
    let body = vm
        .api_as(&dana())
        .get(&format!("/v1/applications/{APP}/pushes"))
        .expect_status(200)
        .json();
    assert_eq!(body["application"], APP);
    let rows = body["pushes"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len(), "{body}");
    for (row, (sha, person)) in rows.iter().zip(expected) {
        assert_eq!(row["git_commit"], *sha);
        assert_eq!(row["pushed_by"], *person);
        assert!(blackbox::own_tls::is_rfc3339(
            row["pushed_at"].as_str().unwrap()
        ));
    }
    body
}

fn seeded(vm: &Vm) -> (Client, String) {
    let client = Client::new(vm, Some(&dana()));
    client.init();
    let first = client.commit("first");
    client.ok(&["push", &url(vm.address()), MAIN]);
    client.tip(vm, &first);
    (client, first)
}

#[test]
fn native_push_clone_fetch_force_and_fetch_a_previous_tip_from_a_fresh_repository() {
    let vm = installation();
    let (owner, first) = seeded(&vm);
    let remote = url(vm.address());
    contributors_ok(&vm.api_as(&dana()), &vm, APP, &add(&[user("alice")]));
    let other = Client::new(&vm, Some(&alice()));
    other.ok(&["clone", &remote, "repo"]);
    assert_eq!(other.ok(&["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(other.ok(&["rev-parse", "HEAD"]), first);
    assert_eq!(other.ok(&["remote", "get-url", "origin"]), remote);
    let second = other.commit("second");
    assert_eq!(
        other.ok(&["show", "-s", "--format=%an:%cn"]),
        format!("{AUTHOR}:{AUTHOR}")
    );
    other.ok(&["push", "origin", MAIN]);
    owner.ok(&["fetch", &remote, "refs/heads/main"]);
    assert_eq!(owner.ok(&["rev-parse", "FETCH_HEAD"]), second);
    assert_eq!(owner.ok(&["show", "FETCH_HEAD:file"]), "second");
    owner.ok(&["switch", "--orphan", "replacement"]);
    let new = owner.commit("new root");
    owner.denied(&["push", &remote, MAIN]);
    owner.ok(&["push", "--force", &remote, MAIN]);
    let expected = [
        (&new[..], "dana"),
        (&second[..], "alice"),
        (&first[..], "dana"),
    ];
    let before = audit(&vm, &expected);
    drop(owner);
    drop(other);
    let vm = vm.restart();
    let fresh = Client::new(&vm, Some(&alice()));
    fresh.init();
    fresh.tip(&vm, &new);
    for (sha, text) in [(&first, "first"), (&second, "second")] {
        fresh.denied(&["cat-file", "-e", sha]);
        fresh.ok(&["fetch", &url(vm.address()), sha]);
        assert_eq!(fresh.ok(&["rev-parse", "FETCH_HEAD"]), *sha);
        assert_eq!(fresh.ok(&["show", "FETCH_HEAD:file"]), text);
    }
    assert_eq!(audit(&vm, &expected), before);
}

#[test]
fn only_main_can_change_and_it_cannot_be_deleted() {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let remote = url(vm.address());
    client.commit("not published");
    for spec in [
        ":refs/heads/main",
        "HEAD:refs/heads/other",
        "HEAD:refs/tags/other",
    ] {
        client.denied(&["push", &remote, spec]);
        client.tip(&vm, &first);
    }
    assert!(
        client
            .ok(&["ls-remote", &remote, "refs/heads/other", "refs/tags/other"])
            .is_empty()
    );
    audit(&vm, &[(&first, "dana")]);
}

fn forbidden(client: &Client, vm: &Vm) {
    let remote = url(vm.address());
    client.denied(&["ls-remote", &remote]);
    client.denied(&["fetch", &remote, "refs/heads/main"]);
    client.denied(&["push", "--force", &remote, MAIN]);
    for service in ["git-upload-pack", "git-receive-pack"] {
        let request = vm.api_request(&endpoint(&format!("info/refs?service={service}")));
        let request = match &client.credential {
            Some(secret) => request.bearer(secret),
            None => request,
        };
        assert!(matches!(request.send().status, 401 | 403));
    }
}

#[test]
fn discovery_and_post_both_require_current_contributor_standing() {
    let vm = installation();
    let (owner, first) = seeded(&vm);
    let unsigned = Client::new(&vm, None);
    unsigned.init();
    unsigned.commit("anonymous");
    forbidden(&unsigned, &vm);
    let api = vm.api_as(&dana());
    let members = [user("alice")];
    share_ok(&api, &vm, APP, &add(&members));
    let other = Client::new(&vm, Some(&alice()));
    other.init();
    other.commit("shared");
    forbidden(&other, &vm);
    contributors_ok(&api, &vm, APP, &add(&members));
    other.ok(&["fetch", &url(vm.address()), "refs/heads/main"]);
    other.ok(&["reset", "--hard", "FETCH_HEAD"]);
    other.commit("before removal");
    let pending = capture(&vm, &other, "git-receive-pack");
    let reader = Client::new(&vm, Some(&alice()));
    reader.init();
    let fetch = capture(&vm, &reader, "git-upload-pack");
    contributors_ok(&api, &vm, APP, &remove(&members));
    for (rpc, client) in [(pending, &other), (fetch, &reader)] {
        assert_eq!(rpc.request(&vm, client).send().status, 403);
    }
    forbidden(&other, &vm);
    owner.tip(&vm, &first);
    audit(&vm, &[(&first, "dana")]);
}

struct Rpc {
    service: &'static str,
    body: Vec<u8>,
}

impl Rpc {
    fn request(&self, vm: &Vm, client: &Client) -> Request {
        vm.api_request(&endpoint(self.service))
            .bearer(client.credential.as_deref().unwrap())
            .method("POST")
            .header(
                "Content-Type",
                format!("application/x-{}-request", self.service),
            )
            .header("Accept", format!("application/x-{}-result", self.service))
            .body(&self.body)
            .timeout(LIMIT)
    }
}

// Give real Git the installation's v0 advertisement, then stop before the
// POST reaches the installation. This fixes the expected old tip without
// relying on scheduling. The stand-in never receives a credential.
fn capture(vm: &Vm, client: &Client, service: &'static str) -> Rpc {
    let discovery = endpoint(&format!("info/refs?service={service}"));
    let ad = vm
        .api_request(&discovery)
        .bearer(client.credential.as_deref().unwrap())
        .send();
    ad.expect_status(200);
    let (sender, receiver) = sync_channel(1);
    let server = Acceptor::start(move |mut stream| {
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        let bytes = read_head_lossy(&mut stream);
        let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
            return;
        };
        let head = std::str::from_utf8(&bytes[..end]).unwrap();
        if head.starts_with(&format!("GET {discovery} ")) {
            write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-{service}-advertisement\r\nContent-Length: {}\r\n\r\n", ad.body().len()).unwrap();
            stream.write_all(ad.body()).unwrap();
            return;
        }
        assert!(head.starts_with(&format!("POST {} ", endpoint(service))));
        let length = head
            .lines()
            .filter_map(|s| s.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .unwrap()
            .1
            .trim()
            .parse::<usize>()
            .unwrap();
        assert!((1..=128 * 1024).contains(&length));
        let mut body = vec![0; length];
        bytes[end + 4..]
            .chain(stream)
            .read_exact(&mut body)
            .unwrap();
        sender.try_send(body).unwrap();
    });
    let remote = url(server.address());
    let verb = if service == "git-receive-pack" {
        "push"
    } else {
        "fetch"
    };
    let spec = if verb == "push" {
        MAIN
    } else {
        "refs/heads/main"
    };
    client.denied(&["-c", "protocol.version=0", verb, &remote, spec]);
    let body = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("native Git POST");
    Rpc { service, body }
}

#[test]
fn simultaneous_updates_from_one_old_tip_publish_exactly_one_new_tip_and_record() {
    let vm = installation();
    let (left, first) = seeded(&vm);
    contributors_ok(&vm.api_as(&dana()), &vm, APP, &add(&[user("alice")]));
    let right = Client::new(&vm, Some(&alice()));
    right.ok(&["clone", &url(vm.address()), "repo"]);
    let a = left.commit("left");
    let b = right.commit("right");
    let one = capture(&vm, &left, "git-receive-pack").request(&vm, &left);
    let two = capture(&vm, &right, "git-receive-pack").request(&vm, &right);
    let (a_reply, b_reply) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| one.send());
        let reply = two.send();
        (worker.join().unwrap(), reply)
    });
    let accepted =
        |r: &blackbox::http::Response| r.status == 200 && r.text().contains("ok refs/heads/main");
    assert_ne!(accepted(&a_reply), accepted(&b_reply));
    let winner = if accepted(&a_reply) {
        (a.as_str(), "dana")
    } else {
        (b.as_str(), "alice")
    };
    left.tip(&vm, winner.0);
    audit(&vm, &[winner, (&first, "dana")]);
}

#[test]
fn a_lost_receive_pack_reply_then_retry_and_restart_keep_ref_and_audit_together() {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let next = client.commit("lost reply");
    let rpc = capture(&vm, &client, "git-receive-pack");
    let mut socket = std::net::TcpStream::connect_timeout(&vm.address(), LIMIT).unwrap();
    socket.set_write_timeout(Some(LIMIT)).unwrap();
    write!(socket, "POST {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/x-git-receive-pack-request\r\nAccept: application/x-git-receive-pack-result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint(rpc.service), vm.api_host(), client.credential.as_deref().unwrap(), rpc.body.len()).unwrap();
    socket.write_all(&rpc.body).unwrap();
    // Wait for the reply to be available without consuming it. Otherwise
    // publication could race the two independent observations below.
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    assert_eq!(socket.peek(&mut [0]).unwrap(), 1);
    drop(socket);
    let remote = url(vm.address());
    let observed = client.ok(&["ls-remote", &remote, "refs/heads/main"]);
    let expected = [(next.as_str(), "dana"), (first.as_str(), "dana")];
    if observed == format!("{first}\trefs/heads/main") {
        audit(&vm, &expected[1..]);
    } else {
        client.tip(&vm, &next);
        audit(&vm, &expected);
    }
    client.ok(&["push", &remote, MAIN]);
    let after = audit(&vm, &expected);
    client.ok(&["push", &remote, MAIN]);
    assert_eq!(audit(&vm, &expected), after);
    let vm = vm.restart();
    let fresh = Client::new(&vm, Some(&dana()));
    fresh.tip(&vm, &next);
    assert_eq!(audit(&vm, &expected), after);
}

#[test]
fn discovery_requires_a_smart_service_and_never_redirects_to_dumb_git() {
    let vm = installation();
    let api = vm.api_as(&dana());
    for service in ["git-upload-pack", "git-receive-pack"] {
        let ad = api.get(&endpoint(&format!("info/refs?service={service}")));
        ad.expect_status(200);
        let mime = format!("application/x-{service}-advertisement");
        assert_eq!(ad.header("content-type"), Some(mime.as_str()));
        assert!(ad.body().starts_with(
            format!("{:04x}# service={service}\n0000", 15 + service.len()).as_bytes()
        ));
    }
    for suffix in ["HEAD", "info/refs", "objects/info/packs", "config"] {
        let answer = api.get(&endpoint(suffix));
        assert!(
            (400..500).contains(&answer.status),
            "{suffix}: {}",
            answer.status
        );
        assert!(answer.header("location").is_none());
    }
}
