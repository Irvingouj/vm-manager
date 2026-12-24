//! Builder capability summary: what the tool knows independently of discovery,
//! what the installation reports, and what this User can access right now.

use std::fs;

use blackbox::outbound::{Cert, Origin, Reply};
use blackbox::people::alice;
use blackbox::resources::revoke;
use blackbox::storage::{FILE_BOUND, FILES_CONTACT, REQUEST_BODY_BOUND, Storage};
use blackbox::tls::{Authority, api_name, place_at};
use blackbox::tool::{Machine, Run, is_bidi, refs, signed_in_as, windows_in};
use blackbox::{Vm, VmOptions};
use serde_json::{Value, json};

const JSON: &[&str] = &["capabilities", "--json"];
const HUMAN: &[&str] = &["capabilities"];
const LINKS: [&str; 4] = [
    "vibe docs storage",
    "vibe docs database",
    "vibe docs testing",
    "vibe resources",
];

fn expected(machine: &Machine, status: &str) -> Value {
    let docs = machine.run(&["docs", "--json"]).ok_json();
    json!({
        "schema": 1, "tool_version": docs["tool_version"],
        "sdk": {"bundled_version":docs["sdk_version"], "storage":["user","application","shared"], "postgres":true},
        "local": {"storage":"simulated", "postgres":"simulated",
                  "file_bytes":FILE_BOUND, "request_body_bytes":REQUEST_BODY_BOUND},
        "installation": {"status":status, "version":null, "matches_tool":null,
                         "file_bytes":null, "request_body_bytes":null,
                         "storage":"unknown", "postgres":"unknown", "private_storage":"unknown"},
        "resources":null, "learn_more":LINKS
    })
}

fn human(run: &Run, facts: &[&str]) -> String {
    let text = run.ok_text();
    assert!(
        !text
            .chars()
            .any(|c| is_bidi(c) || (c.is_control() && c != '\n' && c != '\t'))
    );
    let words = text.to_lowercase();
    for fact in LINKS
        .iter()
        .chain(["sdk", "local", "simulat", "private"].iter())
        .chain(facts)
    {
        assert!(words.contains(fact), "missing {fact:?} in:\n{text}");
    }
    words
}

#[test]
fn signed_out_still_describes_the_sdk_and_local_limits_without_writing() {
    let machine = Machine::new();
    let want = expected(&machine, "refused");
    let before = machine.all_files();
    assert_eq!(machine.run(JSON).ok_json(), want);
    human(
        &machine.run(HUMAN),
        &[
            "vibe sign-in",
            "refused",
            "unknown",
            want["tool_version"].as_str().unwrap(),
            want["sdk"]["bundled_version"].as_str().unwrap(),
            &FILE_BOUND.to_string(),
            &REQUEST_BODY_BOUND.to_string(),
        ],
    );
    assert_eq!(machine.all_files(), before);
}

fn empty_installation(vm: &Vm, private: &str) -> (Machine, Value) {
    let user = alice().in_groups(&["staff", "editors"]);
    let machine = signed_in_as(vm, &user);
    let mut want = expected(&machine, "available");
    let list = vm.api_as(&user).list_resources();
    list.expect_status(200);
    assert_eq!(list.json(), json!({"resources":[]}));
    for (name, value) in [
        ("Vibe-Version", want["tool_version"].as_str().unwrap()),
        ("Vibe-File-Bytes", &FILE_BOUND.to_string()),
        ("Vibe-Request-Body-Bytes", &REQUEST_BODY_BOUND.to_string()),
        ("Vibe-Private-Storage", private),
    ] {
        assert_eq!(list.headers_named(name), [value], "{name}");
    }
    want["installation"] = json!({
        "status":"available", "version":want["tool_version"], "matches_tool":true,
        "file_bytes":FILE_BOUND, "request_body_bytes":REQUEST_BODY_BOUND,
        "private_storage":private, "storage":"unavailable", "postgres":"unavailable"
    });
    want["resources"] = json!([]);
    assert_eq!(machine.run(JSON).ok_json(), want);
    (machine, want)
}

#[test]
fn no_storage_root_and_no_shared_resources_are_known_unavailable() {
    let vm = Vm::start(&VmOptions::new().stand_in_sign_in());
    let (machine, _) = empty_installation(&vm, "unavailable");
    human(&machine.run(HUMAN), &["unavailable", "storage", "postgres"]);
}

#[test]
fn private_storage_shared_resources_and_live_grants_are_independent() {
    let s = Storage::start();
    let (machine, mut want) = empty_installation(&s.vm, "available");
    let credential = machine.kept_credential(&s.vm);
    s.register("media");
    s.grant("media", "others", "write");
    want["installation"]["storage"] = json!("available");
    want["resources"] =
        json!([{"name":"media","kind":"storage","your_access":null,"status":"refused"}]);
    assert_eq!(machine.run(JSON).ok_json(), want);
    let run = machine.run(HUMAN);
    human(&run, &["media", "refused", "unavailable"]);
    assert!(windows_in(&run.texts(), &credential).is_empty());
    for (_, output) in run.texts() {
        assert!(!output.contains(FILES_CONTACT));
        assert!(!output.contains(s.place.root().to_str().unwrap()));
    }

    s.register_postgres("ledger");
    s.grant("ledger", "staff", "structure");
    s.grant("media", "staff", "read");
    s.grant("media", "editors", "write");
    want["installation"]["postgres"] = json!("available");
    want["resources"] = json!([
        {"name":"ledger","kind":"postgres","your_access":"structure","status":"available"},
        {"name":"media","kind":"storage","your_access":"write","status":"available"}
    ]);
    assert_eq!(machine.run(JSON).ok_json(), want);
    human(
        &machine.run(HUMAN),
        &["ledger", "structure", "media", "write", "manifest", "user"],
    );
    revoke(&s.admin(), "media", "editors").expect_status(200);
    want["resources"][1]["your_access"] = json!("read");
    assert_eq!(machine.run(JSON).ok_json(), want);
    revoke(&s.admin(), "media", "staff").expect_status(200);
    want["resources"][1]["your_access"] = Value::Null;
    want["resources"][1]["status"] = json!("refused");
    assert_eq!(machine.run(JSON).ok_json(), want);
}

const KEY: &str = "vmtc_abcdefghijklmnopqrstuvwxyz0123456789abcdefg";
const PRIVATE: &str = "private-canary";

struct Stub {
    machine: Machine,
    origin: Origin,
    ca: String,
}

impl Stub {
    fn new() -> Self {
        let authority = Authority::new("Capabilities");
        let origin = Origin::start(Cert::from_identity(&authority.issue(&[&api_name()])).wire());
        let machine = Machine::new();
        let ca = machine.root().join("ca.pem");
        fs::write(&ca, authority.pem()).unwrap();
        let user = alice();
        let issued = reply(
            201,
            &json!({
                "credential":KEY, "user":user.id, "groups":[], "platform_administrator":false,
                "expires_at":"2099-01-01T00:00:00.000000Z"
            }),
        );
        origin.script(move |request| match request.path() {
            "/v1/installation" => reply(
                200,
                &json!({"domain":blackbox::DOMAIN,"sign_in":"stand-in","sign_in_address":null}),
            ),
            "/v1/tool-credentials" => issued.clone(),
            _ => Reply::new(404),
        });
        let mut args = vec!["sign-in".to_owned()];
        args.extend(place_at(origin.port()));
        args.extend(["--stand-in-user".to_owned(), user.id, "--json".to_owned()]);
        let ca = ca.to_str().unwrap().to_owned();
        machine
            .run_with_env(&refs(&args), &[("VIBE_CA_FILE", &ca)])
            .ok_json();
        Self {
            machine,
            origin,
            ca,
        }
    }

    fn run(&self, args: &[&str]) -> Run {
        let before = self.origin.requests().len();
        let files = self.machine.all_files();
        let file = self.machine.credential_file();
        let saved = fs::read(&file).unwrap();
        let run = self
            .machine
            .run_with_env(args, &[("VIBE_CA_FILE", &self.ca)]);
        assert!(windows_in(&run.texts(), KEY).is_empty());
        assert!(run.texts().iter().all(|(_, text)| !text.contains(PRIVATE)));
        run.expect_code(0);
        assert_eq!(self.machine.all_files(), files);
        assert_eq!(fs::read(file).unwrap(), saved);
        let requests = self.origin.requests();
        assert_eq!(requests.len(), before + 1);
        let request = &requests[before];
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/v1/resources");
        assert_eq!(
            request.header_all("authorization"),
            [format!("Bearer {KEY}")]
        );
        run
    }
}

fn reply(status: u16, body: &Value) -> Reply {
    Reply::new(status)
        .header("content-type", "application/json")
        .header("X-Internal", PRIVATE)
        .body(body.to_string().as_bytes())
}

fn archive() -> Value {
    json!({
        "name":"archive","kind":"storage","description":"\u{001b}[31m\u{202e}private-canary",
        "owner":PRIVATE,"contact":KEY,"your_access":"read",
        "created_by":PRIVATE,"created_at":"2026-12-01T00:00:00.000000Z"
    })
}

fn discovery(resource: &Value) -> Reply {
    reply(200, &json!({"resources":[resource]}))
        .header("Vibe-Version", "9.8.7")
        .header("Vibe-File-Bytes", "123456")
        .header("Vibe-Request-Body-Bytes", "234567")
        .header("Vibe-Private-Storage", "unavailable")
}

fn unknown_resource(stub: &Stub, resource: &Value) {
    stub.origin.always(discovery(resource));
    assert_eq!(stub.run(JSON).ok_json(), expected(&stub.machine, "unknown"));
    human(&stub.run(HUMAN), &["unknown"]);
}

#[test]
fn only_explicit_null_reports_no_grant() {
    let stub = Stub::new();
    let mut resource = archive();
    resource["your_access"] = Value::Null;
    stub.origin.always(discovery(&resource));
    let report = stub.run(JSON).ok_json();
    assert_eq!(report["installation"]["status"], "available");
    assert_eq!(
        report["resources"],
        json!([{
            "name":"archive","kind":"storage","your_access":null,"status":"refused"
        }])
    );
    resource.as_object_mut().unwrap().remove("your_access");
    unknown_resource(&stub, &resource);
}

#[test]
fn invalid_resource_name_invalidates_discovery() {
    let mut resource = archive();
    resource["name"] = json!("bad-name");
    unknown_resource(&Stub::new(), &resource);
}

#[test]
fn even_a_valid_resource_name_must_never_echo_the_credential() {
    let mut resource = archive();
    resource["name"] = json!(format!("files_{KEY}_old"));
    unknown_resource(&Stub::new(), &resource);
}

#[test]
fn storage_cannot_have_structure_access() {
    let mut resource = archive();
    resource["your_access"] = json!("structure");
    unknown_resource(&Stub::new(), &resource);
}

#[test]
fn repeated_metadata_is_unknown_even_when_the_values_agree() {
    let stub = Stub::new();
    stub.origin.always(
        discovery(&archive())
            .header("vibe-version", "9.8.7")
            .header("vibe-file-bytes", "123456")
            .header("vibe-request-body-bytes", "234567")
            .header("vibe-private-storage", "unavailable"),
    );
    let mut want = expected(&stub.machine, "available");
    want["installation"]["storage"] = json!("available");
    want["installation"]["postgres"] = json!("unavailable");
    want["resources"] =
        json!([{"name":"archive","kind":"storage","your_access":"read","status":"available"}]);
    assert_eq!(stub.run(JSON).ok_json(), want);
}

#[test]
fn different_release_and_limits_are_reported_without_echoing_other_server_data() {
    let stub = Stub::new();
    stub.origin.always(discovery(&archive()));
    let mut want = expected(&stub.machine, "available");
    want["installation"] = json!({"status":"available","version":"9.8.7","matches_tool":false,
        "file_bytes":123456,"request_body_bytes":234567,"storage":"available",
        "postgres":"unavailable","private_storage":"unavailable"});
    want["resources"] =
        json!([{"name":"archive","kind":"storage","your_access":"read","status":"available"}]);
    assert_eq!(stub.run(JSON).ok_json(), want);
    let words = human(
        &stub.run(HUMAN),
        &["9.8.7", "123456", "234567", "archive", "read"],
    );
    assert!(
        [
            "differ",
            "mismatch",
            "does not match",
            "don't match",
            "matches: no"
        ]
        .iter()
        .any(|s| words.contains(s)),
        "{words}"
    );
}

#[test]
fn legacy_and_invalid_headers_leave_only_the_missing_facts_unknown() {
    let stub = Stub::new();
    let list = || reply(200, &json!({"resources":[]}));
    stub.origin.always(list());
    let mut want = expected(&stub.machine, "available");
    want["installation"]["storage"] = json!("unavailable");
    want["installation"]["postgres"] = json!("unavailable");
    want["resources"] = json!([]);
    assert_eq!(stub.run(JSON).ok_json(), want);
    stub.origin.always(
        list()
            .header("Vibe-Version", KEY)
            .header("Vibe-Private-Storage", PRIVATE)
            .header("Vibe-File-Bytes", "-1")
            .header("Vibe-Request-Body-Bytes", "987654"),
    );
    want["installation"]["request_body_bytes"] = json!(987654);
    assert_eq!(stub.run(JSON).ok_json(), want);
    human(&stub.run(HUMAN), &["unknown", "987654"]);
}

#[test]
fn refusal_and_failed_discovery_keep_local_facts_and_discard_remote_metadata() {
    let stub = Stub::new();
    for (status, reason, expected_status) in [
        (401, "sign-in-expired", "refused"),
        (403, "not-an-administrator", "refused"),
        (503, "unavailable", "unknown"),
        (200, "malformed", "unknown"),
    ] {
        stub.origin.always(
            reply(
                status,
                &json!({"error":{"reason":reason,"message":format!("{PRIVATE} {KEY}")}}),
            )
            .header("Vibe-Version", "1.2.3")
            .header("Vibe-Private-Storage", "available")
            .header("Vibe-File-Bytes", "123")
            .header("Vibe-Request-Body-Bytes", "456"),
        );
        assert_eq!(
            stub.run(JSON).ok_json(),
            expected(&stub.machine, expected_status),
            "{status}"
        );
        human(&stub.run(HUMAN), &[expected_status]);
    }
}

#[test]
fn unreachable_installation_is_unknown_and_the_sign_in_survives() {
    let Stub {
        machine,
        origin,
        ca,
    } = Stub::new();
    drop(origin);
    let file = machine.credential_file();
    let saved = fs::read(&file).unwrap();
    let run = |args: &[&str]| machine.run_with_env(args, &[("VIBE_CA_FILE", &ca)]);
    assert_eq!(run(JSON).ok_json(), expected(&machine, "unknown"));
    let output = run(HUMAN);
    assert!(windows_in(&output.texts(), KEY).is_empty());
    let words = human(&output, &["unknown"]);
    assert!(
        ["connect", "network", "reach"]
            .iter()
            .any(|s| words.contains(s)),
        "{words}"
    );
    assert_eq!(fs::read(file).unwrap(), saved);
}
