//! Native Git over HTTPS to an Application's hosted repository behind the
//! `walks::Site` OIDC fixture and TLS front. This is the standard-Git
//! client path, deliberately distinct from the signed-in tool's clone and
//! push path (`browser_tool_sign_in.rs`).

use std::time::Duration;

use blackbox::assert_api_error;
use blackbox::deploy::{AUTHOR, AUTHOR_EMAIL};
use blackbox::git_backup::{GitClient, MAIN, application_id};
use blackbox::records::{event, user_of};
use blackbox::sessions::{ADA, GRACE};
use blackbox::sharing::{add, user};
use blackbox::sql::Sql;
use blackbox::vm::LOG_TIMEOUT;
use blackbox::wait;
use blackbox::walks::{Site, site};
use serde_json::Value;

const APP: &str = "native-https-board";

#[test]
fn native_git_over_https_pushes_clones_and_fetches_without_keeping_a_credential() {
    let site = site();
    let credential = site.empty_application_of(ADA, APP, None);
    let vm = &site.at.vm;
    let id = application_id(&Sql::connect(vm.platform().url()).unwrap(), APP);
    let remote = format!(
        "https://{}:{}/v1/applications/{APP}/git/{id}",
        Site::host("api"),
        site.port()
    );
    assert_ne!(AUTHOR, ADA);
    assert_ne!(AUTHOR_EMAIL, ADA);
    let front = site.front.as_ref().expect("the site has a TLS front");
    let before = front.settled().len();

    let writer = GitClient::https(&site, APP, Some(credential.as_str()));
    assert_eq!(writer.remote(vm), remote);
    assert!(!remote.contains(credential.as_str()));
    writer.init();
    let first = writer.commit("first over https");
    assert_eq!(
        writer.ok(&["show", "-s", "--format=%an:%cn", "HEAD"]),
        format!("{AUTHOR}:{AUTHOR}")
    );
    assert_eq!(
        writer.ok(&["show", "-s", "--format=%ae:%ce", "HEAD"]),
        format!("{AUTHOR_EMAIL}:{AUTHOR_EMAIL}")
    );
    writer.ok(&["push", &remote, MAIN]);
    writer.tip(vm, &first);
    writer.assert_no_credential_kept(vm);

    let reader = GitClient::https(&site, APP, Some(credential.as_str()));
    reader.ok(&["clone", &remote, "repo"]);
    assert_eq!(reader.ok(&["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(reader.ok(&["rev-parse", "HEAD"]), first);
    assert_eq!(reader.ok(&["show", "HEAD:file"]), "first over https");
    assert_eq!(reader.ok(&["remote", "get-url", "origin"]), remote);
    reader.assert_no_credential_kept(vm);

    let second = writer.commit("second over https");
    assert_eq!(
        writer.ok(&["show", "-s", "--format=%an:%cn", "HEAD"]),
        format!("{AUTHOR}:{AUTHOR}")
    );
    assert_eq!(
        writer.ok(&["show", "-s", "--format=%ae:%ce", "HEAD"]),
        format!("{AUTHOR_EMAIL}:{AUTHOR_EMAIL}")
    );
    writer.ok(&["push", &remote, MAIN]);
    writer.tip(vm, &second);
    reader.ok(&["fetch", "origin", "refs/heads/main"]);
    assert_eq!(reader.ok(&["rev-parse", "FETCH_HEAD"]), second);
    assert_eq!(reader.ok(&["show", "FETCH_HEAD:file"]), "second over https");
    writer.assert_no_credential_kept(vm);
    reader.assert_no_credential_kept(vm);

    let listing = vm
        .api_request(&format!("/v1/applications/{APP}/pushes"))
        .bearer(&credential)
        .send()
        .expect_status(200)
        .json();
    assert_eq!(listing["application"], APP);
    let rows = listing["pushes"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{listing}");
    assert_eq!(rows[0]["git_commit"], second, "{listing}");
    assert_eq!(rows[0]["pushed_by"], ADA, "{listing}");
    assert_eq!(rows[1]["git_commit"], first, "{listing}");
    assert_eq!(rows[1]["pushed_by"], ADA, "{listing}");

    let lines = site.api_request_lines_since(before, "native Git over HTTPS");
    let base = format!("/v1/applications/{APP}/git/{id}");
    for expected in [
        format!("GET {base}/info/refs?service=git-receive-pack "),
        format!("POST {base}/git-receive-pack "),
        format!("GET {base}/info/refs?service=git-upload-pack "),
        format!("POST {base}/git-upload-pack "),
    ] {
        assert!(
            lines.iter().any(|line| line.starts_with(&expected)),
            "expected `{expected}` through the TLS front, saw {lines:?}\n{}",
            front.describe()
        );
    }
}

#[test]
fn native_git_over_https_refuses_a_non_contributor() {
    let site = site();
    let owner = site.empty_application_of(ADA, APP, None);
    let grace = site.credential_for(GRACE);
    let shared = site
        .at
        .vm
        .api_request(&format!("/v1/applications/{APP}/sharing"))
        .bearer(&owner)
        .method("POST")
        .json(&add(&[user(GRACE)]))
        .send();
    shared.expect_status(200);
    let vm = &site.at.vm;
    let id = application_id(&Sql::connect(vm.platform().url()).unwrap(), APP);
    let base = format!("/v1/applications/{APP}/git/{id}");
    let discovery = format!("{base}/info/refs");
    let front = site.front.as_ref().expect("the site has a TLS front");

    let owner_client = GitClient::https(&site, APP, Some(owner.as_str()));
    let remote = owner_client.remote(vm);
    owner_client.init();
    let first = owner_client.commit("first by owner");
    owner_client.ok(&["push", &remote, MAIN]);
    owner_client.tip(vm, &first);
    owner_client.assert_no_credential_kept(vm);

    let history = || {
        let answer = vm
            .api_request(&format!("/v1/applications/{APP}/pushes"))
            .bearer(&owner)
            .send();
        answer.expect_status(200);
        answer.json()
    };
    let before = history();
    let rows = before["pushes"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{before}");
    assert_eq!(rows[0]["git_commit"], first, "{before}");
    assert_eq!(rows[0]["pushed_by"], ADA, "{before}");

    let grace_discoveries = |records: &[Value]| -> Vec<Value> {
        records
            .iter()
            .filter(|record| {
                event(record) == "request"
                    && user_of(record) == Some(GRACE)
                    && record["path"] == discovery.as_str()
            })
            .cloned()
            .collect()
    };
    let check_refused = |label: &str, service: &str, command: &mut dyn FnMut()| {
        let front_before = front.settled().len();
        let log_before = grace_discoveries(&vm.records()).len();
        command();
        let context = format!("Grace's {label} over HTTPS");
        let lines = site.api_request_lines_since(front_before, &context);
        let expected = format!("GET {discovery}?service={service} ");
        assert!(
            lines.iter().any(|line| line.starts_with(&expected)),
            "{context}: expected `{expected}` through the TLS front, saw {lines:?}\n{}",
            front.describe()
        );
        for rpc in ["git-upload-pack", "git-receive-pack"] {
            let post = format!("POST {base}/{rpc} ");
            assert!(
                lines.iter().all(|line| !line.starts_with(&post)),
                "{context}: unexpected `{post}` through the TLS front, saw {lines:?}\n{}",
                front.describe()
            );
        }
        let matching = wait::until(
            format!("Grace's {label} discovery request record"),
            LOG_TIMEOUT,
            Duration::from_millis(50),
            || {
                let now = grace_discoveries(&vm.records());
                (now.len() > log_before).then_some(now)
            },
        );
        let new = matching.get(log_before..).unwrap_or_default();
        assert!(
            !new.is_empty(),
            "{context}: expected a new Grace discovery request record"
        );
        for record in new {
            assert_eq!(user_of(record), Some(GRACE), "{context}: {record}");
            assert_eq!(record["method"], "GET", "{context}: {record}");
            assert_eq!(record["path"], discovery.as_str(), "{context}: {record}");
            assert_eq!(record["status"].as_u64(), Some(403), "{context}: {record}");
        }
    };

    let writer = GitClient::https(&site, APP, Some(grace.as_str()));
    writer.init();
    writer.commit("refused over https");
    check_refused("ls-remote", "git-upload-pack", &mut || {
        writer.denied(&["ls-remote", &remote]);
    });
    check_refused("fetch", "git-upload-pack", &mut || {
        writer.denied(&["fetch", &remote, "refs/heads/main"]);
    });
    check_refused("push --force", "git-receive-pack", &mut || {
        writer.denied(&["push", "--force", &remote, MAIN]);
    });
    writer.assert_no_credential_kept(vm);

    let reader = GitClient::https(&site, APP, Some(grace.as_str()));
    check_refused("clone", "git-upload-pack", &mut || {
        reader.denied(&["clone", &remote, "repo"]);
    });
    assert!(
        !reader.repo().exists(),
        "a refused clone left a local repository"
    );

    let discovery_answer = vm
        .api_request(&format!("{discovery}?service=git-upload-pack"))
        .bearer(&grace)
        .send();
    assert_api_error(&discovery_answer, 403, "not-a-contributor");
    reader.assert_no_credential_kept(vm);

    assert_eq!(
        owner_client.ok(&["ls-remote", &remote, "refs/heads/main"]),
        format!("{first}\trefs/heads/main"),
        "a refused non-Contributor push changed the hosted refs"
    );
    let after = history();
    assert_eq!(
        after, before,
        "a refused non-Contributor action changed the push history"
    );
}
