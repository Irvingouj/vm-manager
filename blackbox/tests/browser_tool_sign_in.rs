//! The tool's sign-in, both ways, with the page walked in a real browser
//! over HTTPS, the tool reaching the installation over HTTPS with
//! `VIBE_CA_FILE` (CONTRACT.md, "The tool reaches an installation over
//! HTTPS"; "A real browser in the gate: What it walks", 6; "The tool
//! signs in through the browser, and OIDC is connected from the tool:
//! Signing the tool in").
//!
//! Acceptance criteria: "In a real browser, as tests of the gate: ... the
//! confirmation page of the tool's sign-in". The signed-in machine then
//! deploys, clones and pushes its Application over HTTPS using only its
//! saved sign-in and `VIBE_CA_FILE`.

use std::fs;
use std::time::Duration;

use blackbox::deploy::{
    AUTHOR, AUTHOR_EMAIL, DEPLOY_TIMEOUT, Deployed, commit_all, deploy_approved_with_env, git_ok,
    head, init_repository, source_flags, source_target, tool_path,
};
use blackbox::firefox::{self, Firefox};
use blackbox::project::new_project_in_repository;
use blackbox::sessions::ADA;
use blackbox::tool::{Machine, Running};
use blackbox::tool_sign_ins::{
    BrowserCommand, OPEN_TIMEOUT, check_code_in, check_code_of, tool_address_in,
};
use blackbox::wait;
use blackbox::walks::{Site, choose_at_provider, click_to_another_page, on_site, site};
use url::Url;

/// Starts `vibe sign-in` reaching the installation over HTTPS (`--domain`,
/// `--resolve`, `--port` of the front, `VIBE_CA_FILE` naming its
/// authority), with these more arguments and environment variables.
fn spawn_sign_in(site: &Site, machine: &Machine, more: &[&str], env: &[(&str, &str)]) -> Running {
    let mut args = vec!["sign-in".to_owned()];
    args.extend(site.place());
    args.extend(more.iter().map(|a| (*a).to_owned()));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (ca_name, ca_value) = site.ca_env();
    let mut all: Vec<(&str, &str)> = vec![(ca_name, ca_value.as_str())];
    all.extend_from_slice(env);
    machine.spawn_into_files(&machine.cwd(), &refs, &all)
}

/// `vibe whoami --json` through the front, as the tool reaches it.
fn whoami(site: &Site, machine: &Machine) -> blackbox::tool::Run {
    let (ca_name, ca_value) = site.ca_env();
    machine.run_with_env(&["whoami", "--json"], &[(ca_name, ca_value.as_str())])
}

/// The address and the check code `vibe sign-in --no-browser` wrote on
/// standard error, waited for.
fn shown_address_and_code(site: &Site, running: &Running) -> (Url, String) {
    wait::within(OPEN_TIMEOUT, Duration::from_millis(50), || {
        let stderr = running.stderr_so_far();
        tool_address_in(&stderr, &site.origin("auth"))
            .zip(check_code_in(&stderr))
            .ok_or(())
    })
    .unwrap_or_else(|()| {
        panic!(
            "expected `vibe sign-in --no-browser` to show an address and a check code within {OPEN_TIMEOUT:?}"
        )
    })
}

/// Opens the tool's address in the browser and goes through the provider
/// as Ada, to the page that asks.
fn to_the_page(browser: &mut Firefox, site: &Site, address: &Url) {
    assert_eq!(
        address.scheme(),
        "https",
        "expected the tool to give an https address: {address}"
    );
    browser.navigate(address.as_str());
    choose_at_provider(browser, site.provider(), ADA);
    browser.wait_for_page("the page of the tool's sign-in", |u| {
        on_site(u, site, "auth")
    });
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the page that asks\n{}",
        browser.describe()
    );
}

/// The page's confirming button (`answer` = `confirm`).
fn confirm_button(browser: &mut Firefox) -> blackbox::firefox::Element {
    browser.the("form button[name=\"answer\"][value=\"confirm\"], form input[type=\"submit\"][name=\"answer\"][value=\"confirm\"]")
}

fn wait_end(running: Running) -> blackbox::tool::Run {
    running.wait(Duration::from_secs(60))
}

/// Signs `machine` in to the tool as Ada through the real Firefox, using
/// the check code `vibe sign-in --no-browser` shows, and returns what the
/// tool printed.
fn sign_in_with_check_code(site: &Site, machine: &Machine) -> serde_json::Value {
    let running = spawn_sign_in(site, machine, &["--no-browser", "--json"], &[]);
    let (address, code) = shown_address_and_code(site, &running);
    let mut browser = site.browser(&[]);
    to_the_page(&mut browser, site, &address);
    let input = browser.the("form input[name=\"code\"]");
    browser.type_into(&input, &code);
    let confirm = confirm_button(&mut browser);
    click_to_another_page(&mut browser, &confirm);
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the confirmation taken\n{}",
        browser.describe()
    );
    assert!(
        browser.find("form input[name=\"code\"]").is_none(),
        "expected a page saying it is done, not the form again\n{}",
        browser.describe()
    );
    wait_end(running).ok_json()
}

#[test]
fn without_a_browser_the_check_code_typed_into_the_page_signs_the_tool_in() {
    firefox::required();
    let site = site();
    let machine = Machine::new();
    let printed = sign_in_with_check_code(&site, &machine);
    assert_eq!(printed["user"], ADA, "{}", printed);
    let who = whoami(&site, &machine).ok_json();
    assert_eq!(who["user"], ADA, "expected `vibe whoami` to say Ada: {who}");
}

#[test]
fn a_signed_in_builder_clones_and_pushes_her_application_over_https() {
    firefox::required();
    assert_ne!(AUTHOR, ADA);
    let site = site();
    let machine = Machine::new();
    let printed = sign_in_with_check_code(&site, &machine);
    assert_eq!(printed["user"], ADA, "{}", printed);
    let who = whoami(&site, &machine).ok_json();
    assert_eq!(who["user"], ADA, "expected `vibe whoami` to say Ada: {who}");

    let app = "https-source";
    let (ca_name, ca_value) = site.ca_env();
    let env = [
        (ca_name, ca_value.as_str()),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ];
    let path = tool_path(&machine);
    let run = |args: &[&str]| {
        let mut all = vec![("PATH", path.as_str())];
        all.extend_from_slice(&env);
        machine.run_into_files(args, &all, DEPLOY_TIMEOUT)
    };
    let pushes = || run(&["pushes", app, "--json"]).ok_json();
    let front = site.front.as_ref().expect("the site has a TLS front");
    let before = front.settled().len();

    let project = new_project_in_repository(&machine, app);
    init_repository(&project.dir);
    let first = commit_all(&project.dir, "First version");
    assert_eq!(
        git_ok(&project.dir, &["show", "-s", "--format=%an:%cn", "HEAD"]).trim(),
        format!("{AUTHOR}:{AUTHOR}")
    );
    assert_eq!(
        git_ok(&project.dir, &["show", "-s", "--format=%ae:%ce", "HEAD"]).trim(),
        format!("{AUTHOR_EMAIL}:{AUTHOR_EMAIL}")
    );
    let deployed = Deployed::of(&deploy_approved_with_env(&machine, &project.dir, &[], &env));
    assert_eq!(deployed.application, app);
    assert_eq!(deployed.git_commit, first);

    let checkout = machine.cwd().join("checkout");
    let cloned = run(&["clone", app, checkout.to_str().unwrap(), "--json"]).ok_json();
    assert_eq!(cloned["application"], app);
    assert_eq!(cloned["git_commit"], first);
    assert_eq!(head(&checkout), first);
    assert_eq!(
        fs::read_to_string(checkout.join("src/index.ts")).unwrap(),
        fs::read_to_string(project.dir.join("src/index.ts")).unwrap()
    );

    let note = "Pushed over HTTPS from the signed-in tool\n";
    fs::write(checkout.join("push-note.txt"), note).unwrap();
    let second = commit_all(&checkout, "Publish a note");
    assert_eq!(head(&checkout), second);
    assert_eq!(
        git_ok(&checkout, &["show", "-s", "--format=%an:%cn", "HEAD"]).trim(),
        format!("{AUTHOR}:{AUTHOR}")
    );
    assert_eq!(
        git_ok(&checkout, &["show", "-s", "--format=%ae:%ce", "HEAD"]).trim(),
        format!("{AUTHOR_EMAIL}:{AUTHOR_EMAIL}")
    );
    let confirmation = source_target(&machine, &checkout, Some(app), &env);
    let base_push = [
        "push",
        app,
        "--project",
        checkout.to_str().unwrap(),
        "--json",
    ];
    let assert_consent_required = |args: &[&str]| {
        let refused = run(args);
        refused.json_error(3, "source-upload-confirmation-required");
        let body = refused.json();
        assert_eq!(
            body["error"]["confirmation"].as_str(),
            Some(confirmation.as_str()),
            "expected the refusal to return the current preview confirmation\n{}",
            refused.describe()
        );
    };
    assert_consent_required(&base_push);
    let mut allow_only = base_push.to_vec();
    allow_only.push("--allow-source-upload");
    assert_consent_required(&allow_only);
    let mut confirm_only = base_push.to_vec();
    confirm_only.push("--confirm-source");
    confirm_only.push(confirmation.as_str());
    assert_consent_required(&confirm_only);

    let still_first = pushes();
    assert_eq!(still_first["application"], app);
    let rows = still_first["pushes"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{still_first}");
    assert_eq!(rows[0]["git_commit"], first, "{still_first}");
    assert_eq!(rows[0]["pushed_by"], ADA, "{still_first}");
    let refused_checkout = machine.cwd().join("still-first");
    let refused_clone_args = ["clone", app, refused_checkout.to_str().unwrap(), "--json"];
    let refused_clone = run(&refused_clone_args).ok_json();
    assert_eq!(refused_clone["git_commit"], first);
    assert_eq!(head(&refused_checkout), first);
    assert!(!refused_checkout.join("push-note.txt").exists());

    let mut approved_push = base_push.to_vec();
    approved_push.extend_from_slice(&source_flags(&confirmation));
    let pushed = run(&approved_push).ok_json();
    assert_eq!(pushed["application"], app);
    assert_eq!(pushed["git_commit"], second);

    let updated = machine.cwd().join("updated");
    let again = run(&["clone", app, updated.to_str().unwrap(), "--json"]).ok_json();
    assert_eq!(again["application"], app);
    assert_eq!(again["git_commit"], second);
    assert_eq!(
        fs::read_to_string(updated.join("push-note.txt")).unwrap(),
        note
    );

    let listing = pushes();
    assert_eq!(listing["application"], app);
    let rows = listing["pushes"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{listing}");
    assert_eq!(rows[0]["git_commit"], second, "{listing}");
    assert_eq!(rows[0]["pushed_by"], ADA, "{listing}");
    assert_eq!(rows[1]["git_commit"], first, "{listing}");
    assert_eq!(rows[1]["pushed_by"], ADA, "{listing}");

    let requests = site.api_requests_since(before, "the signed-in tool over HTTPS");
    assert!(
        requests
            .iter()
            .any(|r| r.line.starts_with("POST /v1/applications/")),
        "expected the signed-in tool's deploy through the TLS front"
    );
}

#[test]
fn a_wrong_check_code_is_refused_on_the_page_in_words_and_the_tool_is_not_signed_in() {
    firefox::required();
    let site = site();
    let machine = Machine::new();
    let running = spawn_sign_in(
        &site,
        &machine,
        &["--no-browser", "--json", "--timeout", "10"],
        &[],
    );
    let (address, code) = shown_address_and_code(&site, &running);
    let challenge = address
        .query_pairs()
        .find(|(n, _)| n == "challenge")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    assert_eq!(check_code_of(&challenge).as_deref(), Some(code.as_str()));
    let wrong = if code == "0000-0000" {
        "1111-1111"
    } else {
        "0000-0000"
    };
    let mut browser = site.browser(&[]);
    to_the_page(&mut browser, &site, &address);
    let input = browser.the("form input[name=\"code\"]");
    browser.type_into(&input, wrong);
    let confirm = confirm_button(&mut browser);
    click_to_another_page(&mut browser, &confirm);
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the page shown again\n{}",
        browser.describe()
    );
    assert!(
        browser.find("form input[name=\"code\"]").is_some(),
        "expected the page again, with its form\n{}",
        browser.describe()
    );
    let said = browser.text().to_lowercase();
    assert!(
        said.contains("code")
            && (said.contains("wrong")
                || said.contains("not the")
                || said.contains("does not match")
                || said.contains("incorrect")),
        "expected the page to say in words that the check code was wrong\n{}",
        browser.describe()
    );
    let run = wait_end(running);
    run.json_error(3, "sign-in-not-finished");
    whoami(&site, &machine).json_error(4, "not-signed-in");
}

#[test]
fn with_a_browser_on_the_machine_the_pages_confirmation_signs_the_tool_in() {
    firefox::required();
    let site = site();
    let machine = Machine::new();
    let opener = BrowserCommand::on(&machine);
    let (name, value) = opener.env();
    let running = spawn_sign_in(&site, &machine, &["--json"], &[(name, value.as_str())]);
    let opened = opener
        .wait_opened(OPEN_TIMEOUT)
        .expect("expected `vibe sign-in` to hand an address to BROWSER");
    let address = Url::parse(&opened).unwrap();
    let mut browser = site.browser(&[]);
    to_the_page(&mut browser, &site, &address);
    assert!(
        browser.find("form input[name=\"code\"]").is_none(),
        "with a port the page asks for no check code\n{}",
        browser.describe()
    );
    let confirm = confirm_button(&mut browser);
    click_to_another_page(&mut browser, &confirm);
    let url = browser.url();
    let at_tool = Url::parse(&url).unwrap();
    assert_eq!(
        (at_tool.scheme(), at_tool.path()),
        ("http", "/"),
        "expected the tool's own loopback address in plain HTTP\n{}",
        browser.describe()
    );
    assert_eq!(
        at_tool.host_str(),
        Some("127.0.0.1"),
        "expected the browser sent to the tool on this machine\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the tool's page saying it is signed in\n{}",
        browser.describe()
    );
    let run = wait_end(running);
    let printed = run.ok_json();
    assert_eq!(printed["user"], ADA, "{}", run.describe());
    let who = whoami(&site, &machine).ok_json();
    assert_eq!(who["user"], ADA, "expected `vibe whoami` to say Ada: {who}");
}
