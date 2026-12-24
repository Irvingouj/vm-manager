//! CONTRACT.md, "Building static files at deploy". Real npm, no dependencies.

use std::fs;

use blackbox::api::assert_api_error;
use blackbox::deploy::{
    BUILDERS, Deployed, NOTES_WITH_TITLE_AND_TAGS_SCHEMA_TS, commit_all, deploy, deploy_in_words,
    deploy_with_env, generated, git_ok, head, notes_project, own, project_tree, signed_in, status,
    versions_of,
};
use blackbox::people::dana;
use blackbox::project::Report;
use blackbox::sdk::TempProject;
use blackbox::static_files::{
    APP, File, STATIC_PUBLIC, assert_file_answer, get, manifest_with, sha256_hex, static_project,
};
use blackbox::tool::Run;
use blackbox::vm::vm;
use serde_json::json;

const BUILD: &[&str] = &["--build-static"];
const LOCK: &str = r#"{"name":"frontend","version":"1.0.0","lockfileVersion":3,
  "packages":{"":{"name":"frontend","version":"1.0.0"}}}"#;

fn frontend(project: &TempProject, script: &str) {
    // A normal npm ci would fail on the install hook.
    project.write(
        "package.json",
        r#"{"name":"frontend","version":"1.0.0","private":true,
      "scripts":{"install":"node -e \"process.exit(41)\"","build":"node browser/build.cjs"}}"#,
    );
    project.write("package-lock.json", LOCK);
    project.write("browser/build.cjs", script);
    commit_all(&project.dir, "frontend");
}

fn failed(run: &Run) -> String {
    for stream in [&run.stdout, &run.stderr] {
        assert!(
            !stream.contains("private-child-output"),
            "child output leaked"
        );
    }
    run.json_error(1, "static-build-failed")
}

#[test]
fn committed_executable_browser_script_runs_directly() {
    use std::os::unix::fs::PermissionsExt;

    let vm = vm();
    let machine = signed_in(&vm);
    let p = static_project("build-executable", APP, Some(STATIC_PUBLIC), &[]);
    p.write(
        "package.json",
        r#"{"name":"frontend","version":"1.0.0","scripts":{"build":"./browser/build.sh"}}"#,
    );
    p.write("package-lock.json", LOCK);
    let script = "browser/build.sh";
    p.write(
        script,
        "#!/bin/sh\nmkdir public && printf built > public/index.html\n",
    );
    fs::set_permissions(p.path(script), fs::Permissions::from_mode(0o755)).unwrap();
    commit_all(&p.dir, "executable browser script");
    assert!(git_ok(&p.dir, &["ls-tree", "HEAD", "--", script]).starts_with("100755 "));

    Deployed::of(&deploy(
        &machine,
        &p.dir,
        &["--build-static", "--allow-source-upload"],
    ));
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .share_with_everyone(APP);
    assert_eq!(get(&vm, "/index.html").text(), "built");
}

#[test]
fn invalid_manifest_keeps_its_check_finding_before_the_build() {
    let vm = vm();
    let machine = signed_in(&vm);
    let p = static_project(
        "build-invalid-manifest",
        APP,
        Some("{ directory: 42 }"),
        &[],
    );
    frontend(&p, "process.exit(19)");

    Report::failed(&deploy(&machine, &p.dir, BUILD)).problem("manifest", "manifest-invalid");
}

#[test]
fn replacement_commit_cannot_hide_staged_browser_changes() {
    let vm = vm();
    let machine = signed_in(&vm);
    let p = static_project("build-replace", APP, Some(STATIC_PUBLIC), &[]);
    let revision = "browser/revision";
    p.write(revision, "old");
    frontend(
        &p,
        "const fs=require('fs'); fs.mkdirSync('public'); fs.copyFileSync('browser/revision','public/index.html');",
    );
    let old = head(&p.dir);
    p.write(revision, "new");
    let new = commit_all(&p.dir, "new browser revision");
    git_ok(&p.dir, &["reset", "--soft", &old]);
    git_ok(&p.dir, &["replace", &old, &new]);
    assert_eq!(head(&p.dir), old);
    assert_eq!(status(&p.dir), "");
    assert_eq!(
        git_ok(
            &p.dir,
            &["--no-replace-objects", "diff", "--cached", "--name-only"]
        )
        .trim(),
        revision
    );

    deploy(&machine, &p.dir, BUILD).json_error(1, "uncommitted-changes");
}

#[test]
fn committed_inputs_only_and_each_version_keeps_its_own_chunks() {
    let vm = vm();
    let machine = signed_in(&vm);
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let p = static_project("build-chunks", APP, Some(STATIC_PUBLIC), &[]);
    frontend(
        &p,
        r#"
const fs = require('node:fs');
const path = require('node:path');
if (process.env.npm_lifecycle_event !== 'build') process.exit(42);
for (const key of ['NPM_TOKEN','AWS_SECRET_ACCESS_KEY','DATABASE_URL','VIBE_BUILD_CANARY'])
  if (key in process.env) process.exit(43);
for (const name of ['public','browser/ignored.txt','.npmrc','.env','manifest.ts','src/index.ts',
                    'resources/private.txt','.vibe/sign-in','.vibe/packages/other.tgz',
                    'node_modules/stale','browser/node_modules/stale','browser/.env',
                    'browser/src/.hidden/value','browser/src/.secret','root.txt',
                    path.join(process.env.HOME, 'home-marker')])
  if (fs.existsSync(name)) process.exit(44);
if (process.env.npm_config_cache && fs.existsSync(path.join(process.env.npm_config_cache,'cache-marker')))
  process.exit(45);
const rev = fs.readFileSync('browser/src/revision','utf8');
fs.mkdirSync('public/assets',{recursive:true});
fs.writeFileSync('public/index.html',rev);
fs.writeFileSync('public/assets/main.js','main-'+rev);
fs.writeFileSync('public/assets/'+rev+'.js','chunk-'+rev);
fs.writeFileSync('public/.hidden','not carried');
"#,
    );
    p.write("browser/src/revision", "old");
    p.write(".npmrc", "fund=false\n");
    p.write("public/stale.js", "committed stale");
    for path in [
        ".env",
        "root.txt",
        "resources/private.txt",
        ".vibe/sign-in",
        ".vibe/packages/other.tgz",
        "node_modules/stale",
        "browser/node_modules/stale",
        "browser/.env",
        "browser/src/.hidden/value",
        "browser/src/.secret",
    ] {
        p.write(path, "private fixture");
    }
    p.write(
        ".gitignore",
        "browser/ignored.txt\n/public/\nnode_modules/\n",
    );
    git_ok(&p.dir, &["add", "-f", "."]);
    let first = commit_all(&p.dir, "first chunks");
    // A clean status alone cannot prove the build read the committed bytes.
    let revision = "browser/src/revision";
    git_ok(&p.dir, &["update-index", "--assume-unchanged", revision]);
    p.write(revision, "worktree-only");
    p.write("browser/ignored.txt", "ignored source");
    p.write("public/ignored.js", "ignored output");
    assert_eq!(status(&p.dir), "");
    fs::write(machine.home().join("home-marker"), "local").unwrap();
    let cache = machine.root().join("builder-cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("cache-marker"), "local").unwrap();
    let before = project_tree(&p.dir);
    let run = deploy_with_env(
        &machine,
        &p.dir,
        &["--build-static", "--allow-source-upload"],
        &[
            ("NPM_TOKEN", "dummy"),
            ("AWS_SECRET_ACCESS_KEY", "dummy"),
            ("DATABASE_URL", "dummy"),
            ("VIBE_BUILD_CANARY", "dummy"),
            ("npm_config_cache", cache.to_str().unwrap()),
        ],
    );
    assert_eq!(Deployed::of(&run).git_commit, first);
    assert_eq!(project_tree(&p.dir), before);
    assert_eq!(status(&p.dir), "");
    api.share_with_everyone(APP);
    let inventory = |version: usize, commit: &str, rev: &str| {
        let files = [
            File::new("assets/main.js", format!("main-{rev}")),
            File::new(&format!("assets/{rev}.js"), format!("chunk-{rev}")),
            File::new("index.html", rev),
        ];
        assert_eq!(api.versions(APP)[version - 1]["git_commit"], commit);
        let listing = api
            .get(&format!("/v1/applications/{APP}/versions/{version}/static"))
            .expect_status(200)
            .json();
        assert_eq!(
            listing["files"],
            json!(files.iter().map(File::entry).collect::<Vec<_>>())
        );
        let mut input = String::new();
        for file in files {
            assert_file_answer(&get(&vm, &format!("/{}", file.path)), &file, rev);
            input.push_str(&format!("{}\0{}\n", file.path, file.sha256()));
        }
        sha256_hex(input.as_bytes())
    };
    assert_eq!(run.json()["static"]["sha256"], inventory(1, &first, "old"));
    git_ok(&p.dir, &["update-index", "--no-assume-unchanged", revision]);
    git_ok(&p.dir, &["restore", "--", revision]);
    assert_eq!(status(&p.dir), "");
    p.write(revision, "new");
    deploy(&machine, &p.dir, BUILD).json_error(1, "uncommitted-changes");
    let second = commit_all(&p.dir, "replace and delete chunks");
    let words = deploy_in_words(
        &machine,
        &p.dir,
        &["--build-static", "--allow-source-upload"],
    )
    .ok_text();
    assert!(words.contains(&inventory(2, &second, "new")));
    let deleted = |path: &str| {
        let response = get(&vm, path);
        assert_eq!(response.status, 200);
        assert_eq!(response.text(), format!("handler:GET:{path}:rita"));
    };
    deleted("/assets/old.js");
    drop(p);
    machine.run(&["go-back", APP, "--json"]).ok_json();
    inventory(1, &first, "old");
    deleted("/assets/new.js");
}

#[test]
fn default_reads_public_and_failed_build_cannot_apply_pending_migration() {
    let vm = vm();
    let machine = signed_in(&vm);
    let p = notes_project(&machine, "build-migrations", APP);
    p.write("manifest.ts", &manifest_with(APP, Some(STATIC_PUBLIC)));
    p.write("public/index.html", "prebuilt");
    frontend(
        &p,
        r#"
console.log('private-child-output');
console.error('private-child-output');
process.exit(19);
"#,
    );
    Deployed::of(&deploy(&machine, &p.dir, &["--allow-source-upload"]));
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .share_with_everyone(APP);
    assert_eq!(get(&vm, "/index.html").text(), "prebuilt");
    generated(&machine, &p, NOTES_WITH_TITLE_AND_TAGS_SCHEMA_TS, &[]);
    commit_all(&p.dir, "pending tags");
    let db = own(&vm, APP);
    assert!(!db.has_table("tags"));
    let message = failed(&deploy(&machine, &p.dir, BUILD));
    assert!(message.contains("build"), "{message}");
    assert_eq!(versions_of(&vm, APP), (1, json!(1)));
    assert!(!db.has_table("tags"));
    assert_eq!(get(&vm, "/index.html").text(), "prebuilt");
    frontend(
        &p,
        "const fs=require('fs'); fs.mkdirSync('public'); fs.writeFileSync('public/index.html','built');",
    );
    Deployed::of(&deploy(
        &machine,
        &p.dir,
        &["--build-static", "--allow-source-upload"],
    ));
    assert!(db.has_table("tags"));
    assert_eq!(get(&vm, "/index.html").text(), "built");
}

#[test]
fn inputs_must_be_committed_regular_files_and_ci_must_succeed() {
    let vm = vm();
    let machine = signed_in(&vm);
    let p = static_project("build-inputs", APP, Some(STATIC_PUBLIC), &[]);
    frontend(
        &p,
        "const fs=require('fs'); fs.mkdirSync('public'); fs.writeFileSync('public/out','ok');",
    );
    let refuse = || {
        assert_eq!(status(&p.dir), "");
        let message = failed(&deploy(&machine, &p.dir, BUILD));
        assert_api_error(
            &vm.api_as(&dana().in_groups(&[BUILDERS]))
                .get_application(APP),
            404,
            "not-found",
        );
        message
    };
    p.write(".gitignore", "/package-lock.json\n");
    git_ok(&p.dir, &["rm", "--cached", "package-lock.json"]);
    commit_all(&p.dir, "ignored lockfile only");
    assert!(refuse().contains("package-lock.json"));
    p.write("package-lock.json", "not json");
    git_ok(&p.dir, &["add", "-f", "package-lock.json"]);
    commit_all(&p.dir, "broken lockfile");
    let message = refuse();
    assert!(
        message.contains("ci") || message.contains("package-lock.json"),
        "{message}"
    );
    p.write("package-lock.json", LOCK);
    std::os::unix::fs::symlink("build.cjs", p.path("browser/alias")).unwrap();
    commit_all(&p.dir, "linked source");
    refuse();
    fs::remove_file(p.path("browser/alias")).unwrap();
    p.write(
        "manifest.ts",
        &manifest_with(APP, Some(r#"{ directory: "other" }"#)),
    );
    p.write("other/index.html", "other");
    commit_all(&p.dir, "wrong directory");
    refuse();
    p.write("manifest.ts", &manifest_with(APP, Some(STATIC_PUBLIC)));
    fs::remove_file(p.path("package.json")).unwrap();
    commit_all(&p.dir, "missing package");
    assert!(refuse().contains("package.json"));
    git_ok(&p.dir, &["checkout", "HEAD~1", "--", "package.json"]);
    fs::create_dir(p.path("browser/sub")).unwrap();
    git_ok(
        &p.dir,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},browser/sub", head(&p.dir)),
        ],
    );
    git_ok(&p.dir, &["commit", "-qm", "gitlink"]);
    refuse();
}

#[test]
fn absent_or_empty_output_never_falls_back_to_stale_files() {
    let vm = vm();
    let machine = signed_in(&vm);
    let p = static_project("build-empty", APP, Some(STATIC_PUBLIC), &[]);
    p.write("public/index.html", "stale");
    for script in ["process.exit(0)", "require('fs').mkdirSync('public')"] {
        frontend(&p, script);
        failed(&deploy(&machine, &p.dir, BUILD));
        assert_api_error(
            &vm.api_as(&dana().in_groups(&[BUILDERS]))
                .get_application(APP),
            404,
            "not-found",
        );
    }
}

#[test]
fn generated_files_obey_static_limits_before_any_upload() {
    let vm = vm();
    let machine = signed_in(&vm);
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let p = static_project("build-limits", APP, Some(STATIC_PUBLIC), &[]);
    // At worst 100 MiB + 1 byte of sparse files or 2,001 single-byte files.
    for (script, reason, rule) in [
        (
            "fs.symlinkSync('../browser/build.cjs','public/link')",
            "static-file-refused",
            Some("link"),
        ),
        (
            "sparse(0,max+1)",
            "static-file-refused",
            Some("file-too-large"),
        ),
        (
            "for(let i=0;i<4;i++) sparse(i,max);",
            "static-too-large",
            None,
        ),
        (
            "for(let i=0;i<2000;i++) fs.writeFileSync('public/'+i,'x');",
            "static-too-many-files",
            None,
        ),
    ] {
        frontend(
            &p,
            &format!(
                r#"
const fs=require('fs'), max=25*1024*1024;
fs.mkdirSync('public');
fs.writeFileSync('public/first','x');
function sparse(i,n) {{ fs.closeSync(fs.openSync('public/'+i,'w')); fs.truncateSync('public/'+i,n); }}
{script}
"#
            ),
        );
        let run = deploy(&machine, &p.dir, BUILD);
        let report = Report::failed(&run);
        assert!(
            report
                .problems()
                .iter()
                .any(|problem| problem["check"] == "static"
                    && problem["reason"] == reason
                    && rule.is_none_or(|r| problem["rule"] == r)),
            "{}",
            run.describe()
        );
        assert_api_error(&api.get_application(APP), 404, "not-found");
    }
    // Every rejected build included this same file. Check for leaked uploads
    // under the same name once the Contributor has created the Application.
    api.create_application(APP).expect_status(201);
    assert_eq!(
        blackbox::static_files::missing_of(&api, APP, &[File::new("first", "x")]),
        [sha256_hex(b"x")]
    );
}
