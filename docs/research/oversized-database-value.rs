//! Replay the measurement in oversized-database-value.log (ticket #55, risk 5):
//! peak memory when a real Application reads one oversized 200 MB database
//! value, separating the platform and its engine process from Postgres.
//!
//! Disposable platform database only; the harness's own Postgres and one
//! fixture Application (`limits.js`, with its own database and first tables)
//! plus another Application (`honest.js`) installed beside it.
//!
//! Run once per fresh test process, under the capped script and with one
//! test thread, after copying this file to blackbox/tests:
//!
//! ```bash
//! set -eu
//! test ! -e blackbox/tests/oversized_database_value.rs
//! cp docs/research/oversized-database-value.rs blackbox/tests/oversized_database_value.rs
//! trap 'rm -f blackbox/tests/oversized_database_value.rs' EXIT
//! CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 nice -n 19 scripts/test-capped.sh oversized_database_value
//! ```
//!
//! The test writes `docs/research/oversized-database-value.log` (relative to
//! `blackbox`, as the other probes do) only after all assertions pass.

use std::collections::HashSet;
use std::fmt::Write;
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use blackbox::VmOptions;
use blackbox::dev::percent_encode;
use blackbox::engine_process::{
    alive, ended_of, engine_of, engines, processes_started, resident_bytes,
};
use blackbox::limits::{APP, Limited, assert_limit_answer, one};
use blackbox::memory_cap::locked;
use blackbox::postgres;
use blackbox::program::vm_binary;
use blackbox::wait;
use blackbox::Response;

/// The rig's cap on the program and its engine processes for this probe.
/// Never raised: the probe must fit, or it fails.
const PROGRAM_CAP_MIB: u64 = 768;

/// The one statement a trial sends: Postgres builds a 200 MiB text value.
const QUERY: &str = "SELECT repeat('x', 209715200)";
const QUERY_BYTES: u64 = 209_715_200;

/// How often the sampler reads the memories while a request runs.
const SAMPLE_EVERY: Duration = Duration::from_millis(10);

/// At most this many processes are walked in the Postgres tree, and at most
/// this many bytes are read from one kernel children file.
const MOST_PROCESSES: usize = 1024;
const CHILDREN_READ_LIMIT: u64 = 64 * 1024;

const MIB: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
struct Tree {
    total: u64,
    max_process: u64,
    processes: usize,
    children: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    platform: u64,
    engine: u64,
    combined: u64,
    tree: Tree,
}

#[derive(Clone, Copy, Debug, Default)]
struct Peaks {
    platform: u64,
    engine: u64,
    combined: u64,
    tree_total: u64,
    tree_max_process: u64,
    tree_processes: usize,
    tree_children: usize,
    samples: u64,
}

impl Peaks {
    fn observe(&mut self, seen: &Sample) {
        self.platform = self.platform.max(seen.platform);
        self.engine = self.engine.max(seen.engine);
        self.combined = self.combined.max(seen.combined);
        self.tree_total = self.tree_total.max(seen.tree.total);
        self.tree_max_process = self.tree_max_process.max(seen.tree.max_process);
        self.tree_processes = self.tree_processes.max(seen.tree.processes);
        self.tree_children = self.tree_children.max(seen.tree.children);
        self.samples += 1;
    }

    fn as_sample(&self) -> Sample {
        Sample {
            platform: self.platform,
            engine: self.engine,
            combined: self.combined,
            tree: Tree {
                total: self.tree_total,
                max_process: self.tree_max_process,
                processes: self.tree_processes,
                children: self.tree_children,
            },
        }
    }
}

struct TrialRow {
    trial: usize,
    baseline: Sample,
    peak: Sample,
    after: Sample,
    duration: Duration,
    status: u16,
    error_kind: String,
    error_limit: String,
    samples: u64,
    followup_rows: u64,
    followup: Duration,
    platform_hwm: u64,
    engine_hwm: u64,
    postmaster_hwm: u64,
}

fn read_bounded(path: &PathBuf) -> String {
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    let _ = file
        .take(CHILDREN_READ_LIMIT)
        .read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn add_children(pid: u32, seen: &mut HashSet<u32>, queue: &mut Vec<u32>) {
    let Ok(threads) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return;
    };
    for thread in threads.filter_map(Result::ok) {
        let text = read_bounded(&thread.path().join("children"));
        for word in text.split_whitespace() {
            if seen.len() >= MOST_PROCESSES {
                return;
            }
            if let Ok(child) = word.parse::<u32>()
                && seen.insert(child)
            {
                queue.push(child);
            }
        }
    }
}

/// The live processes of `postmaster` and its descendants, read from the
/// kernel's per-thread children lists, capped at [`MOST_PROCESSES`].
fn postgres_tree(postmaster: u32) -> Tree {
    let mut seen = HashSet::new();
    let mut queue = Vec::new();
    seen.insert(postmaster);
    queue.push(postmaster);
    while let Some(parent) = queue.pop() {
        if seen.len() >= MOST_PROCESSES {
            break;
        }
        add_children(parent, &mut seen, &mut queue);
    }
    let mut total = 0u64;
    let mut max_process = 0u64;
    let mut processes = 0usize;
    let mut children = 0usize;
    for pid in seen {
        if let Some(bytes) = resident_bytes(pid) {
            total = total.saturating_add(bytes);
            max_process = max_process.max(bytes);
            processes += 1;
            if pid != postmaster {
                children += 1;
            }
        }
    }
    Tree {
        total,
        max_process,
        processes,
        children,
    }
}

fn sample(program: u32, engine: u32, postmaster: u32) -> Sample {
    let platform = resident_bytes(program).unwrap_or(0);
    let engine_bytes = resident_bytes(engine).unwrap_or(0);
    let tree = postgres_tree(postmaster);
    Sample {
        platform,
        engine: engine_bytes,
        combined: platform.saturating_add(engine_bytes),
        tree,
    }
}

fn hwm_bytes(pid: u32) -> Option<u64> {
    let text = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb = text
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    Some(kb.saturating_mul(1024))
}

fn postmaster_pid() -> u32 {
    let root = postgres::shared().root();
    let candidates = [
        root.join("data").join("postmaster.pid"),
        root.join("postmaster.pid"),
    ];
    let path = candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("no postmaster.pid under {}", root.display()));
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let first = text.lines().next().unwrap_or_default().trim();
    let pid = first
        .parse::<u32>()
        .unwrap_or_else(|_| panic!("postmaster.pid first line is not a pid: {first:?}"));
    pid
}

fn command_line(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Runs one `GET` while sampling the program, its engine process and the
/// Postgres tree every [`SAMPLE_EVERY`], and returns an immediate sample
/// taken as soon as the response comes back.
fn run_request(
    h: &Limited,
    program: u32,
    engine: u32,
    postmaster: u32,
    path: &str,
) -> (Response, Duration, Sample, Peaks) {
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut peaks = Peaks::default();
            wait::forever(SAMPLE_EVERY, || {
                let seen = sample(program, engine, postmaster);
                peaks.observe(&seen);
                stop.load(Ordering::Relaxed).then_some(peaks)
            })
        });
        let worked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let started = Instant::now();
            let response = h.get(path);
            let duration = started.elapsed();
            let after = sample(program, engine, postmaster);
            (response, duration, after)
        }));
        stop.store(true, Ordering::Relaxed);
        let peaks = sampler.join().unwrap_or_default();
        match worked {
            Ok((response, duration, after)) => (response, duration, after, peaks),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (MIB as f64)
}

fn write_memory_row(log: &mut String, trial: usize, phase: &str, seen: &Sample) {
    writeln!(
        log,
        "{trial},{phase},{},{},{},{},{},{},{},{:.1},{:.1},{:.1},{:.1},{:.1}",
        seen.platform,
        seen.engine,
        seen.combined,
        seen.tree.total,
        seen.tree.max_process,
        seen.tree.processes,
        seen.tree.children,
        mib(seen.platform),
        mib(seen.engine),
        mib(seen.combined),
        mib(seen.tree.total),
        mib(seen.tree.max_process),
    )
    .unwrap();
}

fn write_request_row(log: &mut String, row: &TrialRow) {
    writeln!(
        log,
        "{},{:.1},{},{},{},{},{},{:.1},{},{},{},{:.1},{:.1}",
        row.trial,
        row.duration.as_secs_f64() * 1000.0,
        row.status,
        row.error_kind,
        row.error_limit,
        row.samples,
        row.followup_rows,
        row.followup.as_secs_f64() * 1000.0,
        row.platform_hwm,
        row.engine_hwm,
        row.postmaster_hwm,
        mib(row.platform_hwm),
        mib(row.engine_hwm),
    )
    .unwrap();
}

#[test]
fn oversized_database_value() {
    let _lock = locked();
    let h = Limited::start_with(&VmOptions::new().memory_cap_mib(PROGRAM_CAP_MIB));
    let program_pid = h.vm().pid();
    assert!(
        alive(program_pid),
        "program process {program_pid} is not alive after start"
    );

    // Warm up the real Application query and make sure its engine process is
    // running before measuring.
    let warm = h.sql("select 1");
    assert_eq!(warm["ok"]["rows"], 1, "warm-up query: {warm}");
    let engine_pid = engine_of(h.vm(), APP);
    assert!(
        alive(engine_pid),
        "engine process {engine_pid} is not alive after warm-up"
    );
    let started = processes_started(h.vm(), APP);
    assert_eq!(
        started,
        vec![u64::from(engine_pid)],
        "expected one engine process started for {APP} before trials"
    );
    let mut initial_engines = engines(h.vm());
    assert!(
        initial_engines.contains(&engine_pid),
        "expected the warmed Application's engine process {engine_pid} among {:?}",
        initial_engines
    );
    initial_engines.sort_unstable();

    let postmaster = postmaster_pid();
    assert!(
        alive(postmaster),
        "Postgres postmaster process {postmaster} is not alive"
    );

    let postgres_version = h
        .own
        .own_database(APP)
        .superuser()
        .value("SHOW server_version")
        .unwrap_or_else(|| "unknown".to_owned());
    let statement_size = one(h.vm(), "statement-size");
    assert_eq!(
        statement_size["value"], 8,
        "expected default statement-size of 8 MiB: {statement_size}"
    );
    assert_eq!(statement_size["unit"], "mebibytes", "{statement_size}");

    let mut rows = Vec::new();
    let path = format!("/sql?sql={}", percent_encode(QUERY));
    for trial in 1..=3 {
        let baseline = sample(program_pid, engine_pid, postmaster);
        let (response, duration, after, peaks) =
            run_request(&h, program_pid, engine_pid, postmaster, &path);
        assert_eq!(
            response.status,
            200,
            "trial {trial}: expected 200 for the oversized statement\n{}",
            response.describe()
        );
        let body = response.json();
        let answer = &body["answer"];
        assert_limit_answer(answer, "bytes");
        assert_eq!(
            answer["error"]["kind"], "limit",
            "trial {trial}: expected error.kind limit: {answer}"
        );
        assert_eq!(
            answer["error"]["limit"], "bytes",
            "trial {trial}: expected error.limit bytes: {answer}"
        );
        assert!(
            peaks.samples > 0,
            "trial {trial}: the sampler took no sample"
        );
        assert!(
            alive(program_pid),
            "trial {trial}: program process {program_pid} ended during the request"
        );
        assert!(
            alive(engine_pid),
            "trial {trial}: engine process {engine_pid} ended during the request"
        );
        assert_eq!(
            engine_of(h.vm(), APP),
            engine_pid,
            "trial {trial}: engine changed after the request"
        );

        let platform_hwm = hwm_bytes(program_pid).unwrap_or(0);
        let engine_hwm = hwm_bytes(engine_pid).unwrap_or(0);
        let postmaster_hwm = hwm_bytes(postmaster).unwrap_or(0);

        let follow_started = Instant::now();
        let follow = h.sql("select 1");
        let followup = follow_started.elapsed();
        let followup_rows = follow["ok"]["rows"].as_u64().unwrap_or(0);
        assert_eq!(
            follow["ok"]["rows"], 1,
            "trial {trial}: follow-up query after the refusal: {follow}"
        );

        rows.push(TrialRow {
            trial,
            baseline,
            peak: peaks.as_sample(),
            after,
            duration,
            status: response.status,
            error_kind: answer["error"]["kind"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            error_limit: answer["error"]["limit"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            samples: peaks.samples,
            followup_rows,
            followup,
            platform_hwm,
            engine_hwm,
            postmaster_hwm,
        });
    }

    let mut engines_after = engines(h.vm());
    engines_after.sort_unstable();
    assert_eq!(
        engines_after, initial_engines,
        "engine processes changed during the trials"
    );
    h.assert_still_served();
    assert!(
        alive(program_pid),
        "program process {program_pid} ended before the final check"
    );
    assert_eq!(
        h.vm().pid(),
        program_pid,
        "program process id changed"
    );
    assert!(
        alive(engine_pid),
        "engine process {engine_pid} ended before the final check"
    );
    let started_after = processes_started(h.vm(), APP);
    assert_eq!(
        started_after,
        vec![u64::from(engine_pid)],
        "expected the same single engine process for {APP}"
    );
    let ended = ended_of(h.vm(), APP);
    assert!(
        ended.is_empty(),
        "expected no engine end records for {APP}: {ended:?}"
    );
    assert_eq!(
        engine_of(h.vm(), APP),
        engine_pid,
        "engine process id changed after the trials"
    );
    assert!(
        engines(h.vm()).contains(&engine_pid),
        "engine process {engine_pid} is no longer among the program's engines"
    );

    let mut log = String::new();
    writeln!(
        log,
        "title=Oversized database value: peak memory during one 200 MiB database value"
    )
    .unwrap();
    writeln!(log, "probe=docs/research/oversized-database-value.rs").unwrap();
    writeln!(
        log,
        "git_describe={}",
        command_line("git", &["describe", "--tags", "--always"]).unwrap_or_else(|| "unknown".to_owned())
    )
    .unwrap();
    writeln!(
        log,
        "git_commit={}",
        command_line("git", &["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned())
    )
    .unwrap();
    writeln!(
        log,
        "date_utc={}",
        command_line("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"]).unwrap_or_else(|| "unknown".to_owned())
    )
    .unwrap();
    writeln!(log, "program_binary={}", vm_binary().display()).unwrap();
    writeln!(log, "postgres_version={postgres_version}").unwrap();
    writeln!(log, "application={APP}").unwrap();
    writeln!(log, "probe_query={QUERY}").unwrap();
    writeln!(log, "query_value_bytes={QUERY_BYTES}").unwrap();
    writeln!(log, "query_value_mib={}", mib(QUERY_BYTES)).unwrap();
    writeln!(
        log,
        "statement_size_limit_mib={}",
        statement_size["value"]
    )
    .unwrap();
    writeln!(
        log,
        "statement_size_limit_unit={}",
        statement_size["unit"].as_str().unwrap_or_default()
    )
    .unwrap();
    writeln!(log, "program_memory_cap_mib={PROGRAM_CAP_MIB}").unwrap();
    writeln!(log, "program_pid={program_pid}").unwrap();
    writeln!(log, "engine_pid={engine_pid}").unwrap();
    writeln!(log, "postgres_postmaster_pid={postmaster}").unwrap();
    writeln!(log, "trials=3").unwrap();
    writeln!(log, "sampler_interval_ms=10").unwrap();
    writeln!(
        log,
        "notes=resident memory is VmRSS+VmSwap read from /proc/<pid>/status; platform+engine is the sum of those two at each sample; postgres tree is the postmaster plus its descendants from /proc/<pid>/task/*/children, capped at {MOST_PROCESSES} processes; postgres_processes counts live processes including the postmaster, postgres_children counts live descendants; MiB = bytes / {MIB}; VmHWM is RSS high-water mark for the whole process life (not per trial), after each request"
    )
    .unwrap();
    writeln!(log).unwrap();

    writeln!(log, "# Memory rows: baseline, sampled peak during the request, immediate after").unwrap();
    writeln!(
        log,
        "trial,phase,platform_bytes,engine_bytes,platform_engine_bytes,postgres_total_bytes,postgres_max_process_bytes,postgres_processes,postgres_children,platform_mib,engine_mib,platform_engine_mib,postgres_total_mib,postgres_max_process_mib"
    )
    .unwrap();
    for row in &rows {
        write_memory_row(&mut log, row.trial, "baseline", &row.baseline);
        write_memory_row(&mut log, row.trial, "peak", &row.peak);
        write_memory_row(&mut log, row.trial, "after", &row.after);
    }
    writeln!(log).unwrap();

    writeln!(log, "# Request rows: one oversized request per trial and its follow-up").unwrap();
    writeln!(
        log,
        "trial,duration_ms,response_status,error_kind,error_limit,peak_samples,followup_rows,followup_ms,platform_hwm_bytes,engine_hwm_bytes,postgres_postmaster_hwm_bytes,platform_hwm_mib,engine_hwm_mib"
    )
    .unwrap();
    for row in &rows {
        write_request_row(&mut log, row);
    }
    writeln!(log).unwrap();

    writeln!(log, "# Final checks").unwrap();
    writeln!(log, "assert_still_served=ok").unwrap();
    writeln!(log, "program_pid_unchanged=true").unwrap();
    writeln!(log, "program_alive=true").unwrap();
    writeln!(log, "engine_pid_unchanged=true").unwrap();
    writeln!(log, "engine_alive=true").unwrap();
    writeln!(
        log,
        "processes_started_for_application={}",
        started_after.len()
    )
    .unwrap();
    writeln!(log, "application_process_ended_records=0").unwrap();

    fs::write("../docs/research/oversized-database-value.log", log).unwrap();
}
