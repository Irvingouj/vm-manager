//! The pages of Platform administrators under `/admin` (blackbox/CONTRACT.md,
//! "The Dashboard for Platform administrators"): HTML of the platform's own
//! in the one theme, as [`super::pages`] writes the rest of the Dashboard,
//! built by `maud::html!`, which escapes everything it interpolates (ADR
//! 0034, rule 26).
//!
//! Each page shows the same facts as the API. Resource pages use
//! `resource_access` and share the API's presentation types.
//!
//! **Size.** Bounded by the readings: 100 Applications, each with at most
//! 20 Contributors and 200 declared Resources; 100 entries of the Operation
//! log within 4 MiB as the API writes them (escaping makes a page at most
//! six times that, at worst); every Resource with its Grants, as `GET
//! /v1/resources` answers them all today.

use std::collections::BTreeMap;

use hyper::StatusCode;
use maud::{Markup, html};
use url::form_urlencoded;

use super::admin::{AdministratorForm, AdministratorsNotice};
use super::pages::{
    self, Person, PersonKind, Records, Viewer, disabled_mark, not_deployed, thousands, when,
    when_second,
};
use super::path::{DashboardPath, DashboardPattern};
use crate::administrators::AddedBy;
use crate::api::CutDeclared;
use crate::api::{AdminResourceView, LogFilter, LogQuery};
use crate::credentials::NotServed;
use crate::oidc::connection::{
    DirectoryEntries, DirectoryNotes, DirectoryView, GroupsCounts, LastRefusal, Stored,
    StoredDirectory,
};
use crate::oidc::directory::Ask as DirectoryAsk;
use crate::oplog::{LoggedEntry, Outcome};
use crate::registry::{AdminApplication, DeclaredAccess};
use crate::resource_name::ResourceName;
use crate::resources::ResourceKind;
use crate::sign_in::SignInWay;
use crate::theme::{self, Icon, Layout, Mark, NoticeAttrs, Role};
use crate::who::{Entry, EntryKind, Named};
use authz::AccessLevel;

type Answer = hyper::Response<http_body_util::Full<bytes::Bytes>>;

/// The list of Resources.
const RESOURCES_PATH: &str = DashboardPattern::AdminResources.word();

/// The mark of a Resource of `kind`: a Storage Resource's is files', a
/// database's a cylinder (blackbox/CONTRACT.md, "The tool and the
/// Dashboard": a Storage Resource is never marked to be a database).
fn kind_icon(kind: Option<ResourceKind>) -> Icon {
    match kind {
        Some(ResourceKind::Storage) => Icon::File,
        _ => Icon::Database,
    }
}

/// A note beside a Group that breaks the rule of a Group (a stored Grant
/// edited by hand): it matches nobody, so the Grant has no effect.
fn no_effect(group: &str) -> Markup {
    html! {
        @if crate::resources::Group::check(group).is_err() {
            " " span.unseen data-vm-no-effect { (Icon::Warn.svg()) "has no effect: not a Group's name" }
        }
    }
}

/// A Resource's kind in words, where a page says it.
fn kind_words(kind: Option<ResourceKind>) -> &'static str {
    match kind {
        Some(ResourceKind::Storage) => "Storage",
        _ => "Postgres",
    }
}

listed! {
    /// The six sections of the pages of Platform administrators, each with
    /// the word the markup names it by (`parts`).
    pub(crate) Section {
        Applications,
        OperationLog,
        Resources,
        Groups,
        Outbound,
        Installation,
    }
}

impl Section {
    fn parts(self) -> SectionParts {
        let (value, path, words, icon) = match self {
            Self::Applications => (
                "applications",
                DashboardPattern::AdminApplications.word(),
                "Applications",
                Icon::Window,
            ),
            Self::OperationLog => (
                "operation-log",
                DashboardPattern::OperationLog.word(),
                "Operation log",
                Icon::Log,
            ),
            Self::Resources => (
                "resources",
                DashboardPattern::AdminResources.word(),
                "Resources",
                Icon::Database,
            ),
            Self::Groups => (
                "groups",
                DashboardPattern::AdminGroups.word(),
                "Groups",
                Icon::Group,
            ),
            Self::Outbound => (
                "outbound",
                DashboardPattern::Outbound.word(),
                "Outbound",
                Icon::Outbound,
            ),
            Self::Installation => (
                "installation",
                DashboardPattern::Installation.word(),
                "Installation",
                Icon::Server,
            ),
        };
        SectionParts {
            value,
            path,
            words,
            icon,
        }
    }
}

/// How a section is shown in the bar and named in the page's markup.
struct SectionParts {
    value: &'static str,
    path: &'static str,
    words: &'static str,
    icon: Icon,
}

/// The sections, under the header: the one of the page itself current.
fn sections(current: Section) -> Markup {
    html! {
        nav.sections data-vm-admin-sections aria-label="Sections" {
            ul {
                @for section in Section::ALL.iter().copied() {
                    @let part = section.parts();
                    li {
                        a data-vm-section=(part.value) href=(part.path) aria-current=[(section == current).then_some("page")] {
                            (part.icon.svg())
                            span.word { (part.words) }
                        }
                    }
                }
            }
        }
    }
}

/// A page of one of the sections: the sections, then `main`.
pub(super) fn section_page(
    status: StatusCode,
    viewer: &Viewer<'_>,
    section: Section,
    title: &str,
    main: &Markup,
) -> Answer {
    pages::page(
        status,
        viewer,
        title,
        Layout::Column,
        &html! { (sections(section)) (main) },
    )
}

/// The heading of a section's page.
pub(super) fn page_title(title: &str) -> Markup {
    html! { h1.page-title { (title) } }
}

/// `403` to everyone who is not a Platform administrator, whatever the
/// path under `/admin`, its parameters and its body: nothing in it depends
/// on them.
pub(crate) fn not_an_administrator(viewer: &Viewer<'_>) -> Answer {
    pages::page(
        StatusCode::FORBIDDEN,
        viewer,
        "For Platform administrators",
        Layout::Card,
        &html! {
            (theme::state_title(Mark::Info, Icon::Lock, "For Platform administrators"))
            p data-vm-error="not-an-administrator" { "These pages are for this installation's Platform administrators: the members of a Group of your company's directory. If you should be one, ask your company's IT." }
            div.actions {
                a.btn.primary data-vm-back href="/" {
                    (Icon::Back.svg())
                    "Your Applications"
                }
            }
        },
    )
}

/// `503` at once: two readings for Platform administrators run already.
pub(crate) fn busy(viewer: &Viewer<'_>, section: Section, title: &str) -> Answer {
    section_page(
        StatusCode::SERVICE_UNAVAILABLE,
        viewer,
        section,
        title,
        &html! { (page_title(title)) (busy_notice()) },
    )
}

/// The sentence of a reading refused while two run.
const BUSY_WORDS: &str =
    "Other readings for Platform administrators are running just now: try again shortly.";

/// The notice of a reading that cannot be had now (`data-vm-error`
/// `unavailable`, said at once).
fn unavailable_notice(words: impl maud::Render) -> Markup {
    theme::notice(
        Mark::Warn,
        NoticeAttrs {
            role: Some(Role::Alert),
            error: Some("unavailable"),
            ..NoticeAttrs::default()
        },
        words,
    )
}

/// The words of a reading refused while two run.
fn busy_notice() -> Markup {
    unavailable_notice(BUSY_WORDS)
}

/// `503` of an Application's page or the page that confirms a disable,
/// while two readings run.
pub(crate) fn busy_card(viewer: &Viewer<'_>) -> Answer {
    pages::page(
        StatusCode::SERVICE_UNAVAILABLE,
        viewer,
        "Try again shortly",
        Layout::Card,
        &html! {
            (theme::state_title(Mark::Warn, Icon::Later, "Try again shortly"))
            p data-vm-error="unavailable" { (BUSY_WORDS) }
        },
    )
}

/// `404` of an Application named on a page of Platform administrators
/// (also a name none could have): back to every Application.
pub(crate) fn no_application(viewer: &Viewer<'_>, name: &str) -> Answer {
    pages::page(
        StatusCode::NOT_FOUND,
        viewer,
        "No such Application",
        Layout::Card,
        &html! {
            (theme::state_title(Mark::Info, Icon::Unknown, "No such Application"))
            p data-vm-error="not-found" { "There is no Application named " code { (name) } "." }
            div.actions {
                a.btn.primary data-vm-back href=(DashboardPattern::AdminApplications.word()) {
                    (Icon::Back.svg())
                    "Every Application"
                }
            }
        },
    )
}

/// Usage as a line: requests and Users, with the period said.
fn usage_line(requests: i64, users: i64) -> Markup {
    html! {
        p.usage-line {
            (Icon::Activity.svg())
            span.num { (thousands(requests)) }
            " " (if requests == 1 { "request" } else { "requests" }) " by "
            (Icon::Person.svg())
            span.num { (thousands(users)) }
            " " (if users == 1 { "User" } else { "Users" }) " in the last 30 days"
        }
    }
}

/// `GET /admin/applications/<name>/disable`: the page that names the
/// Application and asks; of one disabled already, since when and by whom.
pub(crate) fn confirm_disable(viewer: &Viewer<'_>, application: &AdminApplication) -> Answer {
    let name = application.name.as_str();
    let main = match &application.disabled {
        Some(disabled) => html! {
            div.confirm data-vm-confirm=(name) {
                (theme::state_title(Mark::Info, Icon::Lock, format!("{name} is disabled already")))
                p data-vm-disabled=(disabled.since.text()) data-vm-disabled-by=(disabled.by) {
                    "Disabled on " time datetime=(disabled.since.text()) { (when(disabled.since)) }
                    " by " code.id { (disabled.by) } ". It is enabled again on its page."
                }
                div.actions {
                    a.btn.primary data-vm-back href=(DashboardPath::Application(name)) {
                        (Icon::Back.svg())
                        "Its page"
                    }
                }
            }
        },
        None => html! {
            div.confirm data-vm-confirm=(name) {
                (theme::state_title(Mark::Warn, Icon::Stop, format!("Disable {name}?")))
                p.lead { "From the moment you confirm, its address answers every request that it is disabled, those in flight included. Nothing of it is deleted, and its Contributors can still deploy. \u{201c}Enable " (name) "\u{201d} on its page serves it again." }
                (usage_line(application.requests, application.users))
                div.actions {
                    form data-vm-form="disable" method="post" action=(DashboardPath::Disable(name)) {
                        button type="submit" class="danger-fill" {
                            (Icon::Stop.svg())
                            "Disable " (name)
                        }
                    }
                    a.btn.quiet data-vm-back href=(DashboardPath::Application(name)) { "Keep it serving" }
                }
            }
        },
    };
    pages::page(
        StatusCode::OK,
        viewer,
        &format!("Disable {name}"),
        Layout::Card,
        &main,
    )
}

/// `GET /admin/applications`: one page of every Application, as `GET
/// /v1/admin/applications` answers it. `declared`: each one's Declared
/// access cut, and how many more it declares.
pub(crate) fn every_application(
    viewer: &Viewer<'_>,
    rows: &[AdminApplication],
    declared: &[CutDeclared],
    after: Option<&str>,
    next: Option<&str>,
) -> Answer {
    let records = viewer.records_people();
    let main = html! {
        (page_title("Every Application"))
        @if let Some(first) = rows.first() {
            p.legend {
                span { (Icon::Activity.svg()) "Requests" }
                span { (Icon::Person.svg()) "Users" }
                span { "in the last 30 days, counted from " (first.usage_from) }
            }
            ul.apps {
                @for (application, declared) in rows.iter().zip(declared) {
                    li { (admin_card(application, declared.access.as_ref(), declared.more, records)) }
                }
            }
        } @else if after.is_none() {
            div.empty {
                p.first { "The installation has no Application yet." }
                p { "A Builder makes one with the command-line tool " code { "vibe" } "." }
            }
        } @else {
            div.empty { p.first { "There is no Application after this place in the list." } }
        }
        (pager(DashboardPattern::AdminApplications.word(), after, next))
    };
    section_page(
        StatusCode::OK,
        viewer,
        Section::Applications,
        "Every Application",
        &main,
    )
}

/// The pages' links under a list at `path`: back to the first page when
/// the page is not the first (`after`), on to the next one when there is
/// one (`next`, the place it starts after). Nothing when neither is.
fn pager(path: &str, after: Option<&str>, next: Option<&str>) -> Markup {
    html! {
        @if after.is_some() || next.is_some() {
            nav.pages aria-label="Pages" {
                @if after.is_some() {
                    a.btn data-vm-first href=(path) {
                        (Icon::Back.svg())
                        "The first page"
                    }
                }
                @if let Some(next) = next {
                    a.btn.next data-vm-next href={(path) "?after=" (theme::query_value(next))} {
                        "Next page"
                        (Icon::Forward.svg())
                    }
                }
            }
        }
    }
}

/// `400`: an `after` the API would refuse, on the page of `section`
/// (`title`) of the list at `path` whose places are each of a `what`.
fn not_a_place_in(
    viewer: &Viewer<'_>,
    section: Section,
    title: &str,
    path: &str,
    what: &str,
) -> Answer {
    section_page(
        StatusCode::BAD_REQUEST,
        viewer,
        section,
        title,
        &html! {
            (page_title(title))
            (theme::notice(
                Mark::Error,
                NoticeAttrs {
                    role: Some(Role::Alert),
                    error: Some("malformed"),
                    ..NoticeAttrs::default()
                },
                format!("This address does not name a place in the list: it names no {what} that could be."),
            ))
            nav.pages aria-label="Pages" {
                a.btn data-vm-first href=(path) {
                    (Icon::Back.svg())
                    "The first page"
                }
            }
        },
    )
}

/// `400`: an `after` the API would refuse.
pub(crate) fn not_a_place(viewer: &Viewer<'_>) -> Answer {
    not_a_place_in(
        viewer,
        Section::Applications,
        "Every Application",
        DashboardPattern::AdminApplications.word(),
        "Application",
    )
}

/// One Application of the list of every Application.
fn admin_card(
    application: &AdminApplication,
    declared: Option<&DeclaredAccess>,
    more: usize,
    records: Records,
) -> Markup {
    let name = application.name.as_str();
    let serving = application
        .serving_version
        .map_or_else(|| "none".to_owned(), |n| n.to_string());
    let shared = if application.everyone {
        "everyone who can sign in".to_owned()
    } else if application.groups == 0 && application.people == 0 {
        "nobody: only its Contributors open it".to_owned()
    } else {
        format!(
            "{} {} and {} {}",
            thousands(application.groups),
            if application.groups == 1 {
                "Group"
            } else {
                "Groups"
            },
            thousands(application.people),
            if application.people == 1 {
                "person"
            } else {
                "people"
            }
        )
    };
    let resources = declared.map(|declared| &declared.resources);
    html! {
        article.app.card data-vm-application=(name) data-vm-serving=(serving)
            data-vm-requests=(application.requests) data-vm-users=(application.users)
            data-vm-disabled=[application.disabled.as_ref().map(|d| d.since.text())]
        {
            div.text {
                div.app-head {
                    h2 { a.name data-vm-details href=(DashboardPath::Application(name)) { (name) } }
                    @if application.disabled.is_some() {
                        (disabled_mark())
                    } @else if application.serving_version.is_none() {
                        (not_deployed())
                    }
                }
                @if let Some(description) = &application.description {
                    p.desc data-vm-description { (description) }
                }
            }
            p.usage {
                span {
                    (Icon::Activity.svg())
                    span.num { (thousands(application.requests)) }
                    span.vh { " requests," }
                }
                span {
                    (Icon::Person.svg())
                    span.num { (thousands(application.users)) }
                    span.vh { " Users" }
                }
            }
            details.more {
                summary { "Details" span.vh { " of " (name) } }
                dl.facts {
                    @match (application.serving_version, application.latest_version) {
                        (Some(serving), Some(latest)) if latest != serving => {
                            dt { "Serving" } dd { "Version " (serving) }
                            dt { "Latest" } dd { "Version " (latest) }
                        }
                        (Some(serving), _) => {
                            dt { "Serving" } dd { "Version " (serving) }
                        }
                        (None, Some(latest)) => {
                            dt { "Serving" } dd { "No Version" }
                            dt { "Latest" } dd { "Version " (latest) }
                        }
                        (None, None) => {
                            dt { "Serving" } dd { "No Version yet" }
                        }
                    }
                    dt { "Shared with" }
                    dd data-vm-shared-count data-vm-everyone=(application.everyone)
                        data-vm-groups=(application.groups) data-vm-people=(application.people)
                    { (shared) }
                    @if let Some(disabled) = &application.disabled {
                        dt { "Disabled" }
                        dd data-vm-disabled-by=(disabled.by) {
                            "on " time datetime=(disabled.since.text()) { (when(disabled.since)) }
                            " by " code.id { (disabled.by) }
                        }
                    }
                    dt { "Made" }
                    dd {
                        "by " code.id { (application.created_by) } " on "
                        time datetime=(application.created_at.text()) { (when(application.created_at)) }
                    }
                }
                h3.over { "Declared access" }
                @match (application.serving_version, resources) {
                    (None, _) => { p.soft { "No Version serves, so it declares nothing." } }
                    (Some(_), Some(resources)) if !resources.is_empty() => {
                        ul.tags {
                            @for (resource, said) in resources {
                                // A Declaration stored before Storage existed has no
                                // kind: it is a database's (DeclaredAccess::stored).
                                @let kind = said.kind;
                                @let access = said.access.word();
                                li data-vm-declared-resource=(resource)
                                    data-vm-kind=(kind.word())
                                    data-vm-declared=(access)
                                {
                                    (kind_icon(Some(kind)).svg())
                                    code { (resource) }
                                    " "
                                    span.lv-pill { (access) }
                                }
                            }
                        }
                        @if more > 0 {
                            p.soft data-vm-declared-more=(more) { "and " (more) " more" }
                        }
                    }
                    (Some(_), _) => { p.soft { "It declares no Resource." } }
                }
                h3.over { "Contributors" }
                ul.rows {
                    @for entry in &application.contributors {
                        @let person = Person::of(
                            &entry.named,
                            entry.shown_name(),
                            entry.email.as_deref(),
                            records,
                        );
                        @let PersonKind { kind, id } = person.kind();
                        li data-vm-contributor=(kind) data-vm-id=(id.unwrap_or_default()) data-vm-unseen[person.is_unseen()] {
                            span.who-is { (person.row()) }
                        }
                    }
                }
            }
        }
    }
}

/// The Operation log's filters as the page holds them in its form: what
/// was typed (white space dropped), a time as a `datetime-local` field
/// holds it in UTC (empty when it cannot be read).
#[derive(Default)]
pub(crate) struct Typed {
    pub user: String,
    pub application: String,
    pub resource: String,
    pub host: String,
    pub outcome: String,
    pub since: String,
    pub until: String,
    /// A time typed that cannot be read: quoted in its error's words.
    pub since_typed: String,
    pub until_typed: String,
}

impl Typed {
    /// Whether a filter is given.
    fn any(&self) -> bool {
        [
            &self.user,
            &self.application,
            &self.resource,
            &self.host,
            &self.outcome,
            &self.since,
            &self.until,
        ]
        .iter()
        .any(|v| !v.is_empty())
            || !self.since_typed.is_empty()
            || !self.until_typed.is_empty()
    }
}

/// What a page of the Operation log shows besides its form.
pub(crate) enum LogShown<'a> {
    /// The entries (oldest first, as the API answers them) and `earlier`.
    Entries {
        asked: &'a LogQuery,
        entries: &'a [LoggedEntry],
        earlier: Option<i64>,
    },
    /// A filter refused: (field, words in plain text).
    Malformed { field: LogFilter, words: String },
    /// The reading passed its 10 seconds.
    TooLong,
    /// Two readings run already.
    Busy,
}

/// An address of the Operation log with these filters (the empty ones
/// left out), and `before`.
fn log_address(filters: &[(LogFilter, &str)], before: Option<i64>) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    for (name, value) in filters {
        if !value.is_empty() {
            query.append_pair(name.word(), value);
        }
    }
    if let Some(before) = before {
        query.append_pair(LogFilter::Before.word(), &before.to_string());
    }
    let query = query.finish();
    if query.is_empty() {
        DashboardPattern::OperationLog.word().to_owned()
    } else {
        format!("{}?{query}", DashboardPattern::OperationLog.word())
    }
}

/// The filters of a reading, as an address carries them.
fn asked_filters(asked: &LogQuery) -> Vec<(LogFilter, &str)> {
    [
        (LogFilter::User, asked.user.as_deref()),
        (LogFilter::Application, asked.application.as_deref()),
        (LogFilter::Resource, asked.resource.as_deref()),
        (LogFilter::Host, asked.host.as_deref()),
        (LogFilter::Outcome, asked.outcome.as_deref()),
        (LogFilter::Since, asked.since_asked.as_deref()),
        (LogFilter::Until, asked.until_asked.as_deref()),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.map(|v| (name, v)))
    .collect()
}

/// The filters typed, as an address carries them.
fn typed_filters(typed: &Typed) -> Vec<(LogFilter, &str)> {
    vec![
        (LogFilter::User, typed.user.as_str()),
        (LogFilter::Application, typed.application.as_str()),
        (LogFilter::Resource, typed.resource.as_str()),
        (LogFilter::Host, typed.host.as_str()),
        (LogFilter::Outcome, typed.outcome.as_str()),
        (LogFilter::Since, typed.since.as_str()),
        (LogFilter::Until, typed.until.as_str()),
    ]
}

/// `GET /admin/operation-log`.
pub(crate) fn operation_log(
    viewer: &Viewer<'_>,
    typed: &Typed,
    shown: &LogShown<'_>,
    kinds: &BTreeMap<ResourceName, ResourceKind>,
) -> Answer {
    let field_error = match shown {
        LogShown::Malformed { field, words } => Some((*field, words.as_str())),
        _ => None,
    };
    let status = match shown {
        LogShown::Entries { .. } => StatusCode::OK,
        LogShown::Malformed { .. } => StatusCode::BAD_REQUEST,
        LogShown::TooLong | LogShown::Busy => StatusCode::SERVICE_UNAVAILABLE,
    };
    let main = html! {
        (page_title("Operation log"))
        (filter_form(typed, field_error))
        section.log aria-label="Entries" {
            @match shown {
                LogShown::Entries { asked, entries, earlier } => {
                    (entries_html(asked, entries, *earlier, kinds))
                }
                LogShown::Malformed { field, words } => {
                    @if *field == LogFilter::Before {
                        p.notice.error data-vm-field-error="before" role="alert" {
                            (Mark::Error.svg())
                            span {
                                (words) " "
                                a data-vm-newest href=(log_address(&typed_filters(typed), None)) { "The newest entries" }
                            }
                        }
                    }
                }
                LogShown::TooLong => {
                    (unavailable_notice("The reading took too long (more than 10 seconds) and was ended: narrow it with a time range or another filter, and show the entries again."))
                }
                LogShown::Busy => { (busy_notice()) }
            }
        }
    };
    let mut answer = section_page(
        status,
        viewer,
        Section::OperationLog,
        "Operation log",
        &main,
    );
    if matches!(shown, LogShown::TooLong) {
        // Trying again at once would take as long: no `retry-after`.
        answer.headers_mut().remove(hyper::header::RETRY_AFTER);
    }
    answer
}

/// The filter form, each field holding what was typed; `error`, beside its
/// field.
fn filter_form(typed: &Typed, error: Option<(LogFilter, &str)>) -> Markup {
    let error_of = |field: LogFilter| -> Markup {
        match error {
            Some((f, words)) if f == field => html! {
                p.field-error id={(field.word()) "-error"} data-vm-field-error=(field.word()) {
                    (Icon::Warn.svg())
                    span { (words) }
                }
            },
            _ => html! {},
        }
    };
    let invalid = |field: LogFilter| -> bool { matches!(error, Some((f, _)) if f == field) };
    let described = |field: LogFilter| -> Option<String> {
        invalid(field).then(|| format!("{}-error", field.word()))
    };
    html! {
        form.card.filters data-vm-form="operation-log" method="get" action=(DashboardPattern::OperationLog.word()) {
            div.filter-grid {
                @for (field, label, value) in [
                    (LogFilter::User, "User id", &typed.user),
                    (LogFilter::Application, "Application", &typed.application),
                    (LogFilter::Resource, "Resource", &typed.resource),
                    (LogFilter::Host, "Host", &typed.host),
                ] {
                    div.field {
                        label for={"f-" (field.word())} { (label) }
                        div.control {
                            input id={"f-" (field.word())} type="text" name=(field.word()) value=(value) autocomplete="off" spellcheck="false"
                                aria-invalid=[invalid(field).then_some("true")]
                                aria-describedby=[described(field)];
                        }
                        (error_of(field))
                    }
                }
                div.field {
                    label for="f-outcome" { "Outcome" }
                    div.control {
                        select id="f-outcome" name="outcome"
                            aria-invalid=[invalid(LogFilter::Outcome).then_some("true")]
                            aria-describedby=[described(LogFilter::Outcome)]
                        {
                            option value="" selected[typed.outcome.is_empty()] { "Any" }
                            @for outcome in Outcome::ALL {
                                option value=(outcome.word()) selected[typed.outcome == outcome.word()] {
                                    (theme::label(outcome.word()))
                                }
                            }
                        }
                        (theme::chevron())
                    }
                    (error_of(LogFilter::Outcome))
                }
                @for (field, label, value) in [
                    (LogFilter::Since, "From (UTC)", &typed.since),
                    (LogFilter::Until, "Before (UTC)", &typed.until),
                ] {
                    div.field {
                        label for={"f-" (field.word())} { (label) }
                        div.control {
                            input id={"f-" (field.word())} type="datetime-local" step="1" name=(field.word()) value=(value)
                                aria-invalid=[invalid(field).then_some("true")]
                                aria-describedby=[described(field)];
                        }
                        (error_of(field))
                    }
                }
            }
            div.form-actions {
                button type="submit" class="primary" { "Show entries" }
                @if typed.any() {
                    a.btn.quiet data-vm-clear href=(DashboardPattern::OperationLog.word()) { "Clear the filters" }
                }
            }
        }
    }
}

/// The mark of an outcome: its drawing, its colour and its word.
fn outcome_mark(outcome: Outcome) -> Markup {
    let icon = match outcome {
        Outcome::Allowed => Icon::Check,
        Outcome::Refused => Icon::Cross,
        Outcome::Failed => Icon::Warn,
        Outcome::Unfinished => Icon::Pending,
    };
    theme::named(
        icon,
        &theme::label(outcome.word()),
        &format!("mark {}", outcome.word()),
    )
}

/// The entries, newest first, with the links to older and newest ones.
fn entries_html(
    asked: &LogQuery,
    entries: &[LoggedEntry],
    earlier: Option<i64>,
    kinds: &BTreeMap<ResourceName, ResourceKind>,
) -> Markup {
    let filters = asked_filters(asked);
    html! {
        @if entries.is_empty() {
            div.empty data-vm-empty {
                p.first {
                    @if filters.is_empty() && asked.before.is_none() {
                        "The Operation log has no entry yet. Each operation of an Application on a Resource or on its own database writes one."
                    } @else if filters.is_empty() {
                        "No entry is older than these."
                    } @else {
                        "No entry matches "
                        @for (at, (name, value)) in filters.iter().enumerate() {
                            @if at > 0 { ", " }
                            (match *name {
                                LogFilter::User => "User id",
                                LogFilter::Application => "Application",
                                LogFilter::Resource => "Resource",
                                LogFilter::Host => "Host",
                                LogFilter::Outcome => "Outcome",
                                LogFilter::Since => "From",
                                LogFilter::Until | LogFilter::Before | LogFilter::Limit => "Before",
                            })
                            " " code { (value) }
                        }
                        "."
                    }
                }
            }
        } @else {
            p.over { "Newest first, times in UTC" }
            ol.entries {
                @for entry in entries.iter().rev() {
                    (entry_html(&filters, entry, kinds))
                }
            }
        }
        @if asked.before.is_some() || earlier.is_some() {
            nav.pages aria-label="Pages" {
                @if asked.before.is_some() {
                    a.btn data-vm-newest href=(log_address(&filters, None)) {
                        (Icon::Back.svg())
                        "The newest entries"
                    }
                }
                @if let Some(earlier) = earlier {
                    a.btn.next data-vm-older href=(log_address(&filters, Some(earlier))) {
                        "Older entries"
                        (Icon::Forward.svg())
                    }
                }
            }
        }
    }
}

/// The address narrowing to `kind` = `value`: the other filters kept,
/// `before` dropped.
fn filter_url(filters: &[(LogFilter, &str)], kind: LogFilter, value: &str) -> String {
    let mut narrowed: Vec<(LogFilter, &str)> = filters
        .iter()
        .filter(|(name, _)| *name != kind)
        .copied()
        .collect();
    narrowed.push((kind, value));
    log_address(&narrowed, None)
}

/// A link narrowing to `kind` = `value`: the other filters kept,
/// `before` dropped.
fn filter_link(filters: &[(LogFilter, &str)], kind: LogFilter, value: &str) -> Markup {
    html! {
        a data-vm-filter=(kind.word()) href=(filter_url(filters, kind, value)) { (value) }
    }
}

/// One entry: what is seen first, and the rest one step away.
fn entry_html(
    filters: &[(LogFilter, &str)],
    entry: &LoggedEntry,
    kinds: &BTreeMap<ResourceName, ResourceKind>,
) -> Markup {
    let id = entry.id;
    let outcome = entry.outcome;
    let time = entry.time.text();
    // To the second: `YYYY-MM-DD HH:MM:SS`.
    let shown_time = when_second(entry.time);
    let dash = "\u{2014}";
    html! {
        li.entry data-vm-entry=(id) data-vm-outcome=(outcome.word()) data-vm-time=(time)
            data-vm-through=[entry.through.as_ref().map(|through| through.kind().word())]
        {
            div.entry-line {
                (outcome_mark(outcome))
                time datetime=(time) { (shown_time) }
                @match entry.user.as_deref() {
                    Some(user) => {
                        span { (theme::icon(Icon::Person, "User")) (filter_link(filters, LogFilter::User, user)) }
                    }
                    None => {
                        span { (theme::icon(Icon::Person, "No User")) span.soft { (dash) } }
                    }
                }
                @match entry.application.as_deref() {
                    Some(application) => {
                        span {
                            (theme::icon(Icon::Window, "Application"))
                            (filter_link(filters, LogFilter::Application, application))
                            @if let Some(version) = entry.version {
                                " " span.soft { "v" (version) }
                            }
                        }
                    }
                    None => {
                        span { (theme::icon(Icon::Window, "No Application")) span.soft { (dash) } }
                    }
                }
                @match (entry.host.as_deref(), entry.resource.as_deref()) {
                    // A fetch's entry shows where it went, where another shows
                    // its Resource.
                    (Some(host), _) => {
                        span {
                            (theme::icon(Icon::Outbound, "Host"))
                            a data-vm-filter=(LogFilter::Host.word()) href=(filter_url(filters, LogFilter::Host, host)) { "\u{2192} " (host) }
                        }
                    }
                    (None, Some(resource)) => {
                        // Its registered kind; a Storage operation tells its own
                        // when the Resource is no longer registered.
                        @let kind = kinds.get(resource).copied().or_else(|| {
                            // A word this program does not know (a newer
                            // program's) names no kind.
                            crate::oplog::Operation::of(&entry.operation)
                                .filter(|operation| operation.is_storage())
                                .map(|_| ResourceKind::Storage)
                        });
                        span {
                            (theme::icon(kind_icon(kind), "Resource"))
                            (filter_link(filters, LogFilter::Resource, resource))
                        }
                    }
                    (None, None) => {
                        span { (Icon::Database.svg()) "own database" }
                    }
                }
                span { code { (entry.operation) } }
                @match (outcome, entry.reason.as_deref(), entry.error.as_deref()) {
                    (Outcome::Refused, Some(reason), _) => {
                        span.reason { code data-vm-reason { (reason) } }
                    }
                    (Outcome::Failed, _, Some(error)) => {
                        span.reason.failed { code data-vm-error-code { (error) } }
                    }
                    _ => {}
                }
            }
            details {
                summary { "Details" span.vh { " of entry " (id) } }
                @if let Some(statement) = entry.statement.as_deref() {
                    pre.statement { (statement) }
                }
                dl.facts {
                    dt { "Rows" }
                    dd { (entry.rows.map_or_else(|| dash.to_owned(), |n| n.to_string())) }
                    dt { "Duration" }
                    dd { (entry.duration_ms.map_or_else(|| dash.to_owned(), |n| format!("{n} ms"))) }
                    @for (label, value) in [
                        ("Request", entry.request.as_deref()),
                        ("Transaction", entry.transaction.as_deref()),
                        ("As", Some(entry.actor.word())),
                    ] {
                        dt { (label) }
                        dd {
                            @match value {
                                Some(value) => { code { (value) } }
                                None => { (dash) }
                            }
                        }
                    }
                    @if let Some(through) = &entry.through {
                        dt { "Through" }
                        dd data-vm-through-holder {
                            @match through.kind() {
                                EntryKind::Group => {
                                    "the Group "
                                    // The name with the id under it, or
                                    // the id alone, in the element that
                                    // carries the id (as every other place).
                                    span.lines data-vm-group-id=(through.named.name()) {
                                        @if let Some(Some(name)) = &through.display_name {
                                            span.name { (name) }
                                            " "
                                            span.more { code.id { (through.named.name()) } }
                                        } @else {
                                            code { (through.named.name()) }
                                        }
                                    }
                                }
                                EntryKind::User => { "their own Grant" }
                                _ => { "everyone's Grant" }
                            }
                        }
                    }
                    dt { "Entry" }
                    dd { code { (id) } }
                }
            }
        }
    }
}

/// What the installation's page shows.
pub(crate) struct InstallationShown<'a> {
    pub(crate) domain: &'a str,
    pub(crate) sign_in: SignInWay,
    pub(crate) address: Option<&'a str>,
    /// With OIDC: the connection, and how people's Groups were read.
    pub(crate) connection: Option<&'a ConnectionShown>,
    pub(crate) administrators: &'a [Entry],
    pub(crate) records: Records,
    pub(crate) notice: Option<AdministratorsNotice>,
    pub(crate) form: &'a AdministratorForm,
    /// The limits of a request, as `GET /v1/limits` answers them.
    pub(crate) limits: &'a [crate::limits::LimitView],
    /// The installation's retention period for future deletions.
    pub(crate) retention: &'a crate::retention::View,
}

/// The OIDC connection as the installation's page shows it: the connection,
/// and how people's Groups were read.
pub(crate) struct ConnectionShown {
    pub(crate) stored: Stored,
    pub(crate) counts: GroupsCounts,
    pub(crate) notes: DirectoryNotes,
}

/// `GET /admin/installation`: what `GET /v1/installation` answers, the
/// administrators' list as `GET /v1/administrators` answers it and the form
/// that adds to it, and with OIDC the connection as `GET /v1/oidc` answers
/// it (never its secret).
pub(crate) fn installation(
    viewer: &Viewer<'_>,
    status: StatusCode,
    shown: &InstallationShown<'_>,
) -> Answer {
    let connection = shown.connection.map(|shown| &shown.stored);
    let main = html! {
        (page_title("Installation"))
        @if let Some(notice) = shown.notice {
            (administrators_notice(notice))
        }
        dl.facts.big {
            dt { "Domain" }
            dd data-vm-domain { code { (shown.domain) } }
            dt { "Sign-in" }
            dd data-vm-sign-in=(shown.sign_in.word()) {
                @match shown.sign_in {
                    SignInWay::Oidc => { "OIDC, at " code { (shown.address.unwrap_or_default()) } }
                    SignInWay::StandIn => { "The stand-in, for tests and the local run: OIDC is not connected." }
                    SignInWay::Nobody => { "Nobody can sign in: OIDC is not connected." }
                }
            }
            @if let Some(connection) = connection {
                dt { "Issuer" }
                dd data-vm-issuer { code { (connection.issuer) } }
            }
            @if let Some(shown) = shown.connection {
                dt { "Groups from" }
                (directory_facts(shown))
            }
        }

        // The administrators' list, then the form that adds to it.
        section.section {
            h2 id="administrators-heading" { "Platform administrators" }
            @if shown.administrators.is_empty() {
                p data-vm-empty { "The list is empty: nobody is a Platform administrator by it yet." }
            }
            ul.rows data-vm-administrators aria-labelledby="administrators-heading" {
                @for entry in shown.administrators {
                    (administrator_row(entry, shown.records))
                }
            }
        }
        div.section { (administrator_form(shown.form)) }

        (limits_section(shown.limits))

        (retention_section(shown.retention))

        @if let Some(shown) = shown.connection {
            (groups_read(shown.counts, shown.notes.refused.as_ref()))
        }
        @if let Some(connection) = connection {
            details.more {
                summary { "The connection's details" }
                dl.facts {
                    dt { "Client id" }
                    dd { code { (connection.client_id) } }
                    dt { "Groups claim" }
                    dd { code { (connection.groups_claim) } }
                    dt { "Scopes" }
                    dd {
                        @for (at, scope) in connection.scopes.iter().enumerate() {
                            @if at > 0 { " " }
                            code { (scope) }
                        }
                    }
                    dt { "Connected" }
                    dd {
                        "on " time datetime=(connection.connected_at.text()) { (when(connection.connected_at)) } " by "
                        @if connection.connected_by == AddedBy::SetupCredential.word() {
                            "the setup credential"
                        } @else {
                            code.id { (connection.connected_by) }
                        }
                    }
                }
            }
        }
        p.lockline {
            (Icon::Terminal.svg())
            span { "The connection is changed with the command-line tool: " code.cmd { "vibe admin connect-oidc" } "." }
        }
    };
    section_page(status, viewer, Section::Installation, "Installation", &main)
}

/// The limits of a request, in the table's order: each one's value with its
/// unit, its default, and for one that is set who set it and when. Read-only:
/// a limit is changed with the tool.
fn limits_section(limits: &[crate::limits::LimitView]) -> Markup {
    html! {
        section.section {
            h2 id="limits-heading" { "Limits of a request" }
            ul.rows data-vm-limits aria-labelledby="limits-heading" {
                @for limit in limits {
                    li data-vm-limit=(limit.name.word())
                        data-vm-value=(limit.value)
                        data-vm-default=(limit.default) {
                        code { (limit.name.word()) } ": "
                        strong { (limit.value) " " (limit.unit.word()) }
                        @match (&limit.set_by, limit.set_at) {
                            (Some(by), Some(at)) => {
                                " (default " (limit.default) "), set by " code.id { (by) }
                                " on " time datetime=(at.text()) { (when(at)) }
                            }
                            _ => { " (the default)" }
                        }
                    }
                }
            }
            p.lockline {
                (Icon::Terminal.svg())
                span { "A limit is changed with the command-line tool: " code.cmd { "vibe admin limits set" } "." }
            }
        }
    }
}

/// The installation's retention period for future deletions: the number of
/// days, the default and, when set, who set it and when. Read-only: the
/// period is changed with the tool.
fn retention_section(retention: &crate::retention::View) -> Markup {
    html! {
        section.section {
            h2 id="retention-heading" { "Application retention" }
            p data-vm-retention data-vm-days=(retention.days)
                data-vm-default=(retention.default) {
                "A deleted Application can be restored for " strong { (retention.days) " days" }
                @match (&retention.set_by, retention.set_at) {
                    (Some(by), Some(at)) => {
                        ": set by " code.id { (by) }
                        " on " time datetime=(at.text()) { (at.day()) } "."
                    }
                    (None, Some(at)) => {
                        ": set by " code.id { "unknown" }
                        " on " time datetime=(at.text()) { (at.day()) } "."
                    }
                    (_, None) => { ", the default." }
                }
                " A Platform administrator can set another period for future deletions with "
                code.cmd { "vibe admin retention set" } "."
            }
        }
    }
}

/// Whom an entry of the administrators' list names, for a heading and a
/// screen reader: the id, the Group, the address.
fn administrator_who(named: &Named) -> &str {
    named.stored_name()
}

/// Who added an entry, in words: a user id, or what each word means.
pub(super) fn added_by_words(added_by: &str) -> Markup {
    match AddedBy::of(added_by) {
        Some(AddedBy::SetupCredential) => html! { "the setup credential" },
        Some(AddedBy::Host) => html! { "a command on the host" },
        Some(AddedBy::Upgrade) => html! { "the upgrade" },
        None => html! { code.id { (added_by) } },
    }
}

/// One entry of the administrators' list: whom it names, who added it and
/// when, and the link to the page that asks before it is removed.
fn administrator_row(entry: &Entry, records: Records) -> Markup {
    let person = Person::of(
        &entry.named,
        entry.shown_name(),
        entry.email.as_deref(),
        records,
    );
    let kind = entry.named.stored_kind().word();
    let who = administrator_who(&entry.named);
    html! {
        li data-vm-administrator=(kind) data-vm-id=(who)
            data-vm-added-by=(entry.added_by) data-vm-added-at=(entry.added_at.text())
        {
            span.who-is { (person.row()) }
            span.grant-who {
                "added by " (added_by_words(&entry.added_by)) " on "
                time datetime=(entry.added_at.text()) { (when(entry.added_at)) }
            }
            a.btn.quiet.danger data-vm-remove
                href={(DashboardPattern::RemoveAdministrator.word()) "?" (kind) "=" (theme::query_value(who))}
                aria-label={"Remove " (who)}
            {
                (Icon::Cross.svg())
                span { "Remove" }
            }
        }
    }
}

/// The form that adds an entry to the administrators' list.
fn administrator_form(form: &AdministratorForm) -> Markup {
    let described = |help: &'static str, error: &'static str, words: Option<&str>| -> String {
        if words.is_some() {
            format!("{help} {error}")
        } else {
            help.to_owned()
        }
    };
    let choices = [
        (EntryKind::Email, "Email address"),
        (EntryKind::User, "User id"),
        (EntryKind::Group, "A Group from the directory"),
        (EntryKind::PlatformGroup, "A Group of the platform"),
    ];
    html! {
        form.card data-vm-form="administrator" aria-label="Add a Platform administrator" method="post" action=(DashboardPattern::AdminAdministrators.word()) {
            div.field {
                label for="kind" { "Add" }
                div.control {
                    select id="kind" name="kind"
                        aria-describedby=(described("who-help", "kind-error", form.kind_error))
                        aria-invalid=[form.kind_error.is_some().then_some("true")]
                    {
                        @for (kind, words) in choices {
                            option value=(kind.word()) selected[form.kind.as_deref() == Some(kind.word())] { (words) }
                        }
                    }
                    (theme::chevron())
                }
                @if let Some(words) = form.kind_error { (field_error("kind", words)) }
            }
            div.field {
                label for="who" { "Who" }
                div.control {
                    input id="who" type="text" name="who" value=(form.who) autocomplete="off" spellcheck="false"
                        aria-describedby=(described("who-help", "who-error", form.who_error))
                        aria-invalid=[form.who_error.is_some().then_some("true")];
                }
                @if let Some(words) = form.who_error { (field_error("who", words)) }
            }
            p.help id="who-help" { "An address of someone who has not signed in here yet is kept until they do, and is theirs from that sign-in on." }
            div.form-actions { button type="submit" class="primary" { "Add administrator" } }
        }
    }
}

/// Where people's Groups come from: the token's claim alone, or the
/// directory that is asked (its kind, and `ask` or the key's address and
/// id, never the key); and, beside it, that entries name directory Groups.
fn directory_facts(shown: &ConnectionShown) -> Markup {
    let view = shown.stored.directory.as_ref().map(StoredDirectory::view);
    let kind = shown.stored.directory.as_ref().map(|d| d.kind.word());
    html! {
        dd data-vm-directory=[kind] {
            @match &view {
                None => { "The token's claim " code { (shown.stored.groups_claim) } }
                Some(DirectoryView::Entra { ask }) => {
                    "Microsoft Entra ID, asked "
                    @match ask {
                        DirectoryAsk::WhenElsewhere => { "when the token says the Groups are elsewhere " }
                        DirectoryAsk::Always => { "at every sign-in and renewal " }
                    }
                    "(" code { (ask.word()) } ")"
                }
                Some(DirectoryView::Google { client_email, key_id, subject }) => {
                    "Google Workspace, with the key " code.id { (key_id.as_str()) } " of " code.id { (client_email) }
                    @if let Some(subject) = subject {
                        ", acting as " code.id { (subject) }
                    }
                }
            }
            @if shown.notes.entries == DirectoryEntries::Some {
                p.help data-vm-directory-entries {
                    "Grants and lists name Groups by what the directory gives (the claim's text, or the directory's id). Changing where Groups come from leaves them as they are: an entry that names a Group the new way does not give reaches nobody until it is changed."
                }
            }
        }
    }
}

/// How people's Groups were read at their last sign-in or renewal, counted,
/// what that means when some were not read, and what the directory answered
/// last to somebody it refused.
fn groups_read(counts: GroupsCounts, refused: Option<&LastRefusal>) -> Markup {
    let missed = counts.elsewhere.saturating_add(counts.unreadable);
    html! {
        section.section {
            h2 id="groups-read-heading" { "Groups at sign-in" }
            dl.facts data-vm-groups-read
                data-vm-count-read=(counts.read)
                data-vm-count-elsewhere=(counts.elsewhere)
                data-vm-count-unreadable=(counts.unreadable)
                data-vm-count-absent=(counts.absent)
                data-vm-count-asked=(counts.asked)
                data-vm-count-refused=(counts.refused)
            {
                dt { "Read" } dd { (counts.read) }
                dt { "Asked of the directory" } dd { (counts.asked) }
                dt { "Refused by the directory" } dd { (counts.refused) }
                dt { "Elsewhere" } dd { (counts.elsewhere) }
                dt { "Unreadable" } dd { (counts.unreadable) }
                dt { "Absent" } dd { (counts.absent) }
            }
            @if let Some(refused) = refused {
                p class={"notice " (Mark::Warn.word())} data-vm-directory-refused=(refused.status) {
                    (Mark::Warn.svg())
                    span {
                        "The directory refused to tell the platform people's Groups: it answered " (refused.status)
                        @if !refused.code.is_empty() { ", " code { (refused.code) } }
                        ". Check the connection's directory settings and the consent the company's directory gave the platform."
                    }
                }
            }
            @if missed > 0 {
                p.help { "The company's sign-in has Groups for " (missed) " of these people that were not read: a Grant or a sharing given to a Group does not reach them." }
            } @else if counts.read == 0 && counts.absent > 0 {
                p.help { "No sign-in has carried Groups: this identity provider may not send them. People can be named one by one." }
            }
        }
    }
}

/// The notice of `?changed=` on the installation's page.
fn administrators_notice(notice: AdministratorsNotice) -> Markup {
    let words = match notice {
        AdministratorsNotice::Added => "Added to the Platform administrators.",
        AdministratorsNotice::Removed => "Removed from the Platform administrators.",
        AdministratorsNotice::Nothing => "Nothing changed: the list was already so.",
    };
    theme::notice(
        Mark::Info,
        NoticeAttrs {
            role: Some(Role::Status),
            notice: Some(notice.word()),
            ..NoticeAttrs::default()
        },
        words,
    )
}

/// `GET /admin/administrators/remove`: the page that asks before `named` is
/// removed from the administrators' list; of an entry not on it, that, with
/// no form.
pub(crate) fn confirm_remove_administrator(
    viewer: &Viewer<'_>,
    named: &Named,
    kept: Option<&Entry>,
) -> Answer {
    let who = administrator_who(named);
    let kind = named.stored_kind().word();
    let title = format!("Remove {who} from the administrators?");
    let installation = DashboardPattern::Installation.word();
    let main = match kept {
        Some(_) => html! {
            div.confirm {
                (theme::state_title(Mark::Warn, Icon::Stop, &title))
                p.lead {
                    code { (who) } " stops being a Platform administrator at once, unless a Group on the list still makes them one."
                }
                div.actions {
                    form data-vm-form="remove-administrator" method="post" action=(DashboardPattern::RemoveAdministrator.word()) {
                        input type="hidden" name="kind" value=(kind);
                        input type="hidden" name="who" value=(who);
                        button type="submit" class="danger-fill" {
                            (Icon::Stop.svg())
                            "Remove"
                        }
                    }
                    a.btn.quiet data-vm-back href=(installation) { "Keep it" }
                }
            }
        },
        None => html! {
            div.confirm {
                (theme::state_title(Mark::Info, Icon::Unknown, &title))
                p.lead { code { (who) } " is not on the list of administrators, so there is nothing to remove." }
                div.actions {
                    a.btn.quiet data-vm-back href=(installation) { "Back to the installation" }
                }
            }
        },
    };
    pages::page(StatusCode::OK, viewer, &title, Layout::Card, &main)
}

/// A change of the administrators' list that did not go through: the
/// status, the refusal's `reason` and its words, the way back.
pub(crate) fn administrators_not_changed(
    viewer: &Viewer<'_>,
    status: StatusCode,
    reason: &str,
    words: &str,
) -> Answer {
    let main = html! {
        (theme::state_title(Mark::Error, Icon::Cross, "Not changed"))
        p data-vm-error=(reason) role="alert" { (words) }
        div.actions {
            a.btn.primary data-vm-back href=(DashboardPattern::Installation.word()) {
                (Icon::Back.svg())
                "Back to the installation"
            }
        }
    };
    pages::page(status, viewer, "Not changed", Layout::Card, &main)
}

/// `GET /admin/outbound`: the outbound list, read only (blackbox/
/// CONTRACT.md, "Outbound calls: The Dashboard").
pub(crate) fn outbound(viewer: &Viewer<'_>, entries: &[crate::outbound::Kept]) -> Answer {
    let main = html! {
        (page_title("Outbound"))
        @if entries.is_empty() {
            div.empty {
                p.first { "Nothing can be called yet: no host is listed, so nothing leaves an Application." }
                p { "A Platform administrator allows a host with " code.cmd { "vibe admin outbound add <host>" } "." }
            }
        } @else {
            p.lead { "Applications may call these hosts, over https, on the port each one names (443 unless written). Read only: a Platform administrator changes the list from the command-line tool, with " code { "vibe admin outbound add" } " and " code { "vibe admin outbound remove" } "." }
            ul.rows aria-label="Hosts" {
                @for kept in entries {
                    li data-vm-outbound-host=(kept.host()) {
                        span.who-is {
                            span.lines {
                                code.name { (kept.host()) }
                                span.more {
                                    "added by " code.id { (kept.added_by()) } " on "
                                    time datetime=(kept.added_at().text()) { (when(kept.added_at())) }
                                }
                            }
                        }
                    }
                }
            }
        }
    };
    section_page(StatusCode::OK, viewer, Section::Outbound, "Outbound", &main)
}

/// `GET /admin/resources`: one page of every Resource as `GET
/// /v1/admin/resources` answers it, each with the first 200 of its Grants.
pub(crate) fn resources(
    viewer: &Viewer<'_>,
    read: &crate::api::AdminResourcesView,
    after: Option<&str>,
) -> Answer {
    let main = html! {
        (page_title("Resources and Grants"))
        @if read.resources.is_empty() {
            @if after.is_some() {
                div.empty { p.first { "There is no Resource after this place in the list." } }
            } @else {
                div.empty {
                    p.first { "No Resource is registered yet." }
                    p { "A Platform administrator registers one with " code { "vibe admin resource register" } "." }
                }
            }
        } @else {
            p.lead { "A Group's access is given, changed and revoked on a Resource's page; a Resource is registered with " code { "vibe admin resource register" } "." }
            ul.apps {
                @for view in &read.resources {
                    (resource_card(view))
                }
            }
        }
        (pager(RESOURCES_PATH, after, read.next.as_deref()))
    };
    section_page(
        StatusCode::OK,
        viewer,
        Section::Resources,
        "Resources and Grants",
        &main,
    )
}

/// `400`: an `after` the API would refuse.
pub(crate) fn resources_not_a_place(viewer: &Viewer<'_>) -> Answer {
    not_a_place_in(
        viewer,
        Section::Resources,
        "Resources and Grants",
        RESOURCES_PATH,
        "Resource",
    )
}

/// `404`: no Resource of that name (also a name none could have).
pub(crate) fn no_resource(viewer: &Viewer<'_>, name: &str) -> Answer {
    section_page(
        StatusCode::NOT_FOUND,
        viewer,
        Section::Resources,
        "No such Resource",
        &html! {
            (page_title("No such Resource"))
            p data-vm-error="not-found" role="alert" { "There is no Resource named " code { (name) } "." }
            div.actions {
                a.btn.primary data-vm-back href=(RESOURCES_PATH) {
                    (Icon::Back.svg())
                    "Every Resource"
                }
            }
        },
    )
}

/// One Resource of the list: its name (the link to its page), its kind, its
/// description, whether it is usable and its first 200 Grants.
fn resource_card(view: &AdminResourceView) -> Markup {
    let name = view.name.as_str();
    let kind = view.kind;
    html! {
        li {
            article.card.res-card data-vm-resource=(name) data-vm-kind=(kind.word()) data-vm-unusable=[view.problem.as_deref()] {
                h2 {
                    (kind_icon(Some(kind)).svg())
                    a.name data-vm-details href=(DashboardPath::AdminResource(name)) { code { (name) } }
                    @if view.problem.is_some() {
                        span.pill.err {
                            (Icon::Cross.svg())
                            "Not usable"
                        }
                    }
                }
                @if !view.description.is_empty() {
                    p.desc { (view.description) }
                }
                @if view.grants.is_empty() {
                    p.soft { "No Group, person or address holds a Grant on it, nor everyone, so nobody's request reaches it." }
                } @else {
                    ul.grants aria-label="Grants" {
                        @for grant in &view.grants {
                            @let kind = grant.holder.kind();
                            @let who = grant.holder.who();
                            li data-vm-holder=(kind.word()) data-vm-grant=(who) data-vm-access=(grant.access.word())
                                data-vm-granted-by=[grant.granted_by.as_deref()]
                                data-vm-granted-at=[grant.granted_at.map(|at| at.text())]
                            {
                                (holder_mark(kind))
                                span.g {
                                    @match kind {
                                        EntryKind::Everyone => "Everyone who can sign in",
                                        _ => (who),
                                    }
                                }
                                @if kind == EntryKind::Group { (no_effect(&who)) }
                                @if kind == EntryKind::Email {
                                    @if crate::who::Address::check(&who).is_ok() {
                                        span.unseen data-vm-pending { (Icon::Pending.svg()) "pending" }
                                    } @else {
                                        " " span.unseen data-vm-no-effect { (Icon::Warn.svg()) "has no effect: not an email address" }
                                    }
                                }
                                " "
                                span.lv-pill { (grant.access.word()) }
                                @if kind == EntryKind::Everyone && grant.access == AccessLevel::Write {
                                    (everyone_writes())
                                }
                            }
                        }
                    }
                    @if view.grants_more > 0 {
                        p.soft data-vm-grants-more=(view.grants_more) { "And " (view.grants_more) " more: the Resource's page has them all." }
                    }
                }
                details.more {
                    summary { "Details" span.vh { " of " (name) } }
                    dl.facts {
                        dt { "Owner" }
                        dd data-vm-owner { (view.owner) }
                        dt { "Ask" }
                        dd data-vm-contact { (view.contact) }
                        dt { "Kind" }
                        dd { (kind_words(Some(kind))) }
                        dt { "Registered" }
                        dd {
                            "by " code.id { (view.created_by) } " on "
                            time datetime=(view.created_at.text()) { (when(view.created_at)) }
                        }
                    }
                    a data-vm-operation-log href={(DashboardPattern::OperationLog.word()) "?resource=" (theme::query_value(name))} {
                        (Icon::Log.svg())
                        "Its Operation log"
                    }
                }
            }
        }
    }
}

/// The fields of the form that sets a Grant, as the page shows them again
/// after a field was not taken: what was typed, and the errors beside the
/// fields.
#[derive(Default)]
pub(crate) struct GrantForm {
    /// The kind chosen, when it is one of the four.
    pub(crate) kind: Option<EntryKind>,
    pub(crate) who: String,
    pub(crate) access: Option<String>,
    pub(crate) kind_error: Option<String>,
    pub(crate) who_error: Option<String>,
    pub(crate) access_error: Option<String>,
    /// Whether the error on `who` links to where Groups of the platform
    /// are made.
    pub(crate) who_points: WhoPoints,
}

/// Where the error on a form's `who` points a Platform administrator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WhoPoints {
    /// Nowhere: the words say it all.
    #[default]
    Nowhere,
    /// To `/admin/groups`: no Group of the platform has the name typed.
    ToGroups,
}

/// The words of `unknown-group` on a form's `who`.
pub(crate) const UNKNOWN_GROUP_WORDS: &str =
    "No Group of the platform has that name: check it, or make the Group first.";

/// An error on `who`, with the link to the Groups of the platform when it
/// points there.
fn who_error(words: &str, points: WhoPoints) -> Markup {
    html! {
        p.field-error id="who-error" data-vm-field-error="who" {
            (Icon::Cross.svg())
            span {
                (words)
                @if points == WhoPoints::ToGroups {
                    " " a href=(DashboardPattern::AdminGroups.word()) { "The Groups of the platform" }
                }
            }
        }
    }
}

/// The mark of the kind of a Grant's holder, named for a screen reader.
fn holder_mark(kind: EntryKind) -> Markup {
    match kind {
        EntryKind::Group => theme::icon(Icon::Group, "The Group"),
        EntryKind::PlatformGroup => theme::icon(Icon::Group, "A Group of the platform:"),
        EntryKind::User => theme::icon(Icon::Person, "A person:"),
        EntryKind::Email => theme::icon(Icon::Person, "A person by email address:"),
        EntryKind::Everyone => theme::icon(Icon::Everyone, "Everyone:"),
    }
}

/// The mark of a danger beside everyone's `write`: every person who can
/// sign in can change what is in the Resource.
fn everyone_writes() -> Markup {
    html! {
        span.mark--danger data-vm-danger {
            (Icon::Warn.svg())
            "Every person who can sign in can change what is in this Resource."
        }
    }
}

/// `GET /admin/resources/<name>`: the Resource, every Grant of it and the
/// form that sets one.
pub(crate) fn resource_page(
    viewer: &Viewer<'_>,
    read: &crate::api::AdminResourcePage,
    status: StatusCode,
    notice: Option<&Noticed>,
    form: &GrantForm,
) -> Answer {
    let name = read.name.as_str();
    let kind = read.kind;
    let main = html! {
        (page_title(name))
        @if let Some(noticed) = notice {
            (notice_html(noticed.changed, &noticed.holder))
        }
        article.card.res-card data-vm-resource=(name) data-vm-kind=(kind.word()) {
            p.over { (kind_words(Some(kind))) }
            @if !read.description.is_empty() {
                p.desc { (read.description) }
            }
            @if let Some(problem) = read.problem {
                (theme::notice(
                    Mark::Error,
                    NoticeAttrs {
                        unusable: Some(problem),
                        ..NoticeAttrs::default()
                    },
                    unusable_words(problem, name),
                ))
            }
        }

        // Its Grants.
        section.section {
            h2 id="grants-heading" { "Grants" }
            @if read.grants.is_empty() {
                p data-vm-empty { "No Group, person or address holds a Grant on this Resource, nor everyone, so nobody's request reaches it." }
            } @else {
                ul.rows.grants-list aria-labelledby="grants-heading" {
                    @for grant in &read.grants {
                        (grant_row(name, grant, &read.people, viewer.records_people()))
                    }
                }
            }
            @if read.grants_more > 0 {
                p.soft data-vm-grants-more=(read.grants_more) {
                    "And " (read.grants_more) " more: " code { "vibe admin revoke" } " takes one by its holder."
                }
            }
        }

        // The form that sets one: no heading (the form is named for a screen
        // reader), the same gap between groups as above.
        div.section { (grant_form(name, kind, form)) }

        // One step away.
        (resource_details(read))
        div.actions {
            a.btn.quiet.back data-vm-back href=(RESOURCES_PATH) {
                (Icon::Back.svg())
                "Back to the Resources"
            }
        }
    };
    section_page(status, viewer, Section::Resources, name, &main)
}

/// One Grant of a Resource's page: its holder (a Group, a person by name,
/// address and id, a pending address, or everyone), its level, who set it
/// and when (or "not recorded"), and the link that confirms its revoke.
fn grant_row(
    resource_name: &str,
    grant: &crate::resources::GrantEntry,
    people: &crate::who::People,
    records: Records,
) -> Markup {
    let access = grant.level.word();
    let recorded = match (grant.granted_by.as_deref(), grant.granted_at) {
        (Some(by), Some(at)) => Some((by, at)),
        _ => None,
    };
    let kind = grant.holder.stored_kind();
    let who = holder_name(&grant.holder);
    let shown = people.shown(&grant.holder);
    let person = Person::of(
        &grant.holder,
        shown.name.or(shown.group_name),
        shown.email,
        records,
    );
    html! {
        li.grant-row data-vm-holder=(kind.word()) data-vm-grant=(who) data-vm-access=(access)
            data-vm-granted-by=[recorded.map(|(by, _)| by)]
            data-vm-granted-at=[recorded.map(|(_, at)| at.text())]
        {
            span.grant-name.who-is {
                @match kind {
                    EntryKind::Email if crate::who::Address::check(who).is_ok() => {
                        (holder_mark(kind))
                        span.lines {
                            span.name { (who) }
                            span.unseen data-vm-pending {
                                (Icon::Pending.svg())
                                "Nobody holds this until the person signs in with this address."
                            }
                        }
                    }
                    // Stored by hand, no address: it names nobody.
                    EntryKind::Email => { (person.row()) }
                    EntryKind::Everyone => {
                        (holder_mark(kind))
                        span.lines {
                            span.name { "Everyone who can sign in" }
                            @if grant.level == AccessLevel::Write { (everyone_writes()) }
                        }
                    }
                    // A Group that breaks the rule is said so by the row
                    // itself (`Named::OddGroup`), once.
                    EntryKind::Group | EntryKind::PlatformGroup | EntryKind::User => {
                        (person.row())
                    }
                }
            }
            span.lv-pill { (access) }
            span.grant-who {
                @if let Some((by, at)) = recorded {
                    "set by " code.id { (by) } " on " time datetime=(at.text()) { (when(at)) }
                } @else {
                    "not recorded"
                }
            }
            a.btn.quiet.danger data-vm-revoke
                href={(DashboardPath::Revoke(resource_name)) "?" (super::admin::holder_query(&grant.holder))}
                aria-label={"Revoke " (revoked_words(&grant.holder))}
            {
                (Icon::Cross.svg())
                span { "Revoke" }
            }
        }
    }
}

/// What `data-vm-grant` holds of a holder: the Group, the user id, the
/// address, or `everyone`.
fn holder_name(holder: &Named) -> &str {
    match holder {
        Named::Everyone => EntryKind::Everyone.word(),
        other => other.stored_name(),
    }
}

/// A holder in a few words, for a sentence and a screen reader.
fn holder_words(holder: &Named) -> String {
    match holder.stored_kind() {
        EntryKind::Group => format!("the Group {}", holder.stored_name()),
        EntryKind::PlatformGroup => {
            format!("the Group of the platform {}", holder.stored_name())
        }
        EntryKind::User => format!("the person {}", holder.stored_name()),
        EntryKind::Email => format!("the address {}", holder.stored_name()),
        EntryKind::Everyone => "everyone who can sign in".to_owned(),
    }
}

/// Whom a revoke link names for a screen reader: a Group by its name, as
/// before there were other holders ("Revoke sre"); any other in words.
fn revoked_words(holder: &Named) -> String {
    match holder.stored_kind() {
        EntryKind::Group => holder.stored_name().to_owned(),
        _ => holder_words(holder),
    }
}

/// The kinds of holder the form offers, in its order: its value and its
/// words.
const KINDS: [(EntryKind, &str); 5] = [
    (EntryKind::Group, "A Group from the directory"),
    (EntryKind::PlatformGroup, "A Group of the platform"),
    (EntryKind::Email, "A person, by email address"),
    (EntryKind::User, "A person, by user id"),
    (EntryKind::Everyone, "Everyone who can sign in"),
];

/// The form that sets a Grant on a Resource.
fn grant_form(resource_name: &str, kind: ResourceKind, form: &GrantForm) -> Markup {
    // The levels the kind takes, lowest first: the enum's own list.
    let levels = AccessLevel::ALL
        .iter()
        .copied()
        .filter(|level| crate::resources::level_allowed(kind, *level));
    let described = |help: &'static str, error: &'static str, words: Option<&str>| -> String {
        if words.is_some() {
            format!("{help} {error}")
        } else {
            help.to_owned()
        }
    };
    let chosen = form.kind.unwrap_or(EntryKind::Group);
    html! {
        form.card data-vm-form="grant" aria-label="Give access" method="post" action=(DashboardPath::Access(resource_name)) {
            div.field {
                label for="kind" { "Give access to" }
                div.control {
                    select id="kind" name="kind"
                        aria-describedby=[form.kind_error.as_ref().map(|_| "kind-error")]
                        aria-invalid=[form.kind_error.is_some().then_some("true")]
                    {
                        @for (value, words) in KINDS {
                            option value=(value.word()) selected[value == chosen] { (words) }
                        }
                    }
                    (theme::chevron())
                }
                @if let Some(words) = &form.kind_error { (field_error("kind", words)) }
            }
            div.field {
                label for="who" { "Group, address or id" }
                p.help id="who-help" { "Written exactly as the company's directory names it. Left empty for everyone." }
                div.control {
                    input id="who" type="text" name="who" value=(form.who) autocomplete="off" spellcheck="false"
                        aria-describedby=(described("who-help", "who-error", form.who_error.as_deref()))
                        aria-invalid=[form.who_error.is_some().then_some("true")];
                }
                @if let Some(words) = &form.who_error { (who_error(words, form.who_points)) }
            }
            div.field {
                label for="access" { "Access" }
                div.control {
                    select id="access" name="access"
                        aria-describedby=(described("access-help", "access-error", form.access_error.as_deref()))
                        aria-invalid=[form.access_error.is_some().then_some("true")]
                    {
                        @for level in levels {
                            option value=(level.word()) selected[form.access.as_deref() == Some(level.word())] {
                                (theme::label(level.word()))
                            }
                        }
                    }
                    (theme::chevron())
                }
                @if let Some(words) = &form.access_error { (field_error("access", words)) }
            }
            p.help id="access-help" { "Giving a holder that has a Grant another level changes it. A Grant holds at once in every Application." }
            div.form-actions { button type="submit" class="primary" { "Set access" } }
        }
    }
}

/// What was typed on the page that asks before everyone is given `write`,
/// and the error beside the field.
#[derive(Default)]
pub(crate) struct ConfirmForm {
    pub(crate) typed: String,
    pub(crate) error: Option<&'static str>,
}

/// `GET /admin/resources/<name>/everyone-write`: what `write` to everyone
/// means, and the form that makes it with the Resource's name typed.
pub(crate) fn everyone_write(
    viewer: &Viewer<'_>,
    name: &str,
    status: StatusCode,
    form: &ConfirmForm,
) -> Answer {
    let title = format!("Give everyone write access to {name}?");
    let main = html! {
        div.confirm data-vm-confirm=(name) data-vm-holder=(EntryKind::Everyone.word()) {
            (theme::state_title(Mark::Warn, Icon::Everyone, &title))
            p.lead {
                "Every person who can sign in to this installation will be able to change what is in "
                code { (name) } ", through any Application that declares it for writing. It holds at once; revoking it takes it back."
            }
            form data-vm-form="everyone-write" method="post" action=(DashboardPath::Access(name)) {
                input type="hidden" name="kind" value=(EntryKind::Everyone.word());
                input type="hidden" name="access" value=(AccessLevel::Write.word());
                div.field {
                    label for="confirm" { "Type the Resource's name to confirm" }
                    div.control {
                        input id="confirm" type="text" name="confirm" value=(form.typed) autocomplete="off" spellcheck="false"
                            aria-describedby=[form.error.map(|_| "confirm-error")]
                            aria-invalid=[form.error.is_some().then_some("true")];
                    }
                    @if let Some(words) = form.error { (field_error("confirm", words)) }
                }
                div.actions {
                    button type="submit" class="danger-fill btn--danger" {
                        (Icon::Everyone.svg())
                        "Give everyone write access"
                    }
                    a.btn.quiet data-vm-back href=(DashboardPath::AdminResource(name)) { "Do not give it" }
                }
            }
        }
    };
    pages::page(status, viewer, &title, Layout::Card, &main)
}

/// `409` of a setting or a revoke whose address more than one person has
/// signed in with.
pub(crate) fn ambiguous_email(viewer: &Viewer<'_>, name: &str, email: &str) -> Answer {
    write_card(
        viewer,
        StatusCode::CONFLICT,
        StateTitle {
            mark: Mark::Error,
            icon: Icon::Cross,
            text: "Not changed",
        },
        "ambiguous-email",
        &html! {
            "More than one person who signed in here has the email address " code { (email) }
            ": give the user id of the one you mean instead. Nothing was changed."
        },
        name,
    )
}

pub(super) fn field_error(field: &str, words: &str) -> Markup {
    html! {
        p.field-error id={(field) "-error"} data-vm-field-error=(field) {
            (Icon::Cross.svg())
            span { (words) }
        }
    }
}

/// What is wrong with a Resource that is not usable, in words for a person,
/// and what puts it right.
fn unusable_words(problem: &str, name: &str) -> Markup {
    match NotServed::of(problem) {
        Some(NotServed::NoSecretKey) => {
            html! { "Not usable: the program was started without its key. Start it with VIBE_SECRET_KEY and the Resource is served." }
        }
        Some(NotServed::DoesNotOpen | NotServed::NotSealed) => html! {
            "Not usable: its logins cannot be read. Supply them again with " code { "vibe admin resource logins " (name) } "."
        },
        None => html! {
            "Not usable: the directory cannot be used (" (problem) "). Fix the directory beneath the storage root."
        },
    }
}

/// One step away on a Resource's page: its owner, whom to ask, its
/// registration, its logins or its location, and its Operation log.
fn resource_details(read: &crate::api::AdminResourcePage) -> Markup {
    let held: Option<Vec<&str>> = read.logins.as_ref().map(|logins| {
        [
            (AccessLevel::Read.word(), logins.read),
            (AccessLevel::Write.word(), logins.write),
            (AccessLevel::Structure.word(), logins.structure),
        ]
        .into_iter()
        .filter_map(|(login, has)| has.then_some(login))
        .collect()
    });
    html! {
        details.more.page-details {
            summary { "Details" }
            dl.facts.big {
                dt { "Owner" }
                dd data-vm-owner { (read.owner) }
                dt { "Ask" }
                dd data-vm-contact { (read.contact) }
                dt { "Registered" }
                dd {
                    "by " code.id { (read.created_by) } " on "
                    time datetime=(read.created_at.text()) { (when(read.created_at)) }
                }
                @if let Some(held) = &held {
                    dt { "Logins" }
                    dd {
                        @for (at, login) in held.iter().enumerate() {
                            @if at > 0 { " " }
                            span.pill data-vm-login=(login) { (login) }
                        }
                    }
                }
                @if let Some(location) = &read.location {
                    dt { "Location" }
                    dd data-vm-location { (location.directory) }
                }
            }
            a data-vm-operation-log href={(DashboardPattern::OperationLog.word()) "?resource=" (theme::query_value(read.name.as_str()))} {
                (Icon::Log.svg())
                "Its Operation log"
            }
        }
    }
}

words! {
    /// What a change of a Grant led to: `?changed=` of the address it
    /// redirects to and the page's `data-vm-notice`.
    GrantNotice {
        Granted => "granted",
        Changed => "changed",
        Revoked => "revoked",
        Nothing => "nothing",
    }
}

/// What a Resource's page says about the change it was redirected from:
/// the kind of change and the holder it was made to.
pub(crate) struct Noticed {
    pub changed: GrantNotice,
    pub holder: Named,
}

/// The notice of `?changed=` on a Resource's page.
fn notice_html(changed: GrantNotice, holder: &Named) -> Markup {
    let who = match holder.stored_kind() {
        EntryKind::Group => html! { "The Group " code { (holder.stored_name()) } },
        EntryKind::PlatformGroup => {
            html! { "The Group of the platform " code { (holder.stored_name()) } }
        }
        EntryKind::User => html! { "The person " code { (holder.stored_name()) } },
        EntryKind::Email => html! { "The address " code { (holder.stored_name()) } },
        EntryKind::Everyone => html! { "Everyone who can sign in" },
    };
    let words = match changed {
        GrantNotice::Granted => html! { (who) " was given access." },
        GrantNotice::Changed => html! { (who) ": access was changed." },
        GrantNotice::Revoked => html! { (who) ": access was revoked." },
        GrantNotice::Nothing => html! { (who) " already held it: nothing changed." },
    };
    theme::notice(
        Mark::Info,
        NoticeAttrs {
            role: Some(Role::Status),
            notice: Some(changed.word()),
            ..NoticeAttrs::default()
        },
        words,
    )
}

/// The page that confirms revoking `holder`'s Grant: its level and what a
/// revoke does; of a holder that holds none, that, with no form.
pub(crate) fn confirm_revoke(
    viewer: &Viewer<'_>,
    read: &crate::api::AdminResourcePage,
    holder: &Named,
    held: Option<&crate::resources::GrantEntry>,
) -> Answer {
    let kind = holder.stored_kind();
    let who = holder_name(holder);
    let words = holder_words(holder);
    let group = (kind == EntryKind::Group).then_some(who);
    let name = read.name.as_str();
    let title = format!("Revoke {who} on {name}");
    // The one field the revoke's form holds: the query's member.
    let field_value = match kind {
        EntryKind::Everyone => "true",
        _ => who,
    };
    let main = match held {
        Some(grant) => {
            let level = grant.level.word();
            let after = match kind {
                EntryKind::Group | EntryKind::PlatformGroup => {
                    "every Application stops reaching the Resource for the Group's members, unless another Grant reaches them."
                }
                EntryKind::User => {
                    "every Application stops reaching the Resource for this person, unless another Grant reaches them."
                }
                EntryKind::Email => {
                    "the person this address names will hold nothing by it when they sign in."
                }
                EntryKind::Everyone => {
                    "every Application stops reaching the Resource for each person, unless their own Grant or a Group's reaches them."
                }
            };
            html! {
                div.confirm data-vm-confirm=(name) data-vm-holder=(kind.word()) data-vm-grant=(who) data-vm-group=[group] {
                    (theme::state_title(Mark::Warn, Icon::Stop, format!("Revoke {who} on {name}?")))
                    p.lead {
                        (capitalised(&words)) " holds " b { (level) } " on " code { (name) }
                        ". From the moment you confirm, " (after) " A statement or a file being sent then finishes. Nothing of the Resource is deleted; giving the Grant again restores it."
                    }
                    div.actions {
                        form data-vm-form="revoke" method="post" action=(DashboardPath::Revoke(name)) {
                            input type="hidden" name=(kind.word()) value=(field_value);
                            button type="submit" class="danger-fill" {
                                (Icon::Stop.svg())
                                "Revoke " (who)
                            }
                        }
                        a.btn.quiet data-vm-back href=(DashboardPath::AdminResource(name)) { "Keep the Grant" }
                    }
                }
            }
        }
        None => html! {
            div.confirm data-vm-confirm=(name) data-vm-holder=(kind.word()) data-vm-grant=(who) data-vm-group=[group] {
                (theme::state_title(Mark::Info, Icon::Unknown, format!("Revoke {who} on {name}?")))
                p.lead { (capitalised(&words)) " holds no Grant on " code { (name) }  ", so there is nothing to revoke." }
                div.actions {
                    a.btn.quiet data-vm-back href=(DashboardPath::AdminResource(name)) { "Back to " (name) }
                }
            }
        },
    };
    pages::page(StatusCode::OK, viewer, &title, Layout::Card, &main)
}

/// `words` with its first letter a capital.
fn capitalised(words: &str) -> String {
    let mut letters = words.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// The title of a state card: its mark, its icon and its words.
#[derive(Clone, Copy)]
struct StateTitle<'a> {
    mark: Mark,
    icon: Icon,
    text: &'a str,
}

/// The card of a setting or a revoke that did not go through: a state
/// title (also the page's title), `paragraph` (with the error's `reason`)
/// and the way back to the Resource's page.
fn write_card(
    viewer: &Viewer<'_>,
    status: StatusCode,
    state: StateTitle<'_>,
    reason: &str,
    paragraph: &Markup,
    name: &str,
) -> Answer {
    let main = html! {
        (theme::state_title(state.mark, state.icon, state.text))
        p data-vm-error=(reason) role="alert" { (paragraph) }
        div.actions {
            a.btn.primary data-vm-back href=(DashboardPath::AdminResource(name)) {
                (Icon::Back.svg())
                span.vh { "Back to " }
                (name)
            }
        }
    };
    pages::page(status, viewer, state.text, Layout::Card, &main)
}

/// A setting or a revoke the form did not take: the status, an error in
/// words, the way back to the Resource's page.
pub(crate) fn resource_not_taken(
    viewer: &Viewer<'_>,
    name: &str,
    status: StatusCode,
    reason: &str,
    words: &str,
) -> Answer {
    write_card(
        viewer,
        status,
        StateTitle {
            mark: Mark::Error,
            icon: Icon::Cross,
            text: "Not changed",
        },
        reason,
        &html! { (words) },
        name,
    )
}

/// A revoke that names a Group of the platform that does not exist: the
/// API's `422` `unknown-group`, nothing changed, the way to the Groups of
/// the platform (only a Platform administrator reaches this page). `holder`
/// is the entry the revoke named, the Group as typed.
pub(crate) fn unknown_group(viewer: &Viewer<'_>, name: &str, holder: &Named) -> Answer {
    write_card(
        viewer,
        StatusCode::UNPROCESSABLE_ENTITY,
        StateTitle {
            mark: Mark::Error,
            icon: Icon::Cross,
            text: "Not changed",
        },
        "unknown-group",
        &html! {
            "No Group of the platform is named " code { (holder.stored_name()) }
            ": nothing was changed. Platform administrators make them on "
            a href=(DashboardPattern::AdminGroups.word()) { "the Groups page" } "."
        },
        name,
    )
}

/// A setting or a revoke that waited out another change of the Resource:
/// nothing was sent, so nothing can have changed.
pub(crate) fn resource_busy(viewer: &Viewer<'_>, name: &str) -> Answer {
    write_card(
        viewer,
        StatusCode::SERVICE_UNAVAILABLE,
        StateTitle {
            mark: Mark::Warn,
            icon: Icon::Later,
            text: "Try again shortly",
        },
        "unavailable",
        &html! { "Another change of this Resource is running now: nothing was changed. Try again shortly." },
        name,
    )
}

/// A setting or a revoke on a Resource whose Grants the program is still
/// finding out: nothing was sent, so nothing can have changed.
pub(crate) fn resource_finding_out(viewer: &Viewer<'_>, name: &str) -> Answer {
    write_card(
        viewer,
        StatusCode::SERVICE_UNAVAILABLE,
        StateTitle {
            mark: Mark::Warn,
            icon: Icon::Later,
            text: "Try again shortly",
        },
        "unavailable",
        &html! {
            "The platform is finding out the Grants on the Resource " code { (name) }
            " after a change whose answer was lost: nothing was changed. Try again shortly."
        },
        name,
    )
}

/// A setting or a revoke whose answer was lost: it cannot be told whether
/// it was made; the Resource's page says what holds once found out.
pub(crate) fn write_unavailable(viewer: &Viewer<'_>, name: &str) -> Answer {
    write_card(
        viewer,
        StatusCode::SERVICE_UNAVAILABLE,
        StateTitle {
            mark: Mark::Error,
            icon: Icon::Later,
            text: "Try again shortly",
        },
        "unavailable",
        &html! { "The platform cannot tell yet whether this change was made. Look at the Resource's page again shortly: it says what holds once the program has found out." },
        name,
    )
}

/// `400` of the page that confirms a revoke: no Group, one twice, or one
/// that is none.
pub(crate) fn revoke_malformed(viewer: &Viewer<'_>, name: &str) -> Answer {
    write_card(
        viewer,
        StatusCode::BAD_REQUEST,
        StateTitle {
            mark: Mark::Error,
            icon: Icon::Cross,
            text: "Not changed",
        },
        "malformed",
        &html! { "This address does not name whose Grant is revoked: give exactly one of a Group, a user id, an email address or everyone." },
        name,
    )
}

/// `503` while the Grants on a Resource cannot be told: no Grant on a
/// guess.
pub(crate) fn grants_unknown(viewer: &Viewer<'_>, resource: &ResourceName) -> Answer {
    section_page(
        StatusCode::SERVICE_UNAVAILABLE,
        viewer,
        Section::Resources,
        "Resources and Grants",
        &html! {
            (page_title("Resources and Grants"))
            (unavailable_notice(html! {
                "The platform is finding out the Grants on the Resource " code { (resource) } ": try again shortly."
            }))
        },
    )
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;
    use crate::api::AdminResourcesView;
    use crate::calendar::{Day, Timestamp};
    use crate::user::User;
    use serde_json::json;

    fn application_declaring(declared: serde_json::Value) -> AdminApplication {
        AdminApplication {
            name: "shop".to_owned(),
            description: None,
            created_by: "u".to_owned(),
            created_at: Timestamp::test("2026-01-01T00:00:00Z"),
            serving_version: Some(1),
            latest_version: Some(1),
            declared_access: Some(crate::registry::DeclaredAccess::stored(declared)),
            contributors: Vec::new(),
            everyone: false,
            groups: 0,
            people: 0,
            disabled: None,
            usage_from: Day::test("2026-01-01"),
            requests: 0,
            users: 0,
        }
    }

    fn card_html(application: &AdminApplication) -> String {
        admin_card(
            application,
            application.declared_access.as_ref(),
            0,
            Records::NotKept,
        )
        .into_string()
    }

    #[test]
    fn a_declared_kind_is_the_kinds_word_and_an_unknown_one_is_not_shown() {
        let hostile = application_declaring(
            json!({ "resources": { "db": { "kind": "\"><script>", "access": "read" } } }),
        );
        let html = card_html(&hostile);
        assert!(!html.contains("<script"), "{html}");
        // One reader of a stored Declared access: an entry of a kind the
        // program does not know is used by nobody, so it is not shown.
        assert!(!html.contains("data-vm-declared-resource"), "{html}");
        let storage = application_declaring(
            json!({ "resources": { "files": { "kind": "storage", "access": "read" } } }),
        );
        assert!(card_html(&storage).contains("data-vm-kind=\"storage\""));
        let old = application_declaring(json!({ "resources": { "db": { "access": "read" } } }));
        assert!(card_html(&old).contains("data-vm-kind=\"postgres\""));
    }

    const ODD: &str = "a b/\"<c";

    /// The link holds the segment encoded then escaped, the text the escaped
    /// name, and the raw name is nowhere.
    fn assert_odd_name_safe(html: &str) {
        assert!(html.contains("a%20b%2F%22%3Cc"), "{html}");
        assert!(html.contains("a b/&quot;&lt;c"), "{html}");
        assert!(!html.contains(ODD), "{html}");
        assert!(!html.contains("\"<c"), "{html}");
    }

    fn odd_viewer<'a>(user: &'a User, approval: &'a crate::administrators::Approval) -> Viewer<'a> {
        Viewer {
            user,
            name: None,
            sign_out: None,
            admin: Some(approval),
        }
    }

    #[tokio::test]
    async fn confirm_disable_encodes_the_name_in_its_links() {
        let user = administrator();
        let mut odd = application_declaring(json!({}));
        odd.name = ODD.to_owned();
        let (_, html) = html_of(confirm_disable(
            &odd_viewer(&user, &crate::administrators::Approval::scripted(&user)),
            &odd,
        ))
        .await;
        assert!(
            html.contains("/admin/applications/a%20b%2F%22%3Cc/disable"),
            "{html}"
        );
        assert!(
            html.contains("href=\"/applications/a%20b%2F%22%3Cc\""),
            "{html}"
        );
        assert_odd_name_safe(&html);
    }

    #[test]
    fn grant_form_encodes_the_name_in_its_action() {
        let form = GrantForm::default();
        let html = grant_form(ODD, ResourceKind::Postgres, &form).into_string();
        assert!(
            html.contains("/admin/resources/a%20b%2F%22%3Cc/grants"),
            "{html}"
        );
        assert!(!html.contains(ODD), "{html}");
        assert!(!html.contains("\"<c"), "{html}");
    }

    #[test]
    fn a_group_that_breaks_the_rule_is_marked_as_having_no_effect() {
        assert!(no_effect("a\u{7}b").into_string().contains("has no effect"));
        assert!(no_effect("").into_string().contains("has no effect"));
        assert!(no_effect("staff").into_string().is_empty());
    }

    #[tokio::test]
    async fn confirm_revoke_links_to_the_resource() {
        let user = administrator();
        let page = crate::api::AdminResourcePage {
            name: crate::resource_name::ResourceName::from("orders"),
            kind: crate::resources::ResourceKind::Postgres,
            description: String::new(),
            owner: String::new(),
            contact: String::new(),
            created_by: String::new(),
            created_at: Timestamp::test("2026-01-01T00:00:00Z"),
            usable: true,
            problem: None,
            logins: None,
            location: None,
            grants: Vec::new(),
            people: crate::who::People::default(),
            grants_more: 0,
        };
        let staff = Named::Group(crate::resources::Group::new("staff").expect("a group"));
        let held = crate::resources::GrantEntry {
            holder: staff.clone(),
            level: authz::AccessLevel::Read,
            granted_by: None,
            granted_at: None,
        };
        for held in [Some(&held), None] {
            let (_, html) = html_of(confirm_revoke(
                &odd_viewer(&user, &crate::administrators::Approval::scripted(&user)),
                &page,
                &staff,
                held,
            ))
            .await;
            assert!(html.contains("/admin/resources/orders\""), "{html}");
            assert!(!html.contains(ODD), "{html}");
        }
    }

    #[tokio::test]
    async fn the_card_of_a_setting_that_did_not_go_through_encodes_the_name() {
        let user = administrator();
        let (_, html) = html_of(resource_busy(
            &odd_viewer(&user, &crate::administrators::Approval::scripted(&user)),
            ODD,
        ))
        .await;
        assert!(
            html.contains("href=\"/admin/resources/a%20b%2F%22%3Cc\""),
            "{html}"
        );
        assert_odd_name_safe(&html);
    }

    #[test]
    fn a_name_in_a_link_is_encoded_in_the_path() {
        let odd = application_declaring(json!({}));
        let mut odd = odd;
        odd.name = "a b/\"<c".to_owned();
        let html = card_html(&odd);
        assert!(
            html.contains("href=\"/applications/a%20b%2F%22%3Cc\""),
            "{html}"
        );
        assert!(!html.contains("href=\"/applications/a b"), "{html}");
    }

    async fn html_of(answer: Answer) -> (StatusCode, String) {
        let status = answer.status();
        let body = answer.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// The text from `from` to the end of the first `</nav>` after it, none
    /// when `html` has no `from`.
    fn nav_from<'h>(html: &'h str, from: &str) -> Option<&'h str> {
        let start = html.find(from)?;
        let from_here = html.get(start..)?;
        let end = from_here.find("</nav>")? + "</nav>".len();
        from_here.get(..end)
    }

    fn pager_of(html: &str) -> Option<&str> {
        nav_from(html, "<nav class=\"pages\"")
    }

    fn first_page(path: &str) -> String {
        format!(
            "<a class=\"btn\" data-vm-first href=\"{path}\">{}The first page</a>",
            Icon::Back.svg().into_string()
        )
    }

    fn next_page(path: &str, after: &str) -> String {
        format!(
            "<a class=\"btn next\" data-vm-next href=\"{path}?after={after}\">Next page{}</a>",
            Icon::Forward.svg().into_string()
        )
    }

    /// What the pager of a list at `path` is for each of the four ways a
    /// page can have a place before it and a place after it.
    fn expected_pagers(path: &str, next: &str) -> [Option<String>; 4] {
        let wrap = |inside: String| {
            Some(format!(
                "<nav class=\"pages\" aria-label=\"Pages\">{inside}</nav>"
            ))
        };
        [
            None,
            wrap(first_page(path)),
            wrap(next_page(path, next)),
            wrap(format!("{}{}", first_page(path), next_page(path, next))),
        ]
    }

    const NEXT: &str = "b c&d\u{e9}";

    fn administrator() -> User {
        User::new("ada".into(), vec![])
    }

    #[tokio::test]
    async fn the_pager_of_the_applications_is_unchanged() {
        let user = administrator();
        let viewer = Viewer {
            user: &user,
            name: None,
            sign_out: None,
            admin: Some(&crate::administrators::Approval::scripted(&user)),
        };
        let expected = expected_pagers("/admin/applications", "b+c%26d%C3%A9");
        let cases = [
            (None, None),
            (Some("a"), None),
            (None, Some(NEXT)),
            (Some("a"), Some(NEXT)),
        ];
        for ((after, next), expected) in cases.into_iter().zip(expected) {
            let (status, html) = html_of(every_application(&viewer, &[], &[], after, next)).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                pager_of(&html).map(str::to_owned),
                expected,
                "{after:?} {next:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_pager_of_the_resources_is_unchanged() {
        let user = administrator();
        let viewer = Viewer {
            user: &user,
            name: None,
            sign_out: None,
            admin: Some(&crate::administrators::Approval::scripted(&user)),
        };
        let expected = expected_pagers("/admin/resources", "b_c");
        let cases = [
            (None, None),
            (Some("a"), None),
            (None, Some("b_c")),
            (Some("a"), Some("b_c")),
        ];
        for ((after, next), expected) in cases.into_iter().zip(expected) {
            let read = AdminResourcesView {
                resources: Vec::new(),
                next: next.map(str::to_owned),
            };
            let (status, html) = html_of(resources(&viewer, &read, after)).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                pager_of(&html).map(str::to_owned),
                expected,
                "{after:?} {next:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_place_that_is_not_one_is_said_as_before() {
        let user = administrator();
        let viewer = Viewer {
            user: &user,
            name: None,
            sign_out: None,
            admin: Some(&crate::administrators::Approval::scripted(&user)),
        };
        let said = |title: &str, path: &str, what: &str| {
            format!(
                "<h1 class=\"page-title\">{title}</h1>{}\
                 <nav class=\"pages\" aria-label=\"Pages\"><a class=\"btn\" data-vm-first href=\"{path}\">{}The first page</a></nav>",
                theme::notice(
                    Mark::Error,
                    NoticeAttrs {
                        role: Some(Role::Alert),
                        error: Some("malformed"),
                        ..NoticeAttrs::default()
                    },
                    format!(
                        "This address does not name a place in the list: it names no {what} that could be."
                    )
                )
                .into_string(),
                Icon::Back.svg().into_string()
            )
        };
        let (status, html) = html_of(not_a_place(&viewer)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(html.contains("<title>Every Application"));
        let body = nav_from(&html, "<h1 class=\"page-title\">").unwrap();
        assert_eq!(
            body,
            said("Every Application", "/admin/applications", "Application")
        );
        let (status, html) = html_of(resources_not_a_place(&viewer)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(html.contains("<title>Resources and Grants"));
        let body = nav_from(&html, "<h1 class=\"page-title\">").unwrap();
        assert_eq!(
            body,
            said("Resources and Grants", "/admin/resources", "Resource")
        );
    }

    /// An entry's row carries its outcome, its User, its Application with
    /// the Version, its Resource and, for a refusal, its reason; what is
    /// `null` is a dash or absent.
    #[test]
    fn an_entry_row_shows_its_members() {
        use crate::oplog::testing::{failed, refused};
        let kinds = BTreeMap::new();
        let html = super::entry_html(&[], &refused(), &kinds).into_string();
        for expected in [
            "data-vm-entry=\"41\"",
            "data-vm-outcome=\"refused\"",
            "data-vm-time=\"2026-11-29T10:11:12.345678Z\"",
            "<time datetime=\"2026-11-29T10:11:12.345678Z\">2026-11-29 10:11:12</time>",
            "data-vm-filter=\"user\" href=\"/admin/operation-log?user=ada\">ada</a>",
            "data-vm-filter=\"application\" href=\"/admin/operation-log?application=crm\">crm</a> <span class=\"soft\">v3</span>",
            "data-vm-filter=\"resource\" href=\"/admin/operation-log?resource=orders\">orders</a>",
            "<span><code>query</code></span>",
            "<code data-vm-reason>no-grant</code>",
            "<pre class=\"statement\">SELECT * FROM t WHERE id = $1</pre>",
            "<dt>Rows</dt><dd>\u{2014}</dd><dt>Duration</dt><dd>\u{2014}</dd>",
            "<dt>Request</dt><dd><code>req-1</code></dd>",
            "<dt>Transaction</dt><dd>\u{2014}</dd>",
            "<dt>As</dt><dd><code>user</code></dd>",
            "<dt>Entry</dt><dd><code>41</code></dd>",
        ] {
            assert!(html.contains(expected), "{expected} is not in {html}");
        }
        let html = super::entry_html(&[], &failed(), &kinds).into_string();
        for expected in [
            "data-vm-outcome=\"failed\"",
            "own database</span>",
            "<code data-vm-error-code>23505</code>",
            "<dt>Rows</dt><dd>0</dd><dt>Duration</dt><dd>7 ms</dd>",
            "<dt>Transaction</dt><dd><code>tx-9</code></dd>",
            "<dt>As</dt><dd><code>application</code></dd>",
        ] {
            assert!(html.contains(expected), "{expected} is not in {html}");
        }
        assert!(!html.contains("data-vm-reason"));
    }

    /// The mark of an entry still `unfinished`, and an entry of the
    /// platform's own (`actor` `platform`).
    #[test]
    fn an_unfinished_entry_and_a_platform_entry_are_shown() {
        use crate::oplog::{Actor, Outcome, testing::failed};
        let mark = super::outcome_mark(Outcome::Unfinished).into_string();
        assert!(
            mark.contains("Unfinished") && mark.contains("mark unfinished"),
            "{mark}"
        );
        let mut entry = failed();
        entry.outcome = Outcome::Unfinished;
        entry.actor = Actor::Platform;
        let html = super::entry_html(&[], &entry, &BTreeMap::new()).into_string();
        assert!(html.contains("data-vm-outcome=\"unfinished\""), "{html}");
        assert!(
            html.contains("<dt>As</dt><dd><code>platform</code></dd>"),
            "{html}"
        );
        assert!(!html.contains("data-vm-reason") && !html.contains("data-vm-error-code"));
    }

    /// What the platform kept of an operation is text of a User's or an
    /// Application's: markup in any member is escaped, in a refusal and in
    /// a failure alike.
    #[test]
    fn an_entry_row_escapes_what_it_shows() {
        use crate::oplog::{Outcome, testing::refused};
        let hostile = "a<script>b\"c&d'e";
        // `maud` escapes `&`, `<`, `>` and `"`; an attribute is always in double
        // quotes, so a `'` cannot end one.
        let escaped = "a&lt;script&gt;b&quot;c&amp;d'e";
        let mut entry = refused();
        entry.user = Some(hostile.to_owned());
        entry.application = Some(hostile.to_owned());
        entry.resource = Some(hostile.to_owned());
        entry.operation = hostile.to_owned();
        entry.statement = Some(hostile.to_owned());
        entry.request = Some(hostile.to_owned());
        entry.transaction = Some(hostile.to_owned());
        entry.reason = Some(hostile.to_owned());
        entry.error = Some(hostile.to_owned());
        for outcome in [Outcome::Refused, Outcome::Failed] {
            entry.outcome = outcome;
            let html = super::entry_html(&[], &entry, &BTreeMap::new()).into_string();
            assert!(!html.contains("<script>"), "{html}");
            assert!(!html.contains(hostile), "{html}");
            assert!(html.contains(escaped), "{html}");
            assert!(
                html.contains(&format!(
                    "<code data-vm-{}>{escaped}</code>",
                    if outcome == Outcome::Refused {
                        "reason"
                    } else {
                        "error-code"
                    }
                )),
                "{html}"
            );
        }
        // A host shown in place of the Resource.
        entry.host = Some(hostile.to_owned());
        let html = super::entry_html(&[], &entry, &BTreeMap::new()).into_string();
        assert!(
            !html.contains("<script>") && !html.contains(hostile),
            "{html}"
        );
    }
}
