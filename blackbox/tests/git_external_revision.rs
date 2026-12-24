//! Installation-wide External Git revisions. The Smart HTTPS server, the
//! tool's HTTP relay and both Git object databases are private to each test.
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use blackbox::admin::{self, platform_sql};
use blackbox::deploy::{
    BUILDERS, DEPLOY_TIMEOUT, commit_all, deploy, deploy_project, git_binary, git_ok, head,
    signed_in, tool_path,
};
use blackbox::groups::{add_users, create_ok, members_path};
use blackbox::http::{Acceptor, Request, Response, read_head_lossy};
use blackbox::outbound::{Origin, Reply, Seen, Wire};
use blackbox::own_database::{Migration, OwnDatabase};
use blackbox::people::{administrator, alice, dana};
use blackbox::program::run_with_input;
use blackbox::sharing::{add, contributors_ok, platform_group, remove, user};
use blackbox::static_files::{self, File, STATIC_PUBLIC, static_project};
use blackbox::tls::{Authority, Files, Front, requests};
use blackbox::tool::{Machine, Run, refs, set_mode, sign_in_args, signed_in_as};
use blackbox::{Api, Vm, VmOptions};
use serde_json::{Value, json};

const APP: &str = "board";
const FIRST: &str = "synthetic-first-73baM2d6kbQ9";
const SECOND: &str = "synthetic-next-4cN3d82oPK95";
const WAIT: Duration = Duration::from_secs(20);
const CONFIG: &str = "VIBE_GIT_BINDINGS";
const UPLOAD: &str = "--allow-source-upload";

// Use Git's stateless RPC plumbing directly. Only fixed repository and service
// names enter argv. The input is serialized by the Origin script's mutex.
fn rpc(root: &Path, request: &Seen, receives: &AtomicUsize) -> Reply {
    let (repository, route) = match request.target.split_once(".git/") {
        Some(("/board", route)) => ("board.git", route),
        Some(("/moved", route)) => ("moved.git", route),
        _ => return Reply::new(404),
    };
    let (service, advertise) = match (request.method.as_str(), route) {
        ("GET", "info/refs?service=git-receive-pack") => ("receive-pack", true),
        ("GET", "info/refs?service=git-upload-pack") => ("upload-pack", true),
        ("POST", "git-receive-pack") => ("receive-pack", false),
        _ => return Reply::new(404),
    };
    if !request.body_complete || request.body_len != u64::try_from(request.body_head.len()).unwrap()
    {
        return Reply::new(413);
    }
    let input = root.join("rpc.in");
    fs::write(&input, &request.body_head).unwrap();
    let mut git = Command::new(git_binary());
    git.current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "core.hooksPath=/dev/null", service, "--stateless-rpc"]);
    if advertise {
        git.arg("--advertise-refs");
    } else {
        receives.fetch_add(1, Ordering::SeqCst);
    }
    git.arg(repository);
    // Only ASCII advertisements and receive status go through the rig's
    // bounded text reader. The submitted pack is binary, at most 1 MiB.
    let result = run_with_input(git, fs::File::open(input).unwrap().into(), WAIT).unwrap();
    assert!(
        result.status.is_some_and(|s| s.success()),
        "{}",
        result.stderr
    );
    if advertise {
        let line = format!("# service=git-{service}\n");
        let body = format!("{:04x}{line}0000{}", line.len() + 4, result.stdout);
        Reply::ok(body.as_bytes()).header(
            "Content-Type",
            &format!("application/x-git-{service}-advertisement"),
        )
    } else {
        Reply::ok(result.stdout.as_bytes())
            .header("Content-Type", "application/x-git-receive-pack-result")
    }
}

struct Installation {
    front: Front,
    origin: Origin,
    files: Files,
    base: VmOptions,
    binding: Value,
    receives: Arc<AtomicUsize>,
}

impl Installation {
    fn new() -> Self {
        let files = Files::new();
        set_mode(files.dir(), 0o700);
        git_ok(
            files.dir(),
            &["init", "--bare", "--template=", "-b", "main", "board.git"],
        );
        let ca = Authority::new("Revision fixture");
        let trust = files.authorities("ca.pem", &[&ca]);
        let origin = Origin::start_at([127, 0, 0, 1].into(), Wire::BehindFront);
        let front = Front::tls(
            &ca.issue(&["localhost"]),
            ([127, 0, 0, 1], origin.port()).into(),
        );
        let base = admin::options()
            .clear_environment()
            .memory_cap_mib(768)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", files.dir().to_str().unwrap())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("VIBE_CA_FILE", trust.to_str().unwrap());
        let vm = Vm::start(&base);
        vm.api_as(&dana().in_groups(&[BUILDERS]))
            .create_application(APP)
            .expect_status(201);
        let id: i64 = platform_sql(&vm)
            .value("SELECT id FROM applications WHERE name='board'")
            .unwrap()
            .parse()
            .unwrap();
        let binding = json!({
            "application":APP, "application_id":id,
            "repository":format!("https://localhost:{}/board.git", front.port()),
            "credential_file":files.dir().join("bearer")
        });
        let installation = Self {
            front,
            origin,
            files,
            base: base.platform(vm.platform()),
            binding,
            receives: Arc::new(AtomicUsize::new(0)),
        };
        installation.rotate(FIRST);
        installation
    }

    fn rotate(&self, token: &str) {
        set_mode(&self.files.write("bearer", token.as_bytes()), 0o600);
        self.require_bearer(token);
    }

    fn require_bearer(&self, token: &str) {
        let expected = format!("Bearer {}", token.trim_end_matches('\n'));
        let root = Mutex::new(self.files.dir().to_owned());
        let receives = Arc::clone(&self.receives);
        self.origin.script(move |request| {
            if request.header_all("authorization") != [expected.as_str()] {
                return Reply::new(401);
            }
            rpc(&root.lock().unwrap(), request, &receives)
        });
    }

    fn options(&self, snapshot: &Value) -> VmOptions {
        self.snapshot("snapshot.json", snapshot)
    }

    fn snapshot(&self, name: &str, snapshot: &Value) -> VmOptions {
        let path = self
            .files
            .write(name, &serde_json::to_vec(snapshot).unwrap());
        set_mode(&path, 0o600);
        self.base.clone().env(CONFIG, path.to_str().unwrap())
    }

    fn bound(&self, revision: i64) -> Vm {
        Vm::start(&self.options(&json!({"revision":revision,"bindings":[self.binding]})))
    }

    fn reject(&self, options: &VmOptions) {
        let diagnostic = Vm::try_start(options, WAIT)
            .err()
            .expect("startup should fail");
        startup_refused(&diagnostic);
    }

    fn contacts(&self) -> (usize, usize) {
        (self.front.accepted(), self.origin.requests().len())
    }

    fn updates(&self) -> usize {
        self.receives.load(Ordering::SeqCst)
    }
}

fn startup_refused(diagnostic: &str) {
    private(diagnostic);
    assert!(
        diagnostic.contains("exited (exit status:") && !diagnostic.contains("exit status: 0)"),
        "{diagnostic}"
    );
}

fn private(text: &str) {
    assert!(
        !text.contains(FIRST) && !text.contains(SECOND),
        "external credential disclosed"
    );
}

fn push(machine: &Machine, dir: &Path, extra: &[&str]) -> Run {
    let mut args = vec!["push", APP, "--project", dir.to_str().unwrap(), "--json"];
    args.extend_from_slice(extra);
    let run = machine.run_into_files(
        &args,
        &[
            ("PATH", &tool_path(machine)),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ],
        DEPLOY_TIMEOUT,
    );
    private(&run.stdout);
    private(&run.stderr);
    run
}

fn approval(run: &Run) -> String {
    run.json_error(3, "source-upload-confirmation-required");
    let value = run.json();
    assert_ne!(value["error"]["external_push_may_remain"], true);
    let confirmation = value["error"]["confirmation"].as_str().unwrap();
    assert!(!confirmation.is_empty());
    private(confirmation);
    confirmation.to_owned()
}

fn approved(confirmation: &str) -> [&str; 3] {
    [UPLOAD, "--confirm-source", confirmation]
}

fn denied(run: &Run) -> Value {
    assert!(matches!(run.code, Some(1..=3)), "{}", run.describe());
    let error = run.json()["error"].clone();
    assert!(error["message"].as_str().is_some_and(|s| !s.is_empty()));
    error
}

const CREATE: &str = "/v1/applications";

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyntheticWhen {
    Before,
    AfterForward,
}

#[derive(Clone, Copy)]
struct Synthetic {
    route: &'static str,
    when: SyntheticWhen,
    external_ref_update: Option<&'static str>,
}

struct Recovery {
    seen: Arc<Mutex<Vec<String>>>,
    lose_reply: Option<&'static str>,
    synthetic: Option<Synthetic>,
    before: Vec<(&'static str, Box<Request>)>,
    reply: Option<recovery::RecoveryReply>,
}

enum Relay {
    Static(StaticRelay),
    CaptureVersion,
    Hosted,
    ChangeId(&'static str, Arc<std::sync::atomic::AtomicBool>),
    LoseFirstReply(&'static str),
    ObserveSource { before: Option<Box<Request>> },
    Recovery(Recovery),
}

fn write_synthetic(client: &mut impl Write, external_ref_update: Option<&str>) {
    const BODY: &str = r#"{"error":{"reason":"unavailable","message":"The platform could not complete the request; try again shortly."}}"#;
    write!(
        client,
        "HTTP/1.1 503 Unavailable\r\nContent-Type: application/json\r\n"
    )
    .unwrap();
    if let Some(value) = external_ref_update {
        write!(client, "vibe-external-ref-update: {value}\r\n").unwrap();
    }
    write!(
        client,
        "Connection: close\r\nContent-Length: {}\r\n\r\n",
        BODY.len()
    )
    .unwrap();
    client.write_all(BODY.as_bytes()).unwrap();
}

// Observe the exact Version submission, including whatever receipt field the
// CLI uses. For direct push, observe every source exchange and withhold
// the first successful answer after the installation has finished the write.
fn relay(vm: &Vm, mode: Relay) -> (Acceptor, Machine, Receiver<Value>) {
    let mut address = vm.address();
    let host = vm.api_host();
    let (tx, rx) = sync_channel(if matches!(mode, Relay::Static(_)) {
        16
    } else {
        3
    });
    let mut lost = false;
    let mut static_intercepted = false;
    let proxy = Acceptor::start(move |mut client| {
        client.set_read_timeout(Some(WAIT)).unwrap();
        client.set_write_timeout(Some(WAIT)).unwrap();
        let bytes = read_head_lossy(&mut client);
        let start = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let incoming = requests(&bytes[..start]).remove(0);
        let mut words = incoming.line.split_whitespace();
        let method = words.next().unwrap();
        let path = words.next().unwrap();
        if let Relay::Static(trace) = &mode
            && let Some(expected) = trace.authorization.get()
            && method != "GET"
        {
            let mut auth = incoming
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"));
            assert!(auth.next().is_some_and(|(_, value)| value == expected));
            assert!(auth.next().is_none());
        }
        let mut upstream = Request::new(address, path, &host)
            .method(method)
            .timeout(WAIT);
        let mut length = 0;
        for (name, value) in incoming.headers {
            match name.to_ascii_lowercase().as_str() {
                "host" | "connection" => (),
                "content-length" => length = value.parse::<usize>().unwrap(),
                "transfer-encoding" => panic!("expected a bounded CLI body"),
                _ => upstream = upstream.header(&name, value),
            }
        }
        assert!(length <= 8 * 1024 * 1024);
        let mut body = vec![0; length];
        (&bytes[start..])
            .chain(&mut client)
            .read_exact(&mut body)
            .unwrap();
        if let Relay::Recovery(recovery) = &mode {
            recovery
                .seen
                .lock()
                .unwrap()
                .push(format!("{method} {path}"));
            for (route, change) in &recovery.before {
                if method == "POST" && *route == path {
                    let done = change.send();
                    assert!(
                        (200..300).contains(&done.status),
                        "before {route}: {}",
                        done.describe()
                    );
                }
            }
        }
        if let Relay::Recovery(recovery) = &mode
            && let Some(synthetic) = recovery.synthetic
            && synthetic.when == SyntheticWhen::Before
            && method == "POST"
            && path == synthetic.route
        {
            write_synthetic(&mut client, synthetic.external_ref_update);
            return;
        }
        let source = method == "POST" && path == SOURCE;
        if source
            && let Relay::ObserveSource {
                before: Some(change),
            } = &mode
        {
            change.send().expect_status(200);
        }
        let answer = upstream.body(&body).send();
        if let Relay::Static(trace) = &mode
            && trace.authorization.get().is_some()
            && (method != "GET" || path.contains("/static/"))
        {
            let event = static_exchange(method, path, &body, &answer);
            tx.try_send(event).unwrap();
            if !static_intercepted
                && trace.pause.here(method, path)
                && (200..300).contains(&answer.status)
            {
                static_intercepted = true;
                // The old answer is already complete. Only the next connection
                // goes to the new port. Neither the body nor the headers change.
                trace.paused.try_send(()).unwrap();
                address = trace.resume.recv_timeout(DEPLOY_TIMEOUT).unwrap();
                assert!(address.ip().is_loopback());
            }
        }
        if source && matches!(mode, Relay::ObserveSource { .. }) {
            tx.try_send(json!({"status":answer.status,"body":answer.json()}))
                .unwrap();
        }
        if matches!(mode, Relay::Hosted) && method == "POST" && path == SOURCE {
            tx.try_send(serde_json::from_slice(&body).unwrap()).unwrap();
            tx.try_send(answer.json()).unwrap();
        }
        let lose_reply = match &mode {
            Relay::LoseFirstReply(route) => Some(*route),
            Relay::Recovery(recovery) => recovery.lose_reply,
            _ => None,
        };
        if method == "POST" && lose_reply.is_some_and(|route| route == path) {
            let upload: Value = serde_json::from_slice(&body).unwrap();
            tx.try_send(json!({
                "request_id":upload.get("request_id").cloned().unwrap_or(Value::Null),
                "status":answer.status,
                "publication":answer.json()
            }))
            .unwrap();
            if !lost && (200..300).contains(&answer.status) {
                lost = true;
                return;
            }
        }
        if method == "POST"
            && path == VERSIONS
            && !matches!(
                &mode,
                Relay::LoseFirstReply(_) | Relay::Recovery(_) | Relay::Static(_)
            )
        {
            tx.try_send(serde_json::from_slice(&body).unwrap()).unwrap();
        }
        if let Relay::Recovery(recovery) = &mode
            && let Some(synthetic) = recovery.synthetic
            && synthetic.when == SyntheticWhen::AfterForward
            && method == "POST"
            && path == synthetic.route
        {
            tx.try_send(json!({"synthetic": synthetic.route, "status": answer.status}))
                .unwrap();
            assert!(
                (200..300).contains(&answer.status),
                "synthetic reply after upstream {} for {}",
                answer.status,
                synthetic.route
            );
            write_synthetic(&mut client, synthetic.external_ref_update);
            return;
        }
        if let Relay::Recovery(recovery) = &mode
            && let Some(reply) = &recovery.reply
            && recovery::handle_reply(reply, method, path, &answer, &body, &mut client, &tx)
        {
            return;
        }
        // Change only the id in one successful reply. Record that the
        // command reached this boundary so an earlier failure cannot pass.
        let altered;
        let payload = if let Relay::ChangeId(route, ref enabled) = mode
            && enabled.load(Ordering::SeqCst)
            && path == route
            && (200..300).contains(&answer.status)
            && (method == "POST" || path == PUSHES)
        {
            let mut reply = answer.json();
            let target = if path == VERSIONS {
                &mut reply["source"]
            } else {
                &mut reply
            };
            let id = target["application_id"].as_i64().unwrap();
            target["application_id"] = json!(id + 1);
            altered = serde_json::to_vec(&reply).unwrap();
            tx.try_send(json!({"altered":route})).unwrap();
            &altered[..]
        } else {
            answer.body()
        };
        write!(client, "HTTP/1.1 {} Reply\r\n", answer.status).unwrap();
        for (name, value) in answer.headers() {
            if !matches!(
                name.to_ascii_lowercase().as_str(),
                "connection" | "transfer-encoding" | "content-length"
            ) {
                write!(client, "{name}: {value}\r\n").unwrap();
            }
        }
        write!(
            client,
            "Connection: close\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        )
        .unwrap();
        client.write_all(payload).unwrap();
    });
    let machine = Machine::new();
    let args = sign_in_args(proxy.address(), &dana().in_groups(&[BUILDERS]));
    machine.run(&refs(&args)).ok_text();
    (proxy, machine, rx)
}

const SOURCE: &str = "/v1/applications/board/source";
const PUSHES: &str = "/v1/applications/board/pushes";
const VERSIONS: &str = "/v1/applications/board/versions";

const STATIC: &str = "/v1/applications/board/static";
const APPLICATIONS: &str = "/v1/applications";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pause {
    Never,
    Source,
    Missing,
    Uploaded,
}

impl Pause {
    // Match the legacy spelling too: even the old CLI must reach the race.
    fn here(self, method: &str, path: &str) -> bool {
        match self {
            Self::Never => false,
            Self::Source => method == "POST" && path == SOURCE,
            Self::Missing => method == "POST" && path.ends_with("/missing"),
            Self::Uploaded => method == "PUT" && path.starts_with(STATIC),
        }
    }
}

struct StaticRelay {
    authorization: Arc<OnceLock<String>>,
    pause: Pause,
    paused: SyncSender<()>,
    resume: Receiver<SocketAddr>,
}

// Keep only the facts under test. In particular do not put credentials, a
// project pack, a Version bundle or the file bytes in a failure diagnostic.
fn static_exchange(method: &str, path: &str, body: &[u8], answer: &Response) -> Value {
    let mut event = json!({"method":method,"path":path,"status":answer.status});
    if path == SOURCE || path == VERSIONS {
        let request: Value = serde_json::from_slice(body).unwrap();
        event["id"] = request["application_id"].clone();
    }
    if method == "POST" && path.ends_with("/missing") {
        event["query"] = serde_json::from_slice(body).unwrap();
    }
    if method == "PUT" {
        event["digest"] = json!(static_files::sha256_hex(body));
    }
    if (200..300).contains(&answer.status) {
        match path {
            APPLICATIONS | SOURCE => event["confirmed"] = answer.json()["application_id"].clone(),
            VERSIONS => event["confirmed"] = answer.json()["source"]["application_id"].clone(),
            _ if path.starts_with(STATIC) => event["reply"] = answer.json(),
            _ => (),
        }
    }
    event
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    Create,
    CreateReplace,
    Existing,
    Restore,
    Replace,
}

#[test]
fn deploy_uses_its_create_response_for_static_requests_and_version() {
    static_deployment(Lifecycle::Create, Pause::Never);
}

#[test]
fn deploy_skips_held_files_and_uploads_only_missing_files_for_the_approved_id() {
    static_deployment(Lifecycle::Existing, Pause::Never);
}

#[test]
fn restoring_the_approved_identity_allows_static_transfer_to_finish() {
    static_deployment(Lifecycle::Restore, Pause::Source);
}

#[test]
fn a_replacement_after_source_refuses_the_old_missing_request() {
    static_deployment(Lifecycle::Replace, Pause::Source);
}

#[test]
fn a_replacement_after_missing_refuses_the_old_put() {
    static_deployment(Lifecycle::Replace, Pause::Missing);
}

#[test]
fn a_replacement_after_static_upload_refuses_the_old_version() {
    // The last PUT has committed, but the CLI has not sent the Version yet.
    // This cannot observe a replacement inside Version handling, a read of
    // the replacement's inventory, or a refresh of its held files' sent_at.
    static_deployment(Lifecycle::Replace, Pause::Uploaded);
}

#[test]
fn a_created_deploy_replaced_after_source_keeps_created_without_claiming_a_survivor() {
    static_deployment(Lifecycle::CreateReplace, Pause::Source);
}

#[test]
fn a_created_deploy_replaced_after_missing_keeps_created_without_writing_to_the_replacement() {
    static_deployment(Lifecycle::CreateReplace, Pause::Missing);
}

fn static_deployment(lifecycle: Lifecycle, pause: Pause) {
    let vm = admin::start();
    let held = File::new("already.txt", "already here\n");
    let fresh = File::new("fresh.txt", "for the approved Application only\n");
    let mut files = vec![fresh.clone()];
    let original = if matches!(lifecycle, Lifecycle::Create | Lifecycle::CreateReplace) {
        None
    } else {
        let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
        let created = owner.create_application(APP).expect_status(201).json();
        if lifecycle != Lifecycle::Replace {
            static_files::put_file(&owner, APP, &held.bytes).expect_status(201);
            files.push(held);
        }
        Some(created["application_id"].as_i64().unwrap())
    };
    let project = static_project("static-identity", APP, Some(STATIC_PUBLIC), &files);
    let authorization = Arc::new(OnceLock::new());
    let (paused, reached) = sync_channel(1);
    let (release, resume) = sync_channel(1);
    let trace = StaticRelay {
        authorization: Arc::clone(&authorization),
        pause,
        paused,
        resume,
    };
    let (proxy, machine, captured) = relay(&vm, Relay::Static(trace));
    let consent = blackbox::deploy::source_target(&machine, &project.dir, None, &[]);
    if matches!(lifecycle, Lifecycle::Create | Lifecycle::CreateReplace) {
        assert!(consent.starts_with("create-"));
    }
    let credential = machine.kept_credential(&vm);
    assert!(authorization.set(format!("Bearer {credential}")).is_ok());
    let dir = &project.dir;
    let (vm, run) = std::thread::scope(move |scope| {
        let cli = scope.spawn(move || {
            let run = deploy(&machine, dir, &approved(&consent));
            // Disconnect the pause channel if the command stopped early.
            drop(proxy);
            run
        });
        let vm = if pause == Pause::Never {
            vm
        } else {
            reached
                .recv_timeout(DEPLOY_TIMEOUT)
                .expect("no successful reply to hold");
            let original = match original {
                Some(id) => id,
                None => {
                    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
                    owner.application(APP)["application_id"].as_i64().unwrap()
                }
            };
            let current = change_during_deploy(vm, lifecycle, original, &credential);
            release.try_send(current.address()).unwrap();
            current
        };
        (vm, cli.join().unwrap())
    });
    // The relay has joined. The bounded queue contains the whole sequence,
    // including any fallback, new creation, republication or stray Version.
    let events: Vec<_> = captured.try_iter().collect();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let active = owner.application(APP)["application_id"].as_i64().unwrap();
    let id = original.unwrap_or_else(|| {
        if lifecycle == Lifecycle::CreateReplace {
            events
                .iter()
                .find(|event| {
                    event["method"] == "POST"
                        && event["path"] == APPLICATIONS
                        && event["status"] == 201
                })
                .and_then(|event| event["confirmed"].as_i64())
                .expect("the deploy did not record its successful creation")
        } else {
            active
        }
    });
    assert!(id > 0);
    let replacing = matches!(lifecycle, Lifecycle::Replace | Lifecycle::CreateReplace);
    let created_then_replaced = lifecycle == Lifecycle::CreateReplace;
    assert_eq!(active != id, replacing);
    let pushes = owner.get(PUSHES).expect_status(200).json();
    let versions = owner.versions(APP);
    let absent = static_files::missing_of(&owner, APP, &files);
    if replacing {
        assert_eq!(absent, [fresh.sha256()], "{events:?}");
        assert_eq!(pushes["pushes"], json!([]), "{events:?}");
        assert!(versions.is_empty(), "{events:?}");
        let failure = denied(&run);
        if created_then_replaced {
            assert_eq!(failure["created"], json!(true), "{failure}");
            assert_created_replacement_failure(&failure);
        }
        // A server that just returns 404 on every identity route cannot pass.
        let current = missing_at(&owner, &active.to_string(), &absent);
        assert_eq!(current.expect_status(200).json(), json!({"missing":absent}));
    } else {
        let summary = run.ok_json();
        assert_eq!(summary["static"]["sent"], 1);
        assert!(absent.is_empty());
        assert_eq!(pushes["pushes"].as_array().unwrap().len(), 1);
        assert_eq!(pushes["pushes"][0]["git_commit"], head(dir));
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0]["source"]["application_id"], id);
        let listed = owner
            .get(&format!("{VERSIONS}/1/static"))
            .expect_status(200)
            .json();
        let entries = listed["files"].as_array().unwrap();
        assert_eq!(entries.len(), files.len());
        for file in &files {
            assert!(entries.contains(&file.entry()));
        }
    }
    let mut writes = events.iter();
    let mut next = |method: &str, path: &str| {
        let event = writes
            .next()
            .unwrap_or_else(|| panic!("missing {method} {path}: {events:?}"));
        assert_eq!(event["method"], method, "{events:?}");
        assert_eq!(event["path"], path, "{events:?}");
        event
    };
    if matches!(lifecycle, Lifecycle::Create | Lifecycle::CreateReplace) {
        let created = next("POST", APPLICATIONS);
        assert_eq!(created["status"], 201);
        assert_eq!(created["confirmed"], id);
    }
    let source = next("POST", SOURCE);
    assert_eq!(source["status"], 201);
    assert_eq!(source["id"], id);
    assert_eq!(source["confirmed"], id);
    let missing = next("POST", &format!("{STATIC}/{id}/missing"));
    let mut expected = files.iter().map(File::sha256).collect::<Vec<_>>();
    let mut asked: Vec<String> =
        serde_json::from_value(missing["query"]["sha256"].clone()).unwrap();
    expected.sort();
    asked.sort();
    assert_eq!(asked, expected);
    let digest = fresh.sha256();
    if replacing && pause == Pause::Source {
        assert_eq!(missing["status"], 404);
    } else {
        assert_eq!(missing["status"], 200);
        assert_eq!(missing["reply"], json!({"missing":[digest]}));
        let upload = next("PUT", &format!("{STATIC}/{id}/files/{digest}"));
        assert_eq!(upload["digest"], digest);
        if replacing && pause == Pause::Missing {
            assert_eq!(upload["status"], 404);
        } else {
            assert_eq!(upload["status"], 201);
            assert_eq!(
                upload["reply"],
                json!({"sha256":digest,"size":fresh.bytes.len()})
            );
            let version = next("POST", VERSIONS);
            assert_eq!(version["id"], id);
            if replacing {
                assert!((400..500).contains(&version["status"].as_u64().unwrap()));
            } else {
                assert_eq!(version["status"], 201);
                assert_eq!(version["confirmed"], id);
            }
        }
    }
    assert!(writes.next().is_none(), "unexpected request: {events:?}");
}

// A deploy that created the original Application only knows that its own
// creation happened. Once that identity is no longer the active one, its
// failure must not promise that the current same-name Application has no
// Version, survives, or receives the next deploy as its first Version.
fn assert_created_replacement_failure(failure: &Value) {
    let message = failure["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    for claim in [
        "which stays",
        "still exists",
        "now exists",
        "with no version",
        "nothing is at its address",
        "first version",
    ] {
        assert!(
            !message.contains(claim),
            "created deploy claimed `{claim}` after replacement: {message}"
        );
    }
}

fn change_during_deploy(vm: Vm, lifecycle: Lifecycle, id: i64, credential: &str) -> Vm {
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let published = owner.get(PUSHES).expect_status(200).json();
    assert_eq!(published["application_id"], id);
    assert_eq!(published["pushes"].as_array().unwrap().len(), 1);
    assert!(owner.versions(APP).is_empty());
    admin::delete(&owner, APP);
    let vm = match lifecycle {
        Lifecycle::Restore => {
            admin::restore(&vm, APP);
            vm
        }
        Lifecycle::Replace | Lifecycle::CreateReplace => {
            let current = admin::restart_after_expiry(vm, APP);
            let owner = current.api_as(&dana().in_groups(&[BUILDERS]));
            admin::create_when_free(|| owner.create_application(APP));
            current
        }
        Lifecycle::Create | Lifecycle::Existing => unreachable!(),
    };
    // This is the CLI's original credential, used directly at the live
    // listener. A stale connection or a lost sign-in cannot satisfy a 404.
    let history = blackbox::tool::bearer(&vm, PUSHES, credential)
        .send()
        .expect_status(200)
        .json();
    let active = history["application_id"].as_i64().unwrap();
    if lifecycle == Lifecycle::Restore {
        assert_eq!(history, published);
    } else {
        assert_ne!(active, id);
        assert_eq!(history["pushes"], json!([]));
    }
    vm
}

fn missing_at(api: &Api<'_>, id: &str, digests: &[String]) -> Response {
    api.post(
        &format!("{STATIC}/{id}/missing"),
        &json!({"sha256":digests}),
    )
}

fn put_at(api: &Api<'_>, id: &str, digest: &str, bytes: &[u8]) -> Response {
    api.request(&format!("{STATIC}/{id}/files/{digest}"))
        .method("PUT")
        .header("content-type", "application/octet-stream")
        .body(bytes)
        .timeout(WAIT)
        .send()
}

fn unavailable_identity(api: &Api<'_>, id: &str, files: &[File]) {
    for file in files {
        let digest = file.sha256();
        let query = missing_at(api, id, std::slice::from_ref(&digest));
        let upload = put_at(api, id, &digest, &file.bytes);
        for answer in [query, upload] {
            answer.expect_status(404);
            assert!(answer.header("location").is_none());
            assert!(answer.json().get("missing").is_none());
        }
    }
}

#[test]
fn a_current_identity_checks_authority_and_the_bytes_even_for_a_held_digest() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let created = owner.create_application(APP).expect_status(201).json();
    let id = created["application_id"].as_i64().unwrap().to_string();
    let held = File::new("held.txt", "held");
    let fresh = File::new("fresh.txt", "pending");
    let digests = [held.sha256(), fresh.sha256()];
    assert_eq!(
        missing_at(&owner, &id, &digests).expect_status(200).json(),
        json!({"missing":digests})
    );
    for status in [201, 200] {
        let answer = put_at(&owner, &id, &digests[0], &held.bytes);
        assert_eq!(
            answer.expect_status(status).json(),
            json!({"sha256":digests[0],"size":held.bytes.len()})
        );
    }
    blackbox::assert_api_error(
        &put_at(&owner, &id, &digests[0], b"fake"),
        422,
        "sha256-mismatch",
    );
    let other = vm.api_as(&alice());
    for answer in [
        missing_at(&other, &id, &digests),
        put_at(&other, &id, &digests[0], &held.bytes),
        put_at(&other, &id, &digests[1], &fresh.bytes),
    ] {
        blackbox::assert_api_error(&answer, 403, "not-a-contributor");
    }
    for invalid in [
        format!("0{id}"),
        format!("+{id}"),
        format!("-{id}"),
        "0".into(),
        "9223372036854775808".into(),
        "invalid".into(),
        String::new(),
    ] {
        for response in [
            missing_at(&owner, &invalid, &digests),
            put_at(&owner, &invalid, &digests[1], &fresh.bytes),
        ] {
            assert!(
                matches!(response.status, 400 | 404),
                "id {invalid:?}: {}",
                response.describe()
            );
        }
    }
    assert_eq!(
        missing_at(&owner, &id, &digests).expect_status(200).json(),
        json!({"missing":[digests[1]]})
    );
    assert_eq!(
        static_files::missing_of(&owner, APP, &[held, fresh]),
        [digests[1].clone()]
    );
    assert!(owner.versions(APP).is_empty());
}

#[test]
fn only_the_legacy_routes_can_stage_files_before_creation() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let files = [
        File::new("legacy.txt", "staged by the future owner"),
        File::new("stale.txt", "must not be claimed"),
    ];
    let digests = files.each_ref().map(File::sha256);
    unavailable_identity(&owner, "1", &files);
    assert_eq!(static_files::missing_of(&owner, APP, &files), digests);
    static_files::put_file(&owner, APP, &files[0].bytes).expect_status(201);
    unavailable_identity(&owner, "1", &files);
    owner.get_application(APP).expect_status(404);
    let created = owner.create_application(APP).expect_status(201).json();
    let id = created["application_id"].as_i64().unwrap().to_string();
    assert_eq!(
        missing_at(&owner, &id, &digests).expect_status(200).json(),
        json!({"missing":[digests[1]]})
    );
    put_at(&owner, &id, &digests[0], &files[0].bytes).expect_status(200);
    assert_eq!(
        static_files::missing_of(&owner, APP, &files),
        [digests[1].clone()]
    );
    assert!(owner.versions(APP).is_empty());
}

#[test]
fn stale_static_requests_cannot_claim_a_free_name_or_use_a_replacements_held_file() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let created = owner.create_application(APP).expect_status(201).json();
    let old = created["application_id"].as_i64().unwrap().to_string();
    let files = [
        File::new("held.txt", "held for the original"),
        File::new("new.txt", "not yet uploaded"),
    ];
    let digests = files.each_ref().map(File::sha256);
    put_at(&owner, &old, &digests[0], &files[0].bytes).expect_status(201);
    admin::delete(&owner, APP);
    unavailable_identity(&owner, &old, &files);
    admin::restore(&vm, APP);
    assert_eq!(
        missing_at(&owner, &old, &digests).expect_status(200).json(),
        json!({"missing":[digests[1]]})
    );
    put_at(&owner, &old, &digests[0], &files[0].bytes).expect_status(200);
    admin::delete(&owner, APP);
    let vm = admin::restart_after_expiry(vm, APP);
    // An API 404 alone also describes a retained name. Wait for release
    // without using creation as the probe: both stale calls must run first.
    let sql = platform_sql(&vm);
    blackbox::wait::until(
        "the expired board name is free for static staging",
        Duration::from_secs(30),
        Duration::from_millis(150),
        || {
            (sql.value("SELECT count(*) FROM applications WHERE name='board'")
                .as_deref()
                == Some("0"))
            .then_some(())
        },
    );
    let current = vm.api_as(&dana().in_groups(&[BUILDERS]));
    unavailable_identity(&current, &old, &files);
    current.get_application(APP).expect_status(404);
    let replacement = current.create_application(APP).expect_status(201).json();
    let new = replacement["application_id"].as_i64().unwrap().to_string();
    assert_ne!(old, new);
    assert_eq!(static_files::missing_of(&current, APP, &files), digests);
    put_at(&current, &new, &digests[0], &files[0].bytes).expect_status(201);
    unavailable_identity(&current, &old, &files);
    assert_eq!(
        missing_at(&current, &new, &digests)
            .expect_status(200)
            .json(),
        json!({"missing":[digests[1]]})
    );
    assert!(current.versions(APP).is_empty());
}

#[test]
fn deploy_never_adopts_a_different_id_during_publication() {
    for route in [CREATE, PUSHES, SOURCE, VERSIONS] {
        let vm = admin::start();
        let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
        if route != CREATE {
            owner.create_application(APP).expect_status(201);
        }
        let project = deploy_project("changed-identity", APP);
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (proxy, machine, captured) = relay(&vm, Relay::ChangeId(route, Arc::clone(&enabled)));
        let consent = blackbox::deploy::source_target(&machine, &project.dir, None, &[]);
        enabled.store(true, Ordering::SeqCst);
        let run = deploy(&machine, &project.dir, &approved(&consent));
        drop(proxy);
        assert!(
            captured.into_iter().any(|event| event["altered"] == route),
            "{route}: {}",
            run.describe()
        );
        denied(&run);
        let history = owner.get(PUSHES).expect_status(200).json();
        let pushes = history["pushes"].as_array().unwrap();
        // A reply changed after a successful write cannot undo that write.
        assert_eq!(
            pushes.len(),
            usize::from(matches!(route, SOURCE | VERSIONS)),
            "{route}"
        );
        assert_eq!(
            owner.versions(APP).len(),
            usize::from(route == VERSIONS),
            "{route}"
        );
    }
}

#[test]
fn creation_application_and_source_preflight_identify_the_same_application() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let created = owner.create_application(APP).expect_status(201).json();
    let id = created["application_id"].as_i64().unwrap();
    assert!(id > 0);
    assert_eq!(owner.application(APP)["application_id"], id);
    assert_eq!(
        owner.get(PUSHES).expect_status(200).json()["application_id"],
        id
    );
    let resources = owner.get("/v1/resources");
    resources.expect_status(200);
    assert_eq!(resources.headers_named("Vibe-Source"), ["2"]);
}

struct Hosted {
    upload: Value,
    publication: Value,
    version: Value,
}

fn hosted(vm: &Vm, dir: &Path) -> Hosted {
    let (_proxy, machine, captured) = relay(vm, Relay::Hosted);
    let consent = approval(&deploy(&machine, dir, &[]));
    deploy(&machine, dir, &approved(&consent)).ok_json();
    let next = || captured.recv_timeout(WAIT).unwrap();
    Hosted {
        upload: next(),
        publication: next(),
        version: next(),
    }
}

fn publish_base(vm: &Vm, dir: &Path) {
    let machine = signed_in(vm);
    let consent = approval(&push(&machine, dir, &[]));
    push(&machine, dir, &approved(&consent)).ok_json();
}

#[test]
fn old_tool_upload_and_version_cannot_initialize_a_replacement() {
    tool_after_reuse(None);
}

#[test]
fn old_tool_upload_and_version_cannot_advance_a_replacement_from_the_same_tip() {
    tool_after_reuse(Some("shared base"));
}

fn tool_after_reuse(base: Option<&str>) {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let project = deploy_project("original-upload", APP);
    let shared = base.map(|message| {
        let sha = head(&project.dir);
        publish_base(&vm, &project.dir);
        project.write("note.txt", "for original only");
        commit_all(&project.dir, message);
        sha
    });
    let Hosted {
        upload,
        publication,
        version,
    } = hosted(&vm, &project.dir);
    assert_eq!(upload.get("expected"), Some(&json!(shared)));
    let id = owner.application(APP)["application_id"].clone();
    assert_eq!(upload["application_id"], id);
    let prior = owner.get(PUSHES).expect_status(200).json();
    admin::delete(&owner, APP);
    assert!((400..500).contains(&owner.post(SOURCE, &upload).status));
    admin::restore(&vm, APP);
    assert_eq!(owner.application(APP)["application_id"], id);
    let retry = owner.post(SOURCE, &upload);
    assert!((200..300).contains(&retry.status));
    assert_eq!(retry.json()["receipt"], publication["receipt"]);
    assert_eq!(owner.get(PUSHES).expect_status(200).json(), prior);
    owner.send_version(APP, &version).expect_status(201);
    admin::delete(&owner, APP);
    let vm = admin::restart_after_expiry(vm, APP);
    let current = vm.api_as(&dana().in_groups(&[BUILDERS]));
    admin::create_when_free(|| current.create_application(APP));
    if let Some(sha) = &shared {
        git_ok(
            &project.dir,
            &["-c", "core.hooksPath=/dev/null", "reset", "--hard", sha],
        );
        publish_base(&vm, &project.dir);
    }
    let history = || current.get(PUSHES).expect_status(200).json();
    let before = history();
    assert_ne!(before["application_id"], id);
    let refs = || {
        let path = format!(
            "/v1/applications/board/git/{}/info/refs?service=git-upload-pack",
            before["application_id"]
        );
        current.get(&path).expect_status(200).body().to_vec()
    };
    let advertised = refs();
    assert!((400..500).contains(&current.send_version(APP, &version).status));
    let source = current.post(SOURCE, &upload);
    let submission = current.send_version(APP, &version);
    let pushes = history();
    assert_eq!(
        (
            pushes["pushes"].as_array().unwrap().len(),
            current.versions(APP).len()
        ),
        (usize::from(shared.is_some()), 0),
        "old source HTTP {}, Version HTTP {}",
        source.status,
        submission.status
    );
    assert_eq!(before, pushes);
    assert_eq!(advertised, refs());
    assert!((400..500).contains(&source.status));
    assert!((400..500).contains(&submission.status));
}

#[test]
fn hosted_publication_retries_return_the_server_receipt_even_after_restart() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let id = owner.create_application(APP).expect_status(201).json()["application_id"].clone();
    let project = deploy_project("hosted-retry", APP);
    let Hosted {
        upload,
        publication,
        version,
    } = hosted(&vm, &project.dir);
    assert_eq!(upload.get("expected"), Some(&Value::Null));
    assert!(upload.get("receipt").is_none());
    assert!(upload.get("confirmation").is_none());
    assert!(upload.get("pack").is_some_and(|pack| !pack.is_null()));
    let request = upload["request_id"].as_str().unwrap();
    assert_eq!(request.len(), 32);
    assert!(
        request
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let sha = head(&project.dir);
    for body in [&upload, &publication, &version] {
        assert_eq!(body["application_id"], id);
        assert_eq!(body["git_commit"], sha);
    }
    assert_eq!(publication["application"], APP);
    let receipt = publication["receipt"].as_str().unwrap();
    assert!(!receipt.is_empty());
    assert_ne!(receipt, request);
    assert_eq!(version["hosted_receipt"], receipt);
    let source = &owner.versions(APP)[0]["source"];
    assert_eq!(source["status"], "hosted");
    assert_eq!(source["application_id"], id);
    assert_eq!(source["receipt"], receipt);
    assert_eq!(
        owner.get_version(APP, 1).expect_status(200).json()["source"],
        *source
    );
    let history = owner.get(PUSHES).expect_status(200).json();
    assert_eq!(history["pushes"].as_array().unwrap().len(), 1);
    let retry = |vm: &Vm| {
        let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
        let answer = api.post(SOURCE, &upload);
        assert!((200..300).contains(&answer.status));
        assert_eq!(answer.json(), publication);
        assert_eq!(api.get(PUSHES).expect_status(200).json(), history);
    };
    retry(&vm);
    let vm = vm.restart();
    retry(&vm);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let members = [user("alice")];
    contributors_ok(&owner, &vm, APP, &add(&members));
    let other = vm.api_as(&alice());
    assert!((400..500).contains(&other.send_version(APP, &version).status));
    assert!((400..500).contains(&other.post(SOURCE, &upload).status));
    contributors_ok(&owner, &vm, APP, &remove(&members));
    assert!((400..500).contains(&other.post(SOURCE, &upload).status));
    let mut next = upload.clone();
    next["expected"] = json!(sha);
    // Valid starting tip, but the previous request id belongs to another publication.
    assert!((400..500).contains(&owner.post(SOURCE, &next).status));
    let fresh = if request.starts_with('a') { "b" } else { "a" }.repeat(32);
    next["request_id"] = json!(fresh);
    for field in [
        "application_id",
        "expected",
        "git_commit",
        "pack",
        "request_id",
    ] {
        let mut missing = next.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            (400..500).contains(&owner.post(SOURCE, &missing).status),
            "{field}"
        );
    }
    for (field, value) in [
        ("receipt", json!(receipt)),
        ("receipt", Value::Null),
        ("request_id", json!("A".repeat(32))),
        ("request_id", json!("a".repeat(31))),
        ("application_id", Value::Null),
        ("application_id", json!(0)),
    ] {
        let mut invalid = next.clone();
        invalid[field] = value;
        assert!(
            (400..500).contains(&owner.post(SOURCE, &invalid).status),
            "{field}"
        );
    }
    assert_eq!(owner.get(PUSHES).expect_status(200).json(), history);
    let answer = owner.post(SOURCE, &next);
    assert!((200..300).contains(&answer.status));
    let second = answer.json();
    assert!(
        second["receipt"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s != receipt)
    );
}

#[test]
fn only_omitting_both_version_fields_means_legacy_unverified_source() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let project = deploy_project("verified-version", APP);
    let Hosted { mut version, .. } = hosted(&vm, &project.dir);
    let reject = |body: &Value| {
        let answer = owner.send_version(APP, body);
        assert!(
            (400..500).contains(&answer.status),
            "Version HTTP {}",
            answer.status
        );
    };
    for field in ["application_id", "hosted_receipt"] {
        let mut partial = version.clone();
        partial.as_object_mut().unwrap().remove(field);
        reject(&partial);
        partial[field] = Value::Null;
        reject(&partial);
    }
    for (field, value) in [
        ("application_id", json!(0)),
        ("application_id", json!("1")),
        (
            "application_id",
            json!(version["application_id"].as_i64().unwrap() + 1),
        ),
        ("hosted_receipt", json!("")),
        ("hosted_receipt", json!(42)),
        ("hosted_receipt", json!("unissued")),
    ] {
        let mut invalid = version.clone();
        invalid[field] = value;
        reject(&invalid);
    }
    version["application_id"] = Value::Null;
    version["hosted_receipt"] = Value::Null;
    reject(&version);
    for field in ["application_id", "hosted_receipt"] {
        let mut single_null = version.clone();
        single_null.as_object_mut().unwrap().remove(field);
        reject(&single_null);
    }
    assert_eq!(owner.versions(APP).len(), 1);
    version.as_object_mut().unwrap().remove("application_id");
    version.as_object_mut().unwrap().remove("hosted_receipt");
    let legacy = owner.send_version(APP, &version).expect_status(201).json();
    assert_eq!(legacy["source"]["status"], "unverified");
    assert_eq!(owner.versions(APP)[1]["source"], legacy["source"]);
}

struct Published {
    submission: Value,
    source: Value,
}

impl Published {
    fn deploy_first(site: &Installation, vm: &Vm, dir: &Path) -> Self {
        let (_proxy, machine, captured) = relay(vm, Relay::CaptureVersion);
        let consent = approval(&deploy(&machine, dir, &[]));
        deploy(&machine, dir, &approved(&consent)).ok_json();
        let submission = captured.recv_timeout(WAIT).unwrap();
        let source = vm.api_as(&dana().in_groups(&[BUILDERS])).versions(APP)[0]["source"].clone();
        private(&source.to_string());
        assert_eq!(source["status"], "external");
        assert_eq!(source["application_id"], site.binding["application_id"]);
        assert_eq!(submission["application_id"], source["application_id"]);
        assert_eq!(source["repository"], site.binding["repository"]);
        assert_eq!(source["ref"], format!("refs/heads/vibe/{}", head(dir)));
        let receipt = source["receipt"].as_str().unwrap();
        assert!(!receipt.is_empty() && submission.to_string().contains(receipt));
        Self { submission, source }
    }

    fn history(&self, vm: &Vm, count: usize) {
        let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
        let versions = api.versions(APP);
        assert_eq!(versions.len(), count);
        assert_eq!(versions[0]["source"], self.source);
        assert_eq!(
            api.get_version(APP, 1).expect_status(200).json()["source"],
            self.source
        );
        private(&format!("{:?}", vm.lines()));
    }

    fn reject_write(&self, vm: &Vm) {
        let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
        let mut change = self.submission.clone();
        change["migrations"] = json!([Migration::new(
            "0000_revision",
            &["CREATE TABLE revision_probe (id integer PRIMARY KEY);"]
        )
        .to_json()]);
        for body in [&self.submission, &change] {
            let answer = api.send_version(APP, body);
            assert!(
                matches!(answer.status, 400..=499 | 503),
                "{}",
                answer.describe()
            );
        }
        assert!(
            OwnDatabase::find(vm.platform(), APP).is_none_or(|db| !db.has_table("revision_probe"))
        );
        self.history(vm, 1);
    }
}

#[test]
fn changing_only_the_repository_invalidates_the_receipt_but_preserves_version_history() {
    let site = Installation::new();
    let old = site.bound(1);
    let project = deploy_project("moved-repository", APP);
    let dir = &project.dir;
    let published = Published::deploy_first(&site, &old, dir);
    let before = site.contacts();
    drop(old);

    git_ok(
        site.files.dir(),
        &["init", "--bare", "--template=", "-b", "main", "moved.git"],
    );
    let mut moved = site.binding.clone();
    moved["repository"] = json!(format!("https://localhost:{}/moved.git", site.front.port()));
    let current = Vm::start(&site.options(&json!({"revision":2,"bindings":[moved]})));
    published.reject_write(&current);
    assert_eq!(site.contacts(), before);

    let machine = signed_in(&current);
    let consent = approval(&deploy(&machine, dir, &[]));
    deploy(&machine, dir, &approved(&consent)).ok_json();
    published.history(&current, 2);
    let api = current.api_as(&dana().in_groups(&[BUILDERS]));
    let version = api.get_version(APP, 2).expect_status(200).json();
    assert_eq!(version["source"]["repository"], moved["repository"]);
    assert_eq!(version["source"]["ref"], published.source["ref"]);
    assert_ne!(version["source"]["receipt"], published.source["receipt"]);
    assert_eq!(site.updates(), 2);
}

#[test]
fn token_rotation_invalidates_existing_receipts_before_migrations() {
    let site = Installation::new();
    let old = site.bound(1);
    let project = deploy_project("rotate-receipt", APP);
    let published = Published::deploy_first(&site, &old, &project.dir);
    let before = site.contacts();
    site.rotate(SECOND);
    let current = site.bound(2);
    published.reject_write(&current);
    published.reject_write(&old);
    assert_eq!(site.contacts(), before);
}

#[test]
fn token_rotation_fences_the_live_process_and_old_approval() {
    let site = Installation::new();
    let old = site.bound(1);
    let project = deploy_project("rotate-in-place", APP);
    let dir = &project.dir;
    let published = Published::deploy_first(&site, &old, dir);
    let machine = signed_in(&old);
    let sha = commit_all(dir, "not on the remote yet");
    let stale = approval(&push(&machine, dir, &[]));
    let before = site.contacts();
    site.rotate(SECOND);
    let current = site.bound(2);
    let fresh = signed_in(&current);
    denied(&push(&machine, dir, &approved(&stale)));
    assert_eq!(site.contacts(), before, "stale instance contacted Git");
    let renewed = approval(&push(&fresh, dir, &approved(&stale)));
    assert_ne!(renewed, stale);
    let consent = approval(&push(&fresh, dir, &[]));
    assert_eq!(renewed, consent);
    assert_eq!(
        blackbox::deploy::source_target(&fresh, dir, Some(APP), &[]),
        consent
    );
    denied(&push(&machine, dir, &approved(&consent)));
    assert_eq!(site.contacts(), before);
    // A late starter presents the entire previously valid snapshot while
    // both instances are still serving. It must not revive the old binding.
    site.rotate(FIRST);
    site.reject(&site.options(&json!({"revision":1,"bindings":[site.binding]})));
    site.rotate(SECOND);
    assert_eq!(site.contacts(), before);
    assert_eq!(
        push(&fresh, dir, &approved(&consent)).ok_json()["git_commit"],
        sha
    );
    assert_eq!(site.updates(), 2);
    published.history(&old, 1);
}

#[test]
fn simultaneous_starts_leave_only_the_highest_revision_writable() {
    let site = Installation::new();
    let old = site.bound(1);
    let project = deploy_project("competing-revisions", APP);
    let dir = &project.dir;
    let earlier = signed_in(&old);
    let stale = approval(&push(&earlier, dir, &[]));

    // Revision 2 preserves the original binding. Its instance, if it starts,
    // would be able to use the original approval until revision 3 commits.
    // Neither file nor either credential changes during the race.
    let low = site.snapshot("low.json", &json!({"revision":2,"bindings":[site.binding]}));
    let next = site.files.write("next-bearer", SECOND.as_bytes());
    set_mode(&next, 0o600);
    let mut replacement = site.binding.clone();
    replacement["credential_file"] = json!(next);
    let high = site.snapshot("high.json", &json!({"revision":3,"bindings":[replacement]}));
    site.require_bearer(SECOND);

    // Both participants reach the gate before either starts. Every receive
    // and both launches have deadlines; neither commit order is prescribed.
    let (lower, higher) = std::thread::scope(|scope| {
        let (ready, waiting) = sync_channel(1);
        let (release, gate) = sync_channel(1);
        let (finished, result) = sync_channel(1);
        let options = low.clone();
        let _starter = scope.spawn(move || {
            ready.try_send(()).unwrap();
            gate.recv_timeout(WAIT).unwrap();
            assert!(finished.try_send(Vm::try_start(&options, WAIT)).is_ok());
        });
        waiting.recv_timeout(WAIT).unwrap();
        release.try_send(()).unwrap();
        let higher = Vm::try_start(&high, WAIT).unwrap();
        (result.recv_timeout(WAIT).unwrap(), higher)
    });
    let winner = signed_in(&higher);
    let fresh = approval(&push(&winner, dir, &[]));
    denied(&push(&earlier, dir, &approved(&stale)));
    assert_eq!(approval(&push(&winner, dir, &approved(&stale))), fresh);
    match lower {
        Ok(vm) => {
            let losing = signed_in(&vm);
            denied(&push(&losing, dir, &approved(&stale)));
            denied(&push(&losing, dir, &approved(&fresh)));
        }
        Err(diagnostic) => startup_refused(&diagnostic),
    }
    assert_eq!(site.contacts(), (0, 0));
    assert_eq!(
        push(&winner, dir, &approved(&fresh)).ok_json()["git_commit"],
        head(dir)
    );
    assert_eq!(site.updates(), 1);
    drop(old);
    drop(higher);
    // Check the durable winner before a successful restart could repair it.
    site.reject(&low);
    let restarted = Vm::start(&high);
    push(&signed_in(&restarted), dir, &approved(&fresh)).ok_json();
    assert_eq!(site.updates(), 1);
}

#[test]
fn missing_or_different_vault_key_cannot_replace_or_reset_an_accepted_binding() {
    let site = Installation::new();
    let original = site.snapshot(
        "original.json",
        &json!({"revision":5,"bindings":[site.binding]}),
    );
    let vm = Vm::start(&original);
    let project = deploy_project("vault-recovery", APP);
    let dir = &project.dir;
    let consent = approval(&push(&signed_in(&vm), dir, &[]));
    drop(vm);

    let wrong = blackbox::sealed::another_key();
    let older = site.snapshot(
        "older.json",
        &json!({"revision":4,"bindings":[site.binding]}),
    );
    let proposed = site.snapshot(
        "proposed.json",
        &json!({"revision":6,"bindings":[site.binding]}),
    );
    for (options, token) in [
        (original.clone().without_secret_key(), FIRST),
        (
            original.clone().env("VIBE_SECRET_KEY", wrong.expose()),
            FIRST,
        ),
        (proposed.clone().without_secret_key(), SECOND),
        (proposed.env("VIBE_SECRET_KEY", wrong.expose()), SECOND),
    ] {
        // Even a higher revision cannot replace material the Vault cannot
        // open. Reusing the same URL and path forces a credential comparison.
        site.rotate(token);
        let before = site.contacts();
        match Vm::try_start(&options, WAIT) {
            Err(diagnostic) => startup_refused(&diagnostic),
            Ok(peer) => {
                // A serving instance must fail closed for this Application.
                let machine = signed_in(&peer);
                denied(&push(&machine, dir, &approved(&consent)));
                let error = denied(&push(&machine, dir, &[UPLOAD]));
                if let Some(offered) = error["confirmation"].as_str() {
                    denied(&push(&machine, dir, &approved(offered)));
                }
                private(&format!("{:?}", peer.lines()));
            }
        }
        assert_eq!(site.contacts(), before);
        site.rotate(FIRST);
        site.reject(&older);
        let restored = Vm::start(&original);
        assert_eq!(
            push(&signed_in(&restored), dir, &approved(&consent)).ok_json()["git_commit"],
            head(dir)
        );
        assert_eq!(site.updates(), 1);
    }
}

#[test]
fn failed_starts_leave_the_snapshot_intact_and_unchanged_revisions_preserve_authority() {
    let site = Installation::new();
    let vm = site.bound(7);
    let project = deploy_project("stable-revision", APP);
    let dir = &project.dir;
    let published = Published::deploy_first(&site, &vm, dir);
    let consent = approval(&push(&signed_in(&vm), dir, &[]));
    drop(vm);
    let before = site.contacts();
    site.rotate(SECOND);
    site.reject(&site.options(&json!({"revision":7,"bindings":[site.binding]})));
    site.rotate(FIRST);
    let mut moved = site.binding.clone();
    moved["repository"] = json!(format!("https://localhost:{}/other.git", site.front.port()));
    site.reject(&site.options(&json!({"revision":7,"bindings":[moved]})));
    let alternate = site.files.write("alternate", FIRST.as_bytes());
    set_mode(&alternate, 0o600);
    let mut changed_path = site.binding.clone();
    changed_path["credential_file"] = json!(alternate);
    site.reject(&site.options(&json!({"revision":7,"bindings":[changed_path]})));
    site.reject(&site.options(&json!({"revision":6,"bindings":[site.binding]})));
    site.reject(&site.options(&json!({"revision":7,"bindings":[]})));
    site.reject(&site.options(&json!({"bindings":[site.binding]})));
    for invalid in [
        json!(0),
        json!(-1),
        json!("8"),
        json!(1.5),
        json!(9223372036854775808_u64),
    ] {
        site.reject(&site.options(&json!({"revision":invalid,"bindings":[site.binding]})));
    }
    let absent = site.files.dir().join("absent");
    site.reject(&site.base.clone().env(CONFIG, absent.to_str().unwrap()));
    assert_eq!(site.contacts(), before);
    site.rotate(&format!("{FIRST}\n"));
    for (revision, count) in [(7, 2), (8, 3)] {
        let snapshot = json!({"revision":revision,"bindings":[site.binding]});
        let options = site.options(&snapshot);
        site.files.write(
            "snapshot.json",
            &serde_json::to_vec_pretty(&snapshot).unwrap(),
        );
        let vm = Vm::start(&options);
        vm.api_as(&dana().in_groups(&[BUILDERS]))
            .send_version(APP, &published.submission)
            .expect_status(201);
        published.history(&vm, count);
        push(&signed_in(&vm), dir, &approved(&consent)).ok_json();
        assert_eq!(site.updates(), 1);
    }
    site.reject(&site.options(&json!({"revision":7,"bindings":[site.binding]})));
}

#[test]
fn removing_the_last_binding_keeps_the_revision_and_reenablement_needs_fresh_authority() {
    let site = Installation::new();
    let vm = site.bound(1);
    let project = deploy_project("removed-revision", APP);
    let dir = &project.dir;
    let published = Published::deploy_first(&site, &vm, dir);
    let old = approval(&push(&signed_in(&vm), dir, &[]));
    drop(vm);
    let before = site.contacts();
    let empty = site.options(&json!({"revision":2,"bindings":[]}));
    let removed = Vm::start(&empty).restart();
    let machine = signed_in(&removed);
    let refusal = denied(&push(&machine, dir, &[UPLOAD]));
    if let Some(offered) = refusal["confirmation"].as_str() {
        denied(&push(&machine, dir, &approved(offered)));
    }
    denied(&push(&machine, dir, &approved(&old)));
    published.reject_write(&removed);
    drop(removed);
    for revision in [1, 2] {
        site.reject(&site.options(&json!({"revision":revision,"bindings":[site.binding]})));
    }
    let enabled = site.bound(3);
    published.reject_write(&enabled);
    let current = signed_in(&enabled);
    assert_ne!(approval(&push(&current, dir, &approved(&old))), old);
    assert_eq!(site.contacts(), before);
    let fresh = approval(&deploy(&current, dir, &[]));
    deploy(&current, dir, &approved(&fresh)).ok_json();
    published.history(&enabled, 2);
    assert_eq!(site.updates(), 1);
}

#[test]
fn an_unconfigured_peer_reads_history_without_revoking_the_current_binding() {
    let site = Installation::new();
    drop(site.bound(1));
    site.rotate(SECOND);
    let active = site.bound(2);
    let project = deploy_project("missing-snapshot", APP);
    let dir = &project.dir;
    let published = Published::deploy_first(&site, &active, dir);
    let builder = signed_in(&active);
    commit_all(dir, "approved on the configured instance");
    let valid = approval(&push(&builder, dir, &[]));
    let before = site.contacts();
    let peer = Vm::start(&site.base);
    published.reject_write(&peer);
    let unverified = peer
        .api_as(&dana().in_groups(&[BUILDERS]))
        .send_bundle(APP, &blackbox::fixture_bundle(blackbox::sharing::TRACED));
    assert!(
        matches!(unverified.status, 400..=499 | 503),
        "{}",
        unverified.describe()
    );
    let other = signed_in(&peer);
    let refusal = denied(&push(&other, dir, &[UPLOAD]));
    if let Some(offered) = refusal["confirmation"].as_str() {
        denied(&push(&other, dir, &approved(offered)));
    }
    denied(&push(&other, dir, &approved(&valid)));
    let refusal = denied(&deploy(&other, dir, &[UPLOAD]));
    if let Some(offered) = refusal["confirmation"].as_str() {
        denied(&deploy(&other, dir, &approved(offered)));
    }
    assert_eq!(site.contacts(), before);
    active
        .api_as(&dana().in_groups(&[BUILDERS]))
        .send_version(APP, &published.submission)
        .expect_status(201);
    push(&builder, dir, &approved(&valid)).ok_json();
    assert_eq!(site.updates(), 2);
    published.history(&peer, 2);
}

#[test]
fn two_current_contributors_cannot_trade_confirmations() {
    let site = Installation::new();
    let vm = site.bound(1);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    contributors_ok(&owner, &vm, APP, &add(&[user("alice")]));
    let first = signed_in(&vm);
    let second = signed_in_as(&vm, &alice().in_groups(&[BUILDERS]));
    let project = deploy_project("trade-confirmations", APP);
    let dir = &project.dir;
    let a = approval(&push(&first, dir, &[]));
    let b = approval(&push(&second, dir, &[]));
    assert_ne!(a, b);
    assert_eq!(approval(&push(&first, dir, &approved(&b))), a);
    assert_eq!(approval(&push(&second, dir, &approved(&a))), b);
    assert_eq!(site.contacts(), (0, 0));
    push(&first, dir, &approved(&a)).ok_json();
    push(&second, dir, &approved(&b)).ok_json();
    assert_eq!(site.updates(), 1);
}

#[test]
fn direct_push_loses_the_installations_answer_and_retries_without_another_update() {
    let site = Installation::new();
    let vm = site.bound(1);
    repeat_push_after_loss(&vm, Some(&site));
}

#[test]
fn hosted_cli_retry_and_deliberate_same_tip_push_each_record_a_new_publication() {
    let vm = admin::start();
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .create_application(APP)
        .expect_status(201);
    repeat_push_after_loss(&vm, None);
}

fn repeat_push_after_loss(vm: &Vm, external: Option<&Installation>) {
    let (_proxy, machine, captured) = relay(vm, Relay::LoseFirstReply(SOURCE));
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let id = owner.application(APP)["application_id"].as_i64().unwrap();
    let project = deploy_project("lost-cli-reply", APP);
    let dir = &project.dir;
    let sha = head(dir);
    let preflight = denied(&push(&machine, &dir.join("absent"), &[UPLOAD]));
    assert_ne!(preflight["external_push_may_remain"], true);
    let local = preflight["message"].as_str().unwrap().to_lowercase();
    assert!(!local.contains("may have changed") && !local.contains("might have changed"));
    let mut requests = BTreeSet::new();
    let mut receipts = BTreeSet::new();
    let mut previous = Vec::new();
    let mut lost = None;
    // Each command gets approval again. No captured body is replayed here.
    for count in 1..=3 {
        let consent = approval(&push(&machine, dir, &[]));
        if count == 1
            && let Some(site) = external
        {
            assert_eq!(site.contacts(), (0, 0));
        }
        assert!(captured.try_recv().is_err());
        let run = push(&machine, dir, &approved(&consent));
        let exchange = captured.recv_timeout(WAIT).unwrap();
        assert!(captured.try_recv().is_err(), "CLI repeated the source POST");
        assert!((200..300).contains(&exchange["status"].as_u64().unwrap()));
        let request = exchange["request_id"].as_str().unwrap();
        assert_eq!(request.len(), 32);
        assert!(
            request
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert!(requests.insert(request.to_owned()));
        let publication = &exchange["publication"];
        private(&publication.to_string());
        assert_eq!(publication["application"], APP);
        assert_eq!(publication["application_id"], id);
        assert_eq!(publication["git_commit"], sha);
        let receipt = publication["receipt"].as_str().unwrap();
        assert!(!receipt.is_empty() && receipt != request);
        assert!(receipts.insert(receipt.to_owned()));
        if count == 1 {
            lost = Some(denied(&run));
        } else {
            assert_eq!(run.ok_json()["git_commit"], sha);
        }

        let history = machine.run(&["pushes", APP, "--json"]).ok_json();
        let rows = history["pushes"].as_array().unwrap();
        assert_eq!(rows.len(), count);
        assert_eq!(rows[0]["git_commit"], sha);
        assert_eq!(rows[1..], previous);
        previous = rows.clone();
        assert!(owner.versions(APP).is_empty());
        if let Some(site) = external {
            let bare = site.files.dir().join("board.git");
            assert_eq!(
                git_ok(&bare, &["rev-parse", &format!("refs/heads/vibe/{sha}")]).trim(),
                sha
            );
            assert_eq!(site.updates(), 1);
        } else {
            let path = format!("/v1/applications/{APP}/git/{id}/info/refs?service=git-upload-pack");
            let refs = owner.get(&path);
            assert!(
                refs.expect_status(200)
                    .text()
                    .contains(&format!("{sha} refs/heads/main"))
            );
        }
    }
    recovery_guidance(&lost.unwrap(), external);
}

#[test]
fn hosted_deploy_loses_source_reply() {
    hosted_deploy_loss(SOURCE);
}

#[test]
fn hosted_deploy_loses_version_reply() {
    hosted_deploy_loss(VERSIONS);
}

fn hosted_deploy_loss(route: &'static str) {
    let vm = admin::start();
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .create_application(APP)
        .expect_status(201);
    deploy_loss(&vm, None, route);
}

#[test]
fn external_deploy_loses_source_reply() {
    let site = Installation::new();
    deploy_loss(&site.bound(1), Some(&site), SOURCE);
}

#[test]
fn external_deploy_loses_version_reply() {
    let site = Installation::new();
    deploy_loss(&site.bound(1), Some(&site), VERSIONS);
}

fn deploy_loss(vm: &Vm, external: Option<&Installation>, route: &'static str) {
    let (_proxy, machine, captured) = relay(vm, Relay::LoseFirstReply(route));
    let project = deploy_project("lost-deploy-reply", APP);
    let consent = approval(&deploy(&machine, &project.dir, &[]));
    let failure = denied(&deploy(&machine, &project.dir, &approved(&consent)));
    let exchange = captured.recv_timeout(WAIT).unwrap();
    assert!((200..300).contains(&exchange["status"].as_u64().unwrap()));
    assert!(captured.try_recv().is_err());
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let history = owner.get(PUSHES).expect_status(200).json();
    assert_eq!(history["pushes"].as_array().unwrap().len(), 1);
    assert_eq!(history["pushes"][0]["git_commit"], head(&project.dir));
    assert_eq!(owner.versions(APP).len(), usize::from(route == VERSIONS));
    if let Some(site) = external {
        assert_eq!(site.updates(), 1);
    }
    recovery_guidance(&failure, external);
}

fn recovery_guidance(failure: &Value, external: Option<&Installation>) {
    let words = failure["message"].as_str().unwrap().to_lowercase();
    if external.is_some() {
        external_warning(failure);
    } else {
        assert_ne!(failure["external_push_may_remain"], true, "{words}");
        assert!(
            !words.contains("external") && !words.contains("remote may"),
            "{words}"
        );
    }
    assert!(
        words.contains("vibe pushes") && words.contains("vibe versions"),
        "{words}"
    );
    assert!(
        ["another", "additional", "new", "duplicate", "again"]
            .iter()
            .any(|s| words.contains(s))
            && ["audit", "record", "entry", "history"]
                .iter()
                .any(|s| words.contains(s)),
        "{words}"
    );
}

fn external_warning(failure: &Value) {
    assert_eq!(failure["external_push_may_remain"], true);
    let words = failure["message"].as_str().unwrap().to_lowercase();
    assert!(
        (words.contains("may") || words.contains("might"))
            && (words.contains("remote") || words.contains("external")),
        "{words}"
    );
    assert!(
        words.contains("ref")
            && (words.contains("check") || words.contains("verify"))
            && words.contains("retr")
            && (words.contains("approv") || words.contains("confirm")),
        "{words}"
    );
}

#[derive(Clone, Copy)]
enum Refusal {
    LostReplyAndReadback,
    RemovedAfterUpdate,
    RemovedBeforeUpload,
}

#[test]
fn push_warns_on_platform_4xx_after_lost_git_reply_and_failed_readback() {
    external_refusal(push, Refusal::LostReplyAndReadback);
}

#[test]
fn deploy_warns_on_platform_4xx_after_lost_git_reply_and_failed_readback() {
    external_refusal(deploy, Refusal::LostReplyAndReadback);
}

#[test]
fn push_warns_when_the_final_contributor_check_refuses_after_remote_update() {
    external_refusal(push, Refusal::RemovedAfterUpdate);
}

#[test]
fn deploy_warns_when_the_final_contributor_check_refuses_after_remote_update() {
    external_refusal(deploy, Refusal::RemovedAfterUpdate);
}

#[test]
fn refusal_before_contacting_external_git_has_no_remote_warning() {
    for command in [push, deploy] {
        external_refusal(command, Refusal::RemovedBeforeUpload);
    }
}

#[test]
fn hosted_source_refusal_has_no_remote_warning() {
    for command in [push, deploy] {
        let vm = admin::start();
        vm.api_as(&dana().in_groups(&[BUILDERS]))
            .create_application(APP)
            .expect_status(201);
        source_refusal(&vm, None, command, Refusal::RemovedBeforeUpload);
    }
}

type Publish = fn(&Machine, &Path, &[&str]) -> Run;

fn external_refusal(command: Publish, refusal: Refusal) {
    let site = Installation::new();
    let vm = site.bound(1);
    source_refusal(&vm, Some(&site), command, refusal);
}

// Git commits the ref before either failure. Lose the reply and every
// subsequent advertisement, or let verification succeed with Dana removed.
fn interrupt_after_update(site: &Installation, removal: Option<Request>) {
    let root = Mutex::new(site.files.dir().to_owned());
    let receives = Arc::clone(&site.receives);
    site.origin.script(move |request| {
        if request.header_all("authorization") != [format!("Bearer {FIRST}")] {
            return Reply::new(401);
        }
        let root = root.lock().unwrap();
        if removal.is_none() && receives.load(Ordering::SeqCst) > 0 {
            return Reply::new(503);
        }
        let reply = rpc(&root, request, &receives);
        if request.method == "POST" {
            let Some(change) = &removal else {
                return Reply::closes();
            };
            change.send().expect_status(200);
        }
        reply
    });
}

fn source_refusal(vm: &Vm, external: Option<&Installation>, command: Publish, refusal: Refusal) {
    // Editing the Contributor list waits for publication's Application lock.
    // Group membership can change independently while Git is answering.
    const CREW: &str = "publishers";
    create_ok(vm, CREW, None);
    add_users(vm, CREW, &["dana"]);
    let builder = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let contributors = add(&[user("alice"), platform_group(CREW)]);
    contributors_ok(&builder, vm, APP, &contributors);
    let observer = vm.api_as(&alice());
    contributors_ok(&observer, vm, APP, &remove(&[user("dana")]));
    let remove_dana = || {
        vm.api_as(&administrator())
            .request(&members_path(CREW))
            .method("POST")
            .json(&json!({"remove":[{"user":"dana"}]}))
    };
    let before = match refusal {
        Refusal::RemovedBeforeUpload => Some(Box::new(remove_dana())),
        Refusal::RemovedAfterUpdate => {
            interrupt_after_update(external.unwrap(), Some(remove_dana()));
            None
        }
        Refusal::LostReplyAndReadback => {
            interrupt_after_update(external.unwrap(), None);
            None
        }
    };
    let (_proxy, machine, captured) = relay(vm, Relay::ObserveSource { before });
    let project = deploy_project("source-refused", APP);
    let sha = head(&project.dir);
    let consent = approval(&command(&machine, &project.dir, &[]));
    let run = command(&machine, &project.dir, &approved(&consent));
    private(&run.stdout);
    private(&run.stderr);
    let exchange = captured.recv_timeout(WAIT).unwrap();
    assert!(captured.try_recv().is_err());
    private(&exchange.to_string());
    assert!(
        (400..500).contains(&exchange["status"].as_u64().unwrap()),
        "{exchange}"
    );
    let api = &exchange["body"]["error"];
    run.json_error(3, api["reason"].as_str().unwrap());
    let failure = denied(&run);
    let message = failure["message"].as_str().unwrap();
    assert!(
        message.contains(api["message"].as_str().unwrap()),
        "{message}"
    );
    if !matches!(refusal, Refusal::LostReplyAndReadback) {
        assert_eq!(api["reason"], "not-a-contributor");
        builder.get(PUSHES).expect_status(403);
    }
    assert_eq!(
        observer.get(PUSHES).expect_status(200).json()["pushes"],
        json!([])
    );
    assert!(observer.versions(APP).is_empty());
    private(&format!("{:?}", vm.lines()));
    if matches!(refusal, Refusal::RemovedBeforeUpload) {
        if let Some(site) = external {
            assert_eq!(site.contacts(), (0, 0));
        }
        assert_ne!(failure["external_push_may_remain"], true, "{message}");
        let words = message.to_lowercase();
        assert!(
            !words.contains("remote") && !words.contains("external"),
            "{message}"
        );
        return;
    }
    let site = external.unwrap();
    let target = format!("refs/heads/vibe/{sha}");
    assert_eq!(site.updates(), 1);
    assert_eq!(
        git_ok(
            &site.files.dir().join("board.git"),
            &["for-each-ref", "--format=%(objectname) %(refname)"]
        )
        .trim(),
        format!("{sha} {target}")
    );
    let requests = site.origin.requests();
    let received = requests.iter().position(|r| r.method == "POST").unwrap();
    assert!(
        requests[received + 1..]
            .iter()
            .any(|r| r.method == "GET" && r.path() == "/board.git/info/refs")
    );
    assert_eq!(failure["external_push_may_remain"], true, "{message}");
    for detail in [&target, "vibe pushes board", "vibe versions board"] {
        assert!(message.contains(detail), "missing {detail}: {message}");
    }
    recovery_guidance(&failure, external);
}

#[test]
fn every_stored_object_and_only_those_reachable_through_both_merge_parents_arrive() {
    let site = Installation::new();
    let vm = site.bound(1);
    let project = deploy_project("merge-closure", APP);
    let dir = &project.dir;
    git_ok(dir, &["switch", "-c", "topic"]);
    project.write("archive/deleted.txt", "only in a merge ancestor");
    commit_all(dir, "add an archived file");
    let deleted = git_ok(dir, &["rev-parse", "HEAD:archive/deleted.txt"]);
    fs::remove_file(project.path("archive/deleted.txt")).unwrap();
    project.write("topic.txt", "second parent");
    let topic = commit_all(dir, "remove the archive");
    git_ok(dir, &["switch", "main"]);
    project.write("main.txt", "first parent");
    let main = commit_all(dir, "independent main change");
    git_ok(dir, &["merge", "--no-ff", "-m", "join histories", "topic"]);
    let selected = head(dir);
    git_ok(dir, &["switch", "--orphan", "unrelated"]);
    project.write("unrelated.txt", "never approved");
    let other = commit_all(dir, "different project");
    git_ok(dir, &["switch", "main"]);
    let expected: BTreeSet<_> = git_ok(
        dir,
        &["rev-list", "--objects", "--no-object-names", &selected],
    )
    .lines()
    .map(str::to_owned)
    .collect();
    for id in [main.as_str(), topic.as_str(), deleted.trim()] {
        assert!(expected.contains(id));
    }
    assert!(!expected.contains(&other));
    let bare = site.files.dir().join("board.git");
    // Enumerate loose and packed objects even if no advertised ref names them.
    let stored = || {
        git_ok(
            &bare,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ],
        )
        .lines()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
    };
    assert!(stored().is_empty());
    let machine = signed_in(&vm);
    let consent = approval(&push(&machine, dir, &[]));
    assert_eq!(
        push(&machine, dir, &approved(&consent)).ok_json()["git_commit"],
        selected
    );
    assert_eq!(stored(), expected);
    git_ok(&bare, &["fsck", "--strict"]);
}

#[path = "git_external_revision/recovery.rs"]
mod recovery;

#[path = "git_external_revision/static_reads.rs"]
mod static_reads;

#[path = "git_external_revision/mapper.rs"]
mod mapper;
