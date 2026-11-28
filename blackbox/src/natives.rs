//! What the tests of "No argument and no native of the runtime lets an
//! Application stop the program" (CONTRACT.md) share.
//!
//! The fixture `natives-walk.js` finds every function its code can reach and
//! calls it with the contract's battery of arguments, a slice at a time:
//! `/walk?fn=<i>&k=<j>&group=<g>&last=<n>&count=<c>&budget=<ms>&trace=<0|1>`.
//! This module drives it:
//!
//! - a slice (a group of the battery and a range of functions) is walked by
//!   requests, each going on where the last one stopped;
//! - a request that does not answer `200` ended at a limit or was ended by
//!   the platform (that is its own affair, and is recorded, not failed), or
//!   it was the end of the program. Either way the same slice is made again
//!   with `trace=1`, which prints the (function, argument set) pair before
//!   each call, and the last pair printed names the call that was running;
//! - a program that ended is started again on a fresh platform database
//!   when the walk is asked to go on (`NATIVES_WALK_EXPLORE=1`); otherwise
//!   the walk stops at the first pair and the test names it.
//!
//! Every worker has a program of its own, so that a death is the death of
//! the one request that was running.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{User, Vm};

/// The hostile Application that walks.
pub const WALK: &str = "walk";
/// An honest Application of another User's, the proof that the program serves.
pub const OTHER: &str = "payroll";

/// How long one request of the walk may take at most before the harness
/// gives up on it (the request's own limits are far below).
pub const REQUEST_WAIT: Duration = Duration::from_secs(40);

/// The groups the walk goes through: the light values (the large ones are named tests of their own, "natives_uncatchable").
/// The fixture has the groups: 0 the light values, then
/// 1 a 16 MiB string, 2 a 1 MiB typed array, 3 a value nested 100,000 deep,
/// 4 an array of length 2**32 - 1, 5 an object with a million properties.
pub const GROUPS: [u32; 1] = [0];

/// The program with the hostile Application and an honest one.
pub fn start() -> Vm {
    Vm::with_stand_in(&[(WALK, "natives-walk.js"), (OTHER, "honest.js")])
}

/// Whether the process is there and not a zombie.
pub fn alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // `pid (name) S ...`: the state is the first field after the last `)`.
    stat.rsplit(')')
        .next()
        .and_then(|rest| rest.split_whitespace().next())
        .is_some_and(|state| state != "Z" && state != "X")
}

/// Waits until the process is gone (it was ended by what it was sent).
pub fn gone_within(pid: u32, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    !alive(pid)
}

/// The panic or abort lines of the program's log, if it has any.
pub fn panic_lines(vm: &Vm) -> Vec<String> {
    let lines = vm.lines();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let raw = &line.raw;
        if raw.contains("panicked at") || raw.contains("fatal runtime error") {
            found.push(raw.clone());
            if let Some(next) = lines.get(i + 1) {
                found.push(next.raw.clone());
            }
        }
        if line
            .record
            .as_ref()
            .is_some_and(|r| r["event"] == "panic" || r["level"] == "panic")
        {
            found.push(raw.clone());
        }
    }
    found
}

/// The log has settled: waits until no line has arrived for `quiet`.
fn settle_log(vm: &Vm, quiet: Duration, at_most: Duration) {
    let until = Instant::now() + at_most;
    let mut last = vm.lines().len();
    let mut since = Instant::now();
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
        let now = vm.lines().len();
        if now != last {
            last = now;
            since = Instant::now();
        } else if since.elapsed() >= quiet {
            return;
        }
    }
}

/// What the program answers to the two requests that prove it serves: a
/// plain request to the hostile Application as one User and a request of
/// another User to the other Application. Returns what is wrong, or `None`.
pub fn serves_problem(vm: &Vm) -> Option<String> {
    serves_problem_of(vm, WALK)
}

/// The same, with the hostile Application named.
pub fn serves_problem_of(vm: &Vm, hostile: &str) -> Option<String> {
    let plain = vm
        .request(hostile, "/plain")
        .as_user(&User::new("alice"))
        .timeout(Duration::from_secs(20))
        .try_send();
    match plain {
        Ok(r) if r.status == 200 && r.text().contains("\"plain\":true") => {}
        Ok(r) => {
            return Some(format!(
                "a plain request to the hostile Application was answered {} {}",
                r.status,
                r.text().chars().take(200).collect::<String>()
            ));
        }
        Err(e) => return Some(format!("a plain request to the hostile Application: {e}")),
    }
    let other = vm
        .request(OTHER, "/hello")
        .as_user(&User::new("bob"))
        .timeout(Duration::from_secs(20))
        .try_send();
    match other {
        Ok(r) if r.status == 200 && r.text().contains("Hello, bob") => None,
        Ok(r) => Some(format!(
            "bob's request to the other Application was answered {} {}",
            r.status,
            r.text().chars().take(200).collect::<String>()
        )),
        Err(e) => Some(format!("bob's request to the other Application: {e}")),
    }
}

/// The (function, argument set) that was running.
#[derive(Clone, Debug)]
pub struct Pair {
    pub function: u64,
    pub k: u64,
    pub group: u32,
    pub path: String,
    pub label: String,
}

impl std::fmt::Display for Pair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "function #{} {} with {} (group {}, battery index {})",
            self.function, self.path, self.label, self.group, self.k
        )
    }
}

/// How a pair ended.
#[derive(Clone, Debug)]
pub enum End {
    /// The whole program ended: what its log said last.
    Program(String),
    /// The request ended and the program went on: the status or the reason
    /// there was no answer.
    Request(String),
}

#[derive(Clone, Debug)]
pub struct Ended {
    pub pair: Option<Pair>,
    pub end: End,
    /// Where the slice was when its request failed (function, k, group).
    pub slice_at: (u64, u64, u32),
}

/// What a walk found and did.
#[derive(Debug, Default)]
pub struct Tally {
    pub functions: u64,
    pub calls: u64,
    pub requests: u64,
    pub ended: Vec<Ended>,
    pub not_reproduced: Vec<String>,
    pub restarts: u64,
    pub problems: Vec<String>,
}

impl Tally {
    /// The pairs that ended the program, one line each.
    pub fn program_deaths(&self) -> Vec<&Ended> {
        self.ended
            .iter()
            .filter(|e| matches!(e.end, End::Program(_)))
            .collect()
    }
}

/// The parameters of a request of the walk.
fn target(group: u32, function: u64, k: u64, last: u64, trace: bool) -> String {
    if trace {
        format!(
            "/walk?fn={function}&k={k}&group={group}&last={last}&count=2000&budget=100000000&trace=1"
        )
    } else {
        format!("/walk?fn={function}&k={k}&group={group}&last={last}&count=2000&budget=1000")
    }
}

/// How many functions the walk finds.
pub fn count_functions(vm: &Vm) -> u64 {
    let response = vm
        .request(WALK, "/list")
        .as_user(&User::new("alice"))
        .timeout(Duration::from_secs(20))
        .send();
    response.expect_status(200);
    response.json()["functions"]
        .as_u64()
        .expect("the number of functions")
}

/// The paths of the functions, in the walk's order.
pub fn function_paths(vm: &Vm) -> Vec<String> {
    let response = vm
        .request(WALK, "/list")
        .as_user(&User::new("alice"))
        .timeout(Duration::from_secs(20))
        .send();
    response.expect_status(200);
    response.json()["paths"]
        .as_array()
        .expect("the paths")
        .iter()
        .map(|p| p.as_str().unwrap_or("?").to_owned())
        .collect()
}

/// One request of the walk. `Ok(json)` for a `200`; `Err(reason)` otherwise.
fn send(vm: &Vm, path: &str) -> Result<Value, String> {
    let user = User::new("alice");
    match vm
        .request(WALK, path)
        .as_user(&user)
        .timeout(REQUEST_WAIT)
        .try_send()
    {
        Ok(r) if r.status == 200 => serde_json::from_slice(r.body())
            .map_err(|e| format!("a 200 with a body that is not JSON: {e}")),
        Ok(r) => Err(format!("status {}", r.status)),
        Err(e) => Err(format!(
            "no answer: {}",
            e.chars().take(160).collect::<String>()
        )),
    }
}

/// The last pair the traced request printed after `from_line` lines.
fn last_trace(vm: &Vm, from_line: usize, group: u32) -> Option<Pair> {
    let lines = vm.lines();
    for line in lines.iter().skip(from_line).rev() {
        let Some(record) = &line.record else { continue };
        if record["event"] != "printed" {
            continue;
        }
        let Some(message) = record["message"].as_str() else {
            continue;
        };
        let Some(rest) = message.strip_prefix("TRACE ") else {
            continue;
        };
        // "<fn> <k> <path> | <label>"
        let mut parts = rest.splitn(3, ' ');
        let function = parts.next()?.parse().ok()?;
        let k = parts.next()?.parse().ok()?;
        let tail = parts.next()?;
        let (path, label) = tail.split_once(" | ")?;
        return Some(Pair {
            function,
            k,
            group,
            path: path.to_owned(),
            label: label.to_owned(),
        });
    }
    None
}

/// What the program's log says about its end.
fn how_it_ended(vm: &Vm) -> String {
    let panics = panic_lines(vm);
    if panics.is_empty() {
        let lines = vm.lines();
        // The last lines that are not frames of a backtrace.
        let tail: Vec<String> = lines
            .iter()
            .rev()
            .filter(|l| !l.raw.contains("vibe(+0x") && !l.raw.contains("/lib/x86_64"))
            .take(4)
            .map(|l| l.raw.chars().take(240).collect::<String>())
            .collect();
        format!(
            "no panic line; the last lines (not backtrace frames): {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" || ")
        )
    } else {
        panics.join(" || ")
    }
}

/// A worker with a program of its own.
struct Worker {
    vm: Vm,
    pid: u32,
}

impl Worker {
    fn new() -> Self {
        // A start can fail when the test Postgres is busy (a checkpoint
        // while many programs are made): tried again, five times.
        for attempt in 1..=5 {
            let made = std::panic::catch_unwind(start);
            if let Ok(vm) = made {
                let pid = vm.pid();
                return Self { vm, pid };
            }
            eprintln!("natives: starting a program failed (try {attempt} of 5)");
            std::thread::sleep(Duration::from_secs(2 * attempt));
        }
        let vm = start();
        let pid = vm.pid();
        Self { vm, pid }
    }
}

/// An item of work: a group and a range of functions.
#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub group: u32,
    pub first: u64,
    pub last: u64,
}

/// Whether the walk goes on after a program ended
/// (`NATIVES_WALK_EXPLORE=1`).
pub fn explore() -> bool {
    std::env::var("NATIVES_WALK_EXPLORE").is_ok_and(|v| v == "1")
}

/// Walks `items` with `programs` programs at a time. Returns what it found.
/// A program that ended is replaced by a fresh one when `explore()`;
/// without, the walk stops at the first.
pub fn walk(items: Vec<Item>, programs: usize, serve_every: usize) -> Tally {
    let queue = Mutex::new(VecDeque::from(items));
    let stop = AtomicBool::new(false);
    let calls = AtomicU64::new(0);
    let requests = AtomicU64::new(0);
    let tally = Mutex::new(Tally::default());
    std::thread::scope(|scope| {
        for _ in 0..programs {
            scope.spawn(|| {
                let mut worker = Worker::new();
                let mut done = 0usize;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let Some(item) = queue.lock().unwrap().pop_front() else {
                        break;
                    };
                    walk_item(&mut worker, item, &calls, &requests, &tally, &stop);
                    done += 1;
                    if done.is_multiple_of(serve_every)
                        && alive(worker.pid)
                        && let Some(problem) = serves_problem(&worker.vm)
                    {
                        {
                            tally
                                .lock()
                                .unwrap()
                                .problems
                                .push(format!("after {done} items: {problem}"));
                        }
                    }
                }
                // The end: the same process, serving, clean.
                let mut t = tally.lock().unwrap();
                if !alive(worker.pid) {
                    t.problems
                        .push(format!("process {} is gone at the end", worker.pid));
                } else if let Some(problem) = serves_problem(&worker.vm) {
                    t.problems.push(format!("at the end: {problem}"));
                }
                let panics = panic_lines(&worker.vm);
                if !panics.is_empty() {
                    t.problems
                        .push(format!("the log has a panic: {}", panics.join(" || ")));
                }
            });
        }
    });
    let mut t = tally.into_inner().unwrap();
    t.calls = calls.load(Ordering::Relaxed);
    t.requests = requests.load(Ordering::Relaxed);
    t
}

fn walk_item(
    worker: &mut Worker,
    item: Item,
    calls: &AtomicU64,
    requests: &AtomicU64,
    tally: &Mutex<Tally>,
    stop: &AtomicBool,
) {
    let (mut function, mut k) = (item.first, 0u64);
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        requests.fetch_add(1, Ordering::Relaxed);
        let path = target(item.group, function, k, item.last, false);
        match send(&worker.vm, &path) {
            Ok(body) => {
                calls.fetch_add(body["calls"].as_u64().unwrap_or(0), Ordering::Relaxed);
                {
                    let mut t = tally.lock().unwrap();
                    t.functions = body["functions"].as_u64().unwrap_or(t.functions);
                }
                if body["ended"] == true {
                    return;
                }
                function = body["next"]["fn"].as_u64().unwrap_or(item.last);
                k = body["next"]["k"].as_u64().unwrap_or(0);
            }
            Err(reason) => {
                match failed(worker, item, function, k, &reason, tally, stop) {
                    Some((f, kk)) => {
                        function = f;
                        k = kk;
                    }
                    None => return,
                }
                if function >= item.last {
                    return;
                }
            }
        }
    }
}

/// A request of the walk did not answer `200`. Finds the pair that was
/// running by making the slice again with a trace, records it, and says where
/// the walk goes on (`None`: nowhere, this item is over or the walk stops).
fn failed(
    worker: &mut Worker,
    item: Item,
    function: u64,
    k: u64,
    reason: &str,
    tally: &Mutex<Tally>,
    stop: &AtomicBool,
) -> Option<(u64, u64)> {
    let at = (function, k, item.group);
    let was_dead = !alive_after_wait(worker.pid);
    let first_end = if was_dead {
        settle_log(
            &worker.vm,
            Duration::from_millis(300),
            Duration::from_secs(5),
        );
        let text = how_it_ended(&worker.vm);
        let fresh = Worker::new();
        let old = std::mem::replace(worker, fresh);
        drop(old);
        tally.lock().unwrap().restarts += 1;
        Some(text)
    } else {
        None
    };
    let before = worker.vm.lines().len();
    let outcome = send(
        &worker.vm,
        &target(item.group, function, k, item.last, true),
    );
    settle_log(
        &worker.vm,
        Duration::from_millis(300),
        Duration::from_secs(8),
    );
    let dead_now = !alive(worker.pid);
    let mut t = tally.lock().unwrap();
    match outcome {
        Ok(body) => {
            // Not reproduced by the traced run.
            if let Some(text) = first_end {
                t.ended.push(Ended {
                    pair: None,
                    end: End::Program(format!(
                        "{text} (the same slice, traced, on a fresh program did not end it)"
                    )),
                    slice_at: at,
                });
            } else {
                t.not_reproduced.push(format!("slice at {at:?}: {reason}"));
            }
            let died = was_dead;
            drop(t);
            if died && !explore() {
                stop.store(true, Ordering::Relaxed);
                return None;
            }
            if body["ended"] == true {
                return None;
            }
            Some((
                body["next"]["fn"].as_u64().unwrap_or(item.last),
                body["next"]["k"].as_u64().unwrap_or(0),
            ))
        }
        Err(traced_reason) => {
            let pair = last_trace(&worker.vm, before, item.group);
            let end = if dead_now {
                let text = how_it_ended(&worker.vm);
                let fresh = Worker::new();
                let old = std::mem::replace(worker, fresh);
                drop(old);
                t.restarts += 1;
                End::Program(text)
            } else {
                End::Request(traced_reason)
            };
            let program_ended = matches!(end, End::Program(_));
            eprintln!(
                "natives: ended {}: {}",
                pair.as_ref().map_or_else(
                    || format!("(not named, slice at {at:?})"),
                    ToString::to_string
                ),
                match &end {
                    End::Program(t) =>
                        format!("THE PROGRAM: {}", t.chars().take(300).collect::<String>()),
                    End::Request(t) => format!("its request ({t})"),
                }
            );
            t.ended.push(Ended {
                pair: pair.clone(),
                end,
                slice_at: at,
            });
            drop(t);
            if program_ended && !explore() {
                stop.store(true, Ordering::Relaxed);
                return None;
            }
            pair.map(|p| (p.function, p.k + 1))
        }
    }
}

fn alive_after_wait(pid: u32) -> bool {
    // A request that failed: the program is there unless it is gone within a
    // moment.
    !gone_within(pid, Duration::from_millis(400))
}

/// Runs `serves_problem` and the panic check on a program that is still
/// there; the failure message of a test.
pub fn assert_still_serving(vm: &Vm, pid_before: u32, what: &str) {
    assert_eq!(
        vm.pid(),
        pid_before,
        "{what}: the program was started again"
    );
    if !alive(pid_before) {
        vm.fail(&format!(
            "{what}: expected process {pid_before} to be there"
        ));
    }
    if let Some(problem) = serves_problem(vm) {
        vm.fail(&format!("{what}: {problem}"));
    }
    let panics = panic_lines(vm);
    assert!(panics.is_empty(), "{what}: the log has a panic: {panics:?}");
}
