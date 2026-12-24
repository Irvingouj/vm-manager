//! Native Git Smart HTTP against a disposable installation. No Git identity
//! or repository on the machine participates in these exchanges.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

use base64::Engine as _;
use blackbox::deploy::{
    AUTHOR, AUTHOR_EMAIL, BUILDERS, DEPLOY_TIMEOUT, commit_all, deploy, deploy_project, git_binary,
    signed_in, tool_path,
};
use blackbox::http::{Acceptor, Request, User, read_head_lossy};
use blackbox::people::{alice, dana};
use blackbox::program::{Finished, run_to_exit};
use blackbox::sharing::{add, contributors_ok, remove, share_ok, user};
use blackbox::sql::Sql;
use blackbox::static_files::{File, put_file, seed_many_static, static_member, version_with};
use blackbox::tool::{Machine, windows_in};
use blackbox::vm::vm;
use blackbox::{Vm, admin, assert_api_error, wait};
use serde_json::Value;

const APP: &str = "native-board";
const MAIN: &str = "HEAD:refs/heads/main";
const LIMIT: Duration = Duration::from_secs(15);

fn installation() -> Vm {
    with_application(vm())
}

fn with_application(vm: Vm) -> Vm {
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .create_application(APP)
        .expect_status(201);
    vm
}

// ADR 0007: operate only on this test's installation, with exactly one
// namespace and one Application. Never follow links out of its data home.
fn repository(vm: &Vm) -> PathBuf {
    let root = vm.platform().data_home().canonicalize().unwrap();
    let mut path = root.join("vibe/git");
    for _ in 0..2 {
        assert!(path.canonicalize().unwrap().starts_with(&root));
        let dirs: Vec<_> = fs::read_dir(&path)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().unwrap().is_dir())
            .map(|entry| entry.path())
            .collect();
        assert_eq!(dirs.len(), 1, "{dirs:?}");
        path = dirs.into_iter().next().unwrap();
    }
    assert_eq!(path.extension().unwrap(), "git");
    path
}

fn files(dir: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    for item in fs::read_dir(dir).unwrap() {
        let item = item.unwrap();
        let kind = item.file_type().unwrap();
        if kind.is_dir() {
            found.extend(files(&item.path()));
        } else {
            assert!(kind.is_file(), "unexpected link in {}", dir.display());
            found.insert(item.path());
        }
    }
    found
}

fn installed(repo: &Path) -> BTreeSet<PathBuf> {
    files(&repo.join("objects/pack"))
}

fn fetch_from_scratch(vm: &Vm, sha: &str, contents: &str) {
    let fresh = Client::new(vm, Some(&dana()));
    fresh.init();
    fresh.ok(&["fetch", &fresh.remote(vm), sha]);
    assert_eq!(fresh.ok(&["rev-parse", "FETCH_HEAD"]), sha);
    assert_eq!(fresh.ok(&["show", "FETCH_HEAD:file"]), contents);
    fresh.ok(&["fsck", "--full", sha]);
}

#[test]
fn deferred_push_failures_cannot_accumulate_journals_or_publish_objects() {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let db = Sql::connect(vm.platform().url()).unwrap();
    // A deferred constraint fails at COMMIT, after staging and inserting
    // the push record. Sequence advances survive rollback and prove the
    // test reached that point on each attempt.
    db.batch(
        "CREATE SEQUENCE attempts;
         CREATE FUNCTION refuse_push() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM nextval('attempts'); RAISE EXCEPTION 'disposable push failure'; END $$;
         DO $$ DECLARE pushes regclass; BEGIN
           SELECT c.oid::regclass INTO STRICT pushes FROM pg_class c
           WHERE c.relnamespace = 'public'::regnamespace AND c.relkind = 'r'
             AND c.relname LIKE '%push%';
           EXECUTE format('CREATE CONSTRAINT TRIGGER refuse_push AFTER INSERT ON %s
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_push()', pushes);
         END $$;",
    );
    let repo = repository(&vm);
    let before = files(&repo);
    let durable = installed(&repo);
    let old = audit(&vm, &[(&first, "dana")]);
    let mut refused = Vec::new();
    let mut snapshots = Vec::new();
    for n in 1..=4 {
        client.ok(&["reset", "--hard", &first]);
        refused.push(client.commit(&format!("refused {n}")));
        client.denied(&["push", &client.remote(&vm), MAIN]);
        assert_eq!(
            db.value("SELECT last_value FROM attempts WHERE is_called"),
            Some(n.to_string())
        );
        assert_eq!(installed(&repo), durable);
        let now = files(&repo);
        snapshots.push(now.difference(&before).cloned().collect::<Vec<_>>());
        client.tip(&vm, &first);
        assert_eq!(audit(&vm, &[(&first, "dana")]), old);
    }
    db.batch("DROP FUNCTION refuse_push() CASCADE");
    let vm = vm.restart();
    client.tip(&vm, &first);
    assert_eq!(audit(&vm, &[(&first, "dana")]), old);
    let fresh = Client::new(&vm, Some(&dana()));
    fresh.init();
    for sha in refused {
        fresh.denied(&["fetch", &fresh.remote(&vm), &sha]);
    }
    client.ok(&["reset", "--hard", &first]);
    let next = client.commit("accepted");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    audit(&vm, &[(&next, "dana"), (&first, "dana")]);

    // Git may write a reverse index (.rev) alongside the pack and index.
    // All three must belong to at most one outstanding pack per attempt.
    for (index, added) in snapshots.iter().enumerate() {
        let mut packs = BTreeSet::new();
        for path in added {
            assert!(path.starts_with(repo.join("pending")), "{path:?}");
            packs.insert(path.with_extension(""));
        }
        assert!(
            packs.len() <= 1 && added.len() <= 3,
            "unpublished files after attempt {}: {added:?}",
            index + 1
        );
    }
}

#[test]
fn a_first_initialization_interrupted_after_writing_head_can_be_retried() {
    let vm = installation();
    let client = Client::new(&vm, Some(&dana()));
    client.init();
    let first = client.commit("first");
    assert!(client.ok(&["ls-remote", &client.remote(&vm)]).is_empty());
    let repo = repository(&vm);
    let options = vm.options().clone().platform(vm.platform());
    drop(vm);
    assert_eq!(
        fs::read_to_string(repo.join("HEAD")).unwrap().trim(),
        "ref: refs/heads/main"
    );
    for dir in ["objects", "refs"] {
        fs::remove_dir_all(repo.join(dir)).unwrap();
    }
    let vm = Vm::start(&options);
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &first);
    audit(&vm, &[(&first, "dana")]);
    fetch_from_scratch(&vm, &first, "first");
}

#[derive(Clone, Copy)]
enum Missing {
    First,
    Latest,
}

fn fail_closed(which: Missing, extension: &str) {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let repo = repository(&vm);
    let original = installed(&repo);
    let middle = client.commit("middle");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    let previous = installed(&repo);
    // A complete, independent new tree cannot excuse a lost older pack.
    client.ok(&["switch", "--orphan", "replacement"]);
    let latest = client.commit("latest");
    client.ok(&["push", "--force", &client.remote(&vm), MAIN]);
    let all = installed(&repo);
    let expected = [
        (latest.as_str(), "dana"),
        (middle.as_str(), "dana"),
        (first.as_str(), "dana"),
    ];
    let before = audit(&vm, &expected);
    let reader = Client::new(&vm, Some(&dana()));
    reader.init();
    let fetch = capture(&vm, &reader, "git-upload-pack");
    client.commit("should fail");
    let write = capture(&vm, &client, "git-receive-pack");
    let options = vm.options().clone().platform(vm.platform());
    drop(vm);
    let missing = match which {
        Missing::First => original,
        Missing::Latest => all.difference(&previous).cloned().collect(),
    };
    let path = missing
        .iter()
        .find(|p| p.extension().unwrap() == extension)
        .unwrap();
    // Simulate irrecoverable loss, including any redundant pending link.
    let name = path.file_name().unwrap();
    for copy in files(&repo)
        .into_iter()
        .filter(|p| p.file_name() == Some(name))
    {
        fs::remove_file(copy).unwrap();
    }
    let vm = Vm::start(&options);
    for service in ["git-upload-pack", "git-receive-pack"] {
        let answer = vm
            .api_as(&dana())
            .get(&format!("{}/info/refs?service={service}", client.path));
        assert!(
            (400..600).contains(&answer.status),
            "advertised {service} without {name:?}"
        );
    }
    for (rpc, user) in [(fetch, &reader), (write, &client)] {
        let answer = rpc.request(&vm, user).send();
        assert!(
            (400..600).contains(&answer.status),
            "served {} without {name:?}",
            rpc.service
        );
    }
    assert_eq!(audit(&vm, &expected), before);
    assert!(!path.exists());
    for retained in all.iter().filter(|p| *p != path) {
        assert!(retained.exists(), "lost {retained:?}");
    }
}

#[test]
fn lost_latest_pack_stops_discovery_transfer_and_publication() {
    fail_closed(Missing::Latest, "pack");
}

#[test]
fn lost_latest_index_stops_discovery_transfer_and_publication() {
    fail_closed(Missing::Latest, "idx");
}

#[test]
fn lost_older_pack_stops_discovery_transfer_and_publication() {
    fail_closed(Missing::First, "pack");
}

#[test]
fn lost_older_index_stops_discovery_transfer_and_publication() {
    fail_closed(Missing::First, "idx");
}

#[test]
fn a_lost_commit_reply_and_repeated_interruption_during_recovery_keep_all_tips() {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let repo = repository(&vm);
    let middle = client.commit("middle");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    let vm = vm.restart();
    client.tip(&vm, &middle);
    let prior = installed(&repo);
    let refs = files(&repo.join("refs"));
    client.ok(&["switch", "--orphan", "independent"]);
    let last = client.commit("last");
    client.ok(&["push", "--force", &client.remote(&vm), MAIN]);
    let expected = [
        (last.as_str(), "dana"),
        (middle.as_str(), "dana"),
        (first.as_str(), "dana"),
    ];
    let committed = audit(&vm, &expected);
    let pair: Vec<_> = installed(&repo).difference(&prior).cloned().collect();
    assert_eq!(pair.len(), 2);
    let retention: Vec<_> = files(&repo.join("refs"))
        .difference(&refs)
        .cloned()
        .collect();
    assert_eq!(retention.len(), 1);
    let main = repo.join("refs/heads/main");
    let pending = repo.join("pending/pack");
    let options = vm.options().clone().platform(vm.platform());
    drop(vm);

    // Reconstruct the durable states of the same committed transaction:
    // no links yet, either link alone, both links, then only main still old.
    // SQL stays untouched. Each restart gets exactly one copy of any file
    // whose installed link is missing.
    for (links, retained) in [
        (&[][..], false),
        (&["pack"][..], false),
        (&["idx"][..], false),
        (&["pack", "idx"][..], false),
        (&["pack", "idx"][..], true),
    ] {
        fs::create_dir_all(&pending).unwrap();
        for file in &pair {
            let saved = pending.join(file.file_name().unwrap());
            if !saved.exists() {
                fs::hard_link(file, &saved).unwrap();
            }
            if !links.contains(&file.extension().unwrap().to_str().unwrap()) {
                fs::remove_file(file).unwrap();
            }
        }
        if !retained {
            fs::remove_file(&retention[0]).unwrap();
        }
        fs::write(&main, format!("{middle}\n")).unwrap();
        let vm = Vm::start(&options);
        client.tip(&vm, &last);
        assert_eq!(audit(&vm, &expected), committed);
        assert_eq!(fs::read_to_string(&retention[0]).unwrap().trim(), last);
        for file in &pair {
            assert!(
                file.is_file(),
                "missing after recovering {links:?}: {file:?}"
            );
        }
        fetch_from_scratch(&vm, &last, "last");
        drop(vm);
    }
    let vm = Vm::start(&options);
    let next = client.commit("after recovery");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    let vm = vm.restart();
    client.tip(&vm, &next);
    for (sha, text) in [
        (&first, "first"),
        (&middle, "middle"),
        (&last, "last"),
        (&next, "after recovery"),
    ] {
        fetch_from_scratch(&vm, sha, text);
    }
    audit(
        &vm,
        &[
            (&next, "dana"),
            (&last, "dana"),
            (&middle, "dana"),
            (&first, "dana"),
        ],
    );
}

fn git_path(vm: &Vm) -> String {
    let id = application_id(&admin::platform_sql(vm));
    format!("/v1/applications/{APP}/git/{id}")
}

fn url(address: SocketAddr, path: &str) -> String {
    assert!(address.ip().is_loopback());
    format!("http://{address}{path}")
}

struct Client {
    machine: Machine,
    credential: Option<String>,
    host: String,
    path: String,
}

impl Client {
    fn new(vm: &Vm, who: Option<&User>) -> Self {
        let machine = Machine::new();
        fs::create_dir(machine.root().join("empty")).unwrap();
        Self {
            machine,
            credential: who.map(|person| vm.api_as(person).tool_credential().0),
            host: vm.api_host(),
            path: git_path(vm),
        }
    }

    fn remote(&self, vm: &Vm) -> String {
        url(vm.address(), &self.path)
    }

    fn repo(&self) -> PathBuf {
        self.machine.cwd().join("repo")
    }

    fn git(&self, args: &[&str]) -> Finished {
        let mut command = Command::new(git_binary());
        let empty = self.machine.root().join("empty");
        command
            .env_clear()
            .current_dir(self.machine.cwd())
            .env("HOME", self.machine.home())
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TEMPLATE_DIR", &empty)
            .env("GIT_CEILING_DIRECTORIES", self.machine.root())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "http")
            .env("GIT_AUTHOR_NAME", AUTHOR)
            .env("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL)
            .env("GIT_COMMITTER_NAME", AUTHOR)
            .env("GIT_COMMITTER_EMAIL", AUTHOR_EMAIL)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env("GIT_CONFIG_VALUE_0", format!("Host: {}", self.host))
            .args([
                "-c",
                "credential.helper=",
                "-c",
                "http.followRedirects=false",
            ])
            .args(["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=5"])
            .args(["-c", &format!("core.hooksPath={}", empty.display())]);
        // Only HTTP invocations receive the ephemeral test sign-in.
        if matches!(
            args.first(),
            Some(&"push" | &"clone" | &"fetch" | &"ls-remote")
        ) && let Some(secret) = &self.credential
        {
            command
                .env("GIT_CONFIG_COUNT", "2")
                .env("GIT_CONFIG_KEY_1", "http.extraHeader")
                .env(
                    "GIT_CONFIG_VALUE_1",
                    format!("Authorization: Bearer {secret}"),
                );
        }
        if self.repo().exists() {
            command.current_dir(self.repo());
        }
        command.args(args);
        let result = run_to_exit(command, LIMIT).unwrap_or_else(|_| panic!("cannot start Git"));
        assert!(result.status.is_some(), "Git timed out: {args:?}");
        if let Some(secret) = &self.credential {
            let texts = [
                ("stdout".into(), result.stdout.clone()),
                ("stderr".into(), result.stderr.clone()),
                (
                    "config".into(),
                    fs::read_to_string(self.repo().join(".git/config")).unwrap_or_default(),
                ),
            ];
            assert!(
                windows_in(&texts, secret).is_empty(),
                "Git exposed a credential"
            );
        }
        result
    }

    fn ok(&self, args: &[&str]) -> String {
        let result = self.git(args);
        assert!(
            result.status.unwrap().success(),
            "git {args:?}: {}",
            result.stderr
        );
        result.stdout.trim().to_owned()
    }

    fn denied(&self, args: &[&str]) {
        let result = self.git(args);
        assert!(
            !result.status.unwrap().success(),
            "unexpected success: git {args:?}"
        );
    }

    fn init(&self) {
        self.ok(&["init", "-b", "main", "repo"]);
    }

    fn commit(&self, text: &str) -> String {
        fs::write(self.repo().join("file"), text).unwrap();
        self.ok(&["add", "file"]);
        self.ok(&["commit", "-m", text]);
        self.ok(&["rev-parse", "HEAD"])
    }

    fn source_pack(&self, tip: &str) -> String {
        let name = format!("source-pack-{tip}");
        let prefix = self.machine.root().join(&name);
        let hash = self.ok(&[
            "pack-objects",
            "--all",
            "--window=0",
            "--no-reuse-object",
            "--no-reuse-delta",
            prefix.to_str().unwrap(),
        ]);
        assert_eq!(hash.len(), 40, "pack hash: {hash:?}");
        let path = self.machine.root().join(format!("{name}-{hash}.pack"));
        let bytes = fs::read(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        assert!(bytes.starts_with(b"PACK"), "{}", path.display());
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn tip(&self, vm: &Vm, expected: &str) {
        let refs = self.ok(&[
            "ls-remote",
            "--symref",
            &self.remote(vm),
            "HEAD",
            "refs/heads/main",
        ]);
        assert!(
            refs.lines()
                .any(|line| line == "ref: refs/heads/main\tHEAD"),
            "{refs}"
        );
        for name in ["HEAD", "refs/heads/main"] {
            assert!(
                refs.lines()
                    .any(|line| line == format!("{expected}\t{name}")),
                "{refs}"
            );
        }
        if let Some(secret) = &self.credential {
            assert!(
                windows_in(
                    &[("platform log".into(), format!("{:?}", vm.lines()))],
                    secret
                )
                .is_empty()
            );
        }
    }
}

fn audit(vm: &Vm, expected: &[(&str, &str)]) -> Value {
    let body = vm
        .api_as(&dana())
        .get(&format!("/v1/applications/{APP}/pushes"))
        .expect_status(200)
        .json();
    assert_eq!(body["application"], APP);
    let rows = body["pushes"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len(), "{body}");
    for (row, (sha, person)) in rows.iter().zip(expected) {
        assert_eq!(row["git_commit"], *sha);
        assert_eq!(row["pushed_by"], *person);
        assert!(blackbox::own_tls::is_rfc3339(
            row["pushed_at"].as_str().unwrap()
        ));
    }
    body
}

fn seeded(vm: &Vm) -> (Client, String) {
    let client = Client::new(vm, Some(&dana()));
    client.init();
    let first = client.commit("first");
    client.ok(&["push", &client.remote(vm), MAIN]);
    client.tip(vm, &first);
    (client, first)
}

#[test]
fn deletion_revokes_discovery_and_already_negotiated_transfers_until_restore() {
    let vm = admin::start();
    let owner = vm.api_as(&dana());
    owner.create_application(APP).expect_status(201);
    let (writer, first) = seeded(&vm);
    let repo = repository(&vm);
    writer.ok(&["switch", "--orphan", "new-root"]);
    let last = writer.commit("last");
    writer.ok(&["push", "--force", &writer.remote(&vm), MAIN]);
    let expected = [(last.as_str(), "dana"), (first.as_str(), "dana")];
    let before = audit(&vm, &expected);
    let pending = writer.commit("pending until restore");
    let reader = Client::new(&vm, Some(&dana()));
    reader.init();
    let calls = [
        (capture(&vm, &writer, "git-receive-pack"), &writer),
        (capture(&vm, &reader, "git-upload-pack"), &reader),
    ];
    admin::delete(&owner, APP);
    let hidden = |vm: &Vm| {
        for (rpc, client) in &calls {
            rpc.assert_hidden(vm, client, &rpc.path);
        }
        assert_api_error(
            &vm.api_as(&dana())
                .get(&format!("/v1/applications/{APP}/pushes")),
            404,
            "not-found",
        );
    };
    hidden(&vm);
    let vm = vm.restart();
    hidden(&vm);
    admin::restore(&vm, APP);
    let vm = vm.restart();
    assert_eq!(repository(&vm), repo);
    writer.tip(&vm, &last);
    assert_eq!(audit(&vm, &expected), before);
    fetch_from_scratch(&vm, &first, "first");
    fetch_from_scratch(&vm, &last, "last");
    for (rpc, client) in calls.iter().rev() {
        rpc.request(&vm, client).send().expect_status(200);
    }
    writer.tip(&vm, &pending);
}

#[test]
fn pending_first_push_cannot_initialize_a_replacement() {
    pending_after_reuse(None);
}

#[test]
fn pending_push_cannot_advance_a_replacement_from_the_same_tip() {
    pending_after_reuse(Some("shared"));
}

fn pending_after_reuse(base: Option<&str>) {
    let vm = with_application(admin::start());
    let db = admin::platform_sql(&vm);
    let original = application_id(&db);
    let mut writer = Client::new(&vm, Some(&dana()));
    writer.init();
    let tip = base.map(|text| {
        let sha = writer.commit(text);
        writer.ok(&["push", &writer.remote(&vm), MAIN]);
        sha
    });
    writer.commit("intended for original");
    let pending = capture(&vm, &writer, "git-receive-pack");
    let reader = Client::new(&vm, Some(&dana()));
    reader.init();
    let fetch = tip
        .as_ref()
        .map(|_| capture(&vm, &reader, "git-upload-pack"));
    admin::delete(&vm.api_as(&dana()), APP);
    let vm = admin::restart_after_expiry(vm, APP);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    admin::create_when_free(|| owner.create_application(APP));
    assert_ne!(application_id(&db), original);
    writer.path = git_path(&vm);
    if let Some(sha) = &tip {
        writer.ok(&[
            "push",
            &writer.remote(&vm),
            &format!("{sha}:refs/heads/main"),
        ]);
    }
    let expected: Vec<_> = tip.iter().map(|sha| (sha.as_str(), "dana")).collect();
    let history = audit(&vm, &expected);
    let refs = || writer.ok(&["ls-remote", &writer.remote(&vm)]);
    let before = refs();
    if let Some(fetch) = fetch {
        fetch.assert_hidden(&vm, &reader, &fetch.path);
    }
    pending.assert_hidden(&vm, &writer, &pending.path);
    assert_eq!(refs(), before);
    assert_eq!(audit(&vm, &expected), history);
    assert!(owner.versions(APP).is_empty());
}

#[test]
fn deletion_blocks_tool_source_commands_and_restore_keeps_verified_versions() {
    let vm = admin::start();
    let machine = signed_in(&vm);
    let project = deploy_project("retained-source", APP);
    let release = || {
        let ask = deploy(&machine, &project.dir, &[]);
        ask.json_error(3, "source-upload-confirmation-required");
        let answer = ask.json();
        let approval = answer["error"]["confirmation"].as_str().unwrap();
        deploy(
            &machine,
            &project.dir,
            &["--allow-source-upload", "--confirm-source", approval],
        )
        .ok_json()
    };
    let first = release();
    project.write("note.txt", "second");
    commit_all(&project.dir, "second");
    let second = release();
    let api = vm.api_as(&dana());
    let versions = api.versions(APP);
    assert_eq!(versions.len(), 2);
    for (version, result) in versions.iter().zip([&first, &second]) {
        assert_eq!(version["source"]["status"], "hosted");
        assert!(version["source"]["receipt"].is_string());
        assert_eq!(version["git_commit"], result["git_commit"]);
    }
    contributors_ok(&vm.api_as(&dana()), &vm, APP, &add(&[user("alice")]));
    let first_sha = first["git_commit"].as_str().unwrap();
    let second_sha = second["git_commit"].as_str().unwrap();
    let manifest = fs::read_to_string(project.dir.join("manifest.ts")).unwrap();
    let index = fs::read_to_string(project.dir.join("src/index.ts")).unwrap();
    let reader = Client::new(&vm, Some(&alice()));
    reader.init();
    for (sha, note) in [(first_sha, None), (second_sha, Some("second"))] {
        reader.ok(&["fetch", &reader.remote(&vm), sha]);
        assert_eq!(reader.ok(&["rev-parse", "FETCH_HEAD"]), sha);
        let shown_manifest = reader.git(&["show", &format!("{sha}:manifest.ts")]);
        assert!(
            shown_manifest.status.unwrap().success(),
            "{}",
            shown_manifest.stderr
        );
        assert_eq!(shown_manifest.stdout, manifest);
        let shown_index = reader.git(&["show", &format!("{sha}:src/index.ts")]);
        assert!(
            shown_index.status.unwrap().success(),
            "{}",
            shown_index.stderr
        );
        assert_eq!(shown_index.stdout, index);
        match note {
            Some(text) => assert_eq!(reader.ok(&["show", &format!("{sha}:note.txt")]), text),
            None => reader.denied(&["cat-file", "-e", &format!("{sha}:note.txt")]),
        }
    }
    let before = audit(
        &vm,
        &[
            (second["git_commit"].as_str().unwrap(), "dana"),
            (first["git_commit"].as_str().unwrap(), "dana"),
        ],
    );
    let listing = machine.run(&["pushes", APP, "--json"]).ok_json();
    assert_eq!(listing["application_id"], before["application_id"]);
    assert_eq!(listing["application"], before["application"]);
    assert_eq!(listing["pushes"], before["pushes"]);
    project.write("note.txt", "withheld");
    commit_all(&project.dir, "withheld");
    let consent = blackbox::deploy::source_target(&machine, &project.dir, Some(APP), &[]);
    let blocked = Client::new(&vm, Some(&alice()));
    blocked.init();
    admin::delete(&api, APP);
    let path = tool_path(&machine);
    for args in [
        &["clone", APP, "hidden", "--json"][..],
        &["pushes", APP, "--json"],
        &[
            "push",
            APP,
            "--project",
            project.dir.to_str().unwrap(),
            "--allow-source-upload",
            "--confirm-source",
            &consent,
            "--json",
        ],
    ] {
        machine
            .run_into_files(args, &[("PATH", &path)], DEPLOY_TIMEOUT)
            .json_error(3, "not-found");
    }
    assert!(!machine.cwd().join("hidden/.git").exists());
    for sha in [first_sha, second_sha] {
        blocked.denied(&["fetch", &blocked.remote(&vm), sha]);
        blocked.denied(&["cat-file", "-e", &format!("{sha}^{{commit}}")]);
    }
    assert_eq!(blocked.ok(&["rev-list", "--all"]), "");
    assert!(!blocked.repo().join("note.txt").exists());
    let vm = vm.restart();
    admin::restore(&vm, APP);
    let vm = vm.restart();
    assert_eq!(vm.api_as(&dana()).versions(APP), versions);
    let fresh = signed_in(&vm);
    assert_eq!(fresh.run(&["pushes", APP, "--json"]).ok_json(), listing);
    assert_eq!(
        vm.api_as(&dana())
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json(),
        before
    );
    let restored = Client::new(&vm, Some(&alice()));
    restored.init();
    for (sha, note) in [(first_sha, None), (second_sha, Some("second"))] {
        restored.ok(&["fetch", &restored.remote(&vm), sha]);
        assert_eq!(restored.ok(&["rev-parse", "FETCH_HEAD"]), sha);
        let shown_manifest = restored.git(&["show", &format!("{sha}:manifest.ts")]);
        assert!(
            shown_manifest.status.unwrap().success(),
            "{}",
            shown_manifest.stderr
        );
        assert_eq!(shown_manifest.stdout, manifest);
        let shown_index = restored.git(&["show", &format!("{sha}:src/index.ts")]);
        assert!(
            shown_index.status.unwrap().success(),
            "{}",
            shown_index.stderr
        );
        assert_eq!(shown_index.stdout, index);
        match note {
            Some(text) => assert_eq!(restored.ok(&["show", &format!("{sha}:note.txt")]), text),
            None => restored.denied(&["cat-file", "-e", &format!("{sha}:note.txt")]),
        }
    }
    assert_eq!(
        vm.api_as(&dana())
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json(),
        before
    );
    assert_eq!(push_count(&admin::platform_sql(&vm)), "2");
    let path = tool_path(&fresh);
    let cloned = fresh
        .run_into_files(
            &["clone", APP, "restored", "--json"],
            &[("PATH", &path)],
            DEPLOY_TIMEOUT,
        )
        .ok_json();
    assert_eq!(cloned["git_commit"], second["git_commit"]);
    assert_eq!(
        fs::read_to_string(fresh.cwd().join("restored/note.txt")).unwrap(),
        "second"
    );
}

fn application_id(db: &Sql) -> String {
    db.value(&format!("SELECT id FROM applications WHERE name='{APP}'"))
        .unwrap()
}

fn push_count(db: &Sql) -> String {
    db.value("SELECT count(*) FROM hosted_git_pushes").unwrap()
}

#[derive(Clone, Copy)]
enum MissingStore {
    DataHome,
    Namespace,
    EmptyStore,
    ForeignStore,
    Repository,
}

#[test]
fn changing_xdg_data_home_cannot_acknowledge_hosted_cleanup() {
    unavailable_store(MissingStore::DataHome);
}

#[test]
fn a_missing_namespace_cannot_acknowledge_hosted_cleanup() {
    unavailable_store(MissingStore::Namespace);
}

#[test]
fn an_empty_replacement_store_cannot_acknowledge_hosted_cleanup() {
    unavailable_store(MissingStore::EmptyStore);
}

#[test]
fn another_installations_store_cannot_authorize_cleanup_of_the_same_numeric_id() {
    unavailable_store(MissingStore::ForeignStore);
}

#[test]
fn a_missing_repository_without_cleanup_evidence_keeps_the_reservation() {
    unavailable_store(MissingStore::Repository);
}

fn unavailable_store(fault: MissingStore) {
    let vm = with_application(admin::start());
    let (_client, _sha) = seeded(&vm);
    let db = admin::platform_sql(&vm);
    let id = application_id(&db);
    let home = vm.platform().data_home().canonicalize().unwrap();
    let repo = repository(&vm);
    let namespace = repo.parent().unwrap();
    let root = namespace.parent().unwrap();
    assert_eq!(root, home.join("vibe/git"));
    let original = vm.options().clone().platform(vm.platform());
    admin::delete(&vm.api_as(&dana()), APP);
    drop(vm);
    admin::expire(&db, APP);
    let saved = home.join("unmounted");
    let mut options = original.clone();
    let moved = match fault {
        MissingStore::DataHome => {
            let alternate = home.join("other-data");
            fs::create_dir(&alternate).unwrap();
            options = options.env("XDG_DATA_HOME", alternate.to_str().unwrap());
            None
        }
        MissingStore::Namespace => Some(namespace),
        MissingStore::EmptyStore | MissingStore::ForeignStore => Some(root),
        MissingStore::Repository => Some(repo.as_path()),
    };
    let mut foreign = None;
    if let Some(path) = moved {
        fs::rename(path, &saved).unwrap();
        if matches!(fault, MissingStore::EmptyStore) {
            fs::create_dir_all(namespace).unwrap();
        }
        if matches!(fault, MissingStore::ForeignStore) {
            // Both platforms belong to this test. Put an unrelated real
            // repository at the exact relative path cleanup would remove.
            let other = installation();
            let (_writer, sha) = seeded(&other);
            let other_repo = repository(&other);
            assert_eq!(other_repo.file_name(), repo.file_name());
            let other_namespace = other_repo.parent().unwrap();
            let other_root = other_namespace.parent().unwrap();
            let other_options = blackbox::storage::kill(other);
            fs::rename(other_root, root).unwrap();
            let relocated = root.join(other_namespace.file_name().unwrap());
            if relocated != namespace {
                fs::rename(relocated, namespace).unwrap();
            }
            foreign = Some((other_options, sha));
        }
    }
    let vm = Vm::start(&options);
    // Observe a cleanup claim before checking that retries keep the name.
    wait::until(
        "expired Application claimed or released",
        LIMIT,
        Duration::from_millis(50),
        || db.value("SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE NOT retiring)"),
    );
    wait::rounds(6, Duration::from_millis(250), |_| {
        if let Some((_, sha)) = &foreign {
            assert_eq!(
                fs::read_to_string(repo.join("refs/heads/main"))
                    .expect("cleanup removed a different installation's repository")
                    .trim(),
                sha
            );
        }
        assert_eq!(push_count(&db), "1", "pushes lost with store unavailable");
        assert_eq!(application_id(&db), id);
        assert_api_error(
            &vm.api_as(&alice()).create_application(APP),
            409,
            "name-taken",
        );
    });
    drop(vm);
    if let Some(path) = moved {
        if fs::symlink_metadata(path).is_ok() {
            fs::rename(path, home.join("substitute")).unwrap();
        }
        fs::rename(&saved, path).unwrap();
    }
    assert!(repo.join("HEAD").is_file());
    let vm = Vm::start(&original);
    assert_reclaimed(&vm, &db, &repo);
}

fn assert_reclaimed(vm: &Vm, db: &Sql, repo: &Path) {
    admin::create_when_free(|| vm.api_as(&dana()).create_application(APP));
    assert_eq!(push_count(db), "0");
    assert_eq!(
        fs::symlink_metadata(repo).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    audit(vm, &[]);
}

#[derive(Clone, Copy)]
enum BoundStoreFault {
    Repository,
    Head,
    Empty,
    Foreign,
}

struct ForeignFixture {
    root: PathBuf,
    repository: PathBuf,
    tip: String,
    stopped: blackbox::storage::Stopped,
}

fn store_state(dir: &Path) -> (Vec<String>, BTreeMap<PathBuf, Vec<u8>>) {
    let layout = blackbox::storage::tree(dir);
    let contents = files(dir)
        .into_iter()
        .map(|path| {
            let bytes = fs::read(&path).unwrap();
            let relative = path.strip_prefix(dir).unwrap().to_path_buf();
            (relative, bytes)
        })
        .collect();
    (layout, contents)
}

fn source_upload(vm: &Vm, client: &Client, expected: &str, tip: &str) -> Value {
    let application_id = vm.api_as(&dana()).application(APP)["application_id"]
        .as_i64()
        .unwrap();
    let request_id: String = tip.chars().take(32).collect();
    assert_eq!(request_id.len(), 32);
    serde_json::json!({
        "application_id": application_id,
        "expected": expected,
        "git_commit": tip,
        "pack": client.source_pack(tip),
        "request_id": request_id,
    })
}

#[test]
fn missing_bound_repository_fails_closed_until_store_restored() {
    bound_store_unavailable(BoundStoreFault::Repository);
}

#[test]
fn missing_bound_head_fails_closed_until_store_restored() {
    bound_store_unavailable(BoundStoreFault::Head);
}

#[test]
fn empty_bound_store_fails_closed_until_store_restored() {
    bound_store_unavailable(BoundStoreFault::Empty);
}

#[test]
fn foreign_bound_store_fails_closed_until_store_restored() {
    bound_store_unavailable(BoundStoreFault::Foreign);
}

fn bound_store_unavailable(fault: BoundStoreFault) {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let second = client.commit("second");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &second);

    let history = [(second.as_str(), "dana"), (first.as_str(), "dana")];
    let before_audit = audit(&vm, &history);
    let db = admin::platform_sql(&vm);
    let pushes = push_count(&db);
    assert_eq!(pushes, "2");
    let before_versions = vm.api_as(&dana()).versions(APP);
    assert!(before_versions.is_empty());

    let repo = repository(&vm);
    let namespace = repo.parent().unwrap().to_path_buf();
    let root = namespace.parent().unwrap().to_path_buf();
    let home = vm.platform().data_home().canonicalize().unwrap();
    assert_eq!(root, home.join("vibe/git"));
    let before_root = store_state(&root);

    let api = vm.api_as(&dana());
    let source = format!("/v1/applications/{APP}/source");
    let checkout = api.get(&format!("{source}?commit={second}"));
    checkout.expect_status(200);
    let checked = checkout.json();
    assert_eq!(checked["git_commit"], second);
    assert!(
        checked["pack"]
            .as_str()
            .is_some_and(|pack| !pack.is_empty())
    );

    let reader = Client::new(&vm, Some(&dana()));
    reader.init();
    let upload = capture(&vm, &reader, "git-upload-pack");
    let next = client.commit("next");
    let receive = capture(&vm, &client, "git-receive-pack");
    let publication = source_upload(&vm, &client, &second, &next);

    let options = vm.options().clone().platform(vm.platform());
    drop(vm);

    let saved = home.join("saved-store");
    let mut foreign: Option<ForeignFixture> = None;
    match fault {
        BoundStoreFault::Repository => fs::rename(&repo, &saved).unwrap(),
        BoundStoreFault::Head => fs::rename(repo.join("HEAD"), &saved).unwrap(),
        BoundStoreFault::Empty => {
            fs::rename(&root, &saved).unwrap();
            fs::create_dir(&root).unwrap();
        }
        BoundStoreFault::Foreign => {
            let other = installation();
            let (_other_client, tip) = seeded(&other);
            let other_repo = repository(&other);
            let other_root = other_repo.parent().unwrap().parent().unwrap().to_path_buf();
            let other_home = other.platform().data_home().canonicalize().unwrap();
            assert_eq!(other_root, other_home.join("vibe/git"));
            let repository = other_repo.strip_prefix(&other_root).unwrap().to_path_buf();
            let stopped = blackbox::storage::kill(other);
            fs::rename(&root, &saved).unwrap();
            fs::rename(&other_root, &root).unwrap();
            foreign = Some(ForeignFixture {
                root: other_root,
                repository,
                tip,
                stopped,
            });
        }
    }
    let damaged = store_state(&root);

    let check = |vm: &Vm| {
        let api = vm.api_as(&dana());
        for service in ["git-upload-pack", "git-receive-pack"] {
            let answer = api.get(&format!("{}/info/refs?service={service}", client.path));
            assert_api_error(&answer, 503, "unavailable");
        }
        for (rpc, who) in [(&upload, &reader), (&receive, &client)] {
            let answer = rpc.request(vm, who).send();
            assert_api_error(&answer, 503, "unavailable");
        }
        let checkout = api.get(&format!("/v1/applications/{APP}/source?commit={second}"));
        assert_api_error(&checkout, 503, "unavailable");
        let published = api.post(&format!("/v1/applications/{APP}/source"), &publication);
        assert_api_error(&published, 503, "unavailable");
        assert_eq!(
            store_state(&root),
            damaged,
            "the bound store changed while it was unavailable"
        );
        assert_eq!(
            audit(vm, &history),
            before_audit,
            "push audit changed while the bound store was unavailable"
        );
        assert_eq!(
            push_count(&db),
            pushes,
            "push rows changed while the bound store was unavailable"
        );
        assert_eq!(
            api.versions(APP),
            before_versions,
            "Versions changed while the bound store was unavailable"
        );
        match fault {
            BoundStoreFault::Repository => assert!(
                !repo.try_exists().unwrap(),
                "the missing repository came back while the store was unavailable"
            ),
            BoundStoreFault::Head => assert!(
                !repo.join("HEAD").try_exists().unwrap(),
                "the missing HEAD came back while the store was unavailable"
            ),
            BoundStoreFault::Empty => assert!(
                blackbox::storage::tree(&root).is_empty(),
                "the empty store gained entries while it was unavailable"
            ),
            BoundStoreFault::Foreign => assert!(
                !namespace.try_exists().unwrap(),
                "this installation's namespace appeared in another installation's store"
            ),
        }
    };

    let vm = Vm::start(&options);
    check(&vm);
    let vm = vm.restart();
    check(&vm);
    drop(vm);

    match fault {
        BoundStoreFault::Repository => fs::rename(&saved, &repo).unwrap(),
        BoundStoreFault::Head => fs::rename(&saved, repo.join("HEAD")).unwrap(),
        BoundStoreFault::Empty => {
            fs::remove_dir(&root).unwrap();
            fs::rename(&saved, &root).unwrap();
        }
        BoundStoreFault::Foreign => {
            let ForeignFixture {
                root: other_root,
                repository: relative,
                tip: sha,
                stopped: _stopped,
            } = foreign.take().unwrap();
            fs::rename(&root, &other_root).unwrap();
            fs::rename(&saved, &root).unwrap();
            assert_eq!(
                fs::read_to_string(other_root.join(&relative).join("refs/heads/main"))
                    .unwrap()
                    .trim(),
                sha,
                "another installation's repository changed while it was unavailable"
            );
            assert_eq!(
                store_state(&other_root),
                damaged,
                "another installation's store changed while it was unavailable"
            );
        }
    }
    assert_eq!(store_state(&root), before_root);

    let vm = Vm::start(&options);
    assert_eq!(store_state(&root), before_root);
    let api = vm.api_as(&dana());
    client.tip(&vm, &second);
    fetch_from_scratch(&vm, &first, "first");
    fetch_from_scratch(&vm, &second, "second");
    upload.request(&vm, &reader).send().expect_status(200);
    let old = api.get(&format!("/v1/applications/{APP}/source?commit={second}"));
    old.expect_status(200);
    let old = old.json();
    assert_eq!(old["git_commit"], second);
    assert!(old["pack"].as_str().is_some_and(|pack| !pack.is_empty()));

    let answer = api.post(&format!("/v1/applications/{APP}/source"), &publication);
    answer.expect_status(201);
    let published = answer.json();
    assert_eq!(published["application"], APP);
    assert_eq!(published["application_id"], publication["application_id"]);
    assert_eq!(published["git_commit"], next);
    assert!(
        published["receipt"]
            .as_str()
            .is_some_and(|receipt| !receipt.is_empty())
    );
    client.tip(&vm, &next);
    fetch_from_scratch(&vm, &next, "next");
    let expected = [
        (next.as_str(), "dana"),
        (second.as_str(), "dana"),
        (first.as_str(), "dana"),
    ];
    audit(&vm, &expected);
    assert_eq!(push_count(&db), "3");
    assert_eq!(api.versions(APP), before_versions);
    let new = api.get(&format!("/v1/applications/{APP}/source?commit={next}"));
    new.expect_status(200);
    assert_eq!(new.json()["git_commit"], next);
}

#[test]
fn same_owner_restores_the_original_remote_but_recreation_needs_a_new_one() {
    let vm = with_application(admin::start());
    let db = admin::platform_sql(&vm);
    let original = application_id(&db);
    let owner = vm.api_as(&dana());
    let (mut writer, first) = seeded(&vm);
    admin::delete(&owner, APP);
    admin::restore(&vm, APP);
    assert_eq!(application_id(&db), original);
    writer.tip(&vm, &first);
    let shared = writer.commit("shared base");
    writer.ok(&["push", &writer.remote(&vm), MAIN]);
    let path = writer.path.clone();
    admin::delete(&owner, APP);
    let vm = admin::restart_after_expiry(vm, APP);
    let current = vm.api_as(&dana().in_groups(&[BUILDERS]));
    admin::create_when_free(|| current.create_application(APP));
    assert_ne!(application_id(&db), original);
    writer.path = git_path(&vm);
    // Same account and same starting commit, with a fresh negotiation for
    // the replacement. Only the disposable test listener's port changed.
    writer.ok(&["push", &writer.remote(&vm), MAIN]);
    writer.tip(&vm, &shared);
    writer.commit("work for the original project");
    let saved = url(vm.address(), &path);
    let result = writer.git(&["push", &saved, MAIN]);
    let pushes = current
        .get(&format!("/v1/applications/{APP}/pushes"))
        .expect_status(200)
        .json();
    assert_eq!(
        pushes["pushes"].as_array().unwrap().len(),
        1,
        "saved remote: {:?}",
        result.status
    );
    assert!(!result.status.unwrap().success());
}

#[test]
fn expiry_reclaims_only_the_deleted_id_and_reuse_cannot_fetch_its_objects() {
    let vm = with_application(admin::start());
    let (old, sha) = seeded(&vm);
    let db = admin::platform_sql(&vm);
    let id = application_id(&db);
    let repo = repository(&vm);
    assert_eq!(repo.file_stem().unwrap().to_str().unwrap(), id);
    let owner = vm.api_as(&dana());
    owner.create_application("sibling").expect_status(201);
    let sibling_id = db
        .value("SELECT id FROM applications WHERE name='sibling'")
        .unwrap();
    let sibling_path = format!("/v1/applications/sibling/git/{sibling_id}");
    let sibling = |vm: &Vm| url(vm.address(), &sibling_path);
    let live = Client::new(&vm, Some(&dana()));
    live.init();
    let kept = live.commit("unrelated");
    live.ok(&["push", &sibling(&vm), MAIN]);
    let history = |vm: &Vm| {
        vm.api_as(&dana())
            .get("/v1/applications/sibling/pushes")
            .expect_status(200)
            .json()
    };
    let untouched = history(&vm);
    assert_eq!(untouched["pushes"][0]["git_commit"], kept);
    assert_eq!(push_count(&db), "2");
    admin::delete(&owner, APP);
    let vm = admin::restart_after_expiry(vm, APP);
    let new = vm.api_as(&alice());
    admin::create_when_free(|| new.create_application(APP));
    assert_ne!(application_id(&db), id);
    assert!(new.versions(APP).is_empty());
    let replacement = Client::new(&vm, Some(&alice()));
    replacement.init();
    assert!(
        replacement
            .ok(&["ls-remote", &replacement.remote(&vm)])
            .is_empty()
    );
    assert_eq!(
        new.get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json()["pushes"],
        serde_json::json!([])
    );
    replacement.denied(&["fetch", &replacement.remote(&vm), &sha]);
    old.denied(&["push", &old.remote(&vm), MAIN]);
    old.denied(&["push", &replacement.remote(&vm), MAIN]);
    let current = replacement.commit("replacement");
    replacement.ok(&["push", &replacement.remote(&vm), MAIN]);
    let vm = vm.restart();
    replacement.tip(&vm, &current);
    assert_eq!(
        vm.api_as(&alice())
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json()["pushes"][0]["git_commit"],
        current
    );
    assert_eq!(history(&vm), untouched);
    assert!(live.ok(&["ls-remote", &sibling(&vm)]).contains(&kept));
    assert_eq!(push_count(&db), "2");
    assert_eq!(
        fs::symlink_metadata(repo).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn expiry_removes_the_hosted_directory_without_following_links_to_external_git() {
    let vm = with_application(admin::start());
    let (old, sha) = seeded(&vm);
    let repo = repository(&vm);
    admin::delete(&vm.api_as(&dana()), APP);
    // Only the hosted bare repository belongs to the installation. The
    // target is the test's independent disposable working checkout.
    std::os::unix::fs::symlink(old.repo(), repo.join("external")).unwrap();
    let vm = admin::restart_after_expiry(vm, APP);
    admin::create_when_free(|| vm.api_as(&alice()).create_application(APP));
    assert_eq!(old.ok(&["rev-parse", "HEAD"]), sha);
    old.ok(&["fsck", "--full"]);
    assert_eq!(
        fs::read_to_string(old.repo().join("file")).unwrap(),
        "first"
    );
    assert_eq!(
        fs::symlink_metadata(repo).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn repeated_restarts_finish_one_expiry_across_version_file_and_push_batches() {
    let vm = with_application(admin::start());
    let (_client, sha) = seeded(&vm);
    let repo = repository(&vm);
    let db = admin::platform_sql(&vm);
    let owner = vm.api_as(&dana());
    let file = File::new("handler.txt", "handler\n");
    put_file(&owner, APP, &file.bytes).expect_status(201);
    let mut version = version_with(
        &blackbox::api::marked_bundle("old"),
        &static_member("handler", std::slice::from_ref(&file)),
    );
    version["git_commit"] = Value::String(sha);
    owner.send_version(APP, &version).expect_status(201);
    assert_eq!(
        db.value("SELECT count(*) FROM version_static_files")
            .as_deref(),
        Some("1")
    );
    admin::delete(&owner, APP);
    let stopped = blackbox::storage::kill(vm);
    // Only one real pack. The extra entries are empty and the 32 additional
    // Versions and 256 pushes copy this VM's own small disposable records.
    for n in 0..257 {
        fs::write(repo.join(format!("fixture-{n}")), []).unwrap();
    }
    db.batch(
        "INSERT INTO versions
        SELECT (jsonb_populate_record(v,jsonb_build_object('number',n))).*
        FROM versions v CROSS JOIN generate_series(2,33) n",
    );
    // Leave the static file's reference on the Version left after the first
    // batch, so deleting that batch does not cascade the reference away.
    db.batch("UPDATE version_static_files SET number=33 WHERE number=1");
    seed_many_static(&db, APP, &dana().id);
    db.batch(
        "INSERT INTO hosted_git_pushes (application_id, pushed_by, git_commit, receipt)
         SELECT application_id, pushed_by, git_commit, lpad(to_hex(n), 64, '0')
         FROM hosted_git_pushes CROSS JOIN generate_series(1,256) n",
    );
    assert_eq!(push_count(&db), "257");
    assert_eq!(
        db.value("SELECT count(*) FROM versions").as_deref(),
        Some("33")
    );
    let static_files_before = db.value("SELECT count(*) FROM static_files");
    let static_file_pieces_before = db.value("SELECT count(*) FROM static_file_pieces");
    let version_static_files_before = db.value("SELECT count(*) FROM version_static_files");
    assert_eq!(static_files_before.as_deref(), Some("301"));
    assert_eq!(static_file_pieces_before.as_deref(), Some("451"));
    assert_eq!(version_static_files_before.as_deref(), Some("1"));
    // Let each table commit one nonempty batch, then stop its next one.
    // Neither the order of the tables nor the worker's pace matters.
    db.batch("CREATE TABLE checkpoints (relation text PRIMARY KEY, amount integer, released boolean DEFAULT false);
        CREATE FUNCTION checkpoint() RETURNS trigger LANGUAGE plpgsql AS $$
        DECLARE removed integer := (SELECT count(*) FROM previous);
        BEGIN
          IF removed > TG_ARGV[0]::integer THEN RAISE EXCEPTION 'oversized cleanup'; END IF;
          IF removed = 0 THEN RETURN NULL; END IF;
          IF EXISTS (SELECT FROM checkpoints WHERE relation=TG_TABLE_NAME AND NOT released)
          THEN RAISE EXCEPTION 'fixture interruption'; END IF;
          INSERT INTO checkpoints(relation,amount) VALUES (TG_TABLE_NAME, removed)
            ON CONFLICT DO NOTHING;
          RETURN NULL;
        END $$;
        CREATE TRIGGER pause_versions AFTER DELETE ON versions
          REFERENCING OLD TABLE AS previous FOR EACH STATEMENT EXECUTE FUNCTION checkpoint('32');
        CREATE TRIGGER pause_pushes AFTER DELETE ON hosted_git_pushes
          REFERENCING OLD TABLE AS previous FOR EACH STATEMENT EXECUTE FUNCTION checkpoint('256');
        CREATE TRIGGER pause_static_file_pieces AFTER DELETE ON static_file_pieces
          REFERENCING OLD TABLE AS previous FOR EACH STATEMENT EXECUTE FUNCTION checkpoint('256');
        CREATE TRIGGER pause_static_files AFTER DELETE ON static_files
          REFERENCING OLD TABLE AS previous FOR EACH STATEMENT EXECUTE FUNCTION checkpoint('256')");
    admin::expire(&db, APP);
    let mut vm = stopped.start();
    let mut seen = BTreeSet::new();
    while seen.len() < 4 {
        let table = wait::until(
            "one committed cleanup batch",
            Duration::from_secs(30),
            Duration::from_millis(50),
            || {
                db.value(
                    "SELECT relation FROM checkpoints WHERE NOT released ORDER BY relation LIMIT 1",
                )
            },
        );
        assert!(
            seen.insert(table.clone()),
            "cleanup checkpoint for {table} appeared twice"
        );
        assert_api_error(
            &vm.api_as(&alice()).create_application(APP),
            409,
            "name-taken",
        );
        if table == "versions" {
            assert!(repo.try_exists().unwrap());
        }
        let stopped = blackbox::storage::kill(vm);
        let remaining = match table.as_str() {
            "versions" => "SELECT count(*) BETWEEN 1 AND 32 FROM versions",
            "hosted_git_pushes" => "SELECT count(*) BETWEEN 1 AND 256 FROM hosted_git_pushes",
            "static_file_pieces" => "SELECT count(*) BETWEEN 1 AND 256 FROM static_file_pieces",
            "static_files" => "SELECT count(*) BETWEEN 1 AND 256 FROM static_files",
            _ => panic!("unexpected cleanup table"),
        };
        assert_eq!(db.value(remaining).as_deref(), Some("t"));
        if table == "versions" {
            assert_eq!(
                db.value("SELECT count(*) FROM static_files"),
                static_files_before
            );
            assert_eq!(
                db.value("SELECT count(*) FROM static_file_pieces"),
                static_file_pieces_before
            );
            assert_eq!(
                db.value("SELECT count(*) FROM version_static_files"),
                version_static_files_before
            );
        }
        db.batch(&format!(
            "UPDATE checkpoints SET released=true WHERE relation='{table}'"
        ));
        vm = stopped.start();
    }
    let expected: BTreeSet<String> = [
        "versions",
        "hosted_git_pushes",
        "static_file_pieces",
        "static_files",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(seen, expected);
    assert_eq!(
        db.value("SELECT count(*) FROM checkpoints").as_deref(),
        Some("4")
    );
    assert_reclaimed(&vm, &db, &repo);
    for table in [
        "versions",
        "version_static_files",
        "hosted_git_pushes",
        "static_file_pieces",
        "static_files",
    ] {
        assert_eq!(
            db.value(&format!("SELECT count(*) FROM {table}"))
                .as_deref(),
            Some("0"),
            "{table} rows remain after expiry"
        );
    }
}

#[test]
fn a_lost_sql_reply_after_removing_hosted_files_survives_restart() {
    // This test alone owns this Postgres and its simulated standby.
    let held = blackbox::lost_answer::HeldPostgres::start();
    let platform = held.platform("git_retirement");
    let vm = with_application(Vm::start(&admin::options().platform(&platform)));
    let (_client, _sha) = seeded(&vm);
    let repo = repository(&vm);
    let db = admin::platform_sql(&vm);
    admin::delete(&vm.api_as(&dana()), APP);
    // Hold this particular acknowledgement before COMMIT. A real COMMIT
    // then waits on synchronous replication until after the VM is killed.
    db.batch(
        "SELECT pg_advisory_lock(52030);
        CREATE FUNCTION pause_ack() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN PERFORM pg_advisory_xact_lock(52030); RETURN OLD; END $$;
        CREATE TRIGGER pause_ack AFTER DELETE ON hosted_git_pushes
        FOR EACH ROW EXECUTE FUNCTION pause_ack()",
    );
    let vm = admin::restart_after_expiry(vm, APP);
    let pid = wait::until(
        "push acknowledgement blocked",
        LIMIT,
        Duration::from_millis(20),
        || {
            db.value("SELECT pid FROM pg_locks WHERE locktype='advisory' AND objid=52030 AND NOT granted")
        },
    );
    assert!(!repo.try_exists().unwrap());
    held.hold();
    db.batch("SELECT pg_advisory_unlock(52030)");
    wait::until(
        "hosted cleanup COMMIT waiting for its reply",
        LIMIT,
        Duration::from_millis(20),
        || {
            db.value(&format!(
                "SELECT 1 FROM pg_stat_activity WHERE pid={pid} AND wait_event='SyncRep'"
            ))
        },
    );
    let stopped = blackbox::storage::kill(vm);
    held.let_through();
    held.wait_until_none_waiting("hosted cleanup");
    assert_eq!(push_count(&db), "0");
    db.batch("DROP FUNCTION pause_ack() CASCADE");
    let vm = stopped.start();
    assert_reclaimed(&vm, &db, &repo);
}

#[test]
fn interrupted_push_removal_retries_after_restart() {
    let vm = with_application(admin::start());
    let (_client, _first) = seeded(&vm);
    let repo = repository(&vm);
    let db = admin::platform_sql(&vm);
    admin::delete(&vm.api_as(&dana()), APP);
    // Sequence advances survive rollback. Kill only after seeing a real
    // attempt to remove this repository's last durable push record.
    db.batch(
        "CREATE SEQUENCE cleanup_attempts;
        CREATE FUNCTION interrupt_cleanup() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN PERFORM nextval('cleanup_attempts'); RAISE EXCEPTION 'fixture interruption'; END $$;
        CREATE TRIGGER interrupt_cleanup BEFORE DELETE ON hosted_git_pushes
        FOR EACH ROW EXECUTE FUNCTION interrupt_cleanup()",
    );
    let vm = admin::restart_after_expiry(vm, APP);
    wait::until(
        "attempt to reclaim hosted pushes",
        LIMIT,
        Duration::from_millis(100),
        || db.value("SELECT last_value FROM cleanup_attempts WHERE is_called"),
    );
    let stopped = blackbox::storage::kill(vm);
    assert_eq!(push_count(&db), "1");
    assert!(
        !repo.try_exists().unwrap(),
        "fixture must interrupt SQL after file removal"
    );
    db.batch("DROP FUNCTION interrupt_cleanup() CASCADE");
    let vm = stopped.start();
    admin::create_when_free(|| vm.api_as(&dana()).create_application(APP));
    wait::until(
        "retry hosted cleanup",
        LIMIT,
        Duration::from_millis(100),
        || (push_count(&db) == "0" && !repo.try_exists().unwrap()).then_some(()),
    );
    audit(&vm, &[]);
}

#[test]
fn native_push_clone_fetch_force_and_fetch_a_previous_tip_from_a_fresh_repository() {
    let vm = installation();
    let (owner, first) = seeded(&vm);
    let remote = owner.remote(&vm);
    contributors_ok(&vm.api_as(&dana()), &vm, APP, &add(&[user("alice")]));
    let other = Client::new(&vm, Some(&alice()));
    other.ok(&["clone", &remote, "repo"]);
    assert_eq!(other.ok(&["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(other.ok(&["rev-parse", "HEAD"]), first);
    assert_eq!(other.ok(&["remote", "get-url", "origin"]), remote);
    let second = other.commit("second");
    assert_eq!(
        other.ok(&["show", "-s", "--format=%an:%cn"]),
        format!("{AUTHOR}:{AUTHOR}")
    );
    other.ok(&["push", "origin", MAIN]);
    owner.ok(&["fetch", &remote, "refs/heads/main"]);
    assert_eq!(owner.ok(&["rev-parse", "FETCH_HEAD"]), second);
    assert_eq!(owner.ok(&["show", "FETCH_HEAD:file"]), "second");
    owner.ok(&["switch", "--orphan", "replacement"]);
    let new = owner.commit("new root");
    owner.denied(&["push", &remote, MAIN]);
    owner.ok(&["push", "--force", &remote, MAIN]);
    let expected = [
        (new.as_str(), "dana"),
        (second.as_str(), "alice"),
        (first.as_str(), "dana"),
    ];
    let before = audit(&vm, &expected);
    drop(owner);
    drop(other);
    let vm = vm.restart();
    let fresh = Client::new(&vm, Some(&alice()));
    fresh.init();
    fresh.tip(&vm, &new);
    for (sha, text) in [(&first, "first"), (&second, "second")] {
        fresh.denied(&["cat-file", "-e", sha]);
        fresh.ok(&["fetch", &fresh.remote(&vm), sha]);
        assert_eq!(fresh.ok(&["rev-parse", "FETCH_HEAD"]), *sha);
        assert_eq!(fresh.ok(&["show", "FETCH_HEAD:file"]), text);
    }
    assert_eq!(audit(&vm, &expected), before);
}

#[test]
fn only_main_can_change_and_it_cannot_be_deleted() {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let remote = client.remote(&vm);
    client.commit("not published");
    for spec in [
        ":refs/heads/main",
        "HEAD:refs/heads/other",
        "HEAD:refs/tags/other",
    ] {
        client.denied(&["push", &remote, spec]);
        client.tip(&vm, &first);
    }
    assert!(
        client
            .ok(&["ls-remote", &remote, "refs/heads/other", "refs/tags/other"])
            .is_empty()
    );
    audit(&vm, &[(&first, "dana")]);
}

fn forbidden(client: &Client, vm: &Vm) {
    let remote = client.remote(vm);
    client.denied(&["ls-remote", &remote]);
    client.denied(&["fetch", &remote, "refs/heads/main"]);
    client.denied(&["push", "--force", &remote, MAIN]);
    for service in ["git-upload-pack", "git-receive-pack"] {
        let request = vm.api_request(&format!("{}/info/refs?service={service}", client.path));
        let request = match &client.credential {
            Some(secret) => request.bearer(secret),
            None => request,
        };
        assert!(matches!(request.send().status, 401 | 403));
    }
}

#[test]
fn discovery_and_post_both_require_current_contributor_standing() {
    let vm = installation();
    let (owner, first) = seeded(&vm);
    let unsigned = Client::new(&vm, None);
    unsigned.init();
    unsigned.commit("anonymous");
    forbidden(&unsigned, &vm);
    let api = vm.api_as(&dana());
    let members = [user("alice")];
    share_ok(&api, &vm, APP, &add(&members));
    let other = Client::new(&vm, Some(&alice()));
    other.init();
    other.commit("shared");
    forbidden(&other, &vm);
    contributors_ok(&api, &vm, APP, &add(&members));
    other.ok(&["fetch", &other.remote(&vm), "refs/heads/main"]);
    other.ok(&["reset", "--hard", "FETCH_HEAD"]);
    other.commit("before removal");
    let pending = capture(&vm, &other, "git-receive-pack");
    let reader = Client::new(&vm, Some(&alice()));
    reader.init();
    let fetch = capture(&vm, &reader, "git-upload-pack");
    contributors_ok(&api, &vm, APP, &remove(&members));
    for (rpc, client) in [(pending, &other), (fetch, &reader)] {
        assert_eq!(rpc.request(&vm, client).send().status, 403);
    }
    forbidden(&other, &vm);
    owner.tip(&vm, &first);
    audit(&vm, &[(&first, "dana")]);
}

struct Rpc {
    path: String,
    service: &'static str,
    body: Vec<u8>,
}

impl Rpc {
    fn assert_hidden(&self, vm: &Vm, client: &Client, path: &str) {
        let discovery = vm
            .api_request(&format!("{path}/info/refs?service={}", self.service))
            .bearer(client.credential.as_deref().unwrap());
        for request in [discovery, self.at(vm, client, path)] {
            let answer = request.send();
            answer.expect_status(404);
            assert!(answer.header("location").is_none());
        }
    }

    fn request(&self, vm: &Vm, client: &Client) -> Request {
        self.at(vm, client, &self.path)
    }

    fn at(&self, vm: &Vm, client: &Client, path: &str) -> Request {
        vm.api_request(&format!("{path}/{}", self.service))
            .bearer(client.credential.as_deref().unwrap())
            .method("POST")
            .header(
                "Content-Type",
                format!("application/x-{}-request", self.service),
            )
            .header("Accept", format!("application/x-{}-result", self.service))
            .body(&self.body)
            .timeout(LIMIT)
    }
}

// Give real Git the installation's v0 advertisement, then stop before the
// POST reaches the installation. This fixes the expected old tip without
// relying on scheduling. The stand-in never receives a credential.
fn capture(vm: &Vm, client: &Client, service: &'static str) -> Rpc {
    let path = client.path.clone();
    let discovery = format!("{path}/info/refs?service={service}");
    let post = format!("POST {path}/{service} ");
    let ad = vm
        .api_request(&discovery)
        .bearer(client.credential.as_deref().unwrap())
        .send();
    ad.expect_status(200);
    let (sender, receiver) = sync_channel(1);
    let server = Acceptor::start(move |mut stream| {
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        let bytes = read_head_lossy(&mut stream);
        let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
            return;
        };
        let head = std::str::from_utf8(&bytes[..end]).unwrap();
        if head.starts_with(&format!("GET {discovery} ")) {
            write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-{service}-advertisement\r\nContent-Length: {}\r\n\r\n", ad.body().len()).unwrap();
            stream.write_all(ad.body()).unwrap();
            return;
        }
        assert!(head.starts_with(&post));
        let length = head
            .lines()
            .filter_map(|s| s.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .unwrap()
            .1
            .trim()
            .parse::<usize>()
            .unwrap();
        assert!((1..=128 * 1024).contains(&length));
        let mut body = vec![0; length];
        bytes[end + 4..]
            .chain(stream)
            .read_exact(&mut body)
            .unwrap();
        sender.try_send(body).unwrap();
    });
    let remote = url(server.address(), &path);
    let verb = if service == "git-receive-pack" {
        "push"
    } else {
        "fetch"
    };
    let spec = if verb == "push" {
        MAIN
    } else {
        "refs/heads/main"
    };
    client.denied(&["-c", "protocol.version=0", verb, &remote, spec]);
    let body = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("native Git POST");
    Rpc {
        path,
        service,
        body,
    }
}

#[test]
fn simultaneous_updates_from_one_old_tip_publish_exactly_one_new_tip_and_record() {
    let vm = installation();
    let (left, first) = seeded(&vm);
    contributors_ok(&vm.api_as(&dana()), &vm, APP, &add(&[user("alice")]));
    let right = Client::new(&vm, Some(&alice()));
    right.ok(&["clone", &right.remote(&vm), "repo"]);
    let a = left.commit("left");
    let b = right.commit("right");
    let one = capture(&vm, &left, "git-receive-pack").request(&vm, &left);
    let two = capture(&vm, &right, "git-receive-pack").request(&vm, &right);
    let (a_reply, b_reply) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| one.send());
        let reply = two.send();
        (worker.join().unwrap(), reply)
    });
    let accepted =
        |r: &blackbox::http::Response| r.status == 200 && r.text().contains("ok refs/heads/main");
    assert_ne!(accepted(&a_reply), accepted(&b_reply));
    let winner = if accepted(&a_reply) {
        (a.as_str(), "dana")
    } else {
        (b.as_str(), "alice")
    };
    left.tip(&vm, winner.0);
    audit(&vm, &[winner, (&first, "dana")]);
}

fn send_without_reading(vm: &Vm, client: &Client) -> std::net::TcpStream {
    let rpc = capture(vm, client, "git-receive-pack");
    let mut socket = std::net::TcpStream::connect_timeout(&vm.address(), LIMIT).unwrap();
    socket.set_write_timeout(Some(LIMIT)).unwrap();
    write!(socket, "POST {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/x-git-receive-pack-request\r\nAccept: application/x-git-receive-pack-result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        format_args!("{}/{}", rpc.path, rpc.service), vm.api_host(), client.credential.as_deref().unwrap(), rpc.body.len()).unwrap();
    socket.write_all(&rpc.body).unwrap();
    socket
}

#[test]
fn restart_during_receive_pack_recovers_one_consistent_tip_and_accepts_a_retry() {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let next = client.commit("interrupted publication");
    // ProcessGuard kills the disposable server. Either side of the commit
    // is valid; a split between the ref and its record is never valid.
    let pending = send_without_reading(&vm, &client);
    let vm = vm.restart();
    drop(pending);
    let remote = client.remote(&vm);
    let expected = [(next.as_str(), "dana"), (first.as_str(), "dana")];
    let observed = client.ok(&["ls-remote", &remote, "refs/heads/main"]);
    if observed == format!("{first}\trefs/heads/main") {
        audit(&vm, &expected[1..]);
    } else {
        client.tip(&vm, &next);
        audit(&vm, &expected);
    }
    client.ok(&["push", &remote, MAIN]);
    client.tip(&vm, &next);
    audit(&vm, &expected);
}

#[test]
fn a_lost_receive_pack_reply_then_retry_and_restart_keep_ref_and_audit_together() {
    let vm = installation();
    let (client, first) = seeded(&vm);
    let next = client.commit("lost reply");
    let socket = send_without_reading(&vm, &client);
    // Wait for the reply to be available without consuming it. Otherwise
    // publication could race the two independent observations below.
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    assert_eq!(socket.peek(&mut [0]).unwrap(), 1);
    drop(socket);
    let remote = client.remote(&vm);
    let observed = client.ok(&["ls-remote", &remote, "refs/heads/main"]);
    let expected = [(next.as_str(), "dana"), (first.as_str(), "dana")];
    if observed == format!("{first}\trefs/heads/main") {
        audit(&vm, &expected[1..]);
    } else {
        client.tip(&vm, &next);
        audit(&vm, &expected);
    }
    client.ok(&["push", &remote, MAIN]);
    let after = audit(&vm, &expected);
    client.ok(&["push", &remote, MAIN]);
    assert_eq!(audit(&vm, &expected), after);
    let vm = vm.restart();
    let fresh = Client::new(&vm, Some(&dana()));
    fresh.tip(&vm, &next);
    assert_eq!(audit(&vm, &expected), after);
}

#[test]
fn both_git_services_require_a_canonical_application_id_without_redirects() {
    let vm = installation();
    let (writer, first) = seeded(&vm);
    writer.commit("next");
    let reader = Client::new(&vm, Some(&dana()));
    reader.init();
    let base = format!("/v1/applications/{APP}/git");
    let id = application_id(&admin::platform_sql(&vm));
    for (rpc, client) in [
        (capture(&vm, &reader, "git-upload-pack"), &reader),
        (capture(&vm, &writer, "git-receive-pack"), &writer),
    ] {
        for path in [
            base.clone(),
            format!("{base}/0"),
            format!("{base}/0{id}"),
            format!("{base}/+{id}"),
        ] {
            rpc.assert_hidden(&vm, client, &path);
        }
    }
    writer.tip(&vm, &first);
    audit(&vm, &[(&first, "dana")]);
}

#[test]
fn discovery_requires_a_smart_service_and_never_redirects_to_dumb_git() {
    let vm = installation();
    let api = vm.api_as(&dana());
    let path = git_path(&vm);
    for service in ["git-upload-pack", "git-receive-pack"] {
        let ad = api.get(&format!("{path}/info/refs?service={service}"));
        ad.expect_status(200);
        let mime = format!("application/x-{service}-advertisement");
        assert_eq!(ad.header("content-type"), Some(mime.as_str()));
        assert!(ad.body().starts_with(
            format!("{:04x}# service={service}\n0000", 15 + service.len()).as_bytes()
        ));
    }
    for suffix in ["HEAD", "info/refs", "objects/info/packs", "config"] {
        let answer = api.get(&format!("{path}/{suffix}"));
        assert!(
            (400..500).contains(&answer.status),
            "{suffix}: {}",
            answer.status
        );
        assert!(answer.header("location").is_none());
    }
}

#[test]
fn cold_restore_recovers_a_committed_pending_pack_and_displaced_tips() {
    use std::os::unix::fs::MetadataExt;

    let vm = installation();
    let (client, first) = seeded(&vm);
    let middle = client.commit("middle");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    let repo = repository(&vm);
    let prior = installed(&repo);
    let refs = files(&repo.join("refs"));
    client.ok(&["switch", "--orphan", "replacement"]);
    let latest = client.commit("latest");
    client.ok(&["push", "--force", &client.remote(&vm), MAIN]);
    let expected = [
        (latest.as_str(), "dana"),
        (middle.as_str(), "dana"),
        (first.as_str(), "dana"),
    ];
    let committed = audit(&vm, &expected);
    let options = vm.options().clone().platform(vm.platform());
    drop(client);
    drop(vm);

    // Keep this disposable platform's matching SQL frozen. Reconstruct a
    // stop after commit with only the pack linked into objects, before refs.
    let pair: Vec<_> = installed(&repo).difference(&prior).cloned().collect();
    assert_eq!(pair.len(), 2);
    let pending = repo.join("pending/pack");
    fs::create_dir_all(&pending).unwrap();
    for file in &pair {
        let saved = pending.join(file.file_name().unwrap());
        if !saved.exists() {
            fs::hard_link(file, saved).unwrap();
        }
        if file.extension().unwrap() == "idx" {
            fs::remove_file(file).unwrap();
        }
    }
    let retained: Vec<_> = files(&repo.join("refs"))
        .difference(&refs)
        .cloned()
        .collect();
    assert_eq!(retained.len(), 1);
    fs::remove_file(&retained[0]).unwrap();
    fs::write(repo.join("refs/heads/main"), format!("{middle}\n")).unwrap();

    let root = repo.parent().unwrap().parent().unwrap();
    let before = files(root);
    assert!(
        before.iter().any(|p| !p.starts_with(&repo)
            && p.file_name().unwrap().as_encoded_bytes().starts_with(b".")),
        "include the hidden installation identity"
    );
    let backup = Machine::new();
    let copy = backup.root().join("git-backup");
    let archive = |from: &Path, to: &Path| {
        let mut cp = Command::new("/usr/bin/cp");
        cp.env_clear().args(["-a", "--"]).arg(from).arg(to);
        let result = run_to_exit(cp, LIMIT).unwrap();
        assert!(
            result.status.is_some_and(|s| s.success()),
            "{}",
            result.stderr
        );
    };
    archive(root, &copy);
    fs::remove_dir_all(root).unwrap();
    archive(&copy, root);
    assert_eq!(files(root), before);
    for restored in &before {
        let saved = copy.join(restored.strip_prefix(root).unwrap());
        let original = fs::metadata(&saved).unwrap();
        let current = fs::metadata(restored).unwrap();
        assert_eq!(original.uid(), current.uid());
        assert_eq!(original.gid(), current.gid());
        assert_eq!(original.mode(), current.mode());
        assert!(fs::read(&saved).unwrap() == fs::read(restored).unwrap());
    }
    let pack = pair
        .iter()
        .find(|p| p.extension().unwrap() == "pack")
        .unwrap();
    let linked = pending.join(pack.file_name().unwrap());
    assert_eq!(
        fs::metadata(pack).unwrap().ino(),
        fs::metadata(linked).unwrap().ino()
    );
    let vm = Vm::start(&options);
    Client::new(&vm, Some(&dana())).tip(&vm, &latest);
    assert_eq!(audit(&vm, &expected), committed);
    assert!(pair.iter().all(|p| p.is_file()));
    assert_eq!(fs::read_to_string(&retained[0]).unwrap().trim(), latest);
    for (sha, text) in [(&first, "first"), (&middle, "middle"), (&latest, "latest")] {
        fetch_from_scratch(&vm, sha, text);
    }
}
