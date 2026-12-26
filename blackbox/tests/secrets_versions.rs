//! The server validates declarations independently of the Manifest tooling.

use blackbox::admin;
use blackbox::api::{marked_bundle, version_body, version_body_declaring};
use blackbox::fixture_bundle;
use blackbox::people::{bob, installer};
use blackbox::scenario::{Scenario, sql_on};
use blackbox::sdk::{TempProject, Tooled};
use blackbox::secrets::{APP, Dummy, NAME, create};
use serde_json::{Value, json};

fn names(count: usize) -> Value {
    json!(
        (0..count)
            .map(|i| format!("key_{i:02}"))
            .collect::<Vec<_>>()
    )
}

fn invalid_lists() -> Vec<Value> {
    vec![
        json!([NAME, NAME]),
        json!([1]),
        json!(NAME),
        json!({"speech":"bearer"}),
        Value::Null,
        names(33),
    ]
}

fn manifest(project: &TempProject, list: &str) -> Tooled {
    project
        .write(
            "manifest.ts",
            &include_str!("../fixtures/secrets/manifest.ts")
                .replace(r#"["speech", "backup"]"#, list),
        )
        .manifest()
}

#[test]
fn the_sdk_and_the_server_apply_the_same_resource_name_rules_to_secrets() {
    let project = TempProject::new("secret-syntax");
    let vm = admin::start();
    create(&vm, APP);
    let owner = vm.api_as(&installer());
    let mut body = owner.verified_version_body(APP, &version_body(&marked_bundle("syntax")));
    let valid = json!(["a", "z0_9", "api", "x".repeat(63)]);
    let run = manifest(&project, &valid.to_string());
    assert_eq!(run.code, Some(0), "{}", run.describe());
    assert_eq!(run.json().unwrap()["declared_access"]["secrets"], valid);
    body["declared_access"]["secrets"] = valid;
    owner.send_version_raw(APP, &body).expect_status(201);

    // Submit the very same rejected names directly: the server cannot rely
    // on the SDK having checked them. Include a trailing line end to catch
    // a pattern that accepts a prefix instead of the whole name.
    for name in [
        "",
        "1bad",
        "_bad",
        "Bad",
        "aB",
        "bad-name",
        "a.b",
        "a/b",
        "a b",
        "a\n",
        "café",
        &"x".repeat(64),
    ] {
        let names = json!([name]);
        let run = manifest(&project, &names.to_string());
        assert_eq!(run.code, Some(2), "SDK: {name:?}: {}", run.describe());
        assert_eq!(run.json().unwrap()["error"]["reason"], "manifest-invalid");
        body["declared_access"]["secrets"] = names;
        let answer = owner.send_version_raw(APP, &body);
        assert_eq!(
            answer.status,
            400,
            "server: {name:?}: {}",
            answer.describe()
        );
    }
}

#[test]
fn the_manifest_accepts_a_literal_list_only_and_preserves_declared_names() {
    let project = TempProject::new("secret-names");
    let valid = names(32);
    let answer = manifest(&project, &valid.to_string());
    assert_eq!(answer.code, Some(0), "{}", answer.describe());
    assert_eq!(answer.json().unwrap()["declared_access"]["secrets"], valid);
    for invalid in invalid_lists() {
        let answer = manifest(&project, &invalid.to_string());
        assert!(
            answer.code.is_some_and(|code| code != 0),
            "accepted {invalid}"
        );
    }
    let computed = manifest(&project, r#"["spe" + "ech"]"#);
    assert!(
        computed.code.is_some_and(|code| code != 0),
        "computed Secret name accepted"
    );
}

#[test]
fn a_direct_version_submission_cannot_bypass_name_uniqueness_or_capacity() {
    let vm = admin::start();
    create(&vm, APP);
    let owner = vm.api_as(&installer());
    let mut body = owner.verified_version_body(APP, &version_body(&marked_bundle("declarations")));
    for invalid in invalid_lists() {
        body["declared_access"]["secrets"] = invalid;
        owner.send_version_raw(APP, &body).expect_status(400);
    }
    body["declared_access"]["secrets"] = names(32);
    owner.send_version_raw(APP, &body).expect_status(201);
    assert_eq!(
        owner.get_version(APP, 1).json()["declared_access"],
        body["declared_access"]
    );
}

#[test]
fn versions_preserve_omitted_and_empty_job_and_secret_lists_across_restart() {
    let vm = admin::start();
    create(&vm, APP);
    let declarations = [
        json!({"resources": {}}),
        json!({"resources": {}, "jobs": []}),
        json!({"resources": {}, "secrets": []}),
        json!({"resources": {}, "jobs": [], "secrets": []}),
    ];
    let owner = vm.api_as(&installer());
    for (version, declaration) in (1..).zip(&declarations) {
        let mut body = version_body(&marked_bundle(&format!("version-{version}")));
        body["declared_access"] = declaration.clone();
        owner.send_version_verified(APP, &body).expect_status(201);
    }
    let check = |vm: &blackbox::Vm| {
        let owner = vm.api_as(&installer());
        for (version, declaration) in (1..).zip(&declarations) {
            let answer = owner.get_version(APP, version);
            assert_eq!(
                &answer.expect_status(200).json()["declared_access"],
                declaration
            );
        }
    };
    check(&vm);
    check(&vm.restart());
}

#[test]
fn a_secret_a_job_and_a_shared_database_can_share_a_spelling_without_a_grant() {
    let s = Scenario::start();
    s.register(NAME);
    create(&s.vm, APP);
    Dummy::fresh().set(&s.vm, APP, NAME, "api.example.com", "bearer");
    let owner = s.vm.api_as(&installer());
    owner.share_with_everyone(APP);
    let mut body = version_body_declaring(&fixture_bundle("query.js"), &[(NAME, "read")]);
    body["declared_access"]["secrets"] = json!(["backup", NAME]);
    body["declared_access"]["jobs"] = json!([NAME, "digest"]);
    owner.send_version_verified(APP, &body).expect_status(201);
    assert_eq!(
        owner.get_version(APP, 1).json()["declared_access"],
        body["declared_access"]
    );
    let jobs = format!("/v1/applications/{APP}/jobs");
    let schedule = |name: &str| owner.post(&jobs, &json!({"name":name, "every_seconds":3600}));
    assert!((400..500).contains(&schedule("backup").status));
    assert_eq!(schedule(NAME).expect_status(201).json()["name"], NAME);
    let (_, answer) = s.query(&bob(), APP, &sql_on(NAME, "select 1"));
    assert_eq!(answer["refused"]["refusal"]["reason"], "no-grant");
}
