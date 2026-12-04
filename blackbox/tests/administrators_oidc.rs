//! The administrators' list with OIDC and the harness's identity provider
//! (CONTRACT.md, "The administrators' list, and Group information that is
//! missing: The list" and "Connecting OIDC names the first"): an address
//! named when connecting is pending until the person who has it signs in,
//! and their session is an administrator's from its first request, in no
//! Group; the entry is then theirs, with the same `added_by` and
//! `added_at`, and `pending-email-bound` says so; the address decides once;
//! a token with `email_verified` `false` binds nothing; a renewal that
//! brings the address binds; a pending entry of someone already on the list
//! goes; a connection that would leave the list empty is `409`
//! `no-administrator`; a re-connection with no `administrators` leaves the
//! list; a known address is kept as the person; two people with one
//! address are `ambiguous-email`; someone whose provider said it did not
//! check their address is known by no address (kept pending, not counted
//! among two, removed by address as the pending entry only, known again
//! from a sign-in that says `true`).

use std::time::{Duration, Instant};

use blackbox::admin_pages::{INSTALLATION, assert_admin_link};
use blackbox::administrators::{BY_SETUP_CREDENTIAL, Entry, PATH, change_body, entry_named, keys};
use blackbox::assert_api_error;
use blackbox::connection::{
    Connection, connect_signed_in, installation_of, put_oidc, setup_credential, shown,
};
use blackbox::dashboard::{oidc_page, oidc_sign_in};
use blackbox::oidc::{Person, Provider};
use blackbox::sessions::{
    ADA, GRACE, Installation, ada, ada_administrator, grace, me_as_tool, oidc_options,
    post_as_tool, wait_past,
};
use blackbox::sharing::expected;
use blackbox::tool::{Machine, bearer};
use serde_json::{Value, json};

const ADA_EMAIL: &str = "ada@example.test";
const GRACE_EMAIL: &str = "grace@example.test";
/// A second person at the provider with Ada's address.
const TWIN: &str = "00u-ada-twin";
/// Two people at the provider who share one address.
const SHARED_ONE: &str = "00u-shared-1";
const SHARED_TWO: &str = "00u-shared-2";
const SHARED_EMAIL: &str = "shared@example.test";

/// The program beside a provider with these people, OIDC not connected.
fn unconnected(people: &[Person]) -> Installation {
    Installation::unconnected(Provider::start(people), &oidc_options())
}

/// The list as `GET /v1/administrators` answers it with this credential,
/// which must be `200`.
fn list_with(at: &Installation, credential: &str) -> Value {
    let answer = bearer(&at.vm, PATH, credential).send();
    assert_eq!(answer.status, 200, "{}", shown(&answer, &[]));
    answer.json()["administrators"].clone()
}

#[test]
fn an_address_named_when_connecting_is_pending_until_its_person_signs_in_as_an_administrator() {
    // Red now: connect-oidc has no --administrator-email; nothing is pending.
    let at = unconnected(&[ada(), grace()]);
    let printed =
        at.connect(&Connection::to(&at.provider).administrators(&[Entry::email(ADA_EMAIL)]));
    let pending = entry_named(&printed["administrators"], &format!("email:{ADA_EMAIL}")).clone();
    assert_eq!(pending["pending"], true, "{printed}");
    assert_eq!(pending["added_by"], BY_SETUP_CREDENTIAL, "{printed}");
    assert_eq!(
        keys(&printed["administrators"]),
        expected(&[&format!("email:{ADA_EMAIL}")]),
        "the one entry named: {printed}"
    );

    // Ada signs in at the Dashboard: the session's first request is an
    // administrator's, though she is in no administrators' Group.
    let mut browser = at.browser_as(ADA);
    let (_, first) = oidc_sign_in(&at, &mut browser);
    assert_admin_link(&first, "Ada's first page after her sign-in");
    oidc_page(
        &at,
        &mut browser,
        INSTALLATION,
        200,
        "an administrator's page in the same session",
    );
    at.assert_logged(
        "pending-email-bound",
        &[
            ("list", json!("administrators")),
            ("user", json!(ADA)),
            ("email", json!(ADA_EMAIL)),
        ],
    );

    let credential = at.tool_credential_for(ADA);
    let who = me_as_tool(&at, &credential);
    assert_eq!(who["platform_administrator"], true, "{who}");
    assert_eq!(
        who["groups"],
        json!(["finance"]),
        "in no administrators' Group"
    );
    let list = list_with(&at, &credential);
    assert_eq!(keys(&list), expected(&[&format!("user:{ADA}")]), "{list}");
    let entry = entry_named(&list, &format!("user:{ADA}"));
    assert_eq!(entry["added_by"], pending["added_by"], "the same added_by");
    assert_eq!(entry["added_at"], pending["added_at"], "the same added_at");
    assert_eq!(entry["name"], "Ada Lovelace", "{entry}");
    assert_eq!(entry["email"], ADA_EMAIL, "{entry}");

    // Grace, who has another address, is no administrator.
    let grace = at.tool_credential_for(GRACE);
    assert_eq!(me_as_tool(&at, &grace)["platform_administrator"], false);
}

#[test]
fn the_address_decides_once_and_a_later_person_with_it_gets_nothing() {
    // Red now: nothing is pending.
    let twin = Person::new(TWIN).named("Ada's twin").email(ADA_EMAIL);
    let at = unconnected(&[ada(), twin]);
    at.connect(&Connection::to(&at.provider).administrators(&[Entry::email(ADA_EMAIL)]));
    let ada = at.tool_credential_for(ADA);
    assert_eq!(me_as_tool(&at, &ada)["platform_administrator"], true);
    let twin = at.tool_credential_for(TWIN);
    assert_eq!(
        me_as_tool(&at, &twin)["platform_administrator"],
        false,
        "the second person with the address gets nothing"
    );
    assert_eq!(
        keys(&list_with(&at, &ada)),
        expected(&[&format!("user:{ADA}")])
    );
    // A changed address at the provider changes nothing.
    at.provider.set_email(ADA, Some("ada.new@example.test"));
    let again = at.tool_credential_for(ADA);
    assert_eq!(me_as_tool(&at, &again)["platform_administrator"], true);
}

#[test]
fn an_address_the_provider_says_it_did_not_check_binds_nothing() {
    // Red now: nothing is pending, no record.
    let unchecked = ada().email_verified(false);
    let at = unconnected(&[unchecked, grace()]);
    at.connect(
        &Connection::to(&at.provider)
            .administrators(&[Entry::email(ADA_EMAIL), Entry::email(GRACE_EMAIL)]),
    );
    let ada = at.tool_credential_for(ADA);
    assert_eq!(
        me_as_tool(&at, &ada)["platform_administrator"],
        false,
        "`email_verified` false binds nothing"
    );
    let record = at.assert_logged(
        "pending-email-not-bound",
        &[
            ("list", json!("administrators")),
            ("user", json!(ADA)),
            ("email", json!(ADA_EMAIL)),
            ("reason", json!("not-verified")),
        ],
    );
    // Grace's token has no `email_verified`: it binds.
    let grace = at.tool_credential_for(GRACE);
    assert_eq!(me_as_tool(&at, &grace)["platform_administrator"], true);
    let list = list_with(&at, &grace);
    assert_eq!(
        keys(&list),
        expected(&[&format!("email:{ADA_EMAIL}"), &format!("user:{GRACE}")]),
        "Ada's entry stays pending, in its place: {list}"
    );
    assert_eq!(
        at.logged("pending-email-not-bound").len(),
        1,
        "once a sign-in, and Ada signed in once: {record}"
    );
}

#[test]
fn a_renewal_that_brings_the_address_binds_it() {
    // Red now: nothing is pending.
    let at = Installation::start_with(
        &[],
        &[ada_administrator(), grace()],
        &["--session-renewal", "5"],
    );
    let admin = at.tool_credential_for(ADA);
    let began = Instant::now();
    let grace = at.tool_credential_for(GRACE);
    let signed_in = Instant::now();
    let added = post_as_tool(
        &at,
        &admin,
        PATH,
        &change_body(&[Entry::email("grace.new@example.test")], &[]),
    );
    assert_eq!(added.status, 200, "{}", shown(&added, &[]));
    at.provider.set_email(GRACE, Some("grace.new@example.test"));
    assert_eq!(
        me_as_tool(&at, &grace)["platform_administrator"],
        false,
        "before the renewal"
    );
    assert!(began.elapsed() < Duration::from_secs(5), "too slow");
    wait_past(signed_in, Duration::from_secs(5));
    assert_eq!(
        me_as_tool(&at, &grace)["platform_administrator"],
        true,
        "the renewal's token has the address"
    );
    assert!(
        keys(&list_with(&at, &admin)).contains(&format!("user:{GRACE}")),
        "the entry is Grace's now"
    );
}

#[test]
fn a_pending_entry_of_someone_on_the_list_already_goes() {
    // Red now: no list.
    let at = unconnected(&[ada(), grace()]);
    at.connect(
        &Connection::to(&at.provider).administrators(&[Entry::user(ADA), Entry::email(ADA_EMAIL)]),
    );
    let ada = at.tool_credential_for(ADA);
    assert_eq!(
        keys(&list_with(&at, &ada)),
        expected(&[&format!("user:{ADA}")]),
        "the pending entry went; Ada is on the list once"
    );
}

#[test]
fn a_connection_that_would_leave_the_list_empty_is_no_administrator_and_changes_nothing() {
    // Red now: the body without administrators_group is malformed today.
    let at = unconnected(&[ada()]);
    let setup = setup_credential(at.vm.platform());
    let none = Connection::to(&at.provider).administrators(&[]);
    let secret = none.secret().expose().to_owned();
    let answer = put_oidc(&at.vm, Some(setup.expose()), &none.body());
    assert_api_error(&answer, 409, "no-administrator");
    let message = answer.json()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    for option in [
        "--administrator-email",
        "--administrator-user",
        "--administrator-group",
    ] {
        assert!(
            message.contains(option),
            "the message names {option}: {message:?}"
        );
    }
    assert_eq!(installation_of(&at.vm).json()["sign_in"], "none");
    // After the body's `400`, before the provider is asked.
    let mut malformed = none.body();
    malformed["client_id"] = json!("");
    assert_api_error(
        &put_oidc(&at.vm, Some(setup.expose()), &malformed),
        400,
        "malformed",
    );
    let mut with_group = none.body();
    with_group["administrators_group"] = json!("platform-admins");
    assert_api_error(
        &put_oidc(&at.vm, Some(setup.expose()), &with_group),
        400,
        "malformed",
    );
    let unreachable = none.issuer(&Provider::unreachable_issuer());
    assert_api_error(
        &put_oidc(&at.vm, Some(setup.expose()), &unreachable.body()),
        409,
        "no-administrator",
    );
    // The setup credential is still good.
    let named = Connection::to(&at.provider).administrators(&[Entry::user(ADA)]);
    let taken = put_oidc(&at.vm, Some(setup.expose()), &named.body());
    assert_eq!(taken.status, 200, "{}", shown(&taken, &[&secret]));
    assert_eq!(installation_of(&at.vm).json()["sign_in"], "oidc");
}

#[test]
fn a_re_connection_by_an_administrator_with_no_administrators_is_taken_and_leaves_the_list() {
    // Red now: connect-oidc still asks for --administrators-group.
    let at = Installation::start_with(&[], &[ada_administrator(), grace()], &[]);
    let machine = Machine::new();
    at.sign_in_tool(&machine, ADA);
    let admin = at.tool_credential_for(ADA);
    let before = list_with(&at, &admin);
    let printed =
        connect_signed_in(&machine, &Connection::to(&at.provider).administrators(&[])).ok_json();
    assert_eq!(printed["administrators"], before, "{printed}");
    assert_eq!(list_with(&at, &admin), before, "the list is as it was");
}

#[test]
fn a_known_address_is_kept_as_the_person_s_user() {
    // Red now: no list, no --administrator-email.
    let at = Installation::start_with(&[], &[ada_administrator(), grace()], &[]);
    let machine = Machine::new();
    at.sign_in_tool(&machine, ADA);
    let grace = at.tool_credential_for(GRACE);
    assert_eq!(me_as_tool(&at, &grace)["platform_administrator"], false);
    let printed = connect_signed_in(
        &machine,
        &Connection::to(&at.provider).administrators(&[Entry::email(GRACE_EMAIL)]),
    )
    .ok_json();
    let entry = entry_named(&printed["administrators"], &format!("user:{GRACE}"));
    assert_eq!(entry["added_by"], ADA, "{printed}");
    assert_eq!(entry["email"], GRACE_EMAIL, "{printed}");
    assert!(
        !keys(&printed["administrators"]).contains(&format!("email:{GRACE_EMAIL}")),
        "not pending: {printed}"
    );
    assert_eq!(me_as_tool(&at, &grace)["platform_administrator"], true);
}

#[test]
fn two_people_with_one_address_are_ambiguous_email() {
    // Red now: no list.
    let at = Installation::start_with(
        &[],
        &[
            ada_administrator(),
            Person::new(SHARED_ONE).email(SHARED_EMAIL),
            Person::new(SHARED_TWO).email(SHARED_EMAIL),
        ],
        &[],
    );
    let admin = at.tool_credential_for(ADA);
    at.tool_credential_for(SHARED_ONE);
    at.tool_credential_for(SHARED_TWO);
    let before = list_with(&at, &admin);
    let answer = post_as_tool(
        &at,
        &admin,
        PATH,
        &change_body(&[Entry::email(SHARED_EMAIL)], &[]),
    );
    assert_api_error(&answer, 409, "ambiguous-email");
    assert_eq!(
        answer.json()["error"]["entry"],
        json!({ "email": SHARED_EMAIL }),
        "{}",
        answer.describe()
    );
    assert_eq!(list_with(&at, &admin), before, "nothing changed");

    // The same address named when connecting (CONTRACT.md, "Connecting
    // OIDC names the first": entries of the three forms, as a change takes
    // them): `409` `ambiguous-email`, nothing changed.
    let connected = bearer(&at.vm, "/v1/oidc", &admin).send();
    assert_eq!(connected.status, 200, "{}", shown(&connected, &[]));
    let connected = connected.json();
    let named = Connection::to(&at.provider).administrators(&[Entry::email(SHARED_EMAIL)]);
    let secret = named.secret().expose().to_owned();
    let answer = put_oidc(&at.vm, Some(&admin), &named.body());
    assert_api_error(&answer, 409, "ambiguous-email");
    assert_eq!(
        answer.json()["error"]["entry"],
        json!({ "email": SHARED_EMAIL }),
        "{}",
        shown(&answer, &[&secret])
    );
    assert_eq!(
        list_with(&at, &admin),
        before,
        "nothing changed on the list"
    );
    let after = bearer(&at.vm, "/v1/oidc", &admin).send().json();
    assert_eq!(
        after["connected_at"], connected["connected_at"],
        "the connection is as it was: {after}"
    );
}

#[test]
fn the_entries_of_one_connection_are_added_in_the_order_the_body_gives_them() {
    // Red now: the body without administrators_group is malformed today.
    let at = unconnected(&[ada()]);
    let setup = setup_credential(at.vm.platform());
    let entries = [
        Entry::group("zeta-team"),
        Entry::email("not.yet@example.test"),
        Entry::user(ADA),
        Entry::group("alpha-team"),
    ];
    let named = Connection::to(&at.provider).administrators(&entries);
    let secret = named.secret().expose().to_owned();
    let answer = put_oidc(&at.vm, Some(setup.expose()), &named.body());
    assert_eq!(answer.status, 200, "{}", shown(&answer, &[&secret]));
    let want: Vec<String> = entries.iter().map(Entry::key).collect();
    assert_eq!(
        keys(&answer.json()["administrators"]),
        want,
        "in the order of the body"
    );
    let admin = at.tool_credential_for(ADA);
    assert_eq!(keys(&list_with(&at, &admin)), want, "as GET answers it");
}

/// A person whose provider says it did not check their address.
const UNCHECKED: &str = "00u-unchecked";
const UNCHECKED_EMAIL: &str = "unchecked@example.test";

/// [`UNCHECKED`] at the provider, `email_verified` `false`.
fn unchecked() -> Person {
    Person::new(UNCHECKED)
        .named("Una Checked")
        .email(UNCHECKED_EMAIL)
        .email_verified(false)
}

/// `POST /v1/administrators` with this body and this credential, which
/// must be `200`; the answer.
fn changed_with(at: &Installation, credential: &str, body: &Value) -> Value {
    let answer = post_as_tool(at, credential, PATH, body);
    assert_eq!(answer.status, 200, "{}", shown(&answer, &[]));
    answer.json()
}

#[test]
fn the_address_of_someone_whose_provider_did_not_check_it_is_kept_pending_not_as_theirs() {
    // Red now: the address names the person who signed in with it.
    let at = Installation::start_with(&[], &[ada_administrator(), unchecked()], &[]);
    let admin = at.tool_credential_for(ADA);
    let theirs = at.tool_credential_for(UNCHECKED);
    let pending_key = format!("email:{UNCHECKED_EMAIL}");
    let changed = changed_with(
        &at,
        &admin,
        &change_body(&[Entry::email(UNCHECKED_EMAIL)], &[]),
    );
    assert_eq!(
        keys(&changed["added"]),
        expected(&[&pending_key]),
        "kept pending, as nobody's: {changed}"
    );
    assert_eq!(
        entry_named(&changed["added"], &pending_key)["pending"],
        true,
        "{changed}"
    );
    let listed = keys(&changed["administrators"]);
    assert!(
        listed.contains(&pending_key) && !listed.contains(&format!("user:{UNCHECKED}")),
        "pending on the list, not the person: {changed}"
    );
    assert_eq!(
        me_as_tool(&at, &theirs)["platform_administrator"],
        false,
        "not a Platform administrator"
    );
    assert_api_error(
        &bearer(&at.vm, PATH, &theirs).send(),
        403,
        "not-an-administrator",
    );
    // Their next sign-in, still `false`, binds nothing.
    let again = at.tool_credential_for(UNCHECKED);
    assert_eq!(me_as_tool(&at, &again)["platform_administrator"], false);
    assert!(
        keys(&list_with(&at, &admin)).contains(&pending_key),
        "still pending after a sign-in that says `false`"
    );
    // From the sign-in at which the provider says `true`, they are known by
    // it: the pending entry binds at that sign-in.
    at.provider.set_email_verified(UNCHECKED, Some(true));
    let checked = at.tool_credential_for(UNCHECKED);
    assert_eq!(
        me_as_tool(&at, &checked)["platform_administrator"],
        true,
        "bound at the sign-in that no longer says `false`"
    );
    let listed = keys(&list_with(&at, &admin));
    assert!(
        listed.contains(&format!("user:{UNCHECKED}")) && !listed.contains(&pending_key),
        "the pending entry is the person's now: {listed:?}"
    );
}

#[test]
fn of_two_people_with_one_address_the_one_whose_address_was_not_checked_is_not_counted() {
    // Red now: two people with one address are `ambiguous-email`.
    let at = Installation::start_with(
        &[],
        &[
            ada_administrator(),
            Person::new(SHARED_ONE).email(SHARED_EMAIL),
            Person::new(SHARED_TWO)
                .email(SHARED_EMAIL)
                .email_verified(false),
        ],
        &[],
    );
    let admin = at.tool_credential_for(ADA);
    at.tool_credential_for(SHARED_ONE);
    at.tool_credential_for(SHARED_TWO);
    let changed = changed_with(
        &at,
        &admin,
        &change_body(&[Entry::email(SHARED_EMAIL)], &[]),
    );
    assert_eq!(
        keys(&changed["added"]),
        expected(&[&format!("user:{SHARED_ONE}")]),
        "the entry kept is the other person's: {changed}"
    );
}

#[test]
fn removing_by_an_address_that_was_not_checked_takes_away_the_pending_entry_only() {
    // Red now: the address names the person who signed in with it.
    let at = Installation::start_with(&[], &[ada_administrator(), unchecked()], &[]);
    let admin = at.tool_credential_for(ADA);
    let theirs = at.tool_credential_for(UNCHECKED);
    let pending_key = format!("email:{UNCHECKED_EMAIL}");
    let user_key = format!("user:{UNCHECKED}");
    let changed = changed_with(
        &at,
        &admin,
        &change_body(
            &[Entry::user(UNCHECKED), Entry::email(UNCHECKED_EMAIL)],
            &[],
        ),
    );
    let listed = keys(&changed["administrators"]);
    assert!(
        listed.contains(&user_key) && listed.contains(&pending_key),
        "their own entry and the pending address: {changed}"
    );
    let changed = changed_with(
        &at,
        &admin,
        &change_body(&[], &[Entry::email(UNCHECKED_EMAIL)]),
    );
    assert_eq!(
        keys(&changed["removed"]),
        expected(&[&pending_key]),
        "the pending entry only: {changed}"
    );
    assert!(
        keys(&changed["administrators"]).contains(&user_key),
        "their own entry stays: {changed}"
    );
    assert_eq!(me_as_tool(&at, &theirs)["platform_administrator"], true);
}

/// What a pending address becomes when the platform database is edited by
/// hand so that it is no email address (no write of the program can make
/// it): [`blackbox::admin::rewrite_stored_text`].
const ODD_ADDRESS: &str = "Oddity-No-At";
/// The person whose token's `email` is [`ODD_ADDRESS`] in other letters.
const ODD: &str = "00u-oddity";

/// An installation whose administrators' list holds [`ODD_ADDRESS`],
/// written by hand over a pending address, and the pending address
/// `kept@example.test`, which keeps its rule; the program started again on
/// it. Ada (by the administrators' Group) and [`ODD`] at the provider;
/// Ada's tool credential.
fn with_odd_address() -> (Installation, String) {
    let odd = Person::new(ODD)
        .named("Odd Person")
        .email(&ODD_ADDRESS.to_lowercase());
    let at = Installation::start_with(&[], &[ada_administrator(), odd], &[]);
    let admin = at.tool_credential_for(ADA);
    changed_with(
        &at,
        &admin,
        &change_body(
            &[
                Entry::email("oddity@example.test"),
                Entry::email("kept@example.test"),
            ],
            &[],
        ),
    );
    let rewritten =
        blackbox::admin::rewrite_stored_text(&at.vm, "oddity@example.test", ODD_ADDRESS);
    assert!(
        rewritten >= 1,
        "the harness's own check: the pending address is stored as written"
    );
    let at = at.restarted();
    let admin = at.tool_credential_for(ADA);
    assert!(
        keys(&list_with(&at, &admin)).contains(&format!("email:{ODD_ADDRESS}")),
        "kept and listed as written"
    );
    (at, admin)
}

#[test]
fn a_stored_address_that_is_no_email_address_is_shown_with_a_note_that_it_has_no_effect() {
    // Red now: the page shows the entry as an address whose person has not
    // signed in yet (`data-vm-pending`, no `data-vm-no-effect`).
    let (at, _admin) = with_odd_address();
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let page = oidc_page(
        &at,
        &mut browser,
        INSTALLATION,
        200,
        "the installation's page",
    );
    let root = page.root();
    let entry_of = |id: &str| {
        let found: Vec<_> = root
            .with_attr("data-vm-administrator")
            .into_iter()
            .filter(|e| e.attr("data-vm-id") == Some(id))
            .collect();
        assert_eq!(
            found.len(),
            1,
            "one entry `data-vm-id={id:?}`\n{}",
            page.describe()
        );
        found.into_iter().next().unwrap()
    };
    let odd = entry_of(ODD_ADDRESS);
    let notes = odd.with_attr("data-vm-no-effect");
    assert!(
        notes.iter().any(|n| !n.text().trim().is_empty()),
        "a `data-vm-no-effect` with words inside the entry's own element: {:?}",
        odd.text()
    );
    assert!(
        !odd.has("data-vm-pending") && odd.with_attr("data-vm-pending").is_empty(),
        "an odd address has no `data-vm-pending`: {:?}",
        odd.text()
    );
    let kept = entry_of("kept@example.test");
    assert!(
        !kept.has("data-vm-no-effect") && kept.with_attr("data-vm-no-effect").is_empty(),
        "an entry that keeps its rule has no `data-vm-no-effect`: {:?}",
        kept.text()
    );
}

#[test]
fn a_sign_in_whose_email_equals_a_stored_address_that_is_none_binds_nothing() {
    // Red now if the address binds (not reached before this round: it was
    // behind the page's check).
    let (at, admin) = with_odd_address();
    let theirs = at.tool_credential_for(ODD);
    assert_eq!(
        me_as_tool(&at, &theirs)["platform_administrator"],
        false,
        "no Platform administrator by an address that is none"
    );
    let list = list_with(&at, &admin);
    assert!(
        keys(&list).contains(&format!("email:{ODD_ADDRESS}"))
            && !keys(&list).contains(&format!("user:{ODD}")),
        "the entry stays: {list}"
    );
    assert!(
        at.logged("pending-email-bound").is_empty(),
        "no record for it: {:?}",
        at.logged("pending-email-bound")
    );
}
