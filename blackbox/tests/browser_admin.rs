//! The pages of Platform administrators walked in a real browser over
//! HTTPS with OIDC connected to the harness's identity provider
//! (CONTRACT.md, "The Dashboard for Platform administrators: How the pages
//! look, and the browser's walks"):
//!
//! - as a Platform administrator (Ada): the way in, every Application over
//!   two pages, disabling one by its confirmation and enabling it by its
//!   button while a User's own browser (Grace's) sees it stop and serve
//!   again, the Operation log filtered with its form, paged and narrowed,
//!   the installation, the Resources, and (CONTRACT.md, "Resources and
//!   Grants in full: The Dashboard: a Resource's page and its Grants: A
//!   browser walk") a Resource's page: a Group given `read` and then
//!   `write` with its form while a User of that Group, in a browser of
//!   their own, reaches the Resource through an Application; the Grant
//!   revoked by its link and its confirmation, the User refused `no-grant`
//!   at once with no renewal of their session; an empty Group refused
//!   beside its field with the level kept;
//! - as someone who is not one (Grace, a Contributor of the Application):
//!   no way in, every address refused in words, the disable form refused,
//!   and a Resource's page, its confirmation and the two forms of Grants
//!   refused;
//! - the Platform administrator taken out of the Group: the confirmation
//!   held across the renewal is refused;
//! - (CONTRACT.md, "A Grant is given to a person, a Group or everyone: A
//!   browser walk") an address nobody signed in with given `read`, pending
//!   on the page, then the person's own at their first sign-in; everyone
//!   given `write` through the page that asks for the name (a wrong name
//!   first); a person in no Group writes through the Application until
//!   everyone's Grant is revoked through its confirmation;
//! - (CONTRACT.md, "Groups of the platform: The Dashboard: A browser
//!   walk") a Group of the platform made, Alan by id and Hedy by an address
//!   added, given `read` and an Application shared with it; both read
//!   through it in browsers of their own; Alan taken out is refused at his
//!   next request, and the Group removed through its page refuses Hedy's;
//! - from another origin: a page of an Application posting a form to the
//!   disable, to the setting of a Grant and to a revoke is refused `403`.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use blackbox::admin_pages::{
    APPLICATIONS, GROUPS, INSTALLATION, OPERATION_LOG, RESOURCES, SITE_GROUP, SITE_RESOURCE,
    disable_target, grants_target, group_target, prepare_site, remove_group_target,
    resource_target, revoke_target,
};
use blackbox::api::version_body_declaring;
use blackbox::browser::url;
use blackbox::firefox::{self, Firefox};
use blackbox::fixture_bundle;
use blackbox::oidc::Person;
use blackbox::scenario::resource_body_with_write;
use blackbox::sessions::{ADA, GRACE, ada_administrator, grace};
use blackbox::tool::bearer;
use blackbox::walks::{
    Site, click_to_another_page, on_site, page_json, share_by_form, sign_in_to_dashboard,
    submit_button_of, wait_for_element,
};
use serde_json::{Value, json};

const APP: &str = "board";

/// The walks of this file that hold two browsers or more at once run one
/// at a time: the rig starts at most four browsers at once in a test
/// binary, and two walks each holding some while waiting for one more
/// would wait on each other until the rig's wait for a browser runs out.
/// A walk with one browser holds it and waits for nothing, so it needs
/// no turn.
static WALKS: Mutex<()> = Mutex::new(());

/// Takes the turn of a walk with more than one browser.
fn one_walk_at_a_time() -> MutexGuard<'static, ()> {
    WALKS.lock().unwrap_or_else(PoisonError::into_inner)
}
const FIXTURE: &str = "admin-walk.js";

/// `board`, Grace's, [`FIXTURE`] declaring `resource` at `access`, shared
/// with everyone. Grace's tool credential.
fn graces_board(site: &Site, resource: &str, access: &str) -> String {
    let credential = site.credential_for(GRACE);
    let post = |target: &str, body: &Value| {
        bearer(&site.at.vm, target, &credential)
            .method("POST")
            .json(body)
            .send()
    };
    post("/v1/applications", &json!({ "name": APP })).expect_status(201);
    let body = blackbox::source::verified_version_body_bearer(
        &site.at.vm,
        &credential,
        APP,
        &version_body_declaring(&fixture_bundle(FIXTURE), &[(resource, access)]),
    );
    post(&format!("/v1/applications/{APP}/versions"), &body).expect_status(201);
    post(
        &format!("/v1/applications/{APP}/sharing"),
        &json!({ "add": [ { "everyone": true } ] }),
    )
    .expect_status(200);
    credential
}

fn disabled_now(site: &Site, credential: &str) -> Value {
    let answer = bearer(&site.at.vm, &format!("/v1/applications/{APP}"), credential).send();
    answer.expect_status(200);
    answer.json()["disabled"].clone()
}

/// The attribute of each element `css` finds, in order.
fn attributes(browser: &mut Firefox, css: &str, name: &str) -> Vec<String> {
    let found = browser.find_all(css);
    found
        .iter()
        .map(|e| browser.attribute(e, name).unwrap_or_default())
        .collect()
}

fn query_of(browser: &mut Firefox) -> Vec<(String, String)> {
    let address = url(&browser.url());
    address
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// The Grants of the Resource as `GET /v1/resources/<name>/grants` answers
/// them to this credential: (Group, level, who set it).
fn api_grants(site: &Site, credential: &str, resource: &str) -> Vec<(String, String, String)> {
    let answer = bearer(
        &site.at.vm,
        &format!("/v1/resources/{resource}/grants"),
        credential,
    )
    .send();
    answer.expect_status(200);
    answer.json()["grants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["group"].as_str().unwrap_or_default().to_owned(),
                g["access"].as_str().unwrap_or_default().to_owned(),
                g["granted_by"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// Fills the grant form of the Resource's page shown as a person does: the
/// Group typed (unless empty), the level chosen, the button clicked; waits
/// for the page that comes back.
fn give(browser: &mut Firefox, group: &str, access: &str) {
    const FORM: &str = "form[data-vm-form=\"grant\"]";
    if !group.is_empty() {
        let field = browser.the(&format!("{FORM} input[name=\"who\"]"));
        browser.type_into(&field, group);
    }
    let option = browser.the(&format!(
        "{FORM} select[name=\"access\"] option[value=\"{access}\"]"
    ));
    browser.click(&option);
    let button = submit_button_of(browser, FORM);
    click_to_another_page(browser, &button);
}

/// What Grace's browser is told by `board`'s `/query` of the Resource: the
/// host's answer.
fn queried(browser: &mut Firefox, site: &Site) -> Value {
    queried_of(browser, site, SITE_RESOURCE)
}

/// What `browser` is told by `board`'s `/query` of `resource`: the host's
/// answer.
fn queried_of(browser: &mut Firefox, site: &Site, resource: &str) -> Value {
    browser.navigate(&site.application(APP, &format!("/query?resource={resource}")));
    assert_eq!(browser.status(), Some(200), "{}", browser.describe());
    page_json(browser)["answer"].clone()
}

/// Whether Grace's browser is served by `board` (its `/hello`).
fn served(browser: &mut Firefox, site: &Site) -> bool {
    browser.navigate(&site.application(APP, "/hello"));
    browser.status() == Some(200) && browser.text().contains(&format!("Hello, {GRACE}!"))
}

#[test]
fn a_platform_administrator_walks_every_page_of_theirs() {
    firefox::required();
    let _one = one_walk_at_a_time();
    // A day's renewal: nothing of a person's Groups is read again in the
    // time of the walk, and a revoke is seen all the same.
    let site = Site::start_with(
        &[ada_administrator(), grace()],
        &["--session-renewal", "86400"],
    );
    let prepared = prepare_site(&site, ADA, GRACE);
    let admin = prepared.credential.as_str();
    let grace_credential = graces_board(&site, SITE_RESOURCE, "read");
    // More than 100 Applications: a second page of every Application.
    for i in 0..100 {
        bearer(&site.at.vm, "/v1/applications", admin)
            .method("POST")
            .json(&json!({ "name": format!("filler-{i:03}") }))
            .send()
            .expect_status(201);
    }
    // More than 100 entries: older ones behind `a[data-vm-older]`.
    for _ in 0..101 {
        drop(
            bearer(
                &site.at.vm,
                &format!("/v1/resources/{SITE_RESOURCE}/structure"),
                admin,
            )
            .send(),
        );
    }
    // Grace's browser: board's query refused (devops holds no Grant), then,
    // a second on, allowed.
    let mut grace_browser = site.browser(&[APP]);
    sign_in_to_dashboard(&mut grace_browser, &site, GRACE);
    grace_browser.navigate(&site.application(APP, &format!("/query?resource={SITE_RESOURCE}")));
    assert_eq!(
        grace_browser.status(),
        Some(200),
        "{}",
        grace_browser.describe()
    );
    bearer(
        &site.at.vm,
        &format!("/v1/resources/{SITE_RESOURCE}/grants"),
        admin,
    )
    .method("POST")
    .json(&json!({ "group": "devops", "access": "read" }))
    .send()
    .expect_status(200);
    thread::sleep(Duration::from_millis(1_100));
    grace_browser.navigate(&site.application(APP, &format!("/query?resource={SITE_RESOURCE}")));
    assert_eq!(
        grace_browser.status(),
        Some(200),
        "{}",
        grace_browser.describe()
    );
    assert!(
        served(&mut grace_browser, &site),
        "the harness's own check: board serves Grace"
    );

    // 1. The way in, every Application, an Application never shared with
    // her, the second page.
    let mut browser = site.browser(&[APP]);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    let way_in = wait_for_element(&mut browser, "header a[data-vm-admin]");
    click_to_another_page(&mut browser, &way_in);
    let at = url(&browser.url());
    assert_eq!(
        at.path(),
        APPLICATIONS,
        "the way in leads to every Application"
    );
    let board = browser
        .find(&format!("[data-vm-application=\"{APP}\"]"))
        .unwrap_or_else(|| {
            panic!(
                "expected board, never shared with Ada, listed\n{}",
                browser.describe()
            )
        });
    for attribute in ["data-vm-requests", "data-vm-users"] {
        assert!(
            browser.attribute(&board, attribute).is_some(),
            "board: expected its usage (`{attribute}`)\n{}",
            browser.describe()
        );
    }
    let details = browser.find_within(&board, "details");
    assert_eq!(
        details.len(),
        1,
        "board: one `<details>`\n{}",
        browser.describe()
    );
    let summary = browser.find_within(&details[0], "summary");
    browser.click(&summary[0]);
    let opened = browser.text_of(&details[0]);
    assert!(
        opened.contains(GRACE) && opened.contains(SITE_RESOURCE),
        "board's `<details>` opened: expected its Contributors and Declared access, got {opened:?}"
    );
    let next = wait_for_element(&mut browser, "a[data-vm-next]");
    click_to_another_page(&mut browser, &next);
    let second = attributes(&mut browser, "[data-vm-application]", "data-vm-application");
    assert!(
        !second.is_empty() && !second.contains(&APP.to_owned()),
        "the second page: Applications after the first hundred, got {second:?}"
    );

    // 2. Disable board by its confirmation.
    browser.navigate(&site.dashboard(APPLICATIONS));
    let link = browser.the(&format!(
        "[data-vm-application=\"{APP}\"] a[data-vm-details]"
    ));
    click_to_another_page(&mut browser, &link);
    let disable = wait_for_element(&mut browser, "a[data-vm-disable]");
    click_to_another_page(&mut browser, &disable);
    assert_eq!(url(&browser.url()).path(), disable_target(APP));
    assert!(
        browser.text().contains(APP),
        "the confirmation names it\n{}",
        browser.describe()
    );
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"disable\"]");
    click_to_another_page(&mut browser, &button);
    let notice = wait_for_element(&mut browser, "[data-vm-notice=\"disabled\"]");
    let said = browser.text_of(&notice);
    assert!(
        said.contains(ADA),
        "the notice says by whom (Ada), got {said:?}"
    );
    assert!(
        url(&browser.url()).path() == format!("/applications/{APP}"),
        "on the Application's page"
    );
    assert!(
        !disabled_now(&site, &grace_credential).is_null(),
        "disabled at the API"
    );
    grace_browser.navigate(&site.application(APP, "/hello"));
    assert_eq!(
        grace_browser.status(),
        Some(503),
        "{}",
        grace_browser.describe()
    );
    assert!(
        grace_browser
            .find(&format!("[data-vm-disabled=\"{APP}\"]"))
            .is_some(),
        "Grace's browser is shown the page of a disabled Application\n{}",
        grace_browser.describe()
    );
    browser.navigate(&site.dashboard(APPLICATIONS));
    let marked = browser.the(&format!("[data-vm-application=\"{APP}\"]"));
    assert!(
        browser.attribute(&marked, "data-vm-disabled").is_some()
            && browser.text_of(&marked).contains("Disabled"),
        "the list marks it \"Disabled\"\n{}",
        browser.describe()
    );

    // 3. Enable it by its button.
    browser.navigate(&site.dashboard(&format!("/applications/{APP}")));
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"enable\"]");
    click_to_another_page(&mut browser, &button);
    wait_for_element(&mut browser, "[data-vm-notice=\"enabled\"]");
    assert!(
        disabled_now(&site, &grace_credential).is_null(),
        "enabled at the API"
    );
    assert!(
        served(&mut grace_browser, &site),
        "Grace's browser is served by board again"
    );

    // 4. The Operation log.
    browser.navigate(&site.dashboard(OPERATION_LOG));
    let form = "form[data-vm-form=\"operation-log\"]";
    let field = browser.the(&format!("{form} input[name=\"application\"]"));
    browser.type_into(&field, APP);
    let refused = browser.the(&format!(
        "{form} select[name=\"outcome\"] option[value=\"refused\"]"
    ));
    browser.click(&refused);
    let show = submit_button_of(&mut browser, form);
    click_to_another_page(&mut browser, &show);
    // The address a browser makes by sending the form holds every field,
    // the empty ones too (CONTRACT.md, `10e00ff`).
    let query = query_of(&mut browser);
    let mut names: Vec<&str> = query.iter().map(|(k, _)| k.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "application",
            "host",
            "outcome",
            "resource",
            "since",
            "until",
            "user"
        ],
        "the address the form makes holds every field: {query:?}"
    );
    let mut given: Vec<(String, String)> =
        query.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    given.sort();
    assert_eq!(
        given,
        [
            ("application".to_owned(), APP.to_owned()),
            ("outcome".to_owned(), "refused".to_owned())
        ],
        "the filters given, the others empty"
    );
    let filtered = attributes(&mut browser, "[data-vm-entry]", "data-vm-entry");
    let api: Vec<String> = bearer(
        &site.at.vm,
        &format!("/v1/operation-log?application={APP}&outcome=refused&limit=100"),
        admin,
    )
    .send()
    .json()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .map(|e| e["id"].to_string())
        .collect();
    assert!(
        !api.is_empty(),
        "the harness's own check: board has a refused entry"
    );
    assert_eq!(
        filtered, api,
        "the entries the API answers to the same filters, newest first"
    );
    let address = browser.url();
    browser.navigate(&address);
    assert_eq!(
        attributes(&mut browser, "[data-vm-entry]", "data-vm-entry"),
        filtered,
        "opened again, the same entries"
    );

    browser.navigate(&site.dashboard(OPERATION_LOG));
    let all = attributes(&mut browser, "[data-vm-entry]", "data-vm-entry");
    assert_eq!(all.len(), 100, "a page of 100 entries");
    let newest_time = {
        let entries = browser.find_all("[data-vm-entry]");
        browser.attribute(&entries[0], "data-vm-time").unwrap()
    };
    let typed: String = newest_time.chars().take(19).collect();
    // The time is set as the field's value by WebDriver's script, then
    // the form sent by its button: keys sent into a `datetime-local` field
    // land in its segments in the order of the browser's locale (send-keys
    // gave `6112-02-02T11:08:32` in headless Firefox), which is the
    // browser's matter, not the page's.
    let since_field = format!("{form} input[name=\"since\"]");
    let set = browser.script(
        "const f = document.querySelector(arguments[0]); f.value = arguments[1]; return f.value;",
        &[json!(since_field), json!(typed)],
    );
    // A time at a whole minute is held without its seconds (Firefox's
    // `datetime-local` drops `:00`): the same time.
    assert!(
        set.as_str() == Some(typed.as_str()) || set.as_str() == typed.strip_suffix(":00"),
        "the harness's own check: the field holds the time set, {typed:?}, got {set}"
    );
    let show = submit_button_of(&mut browser, form);
    click_to_another_page(&mut browser, &show);
    let narrowed = attributes(&mut browser, "[data-vm-entry]", "data-vm-entry");
    assert!(
        !narrowed.is_empty() && narrowed.len() < all.len(),
        "a time typed into \"From (UTC)\" ({typed}) narrows the entries: {} of {}\n{}",
        narrowed.len(),
        all.len(),
        browser.describe()
    );

    browser.navigate(&site.dashboard(OPERATION_LOG));
    let older = wait_for_element(&mut browser, "a[data-vm-older]");
    click_to_another_page(&mut browser, &older);
    let page_two = attributes(&mut browser, "[data-vm-entry]", "data-vm-entry");
    assert!(
        !page_two.is_empty() && page_two.iter().all(|id| !all.contains(id)),
        "the older entries, none of the first page's: {page_two:?}"
    );
    browser.navigate(&site.dashboard(&format!("{OPERATION_LOG}?application={APP}")));
    let by_user = browser.find_all("a[data-vm-filter=\"user\"]");
    assert!(
        !by_user.is_empty(),
        "an entry's user link\n{}",
        browser.describe()
    );
    click_to_another_page(&mut browser, &by_user[0]);
    let query = query_of(&mut browser);
    assert!(
        query.contains(&("user".to_owned(), GRACE.to_owned()))
            && query.contains(&("application".to_owned(), APP.to_owned())),
        "an entry's user link narrows to that User, the other filters kept: {query:?}"
    );
    browser.navigate(&site.dashboard(&format!("{OPERATION_LOG}?user=nobody-at-all")));
    let empty = wait_for_element(&mut browser, "[data-vm-empty]");
    let words = browser.text_of(&empty);
    assert!(
        words.contains("nobody-at-all"),
        "a filter that matches nothing says so, naming it: {words:?}"
    );

    // 5. The installation.
    browser.navigate(&site.dashboard(INSTALLATION));
    let issuer = wait_for_element(&mut browser, "[data-vm-issuer]");
    assert!(
        browser.text_of(&issuer).contains(site.provider().issuer()),
        "the installation names the provider's issuer\n{}",
        browser.describe()
    );
    let secret = site.provider().client_secret();
    assert!(
        !browser.source().contains(secret.expose()),
        "the installation holds no byte of the client secret (its value not shown)"
    );

    // 5b. The administrators' list (CONTRACT.md, "The administrators' list,
    // and Group information that is missing"): an address nobody has signed
    // in with added by the form, shown pending; removed by its link and the
    // page that asks. Red now: no such form.
    const PENDING: &str = "not.yet@example.test";
    let option = browser
        .the("form[data-vm-form=\"administrator\"] select[name=\"kind\"] option[value=\"email\"]");
    browser.click(&option);
    let who = browser.the("form[data-vm-form=\"administrator\"] input[name=\"who\"]");
    browser.type_into(&who, PENDING);
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"administrator\"]");
    click_to_another_page(&mut browser, &button);
    wait_for_element(&mut browser, "[data-vm-notice=\"added\"]");
    let pending = browser.the(&format!(
        "[data-vm-administrators] [data-vm-administrator=\"email\"][data-vm-id=\"{PENDING}\"]"
    ));
    assert!(
        browser.text_of(&pending).contains("has not signed in yet"),
        "a pending address says so\n{}",
        browser.describe()
    );
    let remove = browser.find_within(&pending, "a[data-vm-remove]");
    let [remove] = remove.as_slice() else {
        panic!("one remove link on the entry\n{}", browser.describe());
    };
    click_to_another_page(&mut browser, remove);
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"remove-administrator\"]");
    click_to_another_page(&mut browser, &button);
    wait_for_element(&mut browser, "[data-vm-notice=\"removed\"]");
    assert!(
        browser
            .find(&format!(
                "[data-vm-administrators] [data-vm-id=\"{PENDING}\"]"
            ))
            .is_none(),
        "the address is off the list\n{}",
        browser.describe()
    );

    // 6. The Resources.
    browser.navigate(&site.dashboard(RESOURCES));
    let resource = wait_for_element(
        &mut browser,
        &format!("[data-vm-resource=\"{SITE_RESOURCE}\"]"),
    );
    let grants = browser.find_within(&resource, "[data-vm-grant]");
    let groups: Vec<String> = grants
        .iter()
        .map(|g| browser.attribute(g, "data-vm-grant").unwrap_or_default())
        .collect();
    assert!(
        groups.contains(&"finance".to_owned()) && groups.contains(&"devops".to_owned()),
        "the Resource with its Grants: {groups:?}"
    );
    let source = browser.source();
    let connection = prepared.db.connection(&prepared.db.reader);
    for key in ["password", "role", "database"] {
        if let Some(value) = connection[key]
            .as_str()
            .or_else(|| connection["read"][key].as_str())
        {
            assert!(
                !source.contains(value),
                "the Resources hold nothing of its connection ({key}, its value not shown)"
            );
        }
    }

    // 6b. A Resource's page: followed from the list; a Group given `read`
    // with the form, changed to `write` with the same form; a User of that
    // Group reaches the Resource through an Application; the Grant revoked
    // by its link and its confirmation; the User refused at once.
    let link = browser.the(&format!(
        "[data-vm-resource=\"{SITE_RESOURCE}\"] a[data-vm-details]"
    ));
    click_to_another_page(&mut browser, &link);
    assert_eq!(
        url(&browser.url()).path(),
        resource_target(SITE_RESOURCE),
        "the Resource's name in the list leads to its page"
    );
    // The Grant of the walk's setup is taken away at the API, so that the
    // form gives it.
    bearer(
        &site.at.vm,
        &format!("/v1/resources/{SITE_RESOURCE}/grants/devops"),
        admin,
    )
    .method("DELETE")
    .send()
    .expect_status(200);
    let refused = queried(&mut grace_browser, &site);
    assert_eq!(
        refused["refused"]["refusal"]["reason"], "no-grant",
        "the harness's own check: Grace holds no Grant now: {refused}"
    );
    browser.navigate(&site.dashboard(&resource_target(SITE_RESOURCE)));
    give(&mut browser, "devops", "read");
    let notice = wait_for_element(&mut browser, "[data-vm-notice=\"granted\"]");
    assert!(
        browser.text_of(&notice).contains("devops"),
        "the notice names the Group"
    );
    let grant = browser.the("[data-vm-grant=\"devops\"]");
    assert_eq!(
        browser.attribute(&grant, "data-vm-access").as_deref(),
        Some("read")
    );
    let set = api_grants(&site, admin, SITE_RESOURCE)
        .into_iter()
        .find(|(g, _, _)| g == "devops")
        .unwrap_or_else(|| panic!("expected the Grant at the API"));
    assert_eq!(set.1, "read");
    assert_eq!(
        browser.attribute(&grant, "data-vm-granted-by"),
        Some(set.2.clone()),
        "the Grant on the page has the administrator's id as who set it"
    );
    assert!(
        set.2.contains(ADA),
        "the Grant says Ada set it, got {:?}",
        set.2
    );
    assert!(
        queried(&mut grace_browser, &site)["ok"].is_object(),
        "Grace, of that Group, reaches the Resource through board"
    );
    give(&mut browser, "devops", "write");
    wait_for_element(&mut browser, "[data-vm-notice=\"changed\"]");
    let grant = browser.the("[data-vm-grant=\"devops\"]");
    assert_eq!(
        browser.attribute(&grant, "data-vm-access").as_deref(),
        Some("write"),
        "changed to `write` with the same form"
    );
    assert!(
        api_grants(&site, admin, SITE_RESOURCE)
            .iter()
            .any(|(g, a, _)| g == "devops" && a == "write"),
        "`write` at the API"
    );
    // The link of the Grant, the page that names it, the confirmation.
    let revoke = browser.the("[data-vm-grant=\"devops\"] a[data-vm-revoke]");
    click_to_another_page(&mut browser, &revoke);
    assert_eq!(url(&browser.url()).path(), revoke_target(SITE_RESOURCE));
    let shown = browser.text();
    assert!(
        shown.contains("devops") && shown.contains(SITE_RESOURCE),
        "the page names the Group and the Resource, got {shown:?}"
    );
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"revoke\"]");
    click_to_another_page(&mut browser, &button);
    wait_for_element(&mut browser, "[data-vm-notice=\"revoked\"]");
    assert_eq!(
        url(&browser.url()).path(),
        resource_target(SITE_RESOURCE),
        "on the Resource's page"
    );
    assert!(
        browser.find("[data-vm-grant=\"devops\"]").is_none(),
        "no Grant of that Group on the page\n{}",
        browser.describe()
    );
    assert!(
        !api_grants(&site, admin, SITE_RESOURCE)
            .iter()
            .any(|(g, _, _)| g == "devops"),
        "gone at the API"
    );
    let refused = queried(&mut grace_browser, &site);
    assert_eq!(
        refused["refused"]["refusal"]["reason"], "no-grant",
        "Grace's next request is refused, with no renewal of her session in between: {refused}"
    );
    // A form sent with an empty Group: `400`, its error beside the field,
    // the level chosen kept.
    browser.navigate(&site.dashboard(&resource_target(SITE_RESOURCE)));
    give(&mut browser, "", "structure");
    assert_eq!(browser.status(), Some(400), "{}", browser.describe());
    wait_for_element(&mut browser, "[data-vm-field-error=\"who\"]");
    let chosen = browser.script(
        "return document.querySelector('form[data-vm-form=\"grant\"] select[name=\"access\"]').value;",
        &[],
    );
    assert_eq!(
        chosen.as_str(),
        Some("structure"),
        "the level chosen is kept\n{}",
        browser.describe()
    );
    assert!(
        !api_grants(&site, admin, SITE_RESOURCE)
            .iter()
            .any(|(g, _, _)| g.is_empty()),
        "nothing changed"
    );
}

#[test]
fn someone_not_a_platform_administrator_is_refused_every_page_and_the_disable() {
    firefox::required();
    let site = Site::start(&[ada_administrator(), grace()]);
    let prepared = prepare_site(&site, ADA, GRACE);
    let grants_before = api_grants(&site, &prepared.credential, SITE_RESOURCE);
    let grace_credential = graces_board(&site, SITE_RESOURCE, "read");
    let mut browser = site.browser(&[APP]);
    sign_in_to_dashboard(&mut browser, &site, GRACE);
    assert!(
        browser.find("a[data-vm-admin]").is_none(),
        "Grace's header has no way in\n{}",
        browser.describe()
    );
    for path in [
        APPLICATIONS.to_owned(),
        format!("/applications/{APP}"),
        disable_target(APP),
        OPERATION_LOG.to_owned(),
        INSTALLATION.to_owned(),
        RESOURCES.to_owned(),
        blackbox::admin_pages::OUTBOUND.to_owned(),
        resource_target(SITE_RESOURCE),
        blackbox::admin_pages::revoke_page_target(SITE_RESOURCE, SITE_GROUP),
    ] {
        browser.navigate(&site.dashboard(&path));
        if path.starts_with("/admin") {
            assert_eq!(
                browser.status(),
                Some(403),
                "{path}\n{}",
                browser.describe()
            );
            assert!(
                browser.find("[data-vm-error=\"not-an-administrator\"]").is_some()
                    && browser.find("[data-vm-application], [data-vm-entry], [data-vm-resource], [data-vm-issuer]").is_none(),
                "{path}: refused in words with nothing of its contents\n{}",
                browser.describe()
            );
        } else {
            assert!(
                browser
                    .find("a[data-vm-disable], [data-vm-usage]")
                    .is_none(),
                "{path}: Grace's own page shows nothing of a Platform administrator's\n{}",
                browser.describe()
            );
        }
        assert!(
            browser.find("a[data-vm-admin]").is_none(),
            "{path}: no way in"
        );
    }
    // The disable form, sent as a browser sends a form of the Dashboard's,
    // by the harness's own browser.
    let mut own = site.at.browser_as(GRACE);
    let list = url(&site.dashboard("/"));
    let steps = own.navigate(&list);
    let landed = steps.last().unwrap();
    assert_eq!(
        landed.response.status, 200,
        "the harness's own check: Grace on the Dashboard"
    );
    let action = url(&site.dashboard(&disable_target(APP)));
    let request = own.submit_form(&list, &landed.response, &action, "");
    let answer = own.send(&action, &request);
    assert_eq!(answer.status, 403, "{}", answer.describe());
    assert!(
        answer.text().contains("not-an-administrator"),
        "{}",
        answer.describe()
    );
    assert!(
        disabled_now(&site, &grace_credential).is_null(),
        "nothing changed"
    );
    // The two forms of Grants, sent as a browser sends a form of the
    // Dashboard's.
    for (target, body) in [
        (
            grants_target(SITE_RESOURCE),
            "kind=group&who=grace-group&access=write",
        ),
        (revoke_target(SITE_RESOURCE), "group=finance"),
    ] {
        let action = url(&site.dashboard(&target));
        let request = own.submit_form(&list, &landed.response, &action, body);
        let answer = own.send(&action, &request);
        assert_eq!(answer.status, 403, "{target}\n{}", answer.describe());
        assert!(
            answer.text().contains("not-an-administrator"),
            "{target}\n{}",
            answer.describe()
        );
    }
    assert_eq!(
        api_grants(&site, &prepared.credential, SITE_RESOURCE),
        grants_before,
        "no Grant changed"
    );
    assert!(served(&mut browser, &site), "board still serves");
}

#[test]
fn a_platform_administrator_taken_out_of_the_group_is_refused_the_confirmation_held_across_the_renewal()
 {
    firefox::required();
    let renewal = Duration::from_secs(3);
    let site = Site::start_with(&[ada_administrator(), grace()], &["--session-renewal", "3"]);
    let grace_credential = graces_board(&site, SITE_RESOURCE, "read");
    let mut browser = site.browser(&[APP]);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    browser.navigate(&site.dashboard(&disable_target(APP)));
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"disable\"]");
    let loaded = Instant::now();
    site.provider().set_groups(ADA, &["finance"]);
    let until = loaded + renewal + Duration::from_millis(700);
    thread::sleep(until.saturating_duration_since(Instant::now()));
    click_to_another_page(&mut browser, &button);
    assert_eq!(browser.status(), Some(403), "{}", browser.describe());
    assert!(
        browser
            .find("[data-vm-error=\"not-an-administrator\"]")
            .is_some(),
        "the confirmation submitted after the renewal is refused\n{}",
        browser.describe()
    );
    assert!(
        browser.find("a[data-vm-admin]").is_none(),
        "no way in after the renewal"
    );
    assert!(
        disabled_now(&site, &grace_credential).is_null(),
        "board still serves"
    );
    browser.navigate(&site.dashboard("/"));
    assert!(
        browser.find("a[data-vm-admin]").is_none(),
        "the header has no way in\n{}",
        browser.describe()
    );
    browser.navigate(&site.application(APP, "/hello"));
    assert_eq!(
        browser.status(),
        Some(200),
        "board still serves\n{}",
        browser.describe()
    );
}

#[test]
fn a_page_of_an_application_posting_to_the_disable_is_refused_403() {
    firefox::required();
    let site = Site::start(&[ada_administrator(), grace()]);
    let prepared = prepare_site(&site, ADA, GRACE);
    let grants_before = api_grants(&site, &prepared.credential, SITE_RESOURCE);
    let grace_credential = graces_board(&site, SITE_RESOURCE, "read");
    let mut browser = site.browser(&[APP]);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    for target in [
        disable_target(APP),
        grants_target(SITE_RESOURCE),
        revoke_target(SITE_RESOURCE),
    ] {
        let action = site.dashboard(&target);
        let mut form_page = url(&site.application(APP, "/form"));
        form_page.query_pairs_mut().append_pair("action", &action);
        browser.navigate(form_page.as_str());
        assert!(
            on_site(&browser.url(), &site, APP),
            "the harness's own check: on board's page with the form\n{}",
            browser.describe()
        );
        let send = browser.the("#send");
        click_to_another_page(&mut browser, &send);
        assert_eq!(
            browser.status(),
            Some(403),
            "{target}\n{}",
            browser.describe()
        );
        assert!(
            disabled_now(&site, &grace_credential).is_null(),
            "{target}: nothing changed"
        );
        assert_eq!(
            api_grants(&site, &prepared.credential, SITE_RESOURCE),
            grants_before,
            "{target}: the Grants are as they were"
        );
    }
    browser.navigate(&site.application(APP, "/hello"));
    assert_eq!(
        browser.status(),
        Some(200),
        "board still serves\n{}",
        browser.describe()
    );
}

/// Hedy: at the provider with an address, in no Group, and not signed in
/// before the walk gives her address a Grant.
const HEDY: &str = "00u-hedy-1914";
const HEDY_EMAIL: &str = "hedy@example.test";
/// Alan: in no Group.
const ALAN: &str = "00u-alan-1912";
/// The Resource of this walk, with a write login.
const WALK_RESOURCE: &str = "ledger";

/// Fills the grant form of the Resource's page shown with `kind` chosen,
/// `who` typed (unless empty) and `access` chosen, and sends it; waits for
/// the page that comes back.
fn give_to(browser: &mut Firefox, kind: &str, who: &str, access: &str) {
    const FORM: &str = "form[data-vm-form=\"grant\"]";
    let kind = browser.the(&format!(
        "{FORM} select[name=\"kind\"] option[value=\"{kind}\"]"
    ));
    browser.click(&kind);
    give(browser, who, access);
}

/// What `browser` is told by `board`'s `/write` of the Resource (the
/// host's `execute`): the host's answer.
fn written(browser: &mut Firefox, site: &Site) -> Value {
    browser.navigate(&site.application(APP, &format!("/write?resource={WALK_RESOURCE}")));
    assert_eq!(browser.status(), Some(200), "{}", browser.describe());
    page_json(browser)["answer"].clone()
}

/// Types `typed` into the field `confirm` of the page that asks for the
/// Resource's name and clicks its button; waits for the page that comes
/// back.
fn confirm_with(browser: &mut Firefox, typed: &str) {
    const FORM: &str = "form[data-vm-form=\"everyone-write\"]";
    let field = browser.the(&format!("{FORM} input[name=\"confirm\"]"));
    browser.type_into(&field, typed);
    let button = submit_button_of(browser, FORM);
    click_to_another_page(browser, &button);
}

#[test]
fn a_platform_administrator_gives_a_pending_address_and_everyone_write_and_takes_it_back() {
    firefox::required();
    let _one = one_walk_at_a_time();
    let site = Site::start_with(
        &[
            ada_administrator(),
            grace(),
            Person::new(HEDY).named("Hedy Lamarr").email(HEDY_EMAIL),
            Person::new(ALAN)
                .named("Alan Turing")
                .email("alan@example.test"),
        ],
        &["--session-renewal", "86400"],
    );
    let prepared = prepare_site(&site, ADA, GRACE);
    let admin = prepared.credential.as_str();
    // A Resource the walk writes to: registered with a write login over the
    // shared database of the site.
    let body = resource_body_with_write(
        WALK_RESOURCE,
        &prepared.db,
        &prepared.db.reader,
        &prepared.db.writer,
    );
    bearer(&site.at.vm, "/v1/resources", admin)
        .method("POST")
        .json(&body)
        .send()
        .expect_status(201);
    graces_board(&site, WALK_RESOURCE, "write");
    let mut browser = site.browser(&[]);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    // Hedy's address, `read`: pending on the page.
    browser.navigate(&site.dashboard(&resource_target(WALK_RESOURCE)));
    give_to(&mut browser, "email", HEDY_EMAIL, "read");
    wait_for_element(&mut browser, "[data-vm-notice=\"granted\"]");
    let pending = format!("[data-vm-holder=\"email\"][data-vm-grant=\"{HEDY_EMAIL}\"]");
    browser.the(&pending);
    assert!(
        browser
            .find(&format!(
                "{pending}[data-vm-pending], {pending} [data-vm-pending]"
            ))
            .is_some(),
        "the Grant is pending\n{}",
        browser.describe()
    );
    // Hedy signs in in a browser of her own; her first request through
    // `board` reads the Resource.
    let mut hedy = site.browser(&[APP]);
    sign_in_to_dashboard(&mut hedy, &site, HEDY);
    let read = queried_of(&mut hedy, &site, WALK_RESOURCE);
    assert!(
        read["ok"].is_object(),
        "Hedy reads from her first request: {read}"
    );
    browser.navigate(&site.dashboard(&resource_target(WALK_RESOURCE)));
    browser.the(&format!(
        "[data-vm-holder=\"user\"][data-vm-grant=\"{HEDY}\"]"
    ));
    assert!(
        browser.find(&pending).is_none(),
        "no longer pending\n{}",
        browser.describe()
    );
    // Everyone, `write`: the page that asks; a wrong name, then the name.
    give_to(&mut browser, "everyone", "", "write");
    assert_eq!(
        url(&browser.url()).path(),
        format!("{}/everyone-write", resource_target(WALK_RESOURCE)),
        "{}",
        browser.describe()
    );
    confirm_with(&mut browser, "not-the-name");
    assert_eq!(browser.status(), Some(400), "{}", browser.describe());
    wait_for_element(&mut browser, "[data-vm-field-error=\"confirm\"]");
    let everyone_given = |site: &Site| {
        let answer = bearer(
            &site.at.vm,
            &format!("/v1/resources/{WALK_RESOURCE}/grants"),
            admin,
        )
        .send();
        answer.expect_status(200);
        answer.json()["grants"]
            .as_array()
            .is_some_and(|g| g.iter().any(|g| g["everyone"] == true))
    };
    assert!(!everyone_given(&site), "nothing given");
    // What was typed is kept on the page: a person clears it first.
    browser.script(
        "document.querySelector('form[data-vm-form=\"everyone-write\"] input[name=\"confirm\"]').value = '';",
        &[],
    );
    confirm_with(&mut browser, WALK_RESOURCE);
    wait_for_element(&mut browser, "[data-vm-notice=\"granted\"]");
    let everyone = "[data-vm-holder=\"everyone\"][data-vm-grant]";
    assert!(
        browser
            .find(&format!(
                "{everyone}[class*=\"--danger\"], {everyone} [class*=\"--danger\"]"
            ))
            .is_some(),
        "everyone's `write` has the mark of a danger\n{}",
        browser.describe()
    );
    assert!(everyone_given(&site));
    // Alan, in no Group, writes through `board`.
    let mut alan = site.browser(&[APP]);
    sign_in_to_dashboard(&mut alan, &site, ALAN);
    let wrote = written(&mut alan, &site);
    assert!(
        wrote["ok"].is_object(),
        "Alan writes through everyone's Grant: {wrote}"
    );
    // Everyone's Grant revoked through its confirmation.
    let revoke = browser.the(&format!("{everyone} a[data-vm-revoke]"));
    click_to_another_page(&mut browser, &revoke);
    assert_eq!(url(&browser.url()).path(), revoke_target(WALK_RESOURCE));
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"revoke\"]");
    click_to_another_page(&mut browser, &button);
    wait_for_element(&mut browser, "[data-vm-notice=\"revoked\"]");
    assert!(!everyone_given(&site), "revoked at the API");
    let refused = written(&mut alan, &site);
    assert_eq!(
        refused["refused"]["refusal"]["reason"], "no-grant",
        "Alan's next write: {refused}"
    );
}

/// The Application of the walk of Groups of the platform: Ada's, shared
/// with nobody until the walk shares it.
const GROUP_APP: &str = "crew-board";
/// The Group of the platform the walk makes.
const WALKERS: &str = "walkers";

/// What `browser` is answered by [`GROUP_APP`]'s `/query` of the walk's
/// Resource: the status and, with a `200`, the host's answer.
fn group_app_query(browser: &mut Firefox, site: &Site) -> (Option<u64>, Value) {
    browser.navigate(&site.application(GROUP_APP, &format!("/query?resource={WALK_RESOURCE}")));
    let status = browser.status();
    let answer = if status == Some(200) {
        page_json(browser)["answer"].clone()
    } else {
        Value::Null
    };
    (status, answer)
}

/// Fills the form `form` of the page shown with `kind` chosen and `who`
/// typed, and sends it; waits for the page that comes back.
fn fill_kind_and_who(browser: &mut Firefox, form: &str, kind: &str, who: &str) {
    let option = browser.the(&format!(
        "{form} select[name=\"kind\"] option[value=\"{kind}\"]"
    ));
    browser.click(&option);
    let field = browser.the(&format!("{form} input[name=\"who\"]"));
    browser.type_into(&field, who);
    let button = submit_button_of(browser, form);
    click_to_another_page(browser, &button);
}

#[test]
fn a_platform_administrator_makes_a_group_of_the_platform_and_its_members_come_and_go() {
    // CONTRACT.md, "Groups of the platform: The Dashboard: A browser walk".
    // The provider reports no Group for the two people of the walk (Ada's
    // administrators' Group and Grace, whom the site's setting needs, are
    // the harness's own).
    firefox::required();
    let _one = one_walk_at_a_time();
    let site = Site::start_with(
        &[
            ada_administrator(),
            grace(),
            Person::new(HEDY).named("Hedy Lamarr").email(HEDY_EMAIL),
            Person::new(ALAN)
                .named("Alan Turing")
                .email("alan@example.test"),
        ],
        &["--session-renewal", "86400"],
    );
    let prepared = prepare_site(&site, ADA, GRACE);
    let admin = prepared.credential.as_str();
    let post = |target: &str, body: &Value| {
        bearer(&site.at.vm, target, admin)
            .method("POST")
            .json(body)
            .send()
    };
    post(
        "/v1/resources",
        &resource_body_with_write(
            WALK_RESOURCE,
            &prepared.db,
            &prepared.db.reader,
            &prepared.db.writer,
        ),
    )
    .expect_status(201);
    post("/v1/applications", &json!({ "name": GROUP_APP })).expect_status(201);
    let body = blackbox::source::verified_version_body_bearer(
        &site.at.vm,
        admin,
        GROUP_APP,
        &version_body_declaring(&fixture_bundle(FIXTURE), &[(WALK_RESOURCE, "read")]),
    );
    post(&format!("/v1/applications/{GROUP_APP}/versions"), &body).expect_status(201);

    let mut browser = site.browser(&[]);
    sign_in_to_dashboard(&mut browser, &site, ADA);
    // The Group made on its list.
    browser.navigate(&site.dashboard(GROUPS));
    let name = browser.the("form[data-vm-form=\"group\"] input[name=\"name\"]");
    browser.type_into(&name, WALKERS);
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"group\"]");
    click_to_another_page(&mut browser, &button);
    assert_eq!(url(&browser.url()).path(), group_target(WALKERS));
    wait_for_element(&mut browser, "[data-vm-notice=\"created\"]");
    // Two people: Alan by id, Hedy by an address nobody signed in with.
    const MEMBER: &str = "form[data-vm-form=\"member\"]";
    fill_kind_and_who(&mut browser, MEMBER, "user", ALAN);
    fill_kind_and_who(&mut browser, MEMBER, "email", HEDY_EMAIL);
    browser.navigate(&site.dashboard(&group_target(WALKERS)));
    browser.the(&format!("[data-vm-member=\"user\"][data-vm-id=\"{ALAN}\"]"));
    browser.the(&format!(
        "[data-vm-member=\"email\"][data-vm-id=\"{HEDY_EMAIL}\"]"
    ));
    // The Group given `read` on the Resource, and the Application shared
    // with it.
    browser.navigate(&site.dashboard(&resource_target(WALK_RESOURCE)));
    give_to(&mut browser, "platform-group", WALKERS, "read");
    wait_for_element(&mut browser, "[data-vm-notice=\"granted\"]");
    browser.the(&format!(
        "[data-vm-holder=\"platform-group\"][data-vm-grant=\"{WALKERS}\"]"
    ));
    browser.navigate(&site.dashboard(&format!("/applications/{GROUP_APP}")));
    share_by_form(&mut browser, "platform-group", WALKERS);
    browser.the(&format!(
        "[data-vm-shared=\"platform-group\"][data-vm-id=\"{WALKERS}\"]"
    ));

    // Both people, each in a browser of their own, open the Application
    // and read the Resource.
    let mut alan = site.browser(&[GROUP_APP]);
    sign_in_to_dashboard(&mut alan, &site, ALAN);
    let (status, read) = group_app_query(&mut alan, &site);
    assert!(
        status == Some(200) && read["ok"].is_object(),
        "Alan reads through the Group: {status:?} {read}"
    );
    let mut hedy = site.browser(&[GROUP_APP]);
    sign_in_to_dashboard(&mut hedy, &site, HEDY);
    let (status, read) = group_app_query(&mut hedy, &site);
    assert!(
        status == Some(200) && read["ok"].is_object(),
        "Hedy reads from her first sign-in: {status:?} {read}"
    );

    // Alan taken out on the Group's page: refused at his next request,
    // with no sign-in again.
    browser.navigate(&site.dashboard(&group_target(WALKERS)));
    let remove = browser.the(&format!(
        "[data-vm-member=\"user\"][data-vm-id=\"{ALAN}\"] a[data-vm-remove]"
    ));
    click_to_another_page(&mut browser, &remove);
    // The form of the page that asks posts to its own path, as the one
    // before an administrator is removed does.
    let button = submit_button_of(&mut browser, "form[action*=\"/members/remove\"]");
    click_to_another_page(&mut browser, &button);
    assert_eq!(url(&browser.url()).path(), group_target(WALKERS));
    let (status, _) = group_app_query(&mut alan, &site);
    assert_eq!(
        status,
        Some(403),
        "Alan's next request\n{}",
        alan.describe()
    );

    // The Group removed through its page, which lists the Grant and the
    // sharing: Hedy's next request is refused.
    let remove_group = browser.the("a[data-vm-remove-group]");
    click_to_another_page(&mut browser, &remove_group);
    assert_eq!(url(&browser.url()).path(), remove_group_target(WALKERS));
    let text = browser.text();
    assert!(
        text.contains(WALK_RESOURCE) && text.contains(GROUP_APP),
        "the page that asks lists the Grant and the sharing\n{}",
        browser.describe()
    );
    let button = submit_button_of(&mut browser, "form[data-vm-form=\"remove-group\"]");
    click_to_another_page(&mut browser, &button);
    assert_eq!(url(&browser.url()).path(), GROUPS);
    wait_for_element(&mut browser, "[data-vm-notice=\"removed\"]");
    let (status, _) = group_app_query(&mut hedy, &site);
    assert_eq!(
        status,
        Some(403),
        "Hedy's next request\n{}",
        hedy.describe()
    );
}
