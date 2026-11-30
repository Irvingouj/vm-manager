//! The harness's own real browser (CONTRACT.md, "A real browser in the
//! gate: The browser"): it is found, or every browser test fails in words
//! that say what was looked for and what to do; it starts without a window
//! on a fresh profile of its own; it is ended, with every process it
//! started and its profile's folder, when the test passes, when it fails,
//! and when the test process is killed; and the check that a page is no
//! wider than its window can fail.
//!
//! The checks of a failing or killed test, and of a machine without a
//! browser, run this very test binary again as a child process: a helper
//! test (ignored in the gate, run only so) that holds a browser and fails
//! or waits to be killed, or a browser test with `VIBE_TEST_BROWSER` (and
//! `PATH`) naming no Firefox.
//!
//! Acceptance criteria: "The gate fails with words that say what to
//! install when no browser is found; it never skips the browser tests
//! silently"; "Each browser the tests start is ended by them, also when a
//! test fails; nothing is left running after the gate".

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use blackbox::firefox::{
    self, ENV, Firefox, MIN_VERSION, NO_BROWSER, NOT_ABSOLUTE, Options, Process, Scheme,
    WHAT_TO_DO, belonging_to, no_wider_than, processes_naming,
};
use blackbox::program::{run_to_exit, write_program};
use blackbox::release::Folder;
use blackbox::wait::{self, Probe};

/// Where a helper test writes what it holds ([`Record`]): the profile's
/// folder on the first line, then `main <pid> <start>`, `guardian <pid>
/// <start>`, and `helper <pid> <start>` for each other process the browser
/// had then.
const RECORD: &str = "VIBE_BLACKBOX_BROWSER_RECORD";

/// How long a child run of this binary may take.
const CHILD_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the end of a browser may take once its test is gone.
const GONE_WITHIN: Duration = Duration::from_secs(30);

/// A folder of one test's own (its pretenders, a helper's record), under
/// the temporary folder, removed when dropped: when the test passes, and
/// when it fails or panics (the drop runs as the panic unwinds). Its name
/// (`vm-blackbox-release-browser-check-...`) does not begin with
/// [`firefox::PROFILE_PREFIX`], so it is never taken for a profile left
/// behind.
fn scratch(name: &str) -> Folder {
    let folder = Folder::new(&format!("browser-check-{name}"));
    assert!(
        !folder
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(firefox::PROFILE_PREFIX)),
        "a test's scratch folder must not be named as a profile"
    );
    folder
}

/// This test binary run again for one test, with these environment
/// variables (and `--include-ignored` for a helper).
fn this_binary(test: &str, env: &[(&str, &str)]) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .arg(test)
        .arg("--exact")
        .arg("--include-ignored")
        .arg("--test-threads=1")
        .arg("--nocapture")
        .env_remove(RECORD)
        .envs(env.iter().copied());
    command
}

/// What is known of a browser at one moment: its profile's folder, its
/// main process, its guardian, and the other processes it had then (its
/// helper processes, which come and go by themselves while it runs).
#[derive(Debug)]
struct Record {
    profile: PathBuf,
    main: Process,
    guardian: Process,
    helpers: Vec<Process>,
}

impl Record {
    /// The record of `browser` now.
    fn of(browser: &Firefox) -> Self {
        let main = browser
            .main_process()
            .expect("expected the browser's main process running");
        assert_eq!(
            main.group, main.pid,
            "expected the browser's main process to lead a process group of its own: {main:?}"
        );
        let guardian = browser
            .guardian()
            .expect("expected the browser's guardian running");
        let helpers = browser
            .processes()
            .into_iter()
            .filter(|p| p.pid != main.pid)
            .collect();
        Self {
            profile: browser.profile().to_path_buf(),
            main,
            guardian,
            helpers,
        }
    }

    fn text(&self) -> String {
        let mut text = format!("{}\n", self.profile.display());
        text.push_str(&format!("main {} {}\n", self.main.pid, self.main.started));
        text.push_str(&format!(
            "guardian {} {}\n",
            self.guardian.pid, self.guardian.started
        ));
        for p in &self.helpers {
            text.push_str(&format!("helper {} {}\n", p.pid, p.started));
        }
        text
    }

    /// The record a helper wrote, once it is there whole.
    fn read(path: &Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        let mut lines = text.lines();
        let profile = PathBuf::from(lines.next()?);
        let mut main = None;
        let mut guardian = None;
        let mut helpers = Vec::new();
        for line in lines {
            let mut words = line.split(' ');
            let (Some(kind), Some(pid), Some(started), None) =
                (words.next(), words.next(), words.next(), words.next())
            else {
                panic!("a line of the record that is not `<kind> <pid> <start>`: {line:?}");
            };
            let process = Process {
                pid: pid.parse().unwrap(),
                parent: 0,
                group: 0,
                started: started.parse().unwrap(),
            };
            match kind {
                "main" => main = Some(process),
                "guardian" => guardian = Some(process),
                "helper" => helpers.push(process),
                other => panic!("a line of the record of no kind it has: {other:?}"),
            }
        }
        Some(Self {
            profile,
            main: main.expect("the record names the main process"),
            guardian: guardian.expect("the record names the guardian"),
            helpers,
        })
    }

    /// Fails unless the browser's main process and its guardian both run.
    fn assert_running(&self, context: &str) {
        assert!(
            self.main.runs() && self.guardian.runs(),
            "{context}: expected the browser's main process ({} running: {}) and its guardian ({} running: {}) running",
            self.main.pid,
            self.main.runs(),
            self.guardian.pid,
            self.guardian.runs(),
        );
    }
}

/// Writes the record of `browser` to the file `RECORD` names.
fn write_record(browser: &Firefox) {
    let path = std::env::var_os(RECORD).expect("a helper test is run with its record's path");
    let partial = PathBuf::from(&path).with_extension("partial");
    fs::write(&partial, Record::of(browser).text()).unwrap();
    fs::rename(&partial, &path).unwrap();
}

/// What is left of a browser at one look.
#[derive(Debug, Default, PartialEq, Eq)]
struct Left {
    /// Of the processes recorded (main, guardian, helpers), those that
    /// still run.
    recorded: Vec<u32>,
    /// What belongs to the browser now (its process group and what
    /// descends from its main process), recorded or born after the record.
    belonging: Vec<u32>,
    /// What names its profile now.
    naming: Vec<u32>,
    /// Whether its profile's folder is still there.
    profile: bool,
}

impl Left {
    fn now(record: &Record) -> Self {
        let pids = |processes: Vec<Process>| processes.iter().map(|p| p.pid).collect();
        Self {
            recorded: [record.main, record.guardian]
                .iter()
                .chain(&record.helpers)
                .filter(|p| p.runs())
                .map(|p| p.pid)
                .collect(),
            belonging: pids(belonging_to(&record.main)),
            naming: pids(processes_naming(&record.profile)),
            profile: record.profile.exists(),
        }
    }
}

/// Fails unless, within [`GONE_WITHIN`], nothing of the browser is left:
/// none of the recorded processes runs (its main process, its guardian, its
/// helpers), no process belongs to it (a helper born after the record
/// included), no process names its profile, and the profile's folder is
/// gone.
fn assert_gone(record: &Record, context: &str) {
    let left = wait::poll_until(
        GONE_WITHIN,
        Duration::from_millis(100),
        || Left::now(record),
        |left| *left == Left::default(),
    );
    assert_eq!(
        left,
        Left::default(),
        "{context}: expected nothing of the browser left within {GONE_WITHIN:?} (main process {}, guardian {}, {} helpers recorded, profile {})",
        record.main.pid,
        record.guardian.pid,
        record.helpers.len(),
        record.profile.display(),
    );
}

#[test]
fn a_browser_starts_on_a_fresh_profile_of_its_own_and_opens_no_page_of_its_own() {
    let mut first = Firefox::start_with(&Options::default());
    let mut second = Firefox::start_with(&Options::default());
    assert_ne!(first.profile(), second.profile());
    for browser in [&mut first, &mut second] {
        let found = browser.found();
        assert!(found.major >= MIN_VERSION, "{found:?}");
        let name = browser.profile().file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(firefox::PROFILE_PREFIX), "{name}");
        assert_eq!(
            browser.url(),
            "about:blank",
            "expected no page of the browser's own opened at the start"
        );
        assert!(
            browser.processes().iter().any(|p| p.pid == browser.pid()),
            "expected the browser's main process among its processes"
        );
    }
    first.navigate("data:text/html,<p id=x>hello</p>");
    let x = first.the("#x");
    assert_eq!(first.text_of(&x), "hello");
}

#[test]
fn a_browser_is_ended_with_every_process_it_started_and_its_profile_when_the_test_passes() {
    let mut browser = Firefox::start_with(&Options::default());
    browser.navigate("data:text/html,<p>hello</p>");
    let record = Record::of(&browser);
    assert!(
        !record.helpers.is_empty(),
        "expected the browser's main process and its content processes, got {record:?}"
    );
    record.assert_running("before the drop");
    assert!(!processes_naming(&record.profile).is_empty());
    let began = Instant::now();
    drop(browser);
    eprintln!("ending a browser took {:?}", began.elapsed());
    assert_gone(&record, "after the drop");
}

/// Run only as a child of the next test: holds a browser, writes its
/// record, and fails.
#[test]
#[ignore = "a helper: run as a child process by the harness's own checks"]
fn helper_a_test_that_fails_holding_a_browser() {
    let mut browser = Firefox::start_with(&Options::default());
    browser.navigate("data:text/html,<p>failing</p>");
    write_record(&browser);
    panic!("this helper test fails on purpose, holding a browser");
}

#[test]
fn a_browser_is_ended_with_every_process_and_its_profile_when_the_test_fails() {
    let scratch = scratch("fails");
    let dir = scratch.path();
    let record = dir.join("record");
    let run = run_to_exit(
        this_binary(
            "helper_a_test_that_fails_holding_a_browser",
            &[(RECORD, record.to_str().unwrap())],
        ),
        CHILD_TIMEOUT,
    )
    .unwrap();
    assert!(
        run.status.is_some_and(|s| !s.success()),
        "expected the helper test to fail\n{}\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stderr.contains("fails on purpose") || run.stdout.contains("fails on purpose"),
        "expected it to fail where it means to\n{}\n{}",
        run.stdout,
        run.stderr
    );
    let record = Record::read(&record).expect("the helper's record");
    assert_gone(&record, "after the test failed");
}

/// Run only as a child of the next test: holds a browser, writes its
/// record, and waits to be killed.
#[test]
#[ignore = "a helper: run as a child process by the harness's own checks"]
fn helper_a_test_that_holds_a_browser_until_it_is_killed() {
    let mut browser = Firefox::start_with(&Options::default());
    browser.navigate("data:text/html,<p>waiting</p>");
    write_record(&browser);
    thread::sleep(CHILD_TIMEOUT);
}

#[test]
fn a_browser_is_ended_with_every_process_and_its_profile_when_the_test_process_is_killed() {
    let scratch = scratch("killed");
    let dir = scratch.path();
    let record = dir.join("record");
    let mut child = this_binary(
        "helper_a_test_that_holds_a_browser_until_it_is_killed",
        &[(RECORD, record.to_str().unwrap())],
    )
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
    let held = wait::probe(CHILD_TIMEOUT, Duration::from_millis(50), || {
        if let Some(held) = Record::read(&record) {
            Probe::Done(held)
        } else if matches!(child.try_wait(), Ok(Some(_))) {
            Probe::GiveUp(())
        } else {
            Probe::Again(())
        }
    })
    .unwrap_or_else(|_| {
        drop(child.kill());
        drop(child.wait());
        panic!("expected the helper to hold a browser and write its record");
    });
    // The browser's helper processes come and go by themselves while it
    // runs, so the record's helpers are not asked to run here: its main
    // process and its guardian are. After the kill nothing of the browser
    // may be left, the recorded helpers and any born since included.
    held.assert_running("before the kill");
    eprintln!(
        "before the kill: {} of the {} helpers recorded still run",
        held.helpers.iter().filter(|p| p.runs()).count(),
        held.helpers.len()
    );
    // SIGKILL to the test process alone: none of its code runs afterwards.
    child.kill().unwrap();
    child.wait().unwrap();
    assert_gone(&held, "after the test process was killed");
}

/// A machine without a usable browser: what it is, the environment the
/// browser test is run with, the folder it is run from (`None`: this
/// test's own), and words the failure must hold.
type Case = (
    String,
    Vec<(&'static str, String)>,
    Option<PathBuf>,
    Vec<String>,
);

/// A program at `dir/name` that answers `--version` with `said`.
fn pretender(dir: &Path, name: &str, said: &str) -> PathBuf {
    let path = dir.join(name);
    write_program(&path, format!("#!/bin/sh\necho '{said}'\n").as_bytes()).unwrap();
    path
}

#[test]
fn without_firefox_128_or_later_every_browser_test_fails_saying_what_was_looked_for_and_what_to_do()
{
    let scratch = scratch("none");
    let dir = scratch.path();
    let empty = dir.join("empty-path");
    fs::create_dir_all(&empty).unwrap();
    let missing = dir.join("no-such-firefox");
    let old = pretender(dir, "old-firefox", "Mozilla Firefox 127.0.2");
    let other = pretender(dir, "chromium", "Chromium 140.0.7339.80 built on Debian");
    // A Firefox 128 that is there, reached from the folder the browser
    // test is run from by a relative path: refused all the same.
    let relative_dir = dir.join("relative");
    fs::create_dir_all(relative_dir.join("bin")).unwrap();
    pretender(
        &relative_dir.join("bin"),
        "firefox",
        "Mozilla Firefox 128.0",
    );
    let cases: Vec<Case> = vec![
        (
            "VIBE_TEST_BROWSER names nothing".to_owned(),
            vec![(ENV, missing.display().to_string())],
            None,
            vec![missing.display().to_string()],
        ),
        (
            "VIBE_TEST_BROWSER names a Firefox older than 128".to_owned(),
            vec![(ENV, old.display().to_string())],
            None,
            vec!["127".to_owned()],
        ),
        (
            "VIBE_TEST_BROWSER names a browser that is not Firefox".to_owned(),
            vec![(ENV, other.display().to_string())],
            None,
            vec!["Chromium".to_owned()],
        ),
        (
            "no VIBE_TEST_BROWSER and no firefox on the PATH".to_owned(),
            vec![(ENV, String::new()), ("PATH", empty.display().to_string())],
            None,
            vec!["`firefox` on the PATH".to_owned()],
        ),
        (
            "VIBE_TEST_BROWSER a relative path to a Firefox 128 that is there".to_owned(),
            vec![(ENV, "bin/firefox".to_owned())],
            Some(relative_dir),
            vec![
                format!("{ENV}=bin/firefox"),
                NOT_ABSOLUTE.to_owned(),
                WHAT_TO_DO.to_owned(),
            ],
        ),
    ];
    for (case, env, from, named) in cases {
        let env: Vec<(&str, &str)> = env.iter().map(|(n, v)| (*n, v.as_str())).collect();
        let began = Instant::now();
        let mut command = this_binary(
            "a_browser_starts_on_a_fresh_profile_of_its_own_and_opens_no_page_of_its_own",
            &env,
        );
        if let Some(from) = &from {
            assert!(
                from.join("bin/firefox").is_file(),
                "the relative path must name a program from the folder the test runs in"
            );
            command.current_dir(from);
        }
        let run = run_to_exit(command, CHILD_TIMEOUT).unwrap();
        let output = format!("{}\n{}", run.stdout, run.stderr);
        assert!(
            run.status.is_some_and(|s| !s.success()),
            "{case}: expected the browser test to fail (never to pass or be skipped without a browser)\n{output}"
        );
        assert!(
            output.contains("1 failed")
                && !output.contains("1 passed")
                && !output.contains("1 ignored"),
            "{case}: expected the browser test to fail, not pass or be skipped\n{output}"
        );
        for words in [
            NO_BROWSER,
            "looked for",
            "Install Firefox 128 or later",
            "set VIBE_TEST_BROWSER",
        ]
        .into_iter()
        .chain(named.iter().map(String::as_str))
        {
            assert!(
                output.contains(words),
                "{case}: expected the failure to say {words:?}\n{output}"
            );
        }
        assert!(
            began.elapsed() < Duration::from_secs(30),
            "{case}: expected the failure within seconds, took {:?}",
            began.elapsed()
        );
    }
}

#[test]
fn the_width_check_holds_the_window_to_320_css_pixels_and_fails_for_a_page_wider_than_it() {
    let mut browser = Firefox::start_with(&Options::default());
    browser.navigate(
        "data:text/html,<meta name=viewport content='width=device-width, initial-scale=1'><p>fits</p>",
    );
    let wide_window = no_wider_than(&mut browser, 320);
    assert!(
        wide_window
            .as_ref()
            .is_err_and(|e| e.contains("window.innerWidth")),
        "expected the check to fail while the window is not 320 CSS pixels wide, got {wide_window:?}"
    );
    browser.narrow(320);
    assert_eq!(no_wider_than(&mut browser, 320), Ok(()));
    browser.navigate(
        "data:text/html,<meta name=viewport content='width=device-width, initial-scale=1'><div style='width:400px'>wide</div>",
    );
    let too_wide = no_wider_than(&mut browser, 320);
    eprintln!("the check against a page 400 pixels wide: {too_wide:?}");
    assert!(
        too_wide.as_ref().is_err_and(|e| e.contains("wider")),
        "expected the check to fail for a page wider than its window, got {too_wide:?}"
    );
}

/// A page that says what the browser tells it: the scheme it prefers, the
/// motion, and the colour of its canvas (the `Canvas` colour, as the page's
/// `color-scheme` meta lets the browser choose it).
const SCHEME_PAGE: &str = "data:text/html,<meta name=color-scheme content='light dark'><p>x</p>";

/// What [`SCHEME_PAGE`] says: `[dark matches, light matches, reduced
/// motion matches, the canvas's background colour]`.
fn told(browser: &mut Firefox) -> serde_json::Value {
    browser.navigate(SCHEME_PAGE);
    browser.script(
        "const p = document.createElement('div'); p.style.backgroundColor = 'Canvas'; document.body.appendChild(p); const canvas = getComputedStyle(p).backgroundColor; p.remove(); return [matchMedia('(prefers-color-scheme: dark)').matches, matchMedia('(prefers-color-scheme: light)').matches, matchMedia('(prefers-reduced-motion: reduce)').matches, canvas];",
        &[],
    )
}

#[test]
fn a_browser_set_to_dark_or_to_light_tells_pages_so_and_their_canvas_follows() {
    // (CONTRACT.md, "How the pages look: How it is tested": a walk "in a
    // browser set to light and again in one set to dark"; a walk that
    // measured light twice would be worthless.)
    let mut dark = Firefox::start_with(&Options::default().in_scheme(Scheme::Dark));
    let said = told(&mut dark);
    eprintln!("a browser set to dark: {said}");
    assert_eq!(said[0], true, "dark: prefers-color-scheme: dark matches");
    assert_eq!(said[1], false, "dark: prefers-color-scheme: light does not");
    assert_ne!(
        said[3], "rgb(255, 255, 255)",
        "dark: a page of `color-scheme: light dark` has a dark canvas, not white"
    );
    drop(dark);
    let mut light = Firefox::start_with(&Options::default().in_scheme(Scheme::Light));
    let said = told(&mut light);
    eprintln!("a browser set to light: {said}");
    assert_eq!(
        said[0], false,
        "light: prefers-color-scheme: dark does not match"
    );
    assert_eq!(said[1], true, "light: prefers-color-scheme: light matches");
    assert_eq!(said[3], "rgb(255, 255, 255)", "light: the canvas is white");
}

#[test]
fn a_browser_set_to_reduce_motion_tells_pages_so_and_a_tab_brings_a_focus_that_is_visible() {
    let mut browser = Firefox::start_with(&Options::default().reducing_motion());
    let said = told(&mut browser);
    assert_eq!(
        said[2], true,
        "prefers-reduced-motion: reduce matches: {said}"
    );
    drop(browser);
    let mut browser = Firefox::start_with(&Options::default());
    let said = told(&mut browser);
    assert_eq!(
        said[2], false,
        "without it, prefers-reduced-motion: reduce does not match: {said}"
    );
    browser.navigate(
        "data:text/html,<p>x <a href='about:blank'>a link</a></p><button id=b>b</button>",
    );
    let focused = |browser: &mut Firefox| {
        browser.script(
            "const a = document.activeElement; return [a ? a.localName : null, a ? a.matches(':focus-visible') : null];",
            &[],
        )
    };
    browser.press_key(firefox::TAB);
    let first = focused(&mut browser);
    browser.press_key(firefox::TAB);
    let second = focused(&mut browser);
    eprintln!("the Tab key focused {first} then {second}");
    assert_eq!(
        first,
        serde_json::json!(["a", true]),
        "the first Tab focuses the link, visibly"
    );
    assert_eq!(
        second,
        serde_json::json!(["button", true]),
        "the second Tab focuses the button, visibly"
    );
    // A focus given by a script alone is not what the keyboard gives: the
    // walk of the pages uses the keyboard.
    let scripted = browser.script(
        "document.activeElement.blur(); const a = document.querySelector('a'); a.focus(); return a.matches(':focus-visible');",
        &[],
    );
    eprintln!("a link focused by a script alone matches :focus-visible: {scripted}");
}

#[test]
fn a_browser_reaches_the_names_it_is_given_on_this_machine_and_nothing_else_of_the_network() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let serving = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut head = [0_u8; 4096];
        let n = stream.read(&mut head).unwrap_or(0);
        let body = "<p id=here>reached</p>";
        drop(write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
        String::from_utf8_lossy(&head[..n]).into_owned()
    });
    let mut browser = Firefox::start_with(&Options::reaching(&["auth.vm.test".to_owned()]));
    browser.navigate(&format!("http://auth.vm.test:{port}/"));
    let here = browser.the("#here");
    assert_eq!(browser.text_of(&here), "reached");
    let request = serving.join().unwrap();
    assert!(
        request
            .to_ascii_lowercase()
            .contains(&format!("host: auth.vm.test:{port}")),
        "expected the name answered with this machine's loopback address: {request}"
    );
    // A name it was not given, and an address on the internet, are not
    // reached: they go to the proxy at a port of this machine where nothing
    // listens, and the browser gets no answer from anywhere else.
    for elsewhere in ["http://example.com/", "http://dashboard.vm.test/"] {
        let refused = browser.command(
            "WebDriver:Navigate",
            &serde_json::json!({ "url": elsewhere }),
        );
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.message.contains("about:neterror?e=proxyConnectFailure")),
            "expected {elsewhere} not reached, got {refused:?}"
        );
    }
}

/// A stand-in site in plain HTTP on the loopback address, for a TLS front
/// to stand before: `GET /` is a page with one form posting to `/sent`
/// and a cookie `__Host-probe` (`Secure; HttpOnly; SameSite=Lax`); `POST
/// /sent` is a page saying it arrived. Each answer closes its connection.
/// It serves at most [`STAND_IN_CONNECTIONS`] connections, each read
/// within a time limit, and ends when its owner stops it.
struct StandIn {
    address: std::net::SocketAddr,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    serving: Option<thread::JoinHandle<()>>,
}

const STAND_IN_CONNECTIONS: usize = 32;

impl StandIn {
    fn start() -> Self {
        use std::io::Write;
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopping = std::sync::Arc::clone(&stop);
        let serving = thread::spawn(move || {
            let mut served = 0;
            while served < STAND_IN_CONNECTIONS && !stopping.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                };
                served += 1;
                drop(stream.set_nonblocking(false));
                drop(stream.set_read_timeout(Some(Duration::from_secs(10))));
                let head = blackbox::http::read_head_lossy(&mut stream);
                let text = String::from_utf8_lossy(&head).into_owned();
                let (body, cookie) = if text.starts_with("POST /sent ") {
                    (
                        "<!doctype html><title>sent</title><p id=sent>arrived</p>",
                        "",
                    )
                } else {
                    (
                        "<!doctype html><title>form</title><form method=post action=/sent><input type=hidden name=a value=b><button type=submit id=go>Send</button></form>",
                        "Set-Cookie: __Host-probe=1; Path=/; Secure; HttpOnly; SameSite=Lax\r\n",
                    )
                };
                drop(write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{cookie}Connection: close\r\n\r\n{body}",
                    body.len()
                ));
            }
        });
        Self {
            address,
            stop,
            serving: Some(serving),
        }
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(serving) = self.serving.take() {
            drop(serving.join());
        }
    }
}

/// The name of the stand-in site, one of the installation's domain.
const SITE: &str = "form.vm.test";

#[test]
fn a_browser_not_given_the_authority_refuses_the_front_and_shows_its_own_certificate_error() {
    let stand_in = StandIn::start();
    let authority = blackbox::tls::Authority::new("Harness authority of a browser check");
    let front = blackbox::tls::Front::tls(&authority.issue(&[SITE]), stand_in.address);
    let mut browser = Firefox::start_with(&Options::reaching(&[SITE.to_owned()]));
    let address = format!("https://{SITE}:{}/", front.port());
    let refused = browser.command("WebDriver:Navigate", &serde_json::json!({ "url": address }));
    eprintln!("Marionette answered the navigation with: {refused:?}");
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.error == "insecure certificate"),
        "expected the navigation refused as an insecure certificate, got {refused:?}"
    );
    let document = browser.script("return document.documentURI;", &[]);
    let text = browser.text();
    eprintln!(
        "the page shown: {} (document {document})\n--- its text ---\n{text}\n---",
        browser.url()
    );
    assert!(
        document
            .as_str()
            .is_some_and(|d| d.starts_with("about:certerror")),
        "expected the document shown to be the browser's own certificate error, got {document}"
    );
    let seen = front.connections();
    assert!(
        !seen.is_empty()
            && seen.iter().all(
                |s| s.received_bytes == 0 && s.handshake != blackbox::tls::Handshake::Completed
            ),
        "expected no handshake completed and nothing sent past it: {seen:?}"
    );
    eprintln!("the front saw: {seen:?}");
}

#[test]
fn a_form_of_an_https_page_submitted_by_a_click_arrives_with_the_browsers_origin_and_sec_fetch_headers()
 {
    let stand_in = StandIn::start();
    let authority = blackbox::tls::Authority::new("Harness authority of a browser check");
    let front = blackbox::tls::Front::tls(&authority.issue(&[SITE]), stand_in.address);
    let mut browser = Firefox::start_with(
        &Options::reaching(&[SITE.to_owned()]).trusting(authority.der().as_ref()),
    );
    let origin = format!("https://{SITE}:{}", front.port());
    browser.navigate(&format!("{origin}/"));
    let go = browser.the("#go");
    browser.click(&go);
    browser.wait_for("the page the form led to", Duration::from_secs(30), |f| {
        f.find("#sent")
    });
    let requests = front.requests();
    let posted = requests
        .iter()
        .find(|r| r.line.starts_with("POST /sent "))
        .unwrap_or_else(|| panic!("expected the form's POST through the front: {requests:?}"));
    let header = |name: &str| posted.header_values(name);
    for (name, _) in posted
        .headers
        .iter()
        .filter(|(n, _)| n.to_ascii_lowercase().starts_with("sec-fetch-"))
    {
        eprintln!("the form's request: {name}: {}", header(name).join(", "));
    }
    eprintln!(
        "the form's request: origin: {}",
        header("origin").join(", ")
    );
    let names: Vec<String> = header("cookie")
        .iter()
        .flat_map(|c| {
            c.split(';')
                .map(|p| p.trim().split('=').next().unwrap_or("").to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    eprintln!("cookie names sent: {names:?}");
    assert_eq!(header("origin"), [origin], "{posted:?}");
    assert_eq!(header("sec-fetch-site"), ["same-origin"]);
    assert_eq!(header("sec-fetch-mode"), ["navigate"]);
    assert_eq!(header("sec-fetch-dest"), ["document"]);
    assert_eq!(
        names,
        ["__Host-probe"],
        "expected the Secure cookie sent back"
    );
}
