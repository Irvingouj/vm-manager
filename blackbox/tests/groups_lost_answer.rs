//! A change of a Group of the platform whose answer is lost (CONTRACT.md,
//! "Groups of the platform: A Group of the platform", "What a decision
//! costs", and "A write whose answer is lost"), with the stand-in and a
//! Postgres whose commits the harness holds: a change of the members, and
//! the removal of the Group, answered `503` `unavailable` while the commit
//! waits. Meanwhile nothing that an entry naming the Group decides is
//! decided on a guess: an operation on a Resource the Group holds a Grant
//! on is refused `grants-unknown`, opening an Application shared with it
//! is `503` with `retry-after`, and an administrators' request, the Group
//! being on the list, is `503` `unavailable` with `retry-after`; what a
//! User is told of their own Groups of the platform is not guessed either
//! (`GET /v1/me` and `vibe whoami`, with the stand-in; `<sign-in
//! address>/me`, with the rig's provider). Once
//! commits go through, the platform database decides, within the bound of
//! that section.
//!
//! These tests are slow by nature: the program gives up on a write after
//! its limit for an operation on the platform database.

use std::thread;
use std::time::Duration;

use blackbox::administrators::{Entry, change_body, change_ok};
use blackbox::dashboard::Dashboard;
use blackbox::groups::{add_users, create_ok, grant_ok, group_path, members_path};
use blackbox::lost_answer::{
    HeldPostgres, LOST_WRITE_TIMEOUT, SETTLE, abandon_write, answer_of, assert_503_retry, call,
    call_request, host_call_refused, lose_held, quickly, who,
};
use blackbox::people::{administrator, alice, bob, carol};
use blackbox::postgres::Platform;
use blackbox::resources::{body, connection, reader_direct, writer_direct};
use blackbox::scenario::{CONTACT, Scenario, assert_refusal, assert_rows, op};
use blackbox::sessions::{
    ADA, GRACE, Installation, ada_administrator, grace, oidc_options, post_as_tool,
};
use blackbox::sharing::{TRACED, create_unshared, open, platform_group, share_ok};
use blackbox::tool::{Machine, bearer, signed_in_as};
use blackbox::{Request, Response, User, Vm, VmOptions, assert_api_error, wait};
use serde_json::{Value, json};

const RESOURCE: &str = "devops";
const CREW: &str = "crew";
const APP: &str = "incident-board";

/// The program on `platform` (sessions renewed once a day), `devops` over
/// a read and a write login, `board` declaring it at `read`, [`APP`] made
/// by alice, and [`CREW`] holding `read` on `devops`, [`APP`] shared with
/// it and on the administrators' list, with these members.
fn world(platform: &Platform, members: &[&str]) -> (Scenario, String) {
    let s = Scenario::start_with(&VmOptions::new().platform(platform).args_extra(&[
        "--session-renewal",
        "86400",
        "--public-scheme",
        "http",
    ]));
    let reader = reader_direct(&s.db);
    let writer = writer_direct(&s.db);
    s.register_body(
        RESOURCE,
        &body(RESOURCE, &connection(&s.db, &reader, Some(&writer), None)),
    );
    s.install("board", "operations.js", &[(RESOURCE, "read")]);
    create_unshared(&s.vm, &alice().in_groups(&["staff"]), APP, TRACED);
    create_ok(&s.vm, CREW, None);
    if !members.is_empty() {
        add_users(&s.vm, CREW, members);
    }
    grant_ok(&s.vm, RESOURCE, CREW, "read");
    share_ok(
        &s.vm.api_as(&alice().in_groups(&["staff"])),
        &s.vm,
        APP,
        &json!({ "add": [platform_group(CREW)] }),
    );
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(&[Entry::platform_group(CREW)], &[]),
    );
    (s, reader.role)
}

/// A change of [`CREW`]'s members as the administrator, waiting as long as
/// a write the program gives up on.
fn lost_members(vm: &Vm, body: &Value) -> Request {
    vm.api_as(&administrator())
        .request(&members_path(CREW))
        .method("POST")
        .json(body)
        .timeout(LOST_WRITE_TIMEOUT)
}

/// Meanwhile, as `user` (whose operation is the first one made as them
/// while commits are held): the operation is refused `grants-unknown` at
/// the moment of the call; opening [`APP`] is `503` with `retry-after`;
/// `GET /v1/administrators` is `503` `unavailable` with `retry-after`;
/// `vibe whoami` on `machine` (signed in as `user`) ends as on any `503` of
/// the API: exit code `1`, the API's reason `unavailable`.
fn assert_undecided(vm: &Vm, user: &User, machine: &Machine, what: &str) {
    let request = call_request(vm, user, "board", &op("query", &who()));
    let (decided, answer) = thread::scope(|scope| {
        let sending = scope.spawn(move || request.try_send());
        let decided = host_call_refused(vm, &user.id, "grants-unknown");
        (decided, sending.join().unwrap())
    });
    decided.unwrap_or_else(|e| panic!("{what}: {e}"));
    let answer = answer.unwrap_or_else(|e| panic!("{what}: no answer ({e})"));
    assert_refusal(
        &answer_of(vm, &answer, what),
        "grants-unknown",
        &json!({ "resource": RESOURCE }),
        &format!("{what}: an operation meanwhile, never decided on a guess"),
    );
    let opened = quickly(
        vm,
        &vm.request(APP, "/hello")
            .as_user(user)
            .header("accept", "application/json"),
        &format!("{what}: opening {APP} meanwhile"),
    );
    assert_503_retry(&opened, &format!("{what}: opening {APP} meanwhile"));
    let listed = quickly(
        vm,
        &vm.api_as(user).request("/v1/administrators"),
        &format!("{what}: an administrators' request meanwhile"),
    );
    assert!(
        listed.status == 503
            && listed.header("retry-after").is_some()
            && listed.json()["error"]["reason"] == "unavailable",
        "{what}: expected `503` `unavailable` with `retry-after` for an administrators' request meanwhile, got\n{}",
        listed.describe()
    );
    // Who may see the Application is decided by the entry naming the
    // Group: its API record and its Dashboard page are not answered on a
    // guess either; nor is what a User is told of their own Groups of the
    // platform (CONTRACT.md, "What a decision costs"). Each is checked, and
    // the test says every one that failed.
    let unavailable = |r: &Response| {
        r.status == 503
            && r.header("retry-after").is_some()
            && r.json()["error"]["reason"] == "unavailable"
    };
    let mut failed: Vec<String> = Vec::new();
    for (target, page) in [
        (format!("/v1/applications/{APP}"), false),
        (format!("/applications/{APP}"), true),
        ("/v1/me".to_owned(), false),
    ] {
        let context = format!("{what}: GET {target} meanwhile");
        let request = if page {
            Dashboard::new(vm, user).navigation("GET", &target)
        } else {
            vm.api_as(user).request(&target)
        };
        let answer = quickly(vm, &request, &context);
        let held = if page {
            answer.status == 503 && answer.header("retry-after").is_some()
        } else {
            unavailable(&answer)
        };
        if !held {
            failed.push(format!(
                "{context}: expected `503` with `retry-after`{}, got\n{}",
                if page { "" } else { " (`unavailable`)" },
                answer.describe()
            ));
        }
    }
    let whoami = machine.run(&["whoami", "--json"]);
    let ended_as_on_a_503 = whoami.code == Some(1)
        && serde_json::from_str::<Value>(&whoami.stdout)
            .is_ok_and(|v| v["error"]["reason"] == "unavailable");
    if !ended_as_on_a_503 {
        failed.push(format!(
            "{what}: expected `vibe whoami` meanwhile to end as on any `503` of the API (exit code 1, `unavailable`), got\n{}",
            whoami.describe()
        ));
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Fails unless `vibe whoami --json` on `machine` gives these
/// `platform_groups` (the program settled).
fn assert_whoami(machine: &Machine, expected: &Value, what: &str) {
    assert_eq!(
        &machine.run(&["whoami", "--json"]).ok_json()["platform_groups"],
        expected,
        "{what}: `vibe whoami` once settled"
    );
}

/// `platform_groups` of `GET /v1/me` as `user` once it is answered `200`,
/// within [`SETTLE`] of commits going through.
fn platform_groups_settled(vm: &Vm, user: &User, what: &str) -> Value {
    let me = wait::poll_until(
        SETTLE,
        Duration::from_millis(300),
        || vm.api_as(user).me(),
        |me| me.status != 503,
    );
    assert_eq!(
        me.status,
        200,
        "{what}: GET /v1/me once settled\n{}",
        me.describe()
    );
    me.json()["platform_groups"].clone()
}

/// `user`'s operation once it is not refused `grants-unknown`, within
/// [`SETTLE`] of commits going through.
fn settled(vm: &Vm, user: &User, what: &str) -> Value {
    wait::poll_until(
        SETTLE,
        Duration::from_millis(300),
        || call(vm, user, "board", &op("query", &who()), what),
        |answer| answer["refused"]["refusal"]["reason"] != "grants-unknown",
    )
}

/// Fails unless `user` is refused everything [`CREW`] gave.
fn assert_out(s: &Scenario, user: &User, what: &str) {
    let answer = settled(&s.vm, user, what);
    assert_refusal(
        &answer,
        "no-grant",
        &json!({ "resource": RESOURCE, "user": user.id, "needed": "read", "held": null, "through": null, "contact": CONTACT }),
        what,
    );
    assert_eq!(
        platform_groups_settled(&s.vm, user, what),
        json!([]),
        "{what}: the database's Groups of the platform"
    );
    let opened: Response = open(&s.vm, user, APP);
    assert_eq!(opened.status, 403, "{what}\n{}", opened.describe());
    let record = s.vm.api_as(user).get_application(APP);
    assert!(
        matches!(record.status, 403 | 404),
        "{what}: the usual refusal of GET /v1/applications/{APP}\n{}",
        record.describe()
    );
    let page = Dashboard::new(&s.vm, user)
        .navigation("GET", &format!("/applications/{APP}"))
        .send();
    assert!(
        matches!(page.status, 403 | 404),
        "{what}: the usual refusal of the Dashboard's page of {APP}\n{}",
        page.describe()
    );
    assert_api_error(
        &s.vm.api_as(user).get("/v1/administrators"),
        403,
        "not-an-administrator",
    );
}

/// Fails unless `user` holds everything [`CREW`] gives.
fn assert_in(s: &Scenario, reader: &str, user: &User, what: &str) {
    let answer = settled(&s.vm, user, what);
    assert_rows(&answer, &["who"], &json!([[reader]]), what);
    assert_eq!(
        platform_groups_settled(&s.vm, user, what),
        json!([CREW]),
        "{what}: the database's Groups of the platform"
    );
    let opened = open(&s.vm, user, APP);
    assert_eq!(opened.status, 200, "{what}\n{}", opened.describe());
    let record = s.vm.api_as(user).get_application(APP);
    assert_eq!(record.status, 200, "{what}\n{}", record.describe());
    Dashboard::new(&s.vm, user).details(APP);
    assert_eq!(
        s.vm.api_as(user).get("/v1/administrators").status,
        200,
        "{what}"
    );
}

/// Ask each affected decision separately. A stale success must fail on
/// the first observation even if a later read would repair the memory.
fn assert_lost_rights(s: &Scenario, user: &User) {
    let decisions = wait::poll_until(
        SETTLE,
        Duration::from_millis(200),
        || {
            let query = call(
                &s.vm,
                user,
                "board",
                &op("query", &who()),
                "after disconnect",
            );
            let grant = query["refused"]["refusal"]["reason"].clone();
            let app = open(&s.vm, user, APP);
            let admin = s.vm.api_as(user).get("/v1/administrators");
            assert!(
                (grant == "no-grant" || grant == "grants-unknown")
                    && matches!(app.status, 403 | 503)
                    && matches!(admin.status, 403 | 503),
                "after commit: query {query}, Application {}, administrators {}",
                app.status,
                admin.status
            );
            (grant, app.status, admin.status)
        },
        |(grant, app, admin)| grant == "no-grant" && *app == 403 && *admin == 403,
    );
    assert_eq!(decisions, (json!("no-grant"), 403, 403));
}

#[test]
fn a_member_removed_after_disconnect_loses_every_right_the_group_gave() {
    let postgres = HeldPostgres::start();
    let (s, reader) = world(
        &postgres.platform("vm_platform_abandon_member"),
        &["bob", "carol"],
    );
    assert_in(&s, &reader, &bob(), "before");
    abandon_write(
        &postgres,
        lost_members(&s.vm, &json!({"remove":[{"user":"bob"}]})),
        s.vm.api_as(&bob()).request("/v1/me"),
        "removing a member",
    );
    assert_lost_rights(&s, &bob());
    assert_out(&s, &bob(), "bob was removed");
    assert_in(&s, &reader, &carol(), "carol remained a member");
}

#[test]
fn a_group_removed_after_disconnect_cannot_leave_rights_to_its_namesake() {
    let postgres = HeldPostgres::start();
    let (s, reader) = world(&postgres.platform("vm_platform_abandon_group"), &["bob"]);
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(&[Entry::user(&administrator().id)], &[]),
    );
    let owner = s.vm.api_as(&alice().in_groups(&["staff"]));
    blackbox::sharing::contributors_ok(&owner, &s.vm, APP, &json!({"add":[platform_group(CREW)]}));
    assert_in(&s, &reader, &bob(), "before");
    abandon_write(
        &postgres,
        s.admin().request(&group_path(CREW)).method("DELETE"),
        owner.request(&format!("/v1/applications/{APP}")),
        "removing a Group with dependent entries",
    );
    assert_lost_rights(&s, &bob());
    assert_out(&s, &bob(), "the Group was removed");
    assert_api_error(
        &blackbox::groups::show(&s.vm, &administrator(), CREW),
        404,
        "not-found",
    );
    let application = owner.application(APP);
    for list in ["shared_with", "contributors"] {
        assert!(
            !blackbox::sharing::keys(&application[list])
                .contains(&"platform-group:crew".to_owned())
        );
    }
    assert!(blackbox::holders::grants_on(&s.admin(), RESOURCE).is_empty());
    create_ok(&s.vm, CREW, None);
    add_users(&s.vm, CREW, &["bob"]);
    assert_lost_rights(&s, &bob());
}

#[test]
fn an_addition_whose_answer_is_lost_gives_nothing_on_a_guess_until_settled() {
    // Worst case while red: making the Group is `404` and the test fails
    // at once; with the program of #112, the addition is answered after
    // the program's limit (about 20 s) and a check meanwhile fails at once.
    let postgres = HeldPostgres::start();
    let (s, reader) = world(&postgres.platform("vm_platform_groups_lost_addition"), &[]);
    let machine = signed_in_as(&s.vm, &carol());
    lose_held(
        &postgres,
        lost_members(&s.vm, &json!({ "add": [{ "user": "carol" }] })),
        "carol added while commits are held",
    );
    assert_undecided(&s.vm, &carol(), &machine, "an addition");
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    assert_in(&s, &reader, &carol(), "the addition landed");
    assert_whoami(&machine, &json!([CREW]), "the addition landed");
}

#[test]
fn a_removal_of_a_member_whose_answer_is_lost_keeps_nothing_on_a_guess_until_settled() {
    // Worst case while red: as above.
    let postgres = HeldPostgres::start();
    let (s, _) = world(
        &postgres.platform("vm_platform_groups_lost_member_removal"),
        &["bob"],
    );
    let machine = signed_in_as(&s.vm, &bob());
    lose_held(
        &postgres,
        lost_members(&s.vm, &json!({ "remove": [{ "user": "bob" }] })),
        "bob taken out while commits are held",
    );
    assert_undecided(&s.vm, &bob(), &machine, "a member taken out");
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    assert_out(&s, &bob(), "the removal landed");
    assert_whoami(&machine, &json!([]), "the removal landed");
}

#[test]
fn the_removal_of_a_group_whose_answer_is_lost_keeps_nothing_on_a_guess_until_settled() {
    // Worst case while red: as above.
    let postgres = HeldPostgres::start();
    let (s, _) = world(
        &postgres.platform("vm_platform_groups_lost_group_removal"),
        &["bob", "carol"],
    );
    // So that the administrators' list is not left empty by the removal.
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(&[Entry::user(&administrator().id)], &[]),
    );
    let machine = signed_in_as(&s.vm, &bob());
    lose_held(
        &postgres,
        s.vm.api_as(&administrator())
            .request(&group_path(CREW))
            .method("DELETE")
            .timeout(LOST_WRITE_TIMEOUT),
        "the Group removed while commits are held",
    );
    assert_undecided(&s.vm, &bob(), &machine, "a Group removed");
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    assert_out(&s, &carol(), "the removal of the Group landed");
    assert_whoami(&machine, &json!([]), "the removal of the Group landed");
    assert_api_error(
        &blackbox::groups::show(&s.vm, &administrator(), CREW),
        404,
        "not-found",
    );
}

#[test]
fn the_sign_in_address_s_me_is_a_plain_503_until_a_lost_change_is_settled() {
    // Worst case while red: the change is answered after the program's
    // limit (about 20 s) and `/me` meanwhile is `200`, which fails at once.
    let postgres = HeldPostgres::start();
    let options = oidc_options()
        .platform(&postgres.platform("vm_platform_groups_lost_me"))
        .application("honest", "honest.js")
        .args_extra(&["--session-renewal", "86400"]);
    let at = Installation::from(
        blackbox::oidc::Provider::start(&[ada_administrator(), grace()]),
        &options,
    );
    // Ada, a Platform administrator through the directory's Group, makes
    // the Group with Grace in it; Grace signs in in her browser.
    let ada = at.tool_credential_for(ADA);
    let made = post_as_tool(&at, &ada, "/v1/groups", &json!({ "name": CREW }));
    assert_eq!(made.status, 201, "making {CREW}\n{}", made.describe());
    let added = post_as_tool(
        &at,
        &ada,
        &members_path(CREW),
        &json!({ "add": [{ "user": GRACE }] }),
    );
    assert_eq!(added.status, 200, "adding Grace\n{}", added.describe());
    let mut browser = at.browser_as(GRACE);
    at.sign_in(&mut browser, "honest", "/");
    let before = at.me(&mut browser);
    assert_eq!(before.status, 200, "{}", before.describe());
    assert_eq!(before.json()["platform_groups"], json!([CREW]), "before");
    lose_held(
        &postgres,
        bearer(&at.vm, &members_path(CREW), &ada)
            .method("POST")
            .json(&json!({ "remove": [{ "user": GRACE }] }))
            .timeout(LOST_WRITE_TIMEOUT),
        "Grace taken out while commits are held",
    );
    let meanwhile = at.me(&mut browser);
    assert!(
        meanwhile.status == 503 && meanwhile.header("retry-after").is_some(),
        "expected `<sign-in address>/me` meanwhile to be the plain `503` page with `retry-after`, got\n{}",
        meanwhile.describe()
    );
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    let after = wait::poll_until(
        SETTLE,
        Duration::from_millis(300),
        || at.me(&mut browser),
        |me| me.status != 503,
    );
    assert_eq!(after.status, 200, "once settled\n{}", after.describe());
    assert_eq!(
        after.json()["platform_groups"],
        json!([]),
        "once settled: the database's Groups of the platform"
    );
}

/// Fails unless `answer` is `503` `unavailable` with `retry-after`.
fn assert_unavailable(answer: &Response, what: &str) {
    assert!(
        answer.status == 503
            && answer.header("retry-after").is_some()
            && answer.json()["error"]["reason"] == "unavailable",
        "{what}: expected `503` `unavailable` with `retry-after`, never `403` and never done, got\n{}",
        answer.describe()
    );
}

#[test]
fn a_contributor_only_through_a_group_of_the_platform_is_answered_503_while_its_members_are_unknown()
 {
    // Red now: carol's `GET /v1/applications` is `200`. Worst case while red: a
    // request meanwhile is answered on a guess (`200` or `403`), or a
    // change waits on the held commit and `quickly` fails after its bound.
    let postgres = HeldPostgres::start();
    let (s, _) = world(
        &postgres.platform("vm_platform_groups_lost_contributor"),
        &["carol"],
    );
    let alice = alice().in_groups(&["staff"]);
    let made = s.vm.api_as(&alice).post(
        &format!("/v1/applications/{APP}/contributors"),
        &json!({ "add": [platform_group(CREW)] }),
    );
    assert_eq!(
        made.status,
        200,
        "{CREW} a Contributor\n{}",
        made.describe()
    );
    lose_held(
        &postgres,
        lost_members(&s.vm, &json!({ "add": [{ "user": "bob" }] })),
        "bob added while commits are held",
    );
    let carol = carol();
    let api = s.vm.api_as(&carol);
    let listing = quickly(
        &s.vm,
        &api.request("/v1/applications"),
        "carol's GET /v1/applications meanwhile",
    );
    assert_unavailable(&listing, "carol's GET /v1/applications meanwhile");
    let page = quickly(
        &s.vm,
        &Dashboard::new(&s.vm, &carol).navigation("GET", "/"),
        "carol's list of Applications on the Dashboard meanwhile",
    );
    assert_503_retry(
        &page,
        "carol's list of Applications on the Dashboard meanwhile",
    );
    for list in ["sharing", "contributors"] {
        let what = format!("carol's change of {list} meanwhile");
        let changed = quickly(
            &s.vm,
            &api.request(&format!("/v1/applications/{APP}/{list}"))
                .method("POST")
                .json(&json!({ "add": [{ "user": "eve" }] })),
            &what,
        );
        assert_unavailable(&changed, &what);
    }
    for target in [
        format!("/v1/applications/{APP}/versions"),
        format!("/v1/applications/{APP}/logs"),
    ] {
        let what = format!("carol's GET {target} meanwhile");
        assert_unavailable(&quickly(&s.vm, &api.request(&target), &what), &what);
    }
    // A listing of Applications is decided by every Application's entries:
    // `503` for everyone who asks, alice (a Contributor by her own entry)
    // included ("What a decision costs").
    let hers = quickly(
        &s.vm,
        &s.vm.api_as(&alice).request("/v1/applications"),
        "alice's GET /v1/applications meanwhile",
    );
    assert_unavailable(&hers, "alice's GET /v1/applications meanwhile");
    let page = quickly(
        &s.vm,
        &Dashboard::new(&s.vm, &alice).navigation("GET", "/"),
        "alice's list of Applications on the Dashboard meanwhile",
    );
    assert_503_retry(
        &page,
        "alice's list of Applications on the Dashboard meanwhile",
    );
    // Her decision about one Application, by her own entry, is not held
    // back. A read, since a write would wait on the held commit.
    let hers = quickly(
        &s.vm,
        &s.vm
            .api_as(&alice)
            .request(&format!("/v1/applications/{APP}/versions")),
        "alice's GET versions meanwhile",
    );
    assert_eq!(
        hers.status,
        200,
        "alice, a Contributor by her own entry, is answered meanwhile\n{}",
        hers.describe()
    );
    postgres.let_through();
    postgres.wait_until_none_waiting("once commits go through");
    let after = wait::poll_until(
        SETTLE,
        Duration::from_millis(300),
        || s.vm.api_as(&alice).get_application(APP),
        |r| r.status != 503,
    );
    assert_eq!(after.status, 200, "{}", after.describe());
    let body = after.json();
    for member in ["contributors", "shared_with"] {
        assert!(
            !blackbox::sharing::keys(&body[member]).contains(&"user:eve".to_owned()),
            "{member}: carol's change meanwhile was not done: {body}"
        );
    }
}
