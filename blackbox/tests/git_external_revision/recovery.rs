use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::SyncSender;

use blackbox::deploy::{deploy_in_words, source_target};
use blackbox::mcp::Client;
use blackbox::tool::windows_in;

use super::*;

struct Fixture {
    _proxy: Acceptor,
    machine: Machine,
    captured: Receiver<Value>,
    seen: Arc<Mutex<Vec<String>>>,
}

pub(super) enum RecoveryReply {
    Create(CreateReply),
    Hold(HoldReply),
}

#[derive(Clone, Copy)]
pub(super) enum CreateReply {
    MalformedJson,
    Truncated,
    MissingId,
    NonPositiveId(i64),
    WrongName,
    ContributorFalse,
}

pub(super) struct HoldReply {
    route: &'static str,
    reached: std::sync::mpsc::SyncSender<Value>,
    release: Receiver<()>,
}

impl CreateReply {
    fn label(self) -> &'static str {
        match self {
            Self::MalformedJson => "malformed-json",
            Self::Truncated => "truncated",
            Self::MissingId => "missing-application-id",
            Self::NonPositiveId(_) => "non-positive-application-id",
            Self::WrongName => "wrong-name",
            Self::ContributorFalse => "contributor-false",
        }
    }
}

pub(super) fn handle_reply(
    reply: &RecoveryReply,
    method: &str,
    path: &str,
    answer: &blackbox::http::Response,
    body: &[u8],
    client: &mut impl Write,
    captured: &std::sync::mpsc::SyncSender<Value>,
) -> bool {
    match reply {
        RecoveryReply::Create(kind) if method == "POST" && path == CREATE => {
            captured
                .try_send(json!({
                    "request_id": Value::Null,
                    "status": answer.status,
                    "rewritten": kind.label()
                }))
                .unwrap();
            assert_eq!(
                answer.status, 201,
                "create reply rewrite expected upstream 201"
            );
            match kind {
                CreateReply::MalformedJson => {
                    write_json_bytes(client, 201, b"{\"application\": ", None);
                }
                CreateReply::Truncated => {
                    let full = serde_json::to_vec(&answer.json()).unwrap();
                    let cut = full.len() / 2;
                    write_json_bytes(client, 201, &full[..cut], Some(full.len()));
                }
                CreateReply::MissingId => {
                    let mut reply = answer.json();
                    reply.as_object_mut().unwrap().remove("application_id");
                    let payload = serde_json::to_vec(&reply).unwrap();
                    write_json_bytes(client, 201, &payload, None);
                }
                CreateReply::NonPositiveId(id) => {
                    let mut reply = answer.json();
                    reply["application_id"] = json!(id);
                    let payload = serde_json::to_vec(&reply).unwrap();
                    write_json_bytes(client, 201, &payload, None);
                }
                CreateReply::WrongName => {
                    let mut reply = answer.json();
                    reply["name"] = json!("other-board");
                    let payload = serde_json::to_vec(&reply).unwrap();
                    write_json_bytes(client, 201, &payload, None);
                }
                CreateReply::ContributorFalse => {
                    let mut reply = answer.json();
                    reply["contributor"] = json!(false);
                    let payload = serde_json::to_vec(&reply).unwrap();
                    write_json_bytes(client, 201, &payload, None);
                }
            }
            true
        }
        RecoveryReply::Hold(hold) if method == "POST" && path == hold.route => {
            let upload: Value = serde_json::from_slice(body).unwrap();
            hold.reached
                .try_send(json!({
                    "request_id": upload.get("request_id").cloned().unwrap_or(Value::Null),
                    "status": answer.status,
                    "publication": answer.json()
                }))
                .unwrap();
            assert!(
                (200..300).contains(&answer.status),
                "held reply after upstream {} for {}",
                answer.status,
                hold.route
            );
            hold.release.recv_timeout(WAIT).unwrap();
            true
        }
        _ => false,
    }
}

fn write_json_bytes(
    client: &mut impl Write,
    status: u16,
    payload: &[u8],
    declared_length: Option<usize>,
) {
    let length = declared_length.unwrap_or(payload.len());
    write!(
        client,
        "HTTP/1.1 {status} Created\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n"
    )
    .unwrap();
    client.write_all(payload).unwrap();
}

fn recovery_fixture(
    vm: &Vm,
    lose_reply: Option<&'static str>,
    synthetic: Option<Synthetic>,
    before: Vec<(&'static str, Box<Request>)>,
) -> Fixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (proxy, machine, captured) = relay(
        vm,
        Relay::Recovery(Recovery {
            seen: Arc::clone(&seen),
            lose_reply,
            synthetic,
            before,
            reply: None,
        }),
    );
    Fixture {
        _proxy: proxy,
        machine,
        captured,
        seen,
    }
}

fn recovery_reply_fixture(vm: &Vm, reply: RecoveryReply) -> Fixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (proxy, machine, captured) = relay(
        vm,
        Relay::Recovery(Recovery {
            seen: Arc::clone(&seen),
            lose_reply: None,
            synthetic: None,
            before: Vec::new(),
            reply: Some(reply),
        }),
    );
    Fixture {
        _proxy: proxy,
        machine,
        captured,
        seen,
    }
}

struct HeldFixture {
    _proxy: Acceptor,
    machine: Machine,
    reached: Receiver<Value>,
    release: SyncSender<()>,
    seen: Arc<Mutex<Vec<String>>>,
}

fn recovery_held_fixture(vm: &Vm, route: &'static str) -> HeldFixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (reached_tx, reached_rx) = sync_channel(1);
    let (release_tx, release_rx) = sync_channel(1);
    let (proxy, machine, _captured) = relay(
        vm,
        Relay::Recovery(Recovery {
            seen: Arc::clone(&seen),
            lose_reply: None,
            synthetic: None,
            before: Vec::new(),
            reply: Some(RecoveryReply::Hold(HoldReply {
                route,
                reached: reached_tx,
                release: release_rx,
            })),
        }),
    );
    HeldFixture {
        _proxy: proxy,
        machine,
        reached: reached_rx,
        release: release_tx,
        seen,
    }
}

fn recovery_release_held(held: &HeldFixture) {
    // Releasing is best effort: the held connection may already be gone.
    let _released = held.release.try_send(());
}

fn recovery_spawn_deploy(machine: &Machine, dir: &Path, extra: &[&str]) -> blackbox::tool::Running {
    let path = tool_path(machine);
    let args = blackbox::deploy::deploy_args(dir.to_str().unwrap(), extra);
    machine.spawn_into_files(&machine.cwd(), &args, &[("PATH", &path)])
}

fn recovery_mcp_create_deploy(
    fixture: &Fixture,
    vm: &Vm,
    project: &blackbox::sdk::TempProject,
    context: &str,
) -> (Client, Value) {
    let mut client = Client::ready(&fixture.machine);
    client.secret = Some(fixture.machine.kept_credential(vm));
    let preflight = client.refused("vibe_deploy", &["--project", project.dir.to_str().unwrap()]);
    assert_eq!(
        preflight["error"]["reason"], "source-upload-confirmation-required",
        "{context}: {preflight}"
    );
    let consent = preflight["error"]["confirmation"]
        .as_str()
        .expect("create confirmation")
        .to_owned();
    assert!(consent.starts_with("create-"), "{context}: {consent:?}");
    private(&consent);
    let mcp_run = client.refused(
        "vibe_deploy",
        &[
            "--project",
            project.dir.to_str().unwrap(),
            UPLOAD,
            "--confirm-source",
            &consent,
        ],
    );
    let error = mcp_run["error"].clone();
    private(&mcp_run.to_string());
    (client, error)
}

fn is_publication_write(request: &str) -> bool {
    request.starts_with("POST ")
        && (request == "POST /v1/applications"
            || request.contains("/source")
            || request.contains("/versions")
            || request.contains("/pushes"))
}

fn lower_words(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn assert_no_no_version(message: &str, context: &str) {
    let words = lower_words(message);
    for never in [
        "no version",
        "without a version",
        "without version",
        "does not have a version",
        "nothing is at its address",
    ] {
        assert!(
            !words.contains(never),
            "{context}: unexpected no-Version claim {never:?} in {message:?}"
        );
    }
}

fn assert_hosted_no_external_words(message: &str, context: &str) {
    let words = lower_words(message);
    assert!(
        !words.contains("external") && !words.contains("remote may"),
        "{context}: hosted output has external wording in {message:?}"
    );
}

fn assert_no_external_marker(failure: &Value, context: &str) {
    assert_ne!(
        failure["external_push_may_remain"],
        json!(true),
        "{context}: hosted error marked an external push"
    );
    assert_hosted_no_external_words(failure["message"].as_str().unwrap_or_default(), context);
}

fn assert_not_maybe_created(failure: &Value, context: &str) {
    assert_ne!(
        failure.get("created"),
        Some(&json!(true)),
        "{context}: refusal set created:true"
    );
    let words = lower_words(failure["message"].as_str().unwrap_or_default());
    let maybe_created = (words.contains("may") || words.contains("might"))
        && words.contains("created")
        && (words.contains("been") || words.contains("have"));
    assert!(
        !maybe_created,
        "{context}: unexpected may-have-been-created wording in {words:?}"
    );
}

fn assert_uncertain_creation_message(message: &str, context: &str) {
    let words = lower_words(message);
    assert!(
        (words.contains("may") || words.contains("might")) && words.contains("created"),
        "{context}: expected may-have-been-created wording in {message:?}"
    );
    assert!(
        words.contains("vibe applications"),
        "{context}: expected `vibe applications` guidance in {message:?}"
    );
    assert!(
        words.contains("confirm"),
        "{context}: expected fresh confirmation requirement in {message:?}"
    );
    assert!(
        ["again", "fresh", "new", "retry"]
            .iter()
            .any(|word| words.contains(word)),
        "{context}: expected a fresh/again confirmation instruction in {message:?}"
    );
    assert_no_no_version(message, context);
    assert!(
        !words.contains("now exists")
            && !words.contains("exists with")
            && !words.contains("is live"),
        "{context}: must not assert current existence in {message:?}"
    );
    assert_hosted_no_external_words(message, context);
}

fn assert_uncertain_creation(failure: &Value, context: &str) {
    assert!(
        failure.get("created").is_none(),
        "{context}: created must be absent when creation is unknown, got {failure}"
    );
    assert_no_external_marker(failure, context);
    assert_uncertain_creation_message(failure["message"].as_str().unwrap(), context);
}

fn assert_uncertain_creation_not_confirmed(failure: &Value, context: &str) {
    assert_ne!(
        failure.get("created"),
        Some(&json!(true)),
        "{context}: unknown creation must not set created:true, got {failure}"
    );
    assert_no_external_marker(failure, context);
    assert_uncertain_creation_message(failure["message"].as_str().unwrap(), context);
}

fn assert_version_uncertain_message(message: &str, context: &str) {
    let words = lower_words(message);
    assert!(
        (words.contains("may") || words.contains("might"))
            && words.contains("version")
            && (words.contains("live") || words.contains("serving")),
        "{context}: expected Version may or may not have gone live in {message:?}"
    );
    for command in ["vibe applications", "vibe versions", "vibe pushes"] {
        assert!(
            words.contains(command),
            "{context}: missing {command:?} in {message:?}"
        );
    }
    assert_no_no_version(message, context);
}

fn assert_created_version_uncertain(failure: &Value, context: &str) {
    assert_eq!(
        failure["created"],
        json!(true),
        "{context}: confirmed creation must be reported as created:true, got {failure}"
    );
    let message = failure["message"].as_str().unwrap();
    assert_version_uncertain_message(message, context);
    let words = lower_words(message);
    assert!(
        words.contains("push") && words.contains("record"),
        "{context}: expected the recorded push wording in {message:?}"
    );
    assert_no_no_version(message, context);
    recovery_guidance(failure, None);
}

fn failed(run: &Run) -> Value {
    run.expect_code(1);
    let body = run.json();
    let error = body["error"].clone();
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "expected a non-empty error message\n{}",
        run.describe()
    );
    error
}

fn assert_private_run(run: &Run, secret: &str) {
    private(&run.stdout);
    private(&run.stderr);
    let found = windows_in(&run.texts(), secret);
    assert!(found.is_empty(), "{found:?}");
}

fn compare_cli_and_mcp(cli: &Value, mcp: &Value, context: &str) {
    for field in ["created", "reason", "message"] {
        assert_eq!(
            cli.get(field),
            mcp.get(field),
            "{context}: CLI and MCP differ on {field}"
        );
    }
}

fn assert_lost_create_state(fixture: &Fixture, vm: &Vm, context: &str) {
    let exchange = fixture.captured.recv_timeout(WAIT).unwrap();
    assert_eq!(exchange["status"], json!(201), "{context}: {exchange}");
    assert!(exchange["request_id"].is_null(), "{context}: {exchange}");
    assert!(
        fixture.captured.try_recv().is_err(),
        "{context}: more than one mutation captured"
    );
    assert_create_state_without_follow_up(&fixture.seen, vm, context);
}

fn assert_create_state_without_follow_up(seen: &Arc<Mutex<Vec<String>>>, vm: &Vm, context: &str) {
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let application = owner.application(APP);
    assert!(
        application["application_id"]
            .as_i64()
            .is_some_and(|id| id > 0),
        "{context}: server did not create the Application: {application}"
    );
    assert_eq!(
        owner.get(PUSHES).expect_status(200).json()["pushes"],
        json!([]),
        "{context}"
    );
    assert!(owner.versions(APP).is_empty(), "{context}");
    let requests = seen.lock().unwrap().clone();
    let at = requests
        .iter()
        .position(|request| request == "POST /v1/applications")
        .unwrap_or_else(|| panic!("{context}: create never reached the server: {requests:?}"));
    let follow_up = &requests[at + 1..];
    assert!(
        follow_up.iter().all(|request| {
            request != "POST /v1/applications"
                && request != &format!("GET /v1/applications/{APP}")
                && !request.contains("/source")
                && !request.contains("/versions")
                && !request.contains("/pushes")
        }),
        "{context}: follow-up after uncertain create: {follow_up:?}"
    );
}

fn assert_no_push_or_version(vm: &Vm, context: &str) {
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    assert_eq!(
        owner.get(PUSHES).expect_status(200).json()["pushes"],
        json!([]),
        "{context}"
    );
    assert!(owner.versions(APP).is_empty(), "{context}");
}

fn assert_one_push_and_version(vm: &Vm, context: &str) {
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let history = owner.get(PUSHES).expect_status(200).json();
    assert_eq!(
        history["pushes"].as_array().unwrap().len(),
        1,
        "{context}: {history}"
    );
    let versions = owner.versions(APP);
    assert_eq!(versions.len(), 1, "{context}: {versions:?}");
    let application = owner.application(APP);
    assert_eq!(
        application["serving_version"],
        json!(1),
        "{context}: {application}"
    );
    assert_eq!(
        versions[0]["source"]["application_id"], application["application_id"],
        "{context}: {versions:?}"
    );
}

#[test]
fn lost_create_reply_cli_json_and_mcp_are_not_confirmation() {
    let cli_vm = admin::start();
    let project = deploy_project("recovery-c1", APP);
    let cli_fixture = recovery_fixture(&cli_vm, Some(CREATE), None, Vec::new());
    let owner = cli_vm.api_as(&dana().in_groups(&[BUILDERS]));
    assert_eq!(owner.get_application(APP).status, 404);
    let consent = approval(&deploy(&cli_fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = cli_fixture.machine.kept_credential(&cli_vm);
    let run = deploy(&cli_fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let cli_error = failed(&run);
    assert_uncertain_creation(&cli_error, "C1 CLI JSON");
    assert_lost_create_state(&cli_fixture, &cli_vm, "C1 CLI JSON");
    assert_no_push_or_version(&cli_vm, "C1 CLI JSON");

    let next = source_target(&cli_fixture.machine, &project.dir, None, &[]);
    assert!(
        !next.starts_with("create-"),
        "next preflight still asked for creation: {next:?}"
    );
    assert_ne!(next, consent);
    let before_stale = cli_fixture.seen.lock().unwrap().len();
    let stale = deploy(&cli_fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&stale, &secret);
    stale.json_error(3, "source-upload-confirmation-required");
    let stale_error = stale.json()["error"].clone();
    assert_not_maybe_created(&stale_error, "C1 stale create approval");
    assert_eq!(
        stale_error["confirmation"].as_str(),
        Some(next.as_str()),
        "stale create approval must return the fresh non-create confirmation"
    );
    let stale_requests = cli_fixture.seen.lock().unwrap()[before_stale..].to_vec();
    assert!(
        stale_requests
            .iter()
            .all(|request| !is_publication_write(request)),
        "stale create approval contacted a mutating route: {stale_requests:?}"
    );
    assert_no_push_or_version(&cli_vm, "C1 stale create approval");

    let mcp_vm = admin::start();
    let mcp_fixture = recovery_fixture(&mcp_vm, Some(CREATE), None, Vec::new());
    let mut client = Client::ready(&mcp_fixture.machine);
    client.secret = Some(mcp_fixture.machine.kept_credential(&mcp_vm));
    let preflight = client.refused("vibe_deploy", &["--project", project.dir.to_str().unwrap()]);
    assert_eq!(
        preflight["error"]["reason"], "source-upload-confirmation-required",
        "{preflight}"
    );
    let mcp_consent = preflight["error"]["confirmation"]
        .as_str()
        .expect("create confirmation")
        .to_owned();
    assert!(mcp_consent.starts_with("create-"));
    private(&mcp_consent);
    let mcp_run = client.refused(
        "vibe_deploy",
        &[
            "--project",
            project.dir.to_str().unwrap(),
            UPLOAD,
            "--confirm-source",
            &mcp_consent,
        ],
    );
    let mcp_error = mcp_run["error"].clone();
    private(&mcp_run.to_string());
    assert_uncertain_creation(&mcp_error, "C1 MCP");
    compare_cli_and_mcp(&cli_error, &mcp_error, "C1");
    assert_lost_create_state(&mcp_fixture, &mcp_vm, "C1 MCP");
    assert_no_push_or_version(&mcp_vm, "C1 MCP");
    client.ping();
    client.ok("vibe_applications", &[]);
    client.finish();
}

#[test]
fn lost_create_reply_cli_text_is_not_confirmation() {
    let vm = admin::start();
    let project = deploy_project("recovery-c1-text", APP);
    let fixture = recovery_fixture(&vm, Some(CREATE), None, Vec::new());
    let consent = approval(&deploy(&fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = fixture.machine.kept_credential(&vm);
    let run = deploy_in_words(&fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let message = run.text_error(1);
    assert_uncertain_creation_message(&message, "C1 CLI text");
    assert_lost_create_state(&fixture, &vm, "C1 CLI text");
    assert_no_push_or_version(&vm, "C1 CLI text");
}

fn create_rewrite_is_unknown_creation(label: &str, reply: CreateReply) {
    let vm = admin::start();
    let project = deploy_project(label, APP);
    let fixture = recovery_reply_fixture(&vm, RecoveryReply::Create(reply));
    let consent = approval(&deploy(&fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = fixture.machine.kept_credential(&vm);
    let run = deploy(&fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let error = failed(&run);
    assert_uncertain_creation(&error, label);
    assert_lost_create_state(&fixture, &vm, label);
    assert_no_push_or_version(&vm, label);
}

#[test]
fn malformed_json_create_reply_is_unknown_creation() {
    create_rewrite_is_unknown_creation("recovery-c3-malformed-json", CreateReply::MalformedJson);
}

#[test]
fn truncated_create_reply_is_unknown_creation() {
    create_rewrite_is_unknown_creation("recovery-c3-truncated", CreateReply::Truncated);
}

#[test]
fn missing_application_id_create_reply_is_unknown_creation() {
    create_rewrite_is_unknown_creation("recovery-c3-missing-id", CreateReply::MissingId);
}

#[test]
fn non_positive_application_id_create_reply_is_unknown_creation() {
    for id in [0, -1] {
        let label = format!("recovery-c3-non-positive-id-{id}");
        create_rewrite_is_unknown_creation(&label, CreateReply::NonPositiveId(id));
    }
}

#[test]
fn wrong_name_create_reply_is_unknown_creation() {
    create_rewrite_is_unknown_creation("recovery-c3-wrong-name", CreateReply::WrongName);
}

#[test]
fn contributor_false_create_reply_is_unknown_creation() {
    create_rewrite_is_unknown_creation(
        "recovery-c3-contributor-false",
        CreateReply::ContributorFalse,
    );
}

#[test]
fn create_503_after_forward_is_unknown_creation_in_cli_and_mcp() {
    let project = deploy_project("recovery-c3-create-503", APP);

    let cli_vm = admin::start();
    let cli_fixture = recovery_fixture(
        &cli_vm,
        None,
        Some(Synthetic {
            route: CREATE,
            when: SyntheticWhen::AfterForward,
            external_ref_update: None,
        }),
        Vec::new(),
    );
    let consent = approval(&deploy(&cli_fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = cli_fixture.machine.kept_credential(&cli_vm);
    let run = deploy(&cli_fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let cli_error = failed(&run);
    assert_eq!(
        cli_error["reason"],
        json!("unavailable"),
        "create 503 CLI JSON: {cli_error}"
    );
    assert_uncertain_creation_not_confirmed(&cli_error, "create 503 CLI JSON");
    assert_lost_create_state(&cli_fixture, &cli_vm, "create 503 CLI JSON");
    assert_no_push_or_version(&cli_vm, "create 503 CLI JSON");

    let text_vm = admin::start();
    let text_fixture = recovery_fixture(
        &text_vm,
        None,
        Some(Synthetic {
            route: CREATE,
            when: SyntheticWhen::AfterForward,
            external_ref_update: None,
        }),
        Vec::new(),
    );
    let consent = approval(&deploy(&text_fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = text_fixture.machine.kept_credential(&text_vm);
    let run = deploy_in_words(&text_fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let message = run.text_error(1);
    assert_uncertain_creation_message(&message, "create 503 CLI text");
    assert_lost_create_state(&text_fixture, &text_vm, "create 503 CLI text");
    assert_no_push_or_version(&text_vm, "create 503 CLI text");

    let mcp_vm = admin::start();
    let mcp_fixture = recovery_fixture(
        &mcp_vm,
        None,
        Some(Synthetic {
            route: CREATE,
            when: SyntheticWhen::AfterForward,
            external_ref_update: None,
        }),
        Vec::new(),
    );
    let (mut client, mcp_error) =
        recovery_mcp_create_deploy(&mcp_fixture, &mcp_vm, &project, "create 503 MCP");
    assert_eq!(
        mcp_error["reason"],
        json!("unavailable"),
        "create 503 MCP: {mcp_error}"
    );
    assert_uncertain_creation_not_confirmed(&mcp_error, "create 503 MCP");
    compare_cli_and_mcp(&cli_error, &mcp_error, "create 503");
    assert_lost_create_state(&mcp_fixture, &mcp_vm, "create 503 MCP");
    assert_no_push_or_version(&mcp_vm, "create 503 MCP");
    client.ping();
    client.ok("vibe_applications", &[]);
    client.finish();
}

#[test]
fn abnormal_create_201_is_unknown_creation_in_mcp_matching_cli() {
    for (label, reply) in [
        ("recovery-c3-mcp-malformed", CreateReply::MalformedJson),
        (
            "recovery-c3-mcp-non-positive",
            CreateReply::NonPositiveId(0),
        ),
    ] {
        let project = deploy_project(label, APP);
        let cli_vm = admin::start();
        let cli_fixture = recovery_reply_fixture(&cli_vm, RecoveryReply::Create(reply));
        let consent = approval(&deploy(&cli_fixture.machine, &project.dir, &[]));
        assert!(consent.starts_with("create-"));
        let secret = cli_fixture.machine.kept_credential(&cli_vm);
        let run = deploy(&cli_fixture.machine, &project.dir, &approved(&consent));
        assert_private_run(&run, &secret);
        let cli_error = failed(&run);
        assert_uncertain_creation(&cli_error, label);
        assert_lost_create_state(&cli_fixture, &cli_vm, label);
        assert_no_push_or_version(&cli_vm, label);

        let mcp_vm = admin::start();
        let mcp_fixture = recovery_reply_fixture(&mcp_vm, RecoveryReply::Create(reply));
        let (mut client, mcp_error) =
            recovery_mcp_create_deploy(&mcp_fixture, &mcp_vm, &project, label);
        assert_uncertain_creation(&mcp_error, label);
        compare_cli_and_mcp(&cli_error, &mcp_error, label);
        assert_lost_create_state(&mcp_fixture, &mcp_vm, label);
        assert_no_push_or_version(&mcp_vm, label);
        client.ping();
        client.ok("vibe_applications", &[]);
        client.finish();
    }
}

#[test]
fn cli_sigint_after_create_forwarded_is_unknown_creation() {
    let vm = admin::start();
    let project = deploy_project("recovery-sigint-create", APP);
    let held = recovery_held_fixture(&vm, CREATE);
    let consent = approval(&deploy(&held.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = held.machine.kept_credential(&vm);
    let running = recovery_spawn_deploy(&held.machine, &project.dir, &approved(&consent));
    let reached = held.reached.recv_timeout(WAIT).unwrap();
    running.signal("INT");
    let run = running.wait(Duration::from_secs(10));
    recovery_release_held(&held);
    assert_eq!(reached["status"], json!(201), "{reached}");
    assert!(reached["request_id"].is_null(), "{reached}");
    assert_private_run(&run, &secret);
    let failure = failed(&run);
    assert_eq!(
        failure["reason"],
        json!("interrupted"),
        "SIGINT after create: {failure}"
    );
    assert_uncertain_creation(&failure, "SIGINT after create");
    assert_create_state_without_follow_up(&held.seen, &vm, "SIGINT after create");
}

#[test]
fn cli_sigint_after_version_forwarded_is_unknown_version_outcome() {
    let vm = admin::start();
    let project = deploy_project("recovery-sigint-version", APP);
    let held = recovery_held_fixture(&vm, VERSIONS);
    let consent = approval(&deploy(&held.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = held.machine.kept_credential(&vm);
    let running = recovery_spawn_deploy(&held.machine, &project.dir, &approved(&consent));
    let reached = held.reached.recv_timeout(WAIT).unwrap();
    running.signal("INT");
    let run = running.wait(Duration::from_secs(10));
    recovery_release_held(&held);
    assert_eq!(reached["status"], json!(201), "{reached}");
    assert_private_run(&run, &secret);
    let failure = failed(&run);
    assert_eq!(
        failure["reason"],
        json!("interrupted"),
        "SIGINT after Version: {failure}"
    );
    assert_created_version_uncertain(&failure, "SIGINT after Version");
    assert_one_push_and_version(&vm, "SIGINT after Version");
}

#[test]
fn pre_send_create_refusals_are_not_unknown_creation() {
    let vm = admin::start();
    let project = deploy_project("recovery-c2-pre-send", APP);
    let fixture = recovery_fixture(&vm, None, None, Vec::new());
    let run = deploy(&fixture.machine, &project.dir, &[UPLOAD]);
    run.json_error(3, "source-upload-confirmation-required");
    let error = run.json()["error"].clone();
    assert_not_maybe_created(&error, "C2 missing confirmation");
    let requests = fixture.seen.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .all(|request| !is_publication_write(request)),
        "C2 missing confirmation sent a mutation: {requests:?}"
    );
    assert_eq!(
        vm.api_as(&dana().in_groups(&[BUILDERS]))
            .get_application(APP)
            .status,
        404
    );

    let stale_vm = admin::start();
    let stale_project = deploy_project("recovery-c2-stale", APP);
    let stale_fixture = recovery_fixture(&stale_vm, None, None, Vec::new());
    let old = approval(&deploy(&stale_fixture.machine, &stale_project.dir, &[]));
    assert!(old.starts_with("create-"));
    stale_vm
        .api_as(&dana().in_groups(&[BUILDERS]))
        .create_application(APP)
        .expect_status(201);
    let before = stale_fixture.seen.lock().unwrap().len();
    let stale = deploy(&stale_fixture.machine, &stale_project.dir, &approved(&old));
    stale.json_error(3, "source-upload-confirmation-required");
    let stale_error = stale.json()["error"].clone();
    assert_not_maybe_created(&stale_error, "C2 stale create");
    let fresh = stale_error["confirmation"]
        .as_str()
        .expect("fresh non-create confirmation");
    assert!(!fresh.starts_with("create-"), "{fresh:?}");
    assert_ne!(fresh, old);
    let requests = stale_fixture.seen.lock().unwrap()[before..].to_vec();
    assert!(
        requests
            .iter()
            .all(|request| !is_publication_write(request)),
        "C2 stale create approval sent a write: {requests:?}"
    );
    assert_no_push_or_version(&stale_vm, "C2 stale create");
}

#[test]
fn definitive_name_taken_after_create_is_not_unknown_creation() {
    let vm = admin::start();
    let project = deploy_project("recovery-c2-name-taken", APP);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let rival = owner
        .request(CREATE)
        .method("POST")
        .json(&json!({"name": APP}));
    let fixture = recovery_fixture(&vm, None, None, vec![(CREATE, Box::new(rival))]);
    let consent = approval(&deploy(&fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = fixture.machine.kept_credential(&vm);
    let run = deploy(&fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    run.json_error(3, "name-taken");
    let error = run.json()["error"].clone();
    assert_not_maybe_created(&error, "C2 name-taken");
    assert_no_external_marker(&error, "C2 name-taken");
    let application = owner.application(APP);
    assert!(
        application["application_id"]
            .as_i64()
            .is_some_and(|id| id > 0),
        "{application}"
    );
    assert_eq!(application["serving_version"], Value::Null);
    assert_no_push_or_version(&vm, "C2 name-taken");
    let requests = fixture.seen.lock().unwrap().clone();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.as_str() == "POST /v1/applications")
            .count(),
        1,
        "{requests:?}"
    );
    let at = requests
        .iter()
        .position(|request| request == "POST /v1/applications")
        .unwrap();
    assert!(
        requests[at + 1..]
            .iter()
            .all(|request| !is_publication_write(request)),
        "{requests:?}"
    );
}

#[test]
fn lost_version_reply_cli_json_and_mcp_are_unknown_version_outcome() {
    let cli_vm = admin::start();
    let project = deploy_project("recovery-c4", APP);
    let cli_fixture = recovery_fixture(&cli_vm, Some(VERSIONS), None, Vec::new());
    let consent = approval(&deploy(&cli_fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = cli_fixture.machine.kept_credential(&cli_vm);
    let run = deploy(&cli_fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let cli_error = failed(&run);
    assert_created_version_uncertain(&cli_error, "C4 CLI JSON");
    let exchange = cli_fixture.captured.recv_timeout(WAIT).unwrap();
    assert_eq!(exchange["status"], json!(201), "{exchange}");
    assert!(cli_fixture.captured.try_recv().is_err());
    assert_one_push_and_version(&cli_vm, "C4 CLI JSON");
    let cli_requests = cli_fixture.seen.lock().unwrap().clone();
    assert!(
        cli_requests
            .iter()
            .any(|request| request == "POST /v1/applications/board/versions"),
        "{cli_requests:?}"
    );

    let mcp_vm = admin::start();
    let mcp_fixture = recovery_fixture(&mcp_vm, Some(VERSIONS), None, Vec::new());
    let mut client = Client::ready(&mcp_fixture.machine);
    client.secret = Some(mcp_fixture.machine.kept_credential(&mcp_vm));
    let preflight = client.refused("vibe_deploy", &["--project", project.dir.to_str().unwrap()]);
    assert_eq!(
        preflight["error"]["reason"], "source-upload-confirmation-required",
        "{preflight}"
    );
    let mcp_consent = preflight["error"]["confirmation"]
        .as_str()
        .expect("create confirmation")
        .to_owned();
    assert!(mcp_consent.starts_with("create-"));
    private(&mcp_consent);
    let mcp_run = client.refused(
        "vibe_deploy",
        &[
            "--project",
            project.dir.to_str().unwrap(),
            UPLOAD,
            "--confirm-source",
            &mcp_consent,
        ],
    );
    let mcp_error = mcp_run["error"].clone();
    private(&mcp_run.to_string());
    assert_created_version_uncertain(&mcp_error, "C4 MCP");
    compare_cli_and_mcp(&cli_error, &mcp_error, "C4");
    let exchange = mcp_fixture.captured.recv_timeout(WAIT).unwrap();
    assert_eq!(exchange["status"], json!(201), "{exchange}");
    assert!(mcp_fixture.captured.try_recv().is_err());
    assert_one_push_and_version(&mcp_vm, "C4 MCP");
    client.ping();
    client.finish();
}

#[test]
fn lost_version_reply_cli_text_is_unknown_version_outcome() {
    let vm = admin::start();
    let project = deploy_project("recovery-c4-text", APP);
    let fixture = recovery_fixture(&vm, Some(VERSIONS), None, Vec::new());
    let consent = approval(&deploy(&fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = fixture.machine.kept_credential(&vm);
    let run = deploy_in_words(&fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let message = run.text_error(1);
    assert_version_uncertain_message(&message, "C4 CLI text");
    recovery_guidance(&json!({"message": message}), None);
    let exchange = fixture.captured.recv_timeout(WAIT).unwrap();
    assert_eq!(exchange["status"], json!(201), "{exchange}");
    assert!(fixture.captured.try_recv().is_err());
    assert_one_push_and_version(&vm, "C4 CLI text");
}

#[test]
fn unusable_version_success_after_creation_is_unknown_version_outcome() {
    let vm = admin::start();
    let project = deploy_project("recovery-c5-changed-version", APP);
    let enabled = Arc::new(AtomicBool::new(false));
    let (proxy, machine, captured) = relay(&vm, Relay::ChangeId(VERSIONS, Arc::clone(&enabled)));
    let consent = approval(&deploy(&machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    enabled.store(true, Ordering::SeqCst);
    let secret = machine.kept_credential(&vm);
    let run = deploy(&machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    drop(proxy);
    let failure = failed(&run);
    assert_created_version_uncertain(&failure, "C5");
    assert!(
        captured
            .into_iter()
            .any(|event| event["altered"] == VERSIONS),
        "altered Version reply was never reached\n{}",
        run.describe()
    );
    assert_one_push_and_version(&vm, "C5");
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let id = owner.application(APP)["application_id"].as_i64().unwrap();
    assert!(id > 0);
    assert_eq!(
        owner.versions(APP)[0]["source"]["application_id"],
        json!(id)
    );
}

#[test]
fn hosted_source_503_after_forward_keeps_recovery_guidance() {
    let vm = admin::start();
    let project = deploy_project("recovery-c6-source-503", APP);
    let fixture = recovery_fixture(
        &vm,
        None,
        Some(Synthetic {
            route: SOURCE,
            when: SyntheticWhen::AfterForward,
            external_ref_update: None,
        }),
        Vec::new(),
    );
    let consent = approval(&deploy(&fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = fixture.machine.kept_credential(&vm);
    let run = deploy(&fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let failure = failed(&run);
    assert_eq!(failure["reason"], json!("unavailable"), "{failure}");
    assert_eq!(failure["created"], json!(true), "{failure}");
    recovery_guidance(&failure, None);
    let exchange = fixture.captured.recv_timeout(WAIT).unwrap();
    assert_eq!(exchange["synthetic"], json!(SOURCE));
    assert_eq!(exchange["status"], json!(201), "{exchange}");
    assert!(fixture.captured.try_recv().is_err());
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let app = owner.application(APP);
    assert!(
        app["application_id"].as_i64().is_some_and(|id| id > 0),
        "{app}"
    );
    assert_eq!(
        owner.get(PUSHES).expect_status(200).json()["pushes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(owner.versions(APP).is_empty());
    let requests = fixture.seen.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .any(|request| request == "POST /v1/applications/board/source"),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| request != "POST /v1/applications/board/versions"),
        "a Version was sent after a failed source: {requests:?}"
    );
}

#[test]
fn hosted_version_503_after_forward_is_unknown_version_outcome() {
    let vm = admin::start();
    let project = deploy_project("recovery-c7-version-503", APP);
    let fixture = recovery_fixture(
        &vm,
        None,
        Some(Synthetic {
            route: VERSIONS,
            when: SyntheticWhen::AfterForward,
            external_ref_update: None,
        }),
        Vec::new(),
    );
    let consent = approval(&deploy(&fixture.machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    let secret = fixture.machine.kept_credential(&vm);
    let run = deploy(&fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let failure = failed(&run);
    assert_eq!(failure["reason"], json!("unavailable"), "{failure}");
    assert_created_version_uncertain(&failure, "C7");
    let exchange = fixture.captured.recv_timeout(WAIT).unwrap();
    assert_eq!(exchange["synthetic"], json!(VERSIONS));
    assert_eq!(exchange["status"], json!(201), "{exchange}");
    assert!(fixture.captured.try_recv().is_err());
    assert_one_push_and_version(&vm, "C7");
}

#[derive(Clone, Copy)]
enum ExternalWarning {
    Cleared,
    Kept,
}

fn external_source_503(
    when: SyntheticWhen,
    header: Option<&'static str>,
    expected: ExternalWarning,
) {
    let label = match expected {
        ExternalWarning::Cleared => "recovery-external-source-not-sent",
        ExternalWarning::Kept => "recovery-external-source-unconfirmed",
    };
    let site = Installation::new();
    let vm = site.bound(1);
    let project = deploy_project(label, APP);
    let fixture = recovery_fixture(
        &vm,
        None,
        Some(Synthetic {
            route: SOURCE,
            when,
            external_ref_update: header,
        }),
        Vec::new(),
    );
    let consent = approval(&deploy(&fixture.machine, &project.dir, &[]));
    assert!(!consent.starts_with("create-"), "{consent:?}");
    let secret = fixture.machine.kept_credential(&vm);
    let run = deploy(&fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let failure = failed(&run);
    private(&failure.to_string());
    assert_eq!(failure["reason"], json!("unavailable"), "{failure}");
    assert_ne!(failure.get("created"), Some(&json!(true)), "{failure}");
    match expected {
        ExternalWarning::Cleared => {
            assert_ne!(
                failure["external_push_may_remain"],
                json!(true),
                "{failure}"
            );
            let words = lower_words(failure["message"].as_str().unwrap_or_default());
            assert!(
                !words.contains("remote") && !words.contains("external"),
                "not-sent refusal still warned about the external write: {failure}"
            );
        }
        ExternalWarning::Kept => {
            external_warning(&failure);
            recovery_guidance(&failure, Some(&site));
        }
    }
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let history = owner.get(PUSHES).expect_status(200).json();
    let requests = fixture.seen.lock().unwrap().clone();
    match expected {
        ExternalWarning::Cleared => {
            assert_eq!(site.updates(), 0);
            assert_eq!(history["pushes"], json!([]));
            assert!(owner.versions(APP).is_empty());
        }
        ExternalWarning::Kept => {
            assert_eq!(site.updates(), 1);
            assert_eq!(history["pushes"].as_array().unwrap().len(), 1);
            assert!(owner.versions(APP).is_empty());
        }
    }
    assert!(
        requests
            .iter()
            .all(|request| request != "POST /v1/applications/board/versions"),
        "a Version was sent after a failed source: {requests:?}"
    );
}

#[test]
fn external_source_503_respects_the_not_sent_marker() {
    external_source_503(
        SyntheticWhen::Before,
        Some("not-sent"),
        ExternalWarning::Cleared,
    );
    for header in [None, Some("may-remain")] {
        external_source_503(SyntheticWhen::AfterForward, header, ExternalWarning::Kept);
    }
}

#[test]
fn external_version_503_after_recorded_push_keeps_the_external_warning() {
    let site = Installation::new();
    let vm = site.bound(1);
    let project = deploy_project("recovery-external-version-503", APP);
    let fixture = recovery_fixture(
        &vm,
        None,
        Some(Synthetic {
            route: VERSIONS,
            when: SyntheticWhen::AfterForward,
            external_ref_update: None,
        }),
        Vec::new(),
    );
    let consent = approval(&deploy(&fixture.machine, &project.dir, &[]));
    assert!(!consent.starts_with("create-"), "{consent:?}");
    let secret = fixture.machine.kept_credential(&vm);
    let run = deploy(&fixture.machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    let failure = failed(&run);
    private(&failure.to_string());
    assert_eq!(failure["reason"], json!("unavailable"), "{failure}");
    assert_ne!(failure.get("created"), Some(&json!(true)), "{failure}");
    assert_version_uncertain_message(failure["message"].as_str().unwrap(), "external Version 503");
    recovery_guidance(&failure, Some(&site));
    let exchange = fixture.captured.recv_timeout(WAIT).unwrap();
    assert_eq!(exchange["synthetic"], json!(VERSIONS));
    assert_eq!(exchange["status"], json!(201), "{exchange}");
    assert_eq!(site.updates(), 1);
    assert_one_push_and_version(&vm, "external Version 503");
}

#[test]
fn changed_create_identity_does_not_claim_current_application_or_adopt() {
    let vm = admin::start();
    let project = deploy_project("recovery-changed-create-identity", APP);
    let enabled = Arc::new(AtomicBool::new(false));
    let (proxy, machine, captured) = relay(&vm, Relay::ChangeId(CREATE, Arc::clone(&enabled)));
    let consent = approval(&deploy(&machine, &project.dir, &[]));
    assert!(consent.starts_with("create-"));
    enabled.store(true, Ordering::SeqCst);
    let secret = machine.kept_credential(&vm);
    let run = deploy(&machine, &project.dir, &approved(&consent));
    assert_private_run(&run, &secret);
    drop(proxy);
    assert!(
        captured.into_iter().any(|event| event["altered"] == CREATE),
        "altered create reply was never reached\n{}",
        run.describe()
    );
    let failure = denied(&run);
    private(&failure.to_string());
    assert_eq!(failure["created"], json!(true), "{failure}");
    let message = failure["message"].as_str().unwrap();
    assert_no_no_version(message, "changed create identity");
    let words = lower_words(message);
    assert!(
        !words.contains("now exists")
            && !words.contains("exists with")
            && !words.contains("is live"),
        "identity failure claimed current existence: {message:?}"
    );
    assert_no_external_marker(&failure, "changed create identity");
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let application = owner.application(APP);
    assert!(
        application["application_id"]
            .as_i64()
            .is_some_and(|id| id > 0),
        "{application}"
    );
    assert_eq!(application["serving_version"], Value::Null);
    assert_no_push_or_version(&vm, "changed create identity");
}
