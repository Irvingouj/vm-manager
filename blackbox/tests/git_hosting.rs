//! Hosted source through the signed-in tool. Each checkout has its own Git
//! database. TempProject supplies the SDK dependencies from the npm workspace.

use std::fs;
use std::path::Path;

use blackbox::Vm;
use blackbox::deploy::{
    AUTHOR, BUILDERS, DEPLOY_TIMEOUT, DataLossAtDeploy, Deployed, commit_all, deploy_args,
    deploy_project, git, git_binary, git_ok, hand_written, head, init_repository, notes_project,
    signed_in, toplevel, versions_of,
};
use blackbox::own_database::{Migration, OwnDatabase, version_body_with_migrations};
use blackbox::own_tls::is_rfc3339;
use blackbox::people::{alice, dana};
use blackbox::project::{manifest_ts, write_checked};
use blackbox::sdk::TempProject;
use blackbox::sharing::{add, contributors_ok, remove, share_ok, user};
use blackbox::tool::{Machine, Run, set_mode, signed_in_as, windows_in};
use blackbox::vm::vm;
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
    assert_eq!(body, json!({"application":APP, "pushes":entries}));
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
    let initial = deploy(&owner, &project.dir, &[UPLOAD]);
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
    let pushed = push(&other, &dir, &[UPLOAD]);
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
    let release = deploy(&other, &dir, &[UPLOAD]);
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
    let first = Deployed::of(&deploy(&owner, &project.dir, &[UPLOAD])).git_commit;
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
    contributors_ok(&api, &vm, APP, &remove(&member));
    refused(&other, &dir, 3, "not-a-contributor");
    assert_eq!(history(&owner, &[(&first, "dana")]), before);
    checkout(&owner, &owner.root().join("still-first"), &first);
}

fn asks_for_source(run: &Run) {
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
    ] {
        assert!(words.contains(term), "missing {term} in {words}");
    }
    assert!(words.contains("whole") || words.contains("entire"));
    assert!(words.contains("reachable") || words.contains("ancestor"));
}

#[test]
fn root_deploy_and_push_each_need_explicit_source_consent() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("hosted-consent", APP);
    asks_for_source(&deploy(&machine, &project.dir, &[]));
    asks_for_source(&deploy(&machine, &project.dir, &[LOSS]));
    assert_eq!(vm.api_as(&dana()).get_application(APP).status, 404);
    let first = Deployed::of(&deploy(&machine, &project.dir, &[UPLOAD])).git_commit;
    project.write("private.txt", "Do not send yet");
    commit_all(&project.dir, "New work");
    asks_for_source(&push(&machine, &project.dir, &[]));
    asks_for_source(&deploy(&machine, &project.dir, &[]));
    history(&machine, &[(&first, "dana")]);
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));
    checkout(&machine, &machine.root().join("before-consent"), &first);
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
    deploy(&signed_in(&vm), &project.dir, &[UPLOAD]).ok_json();
    let version = owner.get_version(APP, 1).expect_status(200).json();
    let mut body = version_body_with_migrations(
        &blackbox::fixture_bundle(blackbox::sharing::TRACED),
        &[],
        &[],
    );
    body["git_commit"] = version["git_commit"].clone();
    body["hosted_receipt"] = version["source"]["receipt"].clone();
    assert!(body["hosted_receipt"].is_string());
    admin::delete(&owner, APP);
    admin::restore(&vm, APP);
    owner.send_version(APP, &body).expect_status(201);
    admin::delete(&owner, APP);
    let vm = admin::restart_after_expiry(vm, APP);
    let current = vm.api_as(&dana().in_groups(&[BUILDERS]));
    admin::create_when_free(|| current.create_application(APP));
    let new_empty = target(&vm);
    let check = || {
        assert!((400..500).contains(&current.send_version(APP, &body).status));
        assert!(current.versions(APP).is_empty());
    };
    check();
    push(&signed_in(&vm), &project.dir, &[UPLOAD]).ok_json();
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
    let first = Deployed::of(&deploy(&machine, &project.dir, &[UPLOAD])).git_commit;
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
    published(&push(&machine, &project.dir, &[UPLOAD]), &second);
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
        body["git_commit"] = json!(commit);
        body["hosted_receipt"] = json!(presented);
        let refused = caller.send_version(app, &body);
        assert!(
            (400..500).contains(&refused.status),
            "{}",
            refused.describe()
        );
        assert!(
            OwnDatabase::find(vm.platform(), app).is_none_or(|db| !db.has_table("receipt_check"))
        );
    }
    assert!(owner.versions(sibling).is_empty());
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));

    // The very same migration and pushed SHA are valid without a claim.
    body.as_object_mut().unwrap().remove("hosted_receipt");
    let answer = owner.send_version(APP, &body).expect_status(201).json();
    assert_eq!(answer["source"]["status"], "unverified");
    assert!(
        OwnDatabase::find(vm.platform(), APP)
            .unwrap()
            .has_table("receipt_check")
    );
    let versions = owner.versions(APP);
    assert_eq!(versions[0]["source"], *source);
    assert_eq!(versions[1]["git_commit"], first);
    assert_eq!(versions[1]["source"], answer["source"]);
    assert_eq!(
        owner.get_version(APP, 2).expect_status(200).json()["source"],
        answer["source"]
    );
}

#[test]
fn clone_by_commit_selects_the_requested_tree_and_local_git_settings_cannot_redirect_a_push() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("hosted-settings", APP);
    let first = Deployed::of(&deploy(&machine, &project.dir, &[UPLOAD])).git_commit;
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
    published(&push(&machine, &project.dir, &[UPLOAD]), &last);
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
    let first = Deployed::of(&deploy(&machine, &project.dir, &[UPLOAD])).git_commit;
    hand_written(&machine, &project, "empty_notes", "TRUNCATE \"notes\";\n");
    let next = commit_all(&project.dir, "Truncate notes");
    DataLossAtDeploy::of(&deploy(&machine, &project.dir, &[]));
    DataLossAtDeploy::of(&deploy(&machine, &project.dir, &[UPLOAD]));
    asks_for_source(&deploy(&machine, &project.dir, &[LOSS]));
    history(&machine, &[(&first, "dana")]);
    checkout(&machine, &machine.root().join("before"), &first);
    deploy(&machine, &project.dir, &[LOSS, UPLOAD]).json_error(1, "migration-failed");
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));
    history(&machine, &[(&next, "dana"), (&first, "dana")]);
    checkout(&machine, &machine.root().join("after"), &next);
}

#[test]
fn subdirectory_consent_covers_deleted_files_but_no_unrelated_branch() {
    let vm = vm();
    let machine = signed_in(&vm);
    let root = TempProject::new("hosted-nested");
    let app = root.path("app");
    write_checked(&app);
    root.write("app/manifest.ts", &manifest_ts(APP, "{}"));
    root.write("outside.txt", "Other project\n");
    root.write("deleted.txt", "Earlier contents\n");
    init_repository(&root.dir);
    let ancestor = commit_all(&root.dir, "Original tree");
    fs::remove_file(root.path("deleted.txt")).unwrap();
    let selected = commit_all(&root.dir, "Remove old file");
    git_ok(&root.dir, &["switch", "--orphan", "unrelated"]);
    root.write("unrelated.txt", "Other branch only\n");
    let unrelated = commit_all(&root.dir, "Independent history");
    let blob = git_ok(&root.dir, &["rev-parse", "HEAD:unrelated.txt"]);
    git_ok(&root.dir, &["switch", "main"]);

    asks_for_source(&deploy(&machine, &app, &[]));
    assert_eq!(
        Deployed::of(&deploy(&machine, &app, &[UPLOAD])).git_commit,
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

    root.write("outside.txt", "Updated outside the Application\n");
    let next = commit_all(&root.dir, "Another change");
    asks_for_source(&push(&machine, &app, &[]));
    history(&machine, &[(&selected, "dana")]);
    published(&push(&machine, &app, &[UPLOAD]), &next);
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
    let first = Deployed::of(&deploy(&machine, &project.dir, &[UPLOAD])).git_commit;
    let mut commits = Vec::new();
    for n in 1..=50 {
        let commit = commit_all(&project.dir, &format!("Update {n}"));
        published(&push(&machine, &project.dir, &[UPLOAD]), &commit);
        commits.push(commit);
    }
    let expected: Vec<_> = commits.iter().rev().map(|c| (c.as_str(), "dana")).collect();
    history(&machine, &expected);
    let dir = machine.root().join("complete");
    checkout(&machine, &dir, &head(&project.dir));
    assert_eq!(git_ok(&dir, &["rev-parse", "HEAD~50"]).trim(), first);
}
