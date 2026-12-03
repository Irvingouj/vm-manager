//! A connection says where a person's Groups come from (CONTRACT.md,
//! "Asking the directory for a person's Groups: A connection says where a
//! person's Groups come from"): `PUT /v1/oidc` takes `directory` (absent,
//! `entra` with its `ask`, `google` with the service account's key and an
//! optional `subject`), refuses what it does not take (`malformed`,
//! `invalid-endpoint`), answers `directory` without the key, and the key is
//! never answered, logged or shown on the installation's page; a connection
//! put again without `directory` has none; `vibe admin connect-oidc` takes
//! `--directory` and its options, reads the key's file itself (a missing or
//! oversized file is exit code `1`, nothing sent), and adds `User.Read` for
//! `entra`.
//!
//! Red now: `PUT /v1/oidc` takes no `directory`, and the tool has no
//! `--directory`.

use blackbox::admin_pages::INSTALLATION;
use blackbox::connection::{
    Connection, Directory, connect_with_setup, hide, put_oidc, setup_credential, shown,
};
use blackbox::dashboard::{oidc_page, oidc_sign_in};
use blackbox::directory::{Google, GoogleKey, Graph, ada_by_id, connection_with};
use blackbox::oidc::Provider;
use blackbox::sessions::{ADA, Installation, oidc_options};
use blackbox::tool::{Machine, bearer};
use serde_json::{Value, json};

/// The program beside a provider with Ada, OIDC not connected.
fn unconnected() -> Installation {
    Installation::unconnected(Provider::start(&[ada_by_id()]), &oidc_options())
}

/// `PUT /v1/oidc` with the setup credential and this connection's body
/// with `directory` set to `directory` as it is (any JSON).
fn put_with(at: &Installation, directory: &Value) -> blackbox::Response {
    let setup = setup_credential(at.vm.platform());
    let mut body = connection_with(&at.provider, None).body();
    body["directory"] = directory.clone();
    put_oidc(&at.vm, Some(setup.expose()), &body)
}

/// Fails if any of `secrets` (a key's lines) or `private_key` is in `text`.
fn assert_no_key(text: &str, secrets: &[String], what: &str) {
    assert!(
        !text.contains("private_key\""),
        "{what}: holds `private_key`"
    );
    assert!(!text.contains("BEGIN PRIVATE KEY"), "{what}: holds a PEM");
    for line in secrets {
        assert!(!text.contains(line.as_str()), "{what}: holds the key");
    }
}

#[test]
fn an_entra_connection_is_answered_with_its_ask_when_elsewhere_by_default() {
    // Red now: `directory` is not taken.
    let at = unconnected();
    let graph = Graph::start(&at.provider.access_tokens());
    for (ask, shown_ask) in [
        (None, "when-elsewhere"),
        (Some("when-elsewhere"), "when-elsewhere"),
        (Some("always"), "always"),
    ] {
        let answer = put_with(&at, &Directory::entra(ask, &graph.endpoint()).json());
        assert_eq!(answer.status, 200, "{ask:?}: {}", shown(&answer, &[]));
        let directory = &answer.json()["directory"];
        assert_eq!(directory["kind"], "entra", "{ask:?}: {directory}");
        assert_eq!(directory["ask"], shown_ask, "{ask:?}: {directory}");
    }
    let admin = at.tool_credential_for(ADA);
    let got = bearer(&at.vm, "/v1/oidc", &admin).send();
    assert_eq!(got.status, 200, "{}", shown(&got, &[]));
    assert_eq!(got.json()["directory"]["ask"], "always");
    assert_eq!(got.json()["directory"]["kind"], "entra");
}

#[test]
fn a_google_connection_is_answered_with_the_key_s_address_and_id_and_never_the_key() {
    // Red now: `directory` is not taken.
    let at = unconnected();
    let key = GoogleKey::main();
    let google = Google::start(&key);
    let secrets = key.secret_lines();
    for subject in [None, Some("admin@example.test")] {
        let directory = Directory::google(
            key.file_json(&google.token_uri()),
            None,
            subject,
            &google.endpoint(),
        );
        let answer = put_with(&at, &directory.json());
        assert_eq!(answer.status, 200, "{subject:?}: {}", shown(&answer, &[]));
        assert_no_key(&answer.text(), &secrets, "PUT's answer");
        let shown_directory = &answer.json()["directory"];
        assert_eq!(shown_directory["kind"], "google");
        assert_eq!(shown_directory["client_email"], key.client_email());
        assert_eq!(shown_directory["key_id"], key.key_id());
        assert_eq!(
            shown_directory
                .get("subject")
                .cloned()
                .unwrap_or(Value::Null),
            subject.map_or(Value::Null, |s| json!(s)),
            "{shown_directory}"
        );
        assert!(shown_directory.get("key").is_none(), "{shown_directory}");
    }
    let admin = at.tool_credential_for(ADA);
    let got = bearer(&at.vm, "/v1/oidc", &admin).send();
    assert_eq!(got.status, 200, "{}", shown(&got, &[]));
    assert_no_key(&got.text(), &secrets, "GET /v1/oidc");
    assert_eq!(got.json()["directory"]["key_id"], key.key_id());
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let page = oidc_page(&at, &mut browser, INSTALLATION, 200, "the installation");
    let text = page.response.text();
    assert_no_key(&text, &secrets, "the installation's page");
    assert!(
        text.contains(key.client_email()) && text.contains(key.key_id()),
        "the installation's page shows the key's address and id"
    );
    let log: String = at
        .vm
        .records()
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert_no_key(&log, &secrets, "the log");
}

#[test]
fn a_connection_put_again_without_directory_has_none() {
    // Red now: `directory` is not taken.
    let at = unconnected();
    let graph = Graph::start(&at.provider.access_tokens());
    let answer = put_with(&at, &Directory::entra(None, &graph.endpoint()).json());
    assert_eq!(answer.status, 200, "{}", shown(&answer, &[]));
    let setup = setup_credential(at.vm.platform());
    let again = put_oidc(
        &at.vm,
        Some(setup.expose()),
        &connection_with(&at.provider, None).body(),
    );
    assert_eq!(again.status, 200, "{}", shown(&again, &[]));
    assert_eq!(again.json()["directory"], Value::Null, "{}", again.text());
    let admin = at.tool_credential_for(ADA);
    let got = bearer(&at.vm, "/v1/oidc", &admin).send().json();
    assert_eq!(got["directory"], Value::Null, "{got}");
}

/// A key file's JSON with `change` made to it.
fn key_with(token_uri: &str, change: impl FnOnce(&mut Value)) -> Value {
    let mut key = GoogleKey::main().file_json(token_uri);
    change(&mut key);
    key
}

#[test]
fn what_the_directory_does_not_take_is_malformed_and_changes_nothing() {
    // Red now: `directory` is not taken.
    let at = unconnected();
    let google = Google::start(&GoogleKey::main());
    let uri = google.token_uri();
    let root = google.endpoint();
    let google_with = |key: Value| json!({ "kind": "google", "key": key, "endpoint": root });
    let cases: Vec<(&str, Value)> = vec![
        ("another kind", json!({ "kind": "okta" })),
        (
            "another ask",
            json!({ "kind": "entra", "ask": "sometimes" }),
        ),
        (
            "a member entra does not have",
            json!({ "kind": "entra", "subject": "admin@example.test" }),
        ),
        (
            "a member google does not have",
            json!({ "kind": "google", "ask": "always", "key": GoogleKey::main().file_json(&uri) }),
        ),
        ("google without a key", json!({ "kind": "google" })),
        (
            "a key of another type",
            google_with(key_with(&uri, |k| k["type"] = json!("authorized_user"))),
        ),
        (
            "a key without client_email",
            google_with(key_with(&uri, |k| {
                k.as_object_mut().unwrap().remove("client_email");
            })),
        ),
        (
            "a key without token_uri",
            google_with(key_with(&uri, |k| {
                k.as_object_mut().unwrap().remove("token_uri");
            })),
        ),
        (
            "a private_key that is no PEM",
            google_with(key_with(&uri, |k| k["private_key"] = json!("not a key"))),
        ),
        (
            "a private_key that is no RSA key",
            google_with(key_with(&uri, |k| {
                k["private_key"] = json!(
                    "-----BEGIN PRIVATE KEY-----\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgAAAAAAAAAAAAAAAA\n-----END PRIVATE KEY-----\n"
                );
            })),
        ),
        (
            "a subject that is no address",
            json!({ "kind": "google", "key": GoogleKey::main().file_json(&uri), "subject": "not an address", "endpoint": root }),
        ),
        (
            "a key over 16 KiB",
            google_with(key_with(&uri, |k| {
                k["padding"] = json!("x".repeat(17 * 1024))
            })),
        ),
    ];
    for (what, directory) in cases {
        let answer = put_with(&at, &directory);
        assert_eq!(answer.status, 400, "{what}: {}", shown(&answer, &[]));
        assert_eq!(
            answer.json()["error"]["reason"],
            "malformed",
            "{what}: {}",
            shown(&answer, &[])
        );
    }
    assert!(
        google.asked().is_empty(),
        "nothing refused asked the directory"
    );
}

#[test]
fn an_endpoint_or_token_uri_that_is_not_https_nor_loopback_http_is_invalid_endpoint() {
    // Red now: `directory` is not taken.
    let at = unconnected();
    let google = Google::start(&GoogleKey::main());
    let cases = [
        json!({ "kind": "entra", "endpoint": "http://graph.example.test" }),
        json!({ "kind": "entra", "endpoint": "ftp://127.0.0.1:1" }),
        json!({ "kind": "google", "key": GoogleKey::main().file_json(&google.token_uri()), "endpoint": "http://directory.example.test" }),
        json!({ "kind": "google", "key": GoogleKey::main().file_json("http://oauth.example.test/token"), "endpoint": google.endpoint() }),
    ];
    for directory in cases {
        let answer = put_with(&at, &directory);
        assert_eq!(answer.status, 400, "{directory}: {}", shown(&answer, &[]));
        assert_eq!(
            answer.json()["error"]["reason"],
            "invalid-endpoint",
            "{directory}: {}",
            shown(&answer, &[])
        );
    }
}

/// Runs `vibe admin connect-oidc --json` with the setup credential and
/// this connection.
fn connect(at: &Installation, machine: &Machine, connection: &Connection) -> blackbox::tool::Run {
    let setup = setup_credential(at.vm.platform());
    hide(
        &connect_with_setup(machine, &at.vm, &setup, connection, true),
        &[setup.expose(), connection.secret().expose()],
    )
}

#[test]
fn the_tool_connects_entra_and_adds_user_read_to_the_scopes() {
    // Red now: the tool has no `--directory`.
    let at = unconnected();
    let graph = Graph::start(&at.provider.access_tokens());
    let machine = Machine::new();
    let connection = connection_with(
        &at.provider,
        Some(Directory::entra(Some("always"), &graph.endpoint())),
    );
    let printed = connect(&at, &machine, &connection).ok_json();
    assert_eq!(printed["directory"]["kind"], "entra", "{printed}");
    assert_eq!(printed["directory"]["ask"], "always", "{printed}");
    let scopes: Vec<&str> = printed["scopes"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    assert!(scopes.contains(&"User.Read"), "{printed}");
    // With `--scopes` that have it, once.
    let connection = connection_with(
        &at.provider,
        Some(Directory::entra(None, &graph.endpoint())),
    )
    .scopes("openid email User.Read");
    let printed = connect(&at, &machine, &connection).ok_json();
    let read = printed["scopes"]
        .as_array()
        .map(|a| a.iter().filter(|s| *s == "User.Read").count());
    assert_eq!(read, Some(1), "{printed}");
}

#[test]
fn the_tool_reads_the_google_key_file_itself_and_prints_no_key() {
    // Red now: the tool has no `--directory`.
    let at = unconnected();
    let key = GoogleKey::main();
    let google = Google::start(&key);
    let machine = Machine::new();
    let path = key.write_into(machine.root(), &google.token_uri());
    let connection = connection_with(
        &at.provider,
        Some(Directory::google(
            key.file_json(&google.token_uri()),
            Some(&path),
            Some("admin@example.test"),
            &google.endpoint(),
        )),
    );
    let run = connect(&at, &machine, &connection);
    let printed = run.ok_json();
    assert_no_key(&run.stdout, &key.secret_lines(), "what the tool printed");
    assert_no_key(
        &run.stderr,
        &key.secret_lines(),
        "the tool's standard error",
    );
    assert_eq!(printed["directory"]["kind"], "google", "{printed}");
    assert_eq!(printed["directory"]["key_id"], key.key_id(), "{printed}");
    assert_eq!(printed["directory"]["subject"], "admin@example.test");
    // In words too.
    let words = hide(
        &connect_with_setup(
            &machine,
            &at.vm,
            &setup_credential(at.vm.platform()),
            &connection,
            false,
        ),
        &[connection.secret().expose()],
    );
    words.ok_text();
    assert_no_key(&words.stdout, &key.secret_lines(), "the tool's words");
}

#[test]
fn a_key_file_missing_or_over_16_kib_is_exit_code_1_and_nothing_is_sent() {
    // Red now: the tool has no `--directory`.
    let at = unconnected();
    let key = GoogleKey::main();
    let google = Google::start(&key);
    let machine = Machine::new();
    let big = machine.root().join("big-key.json");
    let mut oversized = key.file_json(&google.token_uri());
    oversized["padding"] = json!("x".repeat(17 * 1024));
    std::fs::write(&big, oversized.to_string()).unwrap();
    let missing = machine.root().join("no-such-key.json");
    let requests = |at: &Installation| -> Vec<Value> {
        at.vm
            .records()
            .into_iter()
            .filter(|r| r["event"] == "request")
            .collect()
    };
    let before = requests(&at).len();
    for path in [&missing, &big] {
        let connection = connection_with(
            &at.provider,
            Some(Directory::google(
                key.file_json(&google.token_uri()),
                Some(path),
                None,
                &google.endpoint(),
            )),
        );
        let run = connect(&at, &machine, &connection);
        assert_eq!(run.code, Some(1), "{}: {}", path.display(), run.describe());
        assert_no_key(&run.stdout, &key.secret_lines(), "what the tool printed");
    }
    let sent: Vec<Value> = requests(&at).into_iter().skip(before).collect();
    assert!(sent.is_empty(), "nothing was sent, to any path: {sent:?}");
    assert!(google.asked().is_empty(), "the directory saw nothing");
    let at_provider: Vec<_> = at.provider.requests().into_iter().map(|r| r.path).collect();
    assert!(
        at_provider.is_empty(),
        "the provider saw nothing: {at_provider:?}"
    );
}
