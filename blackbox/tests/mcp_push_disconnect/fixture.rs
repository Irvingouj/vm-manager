//! Fixture and assertions for an MCP `vibe_push` cancelled while local Git
//! verifies a pending pack before upload (CONTRACT.md, "The agent interface
//! (MCP)").

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::time::Duration;

use blackbox::deploy::{self, Deployed};
use blackbox::mcp::{Client, LATEST};
use blackbox::people::dana;
use blackbox::tool::{Machine, Run, set_mode};
use blackbox::vm::vm;
use blackbox::wait;
use rustix::io::ioctl_fionread;
use rustix::pipe::fcntl_getpipe_size;
use rustix::process::{Signal, pidfd_send_signal};
use serde_json::{Value, json};

use super::process::{
    ProcSnapshot, ProcessHandle, ProcessId, cmdline_args, descendants_of, open_verified_process,
};
use super::readiness;

const APP: &str = "mcp-pending-push";
const PENDING_FILE: &str = "pending-incompressible.bin";
const PENDING_BYTES: usize = 512 * 1024;
const POLL: Duration = Duration::from_millis(25);
const CHAIN_WAIT: Duration = Duration::from_secs(60);
const PIPE_FULL_WAIT: Duration = Duration::from_secs(20);
const MCP_EXIT_WAIT: Duration = Duration::from_secs(25);
const CLEANUP_WAIT: Duration = Duration::from_secs(5);

pub fn run() {
    let vm = vm();
    let machine = deploy::signed_in(&vm);
    let project = deploy::deploy_project("mcp-push-disconnect", APP);
    let base_path = deploy::tool_path(&machine);

    // Baseline: a real deploy creates the existing Application and Version 1
    // at the initial commit before any pending push exists.
    let baseline_commit = deploy::head(&project.dir);
    let target = deploy::source_target(&machine, &project.dir, None, &[]);
    let baseline_run = deploy::deploy(&machine, &project.dir, &deploy::source_flags(&target));
    let baseline = Deployed::of(&baseline_run);
    assert_eq!(baseline.application, APP);
    assert!(
        baseline.created,
        "expected the baseline deploy to create {APP}, got {}",
        baseline_run.describe()
    );
    assert_eq!(baseline.version, 1);
    assert_eq!(baseline.git_commit, baseline_commit);

    // Capture the actual remote Git tip with the real clone command, not
    // local HEAD alone.
    let baseline_clone = machine.root().join("mcp-push-baseline-clone");
    let cloned = run_tool(
        &machine,
        &[
            "clone",
            APP,
            baseline_clone
                .to_str()
                .expect("baseline clone path is UTF-8"),
            "--json",
        ],
        &base_path,
    );
    let cloned_body = cloned.ok_json();
    assert_eq!(cloned_body["application"], json!(APP));
    assert_eq!(cloned_body["git_commit"], json!(baseline_commit));
    assert_eq!(deploy::head(&baseline_clone), baseline_commit);

    let history_before = run_tool(&machine, &["pushes", APP, "--json"], &base_path).ok_json();
    let rows_before = history_before["pushes"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `pushes` an array, got {history_before}"));
    assert_eq!(
        rows_before.len(),
        1,
        "expected one baseline push record, got {history_before}"
    );
    assert_eq!(
        rows_before[0]["git_commit"],
        json!(baseline_commit),
        "{history_before}"
    );

    let versions_before = run_tool(&machine, &["versions", APP, "--json"], &base_path).ok_json();
    assert_eq!(versions_before["serving_version"], json!(1));
    assert_eq!(versions_before["latest_version"], json!(1));
    let listed_before = versions_before["versions"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `versions` an array, got {versions_before}"));
    assert_eq!(listed_before.len(), 1, "{versions_before}");
    assert_eq!(listed_before[0]["git_commit"], json!(baseline_commit));
    assert_eq!(listed_before[0]["serving"], json!(true));

    // The pending commit is never deployed. It is large and incompressible so
    // its pack is larger than Git's input pipe.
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

    // A PATH-local Git wrapper intercepts only `index-pack --stdin`; every
    // other Git invocation execs the real Git binary explicitly.
    let fake_bin = install_fake_git(&machine);
    let mcp_path = format!("{}:{base_path}", fake_bin.display());

    let mut client = Client::start(&machine, &[("PATH", &mcp_path)]);
    client.initialize(LATEST);
    client.secret = Some(machine.kept_credential(&vm));

    let mut cleanup = PushCleanupGuard::new();
    let mcp_snapshot = ProcSnapshot::read(client.pid(), "MCP")
        .unwrap_or_else(|error| panic!("cannot read the MCP session's process snapshot: {error}"));
    assert_eq!(
        mcp_snapshot.parent,
        std::process::id(),
        "expected MCP {} to be a direct child of the test process {}",
        mcp_snapshot.pid,
        std::process::id()
    );
    let mcp_handle = open_verified_process(&mcp_snapshot, "MCP").unwrap_or_else(|error| {
        panic!("cannot open a verified pidfd for the MCP session: {error}")
    });
    let mcp_index = cleanup.keep("MCP", mcp_handle);

    let dir = project
        .dir
        .to_str()
        .unwrap_or_else(|| panic!("project path is not UTF-8: {:?}", project.dir));

    // The unapproved push is refused by source-upload consent and returns the
    // current confirmation for this existing Application.
    let refused = client.refused("vibe_push", &[APP, "--project", dir]);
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
    let mut approved_args = vec![APP, "--project", dir];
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

    let (_chain, handles) = wait::within(CHAIN_WAIT, POLL, || {
        let chain = locate_push_chain(client.pid(), dir)?;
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
            "expected the approved MCP push to run a verified supervisor -> CLI -> guard -> Git -> descendant chain under MCP {} within {CHAIN_WAIT:?}: {error}; mcp_running={}; stdout_so_far={:?}",
            client.pid(),
            cleanup.handle(mcp_index).running(),
            client.stdout_so_far()
        )
    });
    let [supervisor, cli, guard, git, descendant] = handles;
    let chain_indices = [
        cleanup.keep("supervisor", supervisor),
        cleanup.keep("CLI", cli),
        cleanup.keep("guard", guard),
        cleanup.keep("Git", git),
        cleanup.keep("Git descendant", descendant),
    ];
    let git_index = chain_indices[3];

    let (available, capacity) = wait::within(PIPE_FULL_WAIT, POLL, || {
        for index in chain_indices {
            if !cleanup.handle(index).running() {
                return Err(format!(
                    "{} {} exited before the Git input pipe became full",
                    cleanup.label(index),
                    cleanup.handle(index).id.pid
                ));
            }
        }
        let (available, capacity) = inspect_git_stdin(cleanup.handle(git_index))?;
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
    for index in chain_indices {
        assert!(
            cleanup.handle(index).running(),
            "expected {} {} alive with the full Git stdin pipe; {}",
            cleanup.label(index),
            cleanup.handle(index).id.pid,
            cleanup.state_summary()
        );
    }

    // Close MCP input while Git is still not consuming. On the first exit-ready
    // observation of MCP's pidfd, every owned process pidfd must already be
    // exit-ready.
    let running = client.close_input();
    let mcp = cleanup.handle(mcp_index);
    let owned = cleanup.owned_except_mcp();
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

    // Against the real installation, nothing of the cancelled push may appear:
    // remote tip, push history and serving Version stay at the baseline.
    let history_after = run_tool(&machine, &["pushes", APP, "--json"], &base_path).ok_json();
    assert_eq!(
        history_after, history_before,
        "expected the cancelled push to leave the Application's push history unchanged"
    );
    let versions_after = run_tool(&machine, &["versions", APP, "--json"], &base_path).ok_json();
    assert_eq!(
        versions_after, versions_before,
        "expected the cancelled push to leave the serving Version data unchanged"
    );
    assert_eq!(deploy::versions_of(&vm, APP), (1, json!(1)));
    let owner = vm.api_as(&dana().in_groups(&[deploy::BUILDERS]));
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json()["pushes"],
        history_before["pushes"],
        "expected the installation's push history unchanged after cancellation"
    );
    assert_eq!(
        owner.application(APP)["serving_version"],
        json!(1),
        "expected Serving Version 1 unchanged after cancellation"
    );

    let after_clone = machine.root().join("mcp-push-after-cancellation-clone");
    let cloned_after = run_tool(
        &machine,
        &[
            "clone",
            APP,
            after_clone
                .to_str()
                .expect("after-cancellation clone path is UTF-8"),
            "--json",
        ],
        &base_path,
    );
    let cloned_after_body = cloned_after.ok_json();
    assert_eq!(cloned_after_body["application"], json!(APP));
    assert_eq!(
        cloned_after_body["git_commit"],
        json!(baseline_commit),
        "expected the remote Git tip to remain the baseline commit, got {cloned_after_body}"
    );
    assert_eq!(
        deploy::head(&after_clone),
        baseline_commit,
        "expected a fresh clone from the remote to check out the baseline commit"
    );
    assert_eq!(
        deploy::git_ok(&after_clone, &["rev-list", "--count", "HEAD"]).trim(),
        "1",
        "expected the remote history to contain only the baseline commit"
    );
    assert_ne!(baseline_commit, pending_commit);
}

struct PushCleanupGuard {
    handles: Vec<(&'static str, ProcessHandle)>,
    mcp: Option<ProcessId>,
}

impl PushCleanupGuard {
    fn new() -> Self {
        Self {
            handles: Vec::new(),
            mcp: None,
        }
    }

    fn keep(&mut self, label: &'static str, handle: ProcessHandle) -> usize {
        if label == "MCP" {
            self.mcp = Some(handle.id);
        }
        let index = self.handles.len();
        self.handles.push((label, handle));
        index
    }

    fn handle(&self, index: usize) -> &ProcessHandle {
        &self
            .handles
            .get(index)
            .expect("a verified process handle")
            .1
    }

    fn label(&self, index: usize) -> &'static str {
        self.handles
            .get(index)
            .expect("a verified process handle")
            .0
    }

    fn owned_except_mcp(&self) -> Vec<(&'static str, &ProcessHandle)> {
        self.handles
            .iter()
            .filter(|(label, _)| *label != "MCP")
            .map(|(label, handle)| (*label, handle))
            .collect()
    }

    fn state_summary(&self) -> String {
        self.handles
            .iter()
            .map(|(label, handle)| {
                format!(
                    "{label} pid {} (started {}, {})",
                    handle.id.pid,
                    handle.id.started,
                    if handle.running() { "running" } else { "gone" }
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

impl Drop for PushCleanupGuard {
    fn drop(&mut self) {
        // Best-effort sweep of any still-live descendants of the verified MCP
        // root, through freshly verified pidfds, so a red test cannot leave a
        // wrapper or its bounded sleep behind before the handles kill below.
        if let Some(mcp) = self.mcp
            && mcp.running()
            && let Ok(pids) = descendants_of(mcp.pid)
        {
            for pid in pids {
                if let Ok(snapshot) = ProcSnapshot::read(pid, "cleanup descendant")
                    && let Ok(handle) = open_verified_process(&snapshot, "cleanup descendant")
                {
                    let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
                }
            }
        }
        for (_, handle) in &self.handles {
            let _sent = pidfd_send_signal(&handle.pidfd, Signal::KILL);
        }
        let _gone = wait::within(CLEANUP_WAIT, POLL, || {
            self.handles
                .iter()
                .all(|(_, handle)| !handle.running())
                .then_some(())
                .ok_or(())
        });
    }
}

struct Candidate {
    snapshot: ProcSnapshot,
    args: Vec<String>,
}

struct PushChain {
    supervisor: ProcSnapshot,
    cli: ProcSnapshot,
    guard: ProcSnapshot,
    git: ProcSnapshot,
    descendant: ProcSnapshot,
}

fn candidate_list(candidates: &[Candidate]) -> String {
    candidates
        .iter()
        .map(|candidate| format!("{} args {:?}", candidate.snapshot.summary(), candidate.args))
        .collect::<Vec<_>>()
        .join("; ")
}

fn unique_candidate<'a>(
    label: &str,
    matches: Vec<&'a Candidate>,
    candidates: &[Candidate],
) -> Result<&'a Candidate, String> {
    if matches.len() == 1 {
        return matches
            .into_iter()
            .next()
            .ok_or_else(|| format!("expected exactly one {label}, got none"));
    }
    Err(format!(
        "expected exactly one {label}, found {}; descendants: [{}]",
        matches.len(),
        candidate_list(candidates)
    ))
}

fn locate_push_chain(mcp_pid: u32, project_dir: &str) -> Result<PushChain, String> {
    let mcp = ProcSnapshot::read(mcp_pid, "MCP")?;
    let mcp_exe = mcp.exe.as_path();
    let shell = fs::canonicalize("/bin/sh")
        .map_err(|error| format!("cannot canonicalize /bin/sh: {error}"))?;
    let sleep = fs::canonicalize("/bin/sleep")
        .map_err(|error| format!("cannot canonicalize /bin/sleep: {error}"))?;

    let mut candidates = Vec::new();
    let pids = descendants_of(mcp_pid)?;
    if pids.is_empty() {
        let mut raw = Vec::new();
        if let Ok(entries) = fs::read_dir(format!("/proc/{mcp_pid}/task")) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let children = entry.path().join("children");
                let text = fs::read_to_string(&children).unwrap_or_else(|error| error.to_string());
                raw.push(format!("{name:?}: {}", text.trim()));
            }
        }
        return Err(format!(
            "descendants_of returned no pids for MCP {mcp_pid}; raw task children: {raw:?}"
        ));
    }
    for pid in pids {
        if pid == mcp_pid {
            continue;
        }
        let snapshot = ProcSnapshot::read(pid, "MCP descendant")?;
        let args = cmdline_args(pid)?;
        candidates.push(Candidate { snapshot, args });
    }

    let supervisor = unique_candidate(
        "supervisor process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.parent == mcp_pid
                    && candidate.snapshot.exe.as_path() == mcp_exe
                    && candidate
                        .args
                        .iter()
                        .any(|arg| arg == "--vibe-process-supervisor")
            })
            .collect(),
        &candidates,
    )?
    .snapshot
    .clone();

    let cli = unique_candidate(
        "CLI push process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.parent == supervisor.pid
                    && candidate.snapshot.exe.as_path() == mcp_exe
                    && candidate.args.iter().any(|arg| arg == "push")
                    && candidate.args.iter().any(|arg| arg == APP)
                    && candidate.args.iter().any(|arg| arg == "--project")
                    && candidate.args.iter().any(|arg| arg == project_dir)
            })
            .collect(),
        &candidates,
    )?
    .snapshot
    .clone();

    let guard = unique_candidate(
        "guard process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.exe.as_path() == mcp_exe
                    && candidate
                        .args
                        .iter()
                        .any(|arg| arg == "--vibe-process-guard")
            })
            .collect(),
        &candidates,
    )?
    .snapshot
    .clone();

    let git = unique_candidate(
        "Git index-pack process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.exe.as_path() == shell.as_path()
                    && candidate.args.iter().any(|arg| arg == "index-pack")
                    && candidate.args.iter().any(|arg| arg == "--stdin")
            })
            .collect(),
        &candidates,
    )?
    .snapshot
    .clone();

    let descendant = unique_candidate(
        "Git descendant process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.parent == git.pid
                    && candidate.snapshot.exe.as_path() == sleep.as_path()
                    && candidate.args.iter().any(|arg| arg == "60")
            })
            .collect(),
        &candidates,
    )?
    .snapshot
    .clone();

    let summary = || {
        format!(
            "MCP {}, supervisor {}, CLI {}, guard {}, Git {}, descendant {}; descendants: [{}]",
            mcp.summary(),
            supervisor.summary(),
            cli.summary(),
            guard.summary(),
            git.summary(),
            descendant.summary(),
            candidate_list(&candidates)
        )
    };

    if supervisor.parent != mcp_pid {
        return Err(format!(
            "supervisor {} parent is {}, expected MCP {mcp_pid}; {}",
            supervisor.pid,
            supervisor.parent,
            summary()
        ));
    }
    if cli.parent != supervisor.pid {
        return Err(format!(
            "CLI {} parent is {}, expected supervisor {}; {}",
            cli.pid,
            cli.parent,
            supervisor.pid,
            summary()
        ));
    }
    if guard.parent != cli.pid {
        return Err(format!(
            "guard {} parent is {}, expected CLI {}; {}",
            guard.pid,
            guard.parent,
            cli.pid,
            summary()
        ));
    }
    if git.parent != cli.pid {
        return Err(format!(
            "Git {} parent is {}, expected CLI {} with guard {} leading its group; {}",
            git.pid,
            git.parent,
            cli.pid,
            guard.pid,
            summary()
        ));
    }
    if descendant.parent != git.pid {
        return Err(format!(
            "Git descendant {} parent is {}, expected Git {}; {}",
            descendant.pid,
            descendant.parent,
            git.pid,
            summary()
        ));
    }
    if guard.group != guard.pid {
        return Err(format!(
            "guard {} is in group {}, expected its own leader group; {}",
            guard.pid,
            guard.group,
            summary()
        ));
    }
    if git.group != guard.group || descendant.group != guard.group {
        return Err(format!(
            "expected Git {} and descendant {} in guard {}'s group {}, got groups {} and {}; {}",
            git.pid,
            descendant.pid,
            guard.pid,
            guard.group,
            git.group,
            descendant.group,
            summary()
        ));
    }
    if guard.group == cli.group || guard.group == mcp.group {
        return Err(format!(
            "guard {} group {} must differ from CLI group {} and MCP group {}; {}",
            guard.pid,
            guard.group,
            cli.group,
            mcp.group,
            summary()
        ));
    }

    Ok(PushChain {
        supervisor,
        cli,
        guard,
        git,
        descendant,
    })
}

fn inspect_git_stdin(git: &ProcessHandle) -> Result<(u64, u64), String> {
    if !git.running() {
        return Err(format!("Git process {} is not running", git.id.pid));
    }
    let path = format!("/proc/{}/fd/0", git.id.pid);
    let target = fs::read_link(&path)
        .map_err(|error| format!("cannot read Git stdin link {path}: {error}"))?;
    let target_text = target.to_string_lossy();
    if !target_text.starts_with("pipe:[") {
        return Err(format!(
            "expected Git stdin {path} to be a pipe, got {}",
            target.display()
        ));
    }
    let file = fs::File::open(&path)
        .map_err(|error| format!("cannot open Git stdin pipe {path}: {error}"))?;
    if !git.running() {
        return Err(format!(
            "Git process {} exited while inspecting stdin",
            git.id.pid
        ));
    }
    let available = ioctl_fionread(&file)
        .map_err(|error| format!("FIONREAD on Git stdin pipe {path} failed: {error}"))?;
    let capacity = fcntl_getpipe_size(&file)
        .map_err(|error| format!("F_GETPIPE_SZ on Git stdin pipe {path} failed: {error}"))?;
    let capacity = u64::try_from(capacity)
        .map_err(|_| format!("Git stdin pipe capacity {capacity} does not fit in u64"))?;
    if !git.running() {
        return Err(format!(
            "Git process {} exited after inspecting its stdin pipe",
            git.id.pid
        ));
    }
    Ok((available, capacity))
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
