//! The administrators' list on the installation's page (CONTRACT.md, "The
//! administrators' list, and Group information that is missing: The
//! Dashboard"), with the stand-in sign-in and, where a person's address and
//! the setup credential are part of it, with OIDC: the list, each kind of
//! entry with its attributes and the words of `added_by`; the form that
//! adds (`303`, the notice, the list); each field error keeps what was
//! typed; the link to the page that asks before a removal, and its `POST`;
//! an entry not on the list; the `409` pages; an administrator who removes
//! themselves; another origin; someone who is not a Platform administrator;
//! `405` with `allow`; no secret on the page.
//!
//! Red now: the page has no list and the paths under `/admin/administrators`
//! do not exist.

use blackbox::admin_pages::{
    INSTALLATION, assert_error_page, assert_not_an_administrator, assert_plain_403,
    assert_same_body, field_errors, page_of, query_pairs, to_the_minute,
};
use blackbox::administrators::{
    ADD_ON_PAGE, BY_HOST, Entry, MAX_ENTRIES, REMOVE_ON_PAGE, add_form, add_on_host, add_with_form,
    change_body, change_ok, code_of, keys, list_of, lists_on, remove_page_target, remove_with_form,
    shown, shown_on, typed_on,
};
use blackbox::browser::{NAVIGATION_ACCEPT, submitted};
use blackbox::connection::setup_credential;
use blackbox::dashboard::{
    Dashboard, Page, allowed, form_body, host, oidc_page, oidc_sign_in, start, whole,
};
use blackbox::oidc::Person;
use blackbox::people::{administrator, bob, carol, eve};
use blackbox::sessions::{ADA, Installation, SESSION_COOKIE, ada_administrator};
use blackbox::sharing::expected;
use blackbox::{DOMAIN, Response, Vm};
use serde_json::json;

const PENDING: &str = "later@example.test";

/// Fails unless the answer is `303` to `/admin/installation?changed=<changed>`
/// on the Dashboard; the page it leads to, read.
fn assert_changed(dashboard: &Dashboard<'_>, answer: &Response, changed: &str) -> Page {
    let raw = answer.header("location").unwrap_or_default();
    let went = dashboard.url("/").join(raw).ok();
    assert!(
        answer.status == 303
            && went.as_ref().is_some_and(|at| {
                at.host_str() == Some(host().as_str())
                    && at.path() == INSTALLATION
                    && query_pairs(at) == [("changed".to_owned(), changed.to_owned())]
            }),
        "expected `303` to {INSTALLATION}?changed={changed}, got\n{}",
        answer.describe()
    );
    dashboard.page(
        &blackbox::browser::target_of(&went.unwrap_or_else(|| dashboard.url("/"))),
        200,
        &format!("the page after {changed}"),
    )
}

/// A program with bob, the Group `ops` and a pending address on the list,
/// added through the API by the administrator, and a Group added on the
/// host.
fn with_entries() -> Vm {
    let vm = start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(
            &[
                Entry::user("bob"),
                Entry::group("ops"),
                Entry::email(PENDING),
            ],
            &[],
        ),
    );
    let host = add_on_host(vm.platform().url(), &[Entry::group("from-host")]);
    assert_eq!(code_of(&host), Some(0), "{}", shown(&host));
    vm
}

#[test]
fn the_installation_s_page_shows_each_entry_in_the_list_s_order() {
    // Red now: no list on the page.
    let vm = with_entries();
    let listed = list_of(&vm, &administrator());
    let dashboard = Dashboard::new(&vm, &administrator());
    let page = dashboard.page(INSTALLATION, 200, "the installation");
    assert_eq!(lists_on(&page), 1, "one `data-vm-administrators`");
    assert_eq!(
        page.count("data-vm-administrators-group"),
        0,
        "the element of the administrators' Group is gone"
    );
    let shown = shown_on(&page);
    let kinds: Vec<&str> = shown.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(kinds, ["user", "group", "email", "group"], "{shown:?}");
    let ids: Vec<Option<&str>> = shown.iter().map(|s| s.id.as_deref()).collect();
    assert_eq!(
        ids,
        [Some("bob"), Some("ops"), Some(PENDING), Some("from-host")],
        "each entry's id, Group or address in data-vm-id"
    );
    assert!(shown[0].text.contains("bob"), "{:?}", shown[0].text);
    assert!(shown[1].text.contains("ops"), "{:?}", shown[1].text);
    assert!(
        shown[2].text.contains(PENDING) && shown[2].text.contains("has not signed in yet"),
        "a pending address and the words: {:?}",
        shown[2].text
    );
    assert!(shown[3].text.contains("from-host"));
    for (entry, api) in shown.iter().zip(listed.as_array().unwrap()) {
        assert_eq!(
            entry.added_by.as_deref(),
            api["added_by"].as_str(),
            "data-vm-added-by: {entry:?}"
        );
        assert_eq!(
            entry.added_at.as_deref(),
            api["added_at"].as_str(),
            "data-vm-added-at: {entry:?}"
        );
        let minute = to_the_minute(api["added_at"].as_str().unwrap());
        let (date, time) = minute.split_at(10);
        assert!(
            entry.text.contains(date) && entry.text.contains(time.trim_start_matches('T')),
            "when, in UTC to the minute ({minute}): {:?}",
            entry.text
        );
    }
    assert_eq!(shown[3].added_by.as_deref(), Some(BY_HOST));
    assert!(
        shown[3].text.contains("a command on the host"),
        "the words for `host`: {:?}",
        shown[3].text
    );
    assert!(
        shown[0].text.contains(&administrator().id),
        "who added it: {:?}",
        shown[0].text
    );
}

#[test]
fn one_form_adds_an_entry_303_to_the_page_with_the_notice() {
    // Red now: no form.
    let vm = start();
    let dashboard = Dashboard::new(&vm, &administrator());
    let page = dashboard.page(INSTALLATION, 200, "the installation");
    let form = add_form(&page);
    assert_eq!(form.method.as_deref(), Some("post"));
    assert_eq!(form.action.as_deref(), Some(ADD_ON_PAGE));
    let mut choices = form.choices("kind");
    choices.sort();
    // CONTRACT.md, "Groups of the platform: The Dashboard": `kind` gains
    // `platform-group`, and `group` reads "A Group from the directory".
    assert_eq!(choices, ["email", "group", "platform-group", "user"]);
    let options = blackbox::admin_pages::kind_options(&page, "administrator");
    assert!(
        options
            .iter()
            .any(|(v, w)| v == "platform-group" && w == "A Group of the platform")
            && options
                .iter()
                .any(|(v, w)| v == "group" && w == "A Group from the directory"),
        "{options:?}"
    );
    assert!(form.has_text_input("who"), "{form:?}");
    assert_eq!(form.buttons.len(), 1, "one button: {form:?}");
    let text = page.body_text();
    assert!(text.contains("Add administrator"), "the button's words");

    let answer = add_with_form(&dashboard, "user", "carol");
    let after = assert_changed(&dashboard, &answer, "added");
    assert_eq!(after.notices(), ["added"]);
    assert!(
        shown_on(&after)
            .iter()
            .any(|s| s.id.as_deref() == Some("carol"))
    );
    let listed = list_of(&vm, &administrator());
    assert_eq!(keys(&listed), expected(&["user:carol"]));
    assert_eq!(listed[0]["added_by"], json!(administrator().id));
    let again = add_with_form(&dashboard, "user", "carol");
    assert_eq!(
        assert_changed(&dashboard, &again, "nothing").notices(),
        ["nothing"]
    );
    for (kind, who, key) in [
        ("group", "ops team", "group:ops team"),
        ("email", PENDING, "email:later@example.test"),
    ] {
        assert_changed(&dashboard, &add_with_form(&dashboard, kind, who), "added");
        assert!(
            keys(&list_of(&vm, &administrator())).contains(&key.to_owned()),
            "{key}"
        );
    }
    assert!(
        blackbox::administrators::is_administrator(&vm, &carol()),
        "carol, added on the page, is a Platform administrator"
    );
}

#[test]
fn a_field_not_taken_is_400_with_its_error_and_what_was_typed_kept() {
    // Red now: no form.
    let vm = start();
    let dashboard = Dashboard::new(&vm, &administrator());
    let long = "g".repeat(257);
    for (what, kind, who, field) in [
        ("a kind that is none", "everyone", "ops", "kind"),
        ("an empty who", "user", "", "who"),
        ("a Group of 257 bytes", "group", long.as_str(), "who"),
        (
            "an address with no @",
            "email",
            "nobody.example.test",
            "who",
        ),
        (
            "an id with a control character",
            "user",
            "ca\u{7}rol",
            "who",
        ),
    ] {
        let page = page_of(add_with_form(&dashboard, kind, who), &dashboard, 400, what);
        let errors = field_errors(&page);
        assert!(
            matches!(errors.as_slice(), [(f, words)] if f == field && !words.trim().is_empty()),
            "{what}: expected one `data-vm-field-error={field:?}`, got {errors:?}"
        );
        let (kind_kept, who_kept) = typed_on(&page);
        assert_eq!(
            who_kept.as_deref(),
            Some(who),
            "{what}: what was typed is kept"
        );
        if field == "who" {
            assert_eq!(
                kind_kept.as_deref(),
                Some(kind),
                "{what}: the choice is kept"
            );
        }
        assert_eq!(list_of(&vm, &administrator()), json!([]), "{what}");
    }
    let markup = "<b>\"x\"</b>@example.test@";
    let page = page_of(
        add_with_form(&dashboard, "email", markup),
        &dashboard,
        400,
        "markup",
    );
    assert!(!page.response.text().contains("<b>\"x\""), "escaped");
    for (what, body) in [
        ("no who", "kind=user"),
        ("no kind", "who=carol"),
        ("two who", "kind=user&who=a&who=b"),
        ("two kinds", "kind=user&kind=group&who=a"),
    ] {
        let page = page_of(
            dashboard.post_form(ADD_ON_PAGE, body),
            &dashboard,
            400,
            what,
        );
        assert!(
            !field_errors(&page).is_empty(),
            "{what}\n{}",
            page.describe()
        );
    }
    assert_eq!(list_of(&vm, &administrator()), json!([]), "nothing changed");
}

#[test]
fn a_body_that_cannot_be_read_as_a_form_is_the_dashboard_s_400_not_a_field_error() {
    // Red now (not run before this round): a broken escape in `who` is a
    // field error on `who`.
    let vm = start();
    let dashboard = Dashboard::new(&vm, &administrator());
    for (what, target, body) in [
        ("a broken escape in who", ADD_ON_PAGE, "kind=user&who=%zz"),
        (
            "a broken escape in a field the page does not name",
            ADD_ON_PAGE,
            "kind=user&who=carol&x=%zz",
        ),
        (
            "a broken escape in who, at the removal",
            REMOVE_ON_PAGE,
            "kind=user&who=%4",
        ),
    ] {
        let page = assert_error_page(
            dashboard.post_form(target, body),
            &dashboard.url("/"),
            400,
            "malformed",
            INSTALLATION,
            what,
        );
        assert_eq!(
            field_errors(&page),
            Vec::new(),
            "{what}: no `data-vm-field-error`\n{}",
            page.describe()
        );
    }
    // A field given twice is read, and is still the field's error.
    let page = page_of(
        dashboard.post_form(ADD_ON_PAGE, "kind=user&who=a&who=b"),
        &dashboard,
        400,
        "two who",
    );
    assert!(
        field_errors(&page).iter().any(|(field, _)| field == "who"),
        "two who: the field error on who\n{}",
        page.describe()
    );
    assert_eq!(list_of(&vm, &administrator()), json!([]), "nothing changed");
}

#[test]
fn the_remove_link_leads_to_a_page_that_asks_and_its_form_removes() {
    // Red now: no list, no page.
    let vm = with_entries();
    let dashboard = Dashboard::new(&vm, &administrator());
    let page = dashboard.page(INSTALLATION, 200, "the installation");
    let bob_entry = shown_on(&page)
        .into_iter()
        .find(|s| s.id.as_deref() == Some("bob"))
        .unwrap_or_else(|| panic!("bob on the page\n{}", page.describe()));
    let [(href, name)] = bob_entry.remove.as_slice() else {
        panic!("one `a[data-vm-remove]` for bob: {bob_entry:?}");
    };
    assert_eq!(
        blackbox::browser::target_of(href),
        remove_page_target(&Entry::user("bob"))
    );
    assert!(name.contains("Remove") && name.contains("bob"), "{name:?}");
    let asks = dashboard.page(
        &remove_page_target(&Entry::user("bob")),
        200,
        "the page that asks",
    );
    let h1: Vec<String> = asks
        .root()
        .named("h1")
        .iter()
        .map(blackbox::page::Element::text)
        .collect();
    assert!(
        matches!(h1.as_slice(), [t] if t.contains("Remove") && t.contains("bob") && t.contains("from the administrators?")),
        "{h1:?}"
    );
    let forms = asks.forms_of("remove-administrator");
    let [form] = forms.as_slice() else {
        panic!("one remove form\n{}", asks.describe());
    };
    assert_eq!(form.method.as_deref(), Some("post"));
    assert_eq!(form.action.as_deref(), Some(REMOVE_ON_PAGE));
    assert_eq!(form.hidden("kind"), Some("user"));
    assert_eq!(form.hidden("who"), Some("bob"));
    let back = asks.link("data-vm-back");
    assert_eq!(
        back.map(|b| b.path().to_owned()).as_deref(),
        Some(INSTALLATION)
    );
    let after = assert_changed(
        &dashboard,
        &remove_with_form(&dashboard, &Entry::user("bob")),
        "removed",
    );
    assert_eq!(after.notices(), ["removed"]);
    assert!(
        !keys(&list_of(&vm, &administrator())).contains(&"user:bob".to_owned()),
        "bob is off the list"
    );
    // A pending address and a Group, the same way.
    for entry in [Entry::email(PENDING), Entry::group("ops")] {
        assert_changed(&dashboard, &remove_with_form(&dashboard, &entry), "removed");
    }
    assert_eq!(
        keys(&list_of(&vm, &administrator())),
        expected(&["group:from-host"])
    );
}

#[test]
fn an_entry_that_is_not_on_the_list_is_said_so_with_no_form() {
    // Red now: no page.
    let vm = with_entries();
    let dashboard = Dashboard::new(&vm, &administrator());
    let page = dashboard.page(
        &remove_page_target(&Entry::group("not-there")),
        200,
        "an entry not on the list",
    );
    assert!(page.forms_of("remove-administrator").is_empty(), "no form");
}

#[test]
fn last_administrator_and_too_many_are_409_pages() {
    // Red now: no form.
    let vm = start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob")], &[]),
    );
    let dashboard = Dashboard::new(&vm, &administrator());
    assert_error_page(
        remove_with_form(&dashboard, &Entry::user("bob")),
        &dashboard.url("/"),
        409,
        "last-administrator",
        INSTALLATION,
        "the last entry",
    );
    let many: Vec<Entry> = (1..MAX_ENTRIES)
        .map(|i| Entry::group(&format!("g{i:03}")))
        .collect();
    change_ok(&vm, &administrator(), &change_body(&many, &[]));
    assert_error_page(
        add_with_form(&dashboard, "group", "one-more"),
        &dashboard.url("/"),
        409,
        "too-many",
        INSTALLATION,
        "the 101st",
    );
    assert_eq!(
        list_of(&vm, &administrator()).as_array().map(Vec::len),
        Some(MAX_ENTRIES)
    );
}

#[test]
fn an_administrator_who_removes_themselves_is_answered_303_and_then_refused() {
    // Red now: no list.
    let vm = start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob"), Entry::group("ops")], &[]),
    );
    let dashboard = Dashboard::new(&vm, &bob());
    let answer = remove_with_form(&dashboard, &Entry::user("bob"));
    let location = answer.header("location").unwrap_or_default().to_owned();
    assert_eq!(answer.status, 303, "{}", answer.describe());
    let target = blackbox::browser::target_of(&dashboard.url("/").join(&location).unwrap());
    assert_not_an_administrator(
        dashboard.get(&target),
        &dashboard.url("/"),
        "the page the 303 leads to",
    );
}

#[test]
fn a_form_from_another_origin_is_403_and_changes_nothing() {
    // Red now: the list is unknown (the origin rule's 403 may hold already
    // for these paths).
    let vm = start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::user("bob")], &[]),
    );
    let dashboard = Dashboard::new(&vm, &administrator());
    let other = format!("http://board.{DOMAIN}:{}", vm.address().port());
    for (target, body) in [
        (ADD_ON_PAGE, form_body(&[("kind", "user"), ("who", "eve")])),
        (
            REMOVE_ON_PAGE,
            form_body(&[("kind", "user"), ("who", "bob")]),
        ),
    ] {
        let request = submitted(
            dashboard
                .bare("POST", target)
                .header("accept", NAVIGATION_ACCEPT),
            &other,
            "same-site",
            &body,
        );
        assert_plain_403(&request.send(), target);
    }
    assert_eq!(
        keys(&list_of(&vm, &administrator())),
        expected(&["user:bob"])
    );
}

#[test]
fn someone_who_is_not_an_administrator_is_refused_before_anything() {
    // Red now: the list is unknown (the refusals themselves hold already:
    // every path under /admin is refused to them).
    let vm = with_entries();
    let eve = eve().in_groups(&["staff"]);
    let dashboard = Dashboard::new(&vm, &eve);
    let mut first: Option<(String, Vec<u8>)> = None;
    for (method, target, body) in [
        ("GET", remove_page_target(&Entry::user("bob")), None),
        ("GET", format!("{REMOVE_ON_PAGE}?group=nothing"), None),
        ("POST", ADD_ON_PAGE.to_owned(), Some("kind=user&who=eve")),
        ("POST", ADD_ON_PAGE.to_owned(), Some("kind=nonsense")),
        ("POST", REMOVE_ON_PAGE.to_owned(), Some("kind=user&who=bob")),
        ("DELETE", ADD_ON_PAGE.to_owned(), None),
    ] {
        let answer = match body {
            Some(body) => dashboard.post_form(&target, body),
            None => dashboard.navigation(method, &target).send(),
        };
        assert_same_body(&mut first, &answer, &format!("{method} {target}"), &eve.id);
        assert_not_an_administrator(answer, &dashboard.url("/"), &target);
    }
    assert_eq!(
        list_of(&vm, &administrator()).as_array().map(Vec::len),
        Some(4)
    );
}

#[test]
fn another_method_is_405_with_allow() {
    // Red now: the paths are unknown (404).
    let vm = start();
    let dashboard = Dashboard::new(&vm, &administrator());
    for (target, method, want) in [
        (ADD_ON_PAGE, "DELETE", &["POST"][..]),
        (ADD_ON_PAGE, "PUT", &["POST"][..]),
        (ADD_ON_PAGE, "GET", &["POST"][..]),
        (REMOVE_ON_PAGE, "DELETE", &["GET", "HEAD", "POST"][..]),
        (REMOVE_ON_PAGE, "PUT", &["GET", "HEAD", "POST"][..]),
    ] {
        let answer = dashboard.navigation(method, target).send();
        assert_eq!(
            answer.status,
            405,
            "{method} {target}\n{}",
            answer.describe()
        );
        assert_eq!(
            allowed(&answer),
            expected(want),
            "{method} {target}: `allow`"
        );
    }
}

#[test]
fn with_oidc_the_page_says_the_setup_credential_holds_no_secret_and_ambiguous_email_is_409() {
    // Red now: no list on the page, no form.
    let at = Installation::start_with(
        &[],
        &[
            ada_administrator(),
            Person::new("00u-page-1").email("same@example.test"),
            Person::new("00u-page-2").email("same@example.test"),
        ],
        &[],
    );
    at.tool_credential_for("00u-page-1");
    at.tool_credential_for("00u-page-2");
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let page = oidc_page(&at, &mut browser, INSTALLATION, 200, "the installation");
    let shown = shown_on(&page);
    let group = shown
        .iter()
        .find(|s| s.kind == "group")
        .unwrap_or_else(|| panic!("the connection's Group on the list\n{}", page.describe()));
    assert_eq!(group.added_by.as_deref(), Some("setup-credential"));
    assert!(
        group.text.contains("the setup credential"),
        "the words for `setup-credential`: {:?}",
        group.text
    );
    let session = at.cookie_value(&browser, &format!("dashboard.{DOMAIN}"), SESSION_COOKIE);
    let text = whole(&page.response);
    let key = at.key().unwrap();
    for (what, secret) in [
        (
            "the client secret",
            at.provider.client_secret().expose().to_owned(),
        ),
        ("VIBE_SECRET_KEY", key.expose().to_owned()),
        ("the session's cookie", session),
    ] {
        assert!(!text.contains(&secret), "the page holds {what}");
    }
    // A setup credential made meanwhile is not on it either.
    let setup = setup_credential(at.vm.platform());
    let again = oidc_page(&at, &mut browser, INSTALLATION, 200, "again");
    assert!(!whole(&again.response).contains(setup.expose()));
    // Two people with one address: 409.
    let form = add_form(&again);
    let action = again.action_of(&form);
    let answer = blackbox::dashboard::oidc_post(
        &mut browser,
        &again,
        &action,
        &form.body(&[("kind", "email"), ("who", "same@example.test")]),
    );
    let refusal = Page::read(answer, again.url.clone(), "ambiguous");
    assert_eq!(refusal.status(), 409, "{}", refusal.describe());
    assert_eq!(
        refusal.errors().first().map(|(r, _)| r.as_str()),
        Some("ambiguous-email")
    );
}
