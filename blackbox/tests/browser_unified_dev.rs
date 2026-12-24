//! CONTRACT.md, "Unified frontend development". Each project lives outside
//! the workspace, with only the packages from the generated lockfile.

use std::fs;
use std::io::Write as _;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use blackbox::dev::{Dev, STOP_WAIT, assert_nothing_left, listeners};
use blackbox::firefox::{self, Firefox};
use blackbox::http::{Acceptor, read_head_lossy};
use blackbox::local::{
    BUILDER, Board, DEVOPS, LOCAL_TIMEOUT, Local, OUTSIDER, dev_json, handler, write_dev_json,
};
use blackbox::program::run_to_exit;
use blackbox::project::{
    KillOnDrop, Tree, is_running, kill_all, new_args, pids_in, still_running_after,
};
use blackbox::wait;
use blackbox::walks::{click_to_another_page, submit_button_for_user};
use serde_json::json;

const NAME: &str = "study-hall";
const WAIT: Duration = Duration::from_secs(30);

fn starter(local: &Local) -> PathBuf {
    let dir = local.machine.cwd().join("my project");
    let mut args = new_args(NAME, Some(dir.to_str().unwrap()));
    args.extend(["--template", "vite"]);
    local.machine.run(&args).ok_json();
    let mut npm = Command::new("npm");
    npm.arg("ci").current_dir(&dir);
    let installed = run_to_exit(npm, Duration::from_secs(180)).unwrap();
    assert!(
        installed.status.is_some_and(|s| s.success()),
        "{}",
        installed.stderr
    );
    assert!(!dir.join("public").exists());
    dir
}

fn entry(dir: &Path) -> PathBuf {
    let files = Tree::of_skipping(dir, &["node_modules", ".git", "public", ".vibe"]).files();
    let entries: Vec<_> = files
        .iter()
        .filter(|f| Path::new(f).ends_with("index.html"))
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    dir.join(entries[0])
}

fn start<'a>(local: &'a Local, dir: &Path) -> Dev<'a> {
    let mut dev = Dev::spawn_vite(local, dir, NAME, None);
    dev.wait_until_listening();
    let lines = dev.events("listening");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["url"], dev.url());
    assert_eq!(lines[0]["application"], NAME);
    assert_eq!(lines[0]["port"], dev.port);
    dev
}

#[test]
fn the_unbuilt_starter_runs_its_modules_worker_and_api_as_the_chosen_user() {
    firefox::required();
    let local = Local::new();
    let dir = starter(&local);
    let mut users = dev_json(&dir);
    users["users"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"reader & guest","groups":[]}));
    write_dev_json(&dir, &users);
    let dev = start(&local, &dir);
    let mut browser = Firefox::start(&[]);
    browser.navigate(&dev.url());
    let choose = submit_button_for_user(&mut browser, "reader & guest");
    click_to_another_page(&mut browser, &choose);
    browser.wait_for(
        "starter greeting, lazy import and module worker",
        WAIT,
        |b| {
            let text = b.text();
            ["reader & guest", "Module ready", "Worker ready"]
                .iter()
                .all(|part| text.contains(part))
                .then_some(())
        },
    );
    assert_eq!(browser.url(), dev.url());
    assert_eq!(
        browser.script(
            r#"
        const urls = performance.getEntriesByType('resource').map(r => new URL(r.name));
        return urls.some(u => u.pathname === '/api/hello') &&
          urls.every(u => u.origin === location.origin);
    "#,
            &[]
        ),
        true
    );
    drop(browser);
    dev.stop("INT").expect_code(0);
    assert!(!dir.join("public").exists());
}

// Observe the real socket before deferred module scripts run. Replay the
// actual upgrade, including Vite's query, with one gate changed at a time.
fn upgrade(dev: &Dev, target: &str, host: &str, origin: &str, cookie: &str) -> u16 {
    let mut stream = TcpStream::connect_timeout(&dev.address(), WAIT).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\n{cookie}\
        Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
        Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: vite-hmr\r\n\r\n"
    )
    .unwrap();
    let head = read_head_lossy(&mut stream);
    String::from_utf8_lossy(&head)
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn firefox_accepts_an_edit_in_place_and_only_the_chosen_same_origin_can_upgrade() {
    firefox::required();
    let local = Local::new();
    let dir = starter(&local);
    let html = entry(&dir);
    let module = html.with_file_name("live.ts");
    let source = r#"
        export const message: string = 'first';
        const output = document.querySelector('output')!;
        output.textContent = message;
        if (import.meta.hot) import.meta.hot.accept(next => {
          output.textContent = 'accepted ' + next.message;
        });
    "#;
    fs::write(&module, source).unwrap();
    fs::write(
        html.with_file_name("observe.js"),
        r#"
      window.WebSocket = new Proxy(window.WebSocket, {
        construct(target, args) {
          const socket = Reflect.construct(target, args);
          socket.addEventListener('message', event => {
            if (socket.protocol === 'vite-hmr' && JSON.parse(event.data).type === 'connected')
              document.documentElement.dataset.socket = socket.url;
          });
          return socket;
        }
      });
    "#,
    )
    .unwrap();
    let page = r#"<!doctype html><html><head><script src="/observe.js"></script></head>
      <body><output></output><script type="module" src="/live.ts"></script></body></html>"#;
    fs::write(&html, page).unwrap();
    let mut users = dev_json(&dir);
    users["users"] = json!([{"id": OUTSIDER, "groups": []}]);
    write_dev_json(&dir, &users);
    let dev = start(&local, &dir);
    let mut browser = Firefox::start(&[]);
    browser.navigate(&dev.url());
    let button = submit_button_for_user(&mut browser, OUTSIDER);
    click_to_another_page(&mut browser, &button);
    let url = browser.wait_for("live module and connected Vite socket", WAIT, |b| {
        b.script("return document.querySelector('output')?.textContent === 'first' && document.documentElement.dataset.socket;", &[]).as_str().map(str::to_owned)
    });
    let host = dev.host();
    let origin = dev.browser().origin();
    let target = url
        .strip_prefix(&format!("ws://{host}"))
        .filter(|t| t.starts_with('/'))
        .expect("same origin HMR");
    browser.script(
        "document.documentElement.dataset.unsaved = 'draft'; return null;",
        &[],
    );
    fs::write(module, source.replace("first", "second")).unwrap();
    browser.wait_for("accepted replacement without navigating", WAIT, |b| {
        (b.text().contains("accepted second")).then_some(())
    });
    assert_eq!(
        browser.script("return document.documentElement.dataset.unsaved;", &[]),
        "draft"
    );
    assert_eq!(browser.url(), dev.url());
    let cookie = format!("Cookie: vm_test_user={OUTSIDER}\r\n");
    assert_eq!(upgrade(&dev, target, &host, &origin, &cookie), 101);
    for (name, from, cookies) in [
        (host.as_str(), "http://other.localhost", cookie.as_str()),
        (host.as_str(), "null", &cookie),
        ("other.localhost", &origin, &cookie),
        (&host, &origin, ""),
    ] {
        assert_ne!(upgrade(&dev, target, name, from, cookies), 101);
    }
    fs::write(html, page.replace("<body>", "<body>new document")).unwrap();
    browser.wait_for("automatic HTML reload", WAIT, |b| {
        b.text().contains("new document").then_some(())
    });
    drop(browser);
    dev.stop("TERM").expect_code(0);
}

#[test]
fn api_routes_keep_the_runtime_user_and_grants_even_for_navigation_and_module_paths() {
    let board = Board::named(NAME, "read", "read");
    let local = &board.local;
    let dir = starter(local);
    for file in ["manifest.ts", "vibe.dev.json"] {
        fs::copy(board.dir().join(file), dir.join(file)).unwrap();
    }
    local.pull_ok(&dir, DEVOPS);
    let app = handler(true, false)
        .replace("case \"/me\":", "case \"/api\":")
        .replace("case \"/incidents\":", "case \"/api/incidents.ts\":")
        .replace("case \"/echo\":", "case \"/api/echo\":");
    fs::write(dir.join("src/index.ts"), app).unwrap();
    let dev = start(local, &dir);
    let mut browser = dev.browser();
    browser.choose(BUILDER);
    let me = browser.get("/api?user=outsider");
    me.expect_status(200).request_id();
    assert_eq!(me.json()["id"], BUILDER);
    let data = browser.get("/api/incidents.ts?import");
    assert_eq!(
        data.expect_status(200).json(),
        json!({"user": BUILDER, "incidents":[]})
    );
    browser.choose(OUTSIDER);
    assert_eq!(
        browser.get("/api").json(),
        json!({"id": OUTSIDER, "groups":[]})
    );
    assert_eq!(
        browser.get("/api/incidents.ts").expect_status(403).json()["refusal"]["reason"],
        "no-grant"
    );
    browser.set_cookie("theme", "dark");
    let echo = browser
        .build("POST", "/api/echo?q=1")
        .body("draft")
        .send()
        .json();
    assert_eq!(echo["method"], "POST");
    assert_eq!(echo["body"], "draft");
    assert_eq!(echo["search"], "?q=1");
    assert_eq!(echo["headers"]["cookie"], "theme=dark");
    dev.stop("INT").expect_code(0);
}

#[test]
fn frontend_requests_obey_local_gates_and_cannot_read_private_files_or_proxy_elsewhere() {
    let local = Local::new();
    let dir = starter(&local);
    let html = entry(&dir);
    let root = html.parent().unwrap();
    let id = dev_json(&dir)["users"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let private = local.machine.cwd().join("outside.ts");
    let marker = "PRIVATE_CANARY_177";
    for file in [
        &private,
        &root.join(".hidden.ts"),
        &dir.join("src/private.ts"),
    ] {
        fs::write(file, format!("export default '{marker}';")).unwrap();
    }
    fs::write(root.join("visible.ts"), "export default 'browser-canary';").unwrap();
    let dev = start(&local, &dir);
    let sockets = listeners(dev.port);
    assert!(sockets.iter().any(|s| s.address == "127.0.0.1"));
    assert!(
        sockets
            .iter()
            .all(|s| matches!(s.address.as_str(), "127.0.0.1" | "::1"))
    );
    let mut browser = dev.browser();
    assert_eq!(
        browser.get("/").expect_status(303).header("location"),
        Some("/_vm/test-user?next=/")
    );
    for path in ["/api", "/api/hello", "/visible.ts", "/@vite/client"] {
        dev.request(path).send().expect_status(401);
    }
    browser
        .post_form(
            "/_vm/test-user",
            &[("user", &id)],
            Some("http://other.localhost"),
        )
        .expect_status(403);
    browser.choose(&id);
    browser.get("/_vm/visible.ts").expect_status(404);
    for path in ["/", "/visible.ts", "/@vite/client", "/api/hello"] {
        browser
            .build("GET", path)
            .host("other.localhost")
            .send()
            .expect_status(421);
        browser
            .build("GET", path)
            .host("localhost")
            .send()
            .expect_status(307);
    }
    browser.accept = "*/*".to_owned();
    assert!(
        browser
            .get("/visible.ts")
            .expect_status(200)
            .text()
            .contains("browser-canary")
    );
    fs::write(
        dir.join(".vibe/local/private.ts"),
        format!("export default '{marker}';"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&private, root.join("linked.ts")).unwrap();
    for path in [
        "/.hidden.ts",
        "/%2ehidden.ts?raw",
        "/linked.ts",
        "/linked.ts?raw",
        "/../src/private.ts",
        "/%2e%2e/src/private.ts?raw",
        "/..%2fsrc/private.ts",
        "/.vibe/local/private.ts",
        "/vibe.dev.json",
        "/package.json?import",
        "/package-lock.json",
        "/manifest.ts",
        "/src/index.ts?raw",
        "/src/private.ts",
        &format!("/@fs/{}", private.display()).replace(' ', "%20"),
        &format!("/@fs/{}?raw", root.join("visible.ts").display()).replace(' ', "%20"),
    ] {
        let response = browser.get(path);
        assert!(
            (400..500).contains(&response.status),
            "{path}: {}",
            response.status
        );
        assert!(
            !response.text().contains(marker),
            "{path} leaked file contents"
        );
    }

    let contacted = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&contacted);
    let other = Acceptor::start(move |mut stream| {
        seen.store(true, Ordering::SeqCst);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .ok();
    });
    for prefix in ["http://", "//"] {
        let _ = browser.get(&format!("{prefix}{}/visible.ts", other.address()));
    }
    drop(other);
    assert!(!contacted.load(Ordering::SeqCst));
    dev.stop("TERM").expect_code(0);
}

#[test]
fn broken_or_missing_frontend_never_falls_back_to_or_rewrites_the_static_build() {
    let local = Local::new();
    let dir = starter(&local);
    let html = entry(&dir);
    let public = dir.join("public");
    fs::create_dir(&public).unwrap();
    fs::write(public.join("index.html"), "old static page").unwrap();
    let built = Tree::of(&public);
    let sentinel = dir.join("node_modules/keep-me");
    fs::write(&sentinel, "installed locally").unwrap();
    let lock = fs::read(dir.join("package-lock.json")).unwrap();
    let id = dev_json(&dir)["users"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dev = start(&local, &dir);
    let mut browser = dev.browser();
    browser.choose(&id);
    assert!(
        !browser
            .get("/")
            .expect_status(200)
            .text()
            .contains("old static page")
    );
    dev.stop("TERM").expect_code(0);
    let vite = dir.join("node_modules/vite");
    for (missing, advice) in [
        (&html, &["index.html", "entry"][..]),
        (&vite, &["npm ci", "install"][..]),
    ] {
        let saved = local.machine.cwd().join("saved");
        fs::rename(missing, &saved).unwrap();
        let dev = Dev::spawn_vite(&local, &dir, NAME, None);
        let port = dev.port;
        let failed = dev.wait_end_trying_ports(LOCAL_TIMEOUT);
        let message = failed.json_error(1, "frontend-failed").to_lowercase();
        assert!(
            advice.iter().any(|word| message.contains(word)),
            "{message}"
        );
        assert!(!missing.exists());
        assert_nothing_left(&local, None, port, "frontend failed");
        let plain = Dev::start(&local, &dir, NAME);
        let mut browser = plain.browser();
        browser.choose(&id);
        assert_eq!(
            browser.get("/").expect_status(200).text(),
            "old static page"
        );
        plain.stop("INT").expect_code(0);
        fs::rename(saved, missing).unwrap();
    }
    assert!(built.differences(&Tree::of(&public)).is_empty());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "installed locally");
    assert_eq!(fs::read(dir.join("package-lock.json")).unwrap(), lock);
}

#[test]
fn occupied_port_and_project_are_refused_without_disturbing_the_running_frontend() {
    let local = Local::new();
    let dir = starter(&local);
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    Dev::spawn_vite(&local, &dir, NAME, Some(port))
        .wait_end(LOCAL_TIMEOUT)
        .json_error(1, "port-in-use");
    assert_nothing_left(&local, None, port, "port conflict");
    drop(held);
    let first = start(&local, &dir);
    let second = Dev::spawn_vite(&local, &dir, NAME, None).wait_end_trying_ports(WAIT);
    assert!(
        second
            .json_error(1, "already-running")
            .contains(&first.host())
    );
    let mut browser = first.browser();
    browser.choose(dev_json(&dir)["users"][0]["id"].as_str().unwrap());
    browser.get("/").expect_status(200);
    let port = first.port;
    first.stop("INT").expect_code(0);
    assert_nothing_left(&local, None, port, "after conflict");
}

// Instrument the project's installed package through its public ESM entry.
// This is still real Vite. Its extra child has no stdio tether, ignores TERM
// and has its own finite lifetime even if both the tool and test fail.
fn observe_frontend(dir: &Path, pids: &Path, fail: &Path) {
    let mut resolve = Command::new("node");
    resolve.current_dir(dir).args(["--input-type=module", "-e",
        "import {fileURLToPath} from 'node:url'; console.log(fileURLToPath(import.meta.resolve('vite')))"]);
    let result = run_to_exit(resolve, WAIT).unwrap();
    assert!(
        result.status.is_some_and(|s| s.success()),
        "{}",
        result.stderr
    );
    let file = Path::new(result.stdout.trim()).canonicalize().unwrap();
    assert!(file.starts_with(dir.join("node_modules/vite").canonicalize().unwrap()));
    let mut module = fs::OpenOptions::new().append(true).open(file).unwrap();
    writeln!(
        module,
        r#"
{{
  const fs = await import('node:fs');
  const {{ spawn }} = await import('node:child_process');
  const child = spawn(process.execPath, ['-e', `
    process.on('SIGTERM', () => {{}});
    process.on('SIGINT', () => {{}});
    setTimeout(() => process.exit(0), 180000);
    require('node:fs').writeFileSync(process.argv[1], '${{process.pid}}\\n' + process.pid + '\\n');
  `, {}], {{stdio:'ignore'}});
  child.unref();
  const gate = {};
  if (fs.existsSync(gate)) {{
    for (let i = 0; i < 1500 && fs.readFileSync(gate, 'utf8') === 'wait'; i++)
      await new Promise(resolve => setTimeout(resolve, 20));
    throw new Error('frontend fixture refused startup');
  }}
}}"#,
        json!(pids),
        json!(fail)
    )
    .unwrap();
}

fn assert_no_public_frontend(pid: u32, dev: &Dev) {
    let sockets: Vec<_> = fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .flatten()
        .filter_map(|fd| fs::read_link(fd.path()).ok())
        .collect();
    for file in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(table) = fs::read_to_string(file) else {
            continue;
        };
        for line in table.lines().skip(1) {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields[3] != "0A"
                || !sockets.contains(&PathBuf::from(format!("socket:[{}]", fields[9])))
            {
                continue;
            }
            let (addr, port) = fields[1].split_once(':').unwrap();
            let ip = match addr {
                "0100007F" => "127.0.0.1",
                "00000000000000000000000001000000" => "::1",
                _ => panic!("frontend listens outside loopback: {}", fields[1]),
            };
            let port = u16::from_str_radix(port, 16).unwrap();
            if port == dev.port {
                continue;
            }
            let address = std::net::SocketAddr::new(ip.parse().unwrap(), port);
            for path in ["/", "/@vite/client"] {
                let mut stream = TcpStream::connect_timeout(&address, WAIT).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream.set_write_timeout(Some(WAIT)).unwrap();
                write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nAccept: text/html\r\nConnection: close\r\n\r\n").unwrap();
                let head = read_head_lossy(&mut stream);
                assert!(
                    !head.starts_with(b"HTTP/1.1 200") && !head.starts_with(b"HTTP/1.0 200"),
                    "unguarded frontend on {address}{path}"
                );
            }
        }
    }
}

#[test]
fn startup_failure_signals_and_frontend_death_release_the_tree_address_and_project() {
    let local = Local::new();
    let dir = starter(&local);
    let pids = local.machine.cwd().join("frontend-pids");
    let fail = local.machine.cwd().join("fail-start");
    observe_frontend(&dir, &pids, &fail);
    let _cleanup = KillOnDrop(pids.clone());
    fs::write(&fail, "wait").unwrap();
    let mut failed = Dev::spawn_vite(&local, &dir, NAME, None);
    assert!(wait::eventually(LOCAL_TIMEOUT, || {
        if failed.respawn_if_port_refused() {
            return false;
        }
        failed.has_ended() || pids_in(&pids).len() == 2
    }));
    let port = failed.port;
    let premature = failed.events("listening");
    fs::write(&fail, "fail").unwrap();
    failed
        .wait_end(LOCAL_TIMEOUT)
        .json_error(1, "frontend-failed");
    assert!(premature.is_empty(), "listening before Vite was ready");
    let started = pids_in(&pids);
    assert_eq!(started.len(), 2, "fixture must reach frontend startup");
    assert!(still_running_after(&started, Duration::from_secs(5)).is_empty());
    assert_nothing_left(&local, None, port, "during frontend startup");
    fs::remove_file(fail).unwrap();
    for end in ["INT", "frontend death", "TERM"] {
        fs::remove_file(&pids).unwrap();
        // Reuse both the address and the project after each exit.
        let mut dev = Dev::spawn_vite(&local, &dir, NAME, Some(port));
        dev.wait_until_listening();
        let postgres = dev.postmaster();
        assert!(wait::eventually(WAIT, || pids_in(&pids).len() == 2));
        let tree = pids_in(&pids);
        assert!(tree.iter().all(|&pid| is_running(pid)));
        assert_no_public_frontend(tree[0], &dev);
        if end == "frontend death" {
            kill_all(&tree[..1]);
            let run = dev.wait_end(STOP_WAIT);
            assert!(run.code.is_some_and(|code| code != 0), "{}", run.describe());
        } else {
            dev.stop(end).expect_code(0);
        }
        let left = still_running_after(&tree, Duration::from_secs(5));
        assert!(left.is_empty(), "{end}: frontend processes left: {left:?}");
        assert_nothing_left(&local, Some(&postgres), port, end);
    }
}
