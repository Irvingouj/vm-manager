//! Every kind of Grant on a Resource's page (CONTRACT.md, "A Grant is
//! given to a person, a Group or everyone: The Dashboard"), with the
//! stand-in sign-in (and the harness's identity provider for what needs
//! addresses): each Grant's element has `data-vm-holder` and
//! `data-vm-grant`, in the API's order, a pending address `data-vm-pending`,
//! everyone's at `write` the mark of a danger; the grant form has `kind`,
//! `who` and `access`, `group` chosen first; a field not taken is `400`
//! beside it with what was typed kept (`who` not empty for everyone too);
//! `kind=everyone&access=write` without `confirm` is `303` to
//! `/admin/resources/<name>/everyone-write` and changes nothing; that page
//! and its form; a `confirm` that is not the name is `400` with
//! `data-vm-field-error="confirm"`, the name makes it (`303`, the record
//! with `"confirmed": true`); `confirm` with another kind or level is not
//! looked at; `404`, `405` with `allow: GET, HEAD`, another origin and a
//! non-administrator refused; each Grant's revoke link and its confirming
//! page; the notice names the holder; `409` `ambiguous-email`.
//!
//! Red now: the form has a field `group` and no `kind`, the page shows
//! Groups only, and there is no page that asks for the name.

use blackbox::Response;
use blackbox::admin_pages::{
    Granted, assert_error_page, assert_group_kinds, assert_no_sections,
    assert_not_an_administrator, assert_plain_403, everyone_write_target, field_errors, grant_form,
    grants_shown, grants_target, group_typed, kind_chosen, post, query_pairs, resource_target,
    revoke_target, set_grant, stand_in_world,
};
use blackbox::browser::target_of;
use blackbox::dashboard::{
    Dashboard, Page, allowed, oidc_page, oidc_post, oidc_sign_in, oidc_url, strings,
};
use blackbox::holders::{Holder, grants_on, set_everyone_confirmed, set_ok};
use blackbox::oidc::Person;
use blackbox::page::Element;
use blackbox::people::{administrator, alice};
use blackbox::resources::records_waited;
use blackbox::scenario::{Scenario, resource_body};
use blackbox::sessions::{ADA, Installation, ada_administrator, post_as_tool};
use blackbox::shared_database::SharedDatabase;
use serde_json::json;
use url::Url;

const NAME: &str = "devops";

fn world() -> Scenario {
    stand_in_world(NAME)
}

/// The query member that names `holder`: `(kind, who)`, or `("everyone",
/// "true")`.
fn holder_pair(holder: &Holder) -> (String, String) {
    match holder {
        Holder::Everyone => ("everyone".to_owned(), "true".to_owned()),
        other => (other.kind().to_owned(), other.who().to_owned()),
    }
}

/// A Grant as the page shows it, as a key of `blackbox::holders`.
fn shown_key(granted: &Granted) -> String {
    match granted.holder.as_deref() {
        Some("everyone") => "everyone".to_owned(),
        Some(kind) => format!("{kind}:{}", granted.group),
        None => format!("<no data-vm-holder>:{}", granted.group),
    }
}

/// Fails unless `answer` is `303` to the Resource's page on the Dashboard
/// with exactly `changed=<changed>` and the holder's member, in that order.
fn assert_landed(answer: &Response, base: &Url, changed: &str, holder: &Holder, context: &str) {
    let location = answer.header("location").and_then(|l| base.join(l).ok());
    let wanted = vec![
        ("changed".to_owned(), changed.to_owned()),
        holder_pair(holder),
    ];
    assert!(
        answer.status == 303
            && location.as_ref().is_some_and(|at| {
                at.path() == resource_target(NAME) && query_pairs(at) == wanted
            }),
        "{context}: expected `303` to {}?changed={changed}&{}={}, got\n{}",
        resource_target(NAME),
        wanted[1].0,
        wanted[1].1,
        answer.describe()
    );
}

/// Whether this element or one inside it has a class with `--danger`.
fn has_danger(element: &Element<'_>) -> bool {
    let marked = |e: &Element<'_>| e.attr("class").is_some_and(|c| c.contains("--danger"));
    marked(element) || element.descendants().iter().any(marked)
}

/// The element of the page's Grant held by everyone.
fn everyone_element<'a>(page: &'a Page) -> Option<Element<'a>> {
    page.root()
        .with_attr_value("data-vm-holder", "everyone")
        .into_iter()
        .find(|e| e.has("data-vm-grant"))
}

/// The value of the input named `name` of the first form `form` of the page.
fn typed_in(page: &Page, form: &str, name: &str) -> Option<String> {
    let root = page.root();
    let forms = root.with_attr_value("data-vm-form", form);
    let form = forms.first()?;
    form.named("input")
        .into_iter()
        .find(|i| i.attr("name") == Some(name))
        .map(|i| i.attr("value").unwrap_or_default().to_owned())
}

fn the_page_that_asks(dashboard: &Dashboard<'_>) -> Page {
    dashboard.page(
        &everyone_write_target(NAME),
        200,
        "the page that asks for the Resource's name",
    )
}

/// The page that asks for the name, its form sent with `confirm` typed.
fn confirm_on_the_page(dashboard: &Dashboard<'_>, typed: &str) -> Response {
    let page = the_page_that_asks(dashboard);
    let forms = page.forms_of("everyone-write");
    let [form] = forms.as_slice() else {
        panic!(
            "expected one `form[data-vm-form=\"everyone-write\"]`, found {}\n{}",
            forms.len(),
            page.describe()
        );
    };
    let action = page.action_of(form);
    dashboard
        .form_request_from(
            &page.response,
            &target_of(&action),
            &form.body(&[("confirm", typed)]),
        )
        .send()
}

#[test]
fn the_page_shows_every_kind_of_grant_with_its_holder_in_the_api_s_order() {
    let s = world();
    set_ok(&s.admin(), NAME, &Holder::group("sre"), "read");
    set_ok(&s.admin(), NAME, &Holder::user("bob"), "write");
    set_ok(&s.admin(), NAME, &Holder::email("ana@example.test"), "read");
    set_ok(&s.admin(), NAME, &Holder::Everyone, "read");
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(&resource_target(NAME), 200, "four kinds");
    let shown = grants_shown(&page);
    let api = grants_on(&s.admin(), NAME);
    assert_eq!(
        shown
            .iter()
            .map(|g| (shown_key(g), g.access.clone().unwrap_or_default()))
            .collect::<Vec<_>>(),
        api,
        "the page's Grants are the API's, in its order\n{}",
        page.describe()
    );
    for granted in &shown {
        assert_eq!(
            granted.pending,
            granted.holder.as_deref() == Some("email"),
            "only a pending address has `data-vm-pending`: {granted:?}"
        );
        assert_eq!(
            granted.by.as_deref(),
            Some(administrator().id.as_str()),
            "{granted:?}"
        );
        assert!(granted.at.is_some(), "{granted:?}");
    }
    let everyone = shown
        .iter()
        .find(|g| g.holder.as_deref() == Some("everyone"))
        .unwrap_or_else(|| panic!("everyone's Grant\n{}", page.describe()));
    assert_eq!(everyone.group, "everyone");
    assert!(
        everyone.text.contains("Everyone who can sign in"),
        "{everyone:?}"
    );
    let element = everyone_element(&page).unwrap_or_else(|| panic!("{}", page.describe()));
    assert!(
        !has_danger(&element),
        "no danger at `read`\n{}",
        page.describe()
    );
    // At `write`, the mark of a danger.
    let made = set_everyone_confirmed(&s.admin(), NAME, "write", NAME);
    assert_eq!(made.status, 200, "{}", made.describe());
    let page = dashboard.page(&resource_target(NAME), 200, "everyone at write");
    let element = everyone_element(&page).unwrap_or_else(|| panic!("{}", page.describe()));
    assert!(
        has_danger(&element),
        "the mark of a danger at `write`\n{}",
        page.describe()
    );
}

#[test]
fn with_no_grant_the_page_says_that_nobody_holds_one() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(&resource_target(NAME), 200, "no Grant");
    assert!(grants_shown(&page).is_empty(), "{}", page.describe());
}

#[test]
fn the_form_has_kind_who_and_access_with_group_chosen_first() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(&resource_target(NAME), 200, "the form");
    let form = grant_form(&page);
    // CONTRACT.md, "Groups of the platform: The Dashboard": the `kind`
    // gains `platform-group`, and `group` reads "A Group from the
    // directory".
    assert_group_kinds(
        &page,
        "grant",
        &["group", "email", "user", "everyone"],
        "the grant form",
    );
    let chosen = kind_chosen(&page).unwrap_or_else(|| form.choices("kind")[0].clone());
    assert_eq!(chosen, "group");
    assert!(form.has_text_input("who"), "{}", page.describe());
    assert!(!form.choices("access").is_empty(), "{}", page.describe());
    assert!(
        !form
            .inputs
            .iter()
            .any(|(n, _, _)| n.as_deref() == Some("group")),
        "the field `group` is no longer the form's\n{}",
        page.describe()
    );
    let action = page.action_of(&form);
    assert_eq!(action.path(), grants_target(NAME));
}

#[test]
fn each_kind_is_set_from_the_form_and_the_303_and_the_notice_name_it() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let base = dashboard.url("/");
    for holder in [
        Holder::user("bob"),
        Holder::email("ana@example.test"),
        Holder::Everyone,
        Holder::group("sre"),
    ] {
        let who = match &holder {
            Holder::Everyone => "",
            other => other.who(),
        };
        let answer = set_grant(&dashboard, NAME, holder.kind(), who, "read");
        assert_landed(&answer, &base, "granted", &holder, &format!("{holder:?}"));
        let again = set_grant(&dashboard, NAME, holder.kind(), who, "read");
        assert_landed(
            &again,
            &base,
            "nothing",
            &holder,
            &format!("{holder:?} again"),
        );
        let at = base
            .join(again.header("location").unwrap_or_default())
            .unwrap();
        let page = dashboard.page(&target_of(&at), 200, "after");
        assert_eq!(page.notices(), ["nothing"], "{}", page.describe());
        let notice = page.root().with_attr("data-vm-notice")[0].text();
        let named = match &holder {
            Holder::Everyone => notice.to_lowercase().contains("everyone"),
            other => notice.contains(other.who()),
        };
        assert!(named, "{holder:?}: the notice names the holder: {notice:?}");
    }
    assert_eq!(
        grants_on(&s.admin(), NAME),
        [
            ("everyone".to_owned(), "read".to_owned()),
            ("group:sre".to_owned(), "read".to_owned()),
            ("user:bob".to_owned(), "read".to_owned()),
            ("email:ana@example.test".to_owned(), "read".to_owned()),
        ]
    );
    let records = records_waited(&s.vm, "grant-set", 4);
    assert!(
        records.iter().any(|r| r["user"] == "bob")
            && records.iter().any(|r| r["email"] == "ana@example.test")
            && records.iter().any(|r| r["everyone"] == true)
            && records.iter().any(|r| r["group"] == "sre"),
        "a record naming each holder: {records:?}"
    );
}

#[test]
fn a_repeat_of_an_address_in_another_letter_case_lands_with_the_address_as_kept() {
    // Red now (not run before this round): the redirect and its notice name
    // the address as it was typed.
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let base = dashboard.url("/");
    let kept = Holder::email("Kept@example.test");
    let answer = set_grant(&dashboard, NAME, "email", kept.who(), "read");
    assert_landed(&answer, &base, "granted", &kept, "the first");
    let again = set_grant(&dashboard, NAME, "email", "kept@example.test", "read");
    assert_landed(&again, &base, "nothing", &kept, "the repeat in lower case");
    let at = base
        .join(again.header("location").unwrap_or_default())
        .unwrap();
    let page = dashboard.page(&target_of(&at), 200, "after the repeat");
    let notice = page.root().with_attr("data-vm-notice")[0].text();
    assert!(
        notice.contains(kept.who()),
        "the notice names the address as kept: {notice:?}"
    );
    assert_eq!(
        grants_on(&s.admin(), NAME),
        [(format!("email:{}", kept.who()), "read".to_owned())]
    );
}

#[test]
fn the_notice_is_shown_only_with_exactly_one_holder() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    for (query, shown) in [
        ("changed=granted&user=bob", true),
        ("changed=revoked&email=ana%40example.test", true),
        ("changed=changed&everyone=true", true),
        ("changed=granted&group=sre", true),
        ("changed=granted&user=bob&group=sre", false),
        ("changed=granted&everyone=true&user=bob", false),
        ("changed=granted", false),
    ] {
        let page = dashboard.page(&format!("{}?{query}", resource_target(NAME)), 200, query);
        assert_eq!(
            !page.notices().is_empty(),
            shown,
            "{query}\n{}",
            page.describe()
        );
    }
}

#[test]
fn a_field_not_taken_is_400_beside_it_with_what_was_typed_kept() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    for (body, field, typed, kind) in [
        ("kind=nobody&who=x&access=read", "kind", Some("x"), None),
        ("who=x&access=read", "kind", Some("x"), None),
        (
            "kind=group&kind=user&who=x&access=read",
            "kind",
            Some("x"),
            None,
        ),
        (
            "kind=everyone&who=bob&access=read",
            "who",
            Some("bob"),
            Some("everyone"),
        ),
        ("kind=user&access=read", "who", None, Some("user")),
        ("kind=user&who=&access=read", "who", Some(""), Some("user")),
        (
            "kind=email&who=no-at&access=read",
            "who",
            Some("no-at"),
            Some("email"),
        ),
        (
            "kind=email&who=a%40b%40example.test&access=read",
            "who",
            Some("a@b@example.test"),
            Some("email"),
        ),
        (
            "kind=user&who=a&who=b&access=read",
            "who",
            None,
            Some("user"),
        ),
        (
            "kind=user&who=bob&access=nonsense",
            "access",
            Some("bob"),
            Some("user"),
        ),
    ] {
        let answer = post(&dashboard, &grants_target(NAME), body);
        assert_eq!(answer.status, 400, "{body}\n{}", answer.describe());
        let page = Page::read(answer, dashboard.url(&grants_target(NAME)), body);
        let errors: Vec<String> = field_errors(&page).into_iter().map(|(f, _)| f).collect();
        assert_eq!(errors, [field], "{body}\n{}", page.describe());
        if let Some(typed) = typed {
            assert_eq!(
                group_typed(&page).as_deref(),
                Some(typed),
                "{body}: what was typed kept"
            );
        }
        if let Some(kind) = kind {
            assert_eq!(
                kind_chosen(&page).as_deref(),
                Some(kind),
                "{body}: what was chosen kept"
            );
        }
    }
    assert!(grants_on(&s.admin(), NAME).is_empty(), "nothing changed");
    assert!(records_waited(&s.vm, "grant-set", 0).is_empty());
}

#[test]
fn write_to_everyone_without_confirm_is_303_to_the_page_that_asks_and_changes_nothing() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let base = dashboard.url("/");
    for answer in [
        set_grant(&dashboard, NAME, "everyone", "", "write"),
        post(
            &dashboard,
            &grants_target(NAME),
            "kind=everyone&who=&access=write",
        ),
        post(
            &dashboard,
            &grants_target(NAME),
            "kind=everyone&access=write",
        ),
    ] {
        let location = answer.header("location").and_then(|l| base.join(l).ok());
        assert!(
            answer.status == 303
                && location.as_ref().is_some_and(
                    |at| at.path() == everyone_write_target(NAME) && at.query().is_none()
                ),
            "expected `303` to {}\n{}",
            everyone_write_target(NAME),
            answer.describe()
        );
    }
    assert!(grants_on(&s.admin(), NAME).is_empty(), "nothing changed");
    assert!(records_waited(&s.vm, "grant-set", 0).is_empty());
}

#[test]
fn the_page_that_asks_names_the_resource_and_has_one_form_with_an_empty_confirm() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = the_page_that_asks(&dashboard);
    assert_no_sections(&page, "the page that asks");
    let h1: Vec<String> = page.root().named("h1").iter().map(Element::text).collect();
    assert_eq!(
        h1.iter().map(|t| t.trim().to_owned()).collect::<Vec<_>>(),
        [format!("Give everyone write access to {NAME}?")],
        "{}",
        page.describe()
    );
    let confirm = page.root().with_attr_value("data-vm-confirm", NAME);
    assert!(
        matches!(confirm.as_slice(), [one] if one.attr("data-vm-holder") == Some("everyone")),
        "one element `data-vm-confirm={NAME:?}` with `data-vm-holder=\"everyone\"`\n{}",
        page.describe()
    );
    let forms = page.forms_of("everyone-write");
    let [form] = forms.as_slice() else {
        panic!(
            "one `form[data-vm-form=\"everyone-write\"]`\n{}",
            page.describe()
        );
    };
    assert_eq!(form.method.as_deref(), Some("post"));
    assert_eq!(page.action_of(form).path(), grants_target(NAME));
    assert_eq!(form.hidden("kind"), Some("everyone"));
    assert_eq!(form.hidden("access"), Some("write"));
    assert!(form.has_text_input("confirm"), "{}", page.describe());
    assert_eq!(
        typed_in(&page, "everyone-write", "confirm").as_deref(),
        Some(""),
        "never filled in"
    );
    let root = page.root();
    let inputs = root.with_attr_value("name", "confirm");
    assert!(
        inputs.iter().all(|i| i.attr("autocomplete") == Some("off")),
        "`autocomplete=\"off\"`\n{}",
        page.describe()
    );
    let text = page.body_text();
    for words in [
        "Type the Resource's name to confirm",
        "Give everyone write access",
        "Do not give it",
    ] {
        assert!(text.contains(words), "{words:?} on the page: {text}");
    }
    let back = page.link("data-vm-back");
    assert!(
        back.as_ref()
            .is_some_and(|b| b.path() == resource_target(NAME)),
        "a link back to the Resource's page, got {back:?}"
    );
}

#[test]
fn a_confirm_that_is_not_the_name_is_400_on_the_same_page_with_what_was_typed() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    for typed in [
        "",
        "yes",
        &NAME.to_uppercase(),
        &format!("{NAME} "),
        &format!(" {NAME}"),
    ] {
        let answer = confirm_on_the_page(&dashboard, typed);
        assert_eq!(answer.status, 400, "{typed:?}\n{}", answer.describe());
        let page = Page::read(answer, dashboard.url(&grants_target(NAME)), typed);
        let errors: Vec<String> = field_errors(&page).into_iter().map(|(f, _)| f).collect();
        assert_eq!(errors, ["confirm"], "{typed:?}\n{}", page.describe());
        assert_eq!(
            page.forms_of("everyone-write").len(),
            1,
            "the same page\n{}",
            page.describe()
        );
        assert_eq!(
            typed_in(&page, "everyone-write", "confirm").as_deref(),
            Some(typed),
            "what was typed kept"
        );
    }
    let twice = post(
        &dashboard,
        &grants_target(NAME),
        &format!("kind=everyone&access=write&confirm={NAME}&confirm={NAME}"),
    );
    assert_eq!(
        twice.status,
        400,
        "`confirm` given twice\n{}",
        twice.describe()
    );
    assert!(grants_on(&s.admin(), NAME).is_empty(), "nothing changed");
    assert!(records_waited(&s.vm, "grant-set", 0).is_empty());
}

#[test]
fn the_name_typed_makes_it_and_the_record_says_confirmed() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let base = dashboard.url("/");
    assert_landed(
        &confirm_on_the_page(&dashboard, NAME),
        &base,
        "granted",
        &Holder::Everyone,
        "made",
    );
    assert_eq!(
        grants_on(&s.admin(), NAME),
        [("everyone".to_owned(), "write".to_owned())]
    );
    let records = records_waited(&s.vm, "grant-set", 1);
    let [record] = records.as_slice() else {
        panic!("one `grant-set`: {records:?}");
    };
    assert_eq!(record["everyone"], true, "{record}");
    assert_eq!(record["access"], "write", "{record}");
    assert_eq!(record["confirmed"], true, "{record}");
    assert_eq!(record["by"], json!(administrator().id), "{record}");
    // Asked again when everyone holds it.
    let again = set_grant(&dashboard, NAME, "everyone", "", "write");
    assert_eq!(again.status, 303, "{}", again.describe());
    assert!(
        again
            .header("location")
            .is_some_and(|l| l.contains("everyone-write")),
        "asked every time\n{}",
        again.describe()
    );
    assert_landed(
        &confirm_on_the_page(&dashboard, NAME),
        &base,
        "nothing",
        &Holder::Everyone,
        "again",
    );
}

#[test]
fn confirm_with_another_kind_or_level_is_not_looked_at() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let base = dashboard.url("/");
    assert_landed(
        &post(
            &dashboard,
            &grants_target(NAME),
            "kind=group&who=sre&access=write&confirm=wrong",
        ),
        &base,
        "granted",
        &Holder::group("sre"),
        "a Group",
    );
    assert_landed(
        &post(
            &dashboard,
            &grants_target(NAME),
            "kind=everyone&who=&access=read&confirm=wrong",
        ),
        &base,
        "granted",
        &Holder::Everyone,
        "everyone at read",
    );
}

#[test]
fn the_page_that_asks_is_refused_as_every_page_of_these() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let missing = dashboard.get(&everyone_write_target("no-such-resource"));
    assert_eq!(missing.status, 404, "{}", missing.describe());
    for method in ["POST", "PUT", "DELETE"] {
        let answer = dashboard
            .bare(method, &everyone_write_target(NAME))
            .header("accept", "text/html")
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/x-www-form-urlencoded")
            .body("confirm=devops")
            .send();
        assert_eq!(answer.status, 405, "{method}\n{}", answer.describe());
        assert_eq!(allowed(&answer), strings(&["GET", "HEAD"]), "{method}");
    }
    let staff = alice().in_groups(&["staff"]);
    let other = Dashboard::new(&s.vm, &staff);
    assert_not_an_administrator(
        other.get(&everyone_write_target(NAME)),
        &other.url("/"),
        "the page, by someone who is not a Platform administrator",
    );
    let posted = post(
        &other,
        &grants_target(NAME),
        &format!("kind=everyone&access=write&confirm={NAME}"),
    );
    assert_not_an_administrator(
        posted,
        &other.url("/"),
        "the confirmed form, by someone else",
    );
    let port = s.vm.address().port();
    for (site, origin) in [
        ("same-site", format!("http://board.vm.test:{port}")),
        ("cross-site", "https://elsewhere.example".to_owned()),
    ] {
        let answer = dashboard
            .bare("POST", &grants_target(NAME))
            .header("accept", "text/html")
            .header("origin", &origin)
            .header("sec-fetch-site", site)
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "document")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(format!("kind=everyone&access=write&confirm={NAME}"))
            .send();
        assert_plain_403(&answer, &format!("from {origin}"));
    }
    assert!(grants_on(&s.admin(), NAME).is_empty(), "nothing changed");
}

#[test]
fn each_grant_s_revoke_link_leads_to_a_page_that_names_its_holder_and_revokes_it() {
    let s = world();
    let holders = [
        Holder::Everyone,
        Holder::group("sre"),
        Holder::user("bob"),
        Holder::email("ana@example.test"),
    ];
    for holder in &holders {
        set_ok(&s.admin(), NAME, holder, "read");
    }
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let base = dashboard.url("/");
    let page = dashboard.page(&resource_target(NAME), 200, "four kinds");
    let shown = grants_shown(&page);
    for holder in &holders {
        let (kind, value) = holder_pair(holder);
        let granted = shown
            .iter()
            .find(|g| shown_key(g) == holder.key())
            .unwrap_or_else(|| panic!("{holder:?} on the page\n{}", page.describe()));
        let [(link, _)] = granted.revoke.as_slice() else {
            panic!("one `a[data-vm-revoke]` for {holder:?}: {granted:?}");
        };
        assert_eq!(link.path(), revoke_target(NAME), "{holder:?}");
        assert_eq!(
            query_pairs(link),
            [(kind.clone(), value.clone())],
            "{holder:?}"
        );
        let confirming = dashboard.page(&target_of(link), 200, &format!("revoke {holder:?}"));
        let root = confirming.root();
        let confirm = root.with_attr_value("data-vm-confirm", NAME);
        let grant_value = match holder {
            Holder::Everyone => "everyone",
            other => other.who(),
        };
        assert!(
            matches!(confirm.as_slice(), [one]
                if one.attr("data-vm-holder") == Some(kind.as_str())
                    && one.attr("data-vm-grant") == Some(grant_value)),
            "{holder:?}: `data-vm-holder` and `data-vm-grant` beside `data-vm-confirm`\n{}",
            confirming.describe()
        );
        if let Holder::Group(group) = holder {
            assert_eq!(confirm[0].attr("data-vm-group"), Some(group.as_str()));
        }
        let forms = confirming.forms_of("revoke");
        let [form] = forms.as_slice() else {
            panic!("one revoke form\n{}", confirming.describe());
        };
        let hidden: Vec<(String, String)> = form
            .inputs
            .iter()
            .filter(|(_, t, _)| t == "hidden")
            .map(|(n, _, v)| (n.clone().unwrap_or_default(), v.clone()))
            .collect();
        assert_eq!(
            hidden,
            [(kind.clone(), value.clone())],
            "{holder:?}: the one hidden field"
        );
        let action = confirming.action_of(form);
        let answer = dashboard
            .form_request_from(&confirming.response, &target_of(&action), &form.body(&[]))
            .send();
        assert_landed(
            &answer,
            &base,
            "revoked",
            holder,
            &format!("revoke {holder:?}"),
        );
        let again = dashboard
            .form_request_from(&confirming.response, &target_of(&action), &form.body(&[]))
            .send();
        assert_landed(
            &again,
            &base,
            "nothing",
            holder,
            &format!("revoke {holder:?} again"),
        );
    }
    assert!(grants_on(&s.admin(), NAME).is_empty());
    for query in [
        "",
        "user=bob&group=sre",
        "everyone=false",
        "user=bob&user=eve",
    ] {
        let answer = dashboard.get(&format!("{}?{query}", revoke_target(NAME)));
        assert_eq!(answer.status, 400, "{query:?}\n{}", answer.describe());
    }
}

#[test]
fn with_addresses_a_person_is_shown_by_name_an_address_of_one_person_is_theirs_and_of_two_is_409() {
    const HEDY: &str = "00u-hedy-1914";
    const LEDGER: &str = "ledger";
    let at = Installation::start_with(
        &[],
        &[
            ada_administrator(),
            Person::new(HEDY)
                .named("Hedy Lamarr")
                .email("hedy@example.test"),
            Person::new("00u-twin-a").email("twin@example.test"),
            Person::new("00u-twin-b").email("twin@example.test"),
        ],
        &[],
    );
    for sub in [HEDY, "00u-twin-a", "00u-twin-b"] {
        at.tool_credential_for(sub);
    }
    let admin = at.tool_credential_for(ADA);
    let db = SharedDatabase::create();
    let made = post_as_tool(
        &at,
        &admin,
        "/v1/resources",
        &resource_body(LEDGER, &db, &db.reader),
    );
    assert_eq!(made.status, 201, "{}", made.describe());
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let base = oidc_url(&at, "/");
    let give = |browser: &mut blackbox::browser::Browser, kind: &str, who: &str| {
        let page = oidc_page(
            &at,
            browser,
            &resource_target(LEDGER),
            200,
            "Ada at the Resource's page",
        );
        let form = grant_form(&page);
        let action = page.action_of(&form);
        oidc_post(
            browser,
            &page,
            &action,
            &form.body(&[("kind", kind), ("who", who), ("access", "read")]),
        )
    };
    let answer = give(&mut browser, "email", "HEDY@example.test");
    let location = answer.header("location").and_then(|l| base.join(l).ok());
    assert!(
        answer.status == 303
            && location.as_ref().is_some_and(|l| query_pairs(l)
                == vec![
                    ("changed".to_owned(), "granted".to_owned()),
                    ("user".to_owned(), HEDY.to_owned())
                ]),
        "an address one person is known by is answered as `user=<their id>`\n{}",
        answer.describe()
    );
    let page = oidc_page(
        &at,
        &mut browser,
        &resource_target(LEDGER),
        200,
        "Hedy's Grant",
    );
    let shown = grants_shown(&page);
    let [hedy] = shown.as_slice() else {
        panic!("one Grant\n{}", page.describe());
    };
    assert_eq!(
        (hedy.holder.as_deref(), hedy.group.as_str()),
        (Some("user"), HEDY)
    );
    for words in ["Hedy Lamarr", "hedy@example.test", HEDY] {
        assert!(hedy.text.contains(words), "{words:?}: {hedy:?}");
    }
    let refused = give(&mut browser, "email", "twin@example.test");
    let refused = assert_error_page(
        refused,
        &base,
        409,
        "ambiguous-email",
        &resource_target(LEDGER),
        "an address two people signed in with",
    );
    assert!(
        refused.body_text().contains("twin@example.test"),
        "{}",
        refused.describe()
    );
}
