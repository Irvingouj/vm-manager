//! No page is wider than a narrow window, in a real browser (the
//! installation's pages over HTTPS, the local run's in plain HTTP) (CONTRACT.md,
//! "A real browser in the gate: What it walks", 8; "The Dashboard": "A page
//! is never wider than its window, down to a phone's 320 CSS pixels").
//!
//! Acceptance criteria: "A page is not wider than a window of 320 CSS
//! pixels (the check made by hand for "The Dashboard" becomes a test)".
//!
//! Each page is first held to a window 320 CSS pixels wide as the page
//! itself sees it (`window.innerWidth`), then its document must be no
//! wider (`document.documentElement.scrollWidth`). That this check fails
//! for a page that is too wide is the harness's own test
//! (`browser_harness.rs`).

use blackbox::admin_pages::{
    APPLICATIONS, FOUR_KINDS_RESOURCE, GROUPS, INSTALLATION, OLD_GROUP, OLD_RESOURCE,
    OPERATION_LOG, RESOURCES, SECTIONS, SITE_RESOURCE, changed_target, disable_target,
    everyone_write_target, four_kinds_of_grant, group_target, platform_group_named, prepare_site,
    remove_group_target, resource_target, revoke_page_target, start_aged,
};
use blackbox::dev::Dev;
use blackbox::directory::{DirGroup, Reply};
use blackbox::firefox::{self, Firefox, Options, no_wider_than};
use blackbox::local::{Local, local_project};
use blackbox::oidc::Person;
use blackbox::scenario::ADMINISTRATORS;
use blackbox::sessions::{ADA, GRACE, ada, ada_administrator, grace};
use blackbox::tool::Machine;
use blackbox::tool_sign_ins::{OPEN_TIMEOUT, tool_address_in};
use blackbox::wait::poll_until;
use blackbox::walks::{
    DirectoryKind, Site, choose_at_provider, click_to_another_page, on_site, share_by_form,
    sign_in_to_dashboard, submit_button_of,
};

/// The width of a phone's window, in CSS pixels.
const NARROW: u32 = 320;

/// An Application's name as long as a name may be (63 characters), with
/// no place to break.
fn longest_name() -> String {
    "incidentboard".repeat(5).chars().take(63).collect()
}

/// A description holding one long address with no place to break.
fn long_description() -> String {
    format!(
        "Runbook: https://wiki.example.test/{}",
        "operations-handbook-chapter".repeat(6)
    )
}

fn assert_narrow(browser: &mut Firefox, page: &str) {
    if let Err(problem) = no_wider_than(browser, u64::from(NARROW)) {
        let shown = browser.describe();
        panic!("{page}: {problem}\n{shown}");
    }
}

#[test]
fn the_platforms_pages_are_no_wider_than_a_window_320_css_pixels_wide() {
    firefox::required();
    let site = Site::start(&[ada(), grace()]);
    let long = longest_name();
    site.application_of(ADA, &long, Some(&long_description()));
    site.application_of(ADA, "board", Some("The incident board"));
    site.application_of(GRACE, "private", None);
    // Grace signs in once, so that Ada can share with her by email.
    let mut browser = site.browser(&[long.as_str(), "board", "private"]);
    sign_in_to_dashboard(&mut browser, &site, GRACE);
    drop(browser);

    let mut browser = site.browser(&[long.as_str(), "board", "private"]);
    browser.narrow(NARROW);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    assert!(
        browser
            .find(&format!("[data-vm-application=\"{long}\"]"))
            .is_some(),
        "expected the list to hold the Application of the longest name\n{}",
        browser.describe()
    );
    assert_narrow(&mut browser, "the Dashboard's list with Applications in it");

    browser.navigate(&site.dashboard(&format!("/applications/{long}")));
    share_by_form(&mut browser, "email", "grace@example.test");
    assert!(
        browser.find("form[data-vm-form=\"unshare\"]").is_some(),
        "expected the Contributor's page with an unshare form\n{}",
        browser.describe()
    );
    assert_narrow(
        &mut browser,
        "one Application's page as a Contributor sees it",
    );

    // An address nobody signed in with is kept pending (CONTRACT.md, "A
    // Grant is given to a person, a Group or everyone: The Dashboard"):
    // a long one on the page at 320 pixels.
    share_by_form(
        &mut browser,
        "email",
        "nobody-with-a-rather-long-address-here@example.test",
    );
    assert!(
        browser
            .find("[data-vm-shared=\"email\"][data-vm-pending]")
            .is_some(),
        "expected the pending address on the Application's page\n{}",
        browser.describe()
    );
    assert_narrow(
        &mut browser,
        "one Application's page with a long address shared with pending",
    );

    // A value no address could be: the refusal's page (`malformed`).
    share_by_form(
        &mut browser,
        "email",
        "not-an-address-but-a-rather-long-value-typed-here",
    );
    assert!(
        browser.find("[data-vm-error]").is_some(),
        "expected the refusal's page\n{}",
        browser.describe()
    );
    assert_narrow(&mut browser, "the Dashboard's page of a refusal");

    browser.navigate(&site.application("private", "/"));
    assert_eq!(browser.status(), Some(403), "{}", browser.describe());
    assert_narrow(
        &mut browser,
        "the page of an Application not shared with the person",
    );

    browser.navigate(&site.auth("/sign-out"));
    assert_eq!(browser.status(), Some(200), "{}", browser.describe());
    assert_narrow(&mut browser, "the sign-out page");

    let machine = Machine::new();
    let mut args = vec!["sign-in".to_owned()];
    args.extend(site.place());
    args.extend(["--no-browser".to_owned(), "--json".to_owned()]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (ca_name, ca_value) = site.ca_env();
    let running = machine.spawn_into_files(&machine.cwd(), &refs, &[(ca_name, ca_value.as_str())]);
    let address = poll_until(
        OPEN_TIMEOUT,
        std::time::Duration::from_millis(50),
        || tool_address_in(&running.stderr_so_far(), &site.origin("auth")),
        Option::is_some,
    );
    let Some(address) = address else {
        panic!("no address from the tool");
    };
    browser.navigate(address.as_str());
    choose_at_provider(&mut browser, site.provider(), ADA);
    browser.wait_for_page("the page of the tool's sign-in", |u| {
        on_site(u, &site, "auth")
    });
    assert!(
        browser.find("form input[name=\"code\"]").is_some(),
        "expected the tool's sign-in page asking for the check code\n{}",
        browser.describe()
    );
    assert_narrow(&mut browser, "the tool's sign-in page");
    drop(running);
}

/// A Group's name as long as the harness makes one, with no place to break.
fn long_group() -> String {
    "incident-responders-of-the-north-atlantic-region".repeat(2)
}

#[test]
fn the_pages_of_platform_administrators_are_no_wider_than_a_window_320_css_pixels_wide() {
    firefox::required();
    let admin = ada_administrator();
    // Ended and started again, so that a Grant has neither who set it nor
    // when and a Storage Resource's directory is gone.
    let (site, aged) = start_aged(&[admin, grace()], ADA);
    let long = longest_name();
    let credential = site.application_of(ADA, &long, Some(&long_description()));
    let prepared = prepare_site(&site, ADA, GRACE);
    let longest_group = "w".repeat(256);
    let post = |target: &str, body: &serde_json::Value| {
        blackbox::tool::bearer(&site.at.vm, target, &credential)
            .method("POST")
            .json(body)
            .send()
    };
    post(
        &format!("/v1/applications/{long}/disable"),
        &serde_json::json!({}),
    )
    .expect_status(200);
    post(
        &format!("/v1/resources/{SITE_RESOURCE}/grants"),
        &serde_json::json!({ "group": long_group(), "access": "write" }),
    )
    .expect_status(200);
    for (resource, group) in [
        (SITE_RESOURCE, longest_group.as_str()),
        (OLD_RESOURCE, long_group().as_str()),
    ] {
        post(
            &format!("/v1/resources/{resource}/grants"),
            &serde_json::json!({ "group": group, "access": "read" }),
        )
        .expect_status(200);
    }

    let mut browser = site.browser(&[long.as_str()]);
    browser.narrow(NARROW);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    for (target, css, page) in [
        (
            APPLICATIONS.to_owned(),
            format!("[data-vm-application=\"{long}\"]"),
            "every Application",
        ),
        (
            format!("/applications/{long}"),
            "form[data-vm-form=\"enable\"]".to_owned(),
            "the page of the longest name as a Platform administrator sees it",
        ),
        (
            disable_target(&long),
            "[data-vm-disabled]".to_owned(),
            "the page that confirms a disable, of one disabled already",
        ),
        (
            disable_target("board-not-there"),
            "[data-vm-error]".to_owned(),
            "the page of a disable of a name no Application has",
        ),
        (
            format!("{OPERATION_LOG}?outcome=nonsense&user={}", long_group()),
            "[data-vm-field-error]".to_owned(),
            "the Operation log with a malformed filter",
        ),
        (
            format!("{OPERATION_LOG}?user={}", long_group()),
            "[data-vm-empty]".to_owned(),
            "the Operation log with nothing matching a long filter",
        ),
        (
            INSTALLATION.to_owned(),
            "[data-vm-issuer]".to_owned(),
            "the installation",
        ),
        (
            RESOURCES.to_owned(),
            format!("[data-vm-grant=\"{}\"]", long_group()),
            "the Resources with a long Group",
        ),
        (
            RESOURCES.to_owned(),
            "[data-vm-resource][data-vm-unusable]".to_owned(),
            "the Resources with one that is not usable",
        ),
        (
            resource_target(SITE_RESOURCE),
            format!("[data-vm-grant=\"{longest_group}\"]"),
            "a Resource's page with a Group of 256 bytes and one that is long",
        ),
        (
            resource_target(OLD_RESOURCE),
            format!("[data-vm-grant=\"{OLD_GROUP}\"]"),
            "a Resource's page with a Grant not recorded",
        ),
        (
            blackbox::admin_pages::resource_target(blackbox::admin_pages::LOST_RESOURCE),
            "[data-vm-unusable]".to_owned(),
            "the page of a Resource that is not usable",
        ),
        (
            changed_target(SITE_RESOURCE, "granted", &longest_group),
            "[data-vm-notice=\"granted\"]".to_owned(),
            "a Resource's page with a notice naming a Group of 256 bytes",
        ),
        (
            revoke_page_target(SITE_RESOURCE, &longest_group),
            "form[data-vm-form=\"revoke\"]".to_owned(),
            "the page that confirms revoking a Group of 256 bytes",
        ),
        (
            revoke_page_target(SITE_RESOURCE, &long_group()),
            "form[data-vm-form=\"revoke\"]".to_owned(),
            "the page that confirms revoking a long Group",
        ),
        (
            revoke_page_target(SITE_RESOURCE, "nobody"),
            "h1".to_owned(),
            "the page that confirms revoking a Group that holds none",
        ),
        (
            resource_target("not-there-at-all"),
            "[data-vm-error=\"not-found\"]".to_owned(),
            "the page of a Resource that is not registered",
        ),
    ] {
        browser.navigate(&site.dashboard(&target));
        assert!(
            browser.find(&css).is_some(),
            "{page}: expected `{css}`\n{}",
            browser.describe()
        );
        assert_narrow(&mut browser, page);
    }
    // A form not taken: a Group of 257 bytes typed (set as the field's
    // value at once), the form sent by its button.
    browser.navigate(&site.dashboard(&resource_target(SITE_RESOURCE)));
    let set = browser.script(
        "const f = document.querySelector('form[data-vm-form=\"grant\"] input[name=\"who\"]'); f.value = arguments[0]; return f.value.length;",
        &[serde_json::json!("g".repeat(257))],
    );
    assert_eq!(
        set.as_u64(),
        Some(257),
        "the harness's own check: the field holds the Group typed"
    );
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"grant\"]");
    click_to_another_page(&mut browser, &button);
    assert!(
        browser.find("[data-vm-field-error=\"who\"]").is_some(),
        "expected the Resource's page with a field error\n{}",
        browser.describe()
    );
    assert_narrow(&mut browser, "a Resource's page with a field error");

    // CONTRACT.md, "A Grant is given to a person, a Group or everyone: The
    // Dashboard": the Resource's page with the four kinds of Grant (a long
    // user id and a long pending address, neither with a place to break)
    // and the page that asks for the name, with and without its field
    // error.
    let long_user = format!("00u-{}", "longuserid".repeat(20));
    let long_address = format!("{}@example.test", "pendingperson".repeat(12));
    four_kinds_of_grant(
        &site,
        &credential,
        &prepared.db,
        &long_group(),
        &long_user,
        &long_address,
    );
    browser.navigate(&site.dashboard(&resource_target(FOUR_KINDS_RESOURCE)));
    for css in [
        "[data-vm-holder=\"everyone\"][data-vm-grant]".to_owned(),
        format!("[data-vm-holder=\"user\"][data-vm-grant=\"{long_user}\"]"),
        format!("[data-vm-holder=\"email\"][data-vm-grant=\"{long_address}\"]"),
    ] {
        assert!(
            browser.find(&css).is_some(),
            "the four kinds of Grant: expected `{css}`\n{}",
            browser.describe()
        );
    }
    assert_narrow(
        &mut browser,
        "a Resource's page with the four kinds of Grant, a long user id and a long pending address",
    );
    browser.navigate(&site.dashboard(&everyone_write_target(FOUR_KINDS_RESOURCE)));
    assert!(
        browser
            .find("form[data-vm-form=\"everyone-write\"]")
            .is_some(),
        "expected the page that asks for the name\n{}",
        browser.describe()
    );
    assert_narrow(&mut browser, "the page that asks for the Resource's name");
    let field = browser.the("form[data-vm-form=\"everyone-write\"] input[name=\"confirm\"]");
    browser.type_into(&field, &"not-the-name".repeat(10));
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"everyone-write\"]");
    click_to_another_page(&mut browser, &button);
    assert!(
        browser.find("[data-vm-field-error=\"confirm\"]").is_some(),
        "expected the page that asks for the name with its field error\n{}",
        browser.describe()
    );
    assert_narrow(
        &mut browser,
        "the page that asks for the Resource's name, with its field error",
    );

    // CONTRACT.md, "Groups of the platform: The Dashboard": the list, a
    // Group's page with members and what names it, and the page that asks
    // before a Group is removed, a Group of 256 bytes with no place to
    // break and a long user id among its members.
    let longest_platform_group = "p".repeat(256);
    platform_group_named(
        &site,
        &credential,
        &longest_platform_group,
        &[long_user.as_str()],
        FOUR_KINDS_RESOURCE,
    );
    for (target, css, page) in [
        (
            GROUPS.to_owned(),
            "[data-vm-group] a[data-vm-details]",
            "the Groups of the platform",
        ),
        (
            group_target(&longest_platform_group),
            "[data-vm-named-by]",
            "a Group of the platform's page with members and what names it",
        ),
        (
            remove_group_target(&longest_platform_group),
            "form[data-vm-form=\"remove-group\"]",
            "the page that asks before a Group of the platform is removed",
        ),
    ] {
        browser.navigate(&site.dashboard(&target));
        assert!(
            browser.find(css).is_some(),
            "{page}: expected `{css}`\n{}",
            browser.describe()
        );
        assert_narrow(&mut browser, page);
    }

    browser.navigate(&site.dashboard(OPERATION_LOG));
    let summaries = browser.find_all("[data-vm-entry] details summary");
    assert!(
        !summaries.is_empty(),
        "expected entries with a `<details>`\n{}",
        browser.describe()
    );
    for summary in &summaries {
        browser.click(summary);
    }
    assert_narrow(
        &mut browser,
        "the Operation log with every `<details>` opened",
    );
    drop(browser);

    let mut browser = site.browser(&[long.as_str()]);
    browser.narrow(NARROW);
    sign_in_to_dashboard(&mut browser, &site, GRACE);
    browser.navigate(&site.dashboard(APPLICATIONS));
    assert_eq!(browser.status(), Some(403), "{}", browser.describe());
    assert_narrow(
        &mut browser,
        "the refusal page of someone who is not a Platform administrator",
    );
    drop(prepared);
    drop(aged);
}

/// Ada, a Platform administrator, signed in at the Dashboard of a site of
/// her own, in a browser held to [`NARROW`].
fn admin_at_320() -> (Site, Firefox) {
    let admin = ada_administrator();
    let site = Site::start(&[admin, grace()]);
    let mut browser = site.browser(&[]);
    browser.narrow(NARROW);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    (site, browser)
}

/// Each section's name as the contract gives it.
const SECTION_NAMES: [(&str, &str); 6] = [
    ("applications", "Applications"),
    ("operation-log", "Operation log"),
    ("resources", "Resources"),
    ("outbound", "Outbound"),
    ("installation", "Installation"),
    ("groups", "Groups"),
];

#[test]
fn at_320_css_pixels_the_five_sections_are_on_one_row_named_and_the_pages_own_shows_its_word() {
    firefox::required();
    let (site, mut browser) = admin_at_320();
    for (section, path) in SECTIONS {
        let at = format!("{path} at {NARROW} CSS pixels");
        browser.navigate(&site.dashboard(path));
        let measured = browser.script(
            "const nav = document.querySelector('nav[data-vm-admin-sections]');
if (!nav) { return null; }
const r = nav.getBoundingClientRect();
const links = Array.from(nav.querySelectorAll('a[data-vm-section]')).map((a) => {
  const b = a.getBoundingClientRect();
  // The rendered width of the text of the link (not of a mark): a word
  // hidden off screen or clipped to a pixel has none to speak of.
  let text = 0;
  const walker = document.createTreeWalker(a, NodeFilter.SHOW_TEXT);
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    if (n.textContent.trim() === '') { continue; }
    const range = document.createRange();
    range.selectNodeContents(n);
    const t = range.getBoundingClientRect();
    let clip = n.parentElement;
    let clipped = false;
    for (let e = clip; e && e !== a.parentElement; e = e.parentElement) {
      const s = getComputedStyle(e);
      if (s.display === 'none' || s.visibility !== 'visible' || (s.clip && s.clip !== 'auto') || s.clipPath !== 'none') { clipped = true; }
      const eb = e.getBoundingClientRect();
      if ((s.overflow === 'hidden' || s.overflowX === 'hidden') && eb.width < 2) { clipped = true; }
    }
    if (!clipped) { text = Math.max(text, t.width); }
  }
  return { section: a.getAttribute('data-vm-section'), top: b.top, bottom: b.bottom, current: a.getAttribute('aria-current'), text };
});
return { height: r.height, links };",
            &[],
        );
        assert!(
            !measured.is_null(),
            "{at}: expected `nav[data-vm-admin-sections]`\n{}",
            browser.describe()
        );
        let height = measured["height"].as_f64().unwrap_or(f64::MAX);
        assert!(
            height <= 64.0,
            "{at}: the sections' `nav` is {height} CSS pixels high, at most 64"
        );
        let links = measured["links"].as_array().cloned().unwrap_or_default();
        assert_eq!(
            links.len(),
            SECTION_NAMES.len(),
            "{at}: a link for each section: {links:?}"
        );
        let tops: Vec<f64> = links
            .iter()
            .map(|l| l["top"].as_f64().unwrap_or(0.0))
            .collect();
        let bottoms: Vec<f64> = links
            .iter()
            .map(|l| l["bottom"].as_f64().unwrap_or(0.0))
            .collect();
        let lowest_top = tops.iter().copied().fold(f64::MIN, f64::max);
        let highest_bottom = bottoms.iter().copied().fold(f64::MAX, f64::min);
        assert!(
            lowest_top < highest_bottom,
            "{at}: the five links on one row (each link's box shares a line with every other): {links:?}"
        );
        for link in &links {
            let this = link["section"].as_str().unwrap_or("?");
            if this == section {
                assert_eq!(
                    link["current"], "page",
                    "{at}: the page's own link is `aria-current=\"page\"`"
                );
                assert!(
                    link["text"].as_f64().unwrap_or(0.0) > 8.0,
                    "{at}: the page's own link shows its word: {link}"
                );
            }
        }
        // Each link's name as a screen reader says it.
        for (name_of, name) in SECTION_NAMES {
            let found = browser.find_all(&format!(
                "nav[data-vm-admin-sections] a[data-vm-section=\"{name_of}\"]"
            ));
            assert_eq!(found.len(), 1, "{at}: one link of the section {name_of}");
            let label = browser.must(
                "WebDriver:GetComputedLabel",
                &serde_json::json!({ "id": found[0].0 }),
            );
            assert_eq!(
                label["value"]
                    .as_str()
                    .or_else(|| label.as_str())
                    .map(str::trim),
                Some(name),
                "{at}: the accessible name of the section {name_of}"
            );
        }
    }
}

#[test]
fn at_320_css_pixels_no_field_of_the_operation_logs_filters_is_wider_than_its_form_or_overlaps_another()
 {
    firefox::required();
    let (site, mut browser) = admin_at_320();
    browser.navigate(&site.dashboard(OPERATION_LOG));
    let measured = browser.script(
        "const form = document.querySelector('form[data-vm-form=\"operation-log\"]');
if (!form) { return null; }
const f = form.getBoundingClientRect();
const boxes = Array.from(form.querySelectorAll('input:not([type=\"hidden\" i]), select, button, textarea')).map((el) => {
  const b = el.getBoundingClientRect();
  return { el: el.getAttribute('name') || el.localName, left: b.left, right: b.right, top: b.top, bottom: b.bottom };
});
return { form: { left: f.left, right: f.right }, boxes };",
        &[],
    );
    assert!(
        !measured.is_null(),
        "expected the filter form\n{}",
        browser.describe()
    );
    let n = |v: &serde_json::Value, k: &str| v[k].as_f64().unwrap_or(0.0);
    let form = &measured["form"];
    let boxes = measured["boxes"].as_array().cloned().unwrap_or_default();
    assert!(boxes.len() >= 7, "the six fields and the button: {boxes:?}");
    let mut failures = Vec::new();
    for b in &boxes {
        if n(b, "left") < n(form, "left") - 0.5 || n(b, "right") > n(form, "right") + 0.5 {
            failures.push(format!("{} is wider than its form: {b} in {form}", b["el"]));
        }
    }
    for (i, a) in boxes.iter().enumerate() {
        for b in boxes.iter().skip(i + 1) {
            let x = n(a, "right").min(n(b, "right")) - n(a, "left").max(n(b, "left"));
            let y = n(a, "bottom").min(n(b, "bottom")) - n(a, "top").max(n(b, "top"));
            if x > 0.5 && y > 0.5 {
                failures.push(format!("{} overlaps {}: {a} and {b}", a["el"], b["el"]));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "at {NARROW} CSS pixels, the Operation log's filter form:\n{}",
        failures.join("\n")
    );
}

#[test]
fn the_local_runs_test_user_page_is_no_wider_than_a_window_320_css_pixels_wide() {
    firefox::required();
    let local = Local::new();
    let name = longest_name();
    let project = local_project(&local.machine, &name, &[]);
    let mut file = blackbox::local::dev_json(&project.dir);
    file["users"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "id": "someone-with-a-long-id-".repeat(4),
            "displayName": "A display name long enough to need breaking somewhere",
            "email": format!("{}@example.test", "a-very-long-mailbox".repeat(3)),
            "groups": ["a-group-with-a-long-name-and-no-spaces-in-it-at-all"]
        }));
    blackbox::local::write_dev_json(&project.dir, &file);
    let dev = Dev::start(&local, &project.dir, &name);
    let mut browser = Firefox::start_with(&Options::default());
    browser.narrow(NARROW);
    browser.navigate(&format!(
        "http://{name}.localhost:{}/_vm/test-user",
        dev.port
    ));
    assert_eq!(browser.status(), Some(200), "{}", browser.describe());
    assert_narrow(&mut browser, "the local run's test-User page");
    browser.script("document.documentElement.style.fontSize = '200%';", &[]);
    let walk = blackbox::look::walk_focus(&mut browser);
    let controls = browser.find_all("a[href], button");
    assert!(controls.len() >= 2, "expected a bookmark and User buttons");
    assert_eq!(walk.wanted.len(), controls.len());
    for (index, control) in walk.wanted.iter().enumerate() {
        assert!(
            walk.steps.iter().any(|step| {
                step["index"] == index
                    && step["focus_visible"] == true
                    && step["width"].as_f64().is_some_and(|width| width > 0.0)
            }),
            "Tab should visibly focus {control} at double text size"
        );
    }
    assert_narrow(&mut browser, "the test-User chooser at double text size");
    drop(browser);
    dev.stop("INT").expect_code(0);
}

#[test]
fn the_installation_and_the_groups_with_a_directory_are_no_wider_than_a_window_320_css_pixels_wide()
{
    // Red now: the pages say nothing of a directory (CONTRACT.md, "Asking
    // the directory for a person's Groups"): no `data-vm-directory-refused`,
    // no `data-vm-group-id`.
    firefox::required();
    let long_id = format!("{}-{}", "f".repeat(36), "0".repeat(36));
    let long_name = "Incident responders of the platform team ".repeat(4);
    for kind in [DirectoryKind::Entra, DirectoryKind::Google] {
        let site = Site::start_with_directory(
            &[
                ada_administrator(),
                Person::new("narrow-refused")
                    .email("narrow-refused@example.test")
                    .groups_claim(None)
                    .claim("hasgroups", serde_json::json!(true)),
                Person::new("narrow-member")
                    .email("narrow-member@example.test")
                    .groups_claim(None)
                    .claim("hasgroups", serde_json::json!(true)),
            ],
            &[],
            kind,
        );
        let directory = site.directory.as_ref().expect("the site's directory");
        match kind {
            DirectoryKind::Entra => {
                directory
                    .graph()
                    .reply("narrow-refused", Reply::Status(403));
                directory.graph().reply(
                    "narrow-member",
                    Reply::objects(&[DirGroup::group(&long_id, &long_name)]),
                );
            }
            DirectoryKind::Google => {
                let (google, _) = directory.google();
                // Google is asked at every sign-in (CONTRACT.md, "How each
                // directory is asked"): Ada's Groups, the administrators'
                // among them, come from it and not from her token's claim.
                google.reply(
                    "ada@example.test",
                    Reply::objects(&[DirGroup::google(
                        ADMINISTRATORS,
                        "Platform administrators",
                        "platform-admins@example.test",
                    )]),
                );
                google.reply("narrow-refused@example.test", Reply::Status(403));
                google.reply(
                    "narrow-member@example.test",
                    Reply::objects(&[DirGroup::google(
                        &long_id,
                        &long_name,
                        "incident-responders@example.test",
                    )]),
                );
            }
        }
        site.credential_for("narrow-refused");
        site.credential_for("narrow-member");
        let mut browser = site.browser(&[]);
        browser.narrow(NARROW);
        sign_in_to_dashboard(&mut browser, &site, ADA);
        browser.navigate(&site.dashboard(INSTALLATION));
        assert!(
            browser.find("[data-vm-directory-refused]").is_some(),
            "{kind:?}: the installation says the refusal\n{}",
            browser.describe()
        );
        if kind == DirectoryKind::Google {
            let (_, key) = directory.google();
            let text = browser.source();
            assert!(
                text.contains(key.client_email()) && text.contains(key.key_id()),
                "the key's address and id on the installation's page"
            );
        }
        assert_narrow(
            &mut browser,
            &format!("the installation with {kind:?} connected and somebody refused"),
        );
        browser.navigate(&site.dashboard(GROUPS));
        assert!(
            browser
                .find(&format!("[data-vm-group-id=\"{long_id}\"]"))
                .is_some(),
            "{kind:?}: the directory's Group listed\n{}",
            browser.describe()
        );
        assert_narrow(
            &mut browser,
            &format!("the Groups with a long directory Group of {kind:?}"),
        );
    }
}
