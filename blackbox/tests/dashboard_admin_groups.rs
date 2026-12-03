//! Groups of the platform on the Dashboard for Platform administrators
//! (CONTRACT.md, "Groups of the platform: The Dashboard"), with the
//! stand-in: `/admin/groups` (each Group with its members' count and a link
//! to its page, the form that makes one, its field errors with what was
//! typed kept, the `409` pages); a Group's page (its members, each with a
//! link to the page that asks before they are taken out, the member form,
//! what names it, the link to the page that asks before the Group is
//! removed); those pages and their `POST`s; `last-administrator` and
//! `last-contributor` as `409` pages; `platform-group` in the Grant, the
//! administrators' and the sharing forms, with the field error
//! `unknown-group`; the marks of a Group of the platform wherever a page
//! shows a Group, and the links that name it `platform-group=<name>`; who
//! is refused, another origin, `405`.
//!
//! Red now: the paths under `/admin/groups` do not exist and no form takes
//! `platform-group`.

use blackbox::admin_pages::{
    GROUPS, INSTALLATION, assert_error_page, assert_not_an_administrator, assert_plain_403,
    assert_same_body, field_errors, grants_shown, group_target, group_typed, page_of, query_pairs,
    remove_group_target, resource_target, revoke_target, set_grant, stand_in_world,
};
use blackbox::administrators::{Entry, add_with_form, change_body, change_ok, shown_on};
use blackbox::browser::{NAVIGATION_ACCEPT, submitted, target_of};
use blackbox::dashboard::{Dashboard, Page, allowed, form_body, host};
use blackbox::groups::{
    MAX_DESCRIPTION, MAX_GROUPS, add_users, create_ok, fill, grant_ok, member_keys, show_ok,
};
use blackbox::people::{administrator, alice, eve};
use blackbox::resources::encode_segment;
use blackbox::scenario::{RESOURCE, Scenario};
use blackbox::sharing::{
    TRACED, contributors_ok, create_unshared, expected, platform_group, share_ok,
};
use blackbox::{DOMAIN, Response};
use serde_json::json;

const CREW: &str = "crew";
const APP: &str = "incident-board";

/// Where the member form posts.
fn members_target(name: &str) -> String {
    format!("{}/members", group_target(name))
}

/// The page that asks before a member is taken out.
fn remove_member_target(name: &str, kind: &str, value: &str) -> String {
    format!(
        "{}/members/remove?{kind}={}",
        group_target(name),
        encode_segment(value)
    )
}

/// The program with [`RESOURCE`] registered, [`APP`] made by alice, and
/// [`CREW`] (described) with bob and a pending address, holding `read` on
/// [`RESOURCE`], [`APP`] shared with it and on its Contributors.
fn world() -> Scenario {
    let s = stand_in_world(RESOURCE);
    create_unshared(&s.vm, &alice().in_groups(&["staff"]), APP, TRACED);
    create_ok(&s.vm, CREW, Some("The incident crew"));
    blackbox::groups::change_members_ok(
        &s.vm,
        CREW,
        &json!({ "add": [{ "user": "bob" }, { "email": "later@example.test" }] }),
    );
    grant_ok(&s.vm, RESOURCE, CREW, "read");
    let alice_api = s.vm.api_as(&alice().in_groups(&["staff"]));
    share_ok(
        &alice_api,
        &s.vm,
        APP,
        &json!({ "add": [platform_group(CREW)] }),
    );
    contributors_ok(
        &alice_api,
        &s.vm,
        APP,
        &json!({ "add": [platform_group(CREW)] }),
    );
    s
}

/// Fails unless the answer is `303` to `path` with this query on the
/// Dashboard; the page it leads to.
fn assert_303(
    dashboard: &Dashboard<'_>,
    answer: &Response,
    path: &str,
    query: Option<&[(&str, &str)]>,
) -> Page {
    let raw = answer.header("location").unwrap_or_default();
    let went = dashboard.url("/").join(raw).ok();
    assert!(
        answer.status == 303
            && went.as_ref().is_some_and(|at| {
                at.host_str() == Some(host().as_str())
                    && at.path() == path
                    && query.is_none_or(|q| {
                        query_pairs(at)
                            == q.iter()
                                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                                .collect::<Vec<_>>()
                    })
            }),
        "expected `303` to {path} {query:?}, got\n{}",
        answer.describe()
    );
    dashboard.page(
        &target_of(&went.unwrap_or_else(|| dashboard.url("/"))),
        200,
        &format!("the page after the 303 to {path}"),
    )
}

/// The one form of `kind` on the page, filled with `typed` and sent as a
/// browser sends it from that page.
fn submit(dashboard: &Dashboard<'_>, page: &Page, kind: &str, typed: &[(&str, &str)]) -> Response {
    let forms = page.forms_of(kind);
    let [form] = forms.as_slice() else {
        panic!(
            "expected one `form[data-vm-form={kind:?}]`, found {}\n{}",
            forms.len(),
            page.describe()
        );
    };
    let action = page.action_of(form);
    dashboard
        .form_request_from(&page.response, &target_of(&action), &form.body(typed))
        .send()
}

/// The make form of `/admin/groups`, filled and sent.
fn make(dashboard: &Dashboard<'_>, name: &str, description: &str) -> Response {
    let page = dashboard.page(GROUPS, 200, "the list of Groups");
    submit(
        dashboard,
        &page,
        "group",
        &[("name", name), ("description", description)],
    )
}

/// The text of the `textarea` named `name` in the page's first
/// `form[data-vm-form=<form>]`; `None` when there is none.
fn textarea_of(page: &Page, form: &str, name: &str) -> Option<String> {
    let root = page.root();
    let forms = root.with_attr_value("data-vm-form", form);
    let form = forms.first()?;
    form.named("textarea")
        .into_iter()
        .find(|t| t.attr("name") == Some(name))
        .map(|t| t.text_as_written())
}

/// The describe form of the Group's page, its description typed, sent as a
/// browser sends it from that page.
fn describe_with_form(dashboard: &Dashboard<'_>, name: &str, description: &str) -> Response {
    let page = dashboard.page(&group_target(name), 200, "the Group's page");
    submit(
        dashboard,
        &page,
        "describe",
        &[("description", description)],
    )
}

/// The single `<h1>` of a page, its text.
fn heading(page: &Page) -> String {
    let headings: Vec<String> = page
        .root()
        .named("h1")
        .iter()
        .map(blackbox::page::Element::text)
        .collect();
    match headings.as_slice() {
        [one] => one.trim().to_owned(),
        _ => panic!("expected one <h1>, got {headings:?}\n{}", page.describe()),
    }
}

#[test]
fn the_list_shows_each_group_with_its_members_count_and_a_link_to_its_page() {
    let s = world();
    create_ok(&s.vm, "a b", None);
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(GROUPS, 200, "the list of Groups");
    let root = page.root();
    let groups = root.with_attr("data-vm-group");
    let mut seen: Vec<(String, Option<String>)> = groups
        .iter()
        .map(|g| {
            (
                g.attr("data-vm-group").unwrap_or_default().to_owned(),
                g.attr("data-vm-members").map(str::to_owned),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            ("a b".to_owned(), Some("0".to_owned())),
            (CREW.to_owned(), Some("2".to_owned()))
        ],
        "each Group with how many members it has, pending ones counted"
    );
    for group in &groups {
        let name = group.attr("data-vm-group").unwrap_or_default();
        let links = group.with_attr("data-vm-details");
        let [link] = links.as_slice() else {
            panic!("one `a[data-vm-details]` for {name:?}\n{}", page.describe());
        };
        let href = page.url.join(link.attr("href").unwrap_or_default()).ok();
        assert_eq!(
            href.map(|h| target_of(&h)),
            Some(group_target(name)),
            "the link to {name:?}'s page"
        );
        assert!(link.text().contains(name), "its name is the link");
    }
    let crew = groups
        .iter()
        .find(|g| g.attr("data-vm-group") == Some(CREW))
        .map(blackbox::page::Element::text)
        .unwrap_or_default();
    assert!(
        crew.contains("The incident crew"),
        "its description: {crew:?}"
    );
    assert!(
        page.body_text().to_lowercase().contains("directory"),
        "words saying Groups from the company's directory are not listed here"
    );
}

#[test]
fn with_no_group_the_list_says_what_one_is_for_and_keeps_the_form() {
    let s = stand_in_world(RESOURCE);
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(GROUPS, 200, "no Group");
    assert_eq!(page.count("data-vm-group"), 0);
    assert_eq!(page.forms_of("group").len(), 1);
    assert!(!page.body_text().trim().is_empty());
}

#[test]
fn the_make_form_makes_a_group_303_to_its_page() {
    let s = stand_in_world(RESOURCE);
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(GROUPS, 200, "the list of Groups");
    let forms = page.forms_of("group");
    let [form] = forms.as_slice() else {
        panic!("one make form\n{}", page.describe());
    };
    assert_eq!(form.method.as_deref(), Some("post"));
    assert_eq!(form.action.as_deref(), Some(GROUPS));
    assert!(form.has_text_input("name"), "{form:?}");
    assert_eq!(
        textarea_of(&page, "group", "description").as_deref(),
        Some(""),
        "the description is a `textarea`, since a description may have line ends\n{}",
        page.describe()
    );
    assert!(
        page.body_text().contains("Make Group"),
        "the button's words"
    );
    let answer = make(&dashboard, "on call", "Who is on call");
    let after = assert_303(
        &dashboard,
        &answer,
        &group_target("on call"),
        Some(&[("changed", "created")]),
    );
    assert_eq!(heading(&after), "on call");
    assert!(after.body_text().contains("Who is on call"));
    assert_eq!(after.notices(), ["created"]);
    assert_eq!(
        show_ok(&s.vm, "on call")["created_by"],
        json!(administrator().id)
    );
}

#[test]
fn a_field_not_taken_is_400_with_its_error_and_what_was_typed_kept_and_409_pages() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let long = "d".repeat(MAX_DESCRIPTION + 1);
    for (what, name, description, field) in [
        ("an empty name", "", "x", "name"),
        ("a name with a control character", "a\u{7}b", "x", "name"),
        (
            "a description too long",
            "fine",
            long.as_str(),
            "description",
        ),
    ] {
        let page = page_of(make(&dashboard, name, description), &dashboard, 400, what);
        let errors = field_errors(&page);
        assert!(
            matches!(errors.as_slice(), [(f, words)] if f == field && !words.trim().is_empty()),
            "{what}: expected one `data-vm-field-error={field:?}`, got {errors:?}"
        );
        assert!(
            page.response.text().contains(&"d".repeat(40)) || field != "description",
            "{what}: what was typed is kept"
        );
    }
    let typed = page_of(make(&dashboard, "", "kept words"), &dashboard, 400, "kept");
    assert!(
        typed.response.text().contains("kept words"),
        "the description typed is kept"
    );
    // The Group was not made: the link back is to the list.
    assert_error_page(
        make(&dashboard, CREW, ""),
        &dashboard.url("/"),
        409,
        "name-taken",
        GROUPS,
        "name-taken",
    );
    fill(&s.vm, "g", 0, MAX_GROUPS - 1, None);
    assert_error_page(
        make(&dashboard, "one-more", ""),
        &dashboard.url("/"),
        409,
        "too-many",
        GROUPS,
        "too-many",
    );
}

#[test]
fn a_groups_page_shows_its_members_the_member_form_and_what_names_it() {
    let s = world();
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(
            &[
                Entry::user(&administrator().id),
                Entry::platform_group(CREW),
            ],
            &[],
        ),
    );
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(&group_target(CREW), 200, "crew's page");
    assert_eq!(heading(&page), CREW);
    assert!(page.body_text().contains("The incident crew"));
    let root = page.root();
    let members = root.with_attr("data-vm-member");
    let shown: Vec<(String, Option<String>)> = members
        .iter()
        .map(|m| {
            (
                m.attr("data-vm-member").unwrap_or_default().to_owned(),
                m.attr("data-vm-id").map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("user".to_owned(), Some("bob".to_owned())),
            ("email".to_owned(), Some("later@example.test".to_owned()))
        ],
        "in the order added"
    );
    for (member, (kind, id)) in members.iter().zip(&shown) {
        let id = id.as_deref().unwrap_or_default();
        assert!(
            member.text().contains(&administrator().id),
            "who added {id}: {:?}",
            member.text()
        );
        let links = member.with_attr("data-vm-remove");
        let [link] = links.as_slice() else {
            panic!("one `a[data-vm-remove]` for {id}\n{}", page.describe());
        };
        let href = page.url.join(link.attr("href").unwrap_or_default()).ok();
        assert_eq!(
            href.map(|h| target_of(&h)),
            Some(remove_member_target(CREW, kind, id))
        );
    }
    let forms = page.forms_of("member");
    let [form] = forms.as_slice() else {
        panic!("one member form\n{}", page.describe());
    };
    assert_eq!(form.method.as_deref(), Some("post"));
    assert_eq!(form.action.as_deref(), Some(members_target(CREW).as_str()));
    let mut kinds = form.choices("kind");
    kinds.sort();
    assert_eq!(kinds, ["email", "user"]);
    assert!(form.has_text_input("who"));
    assert!(page.body_text().contains("Add member"));

    let named = root.with_attr("data-vm-named-by");
    let [named] = named.as_slice() else {
        panic!("one `data-vm-named-by`\n{}", page.describe());
    };
    let text = named.text();
    assert!(
        text.contains(RESOURCE)
            && text.contains(APP)
            && text.to_lowercase().contains("administrators"),
        "what names it: {text:?}"
    );
    let to_resource = named
        .named("a")
        .iter()
        .filter_map(|a| page.url.join(a.attr("href")?).ok())
        .any(|h| target_of(&h) == resource_target(RESOURCE));
    assert!(to_resource, "a link to the Resource's page: {text:?}");
    let remove = page.link("data-vm-remove-group");
    assert_eq!(
        remove.map(|r| target_of(&r)),
        Some(remove_group_target(CREW))
    );
}

#[test]
fn the_member_form_adds_and_the_page_that_asks_takes_out() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(&group_target(CREW), 200, "crew's page");
    let added = submit(
        &dashboard,
        &page,
        "member",
        &[("kind", "user"), ("who", "carol")],
    );
    let after = assert_303(
        &dashboard,
        &added,
        &group_target(CREW),
        Some(&[("changed", "added")]),
    );
    assert_eq!(after.notices(), ["added"]);
    let again = submit(
        &dashboard,
        &after,
        "member",
        &[("kind", "user"), ("who", "carol")],
    );
    let after = assert_303(
        &dashboard,
        &again,
        &group_target(CREW),
        Some(&[("changed", "nothing")]),
    );
    assert_eq!(after.notices(), ["nothing"], "one there added again");
    let page = dashboard.page(&group_target(CREW), 200, "crew's page");
    let pending = submit(
        &dashboard,
        &page,
        "member",
        &[("kind", "email"), ("who", "new@example.test")],
    );
    assert_303(
        &dashboard,
        &pending,
        &group_target(CREW),
        Some(&[("changed", "added")]),
    );
    assert_eq!(
        member_keys(&show_ok(&s.vm, CREW)),
        expected(&[
            "user:bob",
            "email:later@example.test",
            "user:carol",
            "email:new@example.test"
        ])
    );
    let page = dashboard.page(&group_target(CREW), 200, "crew's page");
    let refused = page_of(
        submit(
            &dashboard,
            &page,
            "member",
            &[("kind", "user"), ("who", "")],
        ),
        &dashboard,
        400,
        "an empty who",
    );
    assert!(
        field_errors(&refused).iter().any(|(f, _)| f == "who"),
        "{:?}",
        field_errors(&refused)
    );

    let asks = dashboard.page(
        &remove_member_target(CREW, "user", "bob"),
        200,
        "the page that asks before bob is taken out",
    );
    assert!(heading(&asks).contains("bob"), "{}", heading(&asks));
    let forms: Vec<blackbox::dashboard::Form> = asks
        .forms()
        .into_iter()
        .filter(|f| {
            f.action
                .as_deref()
                .is_some_and(|a| a.contains("/members/remove"))
        })
        .collect();
    let [form] = forms.as_slice() else {
        panic!("one form on the page that asks\n{}", asks.describe());
    };
    assert_eq!(form.method.as_deref(), Some("post"));
    let action = asks.action_of(form);
    let taken = dashboard
        .form_request_from(&asks.response, &target_of(&action), &form.body(&[]))
        .send();
    let after = assert_303(
        &dashboard,
        &taken,
        &group_target(CREW),
        Some(&[("changed", "removed")]),
    );
    assert_eq!(after.notices(), ["removed"]);
    assert!(
        !member_keys(&show_ok(&s.vm, CREW)).contains(&"user:bob".to_owned()),
        "bob is out"
    );
}

#[test]
fn the_page_that_asks_before_a_group_is_removed_lists_what_goes_and_its_form_removes() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let asks = dashboard.page(&remove_group_target(CREW), 200, "the page that asks");
    assert_eq!(heading(&asks), format!("Remove the Group {CREW}?"));
    let text = asks.body_text();
    for named in ["bob", "later@example.test", RESOURCE, APP] {
        assert!(
            text.contains(named),
            "what goes with it names {named}: {text}"
        );
    }
    let forms = asks.forms_of("remove-group");
    let [form] = forms.as_slice() else {
        panic!("one remove form\n{}", asks.describe());
    };
    assert_eq!(form.buttons.len(), 1, "one button");
    assert!(
        text.contains(&format!("Remove {CREW}")),
        "the button's words"
    );
    let action = asks.action_of(form);
    assert_eq!(target_of(&action), remove_group_target(CREW));
    let answer = dashboard
        .form_request_from(&asks.response, &target_of(&action), &form.body(&[]))
        .send();
    let after = assert_303(
        &dashboard,
        &answer,
        GROUPS,
        Some(&[("changed", "removed"), ("group", CREW)]),
    );
    assert_eq!(after.notices(), ["removed"]);
    assert_eq!(after.count("data-vm-group"), 0);
}

#[test]
fn last_administrator_and_last_contributor_are_409_pages_naming_what_would_be_left_empty() {
    let s = world();
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(&[Entry::platform_group(CREW)], &[]),
    );
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let refuse = |reason: &str| {
        let asks = dashboard.page(&remove_group_target(CREW), 200, "the page that asks");
        // The Group is there: the link back is to its page.
        assert_error_page(
            submit(&dashboard, &asks, "remove-group", &[]),
            &dashboard.url("/"),
            409,
            reason,
            &group_target(CREW),
            reason,
        )
    };
    refuse("last-administrator");
    show_ok(&s.vm, CREW);
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(
            &[Entry::user(&administrator().id)],
            &[Entry::platform_group(CREW)],
        ),
    );
    contributors_ok(
        &s.vm.api_as(&alice().in_groups(&["staff"])),
        &s.vm,
        APP,
        &json!({ "remove": [{ "user": "alice" }] }),
    );
    let page = refuse("last-contributor");
    assert!(page.body_text().contains(APP), "names {APP}");
    show_ok(&s.vm, CREW);
}

#[test]
fn every_form_that_takes_a_group_takes_a_group_of_the_platform_and_says_an_unknown_one() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    // Red now: `400`. CONTRACT.md, "Groups of the platform: The
    // Dashboard": the API's status, `422`, and `unknown-group`, in each
    // page's own form of a refusal.
    // The Grant form and the administrators' form: the form's page again,
    // `data-vm-field-error="who"`, what was typed kept.
    for (what, answer) in [
        (
            "the Grant form",
            set_grant(&dashboard, RESOURCE, "platform-group", "nowhere", "read"),
        ),
        (
            "the administrators' form",
            add_with_form(&dashboard, "platform-group", "nowhere"),
        ),
    ] {
        let page = page_of(answer, &dashboard, 422, what);
        let errors = field_errors(&page);
        assert!(
            matches!(errors.as_slice(), [(f, words)] if f == "who" && !words.trim().is_empty()),
            "{what}: one `data-vm-field-error=\"who\"` with words: {errors:?}\n{}",
            page.describe()
        );
        let typed = if what == "the Grant form" {
            group_typed(&page)
        } else {
            blackbox::administrators::typed_on(&page).1
        };
        assert_eq!(
            typed.as_deref(),
            Some("nowhere"),
            "{what}: what was typed is kept"
        );
    }
    // An Application's page: the refusal page of "Sharing from the
    // Dashboard", `data-vm-error="unknown-group"`, with the way back.
    let alice = Dashboard::new(&s.vm, &alice().in_groups(&["staff"]));
    let back = format!("/applications/{APP}");
    assert_error_page(
        alice.share(APP, "platform-group", "nowhere"),
        &alice.url("/"),
        422,
        "unknown-group",
        &back,
        "the sharing form",
    );
    // For a Platform administrator, the field error links to where Groups
    // of the platform are made.
    let page = page_of(
        set_grant(&dashboard, RESOURCE, "platform-group", "nowhere", "read"),
        &dashboard,
        422,
        "the Grant form",
    );
    assert!(
        page.hrefs().iter().any(|h| h.ends_with(GROUPS)),
        "a link to {GROUPS}\n{}",
        page.describe()
    );
    // A Group of the platform that is there is taken by each.
    create_ok(&s.vm, "ops", None);
    let given = set_grant(&dashboard, RESOURCE, "platform-group", "ops", "write");
    assert_eq!(given.status, 303, "{}", given.describe());
    let added = add_with_form(&dashboard, "platform-group", "ops");
    assert_eq!(added.status, 303, "{}", added.describe());
}

#[test]
fn a_revoke_that_names_a_group_of_the_platform_that_does_not_exist_is_422_unknown_group() {
    // Red now: the revoke answers `303` with `changed=nothing`. No page
    // offers such a revoke: the request is written by hand, with the one
    // field a revoke's form holds, `<kind>=<value>`.
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let before = grants_shown(&dashboard.page(
        &resource_target(RESOURCE),
        200,
        "the Resource's page before",
    ))
    .len();
    let answer = dashboard.post_form(&revoke_target(RESOURCE), "platform-group=nowhere");
    let page = assert_error_page(
        answer,
        &dashboard.url("/"),
        422,
        "unknown-group",
        &resource_target(RESOURCE),
        "a revoke naming a Group of the platform that does not exist",
    );
    assert!(
        page.hrefs().iter().any(|h| h.ends_with(GROUPS)),
        "for a Platform administrator, a link to {GROUPS}\n{}",
        page.describe()
    );
    let after =
        grants_shown(&dashboard.page(&resource_target(RESOURCE), 200, "the Resource's page after"))
            .len();
    assert_eq!(after, before, "nothing changed");
}

#[test]
fn a_group_of_the_platform_is_marked_wherever_a_page_shows_a_group() {
    let s = world();
    s.grant(RESOURCE, CREW, "structure");
    change_ok(
        &s.vm,
        &administrator(),
        &change_body(
            &[
                Entry::user(&administrator().id),
                Entry::platform_group(CREW),
            ],
            &[],
        ),
    );
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(&resource_target(RESOURCE), 200, "the Resource's page");
    let grants = grants_shown(&page);
    let marks: Vec<(Option<&str>, &str)> = grants
        .iter()
        .filter(|g| g.group == CREW)
        .map(|g| (g.holder.as_deref(), g.group.as_str()))
        .collect();
    assert_eq!(
        marks,
        [(Some("group"), CREW), (Some("platform-group"), CREW)],
        "two Grants, the directory's first"
    );
    let platform = grants
        .iter()
        .find(|g| g.holder.as_deref() == Some("platform-group"))
        .unwrap_or_else(|| panic!("{grants:?}"));
    assert!(
        platform
            .revoke
            .iter()
            .any(|(h, _)| h.query().is_some_and(|q| q.contains("platform-group=crew"))),
        "its revoke link names it platform-group=crew: {platform:?}"
    );
    let installation = dashboard.page(INSTALLATION, 200, "the installation");
    let entry = shown_on(&installation)
        .into_iter()
        .find(|e| e.kind == "platform-group")
        .unwrap_or_else(|| {
            panic!(
                "`data-vm-administrator=\"platform-group\"`\n{}",
                installation.describe()
            )
        });
    assert_eq!(entry.id.as_deref(), Some(CREW));
    assert!(
        entry
            .remove
            .iter()
            .any(|(h, _)| h.query().is_some_and(|q| q.contains("platform-group=crew"))),
        "{entry:?}"
    );
    let app = Dashboard::new(&s.vm, &alice().in_groups(&["staff"])).details(APP);
    assert!(
        app.shared_keys()
            .contains(&format!("platform-group:{CREW}")),
        "data-vm-shared=\"platform-group\": {:?}",
        app.shared_keys()
    );
    assert!(
        app.contributor_keys()
            .contains(&format!("platform-group:{CREW}")),
        "data-vm-contributor=\"platform-group\": {:?}",
        app.contributor_keys()
    );
}

#[test]
fn someone_who_is_not_an_administrator_is_refused_before_anything() {
    let s = world();
    let eve = eve().in_groups(&["staff"]);
    let dashboard = Dashboard::new(&s.vm, &eve);
    let mut first: Option<(String, Vec<u8>)> = None;
    for (method, target, body) in [
        ("GET", GROUPS.to_owned(), None),
        ("GET", group_target(CREW), None),
        ("GET", group_target("not-there"), None),
        ("GET", remove_group_target(CREW), None),
        ("GET", remove_member_target(CREW, "user", "bob"), None),
        ("POST", GROUPS.to_owned(), Some("name=mine")),
        ("POST", members_target(CREW), Some("kind=user&who=eve")),
        ("POST", remove_group_target(CREW), Some("")),
        ("DELETE", GROUPS.to_owned(), None),
    ] {
        let answer = match body {
            Some(body) => dashboard.post_form(&target, body),
            None => dashboard.navigation(method, &target).send(),
        };
        assert_same_body(&mut first, &answer, &format!("{method} {target}"), &eve.id);
        assert_not_an_administrator(answer, &dashboard.url("/"), &target);
    }
    assert_eq!(
        member_keys(&show_ok(&s.vm, CREW)),
        expected(&["user:bob", "email:later@example.test"]),
        "nothing changed"
    );
}

#[test]
fn a_form_from_another_origin_is_403_and_changes_nothing() {
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let other = format!("http://board.{DOMAIN}:{}", s.vm.address().port());
    for (target, body) in [
        (GROUPS.to_owned(), form_body(&[("name", "x")])),
        (
            members_target(CREW),
            form_body(&[("kind", "user"), ("who", "eve")]),
        ),
        (remove_group_target(CREW), String::new()),
    ] {
        let request = submitted(
            dashboard
                .bare("POST", &target)
                .header("accept", NAVIGATION_ACCEPT),
            &other,
            "same-site",
            &body,
        );
        assert_plain_403(&request.send(), &target);
    }
    show_ok(&s.vm, CREW);
    assert_eq!(member_keys(&show_ok(&s.vm, CREW)).len(), 2);
}

#[test]
fn another_method_is_405_with_allow() {
    let s = world();
    add_users(&s.vm, CREW, &["carol"]);
    let dashboard = Dashboard::new(&s.vm, &administrator());
    for (target, method, want) in [
        (GROUPS.to_owned(), "DELETE", &["GET", "HEAD", "POST"][..]),
        (GROUPS.to_owned(), "PUT", &["GET", "HEAD", "POST"][..]),
        (group_target(CREW), "DELETE", &["GET", "HEAD", "POST"][..]),
        (group_target(CREW), "PUT", &["GET", "HEAD", "POST"][..]),
        (members_target(CREW), "GET", &["POST"][..]),
        (
            remove_group_target(CREW),
            "DELETE",
            &["GET", "HEAD", "POST"][..],
        ),
    ] {
        let answer = dashboard.navigation(method, &target).send();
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
fn the_describe_form_changes_the_description_303_with_described_or_nothing() {
    // CONTRACT.md, "Groups of the platform: The Dashboard": the
    // description in one `form[data-vm-form="describe"]`.
    let s = world();
    let dashboard = Dashboard::new(&s.vm, &administrator());
    let page = dashboard.page(&group_target(CREW), 200, "crew's page");
    let forms = page.forms_of("describe");
    let [form] = forms.as_slice() else {
        panic!("one describe form\n{}", page.describe());
    };
    assert_eq!(form.method.as_deref(), Some("post"));
    assert_eq!(form.action.as_deref(), Some(group_target(CREW).as_str()));
    assert_eq!(
        textarea_of(&page, "describe", "description").as_deref(),
        Some("The incident crew"),
        "the `textarea` holds the description"
    );
    assert!(page.body_text().contains("Save description"));

    let lines = "On call\nevery week";
    let after = assert_303(
        &dashboard,
        &describe_with_form(&dashboard, CREW, lines),
        &group_target(CREW),
        Some(&[("changed", "described")]),
    );
    assert_eq!(after.notices(), ["described"]);
    assert_eq!(
        show_ok(&s.vm, CREW)["description"],
        lines,
        "a line end kept as typed"
    );
    assert_eq!(
        textarea_of(&after, "describe", "description")
            .map(|t| t.replace("\r\n", "\n"))
            .as_deref(),
        Some(lines)
    );
    let same = assert_303(
        &dashboard,
        &describe_with_form(&dashboard, CREW, lines),
        &group_target(CREW),
        Some(&[("changed", "nothing")]),
    );
    assert_eq!(same.notices(), ["nothing"]);

    let long = "d".repeat(MAX_DESCRIPTION + 1);
    for (what, typed) in [
        ("over the bound", long.as_str()),
        ("a control character", "bad\u{7}words"),
    ] {
        let page = page_of(
            describe_with_form(&dashboard, CREW, typed),
            &dashboard,
            400,
            what,
        );
        let errors = field_errors(&page);
        assert!(
            matches!(errors.as_slice(), [(f, words)] if f == "description" && !words.trim().is_empty()),
            "{what}: one `data-vm-field-error=\"description\"`, got {errors:?}"
        );
        assert_eq!(
            textarea_of(&page, "describe", "description").as_deref(),
            Some(typed),
            "{what}: what was typed is kept"
        );
        assert_eq!(
            show_ok(&s.vm, CREW)["description"],
            lines,
            "{what}: nothing changed"
        );
    }
}
