//! How engine processes end, other than by a fault (CONTRACT.md, "Each
//! Application's code runs in a process of its own: The engine process":
//! "Its only parent", "Stopped when idle", "At most 64 at once"; ticket #100,
//! stage 2).
//!
//! - The program stopped (`SIGTERM`, `SIGINT`): every engine process is gone
//!   within 5 seconds of it, and the log has an `application-process-ended`
//!   with `reason` `stopping` for each.
//! - The program killed outright (`SIGKILL`): each engine process ends by
//!   itself within 5 seconds, idle, waiting, or in a loop that never yields.
//! - Idle for 2 minutes: ended with `reason` `idle`, `requests` 0.
//! - The 65th Application asked for ends the engine process idle for longest
//!   (`reason` `room`).
//!
//! Every test begins with a request that is not hostile and the wait for the
//! `application-process-started` record, which fails the test while the
//! engine process is not built; nothing is sent before that that could
//! allocate. One program of this file at a time.
//!
//! Times when green: the stops about 10 seconds each, the kill about 15
//! seconds, **the idle test about 4 minutes** (it waits for 2 minutes of
//! idleness twice, 60 seconds apart; its own end is 4 minutes and 10
//! seconds after its start), the 64 test about a minute and a half.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use blackbox::engine_process::{
    self as engine, Engines, alive, ended_of, engine_of, note_engines, processes_started,
    running_engines, signal, started_of, wait_for_ended, wait_for_started,
};
use blackbox::natives::gone_within;
use blackbox::{User, Vm, VmOptions};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn locked() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn alice() -> User {
    User::new("alice")
}

fn get(vm: &Vm, application: &str, path: &str) {
    vm.request(application, path)
        .as_user(&alice())
        .timeout(Duration::from_secs(30))
        .send()
        .expect_status(200);
}

/// Ends the engine processes it holds when dropped, whatever the test did:
/// a program killed by the test does not end them for it.
struct EndOnDrop(Engines);

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        self.0.end();
    }
}

fn waited(what: &str, within: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let _ = what;
    let until = Instant::now() + within;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---- Its only parent: the program stopped ---------------------------------

fn stopped_by(name: &str) {
    let _lock = locked();
    let vm = Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application("first", "engine-process.js")
            .application("second", "engine-process.js")
            .memory_cap_mib(768),
    );
    get(&vm, "first", "/plain");
    get(&vm, "second", "/plain");
    let first = engine_of(&vm, "first");
    let second = engine_of(&vm, "second");
    let engines = EndOnDrop(note_engines(vm.pid()));
    assert_eq!(engines.0.pids().len(), 2);

    signal(vm.pid(), name);
    assert!(
        gone_within(vm.pid(), Duration::from_secs(15)),
        "expected the program to end after SIG{name} within 15 seconds"
    );
    assert!(
        engines.0.gone_within(Duration::from_secs(5)),
        "expected every engine process to be gone within 5 seconds of the program after SIG{name}; still there: {:?}",
        engines
            .0
            .pids()
            .into_iter()
            .filter(|p| alive(*p))
            .collect::<Vec<_>>()
    );

    // The log says so for each, `stopping`, before the program's own end
    // (the log is read to its end: the program is gone).
    for (application, process) in [("first", first), ("second", second)] {
        let ended = ended_of(&vm, application);
        assert_eq!(
            ended.len(),
            1,
            "expected one `{}` for {application:?}, got {ended:?}",
            engine::ENDED
        );
        assert_eq!(ended[0]["reason"], "stopping", "reason in {}", ended[0]);
        assert_eq!(ended[0]["process"].as_u64(), Some(u64::from(process)));
        assert_eq!(ended[0]["requests"].as_u64(), Some(0));
    }
}

/// Red now: no engine process (the wait for the started record fails).
#[test]
fn when_the_program_is_sent_sigterm_every_engine_process_is_gone_within_5_seconds() {
    stopped_by("TERM");
}

/// Red now: as above.
#[test]
fn when_the_program_is_sent_sigint_every_engine_process_is_gone_within_5_seconds() {
    stopped_by("INT");
}

// ---- Its only parent: the program killed ----------------------------------

/// Red now: no engine process, so the wait for the started records fails.
///
/// One engine process idle, one running a loop that never yields (`/cpu`: the
/// request is held at its CPU limit of 2 seconds, so the program is killed
/// 300 ms after it began), one holding a request that waits 20 seconds.
#[test]
fn when_the_program_is_killed_outright_each_engine_process_ends_by_itself_within_5_seconds() {
    let _lock = locked();
    let mut vm = Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application("idle", "engine-process.js")
            .application("looping", "engine-process.js")
            .application("waiting", "engine-process.js")
            .memory_cap_mib(768),
    );
    // The harness must not end them for the program.
    vm.without_engine_cleanup();
    for application in ["idle", "looping", "waiting"] {
        get(&vm, application, "/plain");
        engine_of(&vm, application);
    }
    let engines = EndOnDrop(note_engines(vm.pid()));
    assert_eq!(engines.0.pids().len(), 3);

    std::thread::scope(|scope| {
        let looping = scope.spawn(|| {
            vm.request("looping", "/cpu")
                .as_user(&alice())
                .timeout(Duration::from_secs(30))
                .try_send()
        });
        let waiting = scope.spawn(|| {
            vm.request("waiting", "/wait?ms=20000")
                .as_user(&alice())
                .timeout(Duration::from_secs(30))
                .try_send()
        });
        // The requests are in the engine processes: a moment (in poll steps).
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        signal(vm.pid(), "KILL");
        assert!(
            gone_within(vm.pid(), Duration::from_secs(5)),
            "expected the program to end after SIGKILL"
        );
        let killed_at = Instant::now();
        let all_gone = engines.0.gone_within(Duration::from_secs(5));
        let took = killed_at.elapsed();
        assert!(
            all_gone,
            "expected each engine process to end by itself within 5 seconds of the program's SIGKILL (idle, in a loop that never yields, and holding a request); still there after {took:?}: {:?}",
            engines
                .0
                .pids()
                .into_iter()
                .filter(|p| alive(*p))
                .collect::<Vec<_>>()
        );
        // The clients of the dead program were let down, not answered.
        drop(looping.join());
        drop(waiting.join());
    });
}

// ---- Stopped when idle ----------------------------------------------------

/// Red now: no engine process, so the wait for the started record fails.
///
/// **Takes about four minutes** when green; given an end of 4 minutes and 10
/// seconds from its start. A first request; 60 seconds later a second (the
/// count of idleness begins again); the process is ended with `reason`
/// `idle`, `requests` 0, no sooner than 1 minute 50 and no later than 2
/// minutes 30 after the second (which also shows it was not ended 2 minutes
/// after the first); the next request starts another process and is
/// answered.
#[test]
fn an_engine_process_with_no_request_for_2_minutes_is_ended_as_idle() {
    let _lock = locked();
    let vm = Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .application("engine", "engine-process.js")
            .memory_cap_mib(768),
    );
    let began = Instant::now();
    get(&vm, "engine", "/plain");
    let pid = engine_of(&vm, "engine");
    let process = u64::from(pid);

    // 60 seconds on, another request: the count begins again.
    while began.elapsed() < Duration::from_secs(60) {
        assert!(
            ended_of(&vm, "engine").is_empty(),
            "expected the engine process not to end within the first minute"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    get(&vm, "engine", "/plain");
    let second = Instant::now();
    assert_eq!(processes_started(&vm, "engine"), vec![process]);

    // No end before 1 minute 50 after the last request; the end by 2
    // minutes 30; whichever is first.
    let end_of_wait = second + Duration::from_secs(150);
    let ended_at = loop {
        if !ended_of(&vm, "engine").is_empty() {
            break Instant::now();
        }
        assert!(
            Instant::now() < end_of_wait,
            "expected an engine process with no request in flight for 2 minutes to be ended within 2 minutes 30 of its last request; none was (test ends at {:?} from its start)",
            began.elapsed()
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let idle_for = ended_at.duration_since(second);
    assert!(
        idle_for >= Duration::from_secs(110),
        "expected the engine process not to be ended before 1 minute 50 of idleness (it is ended at 2 minutes), it was ended after {idle_for:?}"
    );
    let ended = ended_of(&vm, "engine");
    assert_eq!(ended.len(), 1, "expected one end, got {ended:?}");
    assert_eq!(ended[0]["reason"], "idle", "reason in {}", ended[0]);
    assert_eq!(
        ended[0]["requests"].as_u64(),
        Some(0),
        "requests in {}",
        ended[0]
    );
    assert_eq!(ended[0]["process"].as_u64(), Some(process));
    assert!(
        waited("the process to be gone", Duration::from_secs(5), || !alive(
            pid
        )),
        "expected the idle engine process {pid} to be gone"
    );

    // The next request starts another and is answered.
    get(&vm, "engine", "/plain");
    let started = processes_started(&vm, "engine");
    assert_eq!(
        started.len(),
        2,
        "expected another process, got {started:?}"
    );
    assert_ne!(started[1], process);
}

// ---- At most 64 at once ---------------------------------------------------

const MOST: usize = 64;

/// Red now: no engine process, so the wait for the first started record
/// fails.
///
/// 65 Applications each asked once in turn (nothing in flight meanwhile). The
/// rig caps the program and its engine processes at 5,120 MiB. Worst case
/// while red: none (it fails at the first wait for a record, before more
/// than one request). When green: up to 64 idle engine processes, each
/// bounded at 128 MiB by the contract's cost (the measurement decides how
/// much that is in all); the driving session runs this file alone with a
/// larger scope. About a minute and a half; it must finish within the
/// 2 minutes after which the first Application would be idle anyway, but it
/// asserts only rooms, so an idle end first is told apart in its message.
#[test]
fn the_65th_application_asked_for_ends_the_engine_process_idle_for_longest() {
    let _lock = locked();
    let names: Vec<String> = (0..=MOST).map(|n| format!("app-{n:02}")).collect();
    let options = names.iter().fold(
        VmOptions::new().stand_in_sign_in().memory_cap_mib(5120),
        |options, name| options.application(name, "engine-process.js"),
    );
    let vm = Vm::start(&options);

    for (n, name) in names.iter().take(MOST).enumerate() {
        get(&vm, name, "/plain");
        if n == 0 {
            wait_for_started(&vm, name, 1);
        }
        let there = running_engines(&vm).len();
        assert_eq!(
            there,
            n + 1,
            "expected {} engine processes after {} Applications were asked once each, found {there}",
            n + 1,
            n + 1
        );
    }
    assert!(
        ended_of(&vm, &names[0]).is_empty(),
        "expected nothing to end while the 64 are not full (the first Application's process ended before the 65th was asked: the test took too long, or it was ended idle)"
    );

    // The 65th.
    let last = &names[MOST];
    get(&vm, last, "/plain");
    wait_for_started(&vm, last, 1);
    assert!(
        running_engines(&vm).len() <= MOST,
        "expected never more than {MOST} engine processes at once, found {}",
        running_engines(&vm).len()
    );
    let rooms = |vm: &Vm| -> Vec<(String, serde_json::Value)> {
        names
            .iter()
            .flat_map(|name| {
                ended_of(vm, name)
                    .into_iter()
                    .map(|r| (name.clone(), r))
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    let ended = rooms(&vm);
    assert_eq!(
        ended.len(),
        1,
        "expected exactly one `{}` after the 65th Application was asked, got {ended:?}",
        engine::ENDED
    );
    assert_eq!(
        ended[0].0, names[0],
        "expected the first Application's process (idle for longest) to be the one ended"
    );
    assert_eq!(ended[0].1["reason"], "room", "reason in {}", ended[0].1);

    // The first asked again: a new process, and another `room`.
    get(&vm, &names[0], "/plain");
    assert_eq!(
        processes_started(&vm, &names[0]).len(),
        2,
        "expected the first Application to be given a new process"
    );
    assert!(
        running_engines(&vm).len() <= MOST,
        "expected never more than {MOST} engine processes at once, found {}",
        running_engines(&vm).len()
    );
    let ended = rooms(&vm);
    assert_eq!(ended.len(), 2, "expected another `room`, got {ended:?}");
    assert!(
        ended.iter().all(|(_, r)| r["reason"] == "room"),
        "expected every end to be `room`, got {ended:?}"
    );
    assert_eq!(
        ended[1].0, names[1],
        "expected the process idle for longest now (the second Application's) to be ended"
    );
    assert!(started_of(&vm, &names[0]).len() == 2);
    wait_for_ended(&vm, &names[1], 1, Duration::from_secs(5));
}
