//! Take an OIDC connection or bind an address with a real provider while
//! a database commit or the provider's token response is outstanding.
//! Every test has its own Postgres. Raw callback URLs, tokens and
//! credential responses stay out of diagnostics.

use std::thread;
use std::time::Duration;

use blackbox::administrators::{Entry, PATH, change_body};
use blackbox::browser::{Browser, origin_of, query_param};
use blackbox::connection::Connection;
use blackbox::lost_answer::{HeldPostgres, LOST_WRITE_TIMEOUT, SETTLE, abandon_write, lose_held};
use blackbox::oidc::Provider;
use blackbox::sessions::{
    ADA, GRACE, Installation, ada_administrator, grace, oidc_options, post_as_tool,
};
use blackbox::tool::bearer;
use blackbox::tool_sign_ins::{Challenge, Decision};
use blackbox::{DOMAIN, Request, admin, assert_api_error, wait};
use serde_json::json;

const POLL: Duration = Duration::from_millis(80);
const CLIENT: &str = "vm-next-client";
const ADDRESS: &str = "grace.new@example.test";

fn connected(postgres: &HeldPostgres) -> Installation {
    let options = oidc_options()
        .platform(&postgres.platform("vm_platform_connection"))
        .application("honest", "honest.js")
        .args_extra(&["--session-renewal", "86400"]);
    Installation::from(Provider::start(&[ada_administrator(), grace()]), &options)
}

fn connect(at: &Installation, admin: &str, next: &Connection) -> Request {
    bearer(&at.vm, "/v1/oidc", admin)
        .method("PUT")
        .json(&next.body())
        .timeout(LOST_WRITE_TIMEOUT)
}

fn replacement() -> Provider {
    let provider = Provider::start(&[ada_administrator(), grace()]);
    provider.also_take_client(CLIENT);
    provider
}

fn assert_redirect(at: &Installation, provider: &Provider) {
    let challenge = Challenge::fresh();
    let url = at.tool_address(&challenge.challenge, None, "check");
    let step = wait::poll_until(
        SETTLE,
        POLL,
        || at.browser().open(&url),
        |step| step.response.status != 503,
    );
    assert_eq!(step.response.status, 302);
    let destination = step.location();
    assert_eq!(origin_of(&destination), provider.issuer());
    assert_eq!(
        query_param(&destination, "client_id").as_deref(),
        Some(CLIENT)
    );
}

#[test]
fn an_initial_connection_that_lands_after_disconnect_starts_sign_in_without_restart() {
    let postgres = HeldPostgres::start();
    let options = oidc_options().platform(&postgres.platform("vm_platform_first_connection"));
    let at = Installation::unconnected(replacement(), &options);
    let setup = blackbox::connection::setup_credential(at.vm.platform());
    let change = Connection::to(&at.provider).client_id(CLIENT);
    let during = abandon_write(
        &postgres,
        connect(&at, setup.expose(), &change),
        at.vm.api_request("/v1/installation"),
        "first connection",
    );
    assert_api_error(&during, 503, "unavailable");
    assert_redirect(&at, &at.provider);
    let admin = at.tool_credential_for(ADA);
    assert_eq!(bearer(&at.vm, PATH, &admin).send().status, 200);
    assert_eq!(connect(&at, setup.expose(), &change).send().status, 401);
    at.assert_none_in_log(
        &[
            admin,
            setup.expose().to_owned(),
            change.secret().expose().to_owned(),
        ],
        "first connection",
    );
}

#[test]
fn a_replacement_that_lands_after_disconnect_takes_effect_without_restart() {
    let postgres = HeldPostgres::start();
    let at = connected(&postgres);
    let admin = at.tool_credential_for(ADA);
    let new = replacement();
    let change = Connection::to(&new).client_id(CLIENT);
    let during = abandon_write(
        &postgres,
        connect(&at, &admin, &change),
        at.vm.api_request("/v1/installation"),
        "replacing the provider",
    );
    assert_eq!(
        during.expect_status(200).json(),
        json!({"domain": DOMAIN, "sign_in": "oidc", "sign_in_address": at.auth_origin()})
    );
    assert_redirect(&at, &new);
    assert_eq!(bearer(&at.vm, "/v1/me", &admin).send().status, 401);
    let mut browser = at.browser();
    browser.sign_in_at_provider(&new, ADA);
    at.sign_in(&mut browser, "honest", "/");
    assert_eq!(at.user_seen(&mut browser, "honest")["id"], ADA);
    assert_redirect(&at.restarted(), &new);
}

#[test]
fn a_replacement_that_times_out_does_not_redirect_to_the_previous_provider() {
    let postgres = HeldPostgres::start();
    let at = connected(&postgres);
    let admin = at.tool_credential_for(ADA);
    let new = replacement();
    lose_held(
        &postgres,
        connect(&at, &admin, &Connection::to(&new).client_id(CLIENT)),
        "replacement before the database reply",
    );
    let challenge = Challenge::fresh();
    let url = at.tool_address(&challenge.challenge, None, "check");
    let during = at.browser().open(&url);
    postgres.let_through();
    postgres.wait_until_none_waiting("connection replacement");
    assert_redirect(&at, &new);
    assert_eq!(
        during.response.status, 503,
        "an uncertain connection cannot start sign-in"
    );
}

#[test]
fn a_connection_with_the_same_provider_adds_an_administrator_after_disconnect() {
    let postgres = HeldPostgres::start();
    let at = connected(&postgres);
    let admin = at.tool_credential_for(ADA);
    let user = at.tool_credential_for(GRACE);
    let read = || bearer(&at.vm, PATH, &user);
    assert_eq!(read().send().status, 403);
    let change = Connection::to(&at.provider).administrators(&[Entry::user(GRACE)]);
    abandon_write(
        &postgres,
        connect(&at, &admin, &change),
        bearer(&at.vm, PATH, &admin),
        "adding an administrator",
    );
    let answer = wait::poll_until(SETTLE, POLL, || read().send(), |r| r.status != 503);
    assert_eq!(answer.status, 200);
    assert_eq!(bearer(&at.vm, PATH, &admin).send().status, 200);
}

#[derive(Clone, Copy)]
enum Callback {
    Browser,
    Tool,
}

/// Walk as Grace as far as the callback. A new browser leaves other
/// sign-ins intact so they can independently observe the outcome.
fn callback(at: &Installation, browser: &mut Browser, flow: Callback) -> url::Url {
    let url = match flow {
        Callback::Browser => at
            .walk_to_callback(browser, "honest", "/")
            .last()
            .unwrap()
            .location(),
        Callback::Tool => {
            let challenge = Challenge::fresh();
            let first = browser.open(&at.tool_address(&challenge.challenge, None, "check"));
            browser.follow(&first).location()
        }
    };
    assert!(url.as_str().starts_with(&at.callback()));
    url
}

#[test]
fn an_old_providers_browser_callback_cannot_finish_after_replacement() {
    replace_during_callback(Callback::Browser);
}

#[test]
fn an_old_providers_tool_callback_cannot_finish_after_replacement() {
    replace_during_callback(Callback::Tool);
}

fn replace_during_callback(flow: Callback) {
    let postgres = HeldPostgres::start();
    let at = connected(&postgres);
    let admin = at.tool_credential_for(ADA);
    let new = replacement();
    let change = connect(&at, &admin, &Connection::to(&new).client_id(CLIENT));
    post_as_tool(
        &at,
        &admin,
        PATH,
        &change_body(&[Entry::email(ADDRESS)], &[]),
    )
    .expect_status(200);
    at.provider.set_email(GRACE, Some(ADDRESS));
    let mut browser = at.browser_as(GRACE);
    let url = callback(&at, &mut browser, flow);
    let redirect = replace_during_exchange(&at, || browser.open(&url), &change);
    at.assert_callback_redirect(&redirect);
    let response = browser.follow(&redirect).response;
    assert!(
        browser
            .jar
            .get(&at.auth_host(), blackbox::sessions::SESSION_COOKIE)
            .is_none()
    );
    at.assert_none_in_log(&at.provider.issued(), "callback after replacement");
    assert_eq!(response.status, 503);
    assert!(response.header("location").is_none());
    assert!(!response.text().contains("name=\"sign_in\""));
    let current = Installation::of(at.vm, new);
    let grace = current.tool_credential_for(GRACE);
    assert_eq!(
        bearer(&current.vm, PATH, &grace).send().status,
        403,
        "the address from the previous provider must still be pending"
    );
}

fn replace_during_exchange<T: Send>(
    at: &Installation,
    send: impl FnOnce() -> T + Send,
    change: &Request,
) -> T {
    let before = at.provider.token_requests_received();
    at.provider.token_delay(Duration::from_secs(3));
    thread::scope(|scope| {
        let sending = scope.spawn(send);
        wait::until("old token exchange", Duration::from_secs(2), POLL, || {
            (at.provider.token_requests_received() > before).then_some(())
        });
        assert_eq!(change.send().status, 200);
        assert!(
            !sending.is_finished(),
            "replacement must precede the old provider's reply"
        );
        sending.join().unwrap()
    })
}

#[test]
fn replacing_the_issuer_during_renewal_does_not_revive_the_tool_credential() {
    let postgres = HeldPostgres::start();
    let options = oidc_options()
        .platform(&postgres.platform("vm_platform_renewal"))
        .args_extra(&["--session-renewal", "2"]);
    let at = Installation::from(Provider::start(&[ada_administrator(), grace()]), &options);
    let tool = at.tool_credential_for(GRACE);
    blackbox::sessions::wait_past(std::time::Instant::now(), Duration::from_secs(2));
    let admin = at.tool_credential_for(ADA);
    let new = replacement();
    let change = connect(&at, &admin, &Connection::to(&new).client_id(CLIENT));
    let read = || bearer(&at.vm, "/v1/me", &tool);
    let request = read();
    let racing = replace_during_exchange(&at, move || request.send(), &change);
    assert!(
        matches!(racing.status, 401 | 503),
        "renewal answered {}",
        racing.status
    );
    assert_eq!(at.provider.grants("refresh_token").len(), 1);
    assert_eq!(read().send().status, 401);
    assert!(new.grants("refresh_token").is_empty());
    at.assert_none_in_log(&at.provider.issued(), "renewal across issuers");
}

fn confirmed_exchange(at: &Installation) -> (Request, String) {
    let challenge = Challenge::fresh();
    let port = blackbox::postgres::free_port().unwrap();
    let mut browser = at.browser_as(GRACE);
    let url = at.tool_address(&challenge.challenge, Some(port), "check");
    let page = at.walk_tool_to_page(&mut browser, &url);
    let confirmed =
        at.answer_tool_page(&mut browser, page.last().unwrap(), Decision::Confirm, None);
    let grant = at.grant_of(&confirmed, port);
    let exchange = at
        .vm
        .api_request("/v1/tool-sign-ins")
        .method("POST")
        .json(&json!({"verifier":challenge.verifier(), "grant":grant}));
    (exchange, grant)
}

#[test]
fn exchanging_a_confirmed_sign_in_during_recovery_keeps_the_confirmation_for_retry() {
    let postgres = HeldPostgres::start();
    let at = connected(&postgres);
    let admin = at.tool_credential_for(ADA);
    let (exchange, grant) = confirmed_exchange(&at);
    let change = Connection::to(&at.provider).groups_claim("groups");
    let during = abandon_write(
        &postgres,
        connect(&at, &admin, &change),
        exchange.clone(),
        "a confirmed tool sign-in during a same-provider update",
    );
    assert_eq!(during.status, 503);
    assert_api_error(&during, 503, "unavailable");
    let retry = wait::poll_until(SETTLE, POLL, || exchange.send(), |r| r.status != 503);
    assert_eq!(retry.status, 201);
    let body = retry.json();
    let tool = body["credential"].as_str().unwrap();
    assert_eq!(bearer(&at.vm, "/v1/me", tool).send().status, 200);
    at.assert_none_in_log(
        &[tool.to_owned(), grant],
        "confirmed sign-in after recovery",
    );
}

#[test]
fn a_tool_credential_being_exchanged_ends_when_the_provider_is_replaced() {
    let postgres = HeldPostgres::start();
    let at = connected(&postgres);
    let admin = at.tool_credential_for(ADA);
    let new = replacement();
    let change = connect(&at, &admin, &Connection::to(&new).client_id(CLIENT));
    let (exchange, grant) = confirmed_exchange(&at);
    let sql = admin::platform_sql(&at.vm);
    postgres.hold();
    let (issued, changed) = thread::scope(|scope| {
        let exchanging = scope.spawn(move || exchange.send());
        postgres.wait_for_waiting(1, "the confirmed tool exchange");
        let replacing = scope.spawn(move || change.send());
        let blocked = wait::poll_until(
            Duration::from_secs(3),
            POLL,
            || {
                sql.value(
                    "SELECT 1 FROM pg_stat_activity old, pg_stat_activity new
                WHERE old.datname=current_database() AND old.wait_event='SyncRep'
                  AND old.pid=ANY(pg_blocking_pids(new.pid))",
                )
            },
            Option::is_some,
        );
        postgres.let_through();
        assert!(
            blocked.is_some(),
            "the exchange must still be pending when replacement begins"
        );
        (exchanging.join().unwrap(), replacing.join().unwrap())
    });
    assert_eq!(issued.status, 201);
    assert_eq!(changed.status, 200);
    let body = issued.json();
    let tool = body["credential"].as_str().unwrap();
    assert_eq!(bearer(&at.vm, "/v1/me", tool).send().status, 401);
    at.assert_none_in_log(
        &[tool.to_owned(), grant],
        "confirmed sign-in during replacement",
    );
}

#[test]
fn a_browser_callback_that_loses_its_caller_still_binds_the_address() {
    bind_during_callback(Callback::Browser);
}

#[test]
fn a_tool_callback_that_loses_its_caller_still_binds_the_address() {
    bind_during_callback(Callback::Tool);
}

fn bind_during_callback(flow: Callback) {
    use blackbox::sharing::{add, add_remove, email, user};
    let postgres = HeldPostgres::start();
    let at = connected(&postgres);
    let admin = at.tool_credential_for(ADA);
    let observer = at.tool_credential_for(GRACE);
    let db = blackbox::shared_database::SharedDatabase::create();
    let change = |target: &str, body: &serde_json::Value| post_as_tool(&at, &admin, target, body);

    // Set up Grace's existing browser cookie *before* any address is
    // pending. No observer signs in again or renews after the callback.
    blackbox::sessions::application_of_tool(&at, &admin, "site");
    let sharing = "/v1/applications/site/sharing";
    change(sharing, &add(&[user(GRACE)])).expect_status(200);
    let mut browser = at.browser_as(GRACE);
    at.sign_in(&mut browser, "site", "/");
    change(sharing, &add_remove(&[email(ADDRESS)], &[user(GRACE)])).expect_status(200);
    change("/v1/groups", &json!({"name":"crew"})).expect_status(201);
    change("/v1/groups/crew/members", &add(&[email(ADDRESS)])).expect_status(200);
    change(PATH, &change_body(&[Entry::email(ADDRESS)], &[])).expect_status(200);
    change(
        "/v1/resources",
        &blackbox::scenario::resource_body("ledger", &db, &db.reader),
    )
    .expect_status(201);
    change(
        "/v1/resources/ledger/grants",
        &blackbox::holders::Holder::email(ADDRESS).body("read"),
    )
    .expect_status(200);

    let read = |path| bearer(&at.vm, path, &observer).send();
    let mut decisions = || {
        let me = read("/v1/me");
        let groups = if me.status == 503 {
            serde_json::Value::Null
        } else {
            me.expect_status(200).json()["platform_groups"].clone()
        };
        let statuses = [
            read(PATH).status,
            at.get_json(&mut browser, "site", "/hello").status,
            read("/v1/resources/ledger/structure").status,
        ];
        (groups, statuses)
    };
    assert_eq!(decisions(), (json!([]), [403, 403, 403]));

    at.provider.set_email(GRACE, Some(ADDRESS));
    let mut browser = at.browser_as(GRACE);
    let url = callback(&at, &mut browser, flow);
    let request = browser.navigation(&url);
    let before = at.provider.grants("authorization_code").len();
    abandon_write(
        &postgres,
        request,
        bearer(&at.vm, "/v1/me", &observer),
        "binding a new address in the callback",
    );
    let after = wait::poll_until(SETTLE, POLL, decisions, |(groups, statuses)| {
        !groups.is_null() && !statuses.contains(&503)
    });
    assert_eq!(
        after,
        (json!(["crew"]), [200, 200, 200]),
        "membership, administrators, Application, Grant"
    );
    assert_eq!(at.provider.grants("authorization_code").len(), before + 1);
    assert!(at.provider.grants("refresh_token").is_empty());
    at.assert_none_in_log(&at.provider.issued(), "binding after disconnect");
}
