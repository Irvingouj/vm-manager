//! Private files (#178): one SDK project, installed and run locally.
use std::os::unix::fs::symlink;
use std::time::Duration;

use blackbox::admin::{disable_ok, enable_ok};
use blackbox::body::{Framing, Raw};
use blackbox::dev::Dev;
use blackbox::http::{Request, Response, form_encode};
use blackbox::local::{
    BUILDER, Local, OUTSIDER, builder_user, dev_json, local_project, write_dev_json,
};
use blackbox::logs::{from_to, go_back};
use blackbox::people::{alice, bob, installer};
use blackbox::sdk::{SDK_REQUEST_TIMEOUT, built, version_body_of};
use blackbox::storage::{
    CHUNK_BOUND, FILE_BOUND, FILE_WRITERS, MARKETING, Place, Storage, kill, tree,
    version_body_with_kinds,
};
use blackbox::{User, VmOptions};
use serde_json::{Value, json};

const APP: &str = "private-files";
const OTHER: &str = "other-files";
const SCOPES: [&str; 2] = ["application", "user"];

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

fn audit(s: &Storage, response: &Response, scope: &str, operation: &str, outcome: &str) {
    let entry = s.entry_of(response);
    assert_eq!(entry["actor"], scope, "{entry}");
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
fn round_trip(scope: &str, build: impl Fn(&str) -> Request, log: impl Fn(&Response, &str, &str)) {
    let call = |action: &str| build(&format!("/{scope}/{action}"));
    let mut bytes = format!("private-payload-{scope}-{}", "x".repeat(CHUNK_BOUND));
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
    for scope in SCOPES {
        round_trip(scope, call, |r, op, outcome| {
            audit(&s, r, scope, op, outcome)
        });
        for key in ["../escape", ".vibe-resource", &"a".repeat(256)] {
            let response = upload(
                call(&format!("/{scope}/put?key={}", form_encode(key))),
                b"x",
            );
            assert_eq!(response.json()["code"], "invalid-key");
            audit(&s, &response, scope, "put", "failed");
        }
        // One byte over the file bound, declared only. No body bytes sent even while red.
        let mut raw = Raw::connect(s.vm.address());
        raw.send_head(
            "POST",
            &format!("/{scope}/put"),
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
        call(&format!("/{scope}/serve")).send().expect_status(404);
    }
    assert_eq!(
        s.admin().list_resources().expect_status(200).json()["resources"],
        json!([])
    );

    // Find the namespace through the documented on-disk key, without assuming
    // any spelling of the reserved directory or encoding of the User id.
    let marker = b"private-payload";
    assert_eq!(
        upload(call("/user/put"), marker).json()["size"],
        marker.len()
    );
    let paths = tree(&s.root());
    let files: Vec<_> = paths
        .iter()
        .filter_map(|p| p.split_once("/docs/file (").map(|(dir, _)| dir))
        .collect();
    let [dir] = files.as_slice() else {
        panic!("expected one private file under the root: {paths:?}")
    };
    let namespace = s.root().join(dir);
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
        let req = call(&format!("/user/{action}?key=trap"));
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
fn same_key_across_users_applications_versions_and_shared_storage() {
    let project = built(APP);
    let s = Storage::start();
    install_private(&s, APP);
    install_private(&s, OTHER);
    let api = s.vm.api_as(&installer());
    for app in [APP, OTHER] {
        let a = |path: &str| request(&s, app, &alice(), path);
        let b = |path: &str| request(&s, app, &bob(), path);
        for (scope, owner, value) in [
            ("user", alice(), "alice"),
            ("application", alice(), "team"),
            ("user", bob(), "bob"),
        ] {
            request(&s, app, &owner, &format!("/{scope}/serve"))
                .send()
                .expect_status(404);
            let payload = format!("{app}-{value}");
            assert_eq!(
                upload(
                    request(&s, app, &owner, &format!("/{scope}/put")),
                    payload.as_bytes()
                )
                .json()["size"],
                payload.len()
            );
            let key = format!("z-{app}-{value}");
            assert_eq!(
                upload(
                    request(&s, app, &owner, &format!("/{scope}/put?key={key}")),
                    b"extra"
                )
                .json()["key"],
                key
            );
        }
        let team = b("/application/serve").send();
        assert_eq!(
            team.expect_status(200).body(),
            format!("{app}-team").as_bytes()
        );
        let entry = s.entry_of(&team);
        assert_eq!(entry["user"], "bob", "{entry}");
        assert_eq!(entry["actor"], "application", "{entry}");
        assert_eq!(entry["application"], app, "{entry}");
        for (scope, value) in [("user", "alice"), ("application", "team")] {
            let first = a(&format!("/{scope}/list?limit=1"))
                .send()
                .expect_status(200)
                .json();
            assert_eq!(first["keys"], json!(["docs/file"]), "{first}");
            let cursor = form_encode(first["cursor"].as_str().unwrap());
            let next = format!("/{scope}/list?limit=1&cursor={cursor}");
            let page = a(&next).send().expect_status(200).json();
            assert_eq!(
                page,
                json!({"keys":[format!("z-{app}-{value}")],"folders":[],"cursor":null})
            );
            let other_scope = if scope == "user" {
                "application"
            } else {
                "user"
            };
            let wrong = a(&format!("/{other_scope}/list?limit=1&cursor={cursor}")).send();
            assert_eq!(wrong.expect_status(200).json()["code"], "malformed");
            let as_bob = b(&next).send().expect_status(200).json();
            if scope == "user" {
                assert_eq!(as_bob["code"], "malformed");
            } else {
                assert_eq!(as_bob, page);
            }
            let other_app = if app == APP { OTHER } else { APP };
            assert_eq!(
                request(&s, other_app, &alice(), &next)
                    .send()
                    .expect_status(200)
                    .json()["code"],
                "malformed"
            );
        }
    }
    s.register(MARKETING);
    s.grant(MARKETING, FILE_WRITERS, "write");
    let grants = s.admin().list_grants(MARKETING).expect_status(200).json();
    let writer = alice().in_groups(&[FILE_WRITERS]);
    let shared = |user: &User, action: &str| request(&s, APP, user, &format!("/shared/{action}"));
    assert_eq!(
        shared(&writer, "head").send().expect_status(200).json()["code"],
        "not-declared"
    );
    let second = version_body_of(&project);
    api.send_version_verified(APP, &second).expect_status(201);
    assert_eq!(upload(shared(&writer, "put"), b"shared").json()["size"], 6);
    check_bytes(
        request(&s, APP, &writer, "/user/serve"),
        b"private-files-alice",
    );
    for action in ["serve", "delete"] {
        let denied = shared(&bob(), action).send().expect_status(200).json();
        assert_eq!(denied["code"], "no-grant", "{denied}");
        assert_eq!(denied["refused"], true);
    }
    request(&s, APP, &alice(), "/user/delete")
        .send()
        .expect_status(204);
    request(&s, APP, &alice(), "/user/serve")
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
            request(&s, app, &bob(), "/user/serve"),
            format!("{app}-bob").as_bytes(),
        );
        check_bytes(
            request(&s, app, &alice(), "/application/serve"),
            format!("{app}-team").as_bytes(),
        );
    }
    request(&s, APP, &alice(), "/user/serve")
        .send()
        .expect_status(404);
    check_bytes(
        request(&s, OTHER, &alice(), "/user/serve"),
        b"other-files-alice",
    );
    request(&s, APP, &bob(), "/application/delete")
        .send()
        .expect_status(204);
    request(&s, APP, &alice(), "/application/serve")
        .send()
        .expect_status(404);
    check_bytes(
        request(&s, APP, &bob(), "/user/serve"),
        b"private-files-bob",
    );
    check_bytes(
        request(&s, OTHER, &bob(), "/application/serve"),
        b"other-files-team",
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
        for scope in SCOPES {
            let req = |action: &str| request(&s, APP, &alice(), &format!("/{scope}/{action}"));
            for response in [upload(req("put"), b"no fallback"), req("head").send()] {
                let answer = response.expect_status(200).json();
                assert_eq!(answer["code"], "unavailable", "{answer}");
                assert_eq!(answer["refused"], false);
            }
            check_bytes(req("ping"), b"alice");
        }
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
    for scope in SCOPES {
        round_trip(scope, build, |_, _, _| {});
        assert_eq!(
            upload(build(&format!("/{scope}/put")), scope.as_bytes()).json()["size"],
            scope.len()
        );
    }
    browser.choose(BUILDER);
    assert_eq!(
        browser.get("/both/snapshot").expect_status(200).json(),
        json!({"application":"application","user":null})
    );
    dev.stop("INT").expect_code(0);
    let snapshot = || local.request_ok(&project.dir, "/both/snapshot", OUTSIDER, &[]);
    assert_eq!(
        snapshot().json(),
        json!({"application":"application","user":"user"})
    );
    local.reset(&project.dir, &[]).ok_json();
    assert_eq!(snapshot().json(), json!({"application":null,"user":null}));
}
