//! Cost and cleanup of the three full hosted source pack checks per Version
//! submission on a representative repository (CONTRACT.md, "Every new
//! Version requires verified source": pre-load, pre-migration and final
//! validation under the recording lock). The repository stays under the
//! 5 MiB pack and 50,000-object bounds, the server's TMPDIR is a bounded
//! test-owned directory, and every temporary `vibe-git-*` work directory is
//! gone after success and after an unavailable-source refusal.

use std::fs;
use std::path::Path;
use std::time::Instant;

use blackbox::admin;
use blackbox::api::{marked_bundle, version_body};
use blackbox::deploy::{
    BUILDERS, DEPLOY_TIMEOUT, Deployed, commit_all, deploy, deploy_project, git_ok, signed_in,
    source_flags, source_target,
};
use blackbox::git_backup::{DisplacedPath, installed, repository};
use blackbox::http::REQUEST_TIMEOUT;
use blackbox::people::dana;
use blackbox::postgres::Platform;
use blackbox::{Vm, assert_api_error};
use serde_json::json;

const APP: &str = "source-cost";
const PACK_BOUND: u64 = 5 * 1024 * 1024;
const OBJECT_BOUND: usize = 50_000;

fn random_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut bytes = Vec::with_capacity(len);
    for _ in 0..len {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        bytes.push(u8::try_from((state >> 33) & 0xff).expect("a byte"));
    }
    bytes
}

fn write_bulk(project: &blackbox::sdk::TempProject, prefix: &str, count: usize, size: usize) {
    let dir = project.path(&format!("assets/{prefix}"));
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    for index in 0..count {
        let path = dir.join(format!("blob-{index:03}.bin"));
        let seed = u64::try_from(index)
            .unwrap_or(0)
            .wrapping_add(u64::try_from(prefix.len()).unwrap_or(0) << 32);
        fs::write(&path, random_bytes(seed + 17, size))
            .unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
    }
}

fn vibe_git_workdirs(tmp: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(tmp)
        .unwrap_or_else(|e| panic!("cannot list {}: {e}", tmp.display()))
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("vibe-git-"))
        .collect();
    names.sort();
    names
}

fn installed_pack_bytes(platform: &Platform) -> u64 {
    let repo = repository(platform);
    installed(&repo)
        .into_iter()
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pack"))
        .map(|path| {
            fs::metadata(&path)
                .unwrap_or_else(|e| panic!("cannot stat {}: {e}", path.display()))
                .len()
        })
        .sum()
}

#[test]
fn nontrivial_source_checks_succeed_clean_up_and_leave_no_workdirs() {
    let platform = Platform::fresh();
    let server_tmp = platform.data_home().join("server-tmp");
    fs::create_dir_all(&server_tmp)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", server_tmp.display()));
    let options = admin::options()
        .platform(&platform)
        .env("TMPDIR", server_tmp.to_str().unwrap());
    let vm = Vm::start(&options);
    let machine = signed_in(&vm);
    let project = deploy_project("source-cost", APP);
    write_bulk(&project, "first", 100, 24 * 1024);
    commit_all(&project.dir, "Add the first representative bulk");
    write_bulk(&project, "second", 60, 24 * 1024);
    commit_all(&project.dir, "Add the second representative bulk");

    let files = git_ok(&project.dir, &["ls-files"]).lines().count();
    let commits = git_ok(&project.dir, &["rev-list", "--count", "HEAD"])
        .trim()
        .parse::<usize>()
        .expect("commit count");
    let objects = git_ok(&project.dir, &["rev-list", "--objects", "--all"])
        .lines()
        .count();
    assert!(files >= 160, "expected many tracked files, got {files}");
    assert!(commits >= 3, "expected several commits, got {commits}");
    assert!(
        objects > 100 && objects < OBJECT_BOUND,
        "expected a nontrivial object count under {OBJECT_BOUND}, got {objects}"
    );
    assert!(
        vibe_git_workdirs(&server_tmp).is_empty(),
        "expected the server TMPDIR to start clean"
    );

    let deploy_started = Instant::now();
    let run = deploy(
        &machine,
        &project.dir,
        &source_flags(&source_target(&machine, &project.dir, None, &[])),
    );
    let cli_elapsed = deploy_started.elapsed();
    assert!(
        cli_elapsed < DEPLOY_TIMEOUT,
        "CLI deploy exceeded its bounded deadline: {cli_elapsed:?}"
    );
    let deployed = Deployed::of(&run);
    assert_eq!(deployed.application, APP);
    assert_eq!(deployed.version, 1);
    assert!(deployed.created);
    assert_eq!(deployed.git_commit, blackbox::deploy::head(&project.dir));

    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    assert_eq!(owner.versions(APP).len(), 1);
    let pushes = owner
        .get(&format!("/v1/applications/{APP}/pushes"))
        .expect_status(200)
        .json();
    assert_eq!(
        pushes["pushes"].as_array().map(Vec::len),
        Some(1),
        "{pushes}"
    );
    let pack_bytes = installed_pack_bytes(vm.platform());
    assert!(
        pack_bytes > 2 * 1024 * 1024,
        "expected a multi-MiB representative pack, got {pack_bytes} bytes"
    );
    assert!(
        pack_bytes <= PACK_BOUND,
        "representative pack exceeds the 5 MiB bound: {pack_bytes} bytes"
    );
    assert!(
        vibe_git_workdirs(&server_tmp).is_empty(),
        "a temporary vibe-git-* directory survived a successful deploy: {:?}",
        vibe_git_workdirs(&server_tmp)
    );

    let first = owner.get_version(APP, 1).expect_status(200).json();
    let source = &first["source"];
    assert_eq!(source["status"], "hosted");
    let mut direct = version_body(&marked_bundle("direct-api-version"));
    direct["git_commit"] = first["git_commit"].clone();
    direct["application_id"] = source["application_id"].clone();
    direct["hosted_receipt"] = source["receipt"].clone();
    let api_started = Instant::now();
    let response = owner
        .request(&format!("/v1/applications/{APP}/versions"))
        .method("POST")
        .json(&direct)
        .send();
    let api_elapsed = api_started.elapsed();
    assert!(
        api_elapsed < REQUEST_TIMEOUT,
        "direct API Version exceeded the harness request deadline: {api_elapsed:?}"
    );
    response.expect_status(201);
    let second = response.json();
    assert_eq!(second["number"], 2);
    assert_eq!(second["source"]["receipt"], source["receipt"]);
    assert_eq!(owner.versions(APP).len(), 2);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json(),
        pushes,
        "the direct API Version published another push"
    );
    assert_eq!(owner.application(APP)["serving_version"], 2);
    assert!(
        vibe_git_workdirs(&server_tmp).is_empty(),
        "a temporary vibe-git-* directory survived a direct API Version: {:?}",
        vibe_git_workdirs(&server_tmp)
    );

    let repo = repository(vm.platform());
    let saved = vm.platform().data_home().join("source-cost-repository");
    let displaced = DisplacedPath::move_aside(&repo, &saved);
    assert!(!repo.try_exists().unwrap());
    let mut refused = direct.clone();
    refused["bundle"] = json!(marked_bundle("refused-source-version"));
    let refused_answer = owner.send_version_raw(APP, &refused);
    assert_api_error(&refused_answer, 503, "unavailable");
    assert_eq!(owner.versions(APP).len(), 2);
    assert_eq!(owner.application(APP)["serving_version"], 2);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json(),
        pushes
    );
    assert!(
        !repo.try_exists().unwrap(),
        "the refused Version recreated the unavailable repository"
    );
    assert!(
        vibe_git_workdirs(&server_tmp).is_empty(),
        "a temporary vibe-git-* directory survived an unavailable-source refusal: {:?}",
        vibe_git_workdirs(&server_tmp)
    );
    displaced.restore();

    println!(
        "source-cost: pack_bytes={pack_bytes}; files={files}; commits={commits}; objects={objects}; cli_deploy={cli_elapsed:?}; direct_api={api_elapsed:?}; server_tmp={}",
        server_tmp.display()
    );
}
