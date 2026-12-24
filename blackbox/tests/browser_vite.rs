//! CONTRACT.md, "Vite and TypeScript starter". Work outside the npm workspace:
//! only what a Builder commits can reach the second machine.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use blackbox::deploy::{
    Deployed, commit_all, deploy_with_env, git_ok, head, init_repository, status,
};
use blackbox::dev::Dev;
use blackbox::firefox::{self, Firefox, no_wider_than};
use blackbox::local::{Local, dev_json, write_dev_json};
use blackbox::program::{Finished, run_to_exit};
use blackbox::project::{
    CHECK_TIMEOUT, Report, Tree, check_args, lock_version, new_args, read_json, sdk_version,
    tar_member, tarball_path,
};
use blackbox::sessions::{ADA, ada};
use blackbox::tool::{Machine, assert_wrong_command_line};
use blackbox::walks::{
    Site, click_to_another_page, page_json, sign_in_to_dashboard, submit_button_for_user,
};
use serde_json::{Value, json};

const NAME: &str = "reading-room";
const READER: &str = "<b>reader</b>";

fn create(machine: &Machine, dir: &Path) -> Value {
    let mut args = new_args(NAME, Some(dir.to_str().unwrap()));
    args.extend(["--template", "vite"]);
    let empty = machine.root().join("empty-path");
    fs::create_dir_all(&empty).unwrap();
    machine
        .run_with_env(&args, &[("PATH", empty.to_str().unwrap())])
        .ok_json()
}

#[test]
fn vite_is_an_offline_deterministic_opt_in_and_reports_the_locked_workflow() {
    let machine = Machine::new();
    let dir = machine.cwd().join("nested/first");
    let printed = create(&machine, &dir);
    let files = Tree::of(&dir).files();
    assert_eq!(printed["files"], json!(files));
    assert_eq!(printed["name"], NAME);
    let path = Path::new(printed["project"].as_str().unwrap());
    assert!(path.is_absolute());
    assert_eq!(path.canonicalize().unwrap(), dir.canonicalize().unwrap());
    assert_eq!(
        &printed["next"].as_array().unwrap()[..3],
        &[json!("npm ci"), json!("npm test"), json!("npm run build")]
    );
    let other = Machine::new();
    let second = other.cwd().join("empty");
    fs::create_dir(&second).unwrap();
    create(&other, &second);
    assert_eq!(Tree::of(&second).files(), files);
    let mut instructions = String::new();
    for file in files {
        let bytes = fs::read(dir.join(&file)).unwrap();
        assert!(bytes == fs::read(second.join(&file)).unwrap(), "{file}");
        if file.ends_with(".md") {
            instructions.push_str(&String::from_utf8(bytes).unwrap());
            instructions.push('\n');
        }
    }
    for word in [
        "node",
        "npm ci",
        "npm test",
        "npm run build",
        "vibe dev",
        "vibe check",
        "vibe deploy",
        "commit",
        "package-lock.json",
        "public/",
    ] {
        assert!(instructions.to_lowercase().contains(word), "missing {word}");
    }
    let before = Tree::of(&dir);
    machine
        .run(&[
            "new",
            NAME,
            "--template",
            "vite",
            "--directory",
            "nested/first",
            "--json",
        ])
        .json_error(1, "directory-not-empty");
    assert!(before.differences(&Tree::of(&dir)).is_empty());
}

#[test]
fn vite_agent_guidance_fits_in_120_lines_and_points_to_the_browser_build() {
    let machine = Machine::new();
    let dir = machine.cwd().join(NAME);
    create(&machine, &dir);
    let guidance = fs::read_to_string(dir.join("AGENTS.md")).unwrap();
    let lines = guidance.lines().count();
    assert!(lines <= 120, "AGENTS.md has {lines} lines");
    assert!(
        guidance.contains("npm run build")
            || Tree::of(&dir).files().iter().any(|file| {
                file.ends_with(".md")
                    && guidance.contains(file)
                    && fs::read_to_string(dir.join(file))
                        .unwrap()
                        .contains("npm run build")
            }),
        "AGENTS.md must give the browser build command or name the file that does"
    );
}

#[test]
fn vite_pins_direct_registry_dependencies_to_the_lock_and_shared_tools_to_the_workspace() {
    let machine = Machine::new();
    let dir = machine.cwd().join(NAME);
    create(&machine, &dir);
    let package = read_json(&dir, "package.json");
    let lock = read_json(&dir, "package-lock.json");
    let dependencies = package["dependencies"].as_object().unwrap();
    let tools = package["devDependencies"].as_object().unwrap();
    assert!(
        tools.contains_key("vite") || dependencies.contains_key("vite"),
        "missing direct vite dependency"
    );
    for (name, pin) in dependencies.iter().chain(tools) {
        if name == "@vm/sdk" {
            continue;
        }
        let version = lock["packages"][format!("node_modules/{name}")]["version"]
            .as_str()
            .unwrap_or_else(|| panic!("missing locked version for {name}"));
        assert_eq!(pin, version, "expected an exact pin for {name}");
    }
    for name in ["drizzle-orm", "typescript", "drizzle-kit", "esbuild"] {
        let pin = dependencies.get(name).or_else(|| tools.get(name));
        assert_eq!(
            pin,
            Some(&json!(lock_version(name))),
            "workspace pin for {name}"
        );
    }
    let pin = &dependencies["drizzle-orm"];
    assert_eq!(
        &lock["packages"]["node_modules/@vm/sdk"]["peerDependencies"]["drizzle-orm"], pin,
        "the Vite lock's SDK peer must match the project's exact Drizzle pin"
    );
    let archive = dir.join(tarball_path(&sdk_version()));
    let sdk: Value =
        serde_json::from_str(&tar_member(&archive, "package/package.json").unwrap()).unwrap();
    assert_eq!(
        &sdk["peerDependencies"]["drizzle-orm"], pin,
        "the Vite SDK archive must declare the same Drizzle peer as the lock"
    );
}

#[test]
fn an_unknown_template_cannot_silently_create_a_static_project() {
    let machine = Machine::new();
    let before = Tree::of(&machine.cwd());
    assert_wrong_command_line(&machine.run(&["new", NAME, "--template", "vitex"]));
    assert!(before.differences(&Tree::of(&machine.cwd())).is_empty());
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Finished {
    let mut command = Command::new(program);
    command.current_dir(dir).args(args);
    run_to_exit(command, Duration::from_secs(180)).unwrap()
}

fn success(result: &Finished) {
    assert!(
        result.status.is_some_and(|s| s.success()),
        "{}\n{}\n{}",
        result.status_text(),
        result.stdout,
        result.stderr
    );
}

fn checkout(machine: &Machine) -> PathBuf {
    let author = Machine::new();
    let source = author.cwd().join(NAME);
    create(&author, &source);
    init_repository(&source);
    commit_all(&source, "Starter sources");
    let dir = machine.cwd().join("fresh checkout");
    git_ok(
        &machine.cwd(),
        &[
            "clone",
            "--no-local",
            source.to_str().unwrap(),
            dir.to_str().unwrap(),
        ],
    );
    drop(author);
    assert!(!dir.join("node_modules").exists());
    assert!(dir.join(tarball_path(&sdk_version())).is_file());
    let lock = read_json(&dir, "package-lock.json");
    let vite = &lock["packages"]["node_modules/vite"]["version"];
    assert!(vite.is_string());
    success(&run(&dir, "npm", &["ci"]));
    assert_eq!(
        &read_json(&dir, "node_modules/vite/package.json")["version"],
        vite
    );
    assert_eq!(read_json(&dir, "package-lock.json"), lock);
    success(&run(&dir, "npm", &["test"]));
    dir
}

fn rejected(result: &Finished, file: &str, diagnostic: &str) {
    assert!(result.status.is_some_and(|s| !s.success()));
    let output = format!("{}\n{}", result.stdout, result.stderr);
    assert!(
        output
            .lines()
            .any(|l| l.contains(file) && l.contains(diagnostic)),
        "expected {diagnostic} in {file}\n{output}"
    );
}

#[test]
fn npm_test_checks_dom_sources_but_the_sdk_project_cannot_see_browser_globals() {
    let machine = Machine::new();
    let dir = checkout(&machine);
    let server = dir.join("src/index.ts");
    let original = fs::read_to_string(&server).unwrap();
    let tsc = || {
        run(
            &dir,
            "node_modules/.bin/tsc",
            &["--noEmit", "-p", "tsconfig.json"],
        )
    };
    success(&tsc());
    for global in ["window", "document"] {
        fs::write(&server, format!("{original}\nvoid {global};\n")).unwrap();
        let missing = format!("Cannot find name '{global}'");
        rejected(&tsc(), "src/index.ts", &missing);
        rejected(&run(&dir, "npm", &["test"]), "src/index.ts", &missing);
    }
    fs::write(server, original).unwrap();

    // Find a DOM project by its effective compiler options, not by imposing
    // a folder name or tsconfig naming convention on the starter.
    let probe = r#"
      const ts = require('typescript');
      for (const path of process.argv.slice(1)) {
        const config = ts.getParsedCommandLineOfConfigFile(ts.sys.resolvePath(path), {}, {
          ...ts.sys, onUnRecoverableConfigFileDiagnostic() {}
        });
        if (!config || !config.options.lib?.includes('lib.dom.d.ts') && config.options.lib) continue;
        const file = config.fileNames.find(f => !f.endsWith('.d.ts') && /\.tsx?$/.test(f)
          && !f.includes('/node_modules/') && !f.endsWith('/vite.config.ts'));
        if (file) { process.stdout.write(file); break; }
      }
    "#;
    let files = Tree::of_skipping(&dir, &["node_modules", ".git"]).files();
    let mut args = vec!["-e", probe];
    args.extend(
        files
            .iter()
            .map(String::as_str)
            .filter(|f| f.ends_with(".json") && f.contains("tsconfig") && *f != "tsconfig.json"),
    );
    let found = run(&dir, "node", &args);
    let browser = Path::new(found.stdout.trim());
    assert!(
        browser.is_file()
            && browser
                .canonicalize()
                .unwrap()
                .starts_with(dir.canonicalize().unwrap()),
        "{}",
        found.stderr
    );
    let source = fs::read_to_string(browser).unwrap();
    let valid = format!("{source}\nconst probe175: Document = window.document;\nvoid probe175;\n");
    fs::write(browser, &valid).unwrap();
    success(&run(&dir, "npm", &["test"]));
    fs::write(
        browser,
        valid.replace("probe175: Document", "probe175: number"),
    )
    .unwrap();
    success(&tsc());
    rejected(
        &run(&dir, "npm", &["test"]),
        browser.file_name().unwrap().to_str().unwrap(),
        "TS2322",
    );
}

// Firefox need not include the worker's own load in the document's resource
// timings. Observe the native constructor and a real reply on a second visit
// to a copy of the page. The normal visit to / runs the untouched build.
fn add_observer(public: &Path) {
    let html = fs::read_to_string(public.join("index.html")).unwrap();
    let first = html.to_lowercase().find("<script").unwrap();
    let mut observed = html;
    observed.insert_str(first, r#"<script src="/observe.js"></script>"#);
    fs::write(public.join("observe.html"), observed).unwrap();
    fs::write(public.join("observe.js"), WORKER_OBSERVER).unwrap();
}

const WORKER_OBSERVER: &str = r#"const page = location.href === 'about:srcdoc' ? parent : window;
        window.Worker = new Proxy(window.Worker, {
          construct(target, args) {
            const worker = Reflect.construct(target, args);
            const url = new URL(args[0], document.baseURI);
            worker.addEventListener('message', () => {
              if (url.origin === page.location.origin && url.protocol === page.location.protocol)
                page.document.documentElement.dataset.workerReply = url.pathname;
            });
            return worker;
          }
        });"#;

fn assert_page(browser: &mut Firefox, root: &str, user: &str) {
    assert_page_with_observer(browser, root, user, |b| {
        b.navigate(&format!("{root}observe.html"));
    });
}

fn assert_page_with_observer(
    browser: &mut Firefox,
    root: &str,
    user: &str,
    observe: impl FnOnce(&mut Firefox),
) {
    assert_eq!(browser.url(), root);
    browser.wait_for(
        "greeting, lazy module and worker",
        Duration::from_secs(15),
        |b| {
            let text = b.text();
            [user, "Module ready", "Worker ready"]
                .iter()
                .all(|s| text.contains(*s))
                .then_some(())
        },
    );
    no_wider_than(browser, 320).unwrap();
    assert_eq!(
        browser.script(
            r#"return [...document.querySelectorAll('meta[name="viewport" i]')]
               .some(m => /\bwidth\s*=\s*device-width\b/i.test(m.content));"#,
            &[],
        ),
        true
    );
    // Take this observation before the harness asks for the JSON itself.
    let requests = browser.script(
        r#"const resources = performance.getEntriesByType('resource');
           const scripts = resources.map(r => new URL(r.name))
             .filter(u => u.origin === location.origin && /\.m?js$/.test(u.pathname));
           const entry = [...document.scripts].map(s => s.src);
           return {hello: resources.some(r => r.name === location.origin + '/api/hello'),
                   extra: scripts.filter(u => !entry.includes(u.href)).map(u => u.pathname),
                   scripts: [...new Set(scripts.map(u => u.pathname))]};"#,
        &[],
    );
    assert_eq!(requests["hello"], true, "{requests}");
    observe(browser);
    let worker = browser.wait_for("a same-origin worker reply", Duration::from_secs(10), |b| {
        b.script("return document.documentElement.dataset.workerReply;", &[])
            .as_str()
            .map(str::to_owned)
    });
    assert!(
        requests["scripts"].as_array().unwrap().len() >= 2,
        "{requests}"
    );
    assert!(
        requests["extra"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path.as_str() != Some(worker.as_str())),
        "no separate module besides {worker}: {requests}"
    );
    browser.navigate(&format!("{root}api/hello"));
    assert_eq!(browser.status(), Some(200));
    assert_eq!(page_json(browser), json!({"id": user}));
}

#[test]
fn deploy_builds_the_clean_vite_checkout_and_serves_its_lazy_module_and_worker() {
    firefox::required();
    let machine = Machine::new();
    let dir = checkout(&machine);
    let commit = head(&dir);
    assert_eq!(git_ok(&dir, &["ls-files", "--", "public/"]), "");
    assert!(!dir.join("public").exists());
    assert_eq!(status(&dir), "");

    let site = Site::own_tls(&[ada()]);
    let args = site.at.sign_in_args(&["--json"]);
    let (ca, file) = site.ca_env();
    let env = [(ca, file.as_str())];
    site.at.sign_in_tool_with(&machine, ADA, &args, &env);
    let deployed = Deployed::of(&deploy_with_env(
        &machine,
        &dir,
        &["--build-static", "--allow-source-upload"],
        &env,
    ));
    assert_eq!(deployed.git_commit, commit);
    assert_eq!(head(&dir), commit);
    assert_eq!(status(&dir), "");
    assert!(!dir.join("public").exists());

    let mut browser = site.browser(&[NAME]);
    browser.narrow(320);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    let root = site.application(NAME, "/");
    browser.navigate(&root);
    assert_page_with_observer(&mut browser, &root, ADA, |b| {
        // A fresh frame runs the served entry module again with the observer
        // installed first. No observer or built file in the checkout.
        b.script(
            r#"const observer = arguments[0];
               fetch('/').then(r => r.text()).then(html => {
                 const frame = document.createElement('iframe');
                 frame.srcdoc = html.replace(/<script/i, () =>
                   '<script>' + observer + '</script><script');
                 document.body.append(frame);
               });
               return null;"#,
            &[json!(WORKER_OBSERVER)],
        );
    });
}

#[test]
fn the_built_checkout_greets_the_selected_reader_locally_and_the_signed_in_user_after_deploy() {
    firefox::required();
    let local = Local::new();
    let dir = checkout(&local.machine);
    let public = dir.join("public");
    if public.exists() {
        fs::remove_dir_all(&public).unwrap();
    }
    success(&run(&dir, "npm", &["run", "build"]));
    assert!(public.join("index.html").is_file());
    add_observer(&public);
    let mut users = dev_json(&dir);
    users["users"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": READER, "groups": []}));
    write_dev_json(&dir, &users);
    let commit = commit_all(&dir, "Built site and test reader");
    for asset in Tree::of(&public).files() {
        git_ok(
            &dir,
            &["ls-files", "--error-unmatch", &format!("public/{asset}")],
        );
    }
    let built = Tree::of(&public);
    let dev = Dev::start(&local, &dir, NAME);
    let mut browser = Firefox::start(&[]);
    browser.narrow(320);
    let root = format!("http://{NAME}.localhost:{}/", dev.port);
    browser.navigate(&root);
    let choose = submit_button_for_user(&mut browser, READER);
    click_to_another_page(&mut browser, &choose);
    assert_page(&mut browser, &root, READER);
    drop(browser);
    dev.stop("INT").expect_code(0);
    assert!(built.differences(&Tree::of(&public)).is_empty());

    let site = Site::own_tls(&[ada()]);
    let machine = Machine::new();
    let args = site.at.sign_in_args(&["--json"]);
    let (ca, file) = site.ca_env();
    let env = [(ca, file.as_str())];
    site.at.sign_in_tool_with(&machine, ADA, &args, &env);
    Report::passed(&machine.run_into_files(
        &check_args(dir.to_str().unwrap(), &[]),
        &env,
        CHECK_TIMEOUT,
    ));
    assert!(built.differences(&Tree::of(&public)).is_empty());
    let deployed = Deployed::of(&deploy_with_env(
        &machine,
        &dir,
        &["--allow-source-upload"],
        &env,
    ));
    assert_eq!(deployed.body["git_commit"], commit);
    let mut browser = site.browser(&[NAME]);
    browser.narrow(320);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    let root = site.application(NAME, "/");
    browser.navigate(&root);
    assert_page(&mut browser, &root, ADA);
}
