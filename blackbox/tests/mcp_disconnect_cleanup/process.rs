//! Process identity, verified pidfds, and bounded discovery from test-owned
//! roots on Linux.
//!
//! Descendants are discovered only by walking `/proc/<pid>/task/<tid>/children`
//! from roots that belong to this test: the MCP session, its private Postgres
//! postmaster, or the test-owned guard/wrapper. No host-wide `/proc` list is
//! read. Every traversal limit below is explicit; reaching one returns an
//! error rather than silently truncating the tree.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, pidfd_open};

/// Most threads read from one process's `/proc/<pid>/task` directory.
const MAX_THREADS_PER_PROCESS: usize = 1024;
/// Most bytes read from one `/proc/<pid>/task/<tid>/children` file.
const MAX_CHILDREN_FILE_BYTES: usize = 64 * 1024;
/// Most process nodes visited, the root included, in one rooted traversal.
const MAX_DISCOVERY_NODES: usize = 4096;
/// Most child entries read from children files in one rooted traversal.
const MAX_DISCOVERY_EDGES: usize = 8192;
/// Greatest distance in edges from a traversal root to a visited process.
const MAX_DISCOVERY_DEPTH: usize = 32;
/// Most bytes read from one `/proc/<pid>/cmdline` of an own candidate.
const MAX_CMDLINE_BYTES: usize = 64 * 1024;
/// Most arguments accepted in one `/proc/<pid>/cmdline` of an own candidate.
const MAX_CMDLINE_ARGS: usize = 512;
/// Most bytes read from one `/proc/<pid>/stat`.
const MAX_PROC_STAT_BYTES: usize = 4096;

fn is_vanished(error: &std::io::Error) -> bool {
    error.raw_os_error().is_some_and(|raw| {
        let errno = Errno::from_raw_os_error(raw);
        errno == Errno::NOENT || errno == Errno::SRCH
    })
}

enum CappedRead {
    Complete(Vec<u8>),
    Vanished(std::io::Error),
}

fn read_capped(
    mut file: fs::File,
    limit: usize,
    path: &Path,
    what: &str,
) -> Result<CappedRead, String> {
    let limit_plus_one = limit
        .checked_add(1)
        .ok_or_else(|| format!("{what} {} byte limit {limit} overflows", path.display()))?;
    let cap = u64::try_from(limit_plus_one).map_err(|_| {
        format!(
            "{what} {} byte limit {limit} does not fit in an I/O read bound",
            path.display()
        )
    })?;
    let mut limited = file.by_ref().take(cap);
    let mut bytes = Vec::new();
    match limited.read_to_end(&mut bytes) {
        Ok(_) => {}
        Err(error) if is_vanished(&error) => return Ok(CappedRead::Vanished(error)),
        Err(error) => return Err(format!("cannot read {what} {}: {error}", path.display())),
    }
    if bytes.len() > limit {
        return Err(format!(
            "{what} {} exceeds the {limit}-byte limit",
            path.display()
        ));
    }
    Ok(CappedRead::Complete(bytes))
}

fn read_bounded(path: &Path, limit: usize, what: &str) -> Result<Option<Vec<u8>>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if is_vanished(&error) => return Ok(None),
        Err(error) => return Err(format!("cannot open {what} {}: {error}", path.display())),
    };
    match read_capped(file, limit, path, what)? {
        CappedRead::Complete(bytes) => Ok(Some(bytes)),
        CappedRead::Vanished(_) => Ok(None),
    }
}

fn require_procfs_mounted() -> Result<(), String> {
    let path = Path::new("/proc/self/task");
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(format!(
            "{} is not a directory; reading Linux process children from /proc/<pid>/task/<tid>/children requires procfs mounted at /proc and a kernel built with CONFIG_PROC_CHILDREN",
            path.display()
        )),
        Err(error) if is_vanished(&error) => Err(
            "reading Linux process children from /proc/<pid>/task/<tid>/children requires procfs mounted at /proc and a kernel built with CONFIG_PROC_CHILDREN, but /proc/self/task is absent"
                .to_owned(),
        ),
        Err(error) => Err(format!(
            "cannot inspect {} while checking the procfs children interface: {error}",
            path.display()
        )),
    }
}

fn task_still_exists(task_dir: &Path) -> Result<bool, String> {
    match fs::metadata(task_dir) {
        Ok(_) => Ok(true),
        Err(error) if is_vanished(&error) => Ok(false),
        Err(error) => Err(format!(
            "cannot inspect task directory {}: {error}",
            task_dir.display()
        )),
    }
}

fn read_children_file(path: &Path, task_dir: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if is_vanished(&error) => {
            if task_still_exists(task_dir)? {
                return Err(format!(
                    "cannot open {}: {error}; the task still exists, but reading Linux process children requires procfs mounted at /proc with CONFIG_PROC_CHILDREN enabled",
                    path.display()
                ));
            }
            return Ok(None);
        }
        Err(error) => return Err(format!("cannot open {}: {error}", path.display())),
    };
    match read_capped(file, MAX_CHILDREN_FILE_BYTES, path, "process children file")? {
        CappedRead::Complete(bytes) => Ok(Some(bytes)),
        CappedRead::Vanished(error) => {
            if task_still_exists(task_dir)? {
                return Err(format!(
                    "cannot read {}: {error} although the task still exists",
                    path.display()
                ));
            }
            Ok(None)
        }
    }
}

fn thread_ids(pid: u32) -> Result<Option<Vec<u32>>, String> {
    let task_dir = format!("/proc/{pid}/task");
    let entries = match fs::read_dir(&task_dir) {
        Ok(entries) => entries,
        Err(error) if is_vanished(&error) => return Ok(None),
        Err(error) => return Err(format!("cannot read {task_dir}: {error}")),
    };
    let mut tids = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if is_vanished(&error) => continue,
            Err(error) => return Err(format!("cannot read an entry of {task_dir}: {error}")),
        };
        if tids.len() >= MAX_THREADS_PER_PROCESS {
            return Err(format!(
                "process {pid} has more than {MAX_THREADS_PER_PROCESS} threads under {task_dir}"
            ));
        }
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            return Err(format!(
                "{task_dir} holds a thread entry that is not UTF-8: {name:?}"
            ));
        };
        let tid = text.parse::<u32>().map_err(|error| {
            format!("{task_dir} holds a non-numeric thread entry {text:?}: {error}")
        })?;
        tids.push(tid);
    }
    tids.sort_unstable();
    tids.dedup();
    Ok(Some(tids))
}

/// Reads every thread's children file for `pid`, counting every parsed child
/// entry against `edges`. Returns `None` when the process or all its tasks
/// vanished during the read; a vanished task is absent while its siblings are
/// still read.
fn process_children(pid: u32, edges: &mut usize) -> Result<Option<Vec<u32>>, String> {
    let Some(tids) = thread_ids(pid)? else {
        return Ok(None);
    };
    let mut children = BTreeSet::new();
    for tid in tids {
        let task_dir = PathBuf::from(format!("/proc/{pid}/task/{tid}"));
        let path = task_dir.join("children");
        let Some(bytes) = read_children_file(&path, &task_dir)? else {
            continue;
        };
        let text = std::str::from_utf8(&bytes)
            .map_err(|error| format!("cannot read {} as UTF-8: {error}", path.display()))?;
        for token in text.split_whitespace() {
            *edges = edges.checked_add(1).ok_or_else(|| {
                format!(
                    "process tree edge count overflowed while reading {}",
                    path.display()
                )
            })?;
            if *edges > MAX_DISCOVERY_EDGES {
                return Err(format!(
                    "process tree traversal exceeds the {MAX_DISCOVERY_EDGES}-edge limit while reading {}",
                    path.display()
                ));
            }
            let child = token.parse::<u32>().map_err(|error| {
                format!(
                    "{} holds invalid child process id {token:?}: {error}",
                    path.display()
                )
            })?;
            children.insert(child);
        }
    }
    Ok(Some(children.into_iter().collect()))
}

/// Descendants of a test-owned root, reached through the children files of
/// every thread of every visited process. The root is included in the node
/// limit but not in the returned list; cycles and repeated children are
/// visited once.
pub(super) fn descendants_of(root_pid: u32) -> Result<Vec<u32>, String> {
    require_procfs_mounted()?;
    let mut visited = BTreeSet::new();
    visited.insert(root_pid);
    let mut found = Vec::new();
    let mut edges = 0usize;
    let mut frontier = vec![(root_pid, 0usize)];
    while let Some((pid, depth)) = frontier.pop() {
        let Some(children) = process_children(pid, &mut edges)? else {
            continue;
        };
        if children.is_empty() {
            continue;
        }
        if depth >= MAX_DISCOVERY_DEPTH {
            return Err(format!(
                "process tree under root {root_pid} exceeds the depth limit {MAX_DISCOVERY_DEPTH} at process {pid} with children {children:?}"
            ));
        }
        for child in children.into_iter().rev() {
            if visited.contains(&child) {
                continue;
            }
            if visited.len() >= MAX_DISCOVERY_NODES {
                return Err(format!(
                    "process tree under root {root_pid} exceeds the {MAX_DISCOVERY_NODES}-node limit at process {child}"
                ));
            }
            visited.insert(child);
            found.push(child);
            frontier.push((child, depth + 1));
        }
    }
    found.sort_unstable();
    Ok(found)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcStat {
    pub(super) state: char,
    pub(super) parent: u32,
    pub(super) group: u32,
    pub(super) session: u32,
    pub(super) started: u64,
}

impl ProcStat {
    fn parse_field<T>(fields: &[&str], index: usize, name: &str, path: &str) -> Result<T, String>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
    {
        let field = fields
            .get(index)
            .copied()
            .ok_or_else(|| format!("{path} is missing its {name} field"))?;
        field
            .parse::<T>()
            .map_err(|error| format!("{path} has an invalid {name} field {field:?}: {error}"))
    }

    fn probe_raw(pid: u32) -> Result<Option<Self>, String> {
        let path_text = format!("/proc/{pid}/stat");
        let path = Path::new(&path_text);
        let Some(bytes) = read_bounded(path, MAX_PROC_STAT_BYTES, "process stat")? else {
            return Ok(None);
        };
        let text = std::str::from_utf8(&bytes)
            .map_err(|error| format!("cannot read {path_text} as UTF-8: {error}"))?;
        let (_, after_name) = text
            .rsplit_once(')')
            .ok_or_else(|| format!("{path_text} holds no closing process name parenthesis"))?;
        let fields: Vec<&str> = after_name.split_whitespace().collect();
        let state = fields
            .first()
            .and_then(|field| field.chars().next())
            .ok_or_else(|| format!("{path_text} holds no state field"))?;
        Ok(Some(Self {
            state,
            parent: Self::parse_field(&fields, 1, "parent", &path_text)?,
            group: Self::parse_field(&fields, 2, "process group", &path_text)?,
            session: Self::parse_field(&fields, 3, "session", &path_text)?,
            started: Self::parse_field(&fields, 19, "start time", &path_text)?,
        }))
    }

    pub(super) fn probe(pid: u32) -> Result<Option<Self>, String> {
        let Some(stat) = Self::probe_raw(pid)? else {
            return Ok(None);
        };
        if matches!(stat.state, 'Z' | 'X' | 'x') {
            return Ok(None);
        }
        Ok(Some(stat))
    }

    pub(super) fn read_raw(pid: u32) -> Option<Self> {
        Self::probe_raw(pid).ok().flatten()
    }

    pub(super) fn read(pid: u32) -> Option<Self> {
        Self::probe(pid).ok().flatten()
    }

    pub(super) fn stopped(self) -> bool {
        matches!(self.state, 'T' | 't')
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcessId {
    pub(super) pid: u32,
    pub(super) started: u64,
}

impl ProcessId {
    pub(super) fn running(self) -> bool {
        ProcStat::read(self.pid).is_some_and(|stat| stat.started == self.started)
    }

    pub(super) fn stopped(self) -> bool {
        ProcStat::read(self.pid).is_some_and(|stat| stat.started == self.started && stat.stopped())
    }
}

#[derive(Clone, Debug)]
pub(super) struct ProcSnapshot {
    pub(super) pid: u32,
    pub(super) parent: u32,
    pub(super) group: u32,
    pub(super) session: u32,
    pub(super) started: u64,
    pub(super) exe: PathBuf,
}

impl ProcSnapshot {
    fn probe(pid: u32, label: &str) -> Result<Option<Self>, String> {
        let Some(stat) = ProcStat::probe(pid)
            .map_err(|error| format!("cannot inspect {label} process {pid}: {error}"))?
        else {
            return Ok(None);
        };
        let exe_path = format!("/proc/{pid}/exe");
        let exe = match fs::read_link(&exe_path) {
            Ok(exe) => exe,
            Err(error) if is_vanished(&error) => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "cannot read the executable of {label} process {pid}: {error}"
                ));
            }
        };
        Ok(Some(Self {
            pid,
            parent: stat.parent,
            group: stat.group,
            session: stat.session,
            started: stat.started,
            exe,
        }))
    }

    pub(super) fn read(pid: u32, label: &str) -> Result<Self, String> {
        Self::probe(pid, label)?.ok_or_else(|| format!("{label} process {pid} is not running"))
    }

    pub(super) fn unchanged(&self, now: &Self, label: &str) -> Result<(), String> {
        if self.pid != now.pid
            || self.parent != now.parent
            || self.group != now.group
            || self.session != now.session
            || self.started != now.started
            || self.exe.as_path() != now.exe.as_path()
        {
            return Err(format!(
                "{label} process {} changed while its pidfd was being opened",
                self.pid
            ));
        }
        Ok(())
    }

    pub(super) fn summary(&self) -> String {
        format!(
            "pid {} (ppid {}, PGID {}, SID {}, started {}, exe {})",
            self.pid,
            self.parent,
            self.group,
            self.session,
            self.started,
            self.exe.display()
        )
    }
}

#[derive(Debug)]
pub(super) struct ProcessHandle {
    pub(super) id: ProcessId,
    pub(super) pidfd: OwnedFd,
}

impl ProcessHandle {
    pub(super) fn verified(snapshot: &ProcSnapshot, pidfd: OwnedFd) -> Self {
        Self {
            id: ProcessId {
                pid: snapshot.pid,
                started: snapshot.started,
            },
            pidfd,
        }
    }

    pub(super) fn running(&self) -> bool {
        self.id.running()
    }

    pub(super) fn stopped(&self) -> bool {
        self.id.stopped()
    }
}

pub(super) fn read_pid(path: &Path) -> Result<u32, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let line = text.lines().next().map(str::trim).unwrap_or("");
    line.parse::<u32>().map_err(|error| {
        format!(
            "{} does not hold a process id ({line:?}): {error}",
            path.display()
        )
    })
}

pub(super) fn open_pidfd(pid: u32) -> Result<OwnedFd, String> {
    let raw =
        i32::try_from(pid).map_err(|_| format!("process id {pid} does not fit in a pidfd pid"))?;
    let pid = Pid::from_raw(raw).ok_or_else(|| format!("process id {pid} is zero"))?;
    pidfd_open(pid, PidfdFlags::empty())
        .map_err(|error| format!("cannot open a pidfd for process {pid}: {error}"))
}

pub(super) fn open_verified_process(
    snapshot: &ProcSnapshot,
    label: &str,
) -> Result<ProcessHandle, String> {
    let pidfd = open_pidfd(snapshot.pid)?;
    let after = ProcSnapshot::read(snapshot.pid, label)?;
    snapshot.unchanged(&after, label)?;
    Ok(ProcessHandle::verified(&after, pidfd))
}

fn cmdline_args_if_running(pid: u32) -> Result<Option<Vec<String>>, String> {
    let path = PathBuf::from(format!("/proc/{pid}/cmdline"));
    let Some(bytes) = read_bounded(&path, MAX_CMDLINE_BYTES, "process command line")? else {
        return Ok(None);
    };
    let mut args = Vec::new();
    for part in bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
    {
        if args.len() >= MAX_CMDLINE_ARGS {
            return Err(format!(
                "{} holds more than {MAX_CMDLINE_ARGS} arguments (limit {MAX_CMDLINE_ARGS})",
                path.display()
            ));
        }
        args.push(String::from_utf8_lossy(part).into_owned());
    }
    Ok(Some(args))
}

pub(super) fn cmdline_args(pid: u32) -> Result<Vec<String>, String> {
    cmdline_args_if_running(pid)?
        .ok_or_else(|| format!("cannot read /proc/{pid}/cmdline: process is not running"))
}

/// The verified CLI command of one MCP session, and its private per-command
/// supervisor when the new managed Linux chain has one (`MCP -> supervisor ->
/// CLI`). The old direct chain has no supervisor (`MCP -> CLI`).
pub(super) struct FoundCliChain {
    pub(super) cli: ProcSnapshot,
    pub(super) supervisor: Option<ProcSnapshot>,
}

pub(super) fn find_mcp_cli_child(
    mcp_pid: u32,
    mcp_exe: &Path,
    project: &str,
    port: &str,
) -> Result<FoundCliChain, String> {
    require_procfs_mounted()?;
    let mut edges = 0usize;
    let children = process_children(mcp_pid, &mut edges)?.unwrap_or_default();
    if children.len() >= MAX_DISCOVERY_NODES {
        return Err(format!(
            "MCP process {mcp_pid} has more than {MAX_DISCOVERY_NODES} direct children"
        ));
    }
    let test_pid = std::process::id();
    let matches_command = |pid: u32| -> Result<bool, String> {
        let Some(args) = cmdline_args_if_running(pid)? else {
            return Ok(false);
        };
        let has = |needle: &str| args.iter().any(|arg| arg == needle);
        Ok(has("dev") && has("--project") && has(project) && has("--port") && has(port))
    };
    let mut direct_matches = Vec::new();
    let mut supervised_matches = Vec::new();
    for pid in children {
        if pid == mcp_pid || pid == test_pid {
            continue;
        }
        let Some(parent_snapshot) = ProcSnapshot::probe(pid, "MCP child")? else {
            continue;
        };
        if parent_snapshot.parent != mcp_pid || parent_snapshot.exe.as_path() != mcp_exe {
            continue;
        }
        let child_candidates = process_children(pid, &mut edges)?.unwrap_or_default();
        if child_candidates.len() >= MAX_DISCOVERY_NODES {
            return Err(format!(
                "MCP child {pid} has more than {MAX_DISCOVERY_NODES} direct children"
            ));
        }
        let mut child_matches = Vec::new();
        for child_pid in child_candidates {
            if child_pid == pid || child_pid == mcp_pid || child_pid == test_pid {
                continue;
            }
            let Some(child_snapshot) = ProcSnapshot::probe(child_pid, "CLI child")? else {
                continue;
            };
            if child_snapshot.parent != pid || child_snapshot.exe.as_path() != mcp_exe {
                continue;
            }
            if matches_command(child_pid)? {
                child_matches.push(child_snapshot);
            }
        }
        match child_matches.as_slice() {
            [child] => supervised_matches.push((parent_snapshot.clone(), child.clone())),
            [] => {}
            _ => {
                return Err(format!(
                    "expected at most one matching CLI child under MCP child {pid}, found {}: {:?}",
                    child_matches.len(),
                    child_matches
                        .iter()
                        .map(|snapshot| snapshot.pid)
                        .collect::<Vec<_>>()
                ));
            }
        }
        if matches_command(pid)? {
            direct_matches.push(parent_snapshot);
        }
    }
    match (supervised_matches.len(), direct_matches.len()) {
        (1, _) => {
            let (supervisor, cli) = supervised_matches
                .into_iter()
                .next()
                .ok_or_else(|| "expected one supervised CLI child".to_owned())?;
            let other_direct: Vec<u32> = direct_matches
                .into_iter()
                .filter(|snapshot| snapshot.pid != supervisor.pid)
                .map(|snapshot| snapshot.pid)
                .collect();
            if !other_direct.is_empty() {
                return Err(format!(
                    "MCP {mcp_pid} has both a supervised CLI under supervisor {} and direct matching children {other_direct:?}",
                    supervisor.pid
                ));
            }
            Ok(FoundCliChain {
                cli,
                supervisor: Some(supervisor),
            })
        }
        (0, 1) => {
            let cli = direct_matches
                .into_iter()
                .next()
                .ok_or_else(|| "expected one verified CLI child".to_owned())?;
            Ok(FoundCliChain {
                cli,
                supervisor: None,
            })
        }
        (0, 0) => Err(format!(
            "no direct child of MCP {mcp_pid}, nor child of a same-executable direct child, runs the same executable with dev, --project {project:?} and --port {port}"
        )),
        (supervised, direct) => Err(format!(
            "expected one CLI child of MCP {mcp_pid} (direct or under one supervisor), found {supervised} supervised and {direct} direct candidates"
        )),
    }
}

pub(super) fn open_postgres_backends(
    postmaster: &ProcSnapshot,
) -> Result<Vec<(ProcSnapshot, ProcessHandle)>, String> {
    let mut opened = Vec::new();
    for pid in descendants_of(postmaster.pid)? {
        let Some(snapshot) = ProcSnapshot::probe(pid, "Postgres backend")? else {
            continue;
        };
        if snapshot.exe.as_path() != postmaster.exe.as_path() {
            return Err(format!(
                "descendant {pid} of the private Postgres postmaster {} executes {}, expected {}",
                postmaster.pid,
                snapshot.exe.display(),
                postmaster.exe.display()
            ));
        }
        let handle = open_verified_process(&snapshot, "Postgres backend")?;
        opened.push((snapshot, handle));
    }
    if opened.is_empty() {
        return Err(format!(
            "no Postgres backend (a descendant of postmaster {}) was visible",
            postmaster.pid
        ));
    }
    Ok(opened)
}

pub(super) fn open_same_executable_descendants(
    root_pid: u32,
    exe: &Path,
    exclude: &[u32],
) -> Result<Vec<(ProcSnapshot, ProcessHandle)>, String> {
    let mut opened = Vec::new();
    for pid in descendants_of(root_pid)? {
        if exclude.contains(&pid) {
            continue;
        }
        let Some(snapshot) = ProcSnapshot::probe(pid, "same-executable descendant")? else {
            continue;
        };
        if snapshot.exe.as_path() != exe {
            continue;
        }
        let handle = open_verified_process(&snapshot, "same-executable descendant")?;
        opened.push((snapshot, handle));
    }
    Ok(opened)
}
