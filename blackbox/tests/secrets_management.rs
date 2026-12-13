//! Keeping Application Secrets. A Contributor can inspect the bindings of
//! their own Application; even the administrator cannot read a value back.

use blackbox::admin;
use blackbox::people::{administrator, bob, installer};
use blackbox::secrets::{APP, Dummy, NAME, binding_table, collection, create, path, remove};
use blackbox::{Vm, assert_api_error};
use serde_json::{Value, json};

const HOST: &str = "api.example.com";

#[test]
fn only_metadata_is_readable_and_it_is_sorted_and_scoped_to_the_application() {
    let vm = admin::start();
    create(&vm, APP);
    let owner = vm.api_as(&installer());
    owner.share_with_everyone(APP);
    let admin = vm.api_as(&administrator());
    let other = vm.api_as(&bob());
    other.create_application("other").expect_status(201);
    let list = collection(APP);
    let key = Dummy::fresh();
    let set = key.put(&vm, APP, NAME, "API.Example.COM:443", "bearer");
    let speech = json!({"name":NAME,"host":HOST,"kind":"bearer"});
    assert_eq!(set.expect_status(200).json(), speech);
    key.set(&vm, APP, "audio_2", "api.example.com:8443", "api-key");
    for reader in [admin, owner] {
        let answer = reader.get(&list);
        key.absent("metadata", &answer.text());
        assert_eq!(
            answer.expect_status(200).json(),
            json!({"secrets":[
                {"name":"audio_2","host":"api.example.com:8443","kind":"api-key"},speech
            ]})
        );
        assert_api_error(&reader.get(&path(APP, NAME)), 405, "method-not-allowed");
    }
    assert_api_error(&other.get(&list), 403, "not-a-contributor");
    assert_eq!(
        other.get(&collection("other")).expect_status(200).json(),
        json!({"secrets":[]})
    );
    assert!(blackbox::outbound_surface::hosts(&vm).is_empty());
    for changed in [true, false] {
        let answer = remove(&vm, APP, NAME);
        assert_eq!(
            answer.expect_status(200).json(),
            json!({"name":NAME,"changed":changed})
        );
    }
    assert_eq!(
        vm.api_as(&installer()).get(&list).json()["secrets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn sign_in_and_administrator_checks_precede_disclosure_and_body_validation() {
    let vm = admin::start();
    create(&vm, APP);
    let key = Dummy::fresh();
    key.set(&vm, APP, NAME, HOST, "bearer");
    let admin = vm.api_as(&administrator());
    for app in [APP, "absent"] {
        vm.api_request(&collection(app)).send().expect_status(401);
        for method in ["PUT", "DELETE"] {
            let request = vm.api_request(&path(app, NAME)).method(method);
            request.send().expect_status(401);
            for user in [installer(), bob()] {
                let answer = request.clone().as_user(&user).send();
                assert_api_error(&answer, 403, "not-an-administrator");
                if method == "PUT" {
                    let answer = request
                        .clone()
                        .as_user(&user)
                        .json(&key.body(HOST, "api-key"))
                        .send();
                    assert_api_error(&answer, 403, "not-an-administrator");
                }
            }
        }
    }
    for response in [
        admin.get(&collection("absent")),
        key.put(&vm, "absent", NAME, HOST, "bearer"),
        remove(&vm, "absent", NAME),
    ] {
        assert_api_error(&response, 404, "not-found");
    }
    assert_eq!(
        admin.get(&collection(APP)).json()["secrets"],
        json!([{"name":NAME,"host":HOST,"kind":"bearer"}])
    );
    assert_api_error(
        &admin.post(&collection(APP), &json!({})),
        405,
        "method-not-allowed",
    );
}

#[test]
fn only_an_exact_host_a_known_scheme_and_one_bounded_visible_ascii_value() {
    let vm = admin::start();
    create(&vm, APP);
    let admin = vm.api_as(&administrator());
    let key = Dummy::fresh();
    let put = admin.request(&path(APP, NAME)).method("PUT");
    let malformed = |body: &Value| {
        let answer = put.clone().json(body).send();
        key.absent("invalid registration", &answer.text());
        assert_api_error(&answer, 400, "malformed");
    };
    for host in [
        "*.example.com",
        "https://api.example.com",
        "a/b",
        "x@y",
        "api.example.com:65536",
        "",
    ] {
        malformed(&key.body(host, "bearer"));
    }
    malformed(&key.body(HOST, "cookie"));
    let valid = key.body(HOST, "bearer");
    let mut extra = valid.clone();
    extra["other"] = json!(true);
    malformed(&extra);
    for member in ["host", "kind", "value"] {
        let mut missing = valid.clone();
        missing.as_object_mut().unwrap().remove(member);
        malformed(&missing);
    }
    for value in [
        json!(""),
        json!("a b"),
        json!("\u{7f}"),
        json!("é"),
        json!("x".repeat(4097)),
        json!(format!("{}\r\nInjected: yes", key.value())),
        json!(123),
        Value::Null,
    ] {
        malformed(&json!({"host":HOST,"kind":"api-key","value":value}));
    }
    let truncated = put
        .clone()
        .header("content-type", "application/json")
        .body(format!("{{\"value\":\"{}", key.value()))
        .send();
    key.absent("invalid JSON", &truncated.text());
    assert_api_error(&truncated, 400, "malformed");
    for name in ["Bad", "a-b", "1first", "_key", &"a".repeat(64)] {
        key.put(&vm, APP, name, HOST, "bearer").expect_status(400);
        remove(&vm, APP, name).expect_status(400);
    }
    assert_eq!(admin.get(&collection(APP)).json(), json!({"secrets":[]}));
    for value in ["!", &"~".repeat(4096)] {
        put.clone()
            .json(&json!({"host":HOST,"kind":"api-key","value":value}))
            .send()
            .expect_status(200);
    }
    key.absent_from_log(&vm);
}

#[test]
fn capacity_is_per_application_and_replacement_needs_no_free_slot() {
    let vm = admin::start();
    create(&vm, APP);
    create(&vm, "other");
    let key = Dummy::fresh();
    let longest = "a".repeat(63);
    key.set(&vm, APP, &longest, HOST, "bearer");
    for i in 1..32 {
        key.set(&vm, APP, &format!("k{i}"), HOST, "bearer");
    }
    assert_api_error(&key.put(&vm, APP, NAME, HOST, "api-key"), 409, "too-many");
    key.set(&vm, "other", NAME, HOST, "api-key");
    Dummy::fresh().set(&vm, APP, &longest, "other.example.com", "api-key");
    remove(&vm, APP, "k1").expect_status(200);
    key.set(&vm, APP, NAME, HOST, "api-key");
    let list = vm.api_as(&installer()).get(&collection(APP)).json();
    assert_eq!(list["secrets"].as_array().unwrap().len(), 32);
    assert_eq!(
        list["secrets"][0],
        json!({"name":longest,"host":"other.example.com","kind":"api-key"})
    );
}

#[test]
fn without_the_installation_key_the_program_cannot_store_a_secret() {
    let vm = Vm::start(&admin::options().without_secret_key());
    create(&vm, APP);
    let key = Dummy::fresh();
    assert_api_error(
        &key.put(&vm, APP, NAME, HOST, "bearer"),
        409,
        "no-secret-key",
    );
    assert_eq!(
        vm.api_as(&installer()).get(&collection(APP)).json(),
        json!({"secrets":[]})
    );
    key.absent_from_log(&vm);
}

#[test]
fn a_locked_binding_does_not_leave_any_management_request_waiting() {
    use std::time::{Duration, Instant};
    let vm = admin::start();
    create(&vm, APP);
    let key = Dummy::fresh();
    key.set(&vm, APP, NAME, HOST, "bearer");
    let sql = admin::platform_sql(&vm);
    let table = binding_table(&sql);
    sql.batch(&format!(
        "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
    ));
    let api = vm.api_as(&administrator());
    let member = api.request(&path(APP, NAME));
    let requests = [
        api.request(&collection(APP)),
        member
            .clone()
            .method("PUT")
            .json(&key.body(HOST, "api-key")),
        member.method("DELETE"),
    ];
    std::thread::scope(|scope| {
        for request in requests {
            scope.spawn(move || {
                let start = Instant::now();
                let answer = request.timeout(Duration::from_secs(15)).send();
                assert_api_error(&answer, 503, "unavailable");
                assert!(
                    start.elapsed() < Duration::from_secs(13),
                    "10 s database wait plus scheduling slack"
                );
            });
        }
    });
    sql.batch("ROLLBACK");
    key.absent_from_log(&vm);
}
