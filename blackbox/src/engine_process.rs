//! What the tests of "Each Application's code runs in a process of its own"
//! (CONTRACT.md, ticket #100) share.
//!
//! The program runs each Application's code in an engine process: a child of
//! the program with the program's own executable (ADR 0024). A test sees it
//! from outside in two ways, both here:
//!
//! - the program's log: `application-process-started { application, process }`
//!   and `application-process-ended { application, process, reason,
//!   requests, code | signal, said }`;
//! - Linux's `/proc`, as [`crate::memory_cap`] reads it: the descendants of
//!   the program that run its executable, and of one of them its
//!   environment, command line, open files, resident memory and memory
//!   itself (a search for a byte string).
//!
//! Nothing here prints a secret: a [`Needle`] shows its label and never its
//! bytes, and a search answers with labels.
//!
//! The harness ends a program's engine processes when it ends the program
//! ([`crate::Vm`]'s drop), so that a program that is red or broken leaves
//! none behind; [`crate::Vm::without_engine_cleanup`] turns that off for a
//! test that ends the program itself.

use std::fmt;
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::http::{Response, User};
use crate::memory_cap;
use crate::records::{application_of, event};
use crate::vm::Vm;
use crate::wait::{self, poll_until};

/// The program's record of an engine process that started.
pub const STARTED: &str = "application-process-started";

/// The program's record of an engine process that ended.
pub const ENDED: &str = "application-process-ended";

/// How often a test asks again while it waits for a record or a process.
const POLL: Duration = Duration::from_millis(50);

/// How long a test waits for a record of the program's about an engine
/// process (the contract says at once; this is room for a loaded machine).
pub const RECORD_WAIT: Duration = Duration::from_secs(10);

/// How long a test goes on honouring `503`s with `retry-after` for one
/// request: the wait of an Application that falls again and again is at most
/// 30 seconds ("An Application that falls again and again").
pub const RETRY_PATIENCE: Duration = Duration::from_secs(40);

/// The largest piece of a process's memory read at once.
const PIECE: usize = 1024 * 1024;

/// The longest byte string searched for (a piece must hold more than it).
const LONGEST_NEEDLE: usize = 1024;

// ---- The processes ------------------------------------------------------

/// The engine processes of the program `program` now: its descendants that
/// run its executable.
pub fn engines_of(program: u32) -> Vec<u32> {
    memory_cap::engines_of(program)
        .into_iter()
        .map(|(pid, _)| pid)
        .collect()
}

/// The engine processes of this program now.
pub fn engines(vm: &Vm) -> Vec<u32> {
    engines_of(vm.pid())
}

/// The parent of `pid`, `None` when the process is not there.
pub fn parent_of(pid: u32) -> Option<u32> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_name) = text.rsplit_once(')')?;
    after_name.split_whitespace().nth(1)?.parse().ok()
}

/// The executable `pid` runs, `None` when it is not there.
pub fn executable_of(pid: u32) -> Option<std::path::PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// Whether `pid` is a process that is there and not a zombie.
pub fn alive(pid: u32) -> bool {
    crate::natives::alive(pid)
}

/// Engine processes found at one moment, each with the moment it started, so
/// that a process id given again to another process is never ended.
#[derive(Debug)]
pub struct Engines(Vec<(u32, Option<u64>)>);

/// The engine processes of `program` now.
pub fn note_engines(program: u32) -> Engines {
    Engines(memory_cap::engines_of(program))
}

impl Engines {
    /// Their process ids.
    pub fn pids(&self) -> Vec<u32> {
        self.0.iter().map(|(pid, _)| *pid).collect()
    }

    /// Ends each that is still the process found (`SIGKILL`).
    pub fn end(&self) {
        for (pid, started) in &self.0 {
            if memory_cap::started_at(*pid) == *started {
                memory_cap::end(*pid);
            }
        }
    }

    /// Waits up to `within` until none of them is there; returns whether
    /// they are all gone.
    pub fn gone_within(&self, within: Duration) -> bool {
        wait::eventually_every(within, POLL, || {
            let left = self
                .0
                .iter()
                .filter(|(pid, started)| memory_cap::started_at(*pid) == *started && alive(*pid))
                .count();
            left == 0
        })
    }
}

/// Sends the signal `name` (`KILL`, `SEGV`, `STOP`, `TERM`, ...) to `pid`
/// with the system's `kill`.
pub fn signal(pid: u32, name: &str) {
    // The process may be gone already: then there is nothing to say.
    drop(
        Command::new("kill")
            .args([&format!("-{name}"), &pid.to_string()])
            .stderr(Stdio::null())
            .status(),
    );
}

/// Sends the signal `name` to an engine process of this program. Fails the
/// test, and sends nothing, when `pid` is not one of its engine processes:
/// a test never signals a process it has not found as the program's.
pub fn signal_engine(vm: &Vm, pid: u32, name: &str) {
    if !engines(vm).contains(&pid) {
        vm.fail(&format!(
            "expected process {pid} to be an engine process of the program (a descendant running its executable) before sending it SIG{name}; the program's engine processes are {:?}",
            engines(vm)
        ));
    }
    signal(pid, name);
}

/// The process group of `pid` (the fifth field of `/proc/<pid>/stat`, counted
/// after the command's name, which may itself hold spaces and brackets),
/// `None` when the process is not there.
pub fn process_group_of(pid: u32) -> Option<u32> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_name) = text.rsplit_once(')')?;
    // After the name: the state, the parent, the process group.
    after_name.split_whitespace().nth(2)?.parse().ok()
}

/// Sends the signal `name` (`INT`, `TERM`) to the process group of the
/// program, as Ctrl-C at a terminal does. Fails the test, and sends nothing,
/// unless the program leads a process group of its own that the test
/// process is not in ([`crate::VmOptions::own_process_group`]): a test never
/// signals a group it is itself in.
pub fn signal_programs_group(vm: &Vm, name: &str) {
    let program = vm.pid();
    let own = process_group_of(std::process::id());
    let group = process_group_of(program);
    if group != Some(program) || group == own {
        vm.fail(&format!(
            "refusing to send SIG{name} to a process group: expected the program ({program}) to lead a process group of its own that the test process (in {own:?}) is not in, but its group is {group:?}; start it with `VmOptions::own_process_group()`"
        ));
    }
    drop(
        Command::new("kill")
            .args([&format!("-{name}"), "--", &format!("-{program}")])
            .stderr(Stdio::null())
            .status(),
    );
}

// ---- The program's records ----------------------------------------------

fn of_application(vm: &Vm, wanted_event: &str, application: &str) -> Vec<Value> {
    vm.records()
        .into_iter()
        .filter(|r| event(r) == wanted_event && application_of(r) == Some(application))
        .collect()
}

/// The `application-process-started` records of `application`, in order.
pub fn started_of(vm: &Vm, application: &str) -> Vec<Value> {
    of_application(vm, STARTED, application)
}

/// The `process` of each `application-process-started` record of
/// `application`, in order.
pub fn processes_started(vm: &Vm, application: &str) -> Vec<u64> {
    started_of(vm, application)
        .iter()
        .filter_map(|r| r["process"].as_u64())
        .collect()
}

/// The event the program writes when it ends an engine process as a fault
/// for something it saw itself ("A fault the program saw says what it saw").
pub const FAULT: &str = "engine-fault";

/// The `engine-fault` records of `application`, in order.
pub fn faults_of(vm: &Vm, application: &str) -> Vec<Value> {
    of_application(vm, FAULT, application)
}

/// The `engine-fault` records of the process `process`, and whether each
/// stands before the `application-process-ended` record of that process in
/// the program's log (true for each; an empty list when there is none).
pub fn faults_of_process(vm: &Vm, process: u64) -> Vec<(Value, bool)> {
    let records = vm.records();
    let ended_at = records
        .iter()
        .position(|r| event(r) == ENDED && r["process"].as_u64() == Some(process));
    records
        .iter()
        .enumerate()
        .filter(|(_, r)| event(r) == FAULT && r["process"].as_u64() == Some(process))
        .map(|(i, r)| (r.clone(), ended_at.is_some_and(|e| i < e)))
        .collect()
}

/// The `application-process-ended` records of `application`, in order.
pub fn ended_of(vm: &Vm, application: &str) -> Vec<Value> {
    of_application(vm, ENDED, application)
}

/// Waits until `application` has had at least `count` processes started;
/// returns their `process` ids. Fails the test, saying what it waited for,
/// when there are fewer after [`RECORD_WAIT`].
pub fn wait_for_started(vm: &Vm, application: &str, count: usize) -> Vec<u64> {
    let found = poll_until(
        RECORD_WAIT,
        POLL,
        || processes_started(vm, application),
        |found| found.len() >= count,
    );
    if found.len() < count {
        vm.fail(&format!(
            "expected {count} `{STARTED}` record(s) for {application:?} within {RECORD_WAIT:?}, found {}",
            found.len()
        ));
    }
    found
}

/// Waits until `application` has had at least `count` `application-process-ended`
/// records; returns them. Fails the test, saying what it waited for, when
/// there are fewer after `within`.
pub fn wait_for_ended(vm: &Vm, application: &str, count: usize, within: Duration) -> Vec<Value> {
    let found = poll_until(
        within,
        POLL,
        || ended_of(vm, application),
        |found| found.len() >= count,
    );
    if found.len() < count {
        vm.fail(&format!(
            "expected {count} `{ENDED}` record(s) for {application:?} within {within:?}, found {}",
            found.len()
        ));
    }
    found
}

/// The process id of the engine process `application` has now: the last
/// `application-process-started` record's `process`, which must be one of
/// the program's engine processes. Fails the test when it is not.
pub fn engine_of(vm: &Vm, application: &str) -> u32 {
    let started = wait_for_started(vm, application, 1);
    let Some(last) = started.last() else {
        vm.fail(&format!(
            "expected a `{STARTED}` record for {application:?}"
        ));
    };
    let Ok(pid) = u32::try_from(*last) else {
        vm.fail(&format!(
            "expected `process` in `{STARTED}` to be a process id, got {last}"
        ));
    };
    if !engines(vm).contains(&pid) {
        vm.fail(&format!(
            "expected the `process` of {application:?}'s `{STARTED}` record ({pid}) to be a child of the program running the program's own executable; the program's engine processes are {:?}",
            engines(vm)
        ));
    }
    pid
}

// ---- What an engine process holds ---------------------------------------

/// The names of the variables in the environment of `pid` (never their
/// values, which may be secrets). An error when the environment cannot be
/// read.
pub fn environment_names(pid: u32) -> Result<Vec<String>, String> {
    let bytes = fs::read(format!("/proc/{pid}/environ"))
        .map_err(|e| format!("cannot read the environment of process {pid}: {e}"))?;
    Ok(bytes
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let name = entry.split(|b| *b == b'=').next().unwrap_or_default();
            String::from_utf8_lossy(name).into_owned()
        })
        .collect())
}

/// The raw bytes of the environment of `pid`, for searching (never to print).
pub fn environment_bytes(pid: u32) -> Result<Vec<u8>, String> {
    fs::read(format!("/proc/{pid}/environ"))
        .map_err(|e| format!("cannot read the environment of process {pid}: {e}"))
}

/// The command line of `pid` as its arguments' bytes (never to print).
pub fn command_line_bytes(pid: u32) -> Result<Vec<Vec<u8>>, String> {
    let bytes = fs::read(format!("/proc/{pid}/cmdline"))
        .map_err(|e| format!("cannot read the command line of process {pid}: {e}"))?;
    Ok(bytes
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

/// The number of arguments on the command line of `pid`.
pub fn command_line_length(pid: u32) -> Result<usize, String> {
    command_line_bytes(pid).map(|arguments| arguments.len())
}

/// One open file of a process: its descriptor and what it links to
/// (`/path`, `socket:[inode]`, `pipe:[inode]`, `anon_inode:[...]`).
#[derive(Clone, Debug)]
pub struct OpenFile {
    pub fd: u32,
    pub target: String,
}

impl OpenFile {
    /// Whether this is a TCP socket (the inode is in the kernel's list of
    /// TCP sockets).
    pub fn is_tcp_socket(&self) -> bool {
        let Some(inode) = self
            .target
            .strip_prefix("socket:[")
            .and_then(|rest| rest.strip_suffix(']'))
        else {
            return false;
        };
        ["/proc/net/tcp", "/proc/net/tcp6"].iter().any(|table| {
            fs::read_to_string(table).is_ok_and(|text| {
                text.lines()
                    .skip(1)
                    .any(|line| line.split_whitespace().nth(9) == Some(inode))
            })
        })
    }

    /// Whether this is a file or folder of the file system (a path).
    pub fn is_path(&self) -> bool {
        self.target.starts_with('/')
    }
}

/// The open files of `pid`, by descriptor. An error when the process's
/// descriptors cannot be read (it is not there, or not the harness's).
pub fn open_files(pid: u32) -> Result<Vec<OpenFile>, String> {
    let entries = fs::read_dir(format!("/proc/{pid}/fd"))
        .map_err(|e| format!("cannot list the open files of process {pid}: {e}"))?;
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Some(fd) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        // A descriptor closed since the listing is no open file.
        if let Ok(target) = fs::read_link(entry.path()) {
            files.push(OpenFile {
                fd,
                target: target.to_string_lossy().into_owned(),
            });
        }
    }
    files.sort_by_key(|f| f.fd);
    Ok(files)
}

/// The resident memory and swap of `pid` together, in bytes; `None` when it
/// is not there.
pub fn resident_bytes(pid: u32) -> Option<u64> {
    memory_cap::held_by(pid)
}

// ---- Searching a process's memory ---------------------------------------

/// A byte string looked for in memory, known by its label. Its `Debug` and
/// every message of this module show the label and never the bytes: they may
/// be a secret.
#[derive(Clone)]
pub struct Needle {
    label: String,
    bytes: Vec<u8>,
}

impl Needle {
    /// A needle of these bytes, called `label`. At most 1 KiB.
    pub fn new(label: &str, bytes: &[u8]) -> Self {
        assert!(
            !bytes.is_empty() && bytes.len() <= LONGEST_NEEDLE,
            "the harness's own check: a needle is 1 to {LONGEST_NEEDLE} bytes"
        );
        Self {
            label: label.to_owned(),
            bytes: bytes.to_vec(),
        }
    }

    /// What it is called.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The needles of a text: as UTF-8 and as UTF-16 (little endian), the
    /// two ways an engine keeps a string (V8 keeps a string of Latin-1
    /// characters as one byte each, and others as two). Labelled
    /// `<label> (as text)` and `<label> (as UTF-16)`.
    pub fn of_text(label: &str, text: &str) -> Vec<Self> {
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        vec![
            Self::new(&format!("{label} (as text)"), text.as_bytes()),
            Self::new(&format!("{label} (as UTF-16)"), &utf16),
        ]
    }
}

impl fmt::Debug for Needle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Needle({:?}, <hidden, {} bytes>)",
            self.label,
            self.bytes.len()
        )
    }
}

/// Whether `needle` is somewhere in `haystack`.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((first, rest)) = needle.split_first() else {
        return true;
    };
    let mut from = 0usize;
    while let Some(found) = haystack
        .get(from..)
        .and_then(|tail| tail.iter().position(|b| b == first))
    {
        let start = from + found;
        match haystack.get(start + 1..start + 1 + rest.len()) {
            Some(tail) if tail == rest => return true,
            Some(_) => {}
            None => return false,
        }
        from = start + 1;
    }
    false
}

/// The labels of the needles that `bytes` holds, for the environment and
/// command line of a process.
pub fn found_in_bytes(bytes: &[u8], needles: &[Needle]) -> Vec<String> {
    needles
        .iter()
        .filter(|n| contains(bytes, &n.bytes))
        .map(|n| n.label.clone())
        .collect()
}

/// Whether the environment of `pid` holds any of the needles; the labels.
pub fn environment_holds(pid: u32, needles: &[Needle]) -> Result<Vec<String>, String> {
    Ok(found_in_bytes(&environment_bytes(pid)?, needles))
}

/// Whether the command line of `pid` holds any of the needles; the labels.
pub fn command_line_holds(pid: u32, needles: &[Needle]) -> Result<Vec<String>, String> {
    let joined: Vec<u8> = command_line_bytes(pid)?.join(&0u8);
    Ok(found_in_bytes(&joined, needles))
}

/// The readable regions of `pid`'s memory (`/proc/<pid>/maps`): start and end.
fn readable_regions(pid: u32) -> Result<Vec<(u64, u64)>, String> {
    let maps = fs::read_to_string(format!("/proc/{pid}/maps"))
        .map_err(|e| format!("cannot read the memory map of process {pid}: {e}"))?;
    let mut regions = Vec::new();
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let (Some(range), Some(perms)) = (fields.next(), fields.next()) else {
            continue;
        };
        if !perms.starts_with('r') {
            continue;
        }
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        if let (Ok(start), Ok(end)) = (u64::from_str_radix(start, 16), u64::from_str_radix(end, 16))
        {
            regions.push((start, end));
        }
    }
    Ok(regions)
}

/// Looks for each needle in the memory of the process `pid`: every readable
/// region of `/proc/<pid>/maps`, read from `/proc/<pid>/mem` in pieces of
/// at most 1 MiB that overlap by the longest needle's length less one, so
/// that a needle across two pieces is found and no piece is more than 1 MiB
/// (never the whole process at once). Returns the labels of the needles
/// found.
///
/// A process that cannot be opened is an error (the test fails with it, it
/// does not skip); so is one whose memory could not be read at all. A piece
/// that cannot be read (a region that went away meanwhile, a device) is
/// left out.
pub fn search_memory(pid: u32, needles: &[Needle]) -> Result<Vec<String>, String> {
    if needles.is_empty() {
        return Ok(Vec::new());
    }
    let longest = needles.iter().map(|n| n.bytes.len()).max().unwrap_or(1);
    let step = PIECE - (longest - 1);
    let mem = File::open(format!("/proc/{pid}/mem"))
        .map_err(|e| format!("cannot open the memory of process {pid}: {e}"))?;
    let regions = readable_regions(pid)?;
    let mut found: Vec<bool> = vec![false; needles.len()];
    let mut buffer = vec![0u8; PIECE];
    let mut read_any = false;
    for (start, end) in regions {
        let mut at = start;
        while at < end {
            let left = end - at;
            let want = usize::try_from(left).map_or(PIECE, |l| l.min(PIECE));
            let Some(piece) = buffer.get_mut(..want) else {
                break;
            };
            match mem.read_at(piece, at) {
                Ok(0) | Err(_) => {}
                Ok(read) => {
                    read_any = true;
                    let seen = piece.get(..read).unwrap_or_default();
                    for (needle, was_found) in needles.iter().zip(found.iter_mut()) {
                        if !*was_found && contains(seen, &needle.bytes) {
                            *was_found = true;
                        }
                    }
                }
            }
            if found.iter().all(|f| *f) {
                break;
            }
            // The next piece begins inside this one, so that a needle across
            // the boundary is whole in one of them.
            let advance = if want < PIECE { want } else { step };
            at += u64::try_from(advance).unwrap_or(1).max(1);
        }
    }
    if !read_any {
        return Err(format!(
            "could not read any memory of process {pid} through /proc/{pid}/mem"
        ));
    }
    Ok(needles
        .iter()
        .zip(found)
        .filter(|(_, was_found)| *was_found)
        .map(|(needle, _)| needle.label.clone())
        .collect())
}

// ---- A request that waits out a 503 -------------------------------------

/// A `GET` of `path` on `application` as `user`, sent again, honouring the
/// `retry-after` of a `503` (the whole seconds left of an Application's wait
/// before its process is started again, "An Application that falls again and
/// again"), until it is answered anything else or `within` is over. Returns
/// the answer and how many `503`s came first. `Err` says what the last
/// attempt got when time ran out.
pub fn get_honouring_retry_after(
    vm: &Vm,
    application: &str,
    path: &str,
    user: &User,
    within: Duration,
) -> Result<(Response, u32), String> {
    let until = Instant::now() + within;
    let mut refused = 0u32;
    loop {
        let sent = vm
            .request(application, path)
            .as_user(user)
            .timeout(Duration::from_secs(30))
            .try_send();
        match sent {
            Ok(response) if response.status == 503 => {
                let Some(seconds) = response
                    .header("retry-after")
                    .and_then(|v| v.trim().parse::<u64>().ok())
                else {
                    return Err(format!(
                        "a `503` with no `retry-after` in whole seconds: {}",
                        response.describe()
                    ));
                };
                refused += 1;
                if Instant::now() + Duration::from_secs(seconds) > until + Duration::from_secs(2) {
                    return Err(format!(
                        "a `503` asking to wait {seconds} s when only {:?} of {within:?} were left",
                        until.saturating_duration_since(Instant::now())
                    ));
                }
                // The pause is the one the answer names, not a poll's: a
                // counted row of `structure_rig`.
                thread::sleep(Duration::from_secs(seconds.max(1)));
            }
            Ok(response) => return Ok((response, refused)),
            Err(e) => {
                return Err(format!(
                    "no answer: {}",
                    e.chars().take(160).collect::<String>()
                ));
            }
        }
    }
}

/// What is wrong with the program's serving after an Application's engine
/// process fell, or `None`: a `GET /plain` to `application` as `alice`
/// (after any `503` has been waited out, at most [`RETRY_PATIENCE`]) is
/// answered `200` with `"plain":true`, and `GET /hello` to `other` as `bob`
/// is answered `200`.
pub fn serves_again_problem(vm: &Vm, application: &str, other: &str) -> Option<String> {
    match get_honouring_retry_after(
        vm,
        application,
        "/plain",
        &User::new("alice"),
        RETRY_PATIENCE,
    ) {
        Ok((r, _)) if r.status == 200 && r.text().contains("\"plain\":true") => {}
        Ok((r, _)) => {
            return Some(format!(
                "a plain request to {application:?} was answered {} {}",
                r.status,
                r.text().chars().take(200).collect::<String>()
            ));
        }
        Err(e) => return Some(format!("a plain request to {application:?}: {e}")),
    }
    let answered = vm
        .request(other, "/hello")
        .as_user(&User::new("bob"))
        .timeout(Duration::from_secs(20))
        .try_send();
    match answered {
        Ok(r) if r.status == 200 && r.text().contains("Hello, bob") => None,
        Ok(r) => Some(format!(
            "bob's request to {other:?} was answered {} {}",
            r.status,
            r.text().chars().take(200).collect::<String>()
        )),
        Err(e) => Some(format!("bob's request to {other:?}: {e}")),
    }
}

// ---- Memory of the program and its engine processes ---------------------

/// What [`sampled`] saw, in bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Held {
    /// The most the program's own process held at once.
    pub program_peak: u64,
    /// The most all its engine processes together held at once.
    pub engines_peak: u64,
    /// The most the program and its engine processes together held at once.
    pub total_peak: u64,
}

/// Runs `work` while the memory of the program `program` and of its engine
/// processes is read every 50 ms (resident memory and swap together); the
/// peaks. The sampler is told to stop before a panic of `work` goes on, so
/// that it cannot hang.
pub fn sampled<T>(program: u32, work: impl FnOnce() -> T) -> (T, Held) {
    let stop = AtomicBool::new(false);
    let mut outcome = None;
    let held = thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut peak = Held::default();
            wait::forever(Duration::from_millis(50), || {
                let own = memory_cap::held_by(program).unwrap_or(0);
                let in_engines: u64 = engines_of(program)
                    .into_iter()
                    .filter_map(memory_cap::held_by)
                    .fold(0, u64::saturating_add);
                peak.program_peak = peak.program_peak.max(own);
                peak.engines_peak = peak.engines_peak.max(in_engines);
                peak.total_peak = peak.total_peak.max(own.saturating_add(in_engines));
                stop.load(Ordering::Relaxed)
                    .then(|| std::mem::take(&mut peak))
            })
        });
        outcome = Some(std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)));
        stop.store(true, Ordering::Relaxed);
        sampler.join().unwrap_or_default()
    });
    match outcome {
        Some(Ok(value)) => (value, held),
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        None => panic!("the harness's own check: the work did not run"),
    }
}

// ---- When the program's records came ------------------------------------

/// A record of the program about an engine process of one Application, seen
/// at `at` (the log has no clock of its own: the test's, read every 10 ms).
#[derive(Clone, Copy, Debug)]
pub struct Stamp {
    /// `true` for `application-process-started`, `false` for `-ended`.
    pub started: bool,
    pub process: u64,
    pub at: Instant,
}

/// Runs `work` while the program's records about `application`'s engine
/// processes are read every 10 ms and stamped with the moment they were first
/// seen; returns what `work` returned and the stamps of the records written
/// since `work` began, in the order the records stand in the log. (A record
/// that was there before has no moment it was first seen: a process ended and
/// another started before `work` would read as a fall followed at once by a
/// start.) The reader is told to stop before a panic of `work` goes on, so
/// that it cannot hang.
pub fn with_stamps<T>(vm: &Vm, application: &str, work: impl FnOnce() -> T) -> (T, Vec<Stamp>) {
    let life_of = |vm: &Vm| -> Vec<Value> {
        vm.records()
            .into_iter()
            .filter(|r| {
                (event(r) == STARTED || event(r) == ENDED) && application_of(r) == Some(application)
            })
            .collect()
    };
    let before = life_of(vm).len();
    let stop = AtomicBool::new(false);
    let mut outcome = None;
    let stamps = thread::scope(|scope| {
        let reader = scope.spawn(|| {
            // One reading of the log a round, and the records stamped in the
            // order they stand in it: a process that ended and the one
            // started 1 ms after it are often first seen in the same round,
            // and "started before ended" would pair the end with a later
            // start.
            let mut seen = before;
            let mut stamps: Vec<Stamp> = Vec::new();
            wait::forever(Duration::from_millis(10), || {
                let stopping = stop.load(Ordering::Relaxed);
                let at = Instant::now();
                let life = life_of(vm);
                for record in life.iter().skip(seen) {
                    stamps.push(Stamp {
                        started: event(record) == STARTED,
                        process: record["process"].as_u64().unwrap_or(0),
                        at,
                    });
                }
                seen = life.len();
                stopping.then(|| std::mem::take(&mut stamps))
            })
        });
        outcome = Some(std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)));
        stop.store(true, Ordering::Relaxed);
        reader.join().unwrap_or_default()
    });
    match outcome {
        Some(Ok(value)) => (value, stamps),
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        None => panic!("the harness's own check: the work did not run"),
    }
}

/// The engine processes of this program that are there and not zombies.
pub fn running_engines(vm: &Vm) -> Vec<u32> {
    engines(vm).into_iter().filter(|p| alive(*p)).collect()
}

/// Ends a program the harness started, and with it its engine processes:
/// the program is stopped first (so that it starts no more), its engine
/// processes are noted, it is killed and waited for, and each of them still
/// the process noted is ended.
pub fn kill_with_engines(child: &mut std::process::Child) {
    signal(child.id(), "STOP");
    let found = note_engines(child.id());
    drop(child.kill());
    drop(child.wait());
    found.end();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_needle_is_found_across_the_boundary_of_two_pieces_and_not_when_absent() {
        let mut hay = vec![b'a'; 100];
        hay.splice(40..44, *b"WXYZ");
        assert!(contains(&hay, b"WXYZ"));
        assert!(contains(&hay, b"aWXYZa"));
        assert!(!contains(&hay, b"WXYQ"));
        assert!(!contains(&hay, b"ZZ"));
        assert!(contains(&hay, b"Z"));
        assert!(!contains(b"", b"x"));
    }

    #[test]
    fn a_text_is_a_needle_as_text_and_as_utf_16_and_never_shows_its_bytes() {
        let needles = Needle::of_text("a secret", "hunter2");
        assert_eq!(needles.len(), 2);
        assert!(!format!("{needles:?}").contains("hunter2"));
        let wide: Vec<u8> = "hunter2"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(found_in_bytes(&wide, &needles), ["a secret (as UTF-16)"]);
        assert_eq!(
            found_in_bytes(b"xx hunter2 xx", &needles),
            ["a secret (as text)"]
        );
    }

    #[test]
    fn this_process_is_searched_through_its_own_memory() {
        if !std::path::Path::new("/proc/self/mem").exists() {
            return;
        }
        // A string made here and held, so that it is in memory and not in
        // the program's text only as a literal piece.
        let held: String = ["engine-process", "-self-check-", "0123456789"].concat();
        let needles = Needle::of_text("the check", &held);
        let absent = Needle::new(
            "absent",
            b"no-such-text-held-anywhere-in-this-test-xyzzy-9f3",
        );
        let mut all = needles;
        all.push(absent);
        let found = search_memory(std::process::id(), &all).expect("this process can be read");
        assert!(
            found.iter().any(|l| l == "the check (as text)"),
            "expected the string held here to be found in this process, found {found:?}"
        );
        std::hint::black_box(&held);
    }
}
