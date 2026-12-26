//! The HTTPS server records requests; it never echoes the credential. The
//! same SDK bundle is also submitted directly with different declarations,
//! so a check only in the SDK cannot satisfy the Version tests.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use blackbox::admin;
use blackbox::deploy::{commit_all, deploy_ok, deploy_project, project_tree, signed_in};
use blackbox::http::form_encode;
use blackbox::local::{Local, OUTSIDER, Requested, dev_json, local_project, write_dev_json};
use blackbox::logs::{go_back, logs};
use blackbox::outbound::{
    OPEN_LOOPBACK, Origin, Outbound, Reply, SOON, Seen, Setup, allow_on, assert_fetch_entry,
};
use blackbox::people::{administrator, bob, dana, installer};
use blackbox::project::checked_project;
use blackbox::scenario::{entries_for, the_one_entry};
use blackbox::sdk::{self, Built, SDK_REQUEST_TIMEOUT, TempProject, version_body_of};
use blackbox::sealed::{Dump, another_key};
use blackbox::secrets::{APP, Dummy, NAME, binding_table, create};
use blackbox::tool::signed_in_as;
use blackbox::{Request, Response, Vm, wait};
use serde_json::json;

const TARGET: &str = "/private-path-marker?audio=query-marker";

fn write_fixture(project: &TempProject) {
    project
        .write(
            "manifest.ts",
            include_str!("../fixtures/secrets/manifest.ts"),
        )
        .write("src/index.ts", include_str!("../fixtures/secrets/index.ts"));
}

fn fixture() -> &'static Built {
    static BUILT: OnceLock<Result<Built, String>> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let project = checked_project("secret-calls");
            write_fixture(&project);
            sdk::build(&project.dir)
        })
        .as_ref()
        .unwrap()
}

fn install(vm: &Vm, app: &str) {
    create(vm, app);
    let owner = vm.api_as(&installer());
    owner.share_with_everyone(app);
    owner
        .send_version_verified(app, &version_body_of(fixture()))
        .expect_status(201);
}

fn listed() -> (Outbound, Origin) {
    let o = Outbound::start();
    install(&o.vm, APP);
    let origin = o.origin();
    o.allow(&origin.host());
    (o, origin)
}

fn route(path: &str, url: &str) -> String {
    format!("{path}?target={}", form_encode(url))
}

fn request(vm: &Vm, app: &str, path: &str, url: &str) -> Request {
    vm.request(app, &route(path, url))
        .as_user(&bob())
        .timeout(SDK_REQUEST_TIMEOUT)
}

fn call(vm: &Vm, origin: &Origin) -> Response {
    request(vm, APP, "/", &origin.url(TARGET)).send()
}

fn refused(response: &Response, reason: &str) {
    assert_eq!(
        response.expect_status(403).json()["refusal"]["reason"],
        reason
    );
}

fn check_fetch(vm: &Vm, answer: &Response, host: &str, reason: Option<&str>) {
    let entries = entries_for(vm.api_as(&administrator()).operation_log_entries(), answer);
    let entry = the_one_entry(vm, answer, &entries);
    let outcome = if reason.is_some() {
        "refused"
    } else {
        "allowed"
    };
    assert_fetch_entry(
        &entry,
        outcome,
        Some(host),
        reason,
        None,
        "credentialed call",
    );
    assert_eq!(entry["user"], bob().id);
    assert_eq!(entry["application"], APP);
    assert_eq!(entry["version"], 1);
    for marker in [
        "private-path-marker",
        "query-marker",
        "transcription-marker",
        "audio-body-marker",
    ] {
        assert!(
            !entry.to_string().contains(marker),
            "Operation log contains {marker}"
        );
        assert!(
            !vm.lines().iter().any(|line| line.raw.contains(marker)),
            "program log contains {marker}"
        );
    }
}

fn bearer(seen: &Seen, key: &Dummy) {
    assert!(
        seen.header_all("authorization") == [format!("Bearer {}", key.value())],
        "expected exactly one correct Bearer header"
    );
    assert!(seen.header("x-api-key").is_none());
}

fn api_key(seen: &Seen, key: &Dummy) {
    assert!(
        seen.header_all("x-api-key") == [key.value()],
        "expected exactly one correct API key"
    );
    assert!(seen.header("authorization").is_none());
}

fn hold_for_deploy(origin: &Origin) -> impl FnOnce() {
    let released = Arc::new(AtomicBool::new(false));
    let ready = Arc::clone(&released);
    origin.script(move |seen| {
        if seen.target == "/hold" {
            wait::until("Version deployed", SOON, Duration::from_millis(10), || {
                ready.load(Ordering::Acquire).then_some(())
            });
        }
        Reply::new(200)
    });
    move || released.store(true, Ordering::Release)
}

fn omit_speech(vm: &Vm) {
    let mut undeclared = version_body_of(fixture());
    undeclared["declared_access"]["secrets"] = json!(["backup"]);
    vm.api_as(&installer())
        .send_version_verified(APP, &undeclared)
        .expect_status(201);
}

#[test]
fn a_restored_application_can_use_its_original_secret_again() {
    let (o, origin) = listed();
    let key = Dummy::fresh();
    key.set(&o.vm, APP, NAME, &origin.host(), "bearer");
    o.vm.api_as(&installer())
        .post(
            &format!("/v1/applications/{APP}/delete"),
            &json!({"confirm":APP}),
        )
        .expect_status(200);
    call(&o.vm, &origin).expect_status(404);
    assert_eq!(origin.accepted(), 0);
    o.vm.api_as(&administrator())
        .post(&format!("/v1/admin/applications/{APP}/restore"), &json!({}))
        .expect_status(200);
    let answer = call(&o.vm, &origin);
    answer.expect_status(200);
    bearer(&origin.the_request(), &key);
    check_fetch(&o.vm, &answer, &origin.host(), None);
    key.absent("restored call", &answer.text());
    key.absent_from_log(&o.vm);
}

#[test]
fn a_running_request_keeps_its_declaration_but_reads_the_rotated_binding() {
    let (o, origin) = listed();
    let first = Dummy::fresh();
    let current = Dummy::fresh();
    first.set(&o.vm, APP, NAME, &origin.host(), "bearer");
    let release = hold_for_deploy(&origin);
    let pending = request(&o.vm, APP, "/during-deploy", &origin.url(TARGET));
    let answer = std::thread::scope(|scope| {
        let sending = scope.spawn(move || pending.send());
        assert_eq!(origin.the_request().target, "/hold");
        omit_speech(&o.vm);
        current.set(&o.vm, APP, NAME, &origin.host(), "api-key");
        release();
        sending.join().unwrap()
    });
    assert_eq!(answer.status, 200);
    let log = entries_for(
        o.vm.api_as(&administrator()).operation_log_entries(),
        &answer,
    );
    assert_eq!(log.len(), 2);
    assert!(log.iter().all(|entry| entry["version"] == 1));
    refused(&call(&o.vm, &origin), "secret-unavailable");
    let calls = origin.requests();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].header("authorization").is_none() && calls[0].header("x-api-key").is_none());
    assert_eq!(calls[1].target, TARGET);
    api_key(&calls[1], &current);
    first.absent_from_log(&o.vm);
    current.absent_from_log(&o.vm);
}

#[test]
fn a_job_rechecks_the_secret_declaration_as_its_owner_on_each_attempt() {
    let (o, origin) = listed();
    let key = Dummy::fresh();
    key.set(&o.vm, APP, NAME, &origin.host(), "bearer");
    omit_speech(&o.vm);
    let release = hold_for_deploy(&origin);
    let owner = o.vm.api_as(&bob());
    let jobs = format!("/v1/applications/{APP}/jobs");
    let body = json!({"name":"transcribe","payload_json":json!(origin.url(TARGET)).to_string()});
    let job = owner.post(&jobs, &body).expect_status(201).json();
    assert_eq!(origin.the_request().target, "/hold");
    // Only the retry may use Version 3's newly declared Secret.
    o.vm.api_as(&installer())
        .send_version_verified(APP, &version_body_of(fixture()))
        .expect_status(201);
    release();
    let listed = wait::poll_until(
        SOON,
        Duration::from_millis(80),
        || owner.get(&jobs).expect_status(200).json(),
        |list| list["jobs"][0]["state"] == "succeeded",
    );
    let done = &listed["jobs"][0];
    assert_eq!(done["id"], job["id"]);
    assert_eq!(done["state"], "succeeded");
    assert_eq!(done["last_run"]["attempt"], 2);
    let calls = origin.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].target, TARGET);
    bearer(&calls[1], &key);
    let entries = o.vm.api_as(&administrator()).operation_log_entries();
    let (retry, original): (Vec<_>, Vec<_>) = entries
        .iter()
        .filter(|entry| entry["operation"] == "fetch")
        .partition(|entry| entry["request"] == done["last_run"]["request"]);
    assert_eq!(retry.len(), 1);
    assert_eq!(original.len(), 2);
    assert_eq!(original[0]["request"], original[1]["request"]);
    let host = origin.host();
    assert_eq!(retry[0]["version"], 3);
    assert_fetch_entry(retry[0], "allowed", Some(&host), None, None, "retry");
    assert!(original.iter().all(|e| e["version"] == 2));
    assert!(original.iter().any(|e| e["outcome"] == "allowed"));
    assert!(
        original
            .iter()
            .any(|e| e["outcome"] == "refused" && e["reason"] == "secret-unavailable")
    );
    for entry in original.into_iter().chain(retry) {
        assert_eq!(entry["user"], bob().id);
        assert_eq!(entry["application"], APP);
        assert_eq!(entry["host"], host);
    }
    key.absent_from_log(&o.vm);
}

#[test]
fn real_deploy_then_register_rotate_and_remove_without_redeploy() {
    let o = Outbound::start();
    let origin = o.origin();
    origin.always(Reply::new(202).chunked(&[b"trans", b"cribed"]));
    o.allow(&origin.host());
    let builder = signed_in(&o.vm);
    let project = deploy_project("secrets-deploy", APP);
    write_fixture(&project);
    commit_all(&project.dir, "Use speech by name");
    deploy_ok(&builder, &project.dir);
    let owner = o.vm.api_as(&dana());
    let version = owner.get_version(APP, 1).json();
    let declared = version["declared_access"]["secrets"].as_array().unwrap();
    assert_eq!(declared.len(), 2);
    assert!(declared.contains(&json!(NAME)) && declared.contains(&json!("backup")));
    let before = project_tree(&project.dir);
    let admin = signed_in_as(&o.vm, &administrator());
    let set = |key: &Dummy, kind: &str, ending: &str| {
        let run = admin.run_with_stdin(
            &[
                "admin",
                "secret",
                "set",
                APP,
                NAME,
                "--host",
                &origin.host(),
                "--kind",
                kind,
                "--json",
            ],
            format!("{}{ending}", key.value()).as_bytes(),
        );
        key.absent("set output", &run.stdout);
        key.absent("set error", &run.stderr);
        run.expect_code(0);
    };
    owner.share_with_everyone(APP);
    refused(&call(&o.vm, &origin), "secret-unavailable");
    assert_eq!(origin.accepted(), 0);
    let first = Dummy::fresh();
    set(&first, "bearer", "\r\n");
    let upload = request(&o.vm, APP, "/upload", &origin.url(TARGET))
        .method("POST")
        .body("audio-body-marker")
        .send();
    first.absent("SDK handle and response", &upload.text());
    let body = upload.expect_status(200).json();
    assert_eq!(body["status"], 202);
    assert_eq!(body["text"], "transcribed");
    let sent = origin.the_request();
    bearer(&sent, &first);
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.target, TARGET);
    assert_eq!(sent.text(), "audio-body-marker");
    assert_eq!(sent.header("x-purpose"), Some("transcription-marker"));
    check_fetch(&o.vm, &upload, &origin.host(), None);

    let next = Dummy::fresh();
    set(&next, "api-key", "\n");
    let rotated = call(&o.vm, &origin);
    next.absent("SDK handle and response", &rotated.text());
    rotated.expect_status(200);
    api_key(&origin.requests()[1], &next);
    admin
        .run(&["admin", "secret", "remove", APP, NAME])
        .expect_code(0);
    let removed = call(&o.vm, &origin);
    refused(&removed, "secret-unavailable");
    check_fetch(&o.vm, &removed, &origin.host(), Some("secret-unavailable"));
    assert_eq!(origin.requests().len(), 2);
    assert_eq!(owner.versions(APP).len(), 1);
    assert!(
        project_tree(&project.dir) == before,
        "the local project changed"
    );
    let application_logs = logs(&owner, APP, "");
    application_logs.expect_status(200);
    let dump = Dump::of(o.vm.platform());
    for marker in [&first, &next] {
        marker.absent_from_log(&o.vm);
        marker.absent("Application logs", &application_logs.text());
        marker.absent("Versions", &owner.list_versions(APP).text());
        assert!(
            dump.where_found(&marker.markers()).is_empty(),
            "credential in platform database"
        );
        assert!(builder.files_holding(marker.value()).is_empty());
        assert!(admin.files_holding(marker.value()).is_empty());
    }
}

#[test]
fn the_same_bundle_cannot_borrow_another_applications_name_or_a_previous_declaration() {
    let (o, origin) = listed();
    let vm = &o.vm;
    let first = Dummy::fresh();
    first.set(vm, APP, NAME, &origin.host(), "bearer");
    install(vm, "other");
    let url = origin.url(TARGET);
    refused(
        &request(vm, "other", "/", &url).send(),
        "secret-unavailable",
    );
    refused(
        &request(vm, APP, "/backup", &url).send(),
        "secret-unavailable",
    );
    assert_eq!(origin.accepted(), 0);
    let other = Dummy::fresh();
    other.set(vm, "other", NAME, &origin.host(), "api-key");
    request(vm, "other", "/", &url).send().expect_status(200);
    call(vm, &origin).expect_status(200);
    api_key(&origin.requests()[0], &other);
    bearer(&origin.requests()[1], &first);

    let owner = vm.api_as(&installer());
    omit_speech(vm);
    refused(&call(vm, &origin), "secret-unavailable");
    owner
        .send_bundle_verified(APP, &fixture().bundle)
        .expect_status(201);
    let current = Dummy::fresh();
    current.set(vm, APP, NAME, &origin.host(), "bearer");
    refused(&call(vm, &origin), "secret-unavailable");
    assert_eq!(origin.requests().len(), 2);
    go_back(&owner, APP, &json!({"from":3,"to":1})).expect_status(200);
    call(vm, &origin).expect_status(200);
    bearer(&origin.requests()[2], &current);
}

#[test]
fn an_exact_https_host_and_port_even_if_the_other_destinations_are_also_listed() {
    let (o, origin) = listed();
    let other = o.origin();
    let alias = format!("127.0.0.1:{}", origin.port());
    o.allow(&alias);
    o.allow(&other.host());
    Dummy::fresh().set(&o.vm, APP, NAME, &origin.host(), "bearer");
    for url in [other.url(TARGET), format!("https://{alias}{TARGET}")] {
        refused(&request(&o.vm, APP, "/", &url).send(), "secret-unavailable");
    }
    let insecure = format!("http://{}{TARGET}", origin.host());
    request(&o.vm, APP, "/", &insecure)
        .send()
        .expect_status(403);
    assert_eq!(origin.accepted(), 0);
    assert_eq!(other.accepted(), 0);
}

#[test]
fn registration_opens_neither_the_outbound_list_nor_private_addresses() {
    let o = Outbound::start_closed();
    install(&o.vm, APP);
    let origin = o.origin();
    Dummy::fresh().set(&o.vm, APP, NAME, &origin.host(), "bearer");
    refused(&call(&o.vm, &origin), "host-not-listed");
    o.allow(&origin.host());
    refused(&call(&o.vm, &origin), "address-not-allowed");
    assert_eq!(origin.accepted(), 0);
}

#[test]
fn conflicts_are_refused_and_ordinary_fetch_forwarding_incoming_headers_never_opts_in() {
    let (o, origin) = listed();
    let key = Dummy::fresh();
    for (kind, header) in [("bearer", "aUThOrization"), ("api-key", "X-API-KEY")] {
        key.set(&o.vm, APP, NAME, &origin.host(), kind);
        let conflict = format!(
            "{}&header={header}",
            route("/conflict", &origin.url(TARGET))
        );
        let response = o.vm.request(APP, &conflict).as_user(&bob()).send();
        assert!(response.status >= 400, "a conflicting header did not fail");
    }
    assert_eq!(origin.accepted(), 0);
    request(&o.vm, APP, "/forward", &origin.url(TARGET))
        .header("x-vm-secret", NAME)
        .header("x-forwarded-marker", "from-user")
        .send()
        .expect_status(200);
    let sent = origin.the_request();
    assert_eq!(sent.header("x-forwarded-marker"), Some("from-user"));
    assert!(sent.header("authorization").is_none() && sent.header("x-api-key").is_none());
    for (_, value) in sent.headers {
        key.absent("ordinary fetch", &value);
    }
}

#[test]
fn ordinary_fetch_never_inherits_authentication_between_calls_in_one_request() {
    let (o, origin) = listed();
    let host = origin.host();
    let speech = Dummy::fresh();
    let backup = Dummy::fresh();
    speech.set(&o.vm, APP, NAME, &host, "bearer");
    backup.set(&o.vm, APP, "backup", &host, "api-key");
    let url = format!("https://{}{TARGET}", host.to_ascii_uppercase());
    let alternating = request(&o.vm, APP, "/alternate", &url);
    let verify = |answer: &Response| {
        assert_eq!(answer.status, 200);
        speech.absent("Application response", &answer.text());
        backup.absent("Application response", &answer.text());
    };
    let warmup = alternating.send();
    verify(&warmup);
    let entries = entries_for(
        o.vm.api_as(&administrator()).operation_log_entries(),
        &warmup,
    );
    assert_eq!(entries.len(), 4);
    for entry in entries {
        speech.absent("Operation log", &entry.to_string());
        backup.absent("Operation log", &entry.to_string());
        assert_fetch_entry(
            &entry,
            "allowed",
            Some(&host),
            None,
            None,
            "alternating calls",
        );
    }

    // Time only the round trips. All 22 requests use the same destination.
    let mut samples = [Duration::ZERO; 21];
    for sample in &mut samples {
        let start = Instant::now();
        let answer = alternating.send();
        *sample = start.elapsed();
        verify(&answer);
    }
    let calls = origin.requests();
    assert_eq!(calls.len(), (samples.len() + 1) * 4);
    for [first, after_speech, second, after_backup] in calls.as_chunks::<4>().0 {
        bearer(first, &speech);
        api_key(second, &backup);
        for ordinary in [after_speech, after_backup] {
            assert!(ordinary.header("authorization").is_none());
            assert!(ordinary.header("x-api-key").is_none());
            for (_, value) in &ordinary.headers {
                speech.absent("ordinary fetch", value);
                backup.absent("ordinary fetch", value);
            }
        }
    }
    speech.absent_from_log(&o.vm);
    backup.absent_from_log(&o.vm);
    samples.sort_unstable();
    eprintln!(
        "Secrets two credentialed and two ordinary fetches warm n=21 median={:?} p95={:?}",
        samples[10], samples[19]
    );
}

#[test]
fn redirects_stop_at_the_first_response_even_with_follow_and_even_on_the_same_host() {
    let (o, origin) = listed();
    let other = o.origin();
    o.allow(&other.host());
    let key = Dummy::fresh();
    key.set(&o.vm, APP, NAME, &origin.host(), "bearer");
    for (route, status, location) in [
        ("/", 302, other.url("/second")),
        ("/follow", 307, "/relative".into()),
    ] {
        origin.always(Reply::redirect(status, &location));
        let answer = request(&o.vm, APP, route, &origin.url(TARGET)).send();
        let body = answer.expect_status(200).json();
        assert_eq!(body["status"], status);
        assert_eq!(body["redirected"], false);
        assert_eq!(body["location"], location);
        check_fetch(&o.vm, &answer, &origin.host(), None);
    }
    assert_eq!(other.accepted(), 0);
    assert_eq!(origin.requests().len(), 2);
    for seen in origin.requests() {
        bearer(&seen, &key);
    }
}

#[test]
fn disabling_stops_delivery_and_ordinary_outbound_revocation_still_applies() {
    let (o, origin) = listed();
    Dummy::fresh().set(&o.vm, APP, NAME, &origin.host(), "bearer");
    admin::disable_ok(&o.vm, APP);
    call(&o.vm, &origin).expect_status(503);
    assert_eq!(origin.accepted(), 0);
    admin::enable_ok(&o.vm, APP);
    call(&o.vm, &origin).expect_status(200);
    o.disallow(&origin.host());
    refused(&call(&o.vm, &origin), "host-not-listed");
    assert_eq!(origin.requests().len(), 1);
}

#[test]
fn a_signed_in_builders_local_run_cannot_use_the_installed_binding() {
    let (o, origin) = listed();
    let key = Dummy::fresh();
    key.set(&o.vm, APP, NAME, &origin.host(), "bearer");
    let local = Local::new();
    local.machine.sign_in(&o.vm, &installer());
    let project = local_project(&local.machine, APP, &[]);
    write_fixture(&project);
    let mut dev = dev_json(&project.dir);
    dev["outbound"] = json!({"hosts":[origin.host()],"private":["127.0.0.1/32","::1/128"]});
    write_dev_json(&project.dir, &dev);
    let run = local.request_with_env(
        &project.dir,
        &route("/", &origin.url(TARGET)),
        OUTSIDER,
        &[],
        &[("VIBE_CA_FILE", o.ca_file.to_str().unwrap())],
    );
    key.absent("local output", &run.stdout);
    key.absent("local error", &run.stderr);
    let answer = Requested::of(&run);
    assert_eq!(answer.status(), 403);
    assert_eq!(answer.json()["refusal"]["reason"], "secret-unavailable");
    assert_eq!(origin.accepted(), 0);
}

#[test]
fn a_missing_or_different_key_cannot_deliver_and_does_not_destroy_the_binding() {
    let setup = Setup::new(&OPEN_LOOPBACK);
    let origin = Origin::start(setup.cert().wire());
    let vm = Vm::start(&setup.options);
    install(&vm, APP);
    allow_on(&vm, &origin.host());
    let key = Dummy::fresh();
    key.set(&vm, APP, NAME, &origin.host(), "bearer");
    let options = setup.options.platform(vm.platform());
    drop(vm);
    for wrong in [
        options.clone().without_secret_key(),
        options
            .clone()
            .env("VIBE_SECRET_KEY", another_key().expose()),
    ] {
        let vm = Vm::start(&wrong);
        refused(&call(&vm, &origin), "secret-unavailable");
        key.absent_from_log(&vm);
    }
    assert_eq!(origin.accepted(), 0);
    let vm = Vm::start(&options);
    call(&vm, &origin).expect_status(200);
    bearer(&origin.the_request(), &key);
}

#[test]
fn moving_the_sealed_value_to_any_other_binding_fails_closed_for_that_binding_only() {
    let setup = Setup::new(&OPEN_LOOPBACK);
    let origin = Origin::start(setup.cert().wire());
    let other = Origin::start(setup.cert().wire());
    let vm = Vm::start(&setup.options);
    install(&vm, APP);
    install(&vm, "other");
    allow_on(&vm, &origin.host());
    allow_on(&vm, &other.host());
    let broken = Dummy::fresh();
    let good = Dummy::fresh();
    broken.set(&vm, APP, NAME, &origin.host(), "bearer");
    good.set(&vm, "other", "backup", &origin.host(), "api-key");
    let options = setup.options.platform(vm.platform());
    let sql = admin::platform_sql(&vm);
    let table = binding_table(&sql);
    drop(vm);

    // Leave the sealed bytes alone. Change exactly one authenticated field
    // at a time, then start afresh so we observe what was actually stored.
    let change = |set: &str| {
        // The unaffected row always has both name 'backup' and kind 'api-key'.
        let rows = sql.batch(&format!(
            "UPDATE {table} SET {set} WHERE name='speech' OR kind='bearer' RETURNING 1"
        ));
        assert_eq!(rows.len(), 1);
    };
    let replace_host = |o: &Origin| format!("host='{}'", o.host());
    let move_to =
        |app: &str| format!("application_id=(SELECT id FROM applications WHERE name='{app}')");
    for (alter, restore, app, route, server) in [
        (
            "name='Speech'".to_owned(),
            "name='speech'".to_owned(),
            APP,
            "/",
            &origin,
        ),
        (
            "name='backup'".to_owned(),
            "name='speech'".to_owned(),
            APP,
            "/backup",
            &origin,
        ),
        (move_to("other"), move_to(APP), "other", "/", &origin),
        (
            replace_host(&other),
            replace_host(&origin),
            APP,
            "/",
            &other,
        ),
        (
            "kind='api-key'".to_owned(),
            "kind='bearer'".to_owned(),
            APP,
            "/",
            &origin,
        ),
    ] {
        change(&alter);
        let vm = Vm::start(&options);
        let before = server.accepted();
        if alter == "name='Speech'" {
            let bad = request(&vm, app, "/malformed", &server.url(TARGET)).send();
            bad.expect_status(400);
            assert!(vm.records_of(&bad).all.iter().any(|r| {
                r["event"] == "host-call"
                    && r["operation"] == "fetch"
                    && r["outcome"] == "refused"
                    && r["reason"] == "malformed"
            }));
        }
        refused(
            &request(&vm, app, route, &server.url(TARGET)).send(),
            "secret-unavailable",
        );
        assert_eq!(
            server.accepted(),
            before,
            "a call left with a moved binding"
        );
        request(&vm, "other", "/backup", &origin.url(TARGET))
            .send()
            .expect_status(200);
        api_key(origin.requests().last().unwrap(), &good);
        broken.absent_from_log(&vm);
        drop(vm);
        change(&restore);
    }
    let vm = Vm::start(&options);
    call(&vm, &origin).expect_status(200);
    bearer(origin.requests().last().unwrap(), &broken);
}
