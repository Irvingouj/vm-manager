//! What the tests of the Dashboard for Platform administrators share
//! (CONTRACT.md, "The Dashboard for Platform administrators"): the
//! administrator's paths under `/admin`, the way in (`a[data-vm-admin]`)
//! and the sub-navigation (`nav[data-vm-admin-sections]`), the refusal page
//! of someone who is not a Platform administrator, the forms of a disable
//! and an enable posted as a browser posts a form of the Dashboard's, the
//! Operation log page read into its entries, fields and links, times
//! written as a browser's `datetime-local` field sends them, and the
//! platform database's tables locked to hold a reading (as
//! `admin_bounds.rs` holds the API's).

use std::thread;
use std::time::Duration;

use url::Url;

use crate::dashboard::{Dashboard, Page, host};
use crate::http::Response;
use crate::page::Element;
use crate::sql::Sql;
use crate::vm::Vm;
use crate::wait::{self, poll_until};
use crate::walks::Site;

/// The prefix of every administrator's page.
pub const PREFIX: &str = "/admin";

/// The list of every Application.
pub const APPLICATIONS: &str = "/admin/applications";

/// The Operation log.
pub const OPERATION_LOG: &str = "/admin/operation-log";

/// The Resources and their Grants.
pub const RESOURCES: &str = "/admin/resources";

/// The outbound list.
pub const OUTBOUND: &str = "/admin/outbound";

/// The installation.
pub const INSTALLATION: &str = "/admin/installation";

/// The Groups of the platform (CONTRACT.md, "Groups of the platform: The
/// Dashboard").
pub const GROUPS: &str = "/admin/groups";

/// A Group of the platform's page: `/admin/groups/<name, percent-encoded>`.
pub fn group_target(name: &str) -> String {
    format!("{GROUPS}/{}", crate::resources::encode_segment(name))
}

/// The page that asks before a Group of the platform is removed, and where
/// its form posts.
pub fn remove_group_target(name: &str) -> String {
    format!("{}/remove", group_target(name))
}

/// The Group of the platform the walks look at.
pub const PLATFORM_GROUP: &str = "on-call";

/// With a Platform administrator's tool `credential`: makes the Group of
/// the platform `name` (described), adds these user ids and one address
/// nobody signed in with (pending), and gives it `read` on `resource`.
pub fn platform_group_named(
    site: &Site,
    credential: &str,
    name: &str,
    members: &[&str],
    resource: &str,
) {
    use serde_json::json;
    let post = |target: &str, body: &serde_json::Value| {
        let answer = crate::tool::bearer(&site.at.vm, target, credential)
            .method("POST")
            .json(body)
            .send();
        assert!(
            matches!(answer.status, 200 | 201),
            "the harness's own setup: {target}\n{}",
            answer.describe()
        );
    };
    post(
        crate::groups::PATH,
        &json!({ "name": name, "description": "Who is on call this week" }),
    );
    let mut add: Vec<serde_json::Value> = members.iter().map(|id| json!({ "user": id })).collect();
    add.push(json!({ "email": "pending-member@example.test" }));
    post(&crate::groups::members_path(name), &json!({ "add": add }));
    post(
        &format!("/v1/resources/{resource}/grants"),
        &crate::groups::grant_body(name, "read"),
    );
}

/// The six sections of `nav[data-vm-admin-sections]`: (`data-vm-section`,
/// the path it links to). "Groups" is a section from "Groups of the
/// platform" on, after "Resources" (CONTRACT.md); the contract names its
/// words, and `groups` as its `data-vm-section` is the harness's reading of
/// the pattern of the five before it. Where Groups stands beside
/// "Outbound" is not said: [`assert_sections`] compares the links as a
/// set, and `outbound_dashboard.rs` holds the order the contract says.
pub const SECTIONS: [(&str, &str); 6] = [
    ("applications", APPLICATIONS),
    ("operation-log", OPERATION_LOG),
    ("resources", RESOURCES),
    ("groups", GROUPS),
    ("outbound", OUTBOUND),
    ("installation", INSTALLATION),
];

/// The words of the administrator's link, as a screen reader says it.
pub const ADMIN_LINK_NAME: &str = "Administration";

/// The page that confirms a disable, and where the disable is posted.
pub fn disable_target(application: &str) -> String {
    format!("/admin/applications/{application}/disable")
}

/// Where the enable is posted.
pub fn enable_target(application: &str) -> String {
    format!("/admin/applications/{application}/enable")
}

/// Every `GET` path of the administrator's pages, with this Application's
/// page that confirms a disable: `/admin` first.
pub fn get_paths(application: &str) -> Vec<String> {
    vec![
        PREFIX.to_owned(),
        APPLICATIONS.to_owned(),
        disable_target(application),
        OPERATION_LOG.to_owned(),
        RESOURCES.to_owned(),
        OUTBOUND.to_owned(),
        INSTALLATION.to_owned(),
        GROUPS.to_owned(),
    ]
}

/// The pages of the administrator's that answer `200` to a Platform
/// administrator, and the section each is (none for the confirmation).
pub fn pages_with_sections(application: &str) -> Vec<(String, Option<&'static str>)> {
    vec![
        (APPLICATIONS.to_owned(), Some("applications")),
        (OPERATION_LOG.to_owned(), Some("operation-log")),
        (RESOURCES.to_owned(), Some("resources")),
        (OUTBOUND.to_owned(), Some("outbound")),
        (INSTALLATION.to_owned(), Some("installation")),
        (GROUPS.to_owned(), Some("groups")),
        (disable_target(application), None),
    ]
}

/// Whether an `href` of a page of the Dashboard leads under `/admin`: a
/// path, or an address on the Dashboard's host, whose path is `/admin` or
/// begins with `/admin`.
pub fn leads_under_admin(href: &str, base: &Url) -> bool {
    if href.trim_start().starts_with("/admin") {
        return true;
    }
    base.join(href)
        .is_ok_and(|to| to.host_str() == Some(host().as_str()) && to.path().starts_with("/admin"))
}

/// Fails unless the page's header holds exactly one link
/// `a[data-vm-admin]` to `/admin/applications`, whose name as a screen
/// reader says it is "Administration", with a mark (`<svg>`) in it, and
/// unless no other element of the page has `data-vm-admin`.
pub fn assert_admin_link(page: &Page, context: &str) {
    let root = page.root();
    let all = root.with_attr("data-vm-admin");
    let headers = root.named("header");
    let in_header: Vec<Element<'_>> = headers
        .iter()
        .flat_map(|h| h.with_attr("data-vm-admin"))
        .collect();
    assert!(
        all.len() == 1 && in_header.len() == 1,
        "{context}: expected exactly one element `data-vm-admin` on the page, in its `<header>`; found {} on the page, {} in a `<header>`\n{}",
        all.len(),
        in_header.len(),
        page.describe()
    );
    let link = all.first().copied();
    let Some(link) = link else { return };
    let href = link.attr("href").unwrap_or_default();
    let to = page.url.join(href).ok();
    assert!(
        link.name() == "a"
            && to
                .as_ref()
                .is_some_and(|u| u.host_str() == Some(host().as_str())
                    && u.path() == APPLICATIONS
                    && u.query().is_none()),
        "{context}: expected `a[data-vm-admin]` to link to {APPLICATIONS}, it is <{}> with href {href:?}\n{}",
        link.name(),
        page.describe()
    );
    assert_eq!(
        link.accessible_name(),
        ADMIN_LINK_NAME,
        "{context}: expected the administrator's link's name, as a screen reader says it, to be {ADMIN_LINK_NAME:?}\n{}",
        page.describe()
    );
    assert!(
        !link.named("svg").is_empty(),
        "{context}: expected the administrator's link to hold its mark (a shield, an `<svg>`)\n{}",
        page.describe()
    );
}

/// Fails unless the page holds nothing of the administrator's way in: no
/// element `data-vm-admin` or `data-vm-admin-sections`, no link whose
/// `href` leads under `/admin`, and not the word "Administration" (in any
/// letter case, anywhere in its markup).
pub fn assert_no_admin_trace(page: &Page, context: &str) {
    for attribute in ["data-vm-admin", "data-vm-admin-sections", "data-vm-section"] {
        assert_eq!(
            page.count(attribute),
            0,
            "{context}: expected no element `{attribute}` for someone who is not a Platform administrator\n{}",
            page.describe()
        );
    }
    let under: Vec<String> = page
        .hrefs()
        .into_iter()
        .filter(|h| leads_under_admin(h, &page.url))
        .collect();
    assert!(
        under.is_empty(),
        "{context}: expected no link under /admin for someone who is not a Platform administrator, found {under:?}\n{}",
        page.describe()
    );
    assert!(
        !page
            .response
            .text()
            .to_lowercase()
            .contains("administration"),
        "{context}: expected not the word \"Administration\" on a page of someone who is not a Platform administrator\n{}",
        page.describe()
    );
}

/// Fails unless the page has, under its header, one
/// `nav[data-vm-admin-sections]` with the six links of [`SECTIONS`] (in
/// any order: the order is `outbound_dashboard.rs`'s), each
/// to its path, the one of `current` with `aria-current="page"` and no
/// other with `aria-current`.
pub fn assert_sections(page: &Page, current: &str, context: &str) {
    let root = page.root();
    let navs = root.with_attr("data-vm-admin-sections");
    assert!(
        navs.len() == 1 && navs.first().is_some_and(|n| n.name() == "nav"),
        "{context}: expected one `nav[data-vm-admin-sections]`, found {:?}\n{}",
        navs.iter().map(Element::name).collect::<Vec<_>>(),
        page.describe()
    );
    let Some(nav) = navs.first() else { return };
    let links: Vec<(String, String, Option<String>)> = nav
        .with_attr("data-vm-section")
        .iter()
        .map(|a| {
            let href = a.attr("href").unwrap_or_default();
            let path = page
                .url
                .join(href)
                .map(|u| u.path().to_owned())
                .unwrap_or_default();
            (
                a.attr("data-vm-section").unwrap_or_default().to_owned(),
                format!("{}:{path}", a.name()),
                a.attr("aria-current").map(str::to_owned),
            )
        })
        .collect();
    let wanted: Vec<(String, String, Option<String>)> = SECTIONS
        .iter()
        .map(|(section, path)| {
            (
                (*section).to_owned(),
                format!("a:{path}"),
                (*section == current).then(|| "page".to_owned()),
            )
        })
        .collect();
    let mut sorted = links;
    sorted.sort();
    let mut wanted_sorted = wanted;
    wanted_sorted.sort();
    assert_eq!(
        sorted,
        wanted_sorted,
        "{context}: expected the six links of the sections (section, element:path, aria-current), {current:?} the current one\n{}",
        page.describe()
    );
    assert_eq!(
        root.with_attr("data-vm-section").len(),
        SECTIONS.len(),
        "{context}: expected the sections' links in `nav[data-vm-admin-sections]` only\n{}",
        page.describe()
    );
}

/// Fails unless the page has no `nav[data-vm-admin-sections]`.
pub fn assert_no_sections(page: &Page, context: &str) {
    assert_eq!(
        page.count("data-vm-admin-sections"),
        0,
        "{context}: expected no `nav[data-vm-admin-sections]` on this page\n{}",
        page.describe()
    );
}

/// Fails unless `<title>` is the page's own name, then ` — Dashboard`.
pub fn assert_title(page: &Page, context: &str) {
    let titles: Vec<String> = page
        .root()
        .named("title")
        .iter()
        .map(Element::text)
        .collect();
    assert!(
        matches!(titles.as_slice(), [t] if t.ends_with(" — Dashboard") && t.len() > " — Dashboard".len()),
        "{context}: expected one `<title>`, the page's own name then \" — Dashboard\", got {titles:?}"
    );
}

/// The refusal page of someone who is not a Platform administrator: `403`,
/// a page of the Dashboard with one `data-vm-error="not-an-administrator"`,
/// one `<h1>`, words saying the pages are for the installation's Platform
/// administrators, members of a Group of the company's directory, to ask
/// IT, a link `a[data-vm-back]` to `/`, and nothing of the way in. Returns
/// the page.
pub fn assert_not_an_administrator(response: Response, base: &Url, context: &str) -> Page {
    assert!(
        response.status == 403,
        "{context}: expected the `403` refusal page of someone who is not a Platform administrator, got\n{}",
        response.describe()
    );
    let page = Page::read(response, base.clone(), context);
    let errors = page.errors();
    assert!(
        matches!(errors.as_slice(), [(reason, text)] if reason == "not-an-administrator" && !text.is_empty()),
        "{context}: expected one element `data-vm-error=\"not-an-administrator\"` with words, got {errors:?}\n{}",
        page.describe()
    );
    let h1 = page.root().named("h1").len();
    assert_eq!(h1, 1, "{context}: expected one `<h1>`\n{}", page.describe());
    let text = page.body_text();
    let lower = text.to_lowercase();
    for (words, what) in [
        (
            "platform administrator",
            "that these pages are for Platform administrators",
        ),
        (
            "group",
            "that they are the members of a Group of the company's directory",
        ),
    ] {
        assert!(
            lower.contains(words),
            "{context}: expected the refusal to say {what}; it says {text:?}"
        );
    }
    assert!(
        text.contains("IT"),
        "{context}: expected the refusal to say to ask the company's IT; it says {text:?}"
    );
    let back = page.link("data-vm-back");
    assert!(
        back.as_ref()
            .is_some_and(|b| b.host_str() == Some(host().as_str()) && b.path() == "/"),
        "{context}: expected a link `a[data-vm-back]` to `/`, got {back:?}\n{}",
        page.describe()
    );
    assert_eq!(
        page.count("data-vm-admin"),
        0,
        "{context}: expected the refusal's header without `a[data-vm-admin]`\n{}",
        page.describe()
    );
    page
}

/// A form of the Dashboard posted to `target` with `body`, as a browser
/// posts a form of the Dashboard's (see [`Dashboard::post_form`]).
pub fn post(dashboard: &Dashboard<'_>, target: &str, body: &str) -> Response {
    dashboard.post_form(target, body)
}

/// The disable form of the page that confirms it, submitted as a person
/// submits it: the page read (`200`), its one `form[data-vm-form="disable"]`
/// posted from that page. The answer.
pub fn confirm_disable(dashboard: &Dashboard<'_>, application: &str) -> Response {
    let target = disable_target(application);
    let page = dashboard.page(
        &target,
        200,
        &format!("the page that confirms disabling {application:?}"),
    );
    let forms = page.forms_of("disable");
    let [form] = forms.as_slice() else {
        panic!(
            "expected one `form[data-vm-form=\"disable\"]` on the page that confirms it, found {}\n{}",
            forms.len(),
            page.describe()
        );
    };
    let action = page.action_of(form);
    dashboard
        .form_request_from(
            &page.response,
            &crate::browser::target_of(&action),
            &form.body(&[]),
        )
        .send()
}

/// The enable form of the Application's page, submitted as a person
/// submits it. The answer.
pub fn press_enable(dashboard: &Dashboard<'_>, application: &str) -> Response {
    let page = dashboard.details(application);
    let forms = page.forms_of("enable");
    let [form] = forms.as_slice() else {
        panic!(
            "expected one `form[data-vm-form=\"enable\"]` on the Application's page, found {}\n{}",
            forms.len(),
            page.describe()
        );
    };
    let action = page.action_of(form);
    dashboard
        .form_request_from(
            &page.response,
            &crate::browser::target_of(&action),
            &form.body(&[]),
        )
        .send()
}

/// An entry of the Operation log as its page shows it.
#[derive(Clone, Debug)]
pub struct Shown {
    pub id: String,
    pub outcome: Option<String>,
    pub time: Option<String>,
    /// The whole element's text.
    pub text: String,
    /// The element's text as a screen reader says it.
    pub spoken: String,
    /// The text of what is in its `<details>`, if it has one.
    pub details: Option<String>,
    /// The text before its `<details>`: what is seen first.
    pub first: String,
    /// `data-vm-reason`'s text, `data-vm-error-code`'s text.
    pub reason: Option<String>,
    pub error_code: Option<String>,
    /// The links `a[data-vm-filter]`: (kind, `href` resolved).
    pub filters: Vec<(String, Url)>,
    /// Whether the element has `data-vm-user`.
    pub has_user_mark: bool,
    /// The names of the `<svg>`s (`aria-label`) inside it.
    pub marks: Vec<Option<String>>,
}

/// Every entry of an Operation log page, in the page's order.
pub fn entries(page: &Page) -> Vec<Shown> {
    page.root()
        .with_attr("data-vm-entry")
        .iter()
        .map(|e| {
            let details = e.named("details");
            let details_text = details.first().map(Element::text);
            let text = e.text();
            let first = match &details_text {
                Some(d) if !d.is_empty() => text.replacen(d.as_str(), "", 1),
                _ => text.clone(),
            };
            Shown {
                id: e.attr("data-vm-entry").unwrap_or_default().to_owned(),
                outcome: e.attr("data-vm-outcome").map(str::to_owned),
                time: e.attr("data-vm-time").map(str::to_owned),
                text,
                spoken: e.spoken(),
                details: details_text,
                first,
                reason: e.with_attr("data-vm-reason").first().map(Element::text),
                error_code: e.with_attr("data-vm-error-code").first().map(Element::text),
                filters: e
                    .with_attr("data-vm-filter")
                    .iter()
                    .filter(|a| a.name() == "a")
                    .filter_map(|a| {
                        Some((
                            a.attr("data-vm-filter")?.to_owned(),
                            page.url.join(a.attr("href")?).ok()?,
                        ))
                    })
                    .collect(),
                has_user_mark: e.has("data-vm-user") || !e.with_attr("data-vm-user").is_empty(),
                marks: e
                    .named("svg")
                    .iter()
                    .map(|s| s.attr("aria-label").map(str::to_owned))
                    .collect(),
            }
        })
        .collect()
}

/// The ids of [`entries`], in the page's order.
pub fn entry_ids(page: &Page) -> Vec<String> {
    entries(page).into_iter().map(|e| e.id).collect()
}

/// The value a field of the filter form holds when the page is shown: the
/// `value` of the input named `name`, or the `value` of the `selected`
/// option of the `select` named `name` (`None` when none is selected).
pub fn field_value(page: &Page, name: &str) -> Option<String> {
    let root = page.root();
    let forms = root.with_attr_value("data-vm-form", "operation-log");
    let form = forms.first()?;
    if let Some(input) = form
        .named("input")
        .into_iter()
        .find(|i| i.attr("name") == Some(name))
    {
        return Some(input.attr("value").unwrap_or_default().to_owned());
    }
    let select = form
        .named("select")
        .into_iter()
        .find(|s| s.attr("name") == Some(name))?;
    let options = select.named("option");
    options
        .iter()
        .find(|o| o.has("selected"))
        .map(|o| o.attr("value").map_or_else(|| o.text(), str::to_owned))
}

/// The page an answer of `status` is, read; fails unless it has that
/// status.
pub fn page_of(answer: Response, dashboard: &Dashboard<'_>, status: u16, context: &str) -> Page {
    assert_eq!(
        answer.status,
        status,
        "{context}: expected `{status}`\n{}",
        answer.describe()
    );
    Page::read(answer, dashboard.url("/"), context)
}

/// The elements `data-vm-field-error`: (field, text).
pub fn field_errors(page: &Page) -> Vec<(String, String)> {
    page.root()
        .with_attr("data-vm-field-error")
        .iter()
        .map(|e| {
            (
                e.attr("data-vm-field-error").unwrap_or_default().to_owned(),
                e.text(),
            )
        })
        .collect()
}

/// The query of an address as (name, value) pairs, decoded.
pub fn query_pairs(url: &Url) -> Vec<(String, String)> {
    url.query_pairs()
        .map(|(n, v)| (n.into_owned(), v.into_owned()))
        .collect()
}

/// An entry's `time` (RFC 3339 in UTC with microseconds, `...Z`) as a
/// browser's `datetime-local` field with `step="1"` sends it: the same
/// without the `Z`.
pub fn as_datetime_local(time: &str) -> String {
    time.trim_end_matches(['Z', 'z']).to_owned()
}

/// A time to the second (`YYYY-MM-DDTHH:MM:SS`), cut from an entry's time.
pub fn to_the_second(time: &str) -> String {
    time.chars().take(19).collect()
}

/// A time to the minute (`YYYY-MM-DDTHH:MM`), cut from an entry's time.
pub fn to_the_minute(time: &str) -> String {
    time.chars().take(16).collect()
}

/// An address of the Operation log page with these filters, each encoded
/// as a form encodes it.
pub fn log_target(filters: &[(&str, &str)]) -> String {
    if filters.is_empty() {
        return OPERATION_LOG.to_owned();
    }
    format!("{OPERATION_LOG}?{}", crate::dashboard::form_body(filters))
}

/// The tables of the platform database, quoted.
fn tables(sql: &Sql) -> Vec<String> {
    sql.batch(
        "SELECT quote_ident(schemaname) || '.' || quote_ident(tablename) FROM pg_tables \
         WHERE schemaname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1",
    )
    .into_iter()
    .filter_map(|row| row.into_iter().next().flatten())
    .collect()
}

/// Locks every table of the program's platform database in a transaction
/// of a connection of the harness's own, which stays open until
/// [`let_go`]: a reading of the platform database waits on it, while the
/// program serves Applications from what it holds in memory.
pub fn lock_everything(vm: &Vm) -> Sql {
    let sql = crate::admin::platform_sql(vm);
    let all = tables(&sql);
    assert!(
        !all.is_empty(),
        "the harness's own check: the platform database has tables"
    );
    sql.batch(&format!(
        "BEGIN; SET LOCAL lock_timeout = '10s'; LOCK TABLE {} IN ACCESS EXCLUSIVE MODE",
        all.join(", ")
    ));
    sql
}

/// Ends the transaction of [`lock_everything`].
pub fn let_go(sql: &Sql) {
    sql.batch("ROLLBACK");
}

/// How many sessions of the program's platform database wait on a lock.
pub fn waiting_on_locks(vm: &Vm) -> usize {
    crate::admin::platform_sql(vm)
        .value(&format!(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = '{}' AND wait_event_type = 'Lock'",
            vm.platform().name()
        ))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Waits until at least `at_least` sessions wait on a lock, at most 10
/// seconds; the harness's own check fails otherwise.
pub fn wait_for_lock_waiters(vm: &Vm, at_least: usize, context: &str) {
    let now = poll_until(
        Duration::from_secs(10),
        Duration::from_millis(20),
        || waiting_on_locks(vm),
        |now| *now >= at_least,
    );
    assert!(
        now >= at_least,
        "the harness's own check, {context}: expected {at_least} readings waiting on the lock within 10 s, {now} are"
    );
}

/// The Resource [`prepare_site`] registers over a real shared database.
pub const SITE_RESOURCE: &str = "lookdb";
/// The Resource [`prepare_site`] registers over a database nobody serves.
pub const SITE_GONE_RESOURCE: &str = "gonedb";
/// The Application [`prepare_site`] makes and disables.
pub const SITE_DISABLED: &str = "frozen";
/// The Application [`prepare_site`] makes without a Version.
pub const SITE_DRAFT: &str = "draft";
/// The Group [`prepare_site`] grants `read` on both Resources.
pub const SITE_GROUP: &str = "finance";

/// What [`prepare_site`] made; the shared database lives as long as it.
pub struct PreparedSite {
    pub db: crate::shared_database::SharedDatabase,
    /// The administrator's tool credential.
    pub credential: String,
}

/// Prepares an installation of the walks (OIDC, over HTTPS) for the pages
/// of Platform administrators, through the platform's API with `admin`'s
/// tool credential (`admin` must be in the administrators' Group at the
/// provider, and in [`SITE_GROUP`]): [`SITE_DISABLED`] made with a
/// Version and disabled, [`SITE_DRAFT`] made with none, [`SITE_RESOURCE`]
/// registered over a shared database of the test's own and
/// [`SITE_GONE_RESOURCE`] over a database that was dropped after it was registered, both granted
/// `read` to [`SITE_GROUP`]; and Operation log entries of three outcomes,
/// each a pull of a Resource's structure: allowed (`admin`'s, on
/// [`SITE_RESOURCE`]), refused (`other`'s, who holds no Grant) and failed
/// (`admin`'s, on [`SITE_GONE_RESOURCE`]). The harness's own check fails
/// unless the Operation log then has an entry of each.
pub fn prepare_site(site: &crate::walks::Site, admin: &str, other: &str) -> PreparedSite {
    use crate::tool::bearer;
    use serde_json::json;
    let vm = &site.at.vm;
    let credential = site.application_of(admin, SITE_DISABLED, Some("Frozen while IT looks at it"));
    let post = |target: &str, body: &serde_json::Value| {
        bearer(vm, target, &credential)
            .method("POST")
            .json(body)
            .send()
    };
    post(
        &format!("/v1/applications/{SITE_DISABLED}/disable"),
        &json!({}),
    )
    .expect_status(200);
    post("/v1/applications", &json!({ "name": SITE_DRAFT })).expect_status(201);
    let db = crate::shared_database::SharedDatabase::create();
    let body = crate::scenario::resource_body(SITE_RESOURCE, &db, &db.reader);
    post("/v1/resources", &body).expect_status(201);
    // Registered while it connects (registering checks the logins), then
    // its database is dropped: nothing serves it.
    let gone = crate::shared_database::SharedDatabase::create();
    let gone_body = crate::scenario::resource_body(SITE_GONE_RESOURCE, &gone, &gone.reader);
    post("/v1/resources", &gone_body).expect_status(201);
    crate::resources::drop_database(&gone);
    for resource in [SITE_RESOURCE, SITE_GONE_RESOURCE] {
        post(
            &format!("/v1/resources/{resource}/grants"),
            &json!({ "group": SITE_GROUP, "access": "read" }),
        )
        .expect_status(200);
    }
    let other_credential = site.credential_for(other);
    for (who, resource) in [
        (credential.as_str(), SITE_RESOURCE),
        (other_credential.as_str(), SITE_RESOURCE),
        (credential.as_str(), SITE_GONE_RESOURCE),
    ] {
        drop(bearer(vm, &format!("/v1/resources/{resource}/structure"), who).send());
    }
    let log = bearer(vm, "/v1/operation-log?limit=1000", &credential).send();
    log.expect_status(200);
    let log = log.json();
    let outcomes: Vec<&str> = log["entries"]
        .as_array()
        .map(|a| a.iter().filter_map(|e| e["outcome"].as_str()).collect())
        .unwrap_or_default();
    for outcome in ["allowed", "refused", "failed"] {
        assert!(
            outcomes.contains(&outcome),
            "the harness's own check: expected an Operation log entry `{outcome}` from the pulls, got {outcomes:?}"
        );
    }
    PreparedSite { db, credential }
}

/// The tables of the platform database the two readings of
/// [`while_two_readings_run`] are held on: the usage that every Application
/// reads and the Operation log. Their names are what the platform database
/// shows (`pg_tables`).
pub const READINGS_TABLES: [&str; 2] = ["public.application_usage", "public.operation_log"];

/// While two readings for Platform administrators run (`GET
/// /v1/admin/applications` and `GET /v1/operation-log` as
/// [`crate::admin::administrator`], each held by [`READINGS_TABLES`]
/// locked, and only those: what does not read them is answered as ever
/// meanwhile), runs `during`; then lets them end. Returns what `during`
/// returned.
pub fn while_two_readings_run<T>(vm: &Vm, during: impl FnOnce() -> T) -> T {
    let sql = crate::admin::platform_sql(vm);
    let all = tables(&sql);
    for table in READINGS_TABLES {
        assert!(
            all.iter().any(|t| t == table),
            "the harness's own check: the platform database has {table}, it has {all:?}"
        );
    }
    sql.batch(&format!(
        "BEGIN; SET LOCAL lock_timeout = '10s'; LOCK TABLE {} IN ACCESS EXCLUSIVE MODE",
        READINGS_TABLES.join(", ")
    ));
    let read = |target: &str| {
        vm.api_as(&crate::people::administrator())
            .request(target)
            .timeout(Duration::from_secs(40))
            .send()
    };
    thread::scope(|scope| {
        let first = scope.spawn(|| read(crate::admin::LIST));
        let second = scope.spawn(|| read(crate::admin::OPERATION_LOG));
        wait_for_lock_waiters(vm, 2, "two readings");
        let result = during();
        let_go(&sql);
        drop(first.join());
        drop(second.join());
        result
    })
}

// ---------------------------------------------------------------------------
// A Resource's page and its Grants (CONTRACT.md, "Resources and Grants in
// full: The Dashboard: a Resource's page and its Grants")
// ---------------------------------------------------------------------------

/// An installation with the stand-in sign-in and the Resource `name`
/// registered.
pub fn stand_in_world(name: &str) -> crate::scenario::Scenario {
    let s = crate::scenario::Scenario::start_with(&crate::dashboard::stand_in_options());
    s.register(name);
    s
}

/// A Resource's page.
pub fn resource_target(name: &str) -> String {
    format!("{RESOURCES}/{name}")
}

/// The page that asks for the Resource's name before `write` to everyone
/// (CONTRACT.md, "A Grant is given to a person, a Group or everyone: The
/// Dashboard").
pub fn everyone_write_target(name: &str) -> String {
    format!("{RESOURCES}/{name}/everyone-write")
}

/// The Resource the looks of the four kinds of Grant are taken on.
pub const FOUR_KINDS_RESOURCE: &str = "holders";

/// Registers [`FOUR_KINDS_RESOURCE`] over `db` with its read and write
/// logins, with a Platform administrator's tool `credential`, and gives it
/// one Grant of each kind: everyone `write` (confirmed with the name),
/// `group` `read`, the person `user` `structure`, and `address` (which
/// nobody signed in with: pending) `read`.
pub fn four_kinds_of_grant(
    site: &Site,
    credential: &str,
    db: &crate::shared_database::SharedDatabase,
    group: &str,
    user: &str,
    address: &str,
) {
    use serde_json::json;
    let post = |target: &str, body: &serde_json::Value| {
        let answer = crate::tool::bearer(&site.at.vm, target, credential)
            .method("POST")
            .json(body)
            .send();
        assert!(
            matches!(answer.status, 200 | 201),
            "the harness's own setup: {target}\n{}",
            answer.describe()
        );
    };
    post(
        "/v1/resources",
        &crate::scenario::resource_body_with_write(FOUR_KINDS_RESOURCE, db, &db.reader, &db.writer),
    );
    let grants = format!("/v1/resources/{FOUR_KINDS_RESOURCE}/grants");
    post(
        &grants,
        &json!({ "everyone": true, "access": "write", "confirm": FOUR_KINDS_RESOURCE }),
    );
    post(&grants, &json!({ "group": group, "access": "read" }));
    post(&grants, &json!({ "user": user, "access": "structure" }));
    post(&grants, &json!({ "email": address, "access": "read" }));
}

/// Where the form that sets a Grant posts.
pub fn grants_target(name: &str) -> String {
    format!("{RESOURCES}/{name}/grants")
}

/// The page that confirms a revoke and where the revoke is posted, without
/// a query.
pub fn revoke_target(name: &str) -> String {
    format!("{RESOURCES}/{name}/revoke")
}

/// The page that confirms revoking `group`'s Grant, the Group percent-encoded.
pub fn revoke_page_target(name: &str, group: &str) -> String {
    format!(
        "{}?group={}",
        revoke_target(name),
        crate::resources::encode_segment(group)
    )
}

/// A Resource's page with `?changed=<changed>&group=<group>`.
pub fn changed_target(name: &str, changed: &str, group: &str) -> String {
    format!(
        "{}?changed={changed}&group={}",
        resource_target(name),
        crate::resources::encode_segment(group)
    )
}

/// Fails unless the answer is the `303` of a Grant set or revoked, to
/// `/admin/resources/<resource>?changed=<changed>&group=<group>` on the
/// Dashboard's address, the Group percent-encoded in `location` (no space,
/// quote, angle bracket or byte beyond ASCII in it, and its value read
/// back is the Group exactly).
pub fn assert_changed_resource(
    response: &crate::http::Response,
    base: &Url,
    resource: &str,
    changed: &str,
    group: &str,
    context: &str,
) {
    let raw = response.header("location").unwrap_or_default();
    let location = base.join(raw);
    let went = match &location {
        Ok(at) => {
            at.host_str() == Some(host().as_str())
                && at.path() == resource_target(resource)
                && query_pairs(at)
                    == vec![
                        ("changed".to_owned(), changed.to_owned()),
                        ("group".to_owned(), group.to_owned()),
                    ]
        }
        Err(_) => false,
    };
    let tidy = raw.is_ascii() && !raw.contains([' ', '"', '<', '>']);
    assert!(
        response.status == 303 && went && tidy,
        "{context}: expected `303` to {}?changed={changed}&group=<{group:?}, percent-encoded>, got\n{}",
        resource_target(resource),
        response.describe()
    );
}

/// Fails unless the answer is a refusal page of the Dashboard: `status`, one
/// element `data-vm-error` of `reason` with words for a person at a browser
/// (no path of the API), `retry-after` with a `503`, and a link
/// `a[data-vm-back]` to `back` (a path, no query). Returns the page.
pub fn assert_error_page(
    response: crate::http::Response,
    base: &Url,
    status: u16,
    reason: &str,
    back: &str,
    context: &str,
) -> Page {
    assert!(
        response.status == status,
        "{context}: expected the refusal `{status}` {reason:?}, got\n{}",
        response.describe()
    );
    let page = Page::read(response, base.clone(), context);
    let errors = page.errors();
    assert!(
        matches!(errors.as_slice(), [(r, text)] if r == reason && !text.is_empty() && !text.contains("/v1/")),
        "{context}: expected one element `data-vm-error={reason:?}` with words for a person at a browser, got {errors:?}\n{}",
        page.describe()
    );
    if status == 503 {
        assert!(
            page.response.header("retry-after").is_some(),
            "{context}: expected `retry-after` on the `503`\n{}",
            page.describe()
        );
    }
    let link = page.link("data-vm-back");
    assert!(
        link.as_ref()
            .is_some_and(|b| b.host_str() == Some(host().as_str()) && b.path() == back),
        "{context}: expected a link `a[data-vm-back]` to {back}, got {link:?}\n{}",
        page.describe()
    );
    page
}

/// The words of the one `data-vm-error` of a page, lower case.
pub fn error_words(page: &Page) -> String {
    crate::dashboard::error_text(page).to_lowercase()
}

/// One Grant as a Resource's page shows it.
#[derive(Clone, Debug)]
pub struct Granted {
    /// `data-vm-grant`: the Group, the user id, the address, or `everyone`.
    pub group: String,
    /// `data-vm-holder`: `group`, `user`, `email` or `everyone`.
    pub holder: Option<String>,
    /// Whether it has an element `data-vm-pending`.
    pub pending: bool,
    pub access: Option<String>,
    pub by: Option<String>,
    pub at: Option<String>,
    /// The element's text.
    pub text: String,
    /// Its links `a[data-vm-revoke]`: (`href` resolved, name as a screen
    /// reader says it).
    pub revoke: Vec<(Url, String)>,
}

/// Every element `data-vm-grant` of a Resource's page, in order.
pub fn grants_shown(page: &Page) -> Vec<Granted> {
    page.root()
        .with_attr("data-vm-grant")
        .iter()
        .map(|e| Granted {
            group: e.attr("data-vm-grant").unwrap_or_default().to_owned(),
            holder: e.attr("data-vm-holder").map(str::to_owned),
            pending: e.has("data-vm-pending") || !e.with_attr("data-vm-pending").is_empty(),
            access: e.attr("data-vm-access").map(str::to_owned),
            by: e.attr("data-vm-granted-by").map(str::to_owned),
            at: e.attr("data-vm-granted-at").map(str::to_owned),
            text: e.text(),
            revoke: e
                .with_attr("data-vm-revoke")
                .iter()
                .filter_map(|a| Some((page.url.join(a.attr("href")?).ok()?, a.accessible_name())))
                .collect(),
        })
        .collect()
}

/// The one form that sets a Grant; fails unless there is exactly one.
pub fn grant_form(page: &Page) -> crate::dashboard::Form {
    let forms = page.forms_of("grant");
    match forms.as_slice() {
        [one] => one.clone(),
        _ => panic!(
            "expected exactly one `form[data-vm-form=\"grant\"]` on the page at {}, found {}\n{}",
            page.url,
            forms.len(),
            page.describe()
        ),
    }
}

/// The value the field `who` (the Group, address or id) of the page's
/// grant form holds.
pub fn group_typed(page: &Page) -> Option<String> {
    let root = page.root();
    let forms = root.with_attr_value("data-vm-form", "grant");
    let form = forms.first()?;
    form.named("input")
        .into_iter()
        .find(|i| i.attr("name") == Some("who"))
        .map(|i| i.attr("value").unwrap_or_default().to_owned())
}

/// The options of the `select name="kind"` of the first
/// `form[data-vm-form=<form>]` of the page: (value, words), in order.
pub fn kind_options(page: &Page, form: &str) -> Vec<(String, String)> {
    let root = page.root();
    let forms = root.with_attr_value("data-vm-form", form);
    let Some(form) = forms.first() else {
        return Vec::new();
    };
    form.named("select")
        .into_iter()
        .filter(|s| s.attr("name") == Some("kind"))
        .flat_map(|s| s.named("option"))
        .map(|o| {
            let words = o.text().trim().to_owned();
            (
                o.attr("value").map_or_else(|| words.clone(), str::to_owned),
                words,
            )
        })
        .collect()
}

/// Fails unless the `kind` of the page's `form[data-vm-form=<form>]` offers
/// `others` in this order with `platform-group` somewhere among them, `group`
/// in the words "A Group from the directory" and `platform-group` in "A
/// Group of the platform" (CONTRACT.md, "Groups of the platform: The
/// Dashboard": "Wherever a page takes a Group").
pub fn assert_group_kinds(page: &Page, form: &str, others: &[&str], context: &str) {
    let options = kind_options(page, form);
    let values: Vec<&str> = options
        .iter()
        .map(|(v, _)| v.as_str())
        .filter(|v| *v != "platform-group")
        .collect();
    assert_eq!(
        values, others,
        "{context}: the kinds besides `platform-group`: {options:?}"
    );
    let words_of = |value: &str| {
        options
            .iter()
            .find(|(v, _)| v == value)
            .map(|(_, w)| w.clone())
    };
    assert_eq!(
        words_of("platform-group").as_deref(),
        Some("A Group of the platform"),
        "{context}: {options:?}"
    );
    assert_eq!(
        words_of("group").as_deref(),
        Some("A Group from the directory"),
        "{context}: {options:?}"
    );
}

/// The value of the option of the grant form's `kind` that is `selected`.
pub fn kind_chosen(page: &Page) -> Option<String> {
    chosen_in(page, "grant", "kind")
}

/// The value of the option of the grant form's `access` that is `selected`.
pub fn access_chosen(page: &Page) -> Option<String> {
    chosen_in(page, "grant", "access")
}

/// The value of the `selected` option of the `select` named `name` in the
/// first `form[data-vm-form=<form>]` of the page.
fn chosen_in(page: &Page, form: &str, name: &str) -> Option<String> {
    let root = page.root();
    let forms = root.with_attr_value("data-vm-form", form);
    let form = forms.first()?;
    let select = form
        .named("select")
        .into_iter()
        .find(|s| s.attr("name") == Some(name))?;
    select
        .named("option")
        .iter()
        .find(|o| o.has("selected"))
        .map(|o| o.attr("value").map_or_else(|| o.text(), str::to_owned))
}

/// The grant form of the Resource's page, filled as a person fills it to
/// give a Group `access`, and sent as a browser sends it from that page.
/// The answer.
pub fn set_access(
    dashboard: &Dashboard<'_>,
    resource: &str,
    group: &str,
    access: &str,
) -> Response {
    set_grant(dashboard, resource, "group", group, access)
}

/// The grant form of the Resource's page with `kind`, `who` and `access`
/// chosen and typed as a person does, sent as a browser sends it from that
/// page. The answer.
pub fn set_grant(
    dashboard: &Dashboard<'_>,
    resource: &str,
    kind: &str,
    who: &str,
    access: &str,
) -> Response {
    let page = dashboard.page(
        &resource_target(resource),
        200,
        &format!("the page of {resource:?}, to give {kind} {who:?} {access:?}"),
    );
    let form = grant_form(&page);
    let action = page.action_of(&form);
    dashboard
        .form_request_from(
            &page.response,
            &crate::browser::target_of(&action),
            &form.body(&[("kind", kind), ("who", who), ("access", access)]),
        )
        .send()
}

/// The revoke form of the page that confirms revoking `group`'s Grant,
/// submitted as a person submits it. The answer.
pub fn confirm_revoke(dashboard: &Dashboard<'_>, resource: &str, group: &str) -> Response {
    let page = dashboard.page(
        &revoke_page_target(resource, group),
        200,
        &format!("the page that confirms revoking {group:?} on {resource:?}"),
    );
    let forms = page.forms_of("revoke");
    let [form] = forms.as_slice() else {
        panic!(
            "expected one `form[data-vm-form=\"revoke\"]` on the page that confirms it, found {}\n{}",
            forms.len(),
            page.describe()
        );
    };
    let action = page.action_of(form);
    dashboard
        .form_request_from(
            &page.response,
            &crate::browser::target_of(&action),
            &form.body(&[]),
        )
        .send()
}

/// Every Grant of the Resource as `GET /v1/resources/<name>/grants` answers
/// them, as (Group, level), by Group.
pub fn api_grants(vm: &Vm, resource: &str) -> Vec<(String, String)> {
    let answer = vm
        .api_as(&crate::people::administrator())
        .list_grants(resource);
    answer.expect_status(200);
    answer.json()["grants"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|g| {
                    (
                        g["group"].as_str().unwrap_or_default().to_owned(),
                        g["access"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The Resource whose Grant [`start_aged`] makes one from before stage three.
pub const OLD_RESOURCE: &str = "oldpay";
/// The Group of that Grant.
pub const OLD_GROUP: &str = "payroll-readers";
/// The Group of the Grant [`start_aged`] gives after the restart.
pub const NEW_GROUP: &str = "finance";
/// The Storage Resource whose directory [`start_aged`] removes.
pub const LOST_RESOURCE: &str = "lostfiles";

/// What [`start_aged`] made; it lives as long as the site's Resources.
pub struct Aged {
    pub db: crate::shared_database::SharedDatabase,
    pub place: crate::storage::Place,
}

/// An installation of the walks (OIDC, over HTTPS, `--storage-root`) on
/// which `admin`'s tool credential has, through the platform's API:
/// [`OLD_RESOURCE`] registered over a shared database of the test's own
/// with a Grant for [`OLD_GROUP`] that has neither who set it nor when (a
/// Grant from before stage three: its columns set to NULL by hand), then
/// [`LOST_RESOURCE`], a Storage Resource whose directory is removed; the
/// program is then ended and started again at the same address, so that it
/// holds what the platform database holds, and [`NEW_GROUP`] is given
/// `write` on [`OLD_RESOURCE`] (a Grant that has both). The harness's own
/// check fails unless [`LOST_RESOURCE`] is then not usable.
pub fn start_aged(people: &[crate::oidc::Person], admin: &str) -> (Site, Aged) {
    start_aged_with(people, admin, None)
}

/// As [`start_aged`], OIDC connected with this directory and its stand-in
/// (`Site::directory`).
pub fn start_aged_with(
    people: &[crate::oidc::Person],
    admin: &str,
    kind: Option<crate::walks::DirectoryKind>,
) -> (Site, Aged) {
    use crate::tool::bearer;
    use serde_json::json;
    let place = crate::storage::Place::new("aged");
    let root = place.root();
    let site = Site::start_restartable_with_directory(
        people,
        &["--storage-root", &root.to_string_lossy()],
        kind,
    );
    let credential = site.credential_for(admin);
    let post = |site: &Site, credential: &str, target: &str, body: &serde_json::Value| {
        bearer(&site.at.vm, target, credential)
            .method("POST")
            .json(body)
            .send()
    };
    let db = crate::shared_database::SharedDatabase::create();
    let body = crate::scenario::resource_body(OLD_RESOURCE, &db, &db.reader);
    post(&site, &credential, "/v1/resources", &body).expect_status(201);
    post(
        &site,
        &credential,
        &format!("/v1/resources/{OLD_RESOURCE}/grants"),
        &json!({ "group": OLD_GROUP, "access": "read" }),
    )
    .expect_status(200);
    let directory = root.join(LOST_RESOURCE);
    std::fs::create_dir_all(&directory)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", directory.display()));
    post(
        &site,
        &credential,
        "/v1/resources",
        &crate::storage::storage_body(LOST_RESOURCE, &directory.to_string_lossy()),
    )
    .expect_status(201);
    post(
        &site,
        &credential,
        &format!("/v1/resources/{LOST_RESOURCE}/grants"),
        &json!({ "group": NEW_GROUP, "access": "read" }),
    )
    .expect_status(200);
    std::fs::remove_dir_all(&directory)
        .unwrap_or_else(|e| panic!("cannot remove {}: {e}", directory.display()));
    crate::resources::forget_who_and_when(&site.at.vm);
    let site = site.restarted();
    let credential = site.credential_for(admin);
    post(
        &site,
        &credential,
        &format!("/v1/resources/{OLD_RESOURCE}/grants"),
        &json!({ "group": NEW_GROUP, "access": "write" }),
    )
    .expect_status(200);
    wait::within(Duration::from_secs(20), Duration::from_millis(200), || {
        let one = bearer(
            &site.at.vm,
            &format!("/v1/admin/resources/{LOST_RESOURCE}"),
            &credential,
        )
        .send();
        if one.status == 200 && one.json()["usable"] == serde_json::json!(false) {
            Ok(())
        } else {
            Err(one)
        }
    })
    .unwrap_or_else(|one| {
        panic!(
            "the harness's own check: expected {LOST_RESOURCE} not usable within 20 s of the start, got\n{}",
            one.describe()
        )
    });
    (site, Aged { db, place })
}

/// Fails unless `answer` is the origin rule's `403`, in `text/plain`.
pub fn assert_plain_403(answer: &Response, context: &str) {
    assert!(
        answer.status == 403
            && answer
                .header("content-type")
                .is_some_and(|t| t.to_ascii_lowercase().starts_with("text/plain")),
        "{context}: expected the origin rule's `403`, `text/plain`\n{}",
        answer.describe()
    );
}

/// Keeps the first refusal's body in `first` (with `what` it answered), and
/// fails unless every later one (`response`, to `who`) is that body byte for
/// byte.
pub fn assert_same_body(
    first: &mut Option<(String, Vec<u8>)>,
    response: &Response,
    what: &str,
    who: &str,
) {
    match first {
        None => *first = Some((what.to_owned(), response.body().to_vec())),
        Some((was, body)) => assert!(
            body.as_slice() == response.body(),
            "{who}: expected the refusal of {what} to be byte for byte that of {was}\n{}",
            response.describe()
        ),
    }
}

/// The one element of `page` that says `data-vm-resource` is `name`.
pub fn element<'a>(page: &'a Page, name: &str) -> Element<'a> {
    let found = page.root().with_attr_value("data-vm-resource", name);
    match found.as_slice() {
        [one] => *one,
        _ => panic!(
            "expected one element `data-vm-resource={name:?}`, found {}\n{}",
            found.len(),
            page.describe()
        ),
    }
}
