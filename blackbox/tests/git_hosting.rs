//! Hosted source through the signed-in tool. Each checkout has its own Git
//! database. TempProject supplies the SDK dependencies from the npm workspace.

use std::fs;
use std::path::Path;

use blackbox::deploy::{
    AUTHOR, BUILDERS, DEPLOY_TIMEOUT, DataLossAtDeploy, Deployed, commit_all, deploy_args,
    deploy_project, git, git_binary, git_ok, hand_written, head, init_repository, notes_project,
    signed_in, source_flags, source_target, toplevel, versions_of,
};
use blackbox::own_database::{Migration, OwnDatabase, version_body_with_migrations};
use blackbox::own_tls::is_rfc3339;
use blackbox::people::{alice, dana};
use blackbox::project::{manifest_ts, write_checked};
use blackbox::sdk::TempProject;
use blackbox::sharing::{add, contributors_ok, remove, share_ok, user};
use blackbox::tool::{Machine, Run, set_mode, signed_in_as, windows_in};
use blackbox::vm::vm;
use blackbox::{Vm, assert_api_error};
use serde_json::{Value, json};

const APP: &str = "hosted-board";
const UPLOAD: &str = "--allow-source-upload";
const LOSS: &str = "--allow-data-loss";

// A transparent PATH shim observes even short-lived Git invocations. Keep
// its trace on the disposable machine, outside every project and clone.
fn run(machine: &Machine, args: &[&str]) -> Run {
    let bin = machine.root().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let shim = bin.join("git");
    fs::write(
        &shim,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"${0%/*}/args\"\nexec \"${0%/*}/real-git\" \"$@\"\n",
    )
    .unwrap();
    set_mode(&shim, 0o700);
    let real = bin.join("real-git");
    if !real.exists() {
        std::os::unix::fs::symlink(git_binary(), real).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    machine.run_into_files(
        args,
        &[
            ("PATH", &path),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ],
        DEPLOY_TIMEOUT,
    )
}

fn deploy(machine: &Machine, dir: &Path, extra: &[&str]) -> Run {
    run(machine, &deploy_args(dir.to_str().unwrap(), extra))
}

fn push(machine: &Machine, dir: &Path, extra: &[&str]) -> Run {
    let mut args = vec!["push", APP, "--project", dir.to_str().unwrap(), "--json"];
    args.extend_from_slice(extra);
    run(machine, &args)
}

fn approved_deploy(machine: &Machine, dir: &Path) -> Run {
    deploy(
        machine,
        dir,
        &source_flags(&source_target(machine, dir, None, &[])),
    )
}

fn approved_push(machine: &Machine, dir: &Path) -> Run {
    push(
        machine,
        dir,
        &source_flags(&source_target(machine, dir, Some(APP), &[])),
    )
}

fn clone_into(machine: &Machine, dir: &Path) -> Run {
    run(machine, &["clone", APP, dir.to_str().unwrap(), "--json"])
}

fn pushes(machine: &Machine) -> Run {
    run(machine, &["pushes", APP, "--json"])
}

fn published(run: &Run, commit: &str) {
    let body = run.ok_json();
    assert_eq!(body["application"], APP);
    assert_eq!(body["git_commit"], commit);
}

fn checkout(machine: &Machine, dir: &Path, commit: &str) -> Run {
    let cloned = clone_into(machine, dir);
    published(&cloned, commit);
    assert_eq!(toplevel(dir), dir.canonicalize().unwrap());
    assert_eq!(head(dir), commit);
    assert!(git_ok(dir, &["status", "--porcelain"]).is_empty());
    cloned
}

fn history(machine: &Machine, expected: &[(&str, &str)]) -> Value {
    let body = pushes(machine).ok_json();
    let rows = body["pushes"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len());
    let entries: Vec<_> = rows
        .iter()
        .zip(expected)
        .map(|(row, (commit, who))| {
            let at = row["pushed_at"].as_str().unwrap();
            assert!(is_rfc3339(at));
            json!({"git_commit":commit, "pushed_by":who, "pushed_at":at})
        })
        .collect();
    let id = body["application_id"].as_i64().unwrap();
    assert!(id > 0);
    let url = format!(
        "https://api.{}/v1/applications/{APP}/git/{id}",
        blackbox::DOMAIN
    );
    assert_eq!(
        body,
        json!({"application":APP, "application_id":id, "git_url":url, "pushes":entries})
    );
    body
}

fn no_credential(vm: &Vm, machine: &Machine, dir: &Path, runs: &[&Run]) {
    let credential = machine.kept_credential(vm);
    let mut texts: Vec<_> = runs.iter().flat_map(|run| run.texts()).collect();
    let args = fs::read_to_string(machine.root().join("bin/args")).unwrap();
    assert!(!args.is_empty(), "expected to observe Git arguments");
    texts.extend([
        ("Git arguments".into(), args),
        (
            "Git config".into(),
            git_ok(dir, &["config", "--local", "--list"]),
        ),
        ("remote URLs".into(), git_ok(dir, &["remote", "-v"])),
        ("platform log".into(), format!("{:?}", vm.lines())),
    ]);
    let leaks = windows_in(&texts, &credential);
    assert!(leaks.is_empty(), "{leaks:?}");
}

#[test]
fn another_contributor_clones_pushes_then_deploys_and_versions_survive_restart() {
    let vm = vm();
    let owner = signed_in(&vm);
    let project = deploy_project("hosted-first", APP);
    let first = head(&project.dir);
    let initial = approved_deploy(&owner, &project.dir);
    assert_eq!(Deployed::of(&initial).git_commit, first);
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    contributors_ok(&api, &vm, APP, &add(&[user("alice")]));

    let other = signed_in_as(&vm, &alice().in_groups(&[BUILDERS]));
    let second = TempProject::new("hosted-second");
    let dir = second.path("checkout");
    let cloned = checkout(&other, &dir, &first);
    fs::write(dir.join("README.md"), "Pushed only\n").unwrap();
    let middle = commit_all(&dir, "Documentation");
    assert_eq!(
        git_ok(&dir, &["show", "-s", "--format=%an:%cn", "HEAD"]).trim(),
        format!("{AUTHOR}:{AUTHOR}")
    );
    let pushed = approved_push(&other, &dir);
    published(&pushed, &middle);
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));
    let preview = owner.root().join("preview");
    checkout(&owner, &preview, &middle);
    assert_eq!(
        fs::read_to_string(preview.join("README.md")).unwrap(),
        "Pushed only\n"
    );

    fs::write(dir.join("README.md"), "Deployed\n").unwrap();
    let last = commit_all(&dir, "Release");
    let release = approved_deploy(&other, &dir);
    let deployed = Deployed::of(&release);
    assert_eq!(deployed.version, 2);
    assert_eq!(deployed.git_commit, last);
    let expected = [
        (last.as_str(), "alice"),
        (middle.as_str(), "alice"),
        (first.as_str(), "dana"),
    ];
    let before = history(&other, &expected);
    let listing = pushes(&other);
    no_credential(&vm, &other, &dir, &[&cloned, &pushed, &release, &listing]);
    no_credential(&vm, &owner, &project.dir, &[&initial]);

    drop(project);
    drop(second);
    drop(owner);
    let restarted = vm.restart();
    let fresh = signed_in(&restarted);
    assert_eq!(history(&fresh, &expected), before);
    let restored = fresh.root().join("after");
    checkout(&fresh, &restored, &last);
    let versions = restarted
        .api_as(&dana().in_groups(&[BUILDERS]))
        .versions(APP);
    assert_eq!(versions.len(), 2);
    for (version, commit) in versions.iter().zip([&first, &last]) {
        assert_eq!(version["git_commit"], json!(commit));
        git_ok(
            &restored,
            &["cat-file", "-e", &format!("{commit}^{{commit}}")],
        );
    }
    assert_eq!(
        git_ok(&restored, &["rev-list", "HEAD"]),
        format!("{last}\n{middle}\n{first}\n")
    );
    git_ok(&restored, &["fsck", "--full"]);
}

fn refused(machine: &Machine, repo: &Path, code: i32, reason: &str) {
    let dest = machine.root().join("denied");
    clone_into(machine, &dest).json_error(code, reason);
    assert!(!dest.join(".git").exists());
    assert!(!dest.join("manifest.ts").exists());
    pushes(machine).json_error(code, reason);
    push(machine, repo, &[UPLOAD]).json_error(code, reason);
}

#[test]
fn unsigned_commands_require_sign_in() {
    let project = deploy_project("hosted-unsigned", APP);
    refused(&Machine::new(), &project.dir, 4, "not-signed-in");
}

#[test]
fn sharing_and_revocation_deny_source_even_with_a_previous_checkout() {
    let vm = vm();
    let owner = signed_in(&vm);
    let project = deploy_project("hosted-access", APP);
    let first = Deployed::of(&approved_deploy(&owner, &project.dir)).git_commit;
    let before = history(&owner, &[(&first, "dana")]);
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let member = [user("alice")];
    share_ok(&api, &vm, APP, &add(&member));
    let other = signed_in_as(&vm, &alice());
    project.write("private.txt", "Shared only");
    commit_all(&project.dir, "Refused change");
    refused(&other, &project.dir, 3, "not-a-contributor");
    contributors_ok(&api, &vm, APP, &add(&member));
    let dir = other.root().join("allowed");
    checkout(&other, &dir, &first);
    assert_eq!(history(&other, &[(&first, "dana")]), before);
    fs::write(dir.join("private.txt"), "Revoked").unwrap();
    commit_all(&dir, "After revocation");
    let prior = source_target(&other, &dir, Some(APP), &[]);
    contributors_ok(&api, &vm, APP, &remove(&member));
    refused(&other, &dir, 3, "not-a-contributor");
    push(&other, &dir, &source_flags(&prior)).json_error(3, "not-a-contributor");
    assert_eq!(history(&owner, &[(&first, "dana")]), before);
    checkout(&owner, &owner.root().join("still-first"), &first);
}

fn asks_for_source(run: &Run) -> String {
    run.json_error(3, "source-upload-confirmation-required");
    let words = run.json()["error"].to_string().to_lowercase();
    for term in [
        APP,
        "repositor",
        "histor",
        "delet",
        "contributor",
        "ask",
        "builder",
        UPLOAD,
        "--confirm-source",
        blackbox::DOMAIN,
        "dana",
    ] {
        assert!(words.contains(term), "missing {term} in {words}");
    }
    assert!(words.contains("whole") || words.contains("entire"));
    assert!(words.contains("reachable") || words.contains("ancestor"));
    let reply = run.json();
    let target = reply["error"]["confirmation"].as_str().unwrap();
    assert!(!target.is_empty());
    target.to_owned()
}

#[test]
fn upload_flag_alone_cannot_create_an_application() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("missing-create-target", APP);
    let run = deploy(&machine, &project.dir, &[UPLOAD]);
    vm.api_as(&dana()).get_application(APP).expect_status(404);
    assert!(asks_for_source(&run).starts_with("create-"));
}

#[test]
fn upload_flag_alone_cannot_publish_to_an_existing_application() {
    let vm = vm();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let machine = signed_in(&vm);
    let project = deploy_project("missing-existing-target", APP);
    let pushed = push(&machine, &project.dir, &[UPLOAD]);
    let deployed = deploy(&machine, &project.dir, &[UPLOAD]);
    assert!(owner.versions(APP).is_empty());
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json()["pushes"],
        json!([])
    );
    for run in [pushed, deployed] {
        assert!(!asks_for_source(&run).starts_with("create-"));
    }
}

#[test]
fn root_deploy_and_push_each_need_explicit_source_consent() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("hosted-consent", APP);
    let request = deploy(&machine, &project.dir, &[]);
    let create = asks_for_source(&request);
    assert!(create.starts_with("create-"));
    let message = request.json()["error"]["message"]
        .as_str()
        .unwrap()
        .to_lowercase();
    assert!(message.contains("creat") && message.contains(&head(&project.dir)));
    assert_eq!(
        asks_for_source(&deploy(&machine, &project.dir, &[UPLOAD])),
        create
    );
    assert_eq!(
        asks_for_source(&deploy(
            &machine,
            &project.dir,
            &["--confirm-source", &create]
        )),
        create
    );
    assert_eq!(source_target(&machine, &project.dir, None, &[]), create);
    asks_for_source(&deploy(&machine, &project.dir, &[LOSS]));
    assert_eq!(vm.api_as(&dana()).get_application(APP).status, 404);
    let first = Deployed::of(&deploy(&machine, &project.dir, &source_flags(&create))).git_commit;
    let existing = asks_for_source(&deploy(&machine, &project.dir, &source_flags(&create)));
    assert!(!existing.starts_with("create-"));
    let ask = push(&machine, &project.dir, &[UPLOAD]);
    let old = asks_for_source(&ask);
    assert!(ask.stdout.contains(&first));
    assert_eq!(
        asks_for_source(&push(&machine, &project.dir, &["--confirm-source", &old])),
        old
    );
    project.write("private.txt", "Do not send yet");
    commit_all(&project.dir, "New work");
    let next = asks_for_source(&push(&machine, &project.dir, &[]));
    assert_ne!(next, old);
    assert_eq!(
        asks_for_source(&push(&machine, &project.dir, &source_flags(&old))),
        next
    );
    let updated = asks_for_source(&deploy(&machine, &project.dir, &[]));
    assert_ne!(existing, updated);
    assert_eq!(
        asks_for_source(&deploy(&machine, &project.dir, &source_flags(&existing))),
        updated
    );
    history(&machine, &[(&first, "dana")]);
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));
    checkout(&machine, &machine.root().join("before-consent"), &first);
}

#[test]
fn hosted_consent_identifies_the_installation_user_and_application_even_for_plain_git() {
    let first = vm();
    let second = vm();
    let create = |site: &Vm| {
        site.api_as(&dana().in_groups(&[BUILDERS]))
            .create_application(APP)
            .expect_status(201)
            .json()["application_id"]
            .clone()
    };
    assert_eq!(create(&first), create(&second));
    let owner = first.api_as(&dana().in_groups(&[BUILDERS]));
    contributors_ok(&owner, &first, APP, &add(&[user("alice")]));
    owner.create_application("sibling").expect_status(201);
    let project = TempProject::new("plain-source");
    let dir = &project.dir;
    init_repository(dir);
    let commit = commit_all(dir, "plain repository");
    let machine = signed_in(&first);
    let target = source_target(&machine, dir, Some(APP), &[]);
    let flags = source_flags(&target);
    let sibling = source_target(&machine, dir, Some("sibling"), &[]);
    assert_ne!(target, sibling);
    assert_eq!(
        asks_for_source(&push(&machine, dir, &source_flags(&sibling))),
        target
    );
    for other in [
        signed_in(&second),
        signed_in_as(&first, &alice().in_groups(&[BUILDERS])),
    ] {
        let correct = source_target(&other, dir, Some(APP), &[]);
        assert_ne!(target, correct);
        let denied = push(&other, dir, &flags);
        denied.json_error(3, "source-upload-confirmation-required");
        assert_eq!(denied.json()["error"]["confirmation"], correct);
        history(&other, &[]);
    }
    history(&machine, &[]);
    published(&push(&machine, dir, &flags), &commit);
    history(&machine, &[(&commit, "dana")]);
}

#[test]
fn existing_approval_survives_restore_but_cannot_create_or_publish_to_a_replacement() {
    use blackbox::admin;
    use std::time::Duration;
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let machine = signed_in(&vm);
    let project = deploy_project("target-lifetime", APP);
    let dir = &project.dir;
    let original = source_target(&machine, dir, None, &[]);
    let flags = source_flags(&original);
    admin::delete(&owner, APP);
    admin::restore(&vm, APP);
    deploy(&machine, dir, &flags).ok_json();
    commit_all(dir, "private change");
    let old = source_target(&machine, dir, None, &[]);
    let push_target = source_target(&machine, dir, Some(APP), &[]);
    admin::delete(&owner, APP);
    let vm = admin::restart_after_expiry(vm, APP);
    let sql = admin::platform_sql(&vm);
    blackbox::wait::until(
        "Application name released",
        Duration::from_secs(30),
        Duration::from_millis(150),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='hosted-board'")
                .is_none()
                .then_some(())
        },
    );
    let machine = signed_in(&vm);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let create = asks_for_source(&deploy(&machine, dir, &source_flags(&old)));
    assert!(create.starts_with("create-"));
    owner.get_application(APP).expect_status(404);
    owner.create_application(APP).expect_status(201);
    let replacement = source_target(&machine, dir, None, &[]);
    assert_ne!(old, replacement);
    for stale in [&old, &create] {
        assert_eq!(
            asks_for_source(&deploy(&machine, dir, &source_flags(stale))),
            replacement
        );
    }
    assert_ne!(
        asks_for_source(&push(&machine, dir, &source_flags(&push_target))),
        push_target
    );
    history(&machine, &[]);
    assert!(owner.versions(APP).is_empty());
}

#[test]
fn recreated_project_has_a_distinct_upload_target_and_no_previous_receipts() {
    use blackbox::admin;
    let vm = admin::start();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let target = |vm: &Vm| {
        vm.api_as(&dana().in_groups(&[BUILDERS]))
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json()
    };
    let empty = target(&vm);
    let project = deploy_project("receipt-lifetime", APP);
    approved_deploy(&signed_in(&vm), &project.dir).ok_json();
    let version = owner.get_version(APP, 1).expect_status(200).json();
    let mut body = version_body_with_migrations(
        &blackbox::fixture_bundle(blackbox::sharing::TRACED),
        &[],
        &[],
    );
    body["git_commit"] = version["git_commit"].clone();
    body["application_id"] = empty["application_id"].clone();
    assert_eq!(version["source"]["application_id"], body["application_id"]);
    body["hosted_receipt"] = version["source"]["receipt"].clone();
    assert!(body["hosted_receipt"].is_string());
    admin::delete(&owner, APP);
    admin::restore(&vm, APP);
    owner.send_version_raw(APP, &body).expect_status(201);
    admin::delete(&owner, APP);
    let vm = admin::restart_after_expiry(vm, APP);
    let current = vm.api_as(&dana().in_groups(&[BUILDERS]));
    admin::create_when_free(|| current.create_application(APP));
    let new_empty = target(&vm);
    let check = || {
        assert!((400..500).contains(&current.send_version_raw(APP, &body).status));
        assert!(current.versions(APP).is_empty());
    };
    check();
    approved_push(&signed_in(&vm), &project.dir).ok_json();
    check();
    assert_ne!(
        empty, new_empty,
        "the CLI cannot distinguish the two empty targets"
    );
}

#[test]
fn the_receipt_matches_the_application_commit_and_user_before_migrations() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("hosted-receipt", APP);
    let first = Deployed::of(&approved_deploy(&machine, &project.dir)).git_commit;
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let other = vm.api_as(&alice().in_groups(&[BUILDERS]));
    let initial = owner.get_version(APP, 1).expect_status(200).json();
    let source = &initial["source"];
    assert_eq!(source["status"], "hosted");
    let receipt = source["receipt"].as_str().unwrap();
    assert!(!receipt.is_empty());
    assert_eq!(owner.versions(APP)[0]["source"], *source);
    contributors_ok(&owner, &vm, APP, &add(&[user("alice")]));
    let sibling = "receipt-sibling";
    owner.create_application(sibling).expect_status(201);
    project.write("README.md", "another pushed commit");
    let second = commit_all(&project.dir, "second");
    published(&approved_push(&machine, &project.dir), &second);
    let migration = Migration::new(
        "0000_receipt",
        &["CREATE TABLE receipt_check (id integer PRIMARY KEY);"],
    );
    let mut body = version_body_with_migrations(
        &blackbox::fixture_bundle(blackbox::sharing::TRACED),
        &[],
        &[migration],
    );
    let invented = "0".repeat(receipt.len());
    assert_ne!(receipt, invented);
    for (caller, app, commit, presented) in [
        (&other, APP, &first, receipt),
        (&owner, APP, &second, receipt),
        (&owner, sibling, &first, receipt),
        (&owner, APP, &first, invented.as_str()),
    ] {
        body["application_id"] = owner.application(app)["application_id"].clone();
        body["git_commit"] = json!(commit);
        body["hosted_receipt"] = json!(presented);
        let refused = caller.send_version_raw(app, &body);
        assert_api_error(&refused, 404, "no-source");
        assert!(
            OwnDatabase::find(vm.platform(), app).is_none_or(|db| !db.has_table("receipt_check"))
        );
    }
    assert!(owner.versions(sibling).is_empty());
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));

    // A legacy body omitting both source fields is refused before load and
    // before migrations (#202): no new Version, no `unverified` version,
    // and the own database is untouched.
    body.as_object_mut().unwrap().remove("hosted_receipt");
    body.as_object_mut().unwrap().remove("application_id");
    let refused = owner.send_version_raw(APP, &body);
    assert_api_error(&refused, 400, "malformed");
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));
    assert!(OwnDatabase::find(vm.platform(), APP).is_none_or(|db| !db.has_table("receipt_check")));
    let versions = owner.versions(APP);
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0]["source"], *source);
    assert_eq!(versions[0]["git_commit"], first);
    assert_eq!(
        owner.get_version(APP, 1).expect_status(200).json()["source"],
        *source
    );
}

#[test]
fn clone_by_commit_selects_the_requested_tree_and_local_git_settings_cannot_redirect_a_push() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("hosted-settings", APP);
    let first = Deployed::of(&approved_deploy(&machine, &project.dir)).git_commit;
    // This listener only counts attempted connections. It has no Git server,
    // credential helper, executable hook or connection to any other host.
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let inert = format!("http://{}/unused", trap.local_addr().unwrap());
    for (key, value) in [
        ("remote.origin.url", inert.as_str()),
        ("remote.origin.pushurl", inert.as_str()),
        ("protocol.http.allow", "never"),
        ("http.proxy", inert.as_str()),
        ("core.hooksPath", "missing-inert-directory"),
    ] {
        git_ok(&project.dir, &["config", "--local", key, value]);
    }
    git_ok(
        &project.dir,
        &[
            "config",
            "--local",
            &format!("url.{inert}.insteadOf"),
            "http://",
        ],
    );
    project.write("later.txt", "absent at the earlier tip");
    let last = commit_all(&project.dir, "later");
    published(&approved_push(&machine, &project.dir), &last);
    assert_eq!(
        trap.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        git_ok(&project.dir, &["config", "--local", "remote.origin.url"]).trim(),
        inert
    );
    let restarted = vm.restart();
    let fresh = signed_in(&restarted);
    let target = fresh.root().join("earlier");
    let selected = run(
        &fresh,
        &[
            "clone",
            APP,
            target.to_str().unwrap(),
            "--commit",
            &first,
            "--json",
        ],
    );
    published(&selected, &first);
    assert_eq!(head(&target), first);
    assert!(!target.join("later.txt").exists());
    checkout(&fresh, &fresh.root().join("latest"), &last);
}

#[test]
fn data_loss_comes_first_and_a_later_migration_failure_keeps_the_consented_push() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = notes_project(&machine, "hosted-loss", APP);
    let first = Deployed::of(&approved_deploy(&machine, &project.dir)).git_commit;
    hand_written(&machine, &project, "empty_notes", "TRUNCATE \"notes\";\n");
    let next = commit_all(&project.dir, "Truncate notes");
    DataLossAtDeploy::of(&deploy(&machine, &project.dir, &[]));
    DataLossAtDeploy::of(&approved_deploy(&machine, &project.dir));
    asks_for_source(&deploy(&machine, &project.dir, &[LOSS]));
    history(&machine, &[(&first, "dana")]);
    checkout(&machine, &machine.root().join("before"), &first);
    deploy(
        &machine,
        &project.dir,
        &[
            LOSS,
            UPLOAD,
            "--confirm-source",
            &source_target(&machine, &project.dir, None, &[]),
        ],
    )
    .json_error(1, "migration-failed");
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));
    history(&machine, &[(&next, "dana"), (&first, "dana")]);
    checkout(&machine, &machine.root().join("after"), &next);
}

#[test]
fn nested_subdirectory_is_refused_before_consent_and_sends_no_history() {
    let vm = vm();
    let machine = signed_in(&vm);
    let root = TempProject::new("hosted-nested");
    let app = root.path("app");
    write_checked(&app);
    root.write("app/manifest.ts", &manifest_ts(APP, "{}"));
    root.write("outside.txt", "Other project\n");
    root.write("deleted.txt", "Earlier contents\n");
    init_repository(&root.dir);
    commit_all(&root.dir, "Original tree");
    fs::remove_file(root.path("deleted.txt")).unwrap();
    let selected = commit_all(&root.dir, "Remove old file");
    git_ok(&root.dir, &["switch", "--orphan", "unrelated"]);
    root.write("unrelated.txt", "Other branch only\n");
    let unrelated = commit_all(&root.dir, "Independent history");
    let blob = git_ok(&root.dir, &["rev-parse", "HEAD:unrelated.txt"]);
    git_ok(&root.dir, &["switch", "main"]);
    let head_before = head(&root.dir);
    let refs_before = git_ok(
        &root.dir,
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    );
    let objects_before = git_ok(&root.dir, &["count-objects", "-v"]);
    let status_before = git_ok(&root.dir, &["status", "--porcelain"]);

    // Nested mode is refused before asking for source consent, and no
    // approval overrides it.
    let message = deploy(&machine, &app, &[]).json_error(1, "nested-project");
    let lower = message.to_lowercase();
    let enclosing = lower.contains("repository")
        && (lower.contains("inside")
            || lower.contains("within")
            || lower.contains("subdirectory")
            || lower.contains("subfolder")
            || lower.contains("larger")
            || lower.contains("enclosing")
            || lower.contains("outer"));
    let separate =
        (lower.contains("separate") || lower.contains("own") || lower.contains("dedicated"))
            && lower.contains("repository");
    let nothing = (lower.contains("nothing") || lower.contains("not ") || lower.contains("no "))
        && (lower.contains("built") || lower.contains("build"))
        && (lower.contains("sent") || lower.contains("send") || lower.contains("upload"));
    assert!(
        lower.contains("project")
            && enclosing
            && separate
            && (lower.contains("root")
                || lower.contains("top level")
                || lower.contains("top-level")
                || lower.contains("project directory"))
            && nothing,
        "expected a nested-project refusal that names the enclosing repository, the project root and that nothing was built or sent, got {message:?}"
    );
    let confirmation = "0".repeat(64);
    deploy(
        &machine,
        &app,
        &[UPLOAD, "--confirm-source", confirmation.as_str(), LOSS],
    )
    .json_error(1, "nested-project");

    // Nothing was hosted: no Application, no clone.
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .get_application(APP)
        .expect_status(404);
    let dest = machine.root().join("not-hosted");
    assert_ne!(clone_into(&machine, &dest).code, Some(0));
    assert!(!dest.join(".git").exists());

    // The repository, including its deleted history and unrelated branch,
    // is as it was; nothing was committed, rewritten or published.
    assert_eq!(head(&root.dir), head_before);
    assert_eq!(head(&root.dir), selected);
    assert_eq!(
        git_ok(
            &root.dir,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        ),
        refs_before
    );
    assert_eq!(git_ok(&root.dir, &["count-objects", "-v"]), objects_before);
    assert_eq!(git_ok(&root.dir, &["status", "--porcelain"]), status_before);
    assert_eq!(
        git_ok(&root.dir, &["rev-parse", "unrelated:unrelated.txt"]),
        blob
    );
    assert_eq!(
        git_ok(&root.dir, &["cat-file", "-t", &unrelated]).trim(),
        "commit"
    );
    assert_eq!(
        fs::read_to_string(root.path("outside.txt")).unwrap(),
        "Other project\n"
    );
    assert_eq!(
        fs::read_to_string(app.join("manifest.ts")).unwrap(),
        manifest_ts(APP, "{}")
    );
}

#[test]
fn root_consent_covers_deleted_files_but_no_unrelated_branch() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = TempProject::new("hosted-root-history");
    write_checked(&project.dir);
    project.write("manifest.ts", &manifest_ts(APP, "{}"));
    project.write("outside.txt", "Other project\n");
    project.write("deleted.txt", "Earlier contents\n");
    init_repository(&project.dir);
    let ancestor = commit_all(&project.dir, "Original tree");
    fs::remove_file(project.path("deleted.txt")).unwrap();
    let selected = commit_all(&project.dir, "Remove old file");
    git_ok(&project.dir, &["switch", "--orphan", "unrelated"]);
    project.write("unrelated.txt", "Other branch only\n");
    let unrelated = commit_all(&project.dir, "Independent history");
    let blob = git_ok(&project.dir, &["rev-parse", "HEAD:unrelated.txt"]);
    git_ok(&project.dir, &["switch", "main"]);

    // At the repository's own root, consent covers the whole history
    // reachable from the selected commit, including deleted files, but
    // no unrelated branch.
    asks_for_source(&deploy(&machine, &project.dir, &[]));
    assert_eq!(
        Deployed::of(&approved_deploy(&machine, &project.dir)).git_commit,
        selected
    );
    let dest = machine.root().join("whole");
    checkout(&machine, &dest, &selected);
    assert_eq!(
        fs::read_to_string(dest.join("outside.txt")).unwrap(),
        "Other project\n"
    );
    assert!(!dest.join("deleted.txt").exists());
    assert_eq!(
        git_ok(&dest, &["show", &format!("{ancestor}:deleted.txt")]),
        "Earlier contents\n"
    );
    for object in [unrelated.as_str(), blob.trim()] {
        assert_ne!(git(&dest, &["cat-file", "-e", object]).code, Some(0));
    }
    fs::write(dest.join("keep"), "Untouched").unwrap();
    assert_ne!(clone_into(&machine, &dest).code, Some(0));
    assert_eq!(fs::read_to_string(dest.join("keep")).unwrap(), "Untouched");

    // A later push still sends only the selected commit's reachable
    // history, never the unrelated branch.
    project.write("outside.txt", "Updated outside the Application\n");
    let next = commit_all(&project.dir, "Another change");
    asks_for_source(&push(&machine, &project.dir, &[]));
    history(&machine, &[(&selected, "dana")]);
    published(&approved_push(&machine, &project.dir), &next);
    let updated = machine.root().join("updated");
    checkout(&machine, &updated, &next);
    assert_eq!(
        fs::read_to_string(updated.join("outside.txt")).unwrap(),
        "Updated outside the Application\n"
    );
    assert_ne!(git(&updated, &["cat-file", "-e", &unrelated]).code, Some(0));
}

#[test]
fn the_latest_fifty_pushes_leave_the_first_version_retrievable() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("hosted-history", APP);
    let first = Deployed::of(&approved_deploy(&machine, &project.dir)).git_commit;
    let mut commits = Vec::new();
    for n in 1..=50 {
        let commit = commit_all(&project.dir, &format!("Update {n}"));
        published(&approved_push(&machine, &project.dir), &commit);
        commits.push(commit);
    }
    let expected: Vec<_> = commits.iter().rev().map(|c| (c.as_str(), "dana")).collect();
    history(&machine, &expected);
    let dir = machine.root().join("complete");
    checkout(&machine, &dir, &head(&project.dir));
    assert_eq!(git_ok(&dir, &["rev-parse", "HEAD~50"]).trim(), first);
}
