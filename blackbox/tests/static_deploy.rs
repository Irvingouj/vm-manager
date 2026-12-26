//! Static files travel with a Version (CONTRACT.md, "Static files": "The
//! Manifest", "What is carried, and what is refused", "On the platform's
//! API", "The command", "Going back"; ticket "Static files": "A file in the
//! named directory is served ... deployed", "Going back to the previous
//! Version serves that Version's files").
//!
//! Through the tool (`vibe check`, `vibe deploy`, `vibe go-back`) and, for
//! what the tool never does, through the raw API.
//!
//! Time: a deploy takes seconds (the project is type-checked and built);
//! the sparse files of the bounds take no disk. Worst case while red: a
//! test that asks for a file the program does not have yet ends at the
//! first answer; nothing allocates.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use blackbox::api::{assert_api_error, marked_bundle};
use blackbox::deploy::{
    BUILDERS, Deployed, commit_all, deploy, deploy_approved, deploy_approved_in_words, signed_in,
};
use blackbox::people::{administrator, alice, bob, dana};
use blackbox::project::{Report, check, manifest_ts};
use blackbox::sdk::TempProject;
use blackbox::static_files::{
    APP, DIRECTORY, File, STATIC_PUBLIC, STATIC_SPA, ask, assert_file_answer, carried, file, get,
    is_handler_answer, manifest_with, missing, missing_of, pattern, publish, put_file, put_file_as,
    sha256_hex, site, static_member, static_project, static_project_unversioned, version_with,
};
use blackbox::storage::{mkfifo, place_sparse};
use blackbox::vm::vm;
use serde_json::{Value, json};

const MIB: u64 = 1024 * 1024;

/// The list `GET .../versions/<n>/static` answers, as `(path, sha256, size)`.
fn listed(files: &[File]) -> Vec<Value> {
    let mut sorted: Vec<File> = files.to_vec();
    sorted.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    sorted.iter().map(File::entry).collect()
}

#[test]
fn a_deploy_carries_the_files_sends_them_and_the_page_is_served() {
    let vm = vm();
    let machine = signed_in(&vm);
    let files = site();
    let project = static_project("static-deploy", APP, Some(STATIC_PUBLIC), &files);
    let run = deploy_approved(&machine, &project.dir, &[]);
    let deployed = Deployed::of(&run);
    assert_eq!(deployed.version, 1);
    let carried_files = carried(&files);
    let bytes: usize = carried_files.iter().map(|f| f.bytes.len()).sum();
    let printed = run.json();
    assert_eq!(
        printed["static"],
        json!({ "files": carried_files.len(), "sent": carried_files.len(), "bytes_sent": bytes }),
        "{}",
        run.describe()
    );
    // The Version lists the carried files and no other, by path.
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    api.share_with_everyone(APP);
    let list = api
        .get(&format!("/v1/applications/{APP}/versions/1/static"))
        .expect_status(200)
        .json();
    assert_eq!(list["not_found"], "handler", "no notFound is `handler`");
    assert_eq!(
        list["files"],
        Value::Array(listed(&carried_files)),
        "{list}"
    );
    let record = api.versions(APP).remove(0);
    assert_eq!(
        record["static"],
        json!({ "not_found": "handler", "files": carried_files.len(), "bytes": bytes }),
        "{record}"
    );
    // And they are served, with the handler for what they are not.
    for f in &carried_files {
        let target = blackbox::dev::percent_encode(&format!("/{}", f.path)).replace("%2F", "/");
        assert_file_answer(&get(&vm, &target), f, &f.path);
    }
    for target in [
        "/.hidden",
        "/audio/.DS_Store",
        "/sub/.private/y.txt",
        "/nothing",
    ] {
        let response = get(&vm, target);
        assert!(
            response.header("etag").is_none(),
            "{target}: expected no file\n{}",
            response.describe()
        );
        assert!(
            response.status == 200 && response.text().starts_with("handler:GET:"),
            "{target}\n{}",
            response.describe()
        );
    }
}

#[test]
fn the_manifests_not_found_is_kept_with_the_version_and_a_navigation_is_answered_by_it() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = static_project("static-spa", APP, Some(STATIC_SPA), &site());
    Deployed::of(&deploy_approved(&machine, &project.dir, &[]));
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .share_with_everyone(APP);
    let list = vm
        .api_as(&dana().in_groups(&[BUILDERS]))
        .get(&format!("/v1/applications/{APP}/versions/1/static"))
        .expect_status(200)
        .json();
    assert_eq!(list["not_found"], "single-page-application", "{list}");
    assert_file_answer(
        &ask(&vm, "GET", "/a/route", blackbox::static_files::NAVIGATION),
        &file(&site(), "index.html"),
        "a navigation",
    );
    let other = ask(&vm, "GET", "/a/route", &[]);
    assert!(
        other.text().starts_with("handler:GET:"),
        "a request that is not a navigation reaches the handler\n{}",
        other.describe()
    );
}

#[test]
fn a_second_deploy_sends_only_the_files_the_installation_does_not_have() {
    let vm = vm();
    let machine = signed_in(&vm);
    let files = site();
    let project = static_project("static-twice", APP, Some(STATIC_PUBLIC), &files);
    let first = deploy_approved(&machine, &project.dir, &[]);
    Deployed::of(&first);
    let count = carried(&files).len();
    assert_eq!(first.json()["static"]["sent"], count);
    // Nothing changed: the files are there for this name; none is sent.
    fs::write(project.dir.join("README.md"), "a change outside public\n").unwrap();
    commit_all(&project.dir, "a file outside public");
    let second = deploy_approved(&machine, &project.dir, &[]);
    Deployed::of(&second);
    assert_eq!(
        second.json()["static"],
        json!({ "files": count, "sent": 0, "bytes_sent": 0 }),
        "{}",
        second.describe()
    );
    // One file changed, one added: those two are sent.
    fs::write(project.dir.join("public/app.js"), "console.log(\"two\");\n").unwrap();
    fs::write(project.dir.join("public/new.txt"), "new\n").unwrap();
    commit_all(&project.dir, "two files");
    let third = deploy_approved_in_words(&machine, &project.dir, &[]);
    let words = third.ok_text();
    assert!(
        blackbox::project::holds_number(&words, count + 1)
            && blackbox::project::holds_number(&words, 2),
        "expected the words to say how many static files the Version has ({}) and how many were sent (2)\n{}",
        count + 1,
        third.describe()
    );
    assert!(
        words.to_lowercase().contains("static"),
        "expected the words to speak of static files\n{}",
        third.describe()
    );
    let alice_api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    alice_api.share_with_everyone(APP);
    assert_eq!(
        String::from_utf8_lossy(get(&vm, "/app.js").body()),
        "console.log(\"two\");\n"
    );
    assert_eq!(get(&vm, "/new.txt").status, 200);
    // Versions that share a file hold it once for the name: nothing is
    // missing of the third Version's files.
    let all: Vec<File> = {
        let mut v = carried(&files);
        v.retain(|f| f.path != "app.js");
        v.push(File::new("app.js", "console.log(\"two\");\n"));
        v.push(File::new("new.txt", "new\n"));
        v
    };
    assert!(missing_of(&alice_api, APP, &all).is_empty());
}

#[test]
fn a_deploy_without_static_after_one_with_it_serves_no_file_and_going_back_serves_them_again() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = static_project("static-without", APP, Some(STATIC_PUBLIC), &site());
    Deployed::of(&deploy_approved(&machine, &project.dir, &[]));
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .share_with_everyone(APP);
    assert!(get(&vm, "/app.js").header("etag").is_some());
    project.write("manifest.ts", &manifest_with(APP, None));
    commit_all(&project.dir, "no static");
    let second = deploy_approved(&machine, &project.dir, &[]);
    let printed = Deployed::of(&second);
    assert_eq!(printed.version, 2);
    assert!(
        second.json().get("static").is_none(),
        "expected no `static` member when the Manifest has none\n{}",
        second.describe()
    );
    for target in ["/app.js", "/", "/index.html"] {
        let response = get(&vm, target);
        assert!(
            response.header("etag").is_none() && response.text().starts_with("handler:GET:"),
            "{target}: a Version without static serves no file\n{}",
            response.describe()
        );
    }
    let record = vm
        .api_as(&dana().in_groups(&[BUILDERS]))
        .versions(APP)
        .remove(1);
    assert!(record.get("static").is_none(), "{record}");
    // Going back serves the first Version's files at once.
    let back = machine.run(&["go-back", APP, "--json"]);
    back.ok_json();
    assert_file_answer(
        &get(&vm, "/app.js"),
        &file(&site(), "app.js"),
        "after going back",
    );
    assert_file_answer(
        &get(&vm, "/"),
        &file(&site(), "index.html"),
        "the index, after going back",
    );
}

#[test]
fn a_manifest_static_of_the_right_shape_is_taken_and_one_of_another_is_manifest_invalid() {
    let good = |literal: &str| {
        let p = TempProject::new("static-manifest");
        p.write("manifest.ts", &manifest_with("shape", Some(literal)));
        p
    };
    let taken = good("{ directory: \"public\" }").manifest();
    let body = taken.json().unwrap();
    assert_eq!(taken.code, Some(0), "{}", taken.describe());
    assert_eq!(
        body["static"],
        json!({ "directory": "public", "not_found": "handler" }),
        "{body}"
    );
    assert_eq!(body["declared_access"], json!({ "resources": {} }));
    let spa =
        good("{ directory: \"web/dist/\", notFound: \"single-page-application\" }").manifest();
    assert_eq!(
        spa.json().unwrap()["static"],
        json!({ "directory": "web/dist", "not_found": "single-page-application" }),
        "{}",
        spa.describe()
    );
    // A Manifest with no `static` prints what it printed before.
    let none = TempProject::new("static-manifest-none");
    none.write("manifest.ts", &manifest_ts("shape", "{}"));
    let printed = none.manifest();
    assert!(
        printed.json().unwrap().get("static").is_none(),
        "{}",
        printed.describe()
    );
    // Wrong shapes: manifest-invalid, naming the field.
    let wrong = [
        ("\"public\"", "static"),
        ("null", "static"),
        ("[]", "static"),
        ("{}", "directory"),
        ("{ directory: 5 }", "directory"),
        ("{ directory: \"public\", notFound: \"x\" }", "notFound"),
        ("{ directory: \"public\", notFound: 1 }", "notFound"),
        ("{ directory: \"public\", extra: true }", "extra"),
        ("{ directory: \"\" }", "directory"),
        ("{ directory: \".\" }", "directory"),
        ("{ directory: \"./\" }", "directory"),
        ("{ directory: \"/etc\" }", "directory"),
        ("{ directory: \"../up\" }", "directory"),
        ("{ directory: \"a/../b\" }", "directory"),
        ("{ directory: \"a/./b\" }", "directory"),
        ("{ directory: \"a//b\" }", "directory"),
        ("{ directory: \"a\\\\b\" }", "directory"),
    ];
    for (literal, field) in wrong {
        let run = good(literal).manifest();
        assert_eq!(run.code, Some(2), "{literal}\n{}", run.describe());
        let error = &run.json().unwrap()["error"];
        assert_eq!(error["reason"], "manifest-invalid", "{literal}: {error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap_or_default()
                .contains(field),
            "{literal}: expected the message to name `{field}`, got {error}"
        );
    }
}

/// Runs `vibe check` on the project; fails unless it failed, and returns
/// the problems of the check `static`.
fn static_problems(machine: &blackbox::tool::Machine, project: &TempProject) -> Vec<Value> {
    let run = check(machine, &project.dir);
    let report = Report::failed(&run);
    report
        .problems()
        .into_iter()
        .filter(|p| p["check"] == "static")
        .collect()
}

/// The problems of the check `static` of `project`, which must pass.
fn passes_static(machine: &blackbox::tool::Machine, project: &TempProject, context: &str) {
    let run = check(machine, &project.dir);
    let report = Report::clean(&run);
    assert!(report.problems().is_empty(), "{context}");
}

#[test]
fn a_good_folder_passes_the_check_with_no_problem_warning_or_note() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project =
        static_project_unversioned("static-check-good", "checked", Some(STATIC_PUBLIC), &site());
    passes_static(&machine, &project, "the fixture site");
    // Without `static` the check is as it was.
    project.write("manifest.ts", &manifest_with("checked", None));
    passes_static(&machine, &project, "no static");
}

#[test]
fn a_directory_that_is_not_there_is_not_a_folder_or_is_a_link_is_refused_by_the_check() {
    let vm = vm();
    let machine = signed_in(&vm);
    // Not there.
    let project = static_project_unversioned(
        "static-dir-missing",
        "checked",
        Some("{ directory: \"nope\" }"),
        &[],
    );
    let problems = static_problems(&machine, &project);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0]["reason"], "static-directory", "{}", problems[0]);
    assert_eq!(problems[0]["directory"], "nope", "{}", problems[0]);
    // A file.
    project.write("nope", "a file");
    assert_eq!(
        static_problems(&machine, &project)[0]["reason"],
        "static-directory"
    );
    // A link to a folder.
    fs::remove_file(project.dir.join("nope")).unwrap();
    fs::create_dir_all(project.dir.join("real")).unwrap();
    std::os::unix::fs::symlink(project.dir.join("real"), project.dir.join("nope")).unwrap();
    assert_eq!(
        static_problems(&machine, &project)[0]["reason"],
        "static-directory"
    );
}

/// Writes a path made of these bytes beneath `public/` and returns the
/// message of the check's problem for it, which must be the only one.
fn refused_path(machine: &blackbox::tool::Machine, label: &str, make: impl FnOnce(&Path)) -> Value {
    let project = static_project_unversioned(
        label,
        "checked",
        Some(STATIC_PUBLIC),
        &[File::new("index.html", "ok")],
    );
    make(&project.dir.join(DIRECTORY));
    let problems = static_problems(machine, &project);
    assert_eq!(problems.len(), 1, "{label}: {problems:?}");
    assert_eq!(
        problems[0]["reason"], "static-file-refused",
        "{label}: {}",
        problems[0]
    );
    assert!(
        !problems[0]["message"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{label}: a message that names the fix"
    );
    problems[0].clone()
}

#[test]
fn a_link_a_pipe_and_a_path_that_is_not_text_are_refused_naming_the_path_and_the_rule() {
    let vm = vm();
    let machine = signed_in(&vm);
    let link = refused_path(&machine, "static-link", |public| {
        std::os::unix::fs::symlink("index.html", public.join("alias.html")).unwrap();
    });
    assert_eq!(
        (link["path"].as_str(), link["rule"].as_str()),
        (Some("alias.html"), Some("link")),
        "{link}"
    );
    let folder_link = refused_path(&machine, "static-folder-link", |public| {
        fs::create_dir_all(public.join("real")).unwrap();
        std::os::unix::fs::symlink("real", public.join("sub")).unwrap();
    });
    assert_eq!(folder_link["path"], "sub", "{folder_link}");
    assert_eq!(folder_link["rule"], "link");
    let pipe = refused_path(&machine, "static-pipe", |public| {
        mkfifo(&public.join("pipe"))
    });
    assert_eq!(
        (pipe["path"].as_str(), pipe["rule"].as_str()),
        (Some("pipe"), Some("not-a-file")),
        "{pipe}"
    );
    let not_utf8 = refused_path(&machine, "static-not-utf8", |public| {
        let name = std::ffi::OsStr::from_bytes(b"bad-\xff-name.txt");
        fs::write(public.join(name), "x").unwrap();
    });
    assert_eq!(not_utf8["rule"], "not-utf8", "{not_utf8}");
    let control = refused_path(&machine, "static-control", |public| {
        fs::write(public.join("a\u{1}b.txt"), "x").unwrap();
    });
    assert_eq!(control["rule"], "character", "{control}");
    let backslash = refused_path(&machine, "static-backslash", |public| {
        fs::write(public.join("a\\b.txt"), "x").unwrap();
    });
    assert_eq!(backslash["rule"], "character", "{backslash}");
    let long = refused_path(&machine, "static-long", |public| {
        // Six folders of 200 bytes and a file: more than 1,024 bytes.
        let mut path = public.to_path_buf();
        for n in 0..6 {
            path.push(format!("{n}{}", "d".repeat(199)));
        }
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("f.txt"), "x").unwrap();
    });
    assert_eq!(long["rule"], "path-too-long", "{long}");
    // The path is said relative to the folder.
    assert!(
        long["path"]
            .as_str()
            .is_some_and(|p| p.starts_with('0') && p.len() > 1024),
        "{long}"
    );
}

#[test]
fn the_bounds_are_a_file_of_25_mib_2000_files_and_100_mib_each_taken_at_the_bound_and_refused_past_it()
 {
    let vm = vm();
    let machine = signed_in(&vm);
    let make = |label: &str| {
        static_project_unversioned(
            label,
            "checked",
            Some(STATIC_PUBLIC),
            &[File::new("index.html", "ok")],
        )
    };
    // One file: 25 MiB is taken, one byte more is refused.
    let project = make("static-bound-file");
    place_sparse(&project.dir.join("public/big.bin"), 25 * MIB);
    passes_static(&machine, &project, "a file of exactly 25 MiB");
    place_sparse(&project.dir.join("public/big.bin"), 25 * MIB + 1);
    let problems = static_problems(&machine, &project);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(
        (
            problems[0]["reason"].as_str(),
            problems[0]["rule"].as_str(),
            problems[0]["path"].as_str()
        ),
        (
            Some("static-file-refused"),
            Some("file-too-large"),
            Some("big.bin")
        ),
        "{}",
        problems[0]
    );
    // All: four of 25 MiB are 100 MiB and are taken; one byte more is not.
    let project = make("static-bound-all");
    // `index.html` is 2 bytes: the first part is 2 bytes short of 25 MiB, so
    // that the folder is exactly 100 MiB.
    for n in 0..4 {
        let short = if n == 0 { 2 } else { 0 };
        place_sparse(
            &project.dir.join(format!("public/part{n}.bin")),
            25 * MIB - short,
        );
    }
    passes_static(&machine, &project, "exactly 100 MiB in all");
}

#[test]
fn more_than_100_mib_in_all_and_more_than_2000_files_are_refused() {
    let vm = vm();
    let machine = signed_in(&vm);
    let make = |label: &str| static_project_unversioned(label, "checked", Some(STATIC_PUBLIC), &[]);
    let project = make("static-too-large");
    for n in 0..4 {
        place_sparse(&project.dir.join(format!("public/part{n}.bin")), 25 * MIB);
    }
    place_sparse(&project.dir.join("public/last.bin"), 1);
    let problems = static_problems(&machine, &project);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0]["reason"], "static-too-large", "{}", problems[0]);
    assert_eq!(problems[0]["limit"], 104_857_600, "{}", problems[0]);
    assert_eq!(problems[0]["bytes"], 104_857_601u64, "{}", problems[0]);
    // 2,000 files are taken; 2,001 are not.
    let project = make("static-many");
    for n in 0..2000 {
        fs::create_dir_all(project.dir.join("public/many")).unwrap();
        fs::write(project.dir.join(format!("public/many/f{n}.txt")), "x").unwrap();
    }
    passes_static(&machine, &project, "2,000 files");
    fs::write(project.dir.join("public/many/one-more.txt"), "x").unwrap();
    let problems = static_problems(&machine, &project);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(
        problems[0]["reason"], "static-too-many-files",
        "{}",
        problems[0]
    );
    assert_eq!(
        (problems[0]["files"].as_u64(), problems[0]["limit"].as_u64()),
        (Some(2001), Some(2000))
    );
}

#[test]
fn a_deploy_with_a_refused_folder_ends_check_failed_creates_nothing_and_sends_nothing() {
    let vm = vm();
    let machine = signed_in(&vm);
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    // A link, committed.
    let project = static_project(
        "static-deploy-link",
        "linked",
        Some(STATIC_PUBLIC),
        &[File::new("index.html", "ok")],
    );
    std::os::unix::fs::symlink("index.html", project.dir.join("public/alias.html")).unwrap();
    commit_all(&project.dir, "a link");
    let run = deploy(&machine, &project.dir, &[]);
    let report = Report::failed(&run);
    let problem = report
        .problems()
        .into_iter()
        .find(|p| p["check"] == "static")
        .unwrap_or_else(|| {
            panic!(
                "expected a problem of the check `static`\n{}",
                run.describe()
            )
        });
    assert_eq!(problem["reason"], "static-file-refused", "{problem}");
    assert_eq!(problem["path"], "alias.html", "{problem}");
    assert_api_error(&api.get_application("linked"), 404, "not-found");
    // A file of 25 MiB and a byte (not committed: git ignores it).
    let project = static_project(
        "static-deploy-big",
        "bigger",
        Some(STATIC_PUBLIC),
        &[File::new("index.html", "ok")],
    );
    fs::write(project.dir.join(".gitignore"), "public/big.bin\n").unwrap();
    commit_all(&project.dir, "ignore the big file");
    place_sparse(&project.dir.join("public/big.bin"), 25 * MIB + 1);
    let run = deploy(&machine, &project.dir, &[]);
    let report = Report::failed(&run);
    assert!(
        report
            .problems()
            .iter()
            .any(|p| p["reason"] == "static-file-refused" && p["rule"] == "file-too-large"),
        "{}",
        run.describe()
    );
    assert_api_error(&api.get_application("bigger"), 404, "not-found");
    // A folder that is not there.
    let project = static_project(
        "static-deploy-missing",
        "nowhere",
        Some("{ directory: \"public/nope\" }"),
        &[File::new("index.html", "ok")],
    );
    let run = deploy(&machine, &project.dir, &[]);
    let report = Report::failed(&run);
    assert!(
        report
            .problems()
            .iter()
            .any(|p| p["reason"] == "static-directory"),
        "{}",
        run.describe()
    );
    assert_api_error(&api.get_application("nowhere"), 404, "not-found");
}

#[test]
fn a_project_without_static_passes_the_check_as_before() {
    // The check of a project with no `static` is clean (the sixth check is
    // made only when the Manifest has `static`).
    let vm = vm();
    let machine = signed_in(&vm);
    let project = static_project_unversioned("static-none", "plain", None, &[]);
    Report::clean(&check(&machine, &project.dir));
}

// ---- the platform's API, by hand -------------------------------------

#[test]
fn which_files_are_missing_is_asked_for_a_name_and_a_file_held_for_another_name_does_not_count() {
    let vm = vm();
    let a = vm.api_as(&alice());
    let b = vm.api_as(&bob());
    a.create_application("first").expect_status(201);
    b.create_application("second").expect_status(201);
    let files = [File::new("a.txt", "alpha"), File::new("b.txt", "beta")];
    let digests: Vec<String> = files.iter().map(File::sha256).collect();
    assert_eq!(missing_of(&a, "first", &files), digests);
    put_file(&a, "first", b"alpha").expect_status(201);
    assert_eq!(missing_of(&a, "first", &files), [digests[1].clone()]);
    assert_eq!(
        missing_of(&b, "second", &files),
        digests,
        "held for another name"
    );
    // In the order asked, each once.
    let twice = vec![digests[1].clone(), digests[0].clone(), digests[1].clone()];
    let answer = missing(&a, "first", &twice).expect_status(200).json();
    assert_eq!(answer, json!({ "missing": [ digests[1] ] }), "{answer}");
    // Malformed: not 64 lower-case hex, more than 2,000, a body of another shape.
    for body in [
        json!({ "sha256": [ "ABC" ] }),
        json!({ "sha256": [ digests[0].to_uppercase() ] }),
        json!({ "sha256": [ "0".repeat(63) ] }),
        json!({ "sha256": "x" }),
        json!({ "sha256": [], "other": 1 }),
        json!({}),
    ] {
        let response = a.post("/v1/applications/first/static/missing", &body);
        assert_api_error(&response, 400, "malformed");
    }
    let many: Vec<String> = (0..2001)
        .map(|n| sha256_hex(n.to_string().as_bytes()))
        .collect();
    assert_api_error(&missing(&a, "first", &many), 400, "malformed");
    let allowed: Vec<String> = many.iter().take(2000).cloned().collect();
    missing(&a, "first", &allowed).expect_status(200);
}

#[test]
fn a_file_whose_bytes_are_not_its_sha_256_is_refused_and_stores_nothing() {
    let vm = vm();
    let api = vm.api_as(&alice());
    api.create_application("holder").expect_status(201);
    let wanted = sha256_hex(b"what was meant");
    let refused = put_file_as(&api, "holder", &wanted, b"what arrived");
    assert_api_error(&refused, 422, "sha256-mismatch");
    let still = missing(&api, "holder", std::slice::from_ref(&wanted))
        .expect_status(200)
        .json();
    assert_eq!(still, json!({ "missing": [ wanted ] }));
    // Not 64 lower-case hex digits in the path.
    for bad in ["abc", &wanted.to_uppercase(), &"0".repeat(65)] {
        assert_api_error(&put_file_as(&api, "holder", bad, b"x"), 400, "malformed");
    }
    // The right bytes are stored: 201 the first time, 200 the second.
    let first = put_file(&api, "holder", b"what was meant")
        .expect_status(201)
        .json();
    assert_eq!(first, json!({ "sha256": wanted, "size": 14 }));
    let again = put_file(&api, "holder", b"what was meant")
        .expect_status(200)
        .json();
    assert_eq!(again, json!({ "sha256": wanted, "size": 14 }));
    // The empty file is a file.
    put_file(&api, "holder", b"").expect_status(201);
}

#[test]
fn a_transfer_that_is_cut_off_stores_nothing() {
    let vm = vm();
    let api = vm.api_as(&alice());
    api.create_application("cutoff").expect_status(201);
    let bytes = pattern(100_000);
    let digest = sha256_hex(&bytes);
    // States 100,000 bytes, sends 40,000 and leaves.
    let cut = api
        .request(&format!("/v1/applications/cutoff/static/files/{digest}"))
        .method("PUT")
        .body(bytes.get(..40_000).unwrap_or_default())
        .declare_length(100_000)
        .timeout(std::time::Duration::from_secs(2))
        .try_send();
    assert!(
        cut.as_ref().map_or(true, |r| r.status >= 400),
        "expected no success for a cut-off body, got {cut:?}"
    );
    let still = missing(&api, "cutoff", std::slice::from_ref(&digest))
        .expect_status(200)
        .json();
    assert_eq!(
        still,
        json!({ "missing": [ digest ] }),
        "nothing of it was stored"
    );
}

#[test]
fn whoever_may_deploy_to_a_name_may_send_its_files_and_nobody_else() {
    let vm = blackbox::admin::start();
    let owner = vm.api_as(&alice());
    let other = vm.api_as(&bob());
    let admin = vm.api_as(&administrator());
    owner.create_application("taken").expect_status(201);
    let digest = sha256_hex(b"x");
    for name in [&other, &admin] {
        assert_api_error(&put_file(name, "taken", b"x"), 403, "not-a-contributor");
        assert_api_error(
            &missing(name, "taken", std::slice::from_ref(&digest)),
            403,
            "not-a-contributor",
        );
    }
    // Not signed in.
    let unauthenticated = vm
        .api_request(&format!("/v1/applications/taken/static/files/{digest}"))
        .method("PUT")
        .body(b"x")
        .send();
    assert_eq!(
        unauthenticated.status,
        401,
        "{}",
        unauthenticated.describe()
    );
    // The Contributor may; and a Contributor added meanwhile.
    put_file(&owner, "taken", b"x").expect_status(201);
    owner
        .change_contributors("taken", &json!({ "add": [ { "user": "bob" } ] }))
        .expect_status(200);
    put_file(&other, "taken", b"y").expect_status(201);
    // A name that is free: any signed-in User may send, and the Application
    // is not made by it.
    put_file(&other, "free-name", b"z").expect_status(201);
    assert_api_error(&other.get_application("free-name"), 404, "not-found");
    // No such path or method.
    assert_api_error(
        &owner.get(&format!("/v1/applications/taken/static/files/{digest}")),
        405,
        "method-not-allowed",
    );
}

#[test]
fn a_version_that_names_a_file_the_installation_lacks_for_its_name_is_refused_and_makes_nothing() {
    let vm = vm();
    let api = vm.api_as(&alice());
    let first = [File::new("index.html", "one")];
    publish(&api, APP, "one", "handler", &first);
    let before = api.versions(APP);
    let lacking = File::new("b.txt", "never sent");
    let listing = [first[0].clone(), lacking.clone()];
    let refused = api.send_version_verified(
        APP,
        &version_with(&marked_bundle("two"), &static_member("handler", &listing)),
    );
    assert_api_error(&refused, 422, "static-file-missing");
    let body = refused.json();
    assert_eq!(body["error"]["sha256"], lacking.sha256(), "{body}");
    assert_eq!(body["error"]["path"], "b.txt", "{body}");
    assert_eq!(api.versions(APP), before, "no Version was made");
    assert_eq!(api.application(APP)["serving_version"], 1);
    assert_eq!(
        get(&vm, "/index.html").text(),
        "one",
        "nothing served changed"
    );
    // A file held for another name does not count.
    let other = vm.api_as(&bob());
    other.create_application("elsewhere").expect_status(201);
    put_file(&other, "elsewhere", lacking.bytes.as_slice()).expect_status(201);
    let again = api.send_version_verified(
        APP,
        &version_with(&marked_bundle("two"), &static_member("handler", &listing)),
    );
    assert_api_error(&again, 422, "static-file-missing");
    // Sending it for this name, the Version is taken, and is Version 2.
    put_file(&api, APP, lacking.bytes.as_slice()).expect_status(201);
    let made = api
        .send_version_verified(
            APP,
            &version_with(&marked_bundle("two"), &static_member("handler", &listing)),
        )
        .expect_status(201)
        .json();
    assert_eq!(made["number"], 2, "no number was used up: {made}");
    assert_eq!(
        made["static"],
        json!({ "not_found": "handler", "files": 2, "bytes": 13 }),
        "{made}"
    );
    assert_eq!(get(&vm, "/b.txt").text(), "never sent");
}

#[test]
fn a_version_that_breaks_a_rule_of_the_list_is_refused_naming_the_rule_and_makes_nothing() {
    let vm = vm();
    let api = vm.api_as(&alice());
    api.create_application(APP).expect_status(201);
    let held = File::new("ok.txt", "held");
    put_file(&api, APP, &held.bytes).expect_status(201);
    let send = |files: Vec<Value>, extra: Option<(&str, Value)>| {
        let mut member = json!({ "not_found": "handler", "files": files });
        if let Some((k, v)) = extra {
            member[k] = v;
        }
        let body = api.verified_version_body(APP, &version_with(&marked_bundle("x"), &member));
        api.send_version_raw(APP, &body)
    };
    let entry =
        |path: &str, sha: &str, size: u64| json!({ "path": path, "sha256": sha, "size": size });
    let ok = held.sha256();
    // Paths.
    for path in [
        "",
        "/lead.txt",
        "trail/",
        "a//b",
        "./a",
        "a/./b",
        "../a",
        "a/..",
        "a\\b",
        "a\u{1}b",
        &"x".repeat(1025),
    ] {
        let refused = send(vec![entry(path, &ok, 4)], None);
        assert_api_error(&refused, 422, "static-refused");
        let body = refused.json();
        assert_eq!(body["error"]["rule"], "path", "{path:?}: {body}");
        assert_eq!(body["error"]["path"], path, "{path:?}: {body}");
    }
    // A path of exactly 1,024 bytes is taken (the file is held).
    let long = "y".repeat(1024);
    send(vec![entry(&long, &ok, 4)], None).expect_status(201);
    // Sizes: a size that is not the held file's size.
    let refused = send(vec![entry("a.txt", &ok, 5)], None);
    assert_api_error(&refused, 422, "static-refused");
    assert_eq!(refused.json()["error"]["rule"], "size");
    assert_eq!(refused.json()["error"]["path"], "a.txt");
    // A file larger than 25 MiB, said by its entry.
    let big = send(vec![entry("big.bin", &"1".repeat(64), 25 * MIB + 1)], None);
    assert_api_error(&big, 422, "static-refused");
    assert_eq!(big.json()["error"]["rule"], "file-too-large");
    // More than 2,000 entries.
    let many: Vec<Value> = (0..2001).map(|n| entry(&format!("f{n}"), &ok, 4)).collect();
    let too_many = send(many, None);
    assert_api_error(&too_many, 422, "static-refused");
    assert_eq!(too_many.json()["error"]["rule"], "too-many-files");
    // More than 100 MiB in all, none of it larger than 25 MiB.
    let heavy: Vec<Value> = (0..5)
        .map(|n| entry(&format!("h{n}"), &ok, 21 * MIB))
        .collect();
    let too_large = send(heavy, None);
    assert_api_error(&too_large, 422, "static-refused");
    assert_eq!(too_large.json()["error"]["rule"], "too-large");
    // Nothing was made but the one Version that was taken.
    assert_eq!(api.versions(APP).len(), 1);
}

#[test]
fn a_static_member_that_is_not_the_shape_asked_for_is_malformed() {
    let vm = vm();
    let api = vm.api_as(&alice());
    api.create_application(APP).expect_status(201);
    let held = File::new("ok.txt", "held");
    put_file(&api, APP, &held.bytes).expect_status(201);
    let entry = held.entry();
    let bad = [
        json!({ "files": [ entry ] }),
        json!({ "not_found": "handler" }),
        json!({ "not_found": "other", "files": [ entry ] }),
        json!({ "not_found": "handler", "files": [ entry ], "extra": 1 }),
        json!({ "not_found": "handler", "files": "x" }),
        json!({ "not_found": "handler", "files": [ entry, entry ] }),
        json!({ "not_found": "handler", "files": [ { "path": "a", "sha256": held.sha256() } ] }),
        json!({ "not_found": "handler", "files": [ { "path": "a", "sha256": "ABC", "size": 1 } ] }),
        json!({ "not_found": "handler", "files": [ { "path": "a", "sha256": held.sha256(), "size": -1 } ] }),
        json!({ "not_found": "handler", "files": [ { "path": "a", "sha256": held.sha256(), "size": 1.5 } ] }),
        json!({ "not_found": "handler", "files": [ { "path": "a", "sha256": held.sha256(), "size": 4, "x": 1 } ] }),
        json!("public"),
        json!([]),
    ];
    for member in bad {
        let body = api.verified_version_body(APP, &version_with(&marked_bundle("x"), &member));
        let refused = api.send_version_raw(APP, &body);
        assert_api_error(&refused, 400, "malformed");
    }
    assert!(api.versions(APP).is_empty());
    // Absent and null are no static files.
    let mut body = blackbox::api::version_body(&marked_bundle("x"));
    api.send_version_verified(APP, &body).expect_status(201);
    body["static"] = Value::Null;
    let made = api
        .send_version_verified(APP, &body)
        .expect_status(201)
        .json();
    assert!(made.get("static").is_none(), "{made}");
}

#[test]
fn a_version_records_its_files_and_one_without_static_has_no_member_and_no_listing() {
    let vm = vm();
    let api = vm.api_as(&alice());
    let files = vec![
        File::new("z.txt", "last"),
        File::new("a/b.txt", "deep"),
        File::new("A.txt", "upper"),
    ];
    publish(&api, APP, "one", "single-page-application", &files);
    let plain = api
        .send_bundle_verified(APP, &marked_bundle("two"))
        .expect_status(201)
        .json();
    assert!(plain.get("static").is_none(), "{plain}");
    let versions = api.versions(APP);
    assert_eq!(
        versions[0]["static"],
        json!({ "not_found": "single-page-application", "files": 3, "bytes": 13 }),
        "{}",
        versions[0]
    );
    assert!(versions[1].get("static").is_none());
    let listing = api
        .get(&format!("/v1/applications/{APP}/versions/1/static"))
        .expect_status(200)
        .json();
    assert_eq!(
        listing["files"],
        Value::Array(listed(&files)),
        "sorted by path, bytewise: {listing}"
    );
    assert_api_error(
        &api.get(&format!("/v1/applications/{APP}/versions/2/static")),
        404,
        "not-found",
    );
    assert_api_error(
        &api.get(&format!("/v1/applications/{APP}/versions/9/static")),
        404,
        "not-found",
    );
    // Who may read a Version may read its listing, and nobody else.
    let stranger = vm.api_as(&bob());
    assert_api_error(
        &stranger.get(&format!("/v1/applications/{APP}/versions/1/static")),
        403,
        "not-a-contributor",
    );
    assert_eq!(
        api.post(
            &format!("/v1/applications/{APP}/versions/1/static"),
            &json!({})
        )
        .status,
        405
    );
}

#[test]
fn going_back_serves_that_versions_files_and_not_found_and_a_version_without_static_serves_none() {
    let vm = vm();
    let api = vm.api_as(&alice());
    let one = [
        File::new("index.html", "page one"),
        File::new("only-one.txt", "1"),
    ];
    let two = [
        File::new("index.html", "page two"),
        File::new("only-two.txt", "2"),
    ];
    publish(&api, APP, "one", "handler", &one);
    send_site_two(&api, &two);
    api.send_bundle_verified(APP, &marked_bundle("three"))
        .expect_status(201);
    let text = |target: &str| get(&vm, target);
    let nav = |target: &str| ask(&vm, "GET", target, blackbox::static_files::NAVIGATION);
    // Version 3 has no static: the handler answers everything.
    for target in ["/", "/index.html", "/only-two.txt"] {
        assert!(
            is_handler_answer(&text(target)),
            "{target}: {}",
            text(target).describe()
        );
    }
    assert!(is_handler_answer(&nav("/route")));
    // Back to 2: its files and its notFound (single-page-application).
    blackbox::logs::go_back(&api, APP, &blackbox::logs::from_to(3, Some(2))).expect_status(200);
    assert_eq!(text("/index.html").text(), "page two");
    assert_eq!(text("/only-two.txt").text(), "2");
    assert!(is_handler_answer(&text("/only-one.txt")));
    assert_eq!(nav("/route").text(), "page two", "Version 2's notFound");
    // Back to 1: its files, and its notFound (handler).
    blackbox::logs::go_back(&api, APP, &blackbox::logs::from_to(2, None)).expect_status(200);
    assert_eq!(text("/index.html").text(), "page one");
    assert_eq!(text("/only-one.txt").text(), "1");
    assert!(
        is_handler_answer(&text("/only-two.txt")),
        "a path of Version 2 only is the handler's"
    );
    assert!(
        is_handler_answer(&nav("/route")),
        "Version 1's notFound is handler"
    );
}

/// Sends `files` as a second Version with `notFound` the single-page mode.
fn send_site_two(api: &blackbox::api::Api<'_>, files: &[File]) {
    blackbox::static_files::send_site(api, APP, "two", "single-page-application", files)
        .expect_status(201);
}
