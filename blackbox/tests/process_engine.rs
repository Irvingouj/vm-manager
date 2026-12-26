//! The engine process (CONTRACT.md, "Each Application's code runs in a
//! process of its own: The engine process"; ticket #100, stage 2): where an
//! Application's code runs, when its process starts, how many Versions one
//! process serves, and what the process is not given.
//!
//! Nothing of it is built yet: the code runs inside the program, there is no
//! engine process and no `application-process-*` record. Every test here is
//! red until it is, each for the reason in its own comment.
//!
//! Not here (part B): the idle stop, the 64 at once, the program stopped and
//! killed, the local run, the costs.
//!
//! One program of this file at a time, each ended by the rig at 768 MiB. The
//! one hostile request (`/oom`, `new Array(2**27).fill(0)`) is made by the
//! last test only. Worst case while red: it runs in the program itself, which
//! then holds up to the 768 MiB cap before the rig ends it (as in
//! `natives_uncatchable.rs`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use blackbox::admin;
use blackbox::api::version_body;
use blackbox::connection::{SecretKey, put_oidc, setup_credential};
use blackbox::engine_process::{
    self as engine, Needle, command_line_holds, engine_of, engines, environment_holds,
    environment_names, executable_of, open_files, parent_of, processes_started, search_memory,
    signal_engine, started_of, wait_for_ended, wait_for_started,
};
use blackbox::logs::{from_to, go_back};
use blackbox::memory_cap::locked;
use blackbox::people::{alice, installer, owner, wanda};
use blackbox::postgres::Platform;
use blackbox::records::event;
use blackbox::scenario::{RESOURCE, WRITERS, query_sql, resource_body_with_write};
use blackbox::shared_database::SharedDatabase;
use blackbox::sharing::create_unshared;
use blackbox::storage::{FILE_WRITERS, MARKETING, Place, Storage, head, put};
use blackbox::vm::SECRET_KEY_NAME;
use blackbox::wait::eventually;
use blackbox::{Vm, VmOptions, fixture_bundle};
use serde_json::json;

const APP: &str = "engine";
const OTHER: &str = "payroll";
const QUIET: &str = "quiet";

/// The text the fixture holds in its own code (`fixtures/engine-process.js`).
const MARKER: &str = "vm-engine-marker-6e1d0b52a9c47f38";

fn options() -> VmOptions {
    admin::options().memory_cap_mib(768)
}

/// A program with the engine Application, an honest one and one nobody asks
/// for.
fn start() -> Vm {
    Vm::start(
        &options()
            .application(APP, "engine-process.js")
            .application(OTHER, "honest.js")
            .application(QUIET, "honest.js"),
    )
}

/// A program with a key of the test's own (a fresh one for each, so that no
/// byte string of it is anything the program's executable could hold).
fn start_with(key: &SecretKey) -> Vm {
    Vm::start(
        &options()
            .env(SECRET_KEY_NAME, key.expose())
            .application(APP, "engine-process.js"),
    )
}

fn first_request(vm: &Vm) {
    let answered = vm.request(APP, "/plain").as_user(&alice()).send();
    assert_eq!(
        answered.status,
        200,
        "expected a plain request to {APP:?} to be answered `200`, got\n{}",
        answered.describe()
    );
}

/// The password of the platform database, read out of its address.
fn platform_password(platform: &Platform) -> String {
    let url = url::Url::parse(platform.url()).expect("the platform database's address");
    url.password()
        .expect("the platform database's address has a password")
        .to_owned()
}

/// The needles of the installation's key: as the text it was given as (in
/// both encodings of a string) and as the 32 bytes it stands for.
fn key_needles(key: &SecretKey) -> Vec<Needle> {
    let mut needles = Needle::of_text("the installation's key", key.expose());
    let bytes = STANDARD
        .decode(key.expose())
        .expect("the harness's key is base64");
    needles.push(Needle::new(
        "the installation's key (as the bytes it stands for)",
        &bytes,
    ));
    needles
}

// ---- Started when first asked for ---------------------------------------

/// An engine process is started by the first request to its Application or
/// by a Version sent ("Started when first asked for": from "A Version is
/// made only of a bundle that loads" a Version sent starts one too, since
/// its bundle is loaded in it), and by nothing else: not by the start of the
/// program, not by an Application made with no Version, not by a second
/// request.
#[test]
fn an_engine_process_is_started_by_the_first_request_to_its_application_and_by_nothing_else() {
    let _lock = locked();
    let vm = Vm::start(&options());

    assert!(
        vm.records().iter().all(|r| event(r) != engine::STARTED),
        "expected no `{}` record before any Version is sent or request made",
        engine::STARTED
    );
    assert_eq!(
        engines(&vm),
        Vec::<u32>::new(),
        "expected the program to have no engine process before any Version is sent or request made"
    );

    // An Application with no Version: nothing to load, no process.
    let api = vm.api_as(&installer());
    api.create_application(QUIET).expect_status(201);

    // A Version sent starts the Application's process.
    vm.install(APP, &fixture_bundle("engine-process.js"));
    let started = wait_for_started(&vm, APP, 1);
    assert_eq!(
        started.len(),
        1,
        "expected one engine process for {APP:?} after its Version was sent, got {started:?}"
    );
    let pid = engine_of(&vm, APP);
    assert_eq!(
        parent_of(pid),
        Some(vm.pid()),
        "expected the engine process {pid} to be a child of the program"
    );
    assert!(
        executable_of(pid).is_some() && executable_of(pid) == executable_of(vm.pid()),
        "expected the engine process to run the program's own executable"
    );

    // Requests to an Application whose process is running start no other.
    for _ in 0..4 {
        first_request(&vm);
    }
    assert_eq!(
        processes_started(&vm, APP),
        started,
        "expected requests to be served by the process the Version started, with no other started"
    );
    assert!(
        started_of(&vm, QUIET).is_empty(),
        "expected no engine process for an Application with no Version nobody asked for"
    );
    assert_eq!(
        engines(&vm),
        vec![pid],
        "expected exactly one engine process, of the one Application given a Version"
    );

    // Another Application's Version starts one of its own; its request
    // starts no second.
    vm.install(OTHER, &fixture_bundle("honest.js"));
    let other = wait_for_started(&vm, OTHER, 1);
    let honest = vm.request(OTHER, "/hello").as_user(&alice()).send();
    honest.expect_status(200);
    assert_eq!(processes_started(&vm, OTHER), other);
    assert_eq!(other.len(), 1);
    assert_ne!(
        other.first(),
        started.first(),
        "expected each Application to have a process of its own"
    );
    assert_eq!(engines(&vm).len(), 2);
}

/// A request answered before the code is given (not signed in, not shared,
/// disabled, `405`, `413`) starts no process. The installs' Versions start
/// one each, so the test ends `fresh`'s first (`SIGKILL`) and counts the
/// starts from there: the refused requests start none, and the control, one
/// request given to the code, starts exactly one.
#[test]
fn a_request_answered_before_the_code_is_given_starts_no_process() {
    let _lock = locked();
    let vm = Vm::start(
        &options()
            .application("fresh", "engine-process.js")
            .application("frozen", "engine-process.js")
            .application(APP, "engine-process.js"),
    );
    create_unshared(&vm, &owner(), "private", "engine-process.js");
    admin::disable_ok(&vm, "frozen");
    let applications = ["fresh", "private", "frozen"];
    for application in applications {
        wait_for_started(&vm, application, 1);
    }
    // `fresh` with no process: its Version's process ended from outside.
    let fresh = engine_of(&vm, "fresh");
    signal_engine(&vm, fresh, "KILL");
    wait_for_ended(&vm, "fresh", 1, Duration::from_secs(10));
    // Past the 250 ms wait after a first early fall ("An Application that
    // falls again and again"), so that the control is not `503`.
    std::thread::sleep(Duration::from_millis(600));
    let before: Vec<Vec<u64>> = applications
        .iter()
        .map(|a| processes_started(&vm, a))
        .collect();

    // Not signed in.
    let unsigned = vm.request("fresh", "/plain").send();
    assert_ne!(
        unsigned.status, 200,
        "expected a request that is not signed in not to be served"
    );
    // Not shared with this User.
    let unshared = vm.request("private", "/plain").as_user(&alice()).send();
    assert_ne!(
        unshared.status, 200,
        "expected a request to an Application not shared with its User not to be served"
    );
    // Disabled.
    let disabled = vm.request("frozen", "/plain").as_user(&alice()).send();
    assert_ne!(
        disabled.status, 200,
        "expected a request to a disabled Application not to be served"
    );
    // A method the platform does not hand on.
    let method = vm
        .request("fresh", "/plain")
        .method("BREW")
        .as_user(&alice())
        .send();
    assert_eq!(
        method.status,
        405,
        "expected `405` for a method the platform does not hand on, got\n{}",
        method.describe()
    );
    // A body longer than the bound (5 GiB and 64 KiB): never sent, only said.
    let too_long = vm
        .request("fresh", "/plain")
        .method("POST")
        .as_user(&alice())
        .declare_length(5 * 1024 * 1024 * 1024 + 64 * 1024 + 1)
        .try_send();
    match too_long {
        Ok(r) => assert_eq!(
            r.status,
            413,
            "expected `413` for a stated length over the bound, got\n{}",
            r.describe()
        ),
        Err(e) => panic!("expected `413` for a stated length over the bound, got no answer: {e}"),
    }

    let after: Vec<Vec<u64>> = applications
        .iter()
        .map(|a| processes_started(&vm, a))
        .collect();
    assert_eq!(
        before, after,
        "expected no engine process started by a request answered before the code is given"
    );

    // The control: a request given to the code of `fresh`, which has no
    // process, starts exactly one.
    let answered = vm.request("fresh", "/plain").as_user(&alice()).send();
    answered.expect_status(200);
    assert_eq!(
        wait_for_started(&vm, "fresh", 2).len(),
        2,
        "expected the one request given to the code to start one engine process"
    );
}

// ---- One for all its Versions -------------------------------------------

/// Red now: no `application-process-started` record, so `wait_for_started`
/// fails at the first request.
#[test]
fn a_second_version_and_a_go_back_are_served_by_the_same_process() {
    let _lock = locked();
    let vm = start();
    let api = vm.api_as(&installer());

    first_request(&vm);
    let first = wait_for_started(&vm, APP, 1);
    let process = *first.first().expect("one process");

    let second_bundle = format!(
        "{}\n// the second Version\n",
        fixture_bundle("engine-process.js")
    );
    api.send_version_verified(APP, &version_body(&second_bundle))
        .expect_status(201);
    let served = vm.request(APP, "/plain").as_user(&alice()).send();
    served.expect_status(200);
    assert_eq!(
        vm.records_of(&served).request["version"].as_u64(),
        Some(2),
        "expected the second Version to serve the next request"
    );
    assert_eq!(
        processes_started(&vm, APP),
        vec![process],
        "expected the Version sent after the process started to be served by the same process"
    );

    go_back(&api, APP, &from_to(2, Some(1))).expect_status(200);
    let back = vm.request(APP, "/plain").as_user(&alice()).send();
    back.expect_status(200);
    assert_eq!(
        vm.records_of(&back).request["version"].as_u64(),
        Some(1),
        "expected the first Version to serve again after the go-back"
    );
    assert_eq!(
        processes_started(&vm, APP),
        vec![process],
        "expected a go-back to be served by the same process"
    );
    assert!(
        engine::ended_of(&vm, APP).is_empty(),
        "expected no engine process of {APP:?} to end meanwhile"
    );
}

// ---- What it is not given -----------------------------------------------

/// Red now: no engine process, so `engine_of` fails at the start.
#[test]
fn the_engine_process_has_an_empty_environment_and_no_secret_on_its_command_line() {
    let _lock = locked();
    let key = SecretKey::fresh();
    let vm = start_with(&key);
    first_request(&vm);
    let pid = engine_of(&vm, APP);

    let names = environment_names(pid).expect("the environment can be read");
    assert!(
        names.is_empty(),
        "expected the engine process's environment to be empty, it has the variables {names:?}"
    );

    let mut needles = key_needles(&key);
    needles.extend(Needle::of_text(
        "the platform database's password",
        &platform_password(vm.platform()),
    ));
    let on_command_line = command_line_holds(pid, &needles).expect("the command line can be read");
    assert!(
        on_command_line.is_empty(),
        "expected nothing secret on the engine process's command line, found {on_command_line:?}"
    );
    let in_environment = environment_holds(pid, &needles).expect("the environment can be read");
    assert!(
        in_environment.is_empty(),
        "expected nothing secret in the engine process's environment, found {in_environment:?}"
    );
}

/// What the engine process has open: its three standard channels and the
/// descriptors of its own runtime (`anon_inode:`: an event loop's), nothing
/// else (the contract: no file of the program's open but its channels to the
/// program and standard error; no connection to any database, no listening
/// socket, no file under the Storage directory). Fails with what is open.
fn assert_only_its_channels_are_open(pid: u32, folders_that_are_not_its: &[&std::path::Path]) {
    let files = open_files(pid).expect("the open files can be listed");
    let described: Vec<String> = files
        .iter()
        .map(|f| format!("{} -> {}", f.fd, f.target))
        .collect();
    for file in &files {
        assert!(
            !file.is_tcp_socket(),
            "expected the engine process to hold no TCP socket (a connection to a database, a listening socket); it holds {:?}\nall: {described:?}",
            file.target
        );
        if file.is_path() {
            for folder in folders_that_are_not_its {
                assert!(
                    !std::path::Path::new(&file.target).starts_with(folder),
                    "expected the engine process to hold no file under {}; it holds {:?}\nall: {described:?}",
                    folder.display(),
                    file.target
                );
            }
        }
    }
    let others: Vec<&String> = files
        .iter()
        .zip(&described)
        .filter(|(f, _)| f.fd > 2 && !f.target.starts_with("anon_inode:"))
        .map(|(_, d)| d)
        .collect();
    assert!(
        others.is_empty(),
        "expected the engine process to hold only its standard input, output and error (and its own runtime's anon_inode descriptors), it also holds {others:?}"
    );
    assert!(
        files.iter().any(|f| f.fd <= 2),
        "expected the engine process to have its standard channels open, it holds {described:?}"
    );
}

/// Red now: no engine process, so `engine_of` fails at the start.
#[test]
fn the_engine_process_holds_no_open_file_but_its_standard_channels() {
    let _lock = locked();
    let vm = start();
    first_request(&vm);
    let pid = engine_of(&vm, APP);
    assert_only_its_channels_are_open(pid, &[]);
}

/// Red now: no engine process, so the first search has nothing to search.
///
/// While requests that use a database Resource and a Storage Resource are in
/// flight (each is held 15 seconds after its calls), the engine process's
/// environment, command line, open files and memory are searched for the
/// installation's key (as text and as its bytes), the platform database's
/// password, the password of both logins of the registered database and the
/// setup credential; and, by the same search, for a marker of the
/// Application's own code, which must be found (so that the search is known
/// to find what is there).
#[test]
fn nowhere_in_the_engine_process_is_a_secret_while_requests_using_a_database_and_storage_are_in_flight()
 {
    let _lock = locked();
    let key = SecretKey::fresh();
    let place = Place::new("engine");
    let root = place.root();
    let s = Storage::start_on(
        place,
        Some(&root),
        &VmOptions::new()
            .env(SECRET_KEY_NAME, key.expose())
            .memory_cap_mib(768),
    );
    s.register(MARKETING);
    s.grant(MARKETING, FILE_WRITERS, "write");
    let db = SharedDatabase::create();
    s.admin()
        .create_resource(&resource_body_with_write(
            RESOURCE, &db, &db.reader, &db.writer,
        ))
        .expect_status(201);
    s.grant(RESOURCE, WRITERS, "write");
    s.install(
        APP,
        "engine-process.js",
        &[
            (MARKETING, "storage", "write"),
            (RESOURCE, "postgres", "write"),
        ],
    );

    // The setup credential: made beside the program and shown to it once (a
    // refused connection leaves it good).
    let setup = setup_credential(s.vm.platform());
    let shown = put_oidc(&s.vm, Some(setup.expose()), &json!({}));
    assert!(
        shown.status < 500,
        "the harness's own step: showing the setup credential to the program was answered {}",
        shown.status
    );

    let mut needles = key_needles(&key);
    needles.extend(Needle::of_text(
        "the platform database's password",
        &platform_password(s.vm.platform()),
    ));
    needles.extend(Needle::of_text(
        "the registered database's read login's password",
        db.reader.password(),
    ));
    needles.extend(Needle::of_text(
        "the registered database's write login's password",
        db.writer.password(),
    ));
    needles.extend(Needle::of_text("the setup credential", setup.expose()));
    let mut with_marker = needles.clone();
    with_marker.extend(Needle::of_text("the Application's own marker", MARKER));

    let user = wanda().in_groups(&[FILE_WRITERS, WRITERS]);
    let probe_sql = "select 1 as engine_probe_one";
    let answered = AtomicUsize::new(0);
    let calls = json!({
        "calls": [
            put(MARKETING, "engine-probe", "some text", None),
            query_sql(probe_sql),
            head(MARKETING, "engine-probe"),
            query_sql(probe_sql),
        ],
        "pauseMs": 100,
        "holdMs": 15_000,
    });
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let r =
                        s.vm.request(APP, "/calls")
                            .as_user(&user)
                            .method("POST")
                            .json(&calls)
                            .timeout(Duration::from_secs(30))
                            .try_send();
                    answered.fetch_add(1, Ordering::SeqCst);
                    r
                })
            })
            .collect();

        // The requests have made their calls: the database saw the query,
        // the Storage directory the file.
        let pid = engine_of(&s.vm, APP);
        assert!(
            db.wait_until_received(probe_sql, Duration::from_secs(15)),
            "expected the database to receive the Application's query while the requests are in flight"
        );
        assert!(
            eventually(Duration::from_secs(15), || s
                .dir(MARKETING)
                .join("engine-probe")
                .exists()),
            "expected the Application's put to reach the Storage directory while the requests are in flight"
        );

        let names = environment_names(pid).expect("the environment can be read");
        assert!(
            names.is_empty(),
            "expected an empty environment, found the variables {names:?}"
        );
        let in_environment = environment_holds(pid, &needles).expect("the environment can be read");
        assert!(
            in_environment.is_empty(),
            "found in the environment: {in_environment:?}"
        );
        let on_command_line =
            command_line_holds(pid, &needles).expect("the command line can be read");
        assert!(
            on_command_line.is_empty(),
            "found on the command line: {on_command_line:?}"
        );
        assert_only_its_channels_are_open(pid, &[&s.root()]);

        let began = Instant::now();
        let found =
            search_memory(pid, &with_marker).expect("the engine process's memory can be searched");
        let took = began.elapsed();
        assert_eq!(
            answered.load(Ordering::SeqCst),
            0,
            "the harness's own check: the search (took {took:?}) outlasted the requests, which were to be in flight during it"
        );
        assert!(
            found
                .iter()
                .any(|l| l.starts_with("the Application's own marker")),
            "expected the search to find the marker the Application's own code holds in the engine process's memory (it found {found:?}), so that it is known to find what is there"
        );
        let secrets: Vec<&String> = found
            .iter()
            .filter(|l| !l.starts_with("the Application's own marker"))
            .collect();
        assert!(
            secrets.is_empty(),
            "expected no secret in the engine process's memory while requests are in flight, found {secrets:?}"
        );

        for handle in handles {
            let r = handle.join().expect("a request thread");
            let r = r.unwrap_or_else(|e| panic!("a request with calls got no answer: {e}"));
            assert_eq!(
                r.status, 200,
                "expected the request with calls to be answered `200`"
            );
        }
    });
}

// ---- The program's own output -------------------------------------------

/// Red now: the program serves the request itself, so there is no process to
/// end by a fault and no `application-process-ended` record to wait for; and
/// the engine's fatal message, written by the program itself (`# Fatal
/// error ... out of memory` or the rig's own end of it), is not a JSON
/// record.
#[test]
fn the_programs_output_stays_one_json_record_a_line_after_an_engine_process_ended_by_a_fault() {
    let _lock = locked();
    let vm = start();
    first_request(&vm);
    let process = *wait_for_started(&vm, APP, 1).first().expect("one process");

    // `new Array(2**27).fill(0)`: the engine ends its process.
    let lost = vm
        .request(APP, "/oom")
        .as_user(&alice())
        .timeout(Duration::from_secs(30))
        .try_send();
    match lost {
        Ok(r) => assert_eq!(
            r.status,
            500,
            "expected the fixed `500`, got\n{}",
            r.describe()
        ),
        Err(e) => panic!(
            "expected the fixed `500` for the request that ends the process, got no answer: {e}"
        ),
    }
    let ended = wait_for_ended(&vm, APP, 1, Duration::from_secs(10));
    assert_eq!(
        ended.first().map(|r| r["process"].as_u64()),
        Some(Some(process))
    );
    let said = ended
        .first()
        .and_then(|r| r["said"].as_str())
        .unwrap_or_default();
    assert!(
        said.len() <= 4096,
        "expected `said` to be at most 4 KiB, it is {} bytes",
        said.len()
    );

    // What the engine process wrote on its standard error is the program's to
    // keep: nothing of it reached the program's own standard error as it is.
    let lines = vm.lines();
    let not_records: Vec<String> = lines
        .iter()
        .filter(|l| l.record.is_none())
        .map(|l| l.raw.chars().take(160).collect())
        .collect();
    assert!(
        not_records.is_empty(),
        "expected every line of the program's log to be one JSON record, these are not:\n{}",
        not_records.join("\n")
    );
    // And the program goes on writing records.
    let after = vm.request(OTHER, "/hello").as_user(&alice()).send();
    after.expect_status(200);
    assert!(vm.lines().iter().all(|l| l.record.is_some()));
}
