//! Hosted source v2: static identity, publication retry and recovery, and
//! static file checks. The Smart HTTPS server, the tool's HTTP relay and the
//! Git object databases are private to each test.
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Barrier, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use blackbox::admin::{self, platform_sql};
use blackbox::api::version_body;
use blackbox::deploy::{
    BUILDERS, DEPLOY_TIMEOUT, commit_all, deploy, deploy_project, git_ok, head, signed_in,
    tool_path,
};
use blackbox::groups::{add_users, create_ok, members_path};
use blackbox::http::{Acceptor, Request, Response, read_head_lossy};
use blackbox::own_database::{Migration, OwnDatabase, migrations_json};
use blackbox::people::{administrator, alice, dana};
use blackbox::sharing::{add, contributors_ok, platform_group, remove, user};
use blackbox::static_files::{self, File, STATIC_PUBLIC, static_project};
use blackbox::tls::requests;
use blackbox::tool::{Machine, Run, refs, sign_in_args};
use blackbox::{Api, Vm};
use serde_json::{Value, json};

const APP: &str = "board";
const WAIT: Duration = Duration::from_secs(20);
const UPLOAD: &str = "--allow-source-upload";

fn push(machine: &Machine, dir: &Path, extra: &[&str]) -> Run {
    let mut args = vec!["push", APP, "--project", dir.to_str().unwrap(), "--json"];
    args.extend_from_slice(extra);
    machine.run_into_files(
        &args,
        &[
            ("PATH", &tool_path(machine)),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ],
        DEPLOY_TIMEOUT,
    )
}

fn approval(run: &Run) -> String {
    run.json_error(3, "source-upload-confirmation-required");
    let value = run.json();
    assert!(
        value["error"].get("external_push_may_remain").is_none(),
        "{value}"
    );
    let confirmation = value["error"]["confirmation"].as_str().unwrap();
    assert!(!confirmation.is_empty());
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

#[derive(Clone, Copy)]
struct Synthetic {
    route: &'static str,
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
    Hosted,
    ChangeId(&'static str, Arc<std::sync::atomic::AtomicBool>),
    LoseFirstReply(&'static str),
    ObserveSource { before: Option<Box<Request>> },
    Recovery(Recovery),
}

fn write_synthetic(client: &mut impl Write) {
    const BODY: &str = r#"{"error":{"reason":"unavailable","message":"The platform could not complete the request; try again shortly."}}"#;
    write!(
        client,
        "HTTP/1.1 503 Unavailable\r\nContent-Type: application/json\r\n"
    )
    .unwrap();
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
        let source = method == "POST" && path == SOURCE;
        if source
            && let Relay::ObserveSource {
                before: Some(change),
            } = &mode
        {
            change.send().expect_status(200);
        }
        let answer = upstream.body(&body).send();
        assert!(
            answer
                .headers()
                .iter()
                .all(|(name, _)| { !name.eq_ignore_ascii_case("vibe-external-ref-update") }),
            "{method} {path}: response carries an external ref header\n{}",
            answer.describe()
        );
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
            write_synthetic(&mut client);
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
    owner.send_version_raw(APP, &version).expect_status(201);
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
    assert!((400..500).contains(&current.send_version_raw(APP, &version).status));
    let source = current.post(SOURCE, &upload);
    let submission = current.send_version_raw(APP, &version);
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
    {
        let repo = blackbox::git_backup::repository(vm.platform());
        let saved = vm
            .platform()
            .data_home()
            .join("retry-source-unavailable-repository");
        let displaced = blackbox::git_backup::DisplacedPath::move_aside(&repo, &saved);
        assert!(!repo.try_exists().unwrap());
        let before_saved = blackbox::git_backup::snapshot(&saved);
        retry(&vm);
        assert!(
            !repo.try_exists().unwrap(),
            "a committed-publication retry recreated or touched the unavailable repository"
        );
        assert_eq!(
            blackbox::git_backup::snapshot(&saved),
            before_saved,
            "a committed-publication retry changed the unavailable repository"
        );
        displaced.restore();
        assert!(repo.is_dir());
    }
    retry(&vm);
    let vm = vm.restart();
    retry(&vm);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let members = [user("alice")];
    contributors_ok(&owner, &vm, APP, &add(&members));
    let other = vm.api_as(&alice());
    assert!((400..500).contains(&other.send_version_raw(APP, &version).status));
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
fn concurrent_publications_of_one_repository_serialize_different_commits_and_users() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    contributors_ok(&owner, &vm, APP, &add(&[user("alice")]));
    let dana_api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let alice_api = vm.api_as(&alice().in_groups(&[BUILDERS]));
    let first_commit = blackbox::source::commit_of(1);
    let second_commit = blackbox::source::commit_of(2);
    let mut first_body = version_body(
        "globalThis.default = { fetch() { return new Response('concurrent-one'); } };",
    );
    first_body["git_commit"] = json!(first_commit);
    let mut second_body = version_body(
        "globalThis.default = { fetch() { return new Response('concurrent-two'); } };",
    );
    second_body["git_commit"] = json!(second_commit);
    let start = Barrier::new(2);
    let bodies: Vec<Value> = thread::scope(|scope| {
        let first_run = scope.spawn(|| {
            start.wait();
            dana_api.verified_version_body(APP, &first_body)
        });
        let second_run = scope.spawn(|| {
            start.wait();
            alice_api.verified_version_body(APP, &second_body)
        });
        vec![first_run.join().unwrap(), second_run.join().unwrap()]
    });
    let id = owner.application(APP)["application_id"].clone();
    for body in &bodies {
        assert_eq!(body["application_id"], id);
        assert!(
            body["hosted_receipt"]
                .as_str()
                .is_some_and(|receipt| !receipt.is_empty()),
            "{body}"
        );
    }
    let history = owner.get(PUSHES).expect_status(200).json();
    let pushes = history["pushes"].as_array().expect("pushes array");
    assert_eq!(pushes.len(), 2, "{history}");
    let commits: BTreeSet<&str> = pushes
        .iter()
        .filter_map(|push| push["git_commit"].as_str())
        .collect();
    let expected_commits = BTreeSet::from([first_commit.as_str(), second_commit.as_str()]);
    assert_eq!(commits, expected_commits, "{history}");
    let users: BTreeSet<&str> = pushes
        .iter()
        .filter_map(|push| push["pushed_by"].as_str())
        .collect();
    let dana_id = dana().id;
    let alice_id = alice().id;
    let expected_users = BTreeSet::from([dana_id.as_str(), alice_id.as_str()]);
    assert_eq!(users, expected_users, "{history}");
    dana_api
        .send_version_raw(APP, &bodies[0])
        .expect_status(201);
    alice_api
        .send_version_raw(APP, &bodies[1])
        .expect_status(201);
}

#[test]
fn concurrent_publications_of_the_same_commit_share_one_push_and_receipt() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let commit = blackbox::source::commit_of(3);
    const SENDERS: usize = 4;
    let start = Barrier::new(SENDERS);
    let bodies: Vec<Value> = thread::scope(|scope| {
        let handles: Vec<_> = (0..SENDERS)
            .map(|n| {
                let api = &api;
                let start = &start;
                let commit = commit.clone();
                scope.spawn(move || {
                    let mut body = version_body(&format!(
                        "globalThis.default = {{ fetch() {{ return new Response('same-commit-{n}'); }} }};"
                    ));
                    body["git_commit"] = json!(commit);
                    start.wait();
                    api.verified_version_body(APP, &body)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let receipt = bodies[0]["hosted_receipt"].clone();
    for body in &bodies {
        assert_eq!(body["hosted_receipt"], receipt, "{body}");
        assert_eq!(body["git_commit"], json!(commit), "{body}");
    }
    let history = owner.get(PUSHES).expect_status(200).json();
    let pushes = history["pushes"].as_array().expect("pushes array");
    assert_eq!(pushes.len(), 1, "{history}");
    assert_eq!(pushes[0]["git_commit"], json!(commit), "{history}");
}

#[test]
fn every_new_version_requires_verified_source_and_refused_submissions_have_no_effect() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let sibling = "other-board";
    owner.create_application(sibling).expect_status(201);
    let application_id = owner.application(APP)["application_id"].clone();
    let sibling_id = owner.application(sibling)["application_id"].clone();
    assert!(application_id.as_i64().is_some_and(|id| id > 0));
    assert_ne!(application_id, sibling_id);
    let bundle = "globalThis.default = { fetch() { return new Response('ok'); } };";
    let migration = Migration::new(
        "0000_refused_source",
        &["CREATE TABLE refused_source (id integer);"],
    );
    let body = || {
        let mut body = version_body(bundle);
        body["migrations"] = migrations_json(std::slice::from_ref(&migration));
        body
    };
    let untouched = || {
        assert!(
            owner.versions(APP).is_empty(),
            "a refused submission made a Version"
        );
        assert_eq!(
            owner.application(APP)["serving_version"],
            Value::Null,
            "a refused submission changed serving"
        );
        assert!(
            vm.get_as(&dana().in_groups(&[BUILDERS]), APP, "/").status == 404,
            "a refused submission served code"
        );
        assert!(
            OwnDatabase::find(vm.platform(), APP).is_none(),
            "a refused submission made an own database"
        );
        assert!(owner.versions(sibling).is_empty());
        assert!(OwnDatabase::find(vm.platform(), sibling).is_none());
    };
    let reject_malformed = |case: &str| {
        let answer = owner.send_version_raw(APP, &body());
        assert!(
            answer.status == 400,
            "{case}: expected `400 malformed`, got\n{}",
            answer.describe()
        );
        blackbox::assert_api_error(&answer, 400, "malformed");
        untouched();
    };

    // A bundle-and-SHA-only legacy body is refused (product decision #202).
    reject_malformed("both source fields omitted");

    // A valid receipt and id establish the control body; each case below
    // breaks only the source field it names.
    let verified = owner.verified_version_body(APP, &body());
    let receipt = verified["hosted_receipt"]
        .as_str()
        .expect("fixture source published a receipt")
        .to_owned();
    assert!(!receipt.is_empty());
    assert_eq!(verified["application_id"], application_id);
    let mut cases: Vec<(String, Value)> = Vec::new();
    for field in ["application_id", "hosted_receipt"] {
        let mut missing = verified.clone();
        missing.as_object_mut().unwrap().remove(field);
        cases.push((format!("missing {field}"), missing));
        let mut null = verified.clone();
        null[field] = Value::Null;
        cases.push((format!("null {field}"), null));
    }
    let mut both_null = verified.clone();
    both_null["application_id"] = Value::Null;
    both_null["hosted_receipt"] = Value::Null;
    cases.push(("both source fields null".to_owned(), both_null));
    for (what, field, value) in [
        ("application_id as a string", "application_id", json!("1")),
        ("application_id as a float", "application_id", json!(1.5)),
        ("application_id as a bool", "application_id", json!(true)),
        ("application_id as an array", "application_id", json!([1])),
        (
            "application_id as an object",
            "application_id",
            json!({"id": 1}),
        ),
        ("application_id zero", "application_id", json!(0)),
        ("application_id negative", "application_id", json!(-1)),
        ("hosted_receipt as a number", "hosted_receipt", json!(42)),
        ("hosted_receipt as a bool", "hosted_receipt", json!(false)),
        (
            "hosted_receipt as an array",
            "hosted_receipt",
            json!([receipt]),
        ),
        (
            "hosted_receipt as an object",
            "hosted_receipt",
            json!({"receipt": receipt}),
        ),
        ("hosted_receipt empty", "hosted_receipt", json!("")),
        (
            "hosted_receipt unissued-looking",
            "hosted_receipt",
            json!("unissued"),
        ),
        (
            "hosted_receipt wrong-length hex",
            "hosted_receipt",
            json!("f".repeat(receipt.len().saturating_sub(1))),
        ),
        (
            "hosted_receipt non-hex",
            "hosted_receipt",
            json!("g".repeat(receipt.len())),
        ),
    ] {
        let mut invalid = verified.clone();
        invalid[field] = value;
        cases.push((what.to_owned(), invalid));
    }
    for (what, invalid) in cases {
        let answer = owner.send_version_raw(APP, &invalid);
        assert!(
            answer.status == 400,
            "{what}: expected `400 malformed`, got\n{}",
            answer.describe()
        );
        blackbox::assert_api_error(&answer, 400, "malformed");
        untouched();
    }

    // The Application id names another Application: `404 not-found`.
    for wrong_id in [sibling_id, json!(999_999)] {
        let mut wrong = verified.clone();
        wrong["application_id"] = wrong_id.clone();
        let answer = owner.send_version_raw(APP, &wrong);
        blackbox::assert_api_error(&answer, 404, "not-found");
        untouched();
    }

    // A valid verified body succeeds, applies its migration and records
    // `source.status` `hosted` with the Application id and receipt.
    let verified = owner.verified_version_body(APP, &body());
    let accepted = owner
        .send_version_raw(APP, &verified)
        .expect_status(201)
        .json();
    assert_eq!(accepted["number"], 1);
    assert_eq!(accepted["source"]["status"], "hosted");
    assert_eq!(accepted["source"]["application_id"], application_id);
    assert_eq!(accepted["source"]["receipt"], json!(receipt));
    assert!(
        OwnDatabase::find(vm.platform(), APP)
            .unwrap()
            .has_table("refused_source")
    );
    let listed = owner.versions(APP);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["source"], accepted["source"]);

    // Even with a Version serving, a legacy omission is refused with no
    // new Version and never becomes `unverified`.
    let legacy = body();
    let refused = owner.send_version_raw(APP, &legacy);
    blackbox::assert_api_error(&refused, 400, "malformed");
    assert_eq!(owner.versions(APP).len(), 1);
    assert_eq!(
        owner.get_version(APP, 1).expect_status(200).json(),
        accepted
    );
}

#[test]
fn a_well_formed_unrecorded_receipt_is_no_source_before_load_migrations_and_recording() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let sibling = "other-receipt-board";
    owner.create_application(sibling).expect_status(201);
    let application_id = owner.application(APP)["application_id"].clone();
    let sibling_id = owner.application(sibling)["application_id"].clone();
    contributors_ok(&owner, &vm, APP, &add(&[user("alice")]));
    let loads = "globalThis.default = { fetch() { return new Response('ok'); } };";
    let failing = "throw new Error(\"SOURCE-CHECK-BEFORE-LOAD\");\n";
    let migration = Migration::new(
        "0000_source_mismatch",
        &["CREATE TABLE source_mismatch (id integer);"],
    );
    let migration_body = |bundle: &str| {
        let mut body = version_body(bundle);
        body["migrations"] = migrations_json(std::slice::from_ref(&migration));
        body
    };
    // The valid source for APP as dana, commit 1, and for the sibling.
    let verified = owner.verified_version_body(APP, &migration_body(loads));
    let receipt = verified["hosted_receipt"].as_str().unwrap().to_owned();
    let commit = verified["git_commit"].as_str().unwrap().to_owned();
    let other_commit = blackbox::source::commit_of(2);
    assert_ne!(commit, other_commit);
    let sibling_body = owner.verified_version_body(sibling, &version_body(loads));
    let sibling_receipt = sibling_body["hosted_receipt"].as_str().unwrap().to_owned();
    assert_ne!(receipt, sibling_receipt);
    let invented = "0".repeat(receipt.len());
    assert_ne!(receipt, invented);
    let alice_api = vm.api_as(&alice().in_groups(&[BUILDERS]));
    let mut refusals: Vec<(&str, &Api<'_>, Value)> = Vec::new();
    let mut wrong_commit = verified.clone();
    wrong_commit["git_commit"] = json!(other_commit);
    wrong_commit["bundle"] = json!(failing);
    refusals.push(("a receipt issued for another commit", &owner, wrong_commit));
    let mut unissued = verified.clone();
    unissued["hosted_receipt"] = json!(invented);
    unissued["bundle"] = json!(failing);
    refusals.push(("a well-formed unissued receipt", &owner, unissued));
    let mut wrong_app_receipt = verified.clone();
    wrong_app_receipt["hosted_receipt"] = json!(sibling_receipt);
    wrong_app_receipt["bundle"] = json!(failing);
    refusals.push((
        "a receipt from another Application",
        &owner,
        wrong_app_receipt,
    ));
    let mut wrong_user = verified.clone();
    wrong_user["bundle"] = json!(failing);
    refusals.push(("a receipt issued to another User", &alice_api, wrong_user));
    for (what, api, body) in refusals {
        let answer = api.send_version_raw(APP, &body);
        assert!(
            answer.status == 404,
            "{what}: expected `404 no-source`, got\n{}",
            answer.describe()
        );
        blackbox::assert_api_error(&answer, 404, "no-source");
        assert!(
            owner.versions(APP).is_empty(),
            "{what}: a Version was recorded"
        );
        assert_eq!(
            owner.application(APP)["serving_version"],
            Value::Null,
            "{what}: serving changed"
        );
        assert!(
            OwnDatabase::find(vm.platform(), APP).is_none(),
            "{what}: an own database was made"
        );
        assert!(owner.versions(sibling).is_empty());
        assert!(OwnDatabase::find(vm.platform(), sibling).is_none());
        assert_eq!(sibling_id, owner.application(sibling)["application_id"]);
        assert_eq!(application_id, owner.application(APP)["application_id"]);
    }
    // The genuine receipt succeeds and applies its migration.
    let accepted = owner
        .send_version_raw(APP, &verified)
        .expect_status(201)
        .json();
    assert_eq!(accepted["source"]["status"], "hosted");
    assert_eq!(accepted["source"]["receipt"], json!(receipt));
    assert!(
        OwnDatabase::find(vm.platform(), APP)
            .unwrap()
            .has_table("source_mismatch")
    );
}

#[test]
fn historical_unverified_versions_stay_available_and_new_versions_are_hosted() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let bundle = "globalThis.default = { fetch() { return new Response('history'); } };";
    let first = owner.verified_version_body(APP, &version_body(bundle));
    let accepted = owner
        .send_version_raw(APP, &first)
        .expect_status(201)
        .json();
    assert_eq!(accepted["source"]["status"], "hosted");
    let id = owner.application(APP)["application_id"].as_i64().unwrap();
    // Simulate a Version recorded before #202: the step-30 receipt column
    // is null, which is the historical `unverified` shape.
    let sql = platform_sql(&vm);
    let platform = vm.platform().clone();
    let options = vm.options().clone().platform(&platform);
    drop(vm);
    sql.batch(&format!(
        "UPDATE versions SET hosted_receipt = NULL WHERE application_id = {id} AND number = 1"
    ));
    let vm = Vm::start(&options);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let history = owner.versions(APP);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["source"]["status"], "unverified");
    assert_eq!(
        owner.get_version(APP, 1).expect_status(200).json()["source"],
        history[0]["source"]
    );
    let response = vm.get_as(&dana().in_groups(&[BUILDERS]), APP, "/");
    assert_eq!(response.status, 200, "{}", response.describe());

    let mut second_body = version_body(bundle);
    second_body["git_commit"] = json!(blackbox::source::commit_of(2));
    let second = owner.verified_version_body(APP, &second_body);
    let made = owner
        .send_version_raw(APP, &second)
        .expect_status(201)
        .json();
    assert_eq!(made["source"]["status"], "hosted");
    let listed = owner.versions(APP);
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["source"]["status"], "unverified");
    assert_eq!(listed[0]["source"], history[0]["source"]);
    assert_eq!(listed[1]["source"], made["source"]);

    // A legacy omission after this is still refused, never a new
    // `unverified` Version.
    let refused = owner.send_version_raw(APP, &version_body(bundle));
    blackbox::assert_api_error(&refused, 400, "malformed");
    assert_eq!(owner.versions(APP).len(), 2);
}

#[test]
fn the_version_refusal_form_names_both_source_fields_and_offers_no_legacy_omission() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let bundle = "globalThis.default = { fetch() { return new Response('ok'); } };";
    let answer = owner.send_version_raw(APP, &version_body(bundle));
    blackbox::assert_api_error(&answer, 400, "malformed");
    let message = answer.json()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let lower = message.to_lowercase();
    for field in ["application_id", "hosted_receipt"] {
        assert!(
            message.contains(field),
            "expected the Version refusal form to name {field:?}, got {message:?}"
        );
    }
    assert!(
        lower.contains("required") || lower.contains("requires"),
        "expected the Version refusal form to say the source fields are required, got {message:?}"
    );
    assert!(
        !lower.contains("legacy")
            && !lower.contains("unverified")
            && !(lower.contains("omit") && lower.contains("both")),
        "expected the Version refusal form to offer no legacy unverified omission, got {message:?}"
    );
}

#[test]
fn hosted_cli_retry_and_deliberate_same_tip_push_each_record_a_new_publication() {
    let vm = admin::start();
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .create_application(APP)
        .expect_status(201);
    repeat_push_after_loss(&vm);
}

fn repeat_push_after_loss(vm: &Vm) {
    let (_proxy, machine, captured) = relay(vm, Relay::LoseFirstReply(SOURCE));
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let id = owner.application(APP)["application_id"].as_i64().unwrap();
    let project = deploy_project("lost-cli-reply", APP);
    let dir = &project.dir;
    let sha = head(dir);
    let preflight = denied(&push(&machine, &dir.join("absent"), &[UPLOAD]));
    assert!(
        preflight.get("external_push_may_remain").is_none(),
        "{preflight}"
    );
    let local = preflight["message"].as_str().unwrap().to_lowercase();
    assert!(!local.contains("may have changed") && !local.contains("might have changed"));
    let mut requests = BTreeSet::new();
    let mut receipts = BTreeSet::new();
    let mut previous = Vec::new();
    let mut lost = None;
    // Each command gets approval again. No captured body is replayed here.
    for count in 1..=3 {
        let consent = approval(&push(&machine, dir, &[]));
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
        assert!(history.get("destination").is_none(), "{history}");
        previous = rows.clone();
        assert!(owner.versions(APP).is_empty());
        let path = format!("/v1/applications/{APP}/git/{id}/info/refs?service=git-upload-pack");
        let refs = owner.get(&path);
        assert!(
            refs.expect_status(200)
                .text()
                .contains(&format!("{sha} refs/heads/main"))
        );
    }
    recovery_guidance(&lost.unwrap());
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
    deploy_loss(&vm, route);
}

fn deploy_loss(vm: &Vm, route: &'static str) {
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
    recovery_guidance(&failure);
}

fn recovery_guidance(failure: &Value) {
    let words = failure["message"].as_str().unwrap().to_lowercase();
    assert!(
        failure.get("external_push_may_remain").is_none(),
        "{failure}"
    );
    assert!(
        !words.contains("external") && !words.contains("remote may"),
        "{words}"
    );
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

#[test]
fn hosted_source_refusal_has_no_remote_warning() {
    for command in [push, deploy] {
        let vm = admin::start();
        vm.api_as(&dana().in_groups(&[BUILDERS]))
            .create_application(APP)
            .expect_status(201);
        source_refusal(&vm, command);
    }
}

#[test]
fn hosted_pushes_have_no_destination_and_source_rejects_confirmation() {
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let id = owner.create_application(APP).expect_status(201).json()["application_id"].clone();
    let project = deploy_project("hosted-no-external-destination", APP);
    let Hosted { upload, .. } = hosted(&vm, &project.dir);
    let history = owner.get(PUSHES).expect_status(200).json();
    assert!(history.get("destination").is_none(), "{history}");
    assert_eq!(history["pushes"].as_array().unwrap().len(), 1);
    for row in history["pushes"].as_array().unwrap() {
        assert!(row.get("destination").is_none(), "{row}");
    }
    let machine = signed_in(&vm);
    let listed = machine.run(&["pushes", APP, "--json"]).ok_json();
    assert!(listed.get("destination").is_none(), "{listed}");
    let refs_path = format!(
        "/v1/applications/{APP}/git/{}/info/refs?service=git-upload-pack",
        id
    );
    let before_refs = owner.get(&refs_path).expect_status(200).body().to_vec();
    let versions_before = owner.versions(APP);
    let mut with_confirmation = upload;
    with_confirmation["confirmation"] = json!("external-git-confirmation");
    let refused = owner.post(SOURCE, &with_confirmation);
    blackbox::assert_api_error(&refused, 400, "malformed");
    assert!(
        refused.header("vibe-external-ref-update").is_none(),
        "{}",
        refused.describe()
    );
    assert!(
        refused.json()["error"]
            .get("external_push_may_remain")
            .is_none(),
        "{}",
        refused.describe()
    );
    assert_eq!(owner.get(PUSHES).expect_status(200).json(), history);
    assert_eq!(
        owner.get(&refs_path).expect_status(200).body().to_vec(),
        before_refs
    );
    assert_eq!(owner.versions(APP), versions_before);
}

type Publish = fn(&Machine, &Path, &[&str]) -> Run;

fn source_refusal(vm: &Vm, command: Publish) {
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
    let before = Some(Box::new(remove_dana()));
    let (_proxy, machine, captured) = relay(vm, Relay::ObserveSource { before });
    let project = deploy_project("source-refused", APP);
    let consent = approval(&command(&machine, &project.dir, &[]));
    let run = command(&machine, &project.dir, &approved(&consent));
    let exchange = captured.recv_timeout(WAIT).unwrap();
    assert!(captured.try_recv().is_err());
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
    assert_eq!(api["reason"], "not-a-contributor");
    builder.get(PUSHES).expect_status(403);
    assert_eq!(
        observer.get(PUSHES).expect_status(200).json()["pushes"],
        json!([])
    );
    assert!(observer.versions(APP).is_empty());
    assert!(
        failure.get("external_push_may_remain").is_none(),
        "{message}"
    );
    let words = message.to_lowercase();
    assert!(
        !words.contains("remote") && !words.contains("external"),
        "{message}"
    );
}

#[path = "git_source_v2/recovery.rs"]
mod recovery;

#[path = "git_source_v2/static_reads.rs"]
mod static_reads;

#[path = "git_source_v2/mapper.rs"]
mod mapper;
