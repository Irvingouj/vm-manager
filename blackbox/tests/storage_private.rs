//! Private files (#178, #198): one SDK project, installed and run locally.
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use blackbox::admin::{self, disable_ok, enable_ok, platform_sql};
use blackbox::body::{Framing, Raw};
use blackbox::dev::Dev;
use blackbox::http::{Request, Response, form_encode};
use blackbox::local::{
    BUILDER, Local, OUTSIDER, builder_user, dev_json, local_project, write_dev_json,
};
use blackbox::logs::{from_to, go_back};
use blackbox::people::{alice, bob, carol, installer};
use blackbox::sdk::{SDK_REQUEST_TIMEOUT, built, version_body_of};
use blackbox::sql::Sql;
use blackbox::storage::{
    CHUNK_BOUND, FILE_BOUND, FILE_WRITERS, MARKETING, Place, Storage, copy_storage_root, kill,
    legacy_private_application, legacy_private_user, mkfifo, mode, op, private_marker,
    private_namespace_with_file, private_root, terminate, tree, version_body_with_kinds,
};
use blackbox::{User, VmOptions, wait};
use serde_json::{Value, json};

const APP: &str = "private-files";
const OTHER: &str = "other-files";

// The bundle can ask for marketing, but only Version 2 declares it to the host.
fn install_private(s: &Storage, app: &str) {
    let api = s.vm.api_as(&installer());
    api.create_application(app).expect_status(201);
    api.share_with_everyone(app);
    api.send_version_verified(app, &version_body_with_kinds(&built(APP).bundle, &[]))
        .expect_status(201);
}

fn request(s: &Storage, app: &str, user: &User, path: &str) -> Request {
    s.vm.request(app, path)
        .as_user(user)
        .timeout(SDK_REQUEST_TIMEOUT)
}

fn upload(req: Request, bytes: &[u8]) -> Response {
    let response = req
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(bytes)
        .send();
    response.expect_status(200);
    response
}

fn check_bytes(req: Request, bytes: &[u8]) {
    let response = req.method("GET").send();
    assert_eq!(
        response.expect_status(200).body(),
        bytes,
        "{}",
        response.request()
    );
}

fn audit(s: &Storage, response: &Response, operation: &str, outcome: &str) {
    let entry = s.entry_of(response);
    assert_eq!(entry["actor"], "application", "{entry}");
    assert_eq!(entry["user"], "alice", "{entry}");
    assert_eq!(entry["application"], APP, "{entry}");
    assert_eq!(entry.get("resource"), Some(&Value::Null), "{entry}");
    assert_eq!(entry["own_database"], false, "{entry}");
    assert_eq!(
        entry["operation"],
        format!("storage.{operation}"),
        "{entry}"
    );
    assert_eq!(entry["outcome"], outcome, "{entry}");
    let text = entry.to_string();
    for secret in [
        "private-payload",
        "application/x-private",
        s.root().to_str().unwrap(),
    ] {
        assert!(!text.contains(secret), "{entry}");
    }
}

// Exactly the same HTTP assertions against vibe dev and the installed Application.
fn round_trip(build: impl Fn(&str) -> Request, log: impl Fn(&Response, &str, &str)) {
    let call = |action: &str| build(&format!("/application/{action}"));
    let mut bytes = format!("private-payload-application-{}", "x".repeat(CHUNK_BOUND));
    bytes.replace_range(65534..65538, "edge");
    let put = upload(call("put"), bytes.as_bytes());
    let info = put.json();
    assert_eq!(info["key"], "docs/file", "{info}");
    assert_eq!(info["size"], bytes.len(), "{info}");
    assert_eq!(info["contentType"], "application/x-private", "{info}");
    log(&put, "put", "allowed");
    let head = call("head").send();
    let metadata = head.expect_status(200).json();
    assert_eq!(metadata["date"], true);
    assert_eq!(metadata["info"], info);
    log(&head, "head", "allowed");
    let get = call("get").send();
    assert_eq!(
        get.expect_status(200).json(),
        json!({
            "range": {"offset":2, "length":4}, "size":bytes.len(), "text":"ivat"
        })
    );
    log(&get, "get", "allowed");
    let part = call("serve").header("Range", "bytes=65534-65537").send();
    assert_eq!(part.expect_status(206).body(), b"edge");
    assert_eq!(
        part.header("content-range").unwrap(),
        format!("bytes 65534-65537/{}", bytes.len())
    );
    assert_eq!(part.header("content-type"), Some("application/x-private"));
    let tag = part.header("etag").unwrap();
    assert_eq!(info["httpEtag"], tag);
    log(&part, "get", "allowed");
    let cached = call("serve").header("If-None-Match", tag).send();
    assert!(cached.expect_status(304).body().is_empty());
    log(&cached, "get", "allowed");
    let broken = call("broken").send();
    assert_eq!(broken.expect_status(200).json()["code"], "body-failed");
    log(&broken, "put", "failed");
    check_bytes(call("serve"), bytes.as_bytes());
    let list = call("list").send();
    assert_eq!(
        list.expect_status(200).json(),
        json!({"keys":["docs/file"],"folders":[],"cursor":null})
    );
    log(&list, "list", "allowed");
    let deleted = call("delete").send();
    deleted.expect_status(204);
    log(&deleted, "delete", "allowed");
    call("serve").send().expect_status(404);
    assert_eq!(
        call("head").send().expect_status(200).json()["info"],
        Value::Null
    );
}

#[test]
fn installed_streams_audit_limits_and_reserved_tree() {
    let s = Storage::start();
    install_private(&s, APP);
    let call = |path: &str| request(&s, APP, &alice(), path);
    round_trip(
        |path| call(path),
        |r, op, outcome| audit(&s, r, op, outcome),
    );

    // The SDK's current User handle has no ownStorage member.
    let absent = call("/application/user-storage")
        .send()
        .expect_status(200)
        .json();
    assert_eq!(absent, json!({"present": false}), "ctx.user().ownStorage()");

    for key in ["../escape", ".vibe-resource", &"a".repeat(256)] {
        let response = upload(
            call(&format!("/application/put?key={}", form_encode(key))),
            b"x",
        );
        assert_eq!(response.json()["code"], "invalid-key");
        audit(&s, &response, "put", "failed");
    }
    // One byte over the file bound, declared only. No body bytes sent even while red.
    let mut raw = Raw::connect(s.vm.address());
    raw.send_head(
        "POST",
        "/application/put",
        &s.vm.host_of(APP),
        Some(&alice()),
        Framing::Length(FILE_BOUND + 1),
        &[("content-type", "application/octet-stream")],
    );
    let timeout = Duration::from_secs(8);
    assert_eq!(raw.read_head(timeout).status, 200);
    let mut body = Vec::new();
    raw.drain_body(timeout, |piece| body.extend_from_slice(piece));
    let error: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(error["code"], "limit", "{error}");
    assert_eq!(error["detail"]["limit"], "bytes", "{error}");
    call("/application/serve").send().expect_status(404);
    assert_eq!(
        s.admin().list_resources().expect_status(200).json()["resources"],
        json!([])
    );

    // Find the namespace through the documented on-disk key, without assuming
    // any spelling of the reserved directory or encoding of the id.
    let marker = b"private-payload";
    assert_eq!(
        upload(call("/application/put"), marker).json()["size"],
        marker.len()
    );
    let paths = tree(&s.root());
    let files: Vec<&String> = paths
        .iter()
        .filter(|p| p.contains("/docs/file ("))
        .collect();
    let [file] = files.as_slice() else {
        panic!("expected one private file under the root: {paths:?}")
    };
    let relative = file.split(" (").next().unwrap();
    let namespace = s.root().join(relative.strip_suffix("/docs/file").unwrap());
    assert_eq!(std::fs::read(namespace.join("docs/file")).unwrap(), marker);
    let registration = s.try_register("exposed", namespace.to_str().unwrap());
    assert!(
        (400..500).contains(&registration.status),
        "{}",
        registration.describe()
    );
    let outside = s.place.outside().join("untouched");
    std::fs::write(&outside, b"outside").unwrap();
    symlink(&outside, namespace.join("trap")).unwrap();
    for action in ["head", "serve", "delete", "put"] {
        let req = call(&format!("/application/{action}?key=trap"));
        let answer = if action == "put" {
            upload(req, b"x")
        } else {
            req.send()
        };
        assert_eq!(answer.expect_status(200).json()["code"], "not-reachable");
    }
    assert!(namespace.join("trap").is_symlink());
    assert_eq!(std::fs::read(outside).unwrap(), b"outside");
}

#[test]
fn old_user_scope_is_refused_raw_and_does_not_expose_or_erase_user_files() {
    const RAW: &str = "raw-private";
    let s = Storage::start();
    install_private(&s, APP);
    let call = |path: &str| request(&s, APP, &alice(), path);
    upload(call("/application/put"), b"app-data");
    let old_user = legacy_private_user(&s.root(), RAW, &bob().id).join("docs/file");
    std::fs::create_dir_all(old_user.parent().unwrap()).unwrap();
    std::fs::write(&old_user, b"old-user-file").unwrap();

    s.install(RAW, "operations.js", &[]);
    let user = bob();
    let (response, answer) = s.one(
        &user,
        RAW,
        &op(
            "storage.put",
            &json!({"own":true, "as":"application", "key":"raw.txt", "body":"raw"}),
        ),
    );
    assert_eq!(answer["ok"]["key"], "raw.txt", "{answer}");
    let entry = s.entry_of(&response);
    assert_eq!(entry["actor"], "application", "{entry}");
    assert_eq!(entry["user"], user.id.as_str(), "{entry}");
    assert_eq!(entry["application"], RAW, "{entry}");
    assert_eq!(entry.get("resource"), Some(&Value::Null), "{entry}");
    assert_eq!(entry["own_database"], false, "{entry}");
    assert_eq!(entry["operation"], "storage.put", "{entry}");
    assert_eq!(entry["outcome"], "allowed", "{entry}");
    let (_, head) = s.one(
        &user,
        RAW,
        &op(
            "storage.head",
            &json!({"own":true, "as":"application", "key":"raw.txt"}),
        ),
    );
    assert_eq!(head["ok"]["key"], "raw.txt", "{head}");
    let before = tree(&s.root());
    let mut malformed = Vec::new();
    for (what, operation, arguments) in [
        (
            "head as user",
            "storage.head",
            json!({"own":true, "as":"user", "key":"docs/file"}),
        ),
        (
            "get as user",
            "storage.get",
            json!({"own":true, "as":"user", "key":"docs/file"}),
        ),
        (
            "put as user",
            "storage.put",
            json!({"own":true, "as":"user", "key":"raw2.txt", "body":"x"}),
        ),
        (
            "delete as user",
            "storage.delete",
            json!({"own":true, "as":"user", "key":"docs/file"}),
        ),
        (
            "list as user",
            "storage.list",
            json!({"own":true, "as":"user", "prefix":""}),
        ),
        (
            "head with no as",
            "storage.head",
            json!({"own":true, "key":"docs/file"}),
        ),
        (
            "put with no as",
            "storage.put",
            json!({"own":true, "key":"raw3.txt", "body":"x"}),
        ),
        (
            "list with no as",
            "storage.list",
            json!({"own":true, "prefix":""}),
        ),
    ] {
        malformed.push((what, operation, arguments));
    }
    for (what, operation, arguments) in malformed {
        let (response, answer) = s.one(&user, RAW, &op(operation, &arguments));
        assert_eq!(answer["error"]["kind"], "malformed", "{what}: {answer}");
        assert!(
            s.entries_of(&response).is_empty(),
            "{what}: expected no Operation log entry"
        );
    }
    assert_eq!(
        tree(&s.root()),
        before,
        "malformed raw private calls touched files"
    );
    assert_eq!(std::fs::read(&old_user).unwrap(), b"old-user-file");
}

#[test]
fn same_key_across_applications_versions_and_shared_storage() {
    let project = built(APP);
    let s = Storage::start();
    install_private(&s, APP);
    install_private(&s, OTHER);
    let api = s.vm.api_as(&installer());
    for app in [APP, OTHER] {
        for owner in [alice(), bob()] {
            request(&s, app, &owner, "/application/serve")
                .send()
                .expect_status(404);
        }
        let value = format!("{app}-team");
        assert_eq!(
            upload(
                request(&s, app, &alice(), "/application/put"),
                value.as_bytes()
            )
            .json()["size"],
            value.len()
        );
        let key = format!("z-{app}-team");
        assert_eq!(
            upload(
                request(&s, app, &bob(), &format!("/application/put?key={key}")),
                b"extra"
            )
            .json()["key"],
            key
        );
        for owner in [alice(), bob()] {
            check_bytes(
                request(&s, app, &owner, "/application/serve"),
                value.as_bytes(),
            );
        }
        let first = request(&s, app, &alice(), "/application/list?limit=1")
            .send()
            .expect_status(200)
            .json();
        assert_eq!(first["keys"], json!(["docs/file"]), "{first}");
        let cursor = form_encode(first["cursor"].as_str().unwrap());
        let next = format!("/application/list?limit=1&cursor={cursor}");
        let page = request(&s, app, &bob(), &next)
            .send()
            .expect_status(200)
            .json();
        assert_eq!(page, json!({"keys":[key],"folders":[],"cursor":null}));
        let other_app = if app == APP { OTHER } else { APP };
        assert_eq!(
            request(&s, other_app, &alice(), &next)
                .send()
                .expect_status(200)
                .json()["code"],
            "malformed"
        );
    }
    let team = request(&s, APP, &bob(), "/application/serve").send();
    assert_eq!(
        team.expect_status(200).body(),
        format!("{APP}-team").as_bytes()
    );
    let entry = s.entry_of(&team);
    assert_eq!(entry["user"], "bob", "{entry}");
    assert_eq!(entry["actor"], "application", "{entry}");
    assert_eq!(entry["application"], APP, "{entry}");

    s.register(MARKETING);
    s.grant(MARKETING, FILE_WRITERS, "write");
    let grants = s.admin().list_grants(MARKETING).expect_status(200).json();
    let writer = alice().in_groups(&[FILE_WRITERS]);
    let shared = |user: &User, action: &str| request(&s, APP, user, &format!("/shared/{action}"));
    let second = version_body_of(&project);
    api.send_version_verified(APP, &second).expect_status(201);
    assert_eq!(upload(shared(&writer, "put"), b"shared").json()["size"], 6);
    check_bytes(
        request(&s, APP, &alice(), "/application/serve"),
        format!("{APP}-team").as_bytes(),
    );
    for action in ["serve", "delete"] {
        let denied = shared(&bob(), action).send().expect_status(200).json();
        assert_eq!(denied["code"], "no-grant", "{denied}");
        assert_eq!(denied["refused"], true);
    }
    request(&s, APP, &alice(), "/application/delete")
        .send()
        .expect_status(204);
    request(&s, APP, &alice(), "/application/serve")
        .send()
        .expect_status(404);
    check_bytes(shared(&writer, "serve"), b"shared");
    assert_eq!(
        s.admin().list_grants(MARKETING).expect_status(200).json(),
        grants
    );
    go_back(&api, APP, &from_to(2, Some(1))).expect_status(200);
    disable_ok(&s.vm, APP);
    enable_ok(&s.vm, APP);
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    let s = Storage {
        vm: stopped.start(),
        place,
    };
    for app in [APP, OTHER] {
        check_bytes(
            request(
                &s,
                app,
                &bob(),
                &format!("/application/serve?key=z-{app}-team"),
            ),
            b"extra",
        );
    }
    check_bytes(
        request(&s, OTHER, &alice(), "/application/serve"),
        format!("{OTHER}-team").as_bytes(),
    );
    request(&s, APP, &alice(), "/application/serve")
        .send()
        .expect_status(404);
    assert_eq!(
        std::fs::read(s.dir(MARKETING).join("docs/file")).unwrap(),
        b"shared"
    );
    request(
        &s,
        APP,
        &bob(),
        &format!("/application/delete?key=z-{APP}-team"),
    )
    .send()
    .expect_status(204);
    request(
        &s,
        APP,
        &alice(),
        &format!("/application/serve?key=z-{APP}-team"),
    )
    .send()
    .expect_status(404);
    check_bytes(
        request(
            &s,
            OTHER,
            &bob(),
            &format!("/application/serve?key=z-{OTHER}-team"),
        ),
        b"extra",
    );
    assert_eq!(
        std::fs::read(s.dir(MARKETING).join("docs/file")).unwrap(),
        b"shared"
    );
}

#[test]
fn no_root_or_missing_root_fails_only_the_file_call() {
    for configured in [false, true] {
        let place = Place::new("private-root");
        let missing = place.root().join("missing");
        let s = Storage::start_on(
            place,
            configured.then_some(missing.as_path()),
            &VmOptions::new(),
        );
        install_private(&s, APP);
        let req = |action: &str| request(&s, APP, &alice(), &format!("/application/{action}"));
        for response in [upload(req("put"), b"no fallback"), req("head").send()] {
            let answer = response.expect_status(200).json();
            assert_eq!(answer["code"], "unavailable", "{answer}");
            assert_eq!(answer["refused"], false);
        }
        check_bytes(req("ping"), b"alice");
        assert!(!missing.exists());
    }
}

#[test]
fn local_files_without_pulls_survive_dev_and_are_cleared_by_reset() {
    let local = Local::new();
    let project = local_project(&local.machine, APP, &[]);
    project.write(
        "src/index.ts",
        include_str!("../fixtures/sdk/private-files/src/local.ts"),
    );
    project.write(
        "src/files.ts",
        include_str!("../fixtures/sdk/private-files/src/files.ts"),
    );
    let mut users = dev_json(&project.dir);
    users["users"].as_array_mut().unwrap().push(builder_user());
    write_dev_json(&project.dir, &users);
    let dev = Dev::start(&local, &project.dir, APP);
    let mut browser = dev.browser();
    browser.choose(OUTSIDER);
    let build = |path: &str| {
        browser
            .build("GET", path)
            .header("Origin", browser.origin())
    };
    round_trip(build, |_, _, _| {});
    assert_eq!(
        upload(build("/application/put"), b"application").json()["size"],
        "application".len()
    );
    browser.choose(BUILDER);
    assert_eq!(
        browser.get("/both/snapshot").expect_status(200).json(),
        json!({"application":"application"})
    );
    dev.stop("INT").expect_code(0);
    let snapshot = || local.request_ok(&project.dir, "/both/snapshot", OUTSIDER, &[]);
    assert_eq!(snapshot().json(), json!({"application":"application"}));
    local.reset(&project.dir, &[]).ok_json();
    assert_eq!(snapshot().json(), json!({"application":null}));
}

#[test]
fn failed_private_storage_removal_keeps_the_name_reserved_and_retries() {
    let s = Storage::start();
    install_private(&s, APP);
    let owner = s.vm.api_as(&installer());
    let call = |path: &str| request(&s, APP, &alice(), path);
    upload(call("/application/put"), b"app-data");
    let stored = tree(&s.root());
    let line = stored
        .iter()
        .find(|line| line.contains("/docs/file ("))
        .unwrap();
    let relative = line.split(" (").next().unwrap();
    let namespace = s.root().join(relative.strip_suffix("/docs/file").unwrap());
    let outside = s.place.outside().join("outside-private");
    std::fs::write(&outside, b"outside").unwrap();
    symlink(&outside, namespace.join("trap")).unwrap();
    std::fs::set_permissions(&namespace, std::fs::Permissions::from_mode(0o555)).unwrap();

    let sql = platform_sql(&s.vm);
    admin::delete(&owner, APP);
    admin::expire(&sql, APP);
    wait::until(
        "the expired Application claimed for cleanup",
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
                .then_some(())
        },
    );
    wait::rounds(6, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some(),
            "cleanup released the Application despite failed Storage removal"
        );
        assert!(namespace.exists(), "cleanup removed the blocked namespace");
    });
    assert_eq!(
        s.vm.api_as(&carol()).create_application(APP).status,
        409,
        "the failed removal released the name"
    );

    let Storage { vm, place } = s;
    let stopped = kill(vm);
    let s = Storage {
        vm: stopped.start(),
        place,
    };
    let sql = platform_sql(&s.vm);
    wait::rounds(4, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
        );
        assert!(namespace.exists());
    });
    std::fs::set_permissions(&namespace, std::fs::Permissions::from_mode(0o755)).unwrap();
    wait::until(
        "name released after Storage removal succeeds",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !namespace.exists())
            .then_some(())
        },
    );
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    s.vm.api_as(&carol())
        .create_application(APP)
        .expect_status(201);
}

fn missing_root_until_restored(legacy: bool) {
    let mut s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    if legacy {
        let Storage { vm, place } = s;
        let stopped = kill(vm);
        sql.batch("UPDATE applications SET private_by_id=false WHERE name='private-files'");
        s = Storage {
            vm: stopped.start(),
            place,
        };
    }
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(put.json()["size"], "private-data".len());
    let root = s.root();
    let namespace = private_namespace_with_file(&root, "private-data");
    if legacy {
        assert_eq!(namespace, legacy_private_application(&root, APP));
    } else {
        assert_ne!(namespace, legacy_private_application(&root, APP));
    }
    assert!(
        private_marker(&root).is_file(),
        "using private Storage did not write the portable marker"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1"),
        "using private Storage did not bind the root to the installation"
    );
    let relative = namespace.strip_prefix(&root).unwrap().to_path_buf();
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    let moved = s.place.base.join(if legacy {
        "missed-root-legacy"
    } else {
        "missed-root-current"
    });
    std::fs::rename(&root, &moved).unwrap();
    admin::expire(&sql, APP);
    wait::until(
        "the expired Application claimed while the root is away",
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
                .then_some(())
        },
    );
    let carol_api = s.vm.api_as(&carol());
    wait::rounds(6, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some(),
            "cleanup released an Application whose storage root is away"
        );
        assert_eq!(
            carol_api.create_application(APP).status,
            409,
            "the name was released while the storage root is away"
        );
        assert!(
            moved.join(&relative).join("docs/file").exists(),
            "the moved private file disappeared"
        );
    });
    std::fs::rename(&moved, &root).unwrap();
    wait::until(
        "name released after the storage root returns",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !root.join(&relative).exists())
            .then_some(())
        },
    );
    assert!(
        !namespace.exists(),
        "restored cleanup kept the private namespace"
    );
    let replacement = s.vm.api_as(&carol());
    replacement.create_application(APP).expect_status(201);
    replacement.share_with_everyone(APP);
    replacement
        .send_version_verified(APP, &version_body_with_kinds(&built(APP).bundle, &[]))
        .expect_status(201);
    s.vm.get_as(&bob(), APP, "/application/serve")
        .expect_status(404);
}

#[test]
fn missing_private_storage_root_keeps_the_current_namespace_claimed_until_restored() {
    missing_root_until_restored(false);
}

#[test]
fn missing_private_storage_root_keeps_the_legacy_namespace_claimed_until_restored() {
    missing_root_until_restored(true);
}

#[test]
fn missing_private_storage_root_survives_restarts_until_the_original_root_is_back() {
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(put.json()["size"], "private-data".len());
    let root = s.root();
    let namespace = private_namespace_with_file(&root, "private-data");
    assert!(
        private_marker(&root).is_file(),
        "using private Storage did not write the portable marker"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1"),
        "using private Storage did not bind the root to the installation"
    );
    let relative = namespace.strip_prefix(&root).unwrap().to_path_buf();
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    let moved = s.place.base.join("missing-across-restart");
    std::fs::rename(&root, &moved).unwrap();
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    admin::set_expiry_in_past(&sql, APP, 1);
    let vm = stopped.start();
    let s = Storage { vm, place };
    wait::until(
        "the expired Application claimed after a restart without its root",
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
                .then_some(())
        },
    );
    let carol_api = s.vm.api_as(&carol());
    wait::rounds(5, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
        );
        assert_eq!(carol_api.create_application(APP).status, 409);
        assert!(moved.join(&relative).join("docs/file").exists());
    });
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    let vm = stopped.start();
    let _s = Storage { vm, place };
    wait::rounds(4, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some(),
            "a second restart without the root released the Application"
        );
        assert!(moved.join(&relative).join("docs/file").exists());
    });
    std::fs::rename(&moved, &root).unwrap();
    wait::until(
        "name released after the root was restored",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !root.join(&relative).exists())
            .then_some(())
        },
    );
    assert!(!namespace.exists());
}

#[test]
fn starting_without_a_storage_root_after_binding_keeps_the_claim_until_the_original_root() {
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(put.json()["size"], "private-data".len());
    let root = s.root();
    let namespace = private_namespace_with_file(&root, "private-data");
    assert!(
        private_marker(&root).is_file(),
        "using private Storage did not write the portable marker"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1"),
        "using private Storage did not bind the root to the installation"
    );
    let relative = namespace.strip_prefix(&root).unwrap().to_path_buf();
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    admin::set_expiry_in_past(&sql, APP, 1);
    let vm = stopped.start_with_root(None);
    let s = Storage { vm, place };
    wait::until(
        "the expired Application claimed without a storage root",
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
                .then_some(())
        },
    );
    let carol_api = s.vm.api_as(&carol());
    wait::rounds(6, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some(),
            "cleanup released the Application without a configured storage root"
        );
        assert_eq!(carol_api.create_application(APP).status, 409);
        assert!(root.join(&relative).join("docs/file").exists());
    });
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    let vm = stopped.start_with_root(Some(&root));
    let _s = Storage { vm, place };
    wait::until(
        "name released after the original storage root returned",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !root.join(&relative).exists())
            .then_some(())
        },
    );
    assert!(!namespace.exists());
}

#[test]
fn empty_substituted_root_at_the_same_path_is_not_adopted_and_runtime_restore_works() {
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(put.json()["size"], "private-data".len());
    let root = s.root();
    let namespace = private_namespace_with_file(&root, "private-data");
    assert!(
        private_marker(&root).is_file(),
        "using private Storage did not write the portable marker"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1"),
        "using private Storage did not bind the root to the installation"
    );
    let relative = namespace.strip_prefix(&root).unwrap().to_path_buf();
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    let Storage { vm, place } = s;
    let moved = place.base.join("original-root-substituted");
    let stopped = kill(vm);
    admin::set_expiry_in_past(&sql, APP, 1);
    std::fs::rename(&root, &moved).unwrap();
    std::fs::create_dir(&root).unwrap();
    let vm = stopped.start();
    let s = Storage { vm, place };
    let empty = tree(&root);
    assert!(
        empty.is_empty(),
        "expected an empty substituted root: {empty:?}"
    );
    wait::until(
        "the expired Application claimed with an empty substituted root",
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
                .then_some(())
        },
    );
    let carol_api = s.vm.api_as(&carol());
    wait::rounds(6, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some(),
            "an empty substituted root let cleanup release the Application"
        );
        assert_eq!(carol_api.create_application(APP).status, 409);
        assert_eq!(tree(&root), empty, "the substituted root was written");
        assert!(
            !private_marker(&root).exists(),
            "the substituted root was adopted and got a marker"
        );
        assert!(moved.join(&relative).join("docs/file").exists());
    });
    std::fs::remove_dir(&root).unwrap();
    std::fs::rename(&moved, &root).unwrap();
    wait::until(
        "name released after restoring the original root at the same path",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !root.join(&relative).exists())
            .then_some(())
        },
    );
    assert!(!namespace.exists());
}

#[test]
fn a_different_storage_root_path_is_not_adopted_while_the_original_root_is_bound() {
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(put.json()["size"], "private-data".len());
    let root = s.root();
    let namespace = private_namespace_with_file(&root, "private-data");
    assert!(
        private_marker(&root).is_file(),
        "using private Storage did not write the portable marker"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1"),
        "using private Storage did not bind the root to the installation"
    );
    let relative = namespace.strip_prefix(&root).unwrap().to_path_buf();
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    let Storage { vm, place } = s;
    let wrong = place.base.join("different-empty-root");
    std::fs::create_dir(&wrong).unwrap();
    let stopped = kill(vm);
    admin::set_expiry_in_past(&sql, APP, 1);
    let vm = stopped.start_with_root(Some(&wrong));
    let s = Storage { vm, place };
    let empty = tree(&wrong);
    wait::until(
        "the expired Application claimed with a different root path",
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
                .then_some(())
        },
    );
    let carol_api = s.vm.api_as(&carol());
    wait::rounds(6, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some(),
            "a different root path let cleanup release the Application"
        );
        assert_eq!(carol_api.create_application(APP).status, 409);
        assert_eq!(tree(&wrong), empty, "the different root path was written");
        assert!(!private_marker(&wrong).exists());
        assert!(root.join(&relative).join("docs/file").exists());
    });
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    let vm = stopped.start_with_root(Some(&root));
    let _s = Storage { vm, place };
    wait::until(
        "name released after returning to the bound root path",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !root.join(&relative).exists())
            .then_some(())
        },
    );
    assert!(!namespace.exists());
}

#[test]
fn recovered_offline_storage_copy_at_a_new_path_deletes_the_expired_namespace() {
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(put.json()["size"], "private-data".len());
    let root = s.root();
    let namespace = private_namespace_with_file(&root, "private-data");
    let relative = namespace.strip_prefix(&root).unwrap().to_path_buf();
    let marker = private_marker(&root);
    assert!(
        marker.is_file(),
        "private Storage must bind a portable marker inside .vibe-staging/private-v1"
    );
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    let recovered = place.base.join("recovered-root");
    copy_storage_root(&root, &recovered);
    assert!(private_marker(&recovered).is_file());
    assert_eq!(
        std::fs::read(private_marker(&recovered)).unwrap(),
        std::fs::read(&marker).unwrap(),
        "the offline copy did not carry the portable marker"
    );
    assert_eq!(
        std::fs::read(recovered.join(&relative).join("docs/file")).unwrap(),
        b"private-data"
    );
    admin::set_expiry_in_past(&sql, APP, 1);
    let vm = stopped.start_with_root(Some(&recovered));
    let s = Storage { vm, place };
    wait::until(
        "name released from the recovered storage copy",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !recovered.join(&relative).exists())
            .then_some(())
        },
    );
    assert!(
        !recovered.join(&relative).exists(),
        "the recovered namespace survived expiry"
    );
    assert!(
        root.join(&relative).join("docs/file").exists(),
        "cleanup changed the offline original"
    );
    s.vm.api_as(&carol())
        .create_application(APP)
        .expect_status(201);
}

#[test]
fn an_installation_that_never_used_private_storage_expires_without_a_root() {
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let root = s.root();
    assert!(
        !private_marker(&root).exists(),
        "sending a Version without using private Storage bound a marker"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("0"),
        "an installation that never used private Storage has a binding"
    );
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    let Storage { vm, place } = s;
    let moved = place.base.join("unused-root-moved");
    std::fs::rename(&root, &moved).unwrap();
    let stopped = kill(vm);
    admin::set_expiry_in_past(&sql, APP, 1);
    let vm = stopped.start_with_root(None);
    let s = Storage { vm, place };
    wait::until(
        "name released without any storage root",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
            .then_some(())
        },
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("0")
    );
    s.vm.api_as(&carol())
        .create_application(APP)
        .expect_status(201);
}

#[test]
fn pre_marker_private_files_are_bound_on_upgrade_when_the_original_root_is_present() {
    // Before platform step 32 only the original root (with hidden entries)
    // can be tied to the existing private files; this test has that root.
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(put.json()["size"], "private-data".len());
    let root = s.root();
    let namespace = private_namespace_with_file(&root, "private-data");
    let relative = namespace.strip_prefix(&root).unwrap().to_path_buf();
    let marker = private_marker(&root);
    assert!(marker.is_file());
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    std::fs::remove_file(&marker).unwrap();
    admin::revert_private_storage_step(&sql);
    assert!(!private_marker(&root).exists());
    let vm = stopped.start();
    let s = Storage { vm, place };
    let answer = s.vm.get_as(&bob(), APP, "/application/serve");
    assert_eq!(
        answer.expect_status(200).body(),
        b"private-data",
        "existing pre-marker files must stay usable on the original root"
    );
    assert!(
        private_marker(&root).is_file(),
        "the upgrade or first use did not bind the original root"
    );
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    admin::expire(&sql, APP);
    wait::until(
        "name released after pre-marker cleanup",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !root.join(&relative).exists())
            .then_some(())
        },
    );
    assert!(!namespace.exists());
}

const SHARED_APP: &str = "shared-private-probe";

fn shared_probe(s: &Storage, shared: &str, writer: &blackbox::User) -> Value {
    let response = request(s, shared, writer, "/")
        .method("POST")
        .header("content-type", "application/json")
        .json(&json!({"calls": [op(
            "storage.head",
            &json!({"resource": MARKETING, "key": "shared.txt"}),
        )]}))
        .timeout(Duration::from_secs(8))
        .try_send()
        .unwrap_or_else(|problem| panic!("shared Storage did not answer: {problem}"));
    let body = response.expect_status(200).json();
    assert_eq!(
        body["answers"][0]["ok"]["key"], "shared.txt",
        "shared Storage probe while private Storage is unusable: {body}"
    );
    body
}

fn prepare_shared(s: &Storage) -> (String, blackbox::User) {
    s.register(MARKETING);
    s.grant(MARKETING, FILE_WRITERS, "write");
    s.install(
        SHARED_APP,
        "operations.js",
        &[(MARKETING, "storage", "write")],
    );
    let writer = alice().in_groups(&[FILE_WRITERS]);
    let (_, put) = s.one(
        &writer,
        SHARED_APP,
        &op(
            "storage.put",
            &json!({"resource": MARKETING, "key": "shared.txt", "body": "shared-data"}),
        ),
    );
    assert_eq!(put["ok"]["key"], "shared.txt", "{put}");
    (SHARED_APP.to_owned(), writer)
}

#[test]
fn a_fifo_marker_refuses_private_operations_without_blocking_storage_or_shutdown() {
    let s = Storage::start();
    install_private(&s, APP);
    upload(
        request(&s, APP, &alice(), "/application/put"),
        b"private-data",
    );
    let (shared, writer) = prepare_shared(&s);
    let root = s.root();
    let marker = private_marker(&root);
    assert!(marker.is_file(), "binding did not write the marker");
    let saved = s.place.base.join("saved-valid-fifo-marker");
    std::fs::rename(&marker, &saved).unwrap();
    mkfifo(&marker);
    assert!(std::fs::metadata(&marker).unwrap().file_type().is_fifo());

    let began = Instant::now();
    let response = request(&s, APP, &alice(), "/application/head")
        .timeout(Duration::from_secs(8))
        .try_send()
        .unwrap_or_else(|problem| panic!("private operation hung on FIFO marker: {problem}"));
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "private operation waited {:?} on FIFO marker",
        began.elapsed()
    );
    let answer = response.expect_status(200).json();
    assert_eq!(answer["code"], "unavailable", "{answer}");
    assert_eq!(answer["refused"], false, "{answer}");

    const ATTEMPTS: usize = 12;
    let barrier = Barrier::new(ATTEMPTS + 1);
    let storage = &s;
    let mut answers: Vec<(usize, Duration, Result<Response, String>)> =
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for index in 0..ATTEMPTS {
                let barrier = &barrier;
                workers.push(scope.spawn(move || {
                    barrier.wait();
                    let began = Instant::now();
                    let result = request(storage, APP, &alice(), "/application/head")
                        .timeout(Duration::from_secs(8))
                        .try_send();
                    (index, began.elapsed(), result)
                }));
            }
            barrier.wait();
            wait::rounds(1, Duration::from_millis(150), |_| {});
            let shared_began = Instant::now();
            shared_probe(&s, &shared, &writer);
            assert!(
                shared_began.elapsed() < Duration::from_secs(5),
                "shared Storage waited {:?} on the private marker FIFO",
                shared_began.elapsed()
            );
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect()
        });
    answers.sort_by_key(|(index, _, _)| *index);
    for (index, took, result) in answers {
        let response = result.unwrap_or_else(|problem| {
            panic!("private attempt {index} hung on FIFO marker: {problem}")
        });
        assert!(
            took < Duration::from_secs(5),
            "private attempt {index} waited {took:?} on FIFO marker"
        );
        let answer = response.expect_status(200).json();
        assert_eq!(answer["code"], "unavailable", "attempt {index}: {answer}");
        assert_eq!(answer["refused"], false, "attempt {index}: {answer}");
    }
    assert!(
        std::fs::metadata(&marker).unwrap().file_type().is_fifo(),
        "the FIFO marker was replaced"
    );

    let Storage { vm, place } = s;
    let began = Instant::now();
    let stopped = terminate(vm);
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "shutdown with a FIFO marker took {:?}",
        began.elapsed()
    );
    let s = Storage {
        vm: stopped.start(),
        place,
    };
    let response = request(&s, APP, &alice(), "/application/head")
        .timeout(Duration::from_secs(8))
        .try_send()
        .unwrap_or_else(|problem| panic!("private operation hung after restart: {problem}"));
    assert_eq!(response.expect_status(200).json()["code"], "unavailable");
    shared_probe(&s, &shared, &writer);
    std::fs::remove_file(&marker).unwrap();
    std::fs::rename(&saved, &marker).unwrap();
    check_bytes(
        request(&s, APP, &alice(), "/application/serve"),
        b"private-data",
    );
}

#[test]
fn cleanup_with_a_fifo_marker_keeps_the_application_claimed_and_other_storage_runs() {
    let s = Storage::start();
    install_private(&s, APP);
    upload(
        request(&s, APP, &alice(), "/application/put"),
        b"private-data",
    );
    let (shared, writer) = prepare_shared(&s);
    let root = s.root();
    let marker = private_marker(&root);
    let namespace = private_namespace_with_file(&root, "private-data");
    let saved = s.place.base.join("saved-valid-cleanup-marker");
    std::fs::rename(&marker, &saved).unwrap();
    mkfifo(&marker);
    let sql = platform_sql(&s.vm);
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    admin::expire(&sql, APP);
    wait::until(
        "the expired Application claimed with a FIFO marker",
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some()
                .then_some(())
        },
    );
    let carol_api = s.vm.api_as(&carol());
    wait::rounds(6, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some(),
            "cleanup released the Application with a FIFO marker"
        );
        assert_eq!(carol_api.create_application(APP).status, 409);
        assert!(
            std::fs::metadata(&marker).unwrap().file_type().is_fifo(),
            "cleanup replaced the FIFO marker"
        );
        assert!(
            namespace.join("docs/file").exists(),
            "cleanup removed private files with a FIFO marker"
        );
        shared_probe(&s, &shared, &writer);
    });
    let Storage { vm, place } = s;
    let began = Instant::now();
    let stopped = terminate(vm);
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "shutdown while cleanup has a FIFO marker took {:?}",
        began.elapsed()
    );
    let _s = Storage {
        vm: stopped.start(),
        place,
    };
    wait::rounds(3, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                .is_some(),
            "restart with a FIFO marker released the retired Application"
        );
    });
    std::fs::remove_file(&marker).unwrap();
    std::fs::rename(&saved, &marker).unwrap();
    wait::until(
        "name released after the valid marker returns",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !namespace.exists())
            .then_some(())
        },
    );
    assert!(!namespace.exists());
}

#[test]
fn the_marker_lands_with_mode_0640_and_keeps_an_existing_targets_bytes_and_mode() {
    let s = Storage::start();
    install_private(&s, APP);
    let root = s.root();
    let marker = private_marker(&root);
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"marker-whole",
    );
    assert_eq!(put.json()["size"], "marker-whole".len());
    assert!(marker.is_file(), "the marker was not published");
    let published = std::fs::read(&marker).unwrap();
    assert!(!published.is_empty(), "the published marker is empty");
    assert_eq!(
        mode(&marker),
        0o640,
        "expected the private marker made with mode 0640, got {:o}",
        mode(&marker)
    );

    // A later private operation never replaces the marker: neither its
    // bytes nor a mode that was changed on it are touched.
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).unwrap();
    let before_bytes = std::fs::read(&marker).unwrap();
    let before = std::fs::symlink_metadata(&marker).unwrap();
    let second = upload(
        request(&s, APP, &alice(), "/application/put?key=again.txt"),
        b"again",
    );
    assert_eq!(second.json()["size"], "again".len());
    assert_eq!(std::fs::read(&marker).unwrap(), before_bytes);
    assert_eq!(mode(&marker), 0o600);
    let after = std::fs::symlink_metadata(&marker).unwrap();
    assert_eq!(after.ino(), before.ino(), "expected the marker file kept");
    assert_eq!(after.mtime(), before.mtime());
    assert_eq!(after.mtime_nsec(), before.mtime_nsec());
}

#[test]
fn marker_publication_removes_only_old_matching_partials_and_keeps_young_and_foreign_ones() {
    let s = Storage::start();
    install_private(&s, APP);
    let root = s.root();
    let folder = private_root(&root);
    std::fs::create_dir_all(&folder).unwrap();
    let stale = folder.join("..vibe-installation.0123456789abcdef.partial");
    let young = folder.join("..vibe-installation.fedcba9876543210.partial");
    let unrelated = folder.join(".other.0123456789abcdef.partial");
    let one_dot = folder.join(".vibe-installation.0123456789abcdef.partial");
    let short_tag = folder.join("..vibe-installation.0123456789abcde.partial");
    let not_hex = folder.join("..vibe-installation.0123456789abcdeg.partial");
    for path in [&stale, &young, &unrelated, &one_dot, &short_tag, &not_hex] {
        std::fs::write(path, b"half of an earlier write").unwrap();
    }
    let old = Duration::new(1_600_000_000, 123_456_789);
    let old_time = SystemTime::UNIX_EPOCH + old;
    for path in [&stale, &unrelated, &one_dot, &short_tag, &not_hex] {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(old_time).unwrap();
    }
    let stale_mtime = std::fs::symlink_metadata(&stale)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap();
    assert_eq!(
        stale_mtime, old,
        "expected the test filesystem to preserve the stale partial's timestamp exactly to nanosecond precision; set {old:?}, read back {stale_mtime:?}"
    );

    let put = upload(request(&s, APP, &bob(), "/application/put"), b"bound-data");
    assert_eq!(put.json()["size"], "bound-data".len());
    assert!(
        private_marker(&root).is_file(),
        "missing marker was not published"
    );
    assert!(!stale.exists(), "an old matching partial was not removed");
    for kept in [&young, &unrelated, &one_dot, &short_tag, &not_hex] {
        assert!(
            kept.is_file(),
            "expected {} to be kept",
            kept.file_name().unwrap().to_string_lossy()
        );
        assert_eq!(std::fs::read(kept).unwrap(), b"half of an earlier write");
    }
}

#[test]
fn marker_publication_clears_stale_temporaries_and_publishes_a_whole_marker() {
    let s = Storage::start();
    install_private(&s, APP);
    let root = s.root();
    let folder = private_root(&root);
    std::fs::create_dir_all(&folder).unwrap();
    let stale = folder.join("..vibe-installation.0123456789abcdef.partial");
    std::fs::write(&stale, b"half of an earlier marker").unwrap();
    let old = std::fs::OpenOptions::new()
        .write(true)
        .open(&stale)
        .unwrap();
    old.set_modified(SystemTime::now() - Duration::from_secs(120))
        .unwrap();
    let legacy_file = legacy_private_application(&root, "pre-marker").join("docs/file");
    std::fs::create_dir_all(legacy_file.parent().unwrap()).unwrap();
    std::fs::write(&legacy_file, b"pre-marker-bytes").unwrap();
    let put = upload(request(&s, APP, &bob(), "/application/put"), b"bound-data");
    assert_eq!(put.json()["size"], "bound-data".len());
    let marker = private_marker(&root);
    assert!(marker.is_file(), "missing marker was not published");
    let bytes = std::fs::read(&marker).unwrap();
    assert!(!bytes.is_empty(), "the published marker is empty");
    assert_ne!(
        bytes, b"half of an earlier marker",
        "the stale partial text became the marker"
    );
    assert!(!stale.exists(), "stale marker temporary was not removed");
    let leftovers: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".partial"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "partial marker temporaries remain: {leftovers:?}"
    );
    assert_eq!(
        std::fs::read(&legacy_file).unwrap(),
        b"pre-marker-bytes",
        "a pre-marker private file was changed"
    );
}

#[test]
fn a_partial_or_mismatched_marker_is_refused_without_overwriting_or_binding() {
    let s = Storage::start();
    install_private(&s, APP);
    let root = s.root();
    let folder = private_root(&root);
    std::fs::create_dir_all(&folder).unwrap();
    let marker = private_marker(&root);
    std::fs::write(&marker, b"partial-marker").unwrap();
    let before = std::fs::read(&marker).unwrap();
    let sql = platform_sql(&s.vm);
    let response = request(&s, APP, &bob(), "/application/put?key=blocked.txt")
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(b"x")
        .timeout(Duration::from_secs(8))
        .try_send()
        .unwrap_or_else(|problem| panic!("private operation hung on a partial marker: {problem}"));
    let answer = response.expect_status(200).json();
    assert_eq!(answer["code"], "unavailable", "{answer}");
    assert_eq!(answer["refused"], false, "{answer}");
    assert_eq!(
        std::fs::read(&marker).unwrap(),
        before,
        "the mismatched marker was overwritten"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("0"),
        "a mismatched marker bound the root to the installation"
    );
    std::fs::remove_file(&marker).unwrap();
    let put = upload(
        request(&s, APP, &bob(), "/application/put?key=allowed.txt"),
        b"allowed",
    );
    assert_eq!(put.json()["size"], "allowed".len());
    assert!(private_marker(&root).is_file());
    let published = std::fs::read(private_marker(&root)).unwrap();
    assert!(!published.is_empty(), "the published marker is empty");
    assert_ne!(published, before, "the partial marker text was reused");
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1")
    );
}

#[test]
fn private_operations_use_the_verified_base_while_the_root_path_is_substituted() {
    let s = Storage::start();
    install_private(&s, APP);
    let bind = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(bind.json()["size"], "private-data".len());
    let root = s.root();
    let marker = private_marker(&root);
    let saved = s.place.base.join("saved-marker-for-missing");
    std::fs::rename(&marker, &saved).unwrap();
    let response = request(&s, APP, &bob(), "/application/put?key=no-marker.txt")
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(b"x")
        .timeout(Duration::from_secs(8))
        .try_send()
        .unwrap_or_else(|problem| {
            panic!("private operation hung with the marker removed: {problem}")
        });
    let answer = response.expect_status(200).json();
    assert_eq!(answer["code"], "unavailable", "{answer}");
    assert_eq!(answer["refused"], false, "{answer}");
    assert!(!root.join("no-marker.txt").exists());
    std::fs::rename(&saved, &marker).unwrap();
    let put = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(put.json()["size"], "private-data".len());
    let namespace = private_namespace_with_file(&root, "private-data");
    let base = s.place.base.clone();
    let hold = base.join("valid-root-hold");
    let wrong = base.join("unverified-root");
    std::fs::create_dir(&wrong).unwrap();
    let done = AtomicBool::new(false);
    let barrier = Barrier::new(7);
    let storage = &s;
    std::thread::scope(|scope| {
        let swapper_barrier = &barrier;
        let swapper_done = &done;
        let root_ref = &root;
        let hold_ref = &hold;
        let wrong_ref = &wrong;
        let swapper = scope.spawn(move || {
            swapper_barrier.wait();
            for _ in 0..400 {
                if swapper_done.load(Ordering::Relaxed) {
                    break;
                }
                std::fs::rename(root_ref, hold_ref).unwrap();
                std::fs::rename(wrong_ref, root_ref).unwrap();
                wait::rounds(1, Duration::from_millis(2), |_| {});
                std::fs::rename(root_ref, wrong_ref).unwrap();
                std::fs::rename(hold_ref, root_ref).unwrap();
            }
        });
        let mut workers = Vec::new();
        for worker in 0..5 {
            let worker_barrier = &barrier;
            workers.push(scope.spawn(move || {
                worker_barrier.wait();
                for round in 0..20 {
                    let key = format!("race/{worker}/{round}");
                    let response =
                        request(storage, APP, &bob(), &format!("/application/put?key={key}"))
                            .method("POST")
                            .header("content-type", "application/octet-stream")
                            .body(b"x")
                            .timeout(Duration::from_secs(6))
                            .try_send()
                            .unwrap_or_else(|problem| {
                                panic!(
                                    "private operation {key} did not end while the root was substituted: {problem}"
                                )
                            });
                    let answer = response.expect_status(200).json();
                    if answer["code"] == "unavailable" {
                        assert_eq!(answer["refused"], false, "unavailable put: {answer}");
                    } else {
                        assert_eq!(answer["key"], key.as_str(), "put answer: {answer}");
                    }
                }
            }));
        }
        barrier.wait();
        for worker in workers {
            worker.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        swapper.join().unwrap();
    });
    assert!(root.is_dir(), "the valid root path was not restored");
    assert!(marker.is_file());
    assert!(
        namespace.join("docs/file").exists(),
        "the verified namespace disappeared"
    );
    assert_eq!(
        tree(&wrong),
        Vec::<String>::new(),
        "a private operation wrote into the unverified root"
    );
}

fn has_private_file(root: &Path, key: &str) -> bool {
    let needle = format!("/{key} (");
    tree(root).iter().any(|line| line.contains(&needle))
}

fn put_outcome(response: Result<Response, String>, key: &str, what: &str) -> (bool, Value) {
    let response = response.unwrap_or_else(|problem| panic!("{what}: {problem}"));
    let status = response.status;
    let body = response.json();
    let written = status == 200 && body["key"] == key && body.get("size").is_some();
    let unavailable = status == 200 && body["code"] == "unavailable" && body["refused"] == false;
    assert!(
        written || unavailable,
        "{what}: expected written or unavailable, got status {status} {body}"
    );
    (written, body)
}

#[test]
fn concurrent_first_binding_reserves_one_root_and_publishes_no_second_marker() {
    let s = Storage::start();
    install_private(&s, APP);
    let root = s.root();
    let base = s.place.base.clone();
    let first_root = base.join("reservation-first-root");
    let sql = platform_sql(&s.vm);
    let (first_marker, first_blocked, first, second, second_finished, root2_tree, root2_marker) =
        std::thread::scope(|scope| {
            let lock = Sql::connect(s.vm.platform().url()).unwrap();
            lock.batch("BEGIN; LOCK TABLE private_storage_root IN SHARE MODE");
            let lock_pid = lock.value("SELECT pg_backend_pid()").unwrap();
            let storage = &s;
            let first_handle = scope.spawn(move || {
                request(storage, APP, &bob(), "/application/put?key=first.txt")
                    .method("POST")
                    .header("content-type", "application/octet-stream")
                    .body(b"first-data")
                    .timeout(Duration::from_secs(20))
                    .try_send()
            });
            let first_published =
                wait::eventually_every(Duration::from_secs(10), Duration::from_millis(20), || {
                    private_marker(&root).is_file()
                });
            let first_marker = if first_published {
                Some(std::fs::read(private_marker(&root)).unwrap())
            } else {
                None
            };
            let first_blocked = if first_published {
                wait::eventually_every(Duration::from_secs(10), Duration::from_millis(20), || {
                    sql.value(&format!(
                        "SELECT 1 FROM pg_stat_activity
                          WHERE datname=current_database()
                            AND pid NOT IN (pg_backend_pid(), {lock_pid})
                            AND {lock_pid} = ANY(pg_blocking_pids(pid))"
                    ))
                    .is_some()
                })
            } else {
                false
            };
            let mut second_handle = None;
            if first_published {
                std::fs::rename(&root, &first_root).unwrap();
                std::fs::create_dir(&root).unwrap();
                second_handle = Some(scope.spawn(move || {
                    request(storage, APP, &bob(), "/application/put?key=second.txt")
                        .method("POST")
                        .header("content-type", "application/octet-stream")
                        .body(b"second-data")
                        .timeout(Duration::from_secs(20))
                        .try_send()
                }));
            }
            let second_finished = if let Some(handle) = &second_handle {
                wait::eventually_every(Duration::from_secs(5), Duration::from_millis(20), || {
                    handle.is_finished()
                })
            } else {
                false
            };
            let root2_tree = tree(&root);
            let root2_marker = private_marker(&root).exists();
            lock.batch("COMMIT");
            drop(lock);
            let first = first_handle.join().unwrap();
            let second = second_handle.map(|handle| handle.join().unwrap());
            (
                first_marker,
                first_blocked,
                first,
                second,
                second_finished,
                root2_tree,
                root2_marker,
            )
        });
    let first_marker = first_marker.expect("the first private put did not publish marker root1");
    assert!(!first_marker.is_empty());
    assert!(
        first_blocked,
        "the first binding was not blocked at INSERT on the SHARE table lock"
    );
    assert!(
        second_finished,
        "a competing first binding did not fail unavailable while the reservation was held"
    );
    assert!(
        !root2_marker,
        "the competing first binding published a marker in root2"
    );
    assert!(
        root2_tree.is_empty(),
        "the competing first binding changed root2: {root2_tree:?}"
    );
    let second = second.expect("no competing put was made");
    let (second_written, second_body) =
        put_outcome(second, "second.txt", "competing first binding");
    assert!(
        !second_written,
        "the competing first binding wrote a private file: {second_body}"
    );
    assert_eq!(second_body["code"], "unavailable", "{second_body}");
    assert_eq!(second_body["refused"], false, "{second_body}");
    let (first_written, first_body) = put_outcome(first, "first.txt", "first first binding");
    assert!(
        first_written,
        "the first binding did not write root1: {first_body}"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1"),
        "a successful private put returned before its binding row committed"
    );
    assert!(has_private_file(&first_root, "first.txt"));
    assert!(!has_private_file(&first_root, "second.txt"));
    assert!(!has_private_file(&root, "first.txt"));
    assert!(!has_private_file(&root, "second.txt"));
    assert!(!private_marker(&root).exists());

    let root2_saved = base.join("reservation-root2-saved");
    let winner_hold = base.join("reservation-winner-hold");
    std::fs::rename(&root, &root2_saved).unwrap();
    std::fs::rename(&first_root, &root).unwrap();
    assert!(private_marker(&root).is_file());
    check_bytes(
        request(&s, APP, &bob(), "/application/serve?key=first.txt"),
        b"first-data",
    );
    let accepted = upload(
        request(&s, APP, &bob(), "/application/put?key=accepted.txt"),
        b"accepted",
    );
    assert_eq!(accepted.json()["key"], "accepted.txt");

    std::fs::rename(&root, &winner_hold).unwrap();
    std::fs::rename(&root2_saved, &root).unwrap();
    let root2_before = tree(&root);
    assert!(
        root2_before.is_empty(),
        "expected empty unaccepted root2: {root2_before:?}"
    );
    let response = request(&s, APP, &bob(), "/application/put?key=unaccepted.txt")
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(b"unaccepted")
        .timeout(Duration::from_secs(10))
        .try_send()
        .unwrap_or_else(|problem| {
            panic!("private put on unaccepted root did not answer: {problem}")
        });
    let (written, body) = put_outcome(Ok(response), "unaccepted.txt", "put on unaccepted root");
    assert!(!written, "the unaccepted root was written: {body}");
    assert_eq!(body["code"], "unavailable", "{body}");
    assert_eq!(body["refused"], false, "{body}");
    assert_eq!(tree(&root), root2_before);
    assert!(!private_marker(&root).exists());

    std::fs::rename(&root, &root2_saved).unwrap();
    std::fs::rename(&winner_hold, &root).unwrap();
    check_bytes(
        request(&s, APP, &bob(), "/application/serve?key=accepted.txt"),
        b"accepted",
    );
    let owner = s.vm.api_as(&installer());
    admin::delete(&owner, APP);
    admin::expire(&sql, APP);
    wait::until(
        "cleanup deletes the accepted root's files and releases the name",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value(
                "SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='private-files')",
            )
            .is_some()
                && !has_private_file(&root, "first.txt")
                && !has_private_file(&root, "accepted.txt"))
            .then_some(())
        },
    );
    assert!(!has_private_file(&root, "first.txt"));
    assert!(!has_private_file(&root, "accepted.txt"));
    assert_eq!(tree(&root2_saved), root2_before);
}

#[test]
fn a_failed_first_binding_insert_followed_by_substitution_binds_only_the_new_root() {
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let root = s.root();
    let base = s.place.base.clone();
    sql.batch("ALTER TABLE private_storage_root ADD CONSTRAINT fixture_refuse CHECK (false)");
    let first = request(&s, APP, &bob(), "/application/put?key=failed.txt")
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(b"failed-data")
        .timeout(Duration::from_secs(15))
        .try_send();
    let (written, body) = put_outcome(first, "failed.txt", "first put with refused binding insert");
    assert!(
        !written,
        "the first put wrote a file despite a failed binding insert: {body}"
    );
    assert_eq!(body["code"], "unavailable", "{body}");
    let first_marker = private_marker(&root);
    assert!(
        first_marker.is_file(),
        "the failed first binding did not publish its marker"
    );
    let marker_a = std::fs::read(&first_marker).unwrap();
    assert!(!marker_a.is_empty());
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("0")
    );
    assert!(!has_private_file(&root, "failed.txt"));
    sql.batch("ALTER TABLE private_storage_root DROP CONSTRAINT fixture_refuse");
    let root1 = base.join("failed-first-root1");
    let root2_hold = base.join("failed-second-root-hold");
    std::fs::rename(&root, &root1).unwrap();
    std::fs::create_dir(&root).unwrap();
    let second = upload(
        request(&s, APP, &bob(), "/application/put?key=second.txt"),
        b"second-data",
    );
    assert_eq!(second.json()["key"], "second.txt");
    let second_marker = private_marker(&root);
    assert!(
        second_marker.is_file(),
        "the second root's marker is missing"
    );
    let marker_b = std::fs::read(&second_marker).unwrap();
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1")
    );
    assert!(has_private_file(&root, "second.txt"));
    assert!(!has_private_file(&root, "failed.txt"));
    assert!(!has_private_file(&root1, "failed.txt"));
    assert!(!has_private_file(&root1, "second.txt"));
    std::fs::rename(&root, &root2_hold).unwrap();
    std::fs::rename(&root1, &root).unwrap();
    let stale_tree = tree(&root);
    let stale = request(&s, APP, &bob(), "/application/put?key=stale.txt")
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(b"stale")
        .timeout(Duration::from_secs(10))
        .try_send();
    let (written, body) = put_outcome(stale, "stale.txt", "put on the stale first root");
    assert!(
        !written,
        "the stale first root's marker was accepted after the second root won: {body}"
    );
    assert_eq!(body["code"], "unavailable", "{body}");
    assert_eq!(body["refused"], false, "{body}");
    assert_eq!(
        tree(&root),
        stale_tree,
        "the stale first root was written after it lost"
    );
    assert_ne!(
        marker_a, marker_b,
        "the substituted root reused the failed first binding's marker"
    );
    std::fs::rename(&root, &root1).unwrap();
    std::fs::rename(&root2_hold, &root).unwrap();
    check_bytes(
        request(&s, APP, &bob(), "/application/serve?key=second.txt"),
        b"second-data",
    );
}

#[test]
fn a_failed_first_binding_retry_on_the_same_root_adopts_its_marker() {
    let s = Storage::start();
    install_private(&s, APP);
    let sql = platform_sql(&s.vm);
    let root = s.root();
    let base = s.place.base.clone();
    sql.batch("ALTER TABLE private_storage_root ADD CONSTRAINT fixture_refuse CHECK (false)");
    let first = request(&s, APP, &bob(), "/application/put?key=failed.txt")
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(b"failed-data")
        .timeout(Duration::from_secs(15))
        .try_send();
    let (written, body) = put_outcome(first, "failed.txt", "first put with refused binding insert");
    assert!(!written, "first put wrote despite refused insert: {body}");
    let marker = private_marker(&root);
    assert!(marker.is_file(), "the failed first binding left no marker");
    let original = std::fs::read(&marker).unwrap();
    assert!(!original.is_empty());
    let before = std::fs::metadata(&marker).unwrap();
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("0")
    );
    sql.batch("ALTER TABLE private_storage_root DROP CONSTRAINT fixture_refuse");
    let retry = upload(
        request(&s, APP, &bob(), "/application/put?key=retry.txt"),
        b"retry-data",
    );
    assert_eq!(retry.json()["key"], "retry.txt");
    let after = std::fs::metadata(&marker).unwrap();
    assert_eq!(
        std::fs::read(&marker).unwrap(),
        original,
        "retrying on the same root rewrote its marker"
    );
    assert_eq!(after.ino(), before.ino(), "retry replaced the marker file");
    assert_eq!(after.mtime(), before.mtime());
    assert_eq!(after.mtime_nsec(), before.mtime_nsec());
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1")
    );
    assert!(has_private_file(&root, "retry.txt"));
    assert!(!has_private_file(&root, "failed.txt"));
    let hold = base.join("adopted-root-hold");
    std::fs::rename(&root, &hold).unwrap();
    std::fs::create_dir(&root).unwrap();
    let empty = tree(&root);
    let other = request(&s, APP, &bob(), "/application/put?key=other.txt")
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(b"other")
        .timeout(Duration::from_secs(10))
        .try_send();
    let (written, body) = put_outcome(other, "other.txt", "put on a substituted empty root");
    assert!(
        !written,
        "a substituted empty root was accepted after binding: {body}"
    );
    assert_eq!(body["code"], "unavailable", "{body}");
    assert_eq!(body["refused"], false, "{body}");
    assert_eq!(tree(&root), empty, "the substituted empty root was written");
    assert!(
        !private_marker(&root).exists(),
        "the substituted empty root got a marker after binding"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("1")
    );
    std::fs::remove_dir(&root).unwrap();
    std::fs::rename(&hold, &root).unwrap();
    check_bytes(
        request(&s, APP, &bob(), "/application/serve?key=retry.txt"),
        b"retry-data",
    );
}

// An uncertain COMMIT of the first binding row (the insert committed but its
// reply was lost) cannot be produced deterministically without faulting the
// platform connection itself. The SHARE-lock race and the refused-insert
// substitution tests cover both identifiers winning and losing that one-row
// insert through real Postgres locks and constraints.
#[test]
fn cleanup_first_binding_reserves_and_rejects_a_competing_binding_until_original_root_restored() {
    let s = Storage::start();
    install_private(&s, APP);
    install_private(&s, OTHER);
    let sql = platform_sql(&s.vm);
    let root = s.root();
    let bind = upload(
        request(&s, APP, &bob(), "/application/put"),
        b"private-data",
    );
    assert_eq!(bind.json()["size"], "private-data".len());
    let namespace = private_namespace_with_file(&root, "private-data");
    let relative = namespace.strip_prefix(&root).unwrap().to_path_buf();
    let marker = private_marker(&root);
    assert!(marker.is_file(), "binding did not write a marker");
    let Storage { vm, place } = s;
    let stopped = kill(vm);
    std::fs::remove_file(&marker).unwrap();
    admin::revert_private_storage_step(&sql);
    let held_root = place.base.join("cleanup-pre-marker-root");
    std::fs::rename(&root, &held_root).unwrap();
    let vm = stopped.start();
    let s = Storage { vm, place };
    let owner = s.vm.api_as(&installer());
    assert!(!private_marker(&root).exists());
    assert_eq!(
        sql.value("SELECT count(*) FROM private_storage_root")
            .as_deref(),
        Some("0")
    );
    let base = s.place.base.clone();
    let first_root = base.join("cleanup-first-root");
    admin::delete(&owner, APP);
    let (cleanup_marker, cleanup_blocked, competing_finished, competing, root2_marker, root2_tree) =
        std::thread::scope(|scope| {
            let lock = Sql::connect(s.vm.platform().url()).unwrap();
            lock.batch("BEGIN; LOCK TABLE private_storage_root IN SHARE MODE");
            let lock_pid = lock.value("SELECT pg_backend_pid()").unwrap();
            std::fs::rename(&held_root, &root).unwrap();
            admin::set_expiry_in_past(&sql, APP, 1);
            let marker_published =
                wait::eventually_every(Duration::from_secs(10), Duration::from_millis(20), || {
                    private_marker(&root).is_file()
                });
            let cleanup_marker = if marker_published {
                Some(std::fs::read(private_marker(&root)).unwrap())
            } else {
                None
            };
            let cleanup_blocked = if marker_published {
                wait::eventually_every(Duration::from_secs(10), Duration::from_millis(20), || {
                    sql.value(&format!(
                        "SELECT 1 FROM pg_stat_activity
                      WHERE datname=current_database()
                        AND pid NOT IN (pg_backend_pid(), {lock_pid})
                        AND {lock_pid} = ANY(pg_blocking_pids(pid))"
                    ))
                    .is_some()
                })
            } else {
                false
            };
            let mut competing_handle = None;
            if cleanup_blocked {
                std::fs::rename(&root, &first_root).unwrap();
                std::fs::create_dir(&root).unwrap();
                let storage = &s;
                competing_handle = Some(scope.spawn(move || {
                    request(storage, OTHER, &bob(), "/application/put?key=competing.txt")
                        .method("POST")
                        .header("content-type", "application/octet-stream")
                        .body(b"competing-data")
                        .timeout(Duration::from_secs(20))
                        .try_send()
                }));
            }
            let competing_finished = if let Some(handle) = &competing_handle {
                wait::eventually_every(Duration::from_secs(5), Duration::from_millis(20), || {
                    handle.is_finished()
                })
            } else {
                false
            };
            let root2_tree = tree(&root);
            let root2_marker = private_marker(&root).exists();
            lock.batch("COMMIT");
            drop(lock);
            let competing = competing_handle.map(|handle| handle.join().unwrap());
            (
                cleanup_marker,
                cleanup_blocked,
                competing_finished,
                competing,
                root2_marker,
                root2_tree,
            )
        });
    let cleanup_marker = cleanup_marker.expect("cleanup did not publish marker root1");
    assert!(!cleanup_marker.is_empty());
    assert!(
        cleanup_blocked,
        "cleanup was not blocked at its binding INSERT on the SHARE table lock"
    );
    assert!(
        competing_finished,
        "the competing first binding did not fail unavailable while cleanup held the reservation"
    );
    let competing = competing.expect("no competing private put was started");
    assert!(
        !root2_marker,
        "the competing first binding published a marker in root2"
    );
    assert!(
        root2_tree.is_empty(),
        "the competing first binding changed root2: {root2_tree:?}"
    );
    let (competing_won, competing_body) = put_outcome(
        competing,
        "competing.txt",
        "competing cleanup first binding",
    );
    assert!(
        !competing_won,
        "the competing binding wrote a private file: {competing_body}"
    );
    assert_eq!(competing_body["code"], "unavailable", "{competing_body}");
    assert_eq!(competing_body["refused"], false, "{competing_body}");
    wait::until(
        "cleanup commits the recorded binding row after the table lock is released",
        Duration::from_secs(15),
        Duration::from_millis(20),
        || {
            assert!(
                !has_private_file(&root, "competing.txt"),
                "the competing binding wrote competing.txt"
            );
            assert_eq!(
                tree(&root),
                root2_tree,
                "the competing binding changed the nonmatching root"
            );
            assert!(
                !private_marker(&root).exists(),
                "the competing binding published a marker in root2"
            );
            (sql.value("SELECT count(*) FROM private_storage_root")
                .as_deref()
                == Some("1"))
            .then_some(())
        },
    );
    assert!(!has_private_file(&root, "competing.txt"));
    assert_eq!(tree(&root), root2_tree);
    let released =
        wait::eventually_every(Duration::from_secs(5), Duration::from_millis(50), || {
            sql.value("SELECT 1 FROM applications WHERE name='private-files'")
                .is_none()
        });
    assert!(
        !private_marker(&root).exists(),
        "cleanup wrote a marker into the nonmatching root"
    );
    assert_eq!(
        tree(&root),
        root2_tree,
        "cleanup changed the nonmatching root"
    );
    let root2_saved = base.join("cleanup-root2-saved");
    if released {
        assert!(
            !first_root.join(&relative).exists(),
            "cleanup released the Application while its original private files remained"
        );
        assert!(!has_private_file(&first_root, "private-data"));
        std::fs::rename(&root, &root2_saved).unwrap();
        std::fs::rename(&first_root, &root).unwrap();
        let accepted = upload(
            request(&s, OTHER, &bob(), "/application/put?key=accepted.txt"),
            b"accepted",
        );
        assert_eq!(accepted.json()["key"], "accepted.txt");
        assert_eq!(tree(&root2_saved), root2_tree);
    } else {
        wait::until(
            "deferred cleanup keeps the Application claimed",
            Duration::from_secs(5),
            Duration::from_millis(50),
            || {
                sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                    .is_some()
                    .then_some(())
            },
        );
        let carol_api = s.vm.api_as(&carol());
        assert_eq!(carol_api.create_application(APP).status, 409);
        assert!(
            first_root.join(&relative).join("docs/file").exists(),
            "deferred cleanup deleted the original root's private files"
        );
        wait::rounds(4, Duration::from_millis(250), |_| {
            assert!(
                sql.value("SELECT 1 FROM applications WHERE name='private-files' AND retiring")
                    .is_some(),
                "cleanup released from the nonmatching root"
            );
            assert_eq!(tree(&root), root2_tree, "nonmatching root was changed");
            assert!(
                first_root.join(&relative).join("docs/file").exists(),
                "deferred cleanup changed original root data"
            );
        });
        std::fs::rename(&root, &root2_saved).unwrap();
        std::fs::rename(&first_root, &root).unwrap();
        wait::until(
            "cleanup deletes original root data before release",
            Duration::from_secs(30),
            Duration::from_millis(50),
            || {
                let app = sql.value("SELECT 1 FROM applications WHERE name='private-files'");
                let file = root.join(&relative).exists();
                if app.is_none() && file {
                    panic!("cleanup released the Application while docs/file remained");
                }
                (app.is_none() && !file).then_some(())
            },
        );
        assert!(!root.join(&relative).exists());
        assert!(!has_private_file(&root, "private-data"));
        assert_eq!(
            tree(&root2_saved),
            root2_tree,
            "cleanup changed the nonmatching root2"
        );
        let accepted = upload(
            request(&s, OTHER, &bob(), "/application/put?key=accepted.txt"),
            b"accepted",
        );
        assert_eq!(accepted.json()["key"], "accepted.txt");
    }
}
