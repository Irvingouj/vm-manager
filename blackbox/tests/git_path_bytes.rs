#![cfg(unix)]
//! Git discovery reads native Unix path bytes (CONTRACT.md, "Git hosting":
//! "A dedicated repository rooted at the project" / "Unix path bytes in Git
//! discovery"). Repositories under a non-UTF-8 ancestor, with spaces or
//! Unicode, in a linked worktree under a non-UTF-8 ancestor, or whose own
//! path ends in a carriage return are accepted when Git reports them as the
//! project's working-tree root. Nested projects under such a path are still
//! refused as `nested-project`, and ambiguous multiline discovery output is
//! refused as `not-a-repository` without any side effect.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::Path;

use blackbox::deploy::{
    BUILDERS, DEPLOY_TIMEOUT, commit_all, deploy, git_ok, head, init_repository, signed_in,
    source_target, tool_path,
};
use blackbox::people::dana;
use blackbox::project::{Tree, manifest_ts, write_checked};
use blackbox::sdk::TempProject;
use blackbox::tool::{Machine, Run};
use blackbox::vm::vm;

fn target_run(machine: &Machine, project: &Path, application: Option<&str>) -> Run {
    let project = project
        .to_str()
        .unwrap_or_else(|| panic!("project path is not UTF-8: {project:?}"));
    let mut args = vec!["source-target", "--project", project, "--json"];
    if let Some(name) = application {
        args.extend(["--application", name]);
    }
    let path = tool_path(machine);
    machine.run_into_files(
        &args,
        &[
            ("PATH", path.as_str()),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ],
        DEPLOY_TIMEOUT,
    )
}

fn write_project(project: &Path, name: &str) -> String {
    fs::create_dir_all(project).unwrap();
    write_checked(project);
    fs::write(project.join("manifest.ts"), manifest_ts(name, "{}")).unwrap();
    init_repository(project);
    commit_all(project, "Project commit")
}

#[test]
fn non_utf8_ancestor_repository_is_accepted_by_source_target() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "native-path-source-board";
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(name).expect_status(201);
    let applications_before = owner.list_applications().json();
    let pushes_before = owner
        .get(&format!("/v1/applications/{name}/pushes"))
        .expect_status(200)
        .json();
    let versions_before = owner.versions(name);
    assert!(versions_before.is_empty());

    let holder = TempProject::new("native-path-source-target");
    let ancestor = holder.dir.join(OsStr::from_bytes(b"parent-\xff"));
    let project = ancestor.join("repo");
    let commit = write_project(&project, name);
    let link = holder.path("repo-link");
    symlink(&project, &link).unwrap();
    assert_eq!(head(&link), commit);

    let project_before = Tree::of(&project);
    let confirmation = source_target(&machine, &link, Some(name), &[]);
    assert!(!confirmation.is_empty());
    assert_eq!(head(&project), commit);
    assert_eq!(
        Tree::of(&project).differences(&project_before),
        Vec::<String>::new(),
        "source-target wrote inside the repository"
    );
    assert_eq!(owner.list_applications().json(), applications_before);
    assert_eq!(owner.versions(name), versions_before);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before,
        "source-target recorded a push"
    );
}

#[test]
fn spaces_and_unicode_in_repository_path_are_accepted() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "unicode-path-source-board";
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(name).expect_status(201);
    let applications_before = owner.list_applications().json();
    let pushes_before = owner
        .get(&format!("/v1/applications/{name}/pushes"))
        .expect_status(200)
        .json();
    let versions_before = owner.versions(name);

    let holder = TempProject::new("unicode-path-source-target");
    let project = holder.path("projet équipe 東京/repo with spaces");
    let commit = write_project(&project, name);
    assert_eq!(
        blackbox::deploy::toplevel(&project).canonicalize().unwrap(),
        project.canonicalize().unwrap()
    );

    let project_before = Tree::of(&project);
    let confirmation = source_target(&machine, &project, Some(name), &[]);
    assert!(!confirmation.is_empty());
    assert_eq!(head(&project), commit);
    assert_eq!(
        Tree::of(&project).differences(&project_before),
        Vec::<String>::new(),
        "source-target wrote inside the repository"
    );
    assert_eq!(owner.list_applications().json(), applications_before);
    assert_eq!(owner.versions(name), versions_before);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before,
        "source-target recorded a push"
    );
}

#[test]
fn linked_worktree_under_non_utf8_ancestor_is_accepted() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "native-linked-worktree-board";
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(name).expect_status(201);
    let applications_before = owner.list_applications().json();
    let pushes_before = owner
        .get(&format!("/v1/applications/{name}/pushes"))
        .expect_status(200)
        .json();
    let versions_before = owner.versions(name);

    let holder = TempProject::new("native-linked-worktree");
    let ancestor = holder.dir.join(OsStr::from_bytes(b"parent-\xff"));
    let main = ancestor.join("main");
    fs::create_dir_all(&main).unwrap();
    fs::write(main.join("README.md"), "The repository's base commit.\n").unwrap();
    init_repository(&main);
    let base = commit_all(&main, "Base commit");
    git_ok(
        &main,
        &["worktree", "add", "-q", "-b", "linked-work", "../linked"],
    );
    let linked = ancestor.join("linked");
    write_checked(&linked);
    fs::write(linked.join("manifest.ts"), manifest_ts(name, "{}")).unwrap();
    let commit = commit_all(&linked, "Project in a linked worktree");
    assert_eq!(head(&main), base);
    assert!(
        fs::metadata(linked.join(".git")).unwrap().is_file(),
        "the harness's own check: a linked worktree has a .git file"
    );
    let link = holder.path("linked-link");
    symlink(&linked, &link).unwrap();
    assert_eq!(head(&link), commit);

    let main_before = Tree::of(&main);
    let linked_before = Tree::of(&linked);
    let confirmation = source_target(&machine, &link, Some(name), &[]);
    assert!(!confirmation.is_empty());
    assert_eq!(head(&linked), commit);
    assert_eq!(head(&main), base);
    assert_eq!(
        Tree::of(&linked).differences(&linked_before),
        Vec::<String>::new(),
        "source-target wrote inside the linked worktree"
    );
    assert_eq!(
        Tree::of(&main).differences(&main_before),
        Vec::<String>::new(),
        "source-target wrote inside the main repository"
    );
    assert_eq!(owner.list_applications().json(), applications_before);
    assert_eq!(owner.versions(name), versions_before);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before,
        "source-target recorded a push"
    );
}

#[test]
fn nested_project_under_non_utf8_ancestor_is_refused_as_nested_project() {
    let vm = vm();
    let machine = signed_in(&vm);
    let new_name = "native-nested-new-board";
    let existing_name = "native-nested-existing-board";
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(existing_name).expect_status(201);
    let applications_before = owner.list_applications().json();
    let pushes_before = owner
        .get(&format!("/v1/applications/{existing_name}/pushes"))
        .expect_status(200)
        .json();
    let versions_before = owner.versions(existing_name);

    let holder = TempProject::new("native-nested-project");
    let ancestor = holder.dir.join(OsStr::from_bytes(b"parent-\xff"));
    let outer = ancestor.join("outer");
    fs::create_dir_all(&outer).unwrap();
    fs::write(
        outer.join("README.md"),
        "The enclosing repository's file.\n",
    )
    .unwrap();
    let app = outer.join("app");
    write_checked(&app);
    fs::write(app.join("manifest.ts"), manifest_ts(new_name, "{}")).unwrap();
    init_repository(&outer);
    commit_all(&outer, "Enclosing repository");
    let link = holder.path("app-link");
    symlink(&app, &link).unwrap();
    assert_eq!(head(&link), head(&outer));

    let outer_before = Tree::of(&outer);
    let app_before = Tree::of(&app);
    for (application, context) in [
        (None, "project mode"),
        (Some(existing_name), "plain Git mode"),
    ] {
        let refused = target_run(&machine, &link, application);
        let message = refused.json_error(1, "nested-project");
        assert!(
            message.to_lowercase().contains("repository")
                && message.to_lowercase().contains("project"),
            "{context}: expected a nested-project message, got {message:?}"
        );
        assert!(
            refused.json()["error"].get("confirmation").is_none(),
            "{context}: expected no source confirmation for a refusal, got\n{}",
            refused.describe()
        );
    }
    let deployed = deploy(&machine, &link, &[]);
    deployed.json_error(1, "nested-project");
    assert_eq!(
        owner.get_application(new_name).status,
        404,
        "a nested-project refusal must not create an Application"
    );
    assert_eq!(owner.list_applications().json(), applications_before);
    assert_eq!(owner.versions(existing_name), versions_before);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{existing_name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before,
        "a nested-project refusal must not record a push"
    );
    assert_eq!(
        Tree::of(&app).differences(&app_before),
        Vec::<String>::new(),
        "a nested-project refusal wrote inside the nested project"
    );
    assert_eq!(
        Tree::of(&outer).differences(&outer_before),
        Vec::<String>::new(),
        "a nested-project refusal wrote inside the enclosing repository"
    );
}

#[test]
fn trailing_carriage_return_in_repository_path_is_accepted() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "carriage-return-path-board";
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(name).expect_status(201);
    let applications_before = owner.list_applications().json();
    let pushes_before = owner
        .get(&format!("/v1/applications/{name}/pushes"))
        .expect_status(200)
        .json();
    let versions_before = owner.versions(name);

    let holder = TempProject::new("cr-path-source-target");
    let project = holder.dir.join("project\r");
    let commit = write_project(&project, name);
    let shown = git_ok(&project, &["rev-parse", "--show-toplevel"]);
    assert_eq!(
        shown.strip_suffix('\n').unwrap(),
        project.to_str().unwrap(),
        "the harness's own check: Git reports the path ending in CR"
    );

    let project_before = Tree::of(&project);
    let confirmation = source_target(&machine, &project, Some(name), &[]);
    assert!(!confirmation.is_empty());
    assert_eq!(head(&project), commit);
    assert_eq!(
        Tree::of(&project).differences(&project_before),
        Vec::<String>::new(),
        "source-target wrote inside the repository"
    );
    assert_eq!(owner.list_applications().json(), applications_before);
    assert_eq!(owner.versions(name), versions_before);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before,
        "source-target recorded a push"
    );
}

#[test]
fn multiline_git_discovery_output_is_refused_as_not_a_repository() {
    let vm = vm();
    let machine = signed_in(&vm);
    let new_name = "multiline-path-new-board";
    let existing_name = "multiline-path-existing-board";
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(existing_name).expect_status(201);
    let applications_before = owner.list_applications().json();
    let pushes_before = owner
        .get(&format!("/v1/applications/{existing_name}/pushes"))
        .expect_status(200)
        .json();
    let versions_before = owner.versions(existing_name);

    let holder = TempProject::new("multiline-path-source-target");
    let project = holder.path("line\nbreak/repo");
    write_project(&project, new_name);

    let project_before = Tree::of(&project);
    for (application, context) in [
        (Some(existing_name), "source-target with --application"),
        (None, "source-target in project mode"),
    ] {
        let refused = target_run(&machine, &project, application);
        refused.json_error(1, "not-a-repository");
        let body = refused.json();
        assert!(
            body["error"].get("confirmation").is_none(),
            "{context}: expected no source confirmation for an ambiguous path, got\n{}",
            refused.describe()
        );
        assert_ne!(
            body["created"],
            serde_json::json!(true),
            "{context}: expected no Application creation claim, got\n{}",
            refused.describe()
        );
    }
    let deployed = deploy(&machine, &project, &[]);
    deployed.json_error(1, "not-a-repository");
    assert_eq!(
        owner.get_application(new_name).status,
        404,
        "an ambiguous discovery refusal must not create an Application"
    );
    assert_eq!(owner.list_applications().json(), applications_before);
    assert_eq!(owner.versions(existing_name), versions_before);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{existing_name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before,
        "an ambiguous discovery refusal must not record a push"
    );
    assert_eq!(
        Tree::of(&project).differences(&project_before),
        Vec::<String>::new(),
        "an ambiguous discovery refusal wrote inside the repository"
    );
}
