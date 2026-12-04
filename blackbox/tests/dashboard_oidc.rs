//! The Dashboard with OIDC, through the harness's identity provider and
//! browser (CONTRACT.md, "The Dashboard: Signing in to it", and "Sign-in
//! and sessions"): the way in (`302` for a page, `401` otherwise; the
//! sign-in address takes `dashboard`), a cookie valid on the Dashboard
//! only, sign-out ending it, opening an Application from the Dashboard's
//! link without the identity provider being asked again, people shown by
//! name, sharing by email, and a form on an Application's page refused.
//!
//! Acceptance criteria: "Opening an Application from the Dashboard does
//! not ask for sign-in again"; "A Contributor shares an Application with a
//! person, a Group or everyone from the Dashboard, and the change shows for
//! those people".

use blackbox::api::version_body;
use blackbox::browser::{Browser, Step, describe_steps, query_param};
use blackbox::dashboard::{
    Page, assert_changed, assert_list_holds_nothing_of_an_applications_own_page,
    assert_refusal_words, assert_refused, oidc_page, oidc_post, oidc_sign_in, oidc_url,
};
use blackbox::oidc::{Person, Provider};
use blackbox::postgres::{Platform, PrivatePostgres};
use blackbox::sessions::{
    ADA, GRACE, Installation, SESSION_COOKIE, SIGN_IN_COOKIE, ada, assert_platform_cookie, grace,
    oidc_options, post_as_tool, the_set_cookie,
};
use blackbox::sharing::{TRACED, add, keys, user};
use blackbox::tool::bearer;
use blackbox::{DOMAIN, Request, Response, fixture_bundle};
use serde_json::json;

const APP: &str = "board";
const HEDY: &str = "00u-hedy-1914";

fn people() -> Vec<Person> {
    vec![
        ada(),
        grace(),
        Person::new(HEDY)
            .named("Hedy Lamarr")
            .email("hedy@example.test"),
        Person::new("00u-twin-a")
            .named("Twin A")
            .email("twin@example.test"),
        Person::new("00u-twin-b")
            .named("Twin B")
            .email("Twin@Example.test"),
    ]
}

/// The installation, with `honest` (shared with everyone by the harness).
fn installation() -> Installation {
    Installation::start_with(&[("honest", "honest.js")], &people(), &[])
}

/// Ada's tool credential, and `board` made by her with
/// `fixtures/honest.js`, shared with nobody.
fn with_board(at: &Installation) -> String {
    let credential = at.tool_credential_for(ADA);
    post_as_tool(at, &credential, "/v1/applications", &json!({ "name": APP })).expect_status(201);
    post_as_tool(
        at,
        &credential,
        &format!("/v1/applications/{APP}/versions"),
        &version_body(&fixture_bundle(TRACED)),
    )
    .expect_status(201);
    credential
}

fn shared_with(at: &Installation, credential: &str) -> Vec<String> {
    let answer = bearer(&at.vm, &format!("/v1/applications/{APP}"), credential).send();
    answer.expect_status(200);
    keys(&answer.json()["shared_with"])
}

/// Signs this person in to the Dashboard; their browser and the page.
fn signed_in(at: &Installation, sub: &str) -> (Browser, Page) {
    let mut browser = at.browser_as(sub);
    let (_, page) = oidc_sign_in(at, &mut browser);
    (browser, page)
}

fn at_provider(at: &Installation, steps: &[Step]) -> bool {
    let provider = at.provider.address();
    steps.iter().any(|s| {
        s.url.host_str() == Some(provider.ip().to_string().as_str())
            && s.url.port() == Some(provider.port())
    })
}

/// A request for JSON (not a page) to the Dashboard with the browser's
/// cookies.
fn dashboard_json(at: &Installation, browser: &mut Browser, target: &str) -> Response {
    let address = oidc_url(at, target);
    let request = browser
        .request("GET", &address)
        .header("accept", "application/json");
    browser.send(&address, &request)
}

/// Fails unless this browser has no session on the Dashboard.
fn assert_no_dashboard_session(at: &Installation, browser: &mut Browser, context: &str) {
    let json = dashboard_json(at, browser, "/");
    assert!(
        json.status == 401,
        "{context}: expected no session on the Dashboard (401 for a request that is not a page)\n{}",
        json.describe()
    );
    let page = browser.open(&oidc_url(at, "/"));
    assert!(
        page.is_redirect()
            && page.location().host_str() == Some(at.auth_host().as_str())
            && page.location().path() == "/sign-in",
        "{context}: expected a page of the Dashboard to be sent to the sign-in address\n{}",
        page.response.describe()
    );
}

#[test]
fn without_a_session_a_page_is_sent_to_sign_in_for_the_dashboard_and_anything_else_is_401() {
    let at = installation();
    let mut browser = at.browser();
    let target = "/applications/board?changed=shared";
    let step = browser.open(&oidc_url(&at, target));
    assert!(
        step.is_redirect(),
        "expected `302` to the sign-in address for a page of the Dashboard without a session\n{}",
        step.response.describe()
    );
    assert_eq!(step.response.status, 302, "{}", step.response.describe());
    let to = step.location();
    assert!(
        to.host_str() == Some(at.auth_host().as_str()) && to.path() == "/sign-in",
        "expected the way to `<sign-in address>/sign-in`, got {to}"
    );
    assert_eq!(
        query_param(&to, "application").as_deref(),
        Some("dashboard"),
        "expected `application=dashboard` in {to}"
    );
    assert_eq!(
        query_param(&to, "next").as_deref(),
        Some(target),
        "expected `next` the path and query"
    );
    assert!(
        query_param(&to, "state").is_some_and(|s| !s.is_empty()),
        "expected a `state` in the address"
    );
    let cookie = the_set_cookie(&step.response, SIGN_IN_COOKIE, "step 1 on the Dashboard");
    assert_platform_cookie(
        &cookie,
        SIGN_IN_COOKIE,
        "the cookie of step 1 on the Dashboard",
    );

    let head = browser
        .request("HEAD", &oidc_url(&at, "/"))
        .header("accept", "text/html")
        .send();
    assert_eq!(head.status, 302, "a HEAD of a page\n{}", head.describe());

    let json = dashboard_json(&at, &mut browser, "/");
    let post = {
        let address = oidc_url(&at, "/applications/board/sharing");
        let request = browser.form_from(
            &oidc_url(&at, "/"),
            &address,
            "action=share&kind=everyone&value=",
        );
        browser.send(&address, &request)
    };
    for (what, answer) in [("a request for JSON", json), ("a change of sharing", post)] {
        assert!(
            answer.status == 401
                && answer
                    .header("content-type")
                    .is_some_and(|t| t.starts_with("text/plain")),
            "{what} without a session: expected `401`, `text/plain`\n{}",
            answer.describe()
        );
    }
}

#[test]
fn signing_in_to_the_dashboard_lands_on_it_signed_in_with_its_own_cookie() {
    let at = installation();
    let mut browser = at.browser_as(ADA);
    let (steps, page) = oidc_sign_in(&at, &mut browser);
    assert!(
        at_provider(&at, &steps),
        "the harness's own check: a first sign-in goes through the provider\n{}",
        describe_steps(&steps)
    );
    let session = steps
        .iter()
        .find(|s| {
            s.url.host_str() == Some(format!("dashboard.{DOMAIN}").as_str())
                && s.url.path() == "/_vm/session"
        })
        .unwrap_or_else(|| {
            panic!(
                "expected step 4 at the Dashboard's /_vm/session\n{}",
                describe_steps(&steps)
            )
        });
    let cookie = the_set_cookie(&session.response, SESSION_COOKIE, "step 4 on the Dashboard");
    assert_platform_cookie(&cookie, SESSION_COOKIE, "the Dashboard's session cookie");
    let (id, text) = page.user();
    assert_eq!(
        id,
        ADA,
        "expected `data-vm-user` the person's id\n{}",
        page.describe()
    );
    assert!(
        text.contains("Ada Lovelace"),
        "expected the element `data-vm-user` to have her name, got {text:?}"
    );
    let sign_out = format!("{}/sign-out", at.auth_origin());
    assert!(
        page.hrefs().contains(&sign_out),
        "expected a link to {sign_out}, got {:?}",
        page.hrefs()
    );
    assert_eq!(
        page.names(),
        vec!["honest".to_owned()],
        "expected what is shared with Ada (the harness's fixture, shared with everyone)"
    );
}

#[test]
fn with_a_platform_session_the_sign_in_address_takes_dashboard_and_the_provider_is_not_asked() {
    let at = installation();
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, "honest", "/");
    let asked = at.provider.requests().len();
    let (steps, _) = oidc_sign_in(&at, &mut browser);
    assert!(
        !at_provider(&at, &steps) && at.provider.requests().len() == asked,
        "expected one sign-in for all: the Dashboard signed in to without the provider\n{}",
        describe_steps(&steps)
    );
    let direct = browser
        .open(&at.auth_url("/sign-in?application=dashboard&next=%2Fapplications%2Fx&state=s-123"));
    let to = direct.is_redirect().then(|| direct.location());
    assert!(
        to.as_ref().is_some_and(
            |to| to.host_str() == Some(format!("dashboard.{DOMAIN}").as_str())
                && to.path() == "/_vm/session"
                && query_param(to, "state").as_deref() == Some("s-123")
                && query_param(to, "next").as_deref() == Some("/applications/x")
                && query_param(to, "code").is_some()
        ),
        "expected the sign-in address to take `dashboard` as a known Application (never its `404`): `302` to the Dashboard's /_vm/session\n{}",
        direct.response.describe()
    );
}

/// A `GET` of `/` at `host` asking for JSON with exactly this `Cookie`.
fn with_cookie(at: &Installation, host: &str, target: &str, cookie: &str) -> Response {
    Request::new(at.vm.address(), target, &format!("{host}:{}", at.port()))
        .header("accept", "application/json")
        .header("cookie", cookie)
        .send()
}

#[test]
fn the_dashboards_cookie_is_valid_on_the_dashboard_only() {
    let at = installation();
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, "honest", "/");
    oidc_sign_in(&at, &mut browser);
    let dashboard_host = format!("dashboard.{DOMAIN}");
    let honest_host = format!("honest.{DOMAIN}");
    let dashboard = at.cookie_value(&browser, &dashboard_host, SESSION_COOKIE);
    let honest = at.cookie_value(&browser, &honest_host, SESSION_COOKIE);
    let platform = at.cookie_value(&browser, &at.auth_host(), SESSION_COOKIE);
    let named = |value: &str| format!("{SESSION_COOKIE}={value}");

    let own = with_cookie(&at, &dashboard_host, "/", &named(&dashboard));
    assert_eq!(
        own.status,
        200,
        "the harness's own check: the Dashboard's cookie there\n{}",
        own.describe()
    );
    for (what, host, target, cookie) in [
        (
            "the Dashboard's cookie at an Application",
            honest_host.as_str(),
            "/",
            &dashboard,
        ),
        (
            "the Dashboard's cookie at the API",
            "api.vm.test",
            "/v1/me",
            &dashboard,
        ),
        (
            "the Dashboard's cookie at the sign-in address",
            "auth.vm.test",
            "/me",
            &dashboard,
        ),
        (
            "an Application's cookie at the Dashboard",
            dashboard_host.as_str(),
            "/",
            &honest,
        ),
        (
            "the platform session's cookie at the Dashboard",
            dashboard_host.as_str(),
            "/",
            &platform,
        ),
    ] {
        let answer = with_cookie(&at, host, target, &named(cookie));
        assert_eq!(
            answer.status,
            401,
            "{what}: expected no session (401)\n{}",
            answer.describe()
        );
    }
}

#[test]
fn signing_out_ends_the_dashboards_session() {
    let at = installation();
    let (mut browser, _) = signed_in(&at, ADA);
    let answer = at.sign_out(&mut browser).response;
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_no_dashboard_session(&at, &mut browser, "after signing out");
}

#[test]
fn opening_an_application_from_the_dashboards_link_does_not_ask_the_identity_provider_again() {
    let at = installation();
    with_board(&at);
    let (mut browser, page) = signed_in(&at, ADA);
    let board = page.listed(APP);
    assert_eq!(
        board.relation.as_deref(),
        Some("contributor"),
        "{}",
        page.describe()
    );
    let href = board
        .open_href()
        .unwrap_or_else(|| panic!("expected `a[data-vm-open]` for {APP}\n{}", page.describe()));
    assert_eq!(
        href,
        format!("{}/", at.app_origin(APP)),
        "expected the link to be the Application's address in full"
    );
    let asked = at.provider.requests().len();
    let steps = browser.navigate(&blackbox::browser::url(&href));
    let last = steps.last().unwrap();
    assert!(
        last.response.status == 200 && last.url == at.app_url(APP, "/"),
        "expected the link to land on {APP} signed in with 200\n{}",
        describe_steps(&steps)
    );
    assert!(
        !at_provider(&at, &steps) && at.provider.requests().len() == asked,
        "expected the identity provider not to be asked again\n{}",
        describe_steps(&steps)
    );
    assert!(
        last.response.text().contains(ADA),
        "expected {APP}'s code given the request as Ada\n{}",
        last.response.describe()
    );
}

/// Someone who never signed in here, with an id that looks mistyped.
const MISTYPED: &str = "00u-ada-typo";

/// Fails unless `shown` is marked as a person the platform has never seen
/// (`data-vm-unseen`, and words saying they were not seen signing in here
/// yet and to check the id) when `unseen`, and has neither otherwise.
fn assert_unseen(shown: &blackbox::dashboard::Shown, unseen: bool, context: &str) {
    let text = shown.text.to_lowercase();
    let words = text.contains("seen") && text.contains("check");
    assert!(
        shown.unseen == unseen && words == unseen,
        "{context}: expected {} `data-vm-unseen` and {} words saying they were not seen signing in here yet and to check the id, got {shown:?}",
        if unseen { "the attribute" } else { "no" },
        if unseen { "the" } else { "no" },
    );
}

#[test]
fn people_are_shown_with_their_names_and_emails() {
    let at = installation();
    let credential = with_board(&at);
    signed_in(&at, GRACE);
    signed_in(&at, "00u-twin-a");
    post_as_tool(
        &at,
        &credential,
        &format!("/v1/applications/{APP}/contributors"),
        &add(&[user(GRACE), user(MISTYPED)]),
    )
    .expect_status(200);
    post_as_tool(
        &at,
        &credential,
        &format!("/v1/applications/{APP}/sharing"),
        &add(&[user("00u-twin-a"), user(HEDY)]),
    )
    .expect_status(200);
    let (mut browser, page) = signed_in(&at, ADA);
    let details = oidc_page(
        &at,
        &mut browser,
        &format!("/applications/{APP}"),
        200,
        "Ada at board",
    );
    assert_list_holds_nothing_of_an_applications_own_page(&page, "Ada's list");
    for absent in ["Grace Hopper", MISTYPED, "Twin A", HEDY] {
        assert!(
            !page.body_text().contains(absent),
            "expected no Contributor and no one it is shared with on the list, but it names {absent:?}\n{}",
            page.describe()
        );
    }
    let where_ = "its page";
    let mut contributors = details.contributor_keys();
    contributors.sort();
    let mut wanted = vec![
        format!("user:{ADA}"),
        format!("user:{GRACE}"),
        format!("user:{MISTYPED}"),
    ];
    wanted.sort();
    assert_eq!(contributors, wanted, "{where_}\n{}", details.describe());
    for shown in &details.contributors() {
        let id = shown.id.as_deref().unwrap_or_default();
        let name = match id {
            ADA => Some("Ada Lovelace"),
            GRACE => Some("Grace Hopper"),
            _ => None,
        };
        if let Some(name) = name {
            assert!(
                shown.text.contains(name),
                "{where_}: expected a Contributor shown by their name {name:?}, got {shown:?}"
            );
        } else {
            assert!(
                shown.text.contains(MISTYPED),
                "{where_}: expected someone who never signed in here shown by their id, got {shown:?}"
            );
        }
        assert_unseen(
            shown,
            name.is_none(),
            &format!("{where_}, Contributor {id}"),
        );
    }
    let shared = details.shared();
    assert_eq!(
        details.shared_keys(),
        vec!["user:00u-twin-a".to_owned(), format!("user:{HEDY}")],
        "{}",
        details.describe()
    );
    assert!(
        shared[0].text.contains("Twin A") && shared[0].text.contains("twin@example.test"),
        "expected a person it is shared with shown with their name and email, got {:?}",
        shared[0]
    );
    assert!(
        shared[1].text.contains(HEDY) && !shared[1].text.contains("Hedy Lamarr"),
        "expected someone who never signed in here shown by their id, got {:?}",
        shared[1]
    );
    assert_unseen(&shared[0], false, "shared with Twin A, who signed in");
    assert_unseen(&shared[1], true, "shared with Hedy, who never signed in");
}

#[test]
fn shared_by_email_from_the_dashboard_the_person_finds_it_and_opens_it_and_after_an_unshare_neither()
 {
    let at = installation();
    let credential = with_board(&at);
    let (mut grace_browser, grace_page) = signed_in(&at, GRACE);
    assert!(
        !grace_page.names().iter().any(|n| n == APP),
        "the harness's own check"
    );

    let (mut ada_browser, _) = signed_in(&at, ADA);
    let page = oidc_page(
        &at,
        &mut ada_browser,
        &format!("/applications/{APP}"),
        200,
        "Ada at board",
    );
    let (action, body) = page.share_submission("email", "GRACE@Example.TEST");
    let answer = oidc_post(&mut ada_browser, &page, &action, &body);
    assert_changed(
        &answer,
        &oidc_url(&at, "/"),
        APP,
        "shared",
        "sharing with Grace by her email",
    );
    assert_eq!(
        shared_with(&at, &credential),
        vec![format!("user:{GRACE}")],
        "expected the entry kept to be the person's user id"
    );

    let grace_page = oidc_page(
        &at,
        &mut grace_browser,
        "/",
        200,
        "Grace's Dashboard after the share",
    );
    let board = grace_page.listed(APP);
    assert_eq!(
        board.relation.as_deref(),
        Some("shared"),
        "{}",
        grace_page.describe()
    );
    let asked = at.provider.requests().len();
    let href = board
        .open_href()
        .unwrap_or_else(|| panic!("expected a link to open {APP}"));
    let steps = grace_browser.navigate(&blackbox::browser::url(&href));
    let last = steps.last().unwrap();
    assert!(
        last.response.status == 200
            && last.url == at.app_url(APP, "/")
            && at.provider.requests().len() == asked,
        "expected Grace to open {APP} from her Dashboard, the provider not asked\n{}",
        describe_steps(&steps)
    );

    let page = oidc_page(
        &at,
        &mut ada_browser,
        &format!("/applications/{APP}"),
        200,
        "Ada at board",
    );
    let (action, body) = page.unshare_submission("user", GRACE);
    let answer = oidc_post(&mut ada_browser, &page, &action, &body);
    assert_changed(
        &answer,
        &oidc_url(&at, "/"),
        APP,
        "unshared",
        "unsharing Grace with her entry's form",
    );
    let grace_page = oidc_page(
        &at,
        &mut grace_browser,
        "/",
        200,
        "Grace's Dashboard after the unshare",
    );
    assert!(
        !grace_page.names().iter().any(|n| n == APP),
        "expected Grace not to find {APP} after the unshare\n{}",
        grace_page.describe()
    );
    let refused = at.get_json(&mut grace_browser, APP, "/");
    assert_eq!(
        refused.status,
        403,
        "expected Grace refused at {APP} after the unshare\n{}",
        refused.describe()
    );
}

#[test]
fn an_email_nobody_signed_in_with_is_kept_pending_and_one_two_people_signed_in_with_is_409() {
    // Red now: `422` `unknown-email` for the first two (CONTRACT.md, "A
    // Grant is given to a person, a Group or everyone: Naming a person by
    // their address, in every list").
    let at = installation();
    let credential = with_board(&at);
    signed_in(&at, "00u-twin-a");
    signed_in(&at, "00u-twin-b");
    let (mut browser, _) = signed_in(&at, ADA);
    let share_by_address = |browser: &mut Browser, address: &str| {
        let page = oidc_page(
            &at,
            browser,
            &format!("/applications/{APP}"),
            200,
            "Ada at board",
        );
        let (action, body) = page.share_submission("email", address);
        (oidc_post(browser, &page, &action, &body), page)
    };
    for address in ["hedy@example.test", "nobody@example.test"] {
        let (answer, _) = share_by_address(&mut browser, address);
        assert_changed(
            &answer,
            &oidc_url(&at, "/"),
            APP,
            "shared",
            &format!("{address}: kept pending, as any added entry"),
        );
    }
    assert_eq!(
        shared_with(&at, &credential),
        ["email:hedy@example.test", "email:nobody@example.test"],
        "both pending"
    );
    let address = "TWIN@example.test";
    let (answer, _) = share_by_address(&mut browser, address);
    let refused = assert_refused(
        answer,
        &oidc_url(&at, "/"),
        409,
        "ambiguous-email",
        APP,
        address,
    );
    assert_refusal_words(
        &refused,
        &[&[address], &["user id", "user ID"]],
        "ambiguous-email names the address as given and says to use the user id",
    );
    assert_eq!(
        shared_with(&at, &credential),
        ["email:hedy@example.test", "email:nobody@example.test"],
        "nothing more is changed"
    );
}

#[test]
fn a_form_on_an_applications_page_cannot_share_and_its_script_cannot_read_the_dashboard() {
    let at = installation();
    let credential = with_board(&at);
    let (mut browser, _) = signed_in(&at, ADA);
    at.sign_in(&mut browser, "honest", "/");
    let honest_page = at.app_url("honest", "/");
    let action = oidc_url(&at, &format!("/applications/{APP}/sharing"));
    let request = browser.form_from(&honest_page, &action, "action=share&kind=everyone&value=");
    let answer = browser.send(&action, &request);
    assert!(
        answer.status == 403
            && answer
                .header("content-type")
                .is_some_and(|t| t.starts_with("text/plain")),
        "expected a form posted from an Application's page refused, `403`, `text/plain`\n{}",
        answer.describe()
    );
    assert!(
        shared_with(&at, &credential).is_empty(),
        "nothing was changed"
    );
    let dashboard = oidc_url(&at, "/");
    let request = browser.fetch_from(&honest_page, "GET", &dashboard);
    let read = browser.send(&dashboard, &request);
    assert_eq!(
        read.status,
        403,
        "expected an Application's script refused reading the Dashboard\n{}",
        read.describe()
    );
}

#[test]
fn with_the_platform_database_stopped_a_page_with_a_session_cookie_is_503_not_a_redirect() {
    let mut postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&postgres, "vm_platform_dashboard_oidc_stopped");
    let at = Installation::from(
        Provider::start(&people()),
        &oidc_options().platform(&platform),
    );
    let (browser, _) = signed_in(&at, ADA);
    postgres.stop();
    for target in ["/", &format!("/applications/{APP}")] {
        let answer = browser
            .request("GET", &oidc_url(&at, target))
            .header("accept", blackbox::browser::NAVIGATION_ACCEPT)
            .header("sec-fetch-site", "none")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "document")
            .timeout(std::time::Duration::from_secs(40))
            .send();
        assert!(
            answer.status == 503
                && answer.header("retry-after").is_some()
                && answer
                    .header("content-type")
                    .is_some_and(|t| t.to_ascii_lowercase().starts_with("text/plain")),
            "{target} with a session cookie while the platform database cannot be reached: expected `503`, `text/plain`, with `retry-after` (never a redirect to sign in again)\n{}",
            answer.describe()
        );
    }
}
