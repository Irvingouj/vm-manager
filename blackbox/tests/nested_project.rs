//! A project in a strict subdirectory of a Git repository is refused by
//! `vibe deploy`, `vibe push` and `vibe source-target` (CONTRACT.md, "Git
//! hosting": "A dedicated repository rooted at the project", and "Deploying:
//! The command", step 2). The refusal is exit code `1`, reason
//! `nested-project`, before consent, building, packing, creating an
//! Application, publishing source, recording a push or Version. No flag
//! overrides it, and the repository is left as it was. A project at its own
//! working-tree root is accepted, including a linked worktree and a project
//! inside an enclosing repository, and a root repository with sensitive
//! history still needs explicit source and data-loss approvals.

use std::fs;
use std::path::Path;

use blackbox::Vm;
use blackbox::deploy::{
    BUILDERS, DEPLOY_TIMEOUT, DataLossAtDeploy, Deployed, commit_all, deploy_project, git, git_ok,
    hand_written, head, init_repository, notes_project, path_without_node, signed_in, source_flags,
    source_target, tool_path, toplevel, versions_of,
};
use blackbox::mcp::Client;
use blackbox::people::dana;
use blackbox::project::{manifest_ts, write_checked};
use blackbox::sdk::TempProject;
use blackbox::tool::{Machine, Run};
use blackbox::vm::vm;
use serde_json::json;

fn run_tool(machine: &Machine, args: &[&str]) -> Run {
    let path = tool_path(machine);
    run_tool_with_path(machine, args, &path)
}

fn run_tool_with_path(machine: &Machine, args: &[&str], path: &str) -> Run {
    machine.run_into_files(
        args,
        &[
            ("PATH", path),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ],
        DEPLOY_TIMEOUT,
    )
}

fn deploy_run_with_path(machine: &Machine, dir: &Path, extra: &[&str], path: &str) -> Run {
    let dir = dir.to_str().expect("project path is UTF-8");
    let mut args = vec!["deploy", "--project", dir, "--json"];
    args.extend_from_slice(extra);
    run_tool_with_path(machine, &args, path)
}

fn deploy_run(machine: &Machine, dir: &Path, extra: &[&str]) -> Run {
    let dir = dir.to_str().expect("project path is UTF-8");
    let mut args = vec!["deploy", "--project", dir, "--json"];
    args.extend_from_slice(extra);
    run_tool(machine, &args)
}

fn deploy_words(machine: &Machine, dir: &Path, extra: &[&str]) -> Run {
    let dir = dir.to_str().expect("project path is UTF-8");
    let mut args = vec!["deploy", "--project", dir];
    args.extend_from_slice(extra);
    run_tool(machine, &args)
}

fn deploy_approved_run(machine: &Machine, dir: &Path, extra: &[&str]) -> Run {
    let confirmation = source_target(machine, dir, None, &[]);
    let mut flags = extra.to_vec();
    flags.extend(source_flags(&confirmation));
    deploy_run(machine, dir, &flags)
}

fn push_run(machine: &Machine, name: &str, dir: &Path, extra: &[&str]) -> Run {
    let dir = dir.to_str().expect("project path is UTF-8");
    let mut args = vec!["push", name, "--project", dir, "--json"];
    args.extend_from_slice(extra);
    run_tool(machine, &args)
}

fn push_words(machine: &Machine, name: &str, dir: &Path) -> Run {
    let dir = dir.to_str().expect("project path is UTF-8");
    run_tool(machine, &["push", name, "--project", dir])
}

fn push_approved_run(machine: &Machine, name: &str, dir: &Path, extra: &[&str]) -> Run {
    let confirmation = source_target(machine, dir, Some(name), &[]);
    let mut flags = extra.to_vec();
    flags.extend(source_flags(&confirmation));
    push_run(machine, name, dir, &flags)
}

fn source_target_run(machine: &Machine, dir: &Path, application: Option<&str>) -> Run {
    let dir = dir.to_str().expect("project path is UTF-8");
    let mut args = vec!["source-target", "--project", dir, "--json"];
    if let Some(name) = application {
        args.extend(["--application", name]);
    }
    run_tool(machine, &args)
}

fn source_target_words(machine: &Machine, dir: &Path) -> Run {
    let dir = dir.to_str().expect("project path is UTF-8");
    run_tool(machine, &["source-target", "--project", dir])
}

fn clone_run(machine: &Machine, name: &str, dir: &Path) -> Run {
    run_tool(
        machine,
        &[
            "clone",
            name,
            dir.to_str().expect("clone path is UTF-8"),
            "--json",
        ],
    )
}

fn pushes(vm: &Vm, name: &str) -> serde_json::Value {
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .get(&format!("/v1/applications/{name}/pushes"))
        .expect_status(200)
        .json()
}

fn assert_application_absent(vm: &Vm, name: &str, context: &str) {
    let answer = vm
        .api_as(&dana().in_groups(&[BUILDERS]))
        .get_application(name);
    assert_eq!(
        answer.status,
        404,
        "{context}: expected nothing sent, but Application {name} answered\n{}",
        answer.describe()
    );
}

fn assert_nested_message(message: &str, context: &str) {
    let lower = message.to_lowercase();
    let enclosing = lower.contains("repository")
        && (lower.contains("inside")
            || lower.contains("within")
            || lower.contains("subdirectory")
            || lower.contains("subfolder")
            || lower.contains("larger")
            || lower.contains("enclosing")
            || lower.contains("outer"));
    assert!(
        lower.contains("project") && enclosing,
        "{context}: expected the message to say the project is inside a larger repository, got {message:?}"
    );
    let separate =
        (lower.contains("separate") || lower.contains("own") || lower.contains("dedicated"))
            && lower.contains("repository");
    assert!(
        separate,
        "{context}: expected the message to say to separate it into its own repository, got {message:?}"
    );
    assert!(
        lower.contains("root")
            || lower.contains("top level")
            || lower.contains("top-level")
            || lower.contains("project directory"),
        "{context}: expected the message to name the project root, got {message:?}"
    );
    let nothing = (lower.contains("nothing") || lower.contains("not ") || lower.contains("no "))
        && (lower.contains("built") || lower.contains("build"))
        && (lower.contains("sent") || lower.contains("send") || lower.contains("upload"));
    assert!(
        nothing,
        "{context}: expected the message to say nothing was built or sent, got {message:?}"
    );
}

fn assert_refused_nested(run: &Run, context: &str) -> String {
    let message = run.json_error(1, "nested-project");
    let body = run.json();
    assert!(
        body["error"].get("confirmation").is_none(),
        "{context}: expected no source confirmation for a nested project, got\n{}",
        run.describe()
    );
    assert_ne!(
        body["created"],
        json!(true),
        "{context}: expected no Application creation claim, got\n{}",
        run.describe()
    );
    assert_nested_message(&message, context);
    message
}

#[derive(Debug, PartialEq, Eq)]
struct RepoState {
    head: String,
    refs: String,
    history: String,
    reflog: String,
    objects: String,
    unreachable: String,
    status: String,
}

fn repo_state(dir: &Path) -> RepoState {
    RepoState {
        head: git_ok(dir, &["rev-parse", "HEAD"]),
        refs: git_ok(dir, &["for-each-ref", "--format=%(refname) %(objectname)"]),
        history: git_ok(dir, &["rev-list", "--objects", "--all"]),
        reflog: git_ok(dir, &["reflog", "show", "--all", "--format=%H %gs"]),
        objects: git_ok(dir, &["count-objects", "-v"]),
        unreachable: git_ok(dir, &["fsck", "--full", "--unreachable", "--no-reflogs"]),
        status: git_ok(dir, &["status", "--porcelain"]),
    }
}

fn assert_unchanged_before_after(before: &RepoState, dir: &Path, context: &str) {
    assert_eq!(
        *before,
        repo_state(dir),
        "{context}: expected the repository's HEAD, refs, history, reflog, objects and status unchanged"
    );
}

#[test]
fn nested_deploy_is_refused_before_consent_building_or_creating_an_application() {
    let vm = vm();
    let machine = signed_in(&vm);
    let root = TempProject::new("nested-deploy");
    let app = root.path("app");
    write_checked(&app);
    fs::write(
        app.join("manifest.ts"),
        manifest_ts("nested-deploy-board", "{}"),
    )
    .unwrap();
    root.write("README.md", "The enclosing repository's own file.\n");
    init_repository(&root.dir);
    commit_all(&root.dir, "Enclosing repository");
    assert_eq!(
        toplevel(&app).canonicalize().unwrap(),
        root.dir.canonicalize().unwrap()
    );

    let repo_before = repo_state(&root.dir);
    let app_before = blackbox::deploy::project_tree(&app);

    // `vibe check` is not changed by the nested-project refusal.
    let dir = app.to_str().expect("project path is UTF-8");
    assert_eq!(
        run_tool(&machine, &["check", "--project", dir, "--json"]).code,
        Some(0),
        "expected `vibe check` to accept the nested project"
    );

    // No flags: a nested project must be refused as nested-project, not
    // asked for source approval.
    assert_refused_nested(&deploy_run(&machine, &app, &[]), "nested deploy");
    let words = deploy_words(&machine, &app, &[]);
    words.text_error(1);
    assert_nested_message(&words.stderr, "nested deploy in words");

    // No flag overrides the refusal.
    let confirmation = "0".repeat(64);
    let overriding = [
        "--allow-data-loss",
        "--allow-source-upload",
        "--confirm-source",
        confirmation.as_str(),
    ];
    assert_refused_nested(
        &deploy_run(&machine, &app, &overriding),
        "nested deploy with every approval flag",
    );

    // The refusal comes before `node` and before building or writing
    // anything in the project.
    let without_node = path_without_node(&machine);
    assert_refused_nested(
        &deploy_run_with_path(&machine, &app, &[], &without_node),
        "nested deploy without node",
    );

    assert_application_absent(&vm, "nested-deploy-board", "nested deploy");
    assert_eq!(
        app_before.differences(&blackbox::deploy::project_tree(&app)),
        Vec::<String>::new(),
        "nested deploy wrote inside the project"
    );
    assert_unchanged_before_after(&repo_before, &root.dir, "nested deploy");

    // A project inside a repository is still refused when it has
    // uncommitted changes of its own: nested-project comes first.
    fs::write(app.join("src/index.ts"), "// uncommitted\nexport {};\n").unwrap();
    let dirty_repo = repo_state(&root.dir);
    let dirty_tree = blackbox::deploy::project_tree(&app);
    assert_refused_nested(
        &deploy_run(&machine, &app, &[]),
        "nested deploy with an uncommitted change",
    );
    assert_unchanged_before_after(&dirty_repo, &root.dir, "nested deploy with a change");
    assert_eq!(
        dirty_tree.differences(&blackbox::deploy::project_tree(&app)),
        Vec::<String>::new()
    );
    assert_application_absent(&vm, "nested-deploy-board", "nested deploy with a change");
}

#[test]
fn nested_push_is_refused_preserving_hosted_history_refs_and_serving_version() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "nested-push-board";
    let existing = deploy_project("nested-push-existing", name);
    let first = Deployed::of(&deploy_approved_run(&machine, &existing.dir, &[])).git_commit;
    assert_eq!(first, head(&existing.dir));
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let pushes_before = owner
        .get(&format!("/v1/applications/{name}/pushes"))
        .expect_status(200)
        .json();
    let versions_before = owner.versions(name);
    assert_eq!(versions_before.len(), 1);
    assert_eq!(versions_of(&vm, name), (1, json!(1)));

    let root = TempProject::new("nested-push");
    let app = root.path("app");
    write_checked(&app);
    fs::write(app.join("manifest.ts"), manifest_ts(name, "{}")).unwrap();
    root.write("README.md", "The enclosing repository's own file.\n");
    root.write(
        "deleted.txt",
        "Earlier contents of the enclosing repository.\n",
    );
    init_repository(&root.dir);
    commit_all(&root.dir, "Original enclosing tree");
    fs::remove_file(root.path("deleted.txt")).unwrap();
    let outer_main = commit_all(&root.dir, "Remove an enclosing file");
    git_ok(&root.dir, &["switch", "--orphan", "unrelated"]);
    root.write("unrelated.txt", "Other branch only\n");
    let unrelated = commit_all(&root.dir, "Independent enclosing history");
    let unrelated_blob = git_ok(&root.dir, &["rev-parse", "HEAD:unrelated.txt"]);
    git_ok(&root.dir, &["switch", "main"]);
    assert_eq!(head(&root.dir), outer_main);

    let repo_before = repo_state(&root.dir);
    let app_before = blackbox::deploy::project_tree(&app);

    assert_refused_nested(
        &push_run(&machine, name, &app, &[]),
        "nested push without approvals",
    );
    let words = push_words(&machine, name, &app);
    words.text_error(1);
    assert_nested_message(&words.stderr, "nested push in words");
    let confirmation = "0".repeat(64);
    let overriding = [
        "--allow-source-upload",
        "--confirm-source",
        confirmation.as_str(),
    ];
    assert_refused_nested(
        &push_run(&machine, name, &app, &overriding),
        "nested push with every approval flag",
    );

    // The existing Application's push history, Versions and serving
    // Version are untouched, and its hosted repository still serves only
    // the previously pushed commit.
    let after = vm.api_as(&dana().in_groups(&[BUILDERS]));
    assert_eq!(
        after
            .get(&format!("/v1/applications/{name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before
    );
    assert_eq!(after.versions(name), versions_before);
    assert_eq!(versions_of(&vm, name), (1, json!(1)));
    let dest = machine.root().join("clone-existing");
    let cloned = clone_run(&machine, name, &dest);
    assert_eq!(cloned.ok_json()["git_commit"], json!(first.as_str()));
    assert_eq!(head(&dest), first);
    for (what, object) in [
        ("the nested repository", outer_main.as_str()),
        ("its unrelated branch", unrelated.as_str()),
        ("its unrelated blob", unrelated_blob.trim()),
    ] {
        assert_ne!(
            git(&dest, &["cat-file", "-e", object]).code,
            Some(0),
            "{what} was sent to the existing Application"
        );
    }

    assert_eq!(
        app_before.differences(&blackbox::deploy::project_tree(&app)),
        Vec::<String>::new(),
        "nested push wrote inside the project"
    );
    assert_unchanged_before_after(&repo_before, &root.dir, "nested push");
}

#[test]
fn nested_source_target_is_refused_in_project_and_plain_git_modes() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "nested-source-board";
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(name).expect_status(201);
    assert!(owner.versions(name).is_empty());
    let pushes_before = owner
        .get(&format!("/v1/applications/{name}/pushes"))
        .expect_status(200)
        .json();

    let root = TempProject::new("nested-source-target");
    let app = root.path("app");
    write_checked(&app);
    fs::write(app.join("manifest.ts"), manifest_ts(name, "{}")).unwrap();
    root.write(
        "plain/note.txt",
        "A plain Git project in a strict subdirectory.\n",
    );
    root.write("README.md", "The enclosing repository's own file.\n");
    init_repository(&root.dir);
    commit_all(&root.dir, "Enclosing repository");
    assert_eq!(
        toplevel(&app).canonicalize().unwrap(),
        root.dir.canonicalize().unwrap()
    );
    let plain = root.path("plain");
    assert_eq!(
        toplevel(&plain).canonicalize().unwrap(),
        root.dir.canonicalize().unwrap()
    );
    let repo_before = repo_state(&root.dir);
    let app_before = blackbox::deploy::project_tree(&app);

    assert_refused_nested(
        &source_target_run(&machine, &app, None),
        "nested source-target in project mode",
    );
    assert_refused_nested(
        &source_target_run(&machine, &app, Some(name)),
        "nested source-target with --application",
    );
    assert_refused_nested(
        &source_target_run(&machine, &plain, Some(name)),
        "nested plain Git source-target with --application",
    );
    let words = source_target_words(&machine, &app);
    words.text_error(1);
    assert_nested_message(&words.stderr, "nested source-target in words");

    let after = vm.api_as(&dana().in_groups(&[BUILDERS]));
    assert!(after.versions(name).is_empty());
    assert_eq!(
        after
            .get(&format!("/v1/applications/{name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before
    );
    assert_eq!(
        app_before.differences(&blackbox::deploy::project_tree(&app)),
        Vec::<String>::new(),
        "nested source-target wrote inside the project"
    );
    assert_unchanged_before_after(&repo_before, &root.dir, "nested source-target");
}

#[test]
fn nested_mcp_tools_are_refused_and_leave_source_and_repository_unchanged() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "nested-mcp-board";
    let existing = deploy_project("nested-mcp-existing", name);
    let first = Deployed::of(&deploy_approved_run(&machine, &existing.dir, &[])).git_commit;
    assert_eq!(first, head(&existing.dir));
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let pushes_before = owner
        .get(&format!("/v1/applications/{name}/pushes"))
        .expect_status(200)
        .json();
    let versions_before = owner.versions(name);

    let root = TempProject::new("nested-mcp");
    let app = root.path("app");
    write_checked(&app);
    fs::write(app.join("manifest.ts"), manifest_ts(name, "{}")).unwrap();
    root.write("README.md", "The enclosing repository's own file.\n");
    init_repository(&root.dir);
    commit_all(&root.dir, "Enclosing repository");
    git_ok(&root.dir, &["switch", "--orphan", "unrelated"]);
    root.write("unrelated.txt", "Other branch only\n");
    let unrelated = commit_all(&root.dir, "Independent enclosing history");
    let unrelated_blob = git_ok(&root.dir, &["rev-parse", "HEAD:unrelated.txt"]);
    git_ok(&root.dir, &["switch", "main"]);
    let outer_head = head(&root.dir);
    let repo_before = repo_state(&root.dir);
    let app_before = blackbox::deploy::project_tree(&app);

    let mut client = Client::ready(&machine);
    client.secret = Some(machine.kept_credential(&vm));
    let dir = app.to_str().expect("project path is UTF-8");
    let confirmation = "0".repeat(64);
    let approve = |tool: &str, args: &[&str], client: &mut Client| {
        let reply = client.refused(tool, args);
        assert_eq!(
            reply["error"]["reason"], "nested-project",
            "{tool}: {reply}"
        );
        assert!(
            reply["error"].get("confirmation").is_none(),
            "{tool}: expected no confirmation, got {reply}"
        );
        let message = reply["error"]["message"].as_str().unwrap_or_default();
        assert_nested_message(message, tool);
    };
    approve("vibe_deploy", &["--project", dir], &mut client);
    approve(
        "vibe_deploy",
        &[
            "--project",
            dir,
            "--allow-source-upload",
            "--confirm-source",
            confirmation.as_str(),
            "--allow-data-loss",
        ],
        &mut client,
    );
    approve("vibe_push", &[name, "--project", dir], &mut client);
    approve(
        "vibe_push",
        &[
            name,
            "--project",
            dir,
            "--allow-source-upload",
            "--confirm-source",
            confirmation.as_str(),
        ],
        &mut client,
    );
    approve("vibe_source_target", &["--project", dir], &mut client);
    approve(
        "vibe_source_target",
        &["--project", dir, "--application", name],
        &mut client,
    );
    client.ping();
    client.finish();

    let after = vm.api_as(&dana().in_groups(&[BUILDERS]));
    assert_eq!(
        after
            .get(&format!("/v1/applications/{name}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before
    );
    assert_eq!(after.versions(name), versions_before);
    assert_eq!(versions_of(&vm, name), (1, json!(1)));
    let dest = machine.root().join("clone-existing");
    let cloned = clone_run(&machine, name, &dest);
    assert_eq!(cloned.ok_json()["git_commit"], json!(first.as_str()));
    assert_eq!(head(&dest), first);
    for object in [
        outer_head.as_str(),
        unrelated.as_str(),
        unrelated_blob.trim(),
    ] {
        assert_ne!(
            git(&dest, &["cat-file", "-e", object]).code,
            Some(0),
            "an object of the nested repository was sent through MCP"
        );
    }
    assert_eq!(
        app_before.differences(&blackbox::deploy::project_tree(&app)),
        Vec::<String>::new(),
        "nested MCP call wrote inside the project"
    );
    assert_unchanged_before_after(&repo_before, &root.dir, "nested MCP calls");
}

#[test]
fn a_project_with_its_own_repository_inside_an_enclosing_repository_is_accepted() {
    let vm = vm();
    let machine = signed_in(&vm);
    let outer = TempProject::new("accepted-inner-root");
    outer.write("README.md", "The enclosing repository's own file.\n");
    init_repository(&outer.dir);
    let outer_commit = commit_all(&outer.dir, "Enclosing repository");
    let app = outer.path("app");
    write_checked(&app);
    fs::write(app.join("manifest.ts"), manifest_ts("own-root-board", "{}")).unwrap();
    init_repository(&app);
    let inner_commit = commit_all(&app, "Inner repository");
    assert_eq!(
        toplevel(&app).canonicalize().unwrap(),
        app.canonicalize().unwrap()
    );
    assert_ne!(inner_commit, outer_commit);
    let outer_before = repo_state(&outer.dir);
    let app_before = repo_state(&app);
    let app_tree_before = blackbox::deploy::project_tree(&app);

    let deployed = Deployed::of(&deploy_approved_run(&machine, &app, &[]));
    assert_eq!(deployed.application, "own-root-board");
    assert_eq!(deployed.version, 1);
    assert_eq!(deployed.git_commit, inner_commit);
    assert_eq!(head(&app), inner_commit);
    assert_eq!(
        app_tree_before.differences(&blackbox::deploy::project_tree(&app)),
        Vec::<String>::new(),
        "accepted deploy wrote inside the project"
    );
    assert_eq!(repo_state(&app), app_before);
    assert_eq!(
        repo_state(&outer.dir),
        outer_before,
        "the tool touched the enclosing repository"
    );

    fs::write(app.join("note.txt"), "Second inner commit\n").unwrap();
    let second = commit_all(&app, "Second inner commit");
    let pushed = push_approved_run(&machine, "own-root-board", &app, &[]);
    assert_eq!(pushed.ok_json()["git_commit"], json!(second));
    let rows = pushes(&vm, "own-root-board");
    assert_eq!(rows["pushes"][0]["git_commit"], json!(second));
    assert_eq!(versions_of(&vm, "own-root-board"), (1, json!(1)));
    assert_eq!(
        repo_state(&outer.dir),
        outer_before,
        "the tool touched the enclosing repository during push"
    );
}

#[test]
fn a_linked_worktree_at_its_root_is_accepted() {
    let vm = vm();
    let machine = signed_in(&vm);
    let holder = TempProject::new("accepted-linked-worktree");
    let repo = holder.path("main");
    fs::create_dir_all(&repo).unwrap();
    holder.write("main/README.md", "The repository's base commit.\n");
    init_repository(&repo);
    let base = commit_all(&repo, "Base commit");
    let worktree = holder.path("linked");
    git_ok(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked-work",
            worktree.to_str().expect("worktree path is UTF-8"),
        ],
    );
    write_checked(&worktree);
    fs::write(
        worktree.join("manifest.ts"),
        manifest_ts("linked-worktree-board", "{}"),
    )
    .unwrap();
    let commit = commit_all(&worktree, "Project in a linked worktree");
    assert_eq!(
        toplevel(&worktree).canonicalize().unwrap(),
        worktree.canonicalize().unwrap()
    );
    assert!(
        fs::metadata(worktree.join(".git")).unwrap().is_file(),
        "the harness's own check: a linked worktree has a .git file"
    );
    assert_eq!(head(&repo), base);
    let repo_before = repo_state(&repo);
    let worktree_before = repo_state(&worktree);

    let confirmation = source_target(&machine, &worktree, None, &[]);
    assert!(!confirmation.is_empty());
    let deployed = Deployed::of(&deploy_approved_run(&machine, &worktree, &[]));
    assert_eq!(deployed.application, "linked-worktree-board");
    assert_eq!(deployed.version, 1);
    assert_eq!(deployed.git_commit, commit);
    assert_eq!(head(&worktree), commit);
    assert_eq!(head(&repo), base);
    assert_eq!(repo_state(&worktree), worktree_before);
    assert_eq!(repo_state(&repo), repo_before);
}

#[test]
fn a_root_repository_with_sensitive_history_still_needs_source_and_data_loss_approval() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "root-approvals-board";
    let project = notes_project(&machine, "root-approvals", name);
    project.write("secret.txt", "Deleted sensitive content\n");
    commit_all(&project.dir, "Add a sensitive file");
    fs::remove_file(project.dir.join("secret.txt")).unwrap();
    let first_commit = commit_all(&project.dir, "Remove the sensitive file");
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));

    // A root repository's history still needs explicit source approval.
    let no_flags = deploy_run(&machine, &project.dir, &[]);
    let message = no_flags.json_error(3, "source-upload-confirmation-required");
    let lower = message.to_lowercase();
    assert!(
        lower.contains("histor")
            && (lower.contains("deleted") || lower.contains("removed"))
            && (lower.contains("whole") || lower.contains("entire") || lower.contains("reachable")),
        "expected the source approval to explain the whole history including deleted files, got {message:?}"
    );
    assert_eq!(owner.get_application(name).status, 404);
    deploy_run(&machine, &project.dir, &["--allow-data-loss"])
        .json_error(3, "source-upload-confirmation-required");
    deploy_run(&machine, &project.dir, &["--allow-source-upload"])
        .json_error(3, "source-upload-confirmation-required");
    let confirmation = source_target(&machine, &project.dir, None, &[]);
    deploy_run(
        &machine,
        &project.dir,
        &["--confirm-source", confirmation.as_str()],
    )
    .json_error(3, "source-upload-confirmation-required");
    assert_eq!(owner.get_application(name).status, 404);

    let first = Deployed::of(&deploy_approved_run(&machine, &project.dir, &[]));
    assert_eq!(first.version, 1);
    assert_eq!(first.git_commit, first_commit);
    assert_eq!(versions_of(&vm, name), (1, json!(1)));

    // Data-loss approval is independent of source approval.
    hand_written(
        &machine,
        &project,
        "delete_notes",
        "DELETE FROM \"notes\";\n",
    );
    let destructive = commit_all(&project.dir, "Delete the notes rows");
    let after_delete = source_target(&machine, &project.dir, None, &[]);
    let refused = deploy_run(&machine, &project.dir, &source_flags(&after_delete));
    let loss = DataLossAtDeploy::of(&refused);
    assert_eq!(loss.migrations.len(), 1);
    assert_eq!(versions_of(&vm, name), (1, json!(1)));
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{name}/pushes"))
            .expect_status(200)
            .json()["pushes"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "data-loss refusal must not publish source"
    );

    let final_confirmation = source_target(&machine, &project.dir, None, &[]);
    let mut both = source_flags(&final_confirmation).to_vec();
    both.push("--allow-data-loss");
    let second = Deployed::of(&deploy_run(&machine, &project.dir, &both));
    assert_eq!(second.version, 2);
    assert_eq!(second.git_commit, destructive);
    assert_eq!(versions_of(&vm, name), (2, json!(2)));
}
