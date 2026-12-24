//! Identification and verification of the bounded process chain of an
//! approved MCP push blocked while local Git verifies its pack: MCP ->
//! supervisor -> CLI, with the CLI's guard leading the group that holds Git
//! and Git's bounded descendant.

use std::fs;

use rustix::fs::{Mode, OFlags};
use rustix::io::ioctl_fionread;
use rustix::pipe::fcntl_getpipe_size;

use super::process::{ProcSnapshot, ProcessHandle, cmdline_args, descendants_of};

struct Candidate {
    snapshot: ProcSnapshot,
    args: Vec<String>,
}

impl Candidate {
    fn has(&self, argument: &str) -> bool {
        self.args.iter().any(|arg| arg == argument)
    }
}

pub(super) struct PushChain {
    pub(super) supervisor: ProcSnapshot,
    pub(super) cli: ProcSnapshot,
    pub(super) guard: ProcSnapshot,
    pub(super) git: ProcSnapshot,
    pub(super) descendant: ProcSnapshot,
}

fn unique<'a>(label: &str, found: Vec<&'a Candidate>) -> Result<&'a Candidate, String> {
    if found.len() == 1 {
        return found
            .into_iter()
            .next()
            .ok_or_else(|| format!("expected one {label}"));
    }
    Err(format!("expected one {label}, found {}", found.len()))
}

fn require_parent(
    child_label: &str,
    child: &ProcSnapshot,
    parent_label: &str,
    parent: &ProcSnapshot,
    summary: &str,
) -> Result<(), String> {
    if child.parent != parent.pid {
        return Err(format!(
            "{child_label} {} has parent {}, expected {parent_label} {}; {summary}",
            child.pid, child.parent, parent.pid
        ));
    }
    Ok(())
}

/// Finds the live push chain rooted at `mcp_pid` and validates every
/// relationship and guard-group member once.
pub(super) fn locate(
    mcp_pid: u32,
    application: &str,
    project_dir: &str,
) -> Result<PushChain, String> {
    let mcp = ProcSnapshot::read(mcp_pid, "MCP")?;
    let mcp_exe = mcp.exe.as_path();
    let shell = fs::canonicalize("/bin/sh")
        .map_err(|error| format!("cannot canonicalize /bin/sh: {error}"))?;
    let sleep = fs::canonicalize("/bin/sleep")
        .map_err(|error| format!("cannot canonicalize /bin/sleep: {error}"))?;

    let mut candidates = Vec::new();
    for pid in descendants_of(mcp_pid)? {
        let snapshot = ProcSnapshot::read(pid, "MCP descendant")?;
        let args = cmdline_args(pid)?;
        candidates.push(Candidate { snapshot, args });
    }

    // Selection uses only executable and argument roles; all parent/group
    // relationships are validated once below.
    let supervisor = unique(
        "supervisor process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.exe.as_path() == mcp_exe
                    && candidate.has("--vibe-process-supervisor")
            })
            .collect(),
    )?
    .snapshot
    .clone();

    let cli = unique(
        "CLI push process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.exe.as_path() == mcp_exe
                    && candidate.has("push")
                    && candidate.has(application)
                    && candidate.has("--project")
                    && candidate.has(project_dir)
                    && !candidate.has("--vibe-process-supervisor")
                    && !candidate.has("--vibe-process-guard")
            })
            .collect(),
    )?
    .snapshot
    .clone();

    let guard = unique(
        "guard process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.exe.as_path() == mcp_exe && candidate.has("--vibe-process-guard")
            })
            .collect(),
    )?
    .snapshot
    .clone();

    let git = unique(
        "Git index-pack process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.exe.as_path() == shell.as_path()
                    && candidate.has("index-pack")
                    && candidate.has("--stdin")
            })
            .collect(),
    )?
    .snapshot
    .clone();

    let descendant = unique(
        "Git descendant process",
        candidates
            .iter()
            .filter(|candidate| {
                candidate.snapshot.exe.as_path() == sleep.as_path() && candidate.has("60")
            })
            .collect(),
    )?
    .snapshot
    .clone();

    let summary = format!(
        "MCP pid {}, supervisor pid {}, CLI pid {}, guard pid {}, Git pid {}, descendant pid {}",
        mcp.pid, supervisor.pid, cli.pid, guard.pid, git.pid, descendant.pid
    );
    require_parent("supervisor", &supervisor, "MCP", &mcp, &summary)?;
    require_parent("CLI", &cli, "supervisor", &supervisor, &summary)?;
    require_parent("guard", &guard, "CLI", &cli, &summary)?;
    require_parent("Git", &git, "CLI", &cli, &summary)?;
    require_parent("Git descendant", &descendant, "Git", &git, &summary)?;
    if guard.group != guard.pid {
        return Err(format!(
            "guard {} is in group {}, expected its own leader group; {summary}",
            guard.pid, guard.group
        ));
    }
    if git.group != guard.group || descendant.group != guard.group {
        return Err(format!(
            "expected Git {} and descendant {} in guard {}'s group {}, got groups {} and {}; {summary}",
            git.pid, descendant.pid, guard.pid, guard.group, git.group, descendant.group
        ));
    }
    if guard.group == cli.group || guard.group == mcp.group {
        return Err(format!(
            "guard {} group {} must differ from CLI group {} and MCP group {}; {summary}",
            guard.pid, guard.group, cli.group, mcp.group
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

/// Inspects the live Git process's stdin pipe without blocking on open, and
/// returns `(bytes available, pipe capacity)`.
pub(super) fn git_stdin_pipe(git: &ProcessHandle) -> Result<(u64, u64), String> {
    let pid = git.id.pid;
    if !git.running() {
        return Err(format!("Git process {pid} is not running"));
    }
    let path = format!("/proc/{pid}/fd/0");
    let target = fs::read_link(&path)
        .map_err(|error| format!("cannot read Git stdin link {path}: {error}"))?;
    let target_text = target.to_string_lossy();
    if !target_text.starts_with("pipe:[") {
        return Err(format!(
            "expected Git stdin {path} to be a pipe, got {}",
            target.display()
        ));
    }
    let fd = rustix::fs::open(
        path.as_str(),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| format!("cannot open Git stdin pipe {path}: {error}"))?;
    let file = fs::File::from(fd);
    if !git.running() {
        return Err(format!("Git process {pid} exited while inspecting stdin"));
    }
    let available = ioctl_fionread(&file)
        .map_err(|error| format!("FIONREAD on Git stdin pipe {path} failed: {error}"))?;
    let capacity = fcntl_getpipe_size(&file)
        .map_err(|error| format!("F_GETPIPE_SZ on Git stdin pipe {path} failed: {error}"))?;
    let capacity = u64::try_from(capacity)
        .map_err(|_| format!("Git stdin pipe capacity {capacity} does not fit in u64"))?;
    if !git.running() {
        return Err(format!(
            "Git process {pid} exited after inspecting its stdin pipe"
        ));
    }
    Ok((available, capacity))
}
