//! The browser leaves the provider callback before seeing any outcome.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use blackbox::browser::{Browser, Step, query_param};
use blackbox::sessions::{
    ADA, Installation, Link, SESSION_COOKIE, assert_failure_page, assert_link, the_set_cookie,
    two_applications, wait_past,
};
use blackbox::tool_sign_ins::Challenge;

fn callback_for(at: &Installation, browser: &mut Browser, application: &str) -> Step {
    let steps = at.walk_to_callback(browser, application, "/?target=private-return-72");
    let callback = browser.follow(steps.last().unwrap());
    at.assert_callback_redirect(&callback);
    the_set_cookie(
        &callback.response,
        SESSION_COOKIE,
        "platform session on callback",
    );
    assert!(query_param(&callback.location(), "view").is_some());
    callback
}

fn assert_closed(step: &Step) {
    assert_failure_page(&step.response, &[400], Link::Nowhere, &[], "unusable view");
    assert!(!step.response.text().contains("<form"));
    assert!(step.response.header("location").is_none());
}

fn assert_handoff_gone(at: &Installation, browser: &mut Browser, callback: &Step) {
    let result = browser.follow(callback);
    assert_closed(&result);
    let text = result.response.text();
    assert!(!text.contains("honest") && !text.contains("private-return-72"));
    // The same browser still holds a live platform session.
    at.me(browser).expect_status(200);
}

#[test]
fn pending_application_results_are_bounded_and_do_not_survive_a_restart() {
    let at = two_applications();
    oldest_result_is_evicted(&at);

    let mut browser = at.browser_as(ADA);
    let pending = callback_for(&at, &mut browser, "honest");
    let at = at.restarted();
    browser.reach(at.vm.address());
    assert_handoff_gone(&at, &mut browser, &pending);

    results_expire_after_one_minute(&at);
}

fn oldest_result_is_evicted(at: &Installation) {
    const CAPACITY: usize = 1024;
    let mut browser = at.browser_as(ADA);
    let began = Instant::now();
    let oldest = callback_for(at, &mut browser, "honest");
    let mut views = HashSet::from([oldest.location()]);

    // Reuse a single browser-bound provider refusal. Each visit creates a
    // distinct retry page without an exchange or another platform session.
    at.provider.deny(true);
    let mut denied = at.browser_as(ADA);
    let steps = at.walk_to_callback(&mut denied, "ledger", "/");
    let back = steps.last().unwrap();
    assert!(query_param(&back.location(), "error").is_some());
    let before = at.provider.token_requests_received();
    let mut add = || {
        let callback = denied.follow(back);
        at.assert_callback_redirect(&callback);
        let result = callback.location();
        assert!(query_param(&result, "view").is_some());
        assert!(
            views.insert(result.clone()),
            "each result needs its own view"
        );
        result
    };
    let second = add();
    for _ in 2..CAPACITY {
        add();
    }
    let newest = add();
    assert_eq!(views.len(), CAPACITY + 1);
    assert_eq!(at.provider.token_requests_received(), before);
    at.provider.deny(false);
    assert_handoff_gone(at, &mut browser, &oldest);
    assert!(
        began.elapsed() < Duration::from_secs(60),
        "expiry could mask eviction"
    );
    for result in [second, newest] {
        assert_failure_page(
            &denied.open(&result).response,
            &[400],
            Link::To(&at.app_origin("ledger")),
            &[],
            "the oldest retained result and the newest both offer a retry",
        );
    }
}

fn results_expire_after_one_minute(at: &Installation) {
    // Reading a view consumes it. Use two independent sign-ins so checking
    // the live result cannot account for the later refusal.
    let mut early = at.browser_as(ADA);
    let live = callback_for(at, &mut early, "honest");
    let issued = Instant::now();
    let mut late = at.browser_as(ADA);
    let expired = callback_for(at, &mut late, "honest");
    let latest = Instant::now();
    wait_past(issued, Duration::from_secs(56));
    let handoff = early.follow(&live);
    assert_eq!(handoff.response.status, 302);
    assert_eq!(handoff.location().path(), "/_vm/session");
    wait_past(latest, Duration::from_secs(60));
    assert_handoff_gone(at, &mut late, &expired);
}

fn assert_private(at: &Installation, callback: &Step, extra: &[&str]) {
    let mut hidden = at.provider.issued();
    for (name, value) in callback.url.query_pairs() {
        assert!(!callback.location().as_str().contains(value.as_ref()));
        // The public issuer is already in the connection audit record.
        if name != "iss" {
            hidden.push(value.into_owned());
        }
    }
    hidden.extend(callback.set_cookies().into_iter().map(|c| c.value));
    hidden.extend(extra.iter().map(|s| s.to_string()));
    for value in hidden.iter().filter(|s| s.len() >= 8) {
        assert!(!callback.location().as_str().contains(value));
    }
    at.assert_none_in_log(&hidden, "callback and result");
}

#[test]
fn signing_out_before_the_result_prevents_an_application_handoff() {
    sign_out_before_result("honest");
}

#[test]
fn signing_out_before_the_result_hides_an_unknown_application() {
    sign_out_before_result("missing-board");
}

fn sign_out_before_result(application: &str) {
    let at = two_applications();
    let mut browser = at.browser_as(ADA);
    let callback = callback_for(&at, &mut browser, application);
    // Keep all the original cookies so only the end of the session can
    // prevent this browser from reading its pending result.
    at.sign_out(&mut browser.clone())
        .response
        .expect_status(200);
    assert_closed(&browser.follow(&callback));
}

#[test]
fn unknown_application_is_shown_only_to_the_browser_that_signed_in() {
    let at = two_applications();
    let mut browser = at.browser_as(ADA);
    let callback = callback_for(&at, &mut browser, "missing-board");
    let foreign = at.browser().follow(&callback);
    assert_closed(&foreign);
    assert!(!foreign.response.text().contains("missing-board"));
    let page = browser.follow(&callback);
    assert_eq!(page.response.status, 404);
    assert_link(&page.response, Link::Nowhere, "unknown Application");
    assert_private(&at, &callback, &["private-return-72"]);
}

#[test]
fn interleaved_results_deliver_the_right_handoff_once_each() {
    let at = two_applications();
    let mut browser = at.browser_as(ADA);
    let first = at.walk_to_callback(&mut browser, "honest", "/first");
    let second = at.walk_to_callback(&mut browser, "ledger", "/second");
    let a = browser.follow(first.last().unwrap());
    let b = browser.follow(second.last().unwrap());
    at.assert_callback_redirect(&a);
    at.assert_callback_redirect(&b);
    assert!(a.location() != b.location());
    for (callback, app, target) in [(&b, "ledger", "/second"), (&a, "honest", "/first")] {
        assert_closed(&at.browser().follow(callback));
        let mut result = callback.location();
        result
            .query_pairs_mut()
            .append_pair("next", "https://elsewhere.test/");
        let handoff = browser.open(&result);
        assert_eq!(handoff.response.status, 302);
        assert_eq!(handoff.location().path(), "/_vm/session");
        assert_eq!(browser.follow(&handoff).location(), at.app_url(app, target));
        assert_closed(&browser.follow(callback));
    }
}

#[test]
fn a_tool_form_needs_its_browser_and_a_spent_callback_cannot_ask_again() {
    let at = two_applications();
    let mut browser = at.browser_as(ADA);
    let challenge = Challenge::fresh();
    let machine = "private-machine-72";
    let start = browser.open(&at.tool_address(&challenge.challenge, None, machine));
    let back = browser.follow(&start);
    let callback = browser.follow(&back);
    at.assert_callback_redirect(&callback);
    assert!(query_param(&callback.location(), "view").is_some());
    assert_closed(&at.browser().follow(&callback));
    let page = browser.follow(&callback);
    assert_eq!(page.response.status, 200);
    let (form, _) = at.tool_form(&page).expect("tool confirmation form");
    let sign_in = form
        .fields
        .iter()
        .find(|field| field.name.as_deref() == Some("sign_in"))
        .unwrap();
    assert!(page.response.text().contains(machine));
    let replay = at.refused_callback(&mut browser, &callback.url);
    assert_eq!(replay.response.status, 400);
    assert!(at.tool_form(&replay).is_none());
    assert_private(
        &at,
        &callback,
        &[machine, &challenge.challenge, &sign_in.value],
    );
}

#[test]
fn only_the_initiating_browser_gets_a_retry_link() {
    let at = two_applications();
    at.provider.deny(true);
    let mut browser = at.browser_as(ADA);
    let steps = at.walk_to_callback(&mut browser, "honest", "/");
    let callback = browser.follow(steps.last().unwrap());
    at.assert_callback_redirect(&callback);
    assert_closed(&at.browser().follow(&callback));
    assert_failure_page(
        &browser.follow(&callback).response,
        &[400],
        Link::To(&at.app_origin("honest")),
        &[],
        "provider denied sign-in",
    );
}

#[test]
fn malformed_callbacks_redirect_and_the_result_obeys_the_page_gates() {
    let at = two_applications();
    let mut browser = at.browser();
    for query in ["state=%zz", "code=%FF", "state=x&state=y", "code=x&code=y"] {
        let url = at.auth_url(&format!(
            "/callback?{query}&error_description=private-marker-72"
        ));
        let result = at.refused_callback(&mut browser, &url);
        assert_closed(&result);
        assert!(!result.response.text().contains("private-marker-72"));
    }
    at.assert_none_in_log(&["private-marker-72".to_owned()], "malformed callback");
    for query in [
        "",
        "?view=",
        "?view=invalid",
        "?view=x&view=y",
        "?next=https://elsewhere.test/",
    ] {
        assert_closed(&browser.open(&at.auth_url(&format!("/sign-in/result{query}"))));
    }
    let url = at.auth_url("/callback?code=missing-state");
    let head = Step {
        response: browser.request("HEAD", &url).send(),
        url,
    };
    at.assert_callback_redirect(&head);
    let result = head.location();
    let answer = browser.request("HEAD", &result).send();
    assert_eq!(answer.status, 400);
    assert!(answer.body().is_empty());
    assert_eq!(answer.header("cache-control"), Some("no-store"));
    assert_eq!(answer.header("referrer-policy"), Some("same-origin"));
    assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    assert!(
        answer
            .header("content-security-policy")
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    for url in [&head.url, &result] {
        let post = browser.request("POST", url).send();
        assert_eq!(post.status, 405);
        assert!(post.header("allow").is_none());
        let foreign = browser
            .fetch_from(&at.app_url("honest", "/"), "GET", url)
            .send();
        assert_eq!(foreign.status, 403);
    }
}
