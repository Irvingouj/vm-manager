//! A change of the administrators' list whose answer is lost (CONTRACT.md,
//! "The administrators' list, and Group information that is missing: On
//! the platform's API: A change of the list whose answer is lost", and "A
//! write whose answer is lost"), with the stand-in and administrators named
//! on the list by their ids (no `--administrators-group`, so that the list
//! alone decides): the platform database holds commits, the change is
//! answered `503` `unavailable`; meanwhile every administrators' request of
//! the API is `503` `unavailable` with `retry-after` (never `403`, never
//! `200`) and `/admin/installation` is the Dashboard's `503` page with
//! `retry-after`, while `GET /v1/me` answers `platform_administrator`
//! `false`; once commits go through, the list the program decides by is the
//! database's. With `--administrators-group`, a member of that Group is
//! answered throughout.
//!
//! These tests are slow by nature: the program gives up on a write after
//! its limit for an operation on the platform database.

use std::time::Duration;

use blackbox::administrators::{
    Entry, PATH, add_on_host, change_body, code_of, keys, list_of, shown,
};
use blackbox::dashboard::{Dashboard, stand_in_options};
use blackbox::lost_answer::{
    HeldPostgres, LOST_WRITE_TIMEOUT, SETTLE, abandon_write, lose_held, quickly,
};
use blackbox::people::{administrator, alice, bob, carol};
use blackbox::postgres::Platform;
use blackbox::sharing::expected;
use blackbox::{Request, Response, User, Vm, VmOptions, wait};

/// The installation's page, an administrators' page of the Dashboard.
const INSTALLATION: &str = "/admin/installation";

/// The stand-in without `--administrators-group`: the list alone decides.
fn list_alone(platform: &Platform) -> VmOptions {
    VmOptions::new()
        .stand_in_sign_in()
        .args_extra(&["--public-scheme", "http"])
        .platform(platform)
}

/// A platform database on `postgres` whose list names these people by
/// their ids, put there with the command on the host before the program
/// starts; the program started with `options`.
fn with_list(
    postgres: &HeldPostgres,
    name: &str,
    people: &[&User],
    options: impl Fn(&Platform) -> VmOptions,
) -> Vm {
    let platform = postgres.platform(name);
    let entries: Vec<Entry> = people.iter().map(|u| Entry::user(&u.id)).collect();
    let added = add_on_host(platform.url(), &entries);
    assert_eq!(
        code_of(&added),
        Some(0),
        "the harness's own setup: the first administrators by the command on the host\n{}",
        shown(&added)
    );
    Vm::start(&options(&platform))
}

/// `POST /v1/administrators` with this body as `by`, waiting as long as a
/// write the program gives up on.
fn lost_change(vm: &Vm, by: &User, body: &serde_json::Value) -> Request {
    vm.api_as(by)
        .request(PATH)
        .method("POST")
        .json(body)
        .timeout(LOST_WRITE_TIMEOUT)
}

/// Fails unless `answer` is `503` `unavailable` with `retry-after`.
fn assert_unavailable_retry(answer: &Response, context: &str) {
    assert!(
        answer.status == 503
            && answer.header("retry-after").is_some()
            && answer.json()["error"]["reason"] == "unavailable",
        "{context}: expected `503` `unavailable` with `retry-after`, nobody decided an administrator or not by what the program held, got\n{}",
        answer.describe()
    );
}

/// Meanwhile, for each of `people`: `GET /v1/administrators` is `503`
/// `unavailable` with `retry-after`, at once; `GET /admin/installation` is
/// the Dashboard's `503` page with `retry-after`.
fn assert_undecided(vm: &Vm, people: &[&User], what: &str) {
    for user in people {
        let context = format!("{what}: GET {PATH} as {:?} meanwhile", user.id);
        let answer = quickly(vm, &vm.api_as(user).request(PATH), &context);
        assert_unavailable_retry(&answer, &context);
        let dashboard = Dashboard::new(vm, user);
        let context = format!("{what}: GET {INSTALLATION} as {:?} meanwhile", user.id);
        let page = quickly(vm, &dashboard.navigation("GET", INSTALLATION), &context);
        assert!(
            page.status == 503
                && page.header("retry-after").is_some()
                && page
                    .header("content-type")
                    .is_some_and(|t| t.to_ascii_lowercase().starts_with("text/html")),
            "{context}: expected the Dashboard's `503` page with `retry-after`, got\n{}",
            page.describe()
        );
    }
}

/// `GET /v1/administrators` as `user` once it answers something but `503`,
/// within [`SETTLE`] of commits going through.
fn settled(vm: &Vm, user: &User, what: &str) -> Response {
    wait::within(SETTLE, Duration::from_millis(200), || {
        let answer = vm.api_as(user).get(PATH);
        if answer.status == 503 {
            Err(answer)
        } else {
            Ok(answer)
        }
    })
    .unwrap_or_else(|answer| {
        panic!(
            "{what}: expected the list settled within {SETTLE:?} of commits going through, as {:?} got\n{}",
            user.id,
            answer.describe()
        )
    })
}

#[test]
fn an_administrator_removed_after_disconnect_cannot_keep_their_authority() {
    let postgres = HeldPostgres::start();
    let vm = with_list(
        &postgres,
        "vm_platform_abandon_administrator",
        &[&alice(), &bob()],
        list_alone,
    );
    vm.api_as(&bob()).get(PATH).expect_status(200);
    abandon_write(
        &postgres,
        lost_change(&vm, &alice(), &change_body(&[], &[Entry::user("bob")])),
        vm.api_as(&bob()).request(PATH),
        "removing an administrator",
    );
    blackbox::assert_api_error(
        &settled(&vm, &bob(), "bob removed"),
        403,
        "not-an-administrator",
    );
    assert_eq!(keys(&list_of(&vm, &alice())), expected(&["user:alice"]));
    Dashboard::new(&vm, &bob())
        .navigation("GET", INSTALLATION)
        .send()
        .expect_status(403);
}

#[test]
fn a_removal_whose_answer_is_lost_decides_nobody_until_it_is_settled() {
    // Worst case while red: the removal is answered `200` at once or `503`
    // after the program's limit (about 20 s), then the first assertion
    // meanwhile fails at once; with the commits let through on the way out.
    let postgres = HeldPostgres::start();
    let vm = with_list(
        &postgres,
        "vm_platform_administrators_lost_removal",
        &[&alice(), &bob()],
        list_alone,
    );
    lose_held(
        &postgres,
        lost_change(&vm, &alice(), &change_body(&[], &[Entry::user("bob")])),
        "alice removes bob while commits are held",
    );
    assert_undecided(&vm, &[&alice(), &bob(), &carol()], "a removal");
    // Not an administrators' request: answered, taken as not one.
    let me = quickly(
        &vm,
        &vm.api_as(&alice()).request("/v1/me"),
        "GET /v1/me as alice meanwhile",
    );
    assert_eq!(me.status, 200, "GET /v1/me meanwhile\n{}", me.describe());
    assert_eq!(
        me.json()["platform_administrator"],
        false,
        "taken as not one meanwhile: {}",
        me.describe()
    );
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    let removed = settled(&vm, &bob(), "the removed one");
    assert_eq!(
        (removed.status, removed.json()["error"]["reason"].clone()),
        (403, serde_json::json!("not-an-administrator")),
        "the removal landed: bob is refused\n{}",
        removed.describe()
    );
    let remover = settled(&vm, &alice(), "the remover");
    assert_eq!(remover.status, 200, "{}", remover.describe());
    assert_eq!(
        keys(&list_of(&vm, &alice())),
        expected(&["user:alice"]),
        "the list has the change"
    );
    assert_eq!(
        vm.api_as(&carol()).get(PATH).status,
        403,
        "somebody who was never one is refused again"
    );
}

#[test]
fn an_addition_whose_answer_is_lost_answers_the_added_one_only_once_settled() {
    // Worst case while red: the addition is answered `200` at once or `503`
    // after the program's limit (about 20 s), then carol is answered `200`
    // or `403` meanwhile and the test fails at once.
    let postgres = HeldPostgres::start();
    let vm = with_list(
        &postgres,
        "vm_platform_administrators_lost_addition",
        &[&alice()],
        list_alone,
    );
    lose_held(
        &postgres,
        lost_change(&vm, &alice(), &change_body(&[Entry::user("carol")], &[])),
        "alice adds carol while commits are held",
    );
    assert_undecided(&vm, &[&carol(), &alice(), &bob()], "an addition");
    let me = quickly(
        &vm,
        &vm.api_as(&carol()).request("/v1/me"),
        "GET /v1/me as carol meanwhile",
    );
    assert_eq!(me.status, 200, "{}", me.describe());
    assert_eq!(
        me.json()["platform_administrator"],
        false,
        "{}",
        me.describe()
    );
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    let added = settled(&vm, &carol(), "the added one");
    assert_eq!(
        added.status,
        200,
        "the addition landed\n{}",
        added.describe()
    );
    assert_eq!(
        keys(&list_of(&vm, &alice())),
        expected(&["user:alice", "user:carol"]),
        "the list has the change"
    );
    let never = settled(&vm, &bob(), "somebody never on the list");
    assert_eq!(never.status, 403, "{}", never.describe());
}

#[test]
fn a_member_of_the_stand_in_s_group_is_answered_throughout() {
    // Worst case while red: the removal is answered after the program's
    // limit (about 20 s), then the Group's member is answered `503` and the
    // test fails at once.
    let postgres = HeldPostgres::start();
    let vm = with_list(
        &postgres,
        "vm_platform_administrators_lost_group",
        &[&alice(), &bob()],
        |platform| stand_in_options().platform(platform),
    );
    lose_held(
        &postgres,
        lost_change(&vm, &alice(), &change_body(&[], &[Entry::user("bob")])),
        "alice removes bob while commits are held",
    );
    let context = "the Group's member meanwhile";
    let answer = quickly(&vm, &vm.api_as(&administrator()).request(PATH), context);
    assert_eq!(
        answer.status,
        200,
        "{context}: `--administrators-group` decides throughout\n{}",
        answer.describe()
    );
    let unlisted = quickly(
        &vm,
        &vm.api_as(&bob()).request(PATH),
        "GET as bob meanwhile",
    );
    assert_unavailable_retry(&unlisted, "bob, whom the list may still name, meanwhile");
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    let answer = vm.api_as(&administrator()).get(PATH);
    assert_eq!(answer.status, 200, "{}", answer.describe());
}

/// Fails unless `GET /v1/administrators` with `credential` is answered at
/// once with `503` `unavailable` and `retry-after`: never `403`
/// `not-an-administrator` on what the program held.
fn assert_undecided_with(at: &blackbox::sessions::Installation, credential: &str, what: &str) {
    let answer = quickly(
        &at.vm,
        &blackbox::tool::bearer(&at.vm, PATH, credential),
        what,
    );
    assert_unavailable_retry(&answer, what);
}

#[test]
fn a_connection_whose_answer_is_lost_answers_nobody_it_names_not_an_administrator() {
    // Red now (not run before this round). Worst case while red: `PUT
    // /v1/oidc` is answered after the program's limit (about 20 s), or
    // Grace is answered `403` meanwhile, which fails at once.
    use blackbox::connection::Connection;
    use blackbox::scenario::ADMINISTRATORS;
    use blackbox::sessions::{ADA, GRACE, Installation, ada_administrator, grace, oidc_options};
    let postgres = HeldPostgres::start();
    let options = oidc_options()
        .platform(&postgres.platform("vm_platform_lost_connection"))
        .args_extra(&["--session-renewal", "86400"]);
    let at = Installation::from(
        blackbox::oidc::Provider::start(&[ada_administrator(), grace()]),
        &options,
    );
    let ada = at.tool_credential_for(ADA);
    let grace = at.tool_credential_for(GRACE);
    let before = blackbox::tool::bearer(&at.vm, PATH, &grace).send();
    assert_eq!(before.status, 403, "before: {}", before.describe());
    let named = Connection::to(&at.provider)
        .administrators(&[Entry::group(ADMINISTRATORS), Entry::user(GRACE)]);
    lose_held(
        &postgres,
        at.vm
            .api_request("/v1/oidc")
            .method("PUT")
            .bearer(&ada)
            .json(&named.body())
            .timeout(LOST_WRITE_TIMEOUT),
        "a connection naming Grace while commits are held",
    );
    assert_undecided_with(&at, &grace, "Grace meanwhile");
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    let after = wait::poll_until(
        SETTLE,
        Duration::from_millis(200),
        || blackbox::tool::bearer(&at.vm, PATH, &grace).send(),
        |r| r.status != 503,
    );
    assert_eq!(after.status, 200, "once settled: {}", after.describe());
}

#[test]
fn a_renewal_that_binds_a_pending_address_whose_answer_is_lost_answers_nobody_not_an_administrator()
{
    // Red now (not run before this round). Slow by nature (about 90 s):
    // the first session renews after 60 s and its write is given up after
    // the program's limit (20 s), while the second, begun 30 s after the
    // first, is not due. Worst case while red: as long, then Grace's other
    // session is answered `403` meanwhile, which fails at once.
    use blackbox::sessions::{
        ADA, GRACE, Installation, ada_administrator, grace, oidc_options, post_as_tool, wait_past,
    };
    use std::time::Instant;
    const RENEWAL: Duration = Duration::from_secs(60);
    let postgres = HeldPostgres::start();
    let options = oidc_options()
        .platform(&postgres.platform("vm_platform_lost_binding"))
        .args_extra(&["--session-renewal", "60"]);
    let at = Installation::from(
        blackbox::oidc::Provider::start(&[ada_administrator(), grace()]),
        &options,
    );
    let ada = at.tool_credential_for(ADA);
    let added = post_as_tool(
        &at,
        &ada,
        PATH,
        &change_body(&[Entry::email("grace.new@example.test")], &[]),
    );
    assert_eq!(added.status, 200, "{}", added.describe());
    // Two sessions of Grace's, the second begun 30 s after the first, so
    // that the first renews (and binds) and its answer is lost while the
    // second is not due.
    let first = at.tool_credential_for(GRACE);
    let first_at = Instant::now();
    wait_past(first_at, Duration::from_secs(30));
    let second = at.tool_credential_for(GRACE);
    let second_at = Instant::now();
    at.provider.set_email(GRACE, Some("grace.new@example.test"));
    wait_past(first_at, RENEWAL);
    assert!(
        second_at.elapsed() < RENEWAL - Duration::from_secs(25),
        "the harness's own timing: the second session is not due yet"
    );
    lose_held(
        &postgres,
        blackbox::tool::bearer(&at.vm, "/v1/me", &first).timeout(LOST_WRITE_TIMEOUT),
        "the renewal that brings Grace's new address while commits are held",
    );
    assert!(
        second_at.elapsed() < RENEWAL,
        "the harness's own timing: the second session is still not due"
    );
    assert_undecided_with(&at, &second, "Grace's other session meanwhile");
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
}
