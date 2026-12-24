//! An approved MCP `vibe_push` to an existing Application whose local Git
//! stops consuming the pack before upload: EOF on MCP input must cancel it
//! cleanly, leaving no owned process and changing neither remote tip, push
//! history nor serving Version. Linux only, verified through proc identities,
//! pidfds and the live Git stdin pipe.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::time::Duration;

use blackbox::deploy::{self, Deployed};
use blackbox::mcp::{Client, LATEST};
use blackbox::people::dana;
use blackbox::sdk::TempProject;
use blackbox::tool::{Machine, Run, set_mode};
use blackbox::vm::{Vm, vm};
use blackbox::wait;
use serde_json::{Value, json};

use super::cleanup::DevCleanupGuard;
use super::process::{ProcSnapshot, ProcessHandle, open_verified_process};
use super::{push_chain, readiness};

const APP: &str = "mcp-pending-push";
const PENDING_FILE: &str = "pending-incompressible.bin";
const PENDING_BYTES: usize = 512 * 1024;
const POLL: Duration = Duration::from_millis(25);
const CHAIN_WAIT: Duration = Duration::from_secs(60);
const PIPE_FULL_WAIT: Duration = Duration::from_secs(20);
const MCP_EXIT_WAIT: Duration = Duration::from_secs(25);

struct Baseline {
    commit: String,
    history: Value,
    versions: Value,
}

pub(super) fn run() {
    let vm = vm();
    let machine = deploy::signed_in(&vm);
    let project = deploy::deploy_project("mcp-push-disconnect", APP);
    let base_path = deploy::tool_path(&machine);

    let baseline = baseline_deploy_and_capture(&machine, &project, &base_path);
    let pending_commit = commit_pending_incompressible_file(&project, &baseline.commit);
    let fake_bin = install_fake_git(&machine);
    let mcp_path = format!("{}:{base_path}", fake_bin.display());

    let mut client = Client::start(&machine, &[("PATH", &mcp_path)]);
    client.initialize(LATEST);
    client.secret = Some(machine.kept_credential(&vm));
    let mut cleanup = DevCleanupGuard::new();
    let mcp_index = track_mcp(&mut cleanup, &client);
    let project_dir = project
        .dir
        .to_str()
        .unwrap_or_else(|| panic!("project path is not UTF-8: {:?}", project.dir));

    refuse_then_send_approved_push(&mut client, project_dir);
    wait_until_blocked(&mut cleanup, &client, project_dir);
    close_input_and_assert_clean_exit(client, &cleanup, mcp_index);
    assert_remote_unchanged(&vm, &machine, &baseline, &base_path, &pending_commit);
}

fn baseline_deploy_and_capture(
    machine: &Machine,
    project: &TempProject,
    base_path: &str,
) -> Baseline {
    let commit = deploy::head(&project.dir);
    let target = deploy::source_target(machine, &project.dir, None, &[]);
    let baseline_run = deploy::deploy(machine, &project.dir, &deploy::source_flags(&target));
    let baseline = Deployed::of(&baseline_run);
    assert_eq!(baseline.application, APP);
    assert!(
        baseline.created,
        "expected the baseline deploy to create {APP}, got {}",
        baseline_run.describe()
    );
    assert_eq!(baseline.version, 1);
    assert_eq!(baseline.git_commit, commit);

    let baseline_clone = machine.root().join("mcp-push-baseline-clone");
    let cloned = run_tool(
        machine,
        &[
            "clone",
            APP,
            baseline_clone
                .to_str()
                .expect("baseline clone path is UTF-8"),
            "--json",
        ],
        base_path,
    );
    let cloned_body = cloned.ok_json();
    assert_eq!(cloned_body["application"], json!(APP));
    assert_eq!(cloned_body["git_commit"], json!(commit));
    assert_eq!(deploy::head(&baseline_clone), commit);

    let history = run_tool(machine, &["pushes", APP, "--json"], base_path).ok_json();
    let rows = history["pushes"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `pushes` an array, got {history}"));
    assert_eq!(
        rows.len(),
        1,
        "expected one baseline push record, got {history}"
    );
    assert_eq!(rows[0]["git_commit"], json!(commit), "{history}");

    let versions = run_tool(machine, &["versions", APP, "--json"], base_path).ok_json();
    assert_eq!(versions["serving_version"], json!(1));
    assert_eq!(versions["latest_version"], json!(1));
    let listed = versions["versions"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `versions` an array, got {versions}"));
    assert_eq!(listed.len(), 1, "{versions}");
    assert_eq!(listed[0]["git_commit"], json!(commit));
    assert_eq!(listed[0]["serving"], json!(true));

    Baseline {
        commit,
        history,
        versions,
    }
}

fn commit_pending_incompressible_file(project: &TempProject, baseline_commit: &str) -> String {
    fs::write(
        project.dir.join(PENDING_FILE),
        incompressible_bytes(PENDING_BYTES),
    )
    .unwrap_or_else(|error| panic!("cannot write pending incompressible file: {error}"));
    let pending_commit = deploy::commit_all(&project.dir, "Add pending incompressible file");
    assert_ne!(pending_commit, baseline_commit);
    assert_eq!(
        deploy::status(&project.dir).trim(),
        "",
        "expected a clean working tree after committing the pending file"
    );
    pending_commit
}

fn install_fake_git(machine: &Machine) -> PathBuf {
    let dir = machine.root().join("mcp-push-fake-git");
    fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("cannot make fake Git folder {}: {error}", dir.display()));
    let real = dir.join("real-git");
    symlink(deploy::git_binary(), &real).unwrap_or_else(|error| {
        panic!(
            "cannot link real Git {} at {}: {error}",
            deploy::git_binary().display(),
            real.display()
        )
    });
    let wrapper = dir.join("git");
    let script = r#"#!/bin/sh
intercept=0
stdin=0
for arg do
  case "$arg" in
    index-pack) intercept=1 ;;
    --stdin) stdin=1 ;;
  esac
done
if [ "$intercept" = 1 ] && [ "$stdin" = 1 ]; then
  /bin/sleep 60 </dev/null &
  child=$!
  wait "$child"
  exit $?
fi
exec "${0%/*}/real-git" "$@"
"#;
    fs::write(&wrapper, script)
        .unwrap_or_else(|error| panic!("cannot write fake Git {}: {error}", wrapper.display()));
    set_mode(&wrapper, 0o700);
    dir
}

fn track_mcp(cleanup: &mut DevCleanupGuard, client: &Client) -> usize {
    let snapshot = ProcSnapshot::read(client.pid(), "MCP")
        .unwrap_or_else(|error| panic!("cannot read the MCP session's process snapshot: {error}"));
    assert_eq!(
        snapshot.parent,
        std::process::id(),
        "expected MCP {} to be a direct child of the test process {}",
        snapshot.pid,
        std::process::id()
    );
    let handle = open_verified_process(&snapshot, "MCP").unwrap_or_else(|error| {
        panic!("cannot open a verified pidfd for the MCP session: {error}")
    });
    cleanup.keep("MCP", handle)
}

fn refuse_then_send_approved_push(client: &mut Client, project_dir: &str) {
    let refused = client.refused("vibe_push", &[APP, "--project", project_dir]);
    assert_eq!(
        refused["error"]["reason"],
        json!("source-upload-confirmation-required"),
        "expected the unapproved MCP push to require source confirmation, got {refused}"
    );
    let confirmation = refused["error"]["confirmation"]
        .as_str()
        .unwrap_or_else(|| panic!("expected `error.confirmation` a string, got {refused}"));
    assert!(
        !confirmation.trim().is_empty(),
        "expected a non-empty source confirmation, got {refused}"
    );
    assert!(
        !confirmation.starts_with("create-"),
        "expected an existing-Application push confirmation, got {confirmation:?}"
    );

    let flags = deploy::source_flags(confirmation);
    let mut approved_args = vec![APP, "--project", project_dir];
    approved_args.extend(flags);
    client.send(
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "vibe_push", "arguments": {"args": approved_args}}
        })
        .to_string(),
    );
}

fn wait_until_blocked(cleanup: &mut DevCleanupGuard, client: &Client, project_dir: &str) {
    let (_chain, handles) = wait::within(CHAIN_WAIT, POLL, || {
        let chain = push_chain::locate(client.pid(), APP, project_dir)?;
        let handles = [
            open_verified_process(&chain.supervisor, "supervisor")?,
            open_verified_process(&chain.cli, "CLI")?,
            open_verified_process(&chain.guard, "guard")?,
            open_verified_process(&chain.git, "Git")?,
            open_verified_process(&chain.descendant, "Git descendant")?,
        ];
        if handles.iter().any(|handle| !handle.running()) {
            return Err("a process exited while its pidfd was being verified".to_owned());
        }
        Ok((chain, handles))
    })
    .unwrap_or_else(|error| {
        panic!(
            "expected the approved MCP push to show a verified MCP -> supervisor -> CLI -> guard/Git -> descendant chain under MCP {} within {CHAIN_WAIT:?}: {error}; {}",
            client.pid(),
            cleanup.state_summary()
        )
    });
    let labels = ["supervisor", "CLI", "guard", "Git", "Git descendant"];
    let [supervisor, cli, guard, git, descendant] = handles;
    let indices = [
        cleanup.keep("supervisor", supervisor),
        cleanup.keep("CLI", cli),
        cleanup.keep("guard", guard),
        cleanup.keep("Git", git),
        cleanup.keep("Git descendant", descendant),
    ];
    let git_index = indices[3];

    let (available, capacity) = wait::within(PIPE_FULL_WAIT, POLL, || {
        for (label, index) in labels.iter().copied().zip(indices) {
            if !cleanup.handle(index).running() {
                return Err(format!(
                    "{label} {} exited before the Git input pipe became full",
                    cleanup.handle(index).id.pid
                ));
            }
        }
        let (available, capacity) = push_chain::git_stdin_pipe(cleanup.handle(git_index))?;
        if available == 0 {
            return Err(format!(
                "Git stdin pipe has FIONREAD 0 of capacity {capacity} bytes"
            ));
        }
        if available != capacity {
            return Err(format!(
                "Git stdin pipe is not full: FIONREAD {available} of capacity {capacity} bytes"
            ));
        }
        Ok((available, capacity))
    })
    .unwrap_or_else(|seen| {
        panic!(
            "expected Git's stdin pipe to be full within {PIPE_FULL_WAIT:?}: {seen}; {}",
            cleanup.state_summary()
        )
    });
    assert!(
        capacity > 0 && available == capacity,
        "expected FIONREAD ({available}) to equal F_GETPIPE_SZ ({capacity})"
    );
    for (label, index) in labels.iter().copied().zip(indices) {
        assert!(
            cleanup.handle(index).running(),
            "expected {label} {} alive with the full Git stdin pipe; {}",
            cleanup.handle(index).id.pid,
            cleanup.state_summary()
        );
    }
}

fn close_input_and_assert_clean_exit(client: Client, cleanup: &DevCleanupGuard, mcp_index: usize) {
    let running = client.close_input();
    let mcp = cleanup.handle(mcp_index);
    let owned: Vec<(&'static str, &ProcessHandle)> = cleanup
        .kept()
        .into_iter()
        .filter(|(label, _)| *label != "MCP")
        .collect();
    let not_ready = readiness::wait_for_mcp_exit_and_probe_owned(mcp, &owned, MCP_EXIT_WAIT)
        .unwrap_or_else(|error| {
            panic!(
                "could not observe the MCP session's pidfd exit readiness: {error}; {}",
                cleanup.state_summary()
            )
        });
    assert!(
        not_ready.is_empty(),
        "when the MCP session first became exit-ready on its pidfd, owned process pidfds were not already exit-ready: {not_ready:?}; {}",
        cleanup.state_summary()
    );

    let mcp_run = running.wait(MCP_EXIT_WAIT);
    assert_eq!(
        mcp_run.code,
        Some(0),
        "expected the MCP session to exit normally after EOF during approved push verification; {}",
        mcp_run.describe()
    );
    assert_eq!(
        mcp_run.stdout.lines().count(),
        2,
        "expected only the initialize and unapproved-refusal replies on stdout; {}",
        mcp_run.describe()
    );
    let ids: Vec<Value> = mcp_run
        .stdout
        .lines()
        .map(|line| {
            let record: Value =
                serde_json::from_str(line).expect("MCP stdout carries only JSON-RPC records");
            assert_eq!(record["jsonrpc"], "2.0", "{record}");
            record["id"].clone()
        })
        .collect();
    assert_eq!(
        ids,
        vec![json!(1), json!(2)],
        "expected no success or failure reply for the disconnected approved push; {}",
        mcp_run.describe()
    );
    assert!(
        !mcp_run
            .stdout
            .bytes()
            .chain(mcp_run.stderr.bytes())
            .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t')),
        "expected no private control bytes in MCP output or standard error: {}",
        mcp_run.describe()
    );
    assert!(
        owned.iter().all(|(_, handle)| !handle.running()),
        "expected every owned process to have exited when MCP exited; {}",
        cleanup.state_summary()
    );
}

fn assert_remote_unchanged(
    vm: &Vm,
    machine: &Machine,
    baseline: &Baseline,
    base_path: &str,
    pending_commit: &str,
) {
    let history_after = run_tool(machine, &["pushes", APP, "--json"], base_path).ok_json();
    assert_eq!(
        history_after, baseline.history,
        "expected the cancelled push to leave the Application's push history unchanged"
    );
    let versions_after = run_tool(machine, &["versions", APP, "--json"], base_path).ok_json();
    assert_eq!(
        versions_after, baseline.versions,
        "expected the cancelled push to leave the serving Version data unchanged"
    );
    assert_eq!(deploy::versions_of(vm, APP), (1, json!(1)));
    let owner = vm.api_as(&dana().in_groups(&[deploy::BUILDERS]));
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json()["pushes"],
        baseline.history["pushes"],
        "expected the installation's push history unchanged after cancellation"
    );
    assert_eq!(
        owner.application(APP)["serving_version"],
        json!(1),
        "expected Serving Version 1 unchanged after cancellation"
    );

    let after_clone = machine.root().join("mcp-push-after-cancellation-clone");
    let cloned_after = run_tool(
        machine,
        &[
            "clone",
            APP,
            after_clone
                .to_str()
                .expect("after-cancellation clone path is UTF-8"),
            "--json",
        ],
        base_path,
    );
    let cloned_after_body = cloned_after.ok_json();
    assert_eq!(cloned_after_body["application"], json!(APP));
    assert_eq!(
        cloned_after_body["git_commit"],
        json!(baseline.commit),
        "expected the remote Git tip to remain the baseline commit, got {cloned_after_body}"
    );
    assert_eq!(
        deploy::head(&after_clone),
        baseline.commit,
        "expected a fresh clone from the remote to check out the baseline commit"
    );
    assert_eq!(
        deploy::git_ok(&after_clone, &["rev-list", "--count", "HEAD"]).trim(),
        "1",
        "expected the remote history to contain only the baseline commit"
    );
    assert_ne!(baseline.commit.as_str(), pending_commit);
}

fn run_tool(machine: &Machine, args: &[&str], path: &str) -> Run {
    machine.run_into_files(args, &[("PATH", path)], deploy::DEPLOY_TIMEOUT)
}

fn incompressible_bytes(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size);
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    while out.len() < size {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(size);
    out
}
