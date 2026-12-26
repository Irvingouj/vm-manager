//! A Version refusal's positions mapping is bounded (CONTRACT.md, "A Version
//! is made only of a bundle that loads: `vibe deploy`"). The project's SDK
//! tooling answers `manifest` and `bundle` normally but its `positions`
//! command starts a child and hangs, so the mapper must time out, leave the
//! load refusal as `load-threw` with null project places, and stop its whole
//! process group.

use std::time::Duration;

use blackbox::deploy::{deploy_args, source_target};
use blackbox::project::{KillOnDrop, check_args, pids_in, still_running_after};
use blackbox::sdk::{TempProject, repository_root};

use super::*;

const BUNDLE_LINE: u64 = 2;
const BUNDLE_COLUMN: u64 = 7;
const REFUSAL_MARKER: &str = "LOAD-REFUSAL-9f2";
const BOUND: Duration = Duration::from_secs(25);

const HANGING_POSITIONS_MAIN: &str = r#"// Written by the black-box rig: the real tooling delegates manifest and
// bundle, while positions records itself and a child and never finishes.
import { appendFileSync } from "node:fs";
import { spawn, spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const pids = __PIDS__;
const [command, ...rest] = process.argv.slice(2);
if (command === "positions") {
  appendFileSync(pids, String(process.pid) + "\n");
  const child = spawn("sleep", ["1000"], { stdio: "ignore" });
  appendFileSync(pids, String(child.pid) + "\n");
  setInterval(() => {}, 1000);
} else {
  const today = path.join(
    path.dirname(fileURLToPath(import.meta.url)),
    "..",
    "tooling-today",
    "main.js",
  );
  const ran = spawnSync(process.execPath, [today, ...process.argv.slice(2)], { stdio: "inherit" });
  process.exit(ran.status ?? 1);
}
"#;

#[test]
fn a_hanging_positions_mapper_times_out_without_replacing_the_load_refusal_and_stops_its_children()
{
    let vm = admin::start();
    let id = {
        let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
        let created = owner.create_application(APP).expect_status(201).json();
        created["application_id"].as_i64().unwrap()
    };
    let project = deploy_project("mapper-positions", APP);
    let pids = project.dir.with_extension("pids");
    let _cleanup = KillOnDrop(pids.clone());
    install_hanging_positions_sdk(&project.dir, &pids);
    commit_all(
        &project.dir,
        "the SDK fixture whose positions command hangs",
    );

    let authorization = Arc::new(OnceLock::new());
    let (paused, reached) = sync_channel(1);
    let (release, resume) = sync_channel(1);
    let trace = StaticRelay {
        authorization: Arc::clone(&authorization),
        pause: Pause::Source,
        paused,
        resume,
    };
    let (proxy, machine, captured) = relay(&vm, Relay::Static(trace));
    let consent = source_target(&machine, &project.dir, None, &[]);
    let credential = machine.kept_credential(&vm);
    assert!(authorization.set(format!("Bearer {credential}")).is_ok());
    let fake = start_refusal_server();
    let fake_address = fake.address();
    let dir = project.dir.to_str().unwrap().to_owned();
    let path = tool_path(&machine);
    let (vm, run) = std::thread::scope(move |scope| {
        let cli = scope.spawn(move || {
            let flags = approved(&consent);
            let args = deploy_args(&dir, &flags);
            let run = machine.run_into_files(&args, &[("PATH", &path)], BOUND);
            drop(proxy);
            run
        });
        reached
            .recv_timeout(BOUND)
            .expect("deploy did not publish source before the Version");
        release.try_send(fake_address).unwrap();
        (vm, cli.join().unwrap())
    });
    drop(fake);

    let events: Vec<Value> = captured.try_iter().collect();
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let current = owner.application(APP);
    assert_eq!(
        current["application_id"], id,
        "the existing Application was replaced"
    );
    assert!(
        current["latest_version"].is_null(),
        "a Version became latest: {current}"
    );
    assert!(
        current["serving_version"].is_null(),
        "a Version is serving: {current}"
    );
    assert!(
        owner.versions(APP).is_empty(),
        "a Version was stored: {events:?}"
    );
    assert_eq!(
        events.len(),
        2,
        "expected only the source publication and the refused Version: {events:?}"
    );
    assert_eq!(events[0]["method"], "POST", "{events:?}");
    assert_eq!(events[0]["path"], SOURCE, "{events:?}");
    assert_eq!(events[0]["status"], 201, "{events:?}");
    assert_eq!(events[1]["method"], "POST", "{events:?}");
    assert_eq!(events[1]["path"], VERSIONS, "{events:?}");
    assert_eq!(events[1]["status"], 422, "{events:?}");
    assert_eq!(events[1]["id"], id, "{events:?}");

    let started = pids_in(&pids);
    assert!(
        started.len() >= 2 && started[0] != started[1],
        "expected the positions process and its child to record themselves, found {started:?}\n{}",
        run.describe()
    );

    let message = run.json_error(1, "load-threw");
    let body = run.json();
    let error = &body["error"];
    for member in ["file", "line", "column"] {
        assert!(
            error[member].is_null(),
            "`{member}` must be null when mapping times out: {error}"
        );
    }
    assert_eq!(error["bundle_line"], BUNDLE_LINE, "{error}");
    assert_eq!(error["bundle_column"], BUNDLE_COLUMN, "{error}");
    let stack = error["error"].as_str().unwrap_or_default();
    assert!(stack.contains(REFUSAL_MARKER), "{error}");
    assert!(
        stack.contains(&format!("<anonymous>:{BUNDLE_LINE}:{BUNDLE_COLUMN}")),
        "expected the bundle place in the stack: {error}"
    );
    assert_eq!(
        error["printed"],
        json!([{"level":"log","message":"BEFORE-LOAD-REFUSAL"}]),
        "{error}"
    );
    assert!(message.contains(REFUSAL_MARKER), "{message:?}");
    assert!(message.to_lowercase().contains("bundle"), "{message:?}");

    let left = still_running_after(&started, Duration::from_secs(2));
    assert!(
        left.is_empty(),
        "the positions mapper or its child still runs after the deploy returned: {left:?}"
    );
}

#[test]
fn local_check_keeps_its_own_timeout_when_load_position_mapping_hangs() {
    let vm = admin::start();
    let machine = signed_in(&vm);
    let (project, pids) = throwing_load_project("mapper-check-timeout", "checked-load");
    let _cleanup = KillOnDrop(pids.clone());
    let dir = project.dir.to_str().unwrap();
    let run = machine.run_into_files(&check_args(dir, &["--timeout", "12"]), &[], BOUND);
    let started = pids_in(&pids);
    assert!(
        started.len() >= 2 && started[0] != started[1],
        "expected the positions process and its child to record themselves, found {started:?}\n{}",
        run.describe()
    );
    let left = still_running_after(&started, Duration::from_secs(2));
    assert!(
        left.is_empty(),
        "the positions mapper or its child still runs after the check ended: {left:?}"
    );
    drop(fs::remove_file(&pids));
    let message = run.json_error(1, "check-timed-out");
    assert!(
        message.to_lowercase().contains("load"),
        "expected the message to name the load check: {message:?}"
    );
    assert!(
        run.elapsed >= Duration::from_secs(11) && run.elapsed < BOUND,
        "expected the check to end at its own 12 s timeout, took {:?}",
        run.elapsed
    );
}

#[test]
fn deploy_preparation_keeps_its_own_timeout_when_local_load_position_mapping_hangs() {
    let vm = admin::start();
    let machine = signed_in(&vm);
    let (project, pids) =
        throwing_load_project("mapper-deploy-preparation-timeout", "prepared-load");
    let _cleanup = KillOnDrop(pids.clone());
    let dir = project.dir.to_str().unwrap();
    let path = tool_path(&machine);
    let run = machine.run_into_files(
        &deploy_args(dir, &["--timeout", "12"]),
        &[("PATH", &path)],
        BOUND,
    );
    let started = pids_in(&pids);
    assert!(
        started.len() >= 2 && started[0] != started[1],
        "expected the positions process and its child to record themselves, found {started:?}\n{}",
        run.describe()
    );
    let left = still_running_after(&started, Duration::from_secs(2));
    assert!(
        left.is_empty(),
        "the positions mapper or its child still runs after the deploy ended: {left:?}"
    );
    drop(fs::remove_file(&pids));
    run.json_error(1, "deploy-timed-out");
    assert!(
        run.elapsed >= Duration::from_secs(11) && run.elapsed < BOUND,
        "expected the deploy to end at its own 12 s timeout, took {:?}",
        run.elapsed
    );
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    assert_eq!(
        owner.get_application("prepared-load").status,
        404,
        "a timed-out preparation sent or created something"
    );
}

fn throwing_load_project(label: &str, name: &str) -> (TempProject, std::path::PathBuf) {
    let project = deploy_project(label, name);
    let pids = project.dir.with_extension("pids");
    install_hanging_positions_sdk(&project.dir, &pids);
    project.write(
        "src/index.ts",
        &blackbox::load::index_with_top_level("throw new Error(\"LOCAL-LOAD-BOOM\");\n"),
    );
    commit_all(&project.dir, "a project whose local load throws");
    (project, pids)
}

fn install_hanging_positions_sdk(dir: &Path, pids: &Path) {
    let sdk = repository_root().join("sdk");
    let package_text = fs::read_to_string(sdk.join("package.json")).unwrap();
    let package: Value = serde_json::from_str(&package_text).unwrap();
    let files: Vec<String> = package["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|file| file.as_str().map(str::to_owned))
        .collect();
    let into = dir.join("node_modules/@vm/sdk");
    fs::create_dir_all(&into).unwrap();
    fs::write(into.join("package.json"), &package_text).unwrap();
    for file in files {
        let from = sdk.join(&file);
        let to = into.join(&file);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::copy(&from, &to).unwrap();
        if let Some(rest) = file.strip_prefix("tooling/") {
            let today = into.join("tooling-today").join(rest);
            if let Some(parent) = today.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::copy(&from, &today).unwrap();
        }
    }
    let quoted = serde_json::to_string(&pids.to_string_lossy()).unwrap();
    fs::write(
        into.join("tooling/main.js"),
        HANGING_POSITIONS_MAIN.replace("__PIDS__", &quoted),
    )
    .unwrap();
}

fn start_refusal_server() -> Acceptor {
    Acceptor::start(|mut client| {
        client.set_read_timeout(Some(WAIT)).unwrap();
        client.set_write_timeout(Some(WAIT)).unwrap();
        let bytes = read_head_lossy(&mut client);
        let start = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let incoming = requests(&bytes[..start]).remove(0);
        let mut words = incoming.line.split_whitespace();
        let method = words.next().unwrap_or("");
        let path = words.next().unwrap_or("");
        let mut length = 0_usize;
        for (name, value) in incoming.headers {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.parse().unwrap_or(0);
            }
        }
        let mut body = vec![0_u8; length];
        (&bytes[start..])
            .chain(&mut client)
            .read_exact(&mut body)
            .unwrap();
        let submission: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let (status, answer) =
            if method == "POST" && path == VERSIONS && submission["bundle"].is_string() {
                ("422 Unprocessable Content", refusal_body())
            } else {
                (
                    "404 Not Found",
                    json!({"error":{"reason":"not-found","message":"not found"}}).to_string(),
                )
            };
        write!(
            client,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            answer.len()
        )
        .unwrap();
        client.write_all(answer.as_bytes()).unwrap();
    })
}

fn refusal_body() -> String {
    json!({
        "error": {
            "reason": "load-threw",
            "message": format!("The Application's bundle did not load ({REFUSAL_MARKER})."),
            "error": format!(
                "Error: {REFUSAL_MARKER}\n    at <anonymous>:{BUNDLE_LINE}:{BUNDLE_COLUMN}\n    at start (platform code)"
            ),
            "line": BUNDLE_LINE,
            "column": BUNDLE_COLUMN,
            "printed": [{"level":"log","message":"BEFORE-LOAD-REFUSAL"}],
        }
    })
    .to_string()
}
