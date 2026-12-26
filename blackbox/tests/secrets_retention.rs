//! A declaration and an allowed host do not carry an old binding across reuse.

use blackbox::admin::{expire_board, platform_sql};
use blackbox::http::form_encode;
use blackbox::logs::wait_for_entry;
use blackbox::outbound::{Outbound, Reply};
use blackbox::people::{administrator, alice, bob};
use blackbox::project::checked_project;
use blackbox::sdk::{self, SDK_REQUEST_TIMEOUT, version_body_of};
use blackbox::sealed::Dump;
use blackbox::secrets::{Dummy, NAME};

#[test]
fn the_same_secret_and_host_require_a_fresh_binding_after_name_reuse() {
    let project = checked_project("retained-secret");
    project
        .write(
            "manifest.ts",
            &include_str!("../fixtures/secrets/manifest.ts").replace("transcriber", "board"),
        )
        .write("src/index.ts", include_str!("../fixtures/secrets/index.ts"));
    let version = version_body_of(&sdk::build(&project.dir).unwrap());
    let outbound = Outbound::start();
    let vm = &outbound.vm;
    let sql = platform_sql(vm);
    let owner = vm.api_as(&alice());
    let deploy = || {
        owner.create_application("board").expect_status(201);
        owner.share_with_everyone("board");
        owner
            .send_version_verified("board", &version)
            .expect_status(201);
    };
    let origin = outbound.origin();
    origin.always(Reply::new(200));
    outbound.allow(&origin.host());
    let path = format!("/?target={}", form_encode(&origin.url("/speech")));
    let original = Dummy::fresh();
    let replacement = Dummy::fresh();
    assert!(original.value() != replacement.value());
    let call = || {
        let answer = vm
            .request("board", &path)
            .as_user(&bob())
            .timeout(SDK_REQUEST_TIMEOUT)
            .send();
        let entry = wait_for_entry(&owner, "board", &answer.request_id()).0;
        for key in [&original, &replacement] {
            key.absent("SDK handle and response", &answer.text());
            key.absent("Application Logs", &entry.to_string());
        }
        answer
    };
    let bind_and_call = |key: &Dummy, count: usize| {
        key.set(vm, "board", NAME, &origin.host(), "bearer");
        assert_eq!(call().expect_status(200).json()["status"], 200);
        let sent = origin.requests();
        assert_eq!(sent.len(), count);
        let last = sent.last().unwrap();
        assert_eq!(last.target, "/speech");
        assert!(last.header_all("authorization") == [format!("Bearer {}", key.value())]);
        assert!(last.header("x-api-key").is_none());
    };

    deploy();
    let old_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    let retired = format!(":{old_id}:board");
    bind_and_call(&original, 1);
    expire_board(vm, &sql);
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM applications WHERE id={old_id} OR name={}",
            blackbox::admin::literal(&retired)
        ))
        .as_deref(),
        Some("0"),
        "the expired Application row or a quarantined copy remains"
    );
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM application_secrets WHERE application_id={old_id}"
        ))
        .as_deref(),
        Some("0"),
        "the expired Application's Secrets remain"
    );
    deploy();
    let before = origin.accepted();
    assert_eq!(
        call().expect_status(403).json()["refusal"]["reason"],
        "secret-unavailable"
    );
    assert_eq!(origin.accepted(), before);
    assert_eq!(origin.requests().len(), 1);
    bind_and_call(&replacement, 2);

    let operations = vm.api_as(&administrator()).operation_log_entries();
    let dump = Dump::of(vm.platform());
    for key in [&original, &replacement] {
        key.absent_from_log(vm);
        key.absent(
            "Operation log",
            &serde_json::to_string(&operations).unwrap(),
        );
        assert!(dump.where_found(&key.markers()).is_empty());
    }
}
