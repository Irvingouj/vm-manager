//! The pages of Platform administrators under `/admin` (blackbox/CONTRACT.md,
//! "The Dashboard for Platform administrators"): HTML of the platform's own
//! in the one theme, as [`super::pages`] writes the rest of the Dashboard,
//! with everything that is not the platform's own text escaped.
//!
//! Each page shows what the API answers from the same reading (crate::api's
//! `read_every_application`, `read_operation_log`, `known_resources`,
//! `installation_facts` and `oidc_connection`): it adds no fact of its own.
//!
//! **Size.** Bounded by the readings: 100 Applications, each with at most
//! 20 Contributors and 200 declared Resources; 100 entries of the Operation
//! log within 4 MiB as the API writes them (escaping makes a page at most
//! six times that, at worst); every Resource with its Grants, as `GET
//! /v1/resources` answers them all today.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use hyper::StatusCode;
use url::form_urlencoded;

use super::pages::{self, Person, Viewer, disabled_mark, not_deployed, thousands, when};
use crate::api::{AdminResourceView, LogQuery};
use crate::oidc::connection::Stored;
use crate::oplog::{LoggedEntry, Outcome};
use crate::registry::{AdminApplication, DeclaredAccess};
use crate::resources::{ResourceKind, level_name};
use crate::theme::{self, CHEVRON, Icon, Layout, Mark, escape};

type Answer = hyper::Response<http_body_util::Full<bytes::Bytes>>;

/// The list of Resources, and every path under it.
const RESOURCES_PATH: &str = "/admin/resources";

/// The mark of a Resource of `kind`: a Storage Resource's is files', a
/// database's a cylinder (blackbox/CONTRACT.md, "The tool and the
/// Dashboard": a Storage Resource is never marked to be a database).
fn kind_icon(kind: Option<&str>) -> Icon {
    match kind.and_then(ResourceKind::of) {
        Some(ResourceKind::Storage) => Icon::File,
        _ => Icon::Database,
    }
}

/// A Resource's kind in words, where a page says it.
fn kind_words(kind: Option<&str>) -> &'static str {
    match kind.and_then(ResourceKind::of) {
        Some(ResourceKind::Storage) => "Storage",
        _ => "Postgres",
    }
}

/// The five sections of the pages of Platform administrators.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Applications,
    OperationLog,
    Resources,
    Outbound,
    Installation,
}

impl Section {
    const ALL: [Self; 5] = [
        Self::Applications,
        Self::OperationLog,
        Self::Resources,
        Self::Outbound,
        Self::Installation,
    ];

    fn parts(self) -> (&'static str, &'static str, &'static str, Icon) {
        match self {
            Self::Applications => (
                "applications",
                "/admin/applications",
                "Applications",
                Icon::Window,
            ),
            Self::OperationLog => (
                "operation-log",
                "/admin/operation-log",
                "Operation log",
                Icon::Log,
            ),
            Self::Resources => ("resources", "/admin/resources", "Resources", Icon::Database),
            Self::Outbound => ("outbound", "/admin/outbound", "Outbound", Icon::Outbound),
            Self::Installation => (
                "installation",
                "/admin/installation",
                "Installation",
                Icon::Server,
            ),
        }
    }
}

/// The sections, under the header: the one of the page itself current.
fn sections(current: Section) -> String {
    let mut out =
        String::from("<nav class=\"sections\" data-vm-admin-sections aria-label=\"Sections\"><ul>");
    for section in Section::ALL {
        let (value, path, words, icon) = section.parts();
        let current = if section == current {
            " aria-current=\"page\""
        } else {
            ""
        };
        write!(
            out,
            "<li><a data-vm-section=\"{value}\" href=\"{path}\"{current}>{}<span class=\"word\">{words}</span></a></li>",
            icon.svg()
        )
        .ok();
    }
    out.push_str("</ul></nav>");
    out
}

/// A page of one of the sections: the sections, then `main`.
fn section_page(
    status: StatusCode,
    viewer: &Viewer<'_>,
    section: Section,
    title: &str,
    main: &str,
) -> Answer {
    pages::page(
        status,
        viewer,
        title,
        Layout::Column,
        &format!("{}{main}", sections(section)),
    )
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
        &format!(
            "{}<p data-vm-error=\"not-an-administrator\">These pages are for this installation's Platform administrators: the members of a Group of your company's directory. If you should be one, ask your company's IT.</p>\
             <div class=\"actions\"><a class=\"btn primary\" data-vm-back href=\"/\">{}Your Applications</a></div>",
            theme::state_title(Mark::Info, Icon::Lock, "For Platform administrators"),
            Icon::Back.svg()
        ),
    )
}

/// `503` at once: two readings for Platform administrators run already.
pub(crate) fn busy(viewer: &Viewer<'_>, section: Section, title: &str) -> Answer {
    section_page(
        StatusCode::SERVICE_UNAVAILABLE,
        viewer,
        section,
        title,
        &format!("<h1 class=\"page-title\">{title}</h1>{}", busy_notice()),
    )
}

/// The sentence of a reading refused while two run.
const BUSY_WORDS: &str =
    "Other readings for Platform administrators are running just now: try again shortly.";

/// The words of a reading refused while two run.
fn busy_notice() -> String {
    theme::notice(
        Mark::Warn,
        "data-vm-error=\"unavailable\" role=\"alert\"",
        BUSY_WORDS,
    )
}

/// `503` of an Application's page or the page that confirms a disable,
/// while two readings run.
pub(crate) fn busy_card(viewer: &Viewer<'_>) -> Answer {
    pages::page(
        StatusCode::SERVICE_UNAVAILABLE,
        viewer,
        "Try again shortly",
        Layout::Card,
        &format!(
            "{}<p data-vm-error=\"unavailable\">{BUSY_WORDS}</p>",
            theme::state_title(Mark::Warn, Icon::Later, "Try again shortly")
        ),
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
        &format!(
            "{}<p data-vm-error=\"not-found\">There is no Application named <code>{}</code>.</p>\
             <div class=\"actions\"><a class=\"btn primary\" data-vm-back href=\"/admin/applications\">{}Every Application</a></div>",
            theme::state_title(Mark::Info, Icon::Unknown, "No such Application"),
            escape(name),
            Icon::Back.svg()
        ),
    )
}

/// Usage as a line: requests and Users, with the period said.
fn usage_line(requests: i64, users: i64) -> String {
    format!(
        "<p class=\"usage-line\">{}<span class=\"num\">{}</span> {} by {}<span class=\"num\">{}</span> {} in the last 30 days</p>",
        Icon::Activity.svg(),
        thousands(requests),
        if requests == 1 { "request" } else { "requests" },
        Icon::Person.svg(),
        thousands(users),
        if users == 1 { "User" } else { "Users" },
    )
}

/// `GET /admin/applications/<name>/disable`: the page that names the
/// Application and asks; of one disabled already, since when and by whom.
pub(crate) fn confirm_disable(viewer: &Viewer<'_>, application: &AdminApplication) -> Answer {
    let name = escape(&application.name);
    let segment = theme::path_segment(&application.name);
    let main = match &application.disabled {
        Some(disabled) => format!(
            "<div class=\"confirm\" data-vm-confirm=\"{name}\">{}\
             <p data-vm-disabled=\"{}\" data-vm-disabled-by=\"{}\">Disabled on <time datetime=\"{}\">{}</time> by <code class=\"id\">{}</code>. It is enabled again on its page.</p>\
             <div class=\"actions\"><a class=\"btn primary\" data-vm-back href=\"/applications/{segment}\">{}Its page</a></div></div>",
            theme::state_title(
                Mark::Info,
                Icon::Lock,
                &format!("{name} is disabled already")
            ),
            escape(&disabled.since),
            escape(&disabled.by),
            escape(&disabled.since),
            escape(&when(&disabled.since)),
            escape(&disabled.by),
            Icon::Back.svg()
        ),
        None => format!(
            "<div class=\"confirm\" data-vm-confirm=\"{name}\">{}\
             <p class=\"lead\">From the moment you confirm, its address answers every request that it is disabled, those in flight included. Nothing of it is deleted, and its Contributors can still deploy. \u{201c}Enable {name}\u{201d} on its page serves it again.</p>\
             {}\
             <div class=\"actions\"><form data-vm-form=\"disable\" method=\"post\" action=\"/admin/applications/{segment}/disable\"><button type=\"submit\" class=\"danger-fill\">{}Disable {name}</button></form>\
             <a class=\"btn quiet\" data-vm-back href=\"/applications/{segment}\">Keep it serving</a></div></div>",
            theme::state_title(Mark::Warn, Icon::Stop, &format!("Disable {name}?")),
            usage_line(application.requests, application.users),
            Icon::Stop.svg()
        ),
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
    declared: &[(Option<DeclaredAccess>, usize)],
    after: Option<&str>,
    next: Option<&str>,
) -> Answer {
    let mut main = String::from("<h1 class=\"page-title\">Every Application</h1>");
    if let Some(first) = rows.first() {
        write!(
            main,
            "<p class=\"legend\"><span>{}Requests</span><span>{}Users</span><span>in the last 30 days, counted from {}</span></p><ul class=\"apps\">",
            Icon::Activity.svg(),
            Icon::Person.svg(),
            escape(&first.usage_from)
        ).ok();
        let records = viewer.records_people();
        for (application, (declared, more)) in rows.iter().zip(declared) {
            main.push_str("<li>");
            admin_card(&mut main, application, declared.as_ref(), *more, records);
            main.push_str("</li>");
        }
        main.push_str("</ul>");
    } else if after.is_none() {
        main.push_str(
            "<div class=\"empty\"><p class=\"first\">The installation has no Application yet.</p>\
             <p>A Builder makes one with the command-line tool <code>vibe</code>.</p></div>",
        );
    } else {
        main.push_str(
            "<div class=\"empty\"><p class=\"first\">There is no Application after this place in the list.</p></div>",
        );
    }
    pager(&mut main, "/admin/applications", after.is_some(), next);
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
fn pager(out: &mut String, path: &str, after: bool, next: Option<&str>) {
    if !after && next.is_none() {
        return;
    }
    out.push_str("<nav class=\"pages\" aria-label=\"Pages\">");
    if after {
        write!(
            out,
            "<a class=\"btn\" data-vm-first href=\"{path}\">{}The first page</a>",
            Icon::Back.svg()
        )
        .ok();
    }
    if let Some(next) = next {
        write!(
            out,
            "<a class=\"btn next\" data-vm-next href=\"{path}?after={}\">Next page{}</a>",
            theme::query_value(next),
            Icon::Forward.svg()
        )
        .ok();
    }
    out.push_str("</nav>");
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
        &format!(
            "<h1 class=\"page-title\">{title}</h1>{}\
             <nav class=\"pages\" aria-label=\"Pages\"><a class=\"btn\" data-vm-first href=\"{path}\">{}The first page</a></nav>",
            theme::notice(
                Mark::Error,
                "data-vm-error=\"malformed\" role=\"alert\"",
                &format!(
                    "This address does not name a place in the list: it names no {what} that could be."
                )
            ),
            Icon::Back.svg()
        ),
    )
}

/// `400`: an `after` the API would refuse.
pub(crate) fn not_a_place(viewer: &Viewer<'_>) -> Answer {
    not_a_place_in(
        viewer,
        Section::Applications,
        "Every Application",
        "/admin/applications",
        "Application",
    )
}

/// One Application of the list of every Application.
fn admin_card(
    out: &mut String,
    application: &AdminApplication,
    declared: Option<&DeclaredAccess>,
    more: usize,
    records: bool,
) {
    let name = escape(&application.name);
    let serving = application
        .serving_version
        .map_or_else(|| "none".to_owned(), |n| n.to_string());
    write!(
        out,
        "<article class=\"app card\" data-vm-application=\"{name}\" data-vm-serving=\"{serving}\" data-vm-requests=\"{}\" data-vm-users=\"{}\"",
        application.requests, application.users
    ).ok();
    if let Some(disabled) = &application.disabled {
        write!(out, " data-vm-disabled=\"{}\"", escape(&disabled.since)).ok();
    }
    write!(
        out,
        "><div class=\"text\"><div class=\"app-head\"><h2><a class=\"name\" data-vm-details href=\"/applications/{}\">{name}</a></h2>",
        theme::path_segment(&application.name)
    ).ok();
    if application.disabled.is_some() {
        out.push_str(&disabled_mark());
    } else if application.serving_version.is_none() {
        out.push_str(&not_deployed());
    }
    out.push_str("</div>");
    if let Some(description) = &application.description {
        write!(
            out,
            "<p class=\"desc\" data-vm-description>{}</p>",
            escape(description)
        )
        .ok();
    }
    out.push_str("</div>");
    write!(
        out,
        "<p class=\"usage\"><span>{}<span class=\"num\">{}</span><span class=\"vh\"> requests,</span></span><span>{}<span class=\"num\">{}</span><span class=\"vh\"> Users</span></span></p>",
        Icon::Activity.svg(),
        thousands(application.requests),
        Icon::Person.svg(),
        thousands(application.users)
    ).ok();
    write!(
        out,
        "<details class=\"more\"><summary>Details<span class=\"vh\"> of {name}</span></summary><dl class=\"facts\">"
    ).ok();
    match (application.serving_version, application.latest_version) {
        (Some(serving), Some(latest)) if latest != serving => {
            write!(
                out,
                "<dt>Serving</dt><dd>Version {serving}</dd><dt>Latest</dt><dd>Version {latest}</dd>"
            )
            .ok();
        }
        (Some(serving), _) => {
            write!(out, "<dt>Serving</dt><dd>Version {serving}</dd>").ok();
        }
        (None, Some(latest)) => {
            write!(
                out,
                "<dt>Serving</dt><dd>No Version</dd><dt>Latest</dt><dd>Version {latest}</dd>"
            )
            .ok();
        }
        (None, None) => out.push_str("<dt>Serving</dt><dd>No Version yet</dd>"),
    }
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
    write!(
        out,
        "<dt>Shared with</dt><dd data-vm-shared-count data-vm-everyone=\"{}\" data-vm-groups=\"{}\" data-vm-people=\"{}\">{shared}</dd>",
        application.everyone, application.groups, application.people
    ).ok();
    if let Some(disabled) = &application.disabled {
        let by = escape(&disabled.by);
        write!(
            out,
            "<dt>Disabled</dt><dd data-vm-disabled-by=\"{by}\">on <time datetime=\"{}\">{}</time> by <code class=\"id\">{by}</code></dd>",
            escape(&disabled.since),
            escape(&when(&disabled.since))
        ).ok();
    }
    write!(
        out,
        "<dt>Made</dt><dd>by <code class=\"id\">{}</code> on <time datetime=\"{}\">{}</time></dd></dl>",
        escape(&application.created_by),
        escape(&application.created_at),
        escape(&when(&application.created_at))
    ).ok();
    out.push_str("<h3 class=\"over\">Declared access</h3>");
    let resources = declared.map(|declared| &declared.resources);
    match (application.serving_version, resources) {
        (None, _) => {
            out.push_str("<p class=\"soft\">No Version serves, so it declares nothing.</p>")
        }
        (Some(_), Some(resources)) if !resources.is_empty() => {
            out.push_str("<ul class=\"tags\">");
            for (resource, said) in resources {
                // A Declaration stored before Storage existed has no kind:
                // it is a database's (DeclaredAccess::stored).
                let kind = said.kind.name();
                let icon = kind_icon(Some(kind));
                // The kind's word as the program writes it; a word that is
                // no kind is shown escaped, as the stored text.
                let kind =
                    ResourceKind::of(kind).map_or_else(|| escape(kind), |k| k.name().to_owned());
                let resource = escape(resource);
                let access = said.access.word();
                write!(
                    out,
                    "<li data-vm-declared-resource=\"{resource}\" data-vm-kind=\"{kind}\" data-vm-declared=\"{access}\">{}<code>{resource}</code> <span class=\"lv-pill\">{access}</span></li>",
                    icon.svg()
                ).ok();
            }
            out.push_str("</ul>");
            if more > 0 {
                write!(
                    out,
                    "<p class=\"soft\" data-vm-declared-more=\"{more}\">and {more} more</p>"
                )
                .ok();
            }
        }
        (Some(_), _) => out.push_str("<p class=\"soft\">It declares no Resource.</p>"),
    }
    out.push_str("<h3 class=\"over\">Contributors</h3><ul class=\"rows\">");
    for entry in &application.contributors {
        let person = Person::of(
            &entry.named,
            entry.name.as_deref(),
            entry.email.as_deref(),
            records,
        );
        let (kind, id) = person.kind();
        write!(
            out,
            "<li data-vm-contributor=\"{kind}\" data-vm-id=\"{}\"{}><span class=\"who-is\">{}</span></li>",
            escape(id.unwrap_or_default()),
            person.marks(),
            person.row()
        ).ok();
    }
    out.push_str("</ul></details></article>");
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
    /// A filter refused: (field, words, HTML).
    Malformed { field: &'static str, words: String },
    /// The reading passed its 10 seconds.
    TooLong,
    /// Two readings run already.
    Busy,
}

/// An address of the Operation log with these filters (the empty ones
/// left out), and `before`.
fn log_address(filters: &[(&str, &str)], before: Option<i64>) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    for (name, value) in filters {
        if !value.is_empty() {
            query.append_pair(name, value);
        }
    }
    if let Some(before) = before {
        query.append_pair("before", &before.to_string());
    }
    let query = query.finish();
    if query.is_empty() {
        "/admin/operation-log".to_owned()
    } else {
        format!("/admin/operation-log?{query}")
    }
}

/// The filters of a reading, as an address carries them.
fn asked_filters(asked: &LogQuery) -> Vec<(&'static str, &str)> {
    [
        ("user", asked.user.as_deref()),
        ("application", asked.application.as_deref()),
        ("resource", asked.resource.as_deref()),
        ("host", asked.host.as_deref()),
        ("outcome", asked.outcome.as_deref()),
        ("since", asked.since.as_deref()),
        ("until", asked.until.as_deref()),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.map(|v| (name, v)))
    .collect()
}

/// The filters typed, as an address carries them.
fn typed_filters(typed: &Typed) -> Vec<(&'static str, &str)> {
    vec![
        ("user", typed.user.as_str()),
        ("application", typed.application.as_str()),
        ("resource", typed.resource.as_str()),
        ("host", typed.host.as_str()),
        ("outcome", typed.outcome.as_str()),
        ("since", typed.since.as_str()),
        ("until", typed.until.as_str()),
    ]
}

/// `GET /admin/operation-log`.
pub(crate) fn operation_log(
    viewer: &Viewer<'_>,
    typed: &Typed,
    shown: &LogShown<'_>,
    kinds: &BTreeMap<String, &'static str>,
) -> Answer {
    let mut main = String::from("<h1 class=\"page-title\">Operation log</h1>");
    let field_error = match shown {
        LogShown::Malformed { field, words } => Some((*field, words.as_str())),
        _ => None,
    };
    filter_form(&mut main, typed, field_error);
    main.push_str("<section class=\"log\" aria-label=\"Entries\">");
    let status = match shown {
        LogShown::Entries {
            asked,
            entries,
            earlier,
        } => {
            entries_html(&mut main, asked, entries, *earlier, kinds);
            StatusCode::OK
        }
        LogShown::Malformed { field, words } => {
            if *field == "before" {
                write!(
                    main,
                    "<p class=\"notice error\" data-vm-field-error=\"before\" role=\"alert\">{}<span>{words} <a data-vm-newest href=\"{}\">The newest entries</a></span></p>",
                    Mark::Error.parts().1,
                    escape(&log_address(&typed_filters(typed), None))
                ).ok();
            }
            StatusCode::BAD_REQUEST
        }
        LogShown::TooLong => {
            main.push_str(&theme::notice(
                Mark::Warn,
                "data-vm-error=\"unavailable\" role=\"alert\"",
                "The reading took too long (more than 10 seconds) and was ended: narrow it with a time range or another filter, and show the entries again.",
            ));
            StatusCode::SERVICE_UNAVAILABLE
        }
        LogShown::Busy => {
            main.push_str(&busy_notice());
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    main.push_str("</section>");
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
fn filter_form(out: &mut String, typed: &Typed, error: Option<(&str, &str)>) {
    out.push_str("<form class=\"card filters\" data-vm-form=\"operation-log\" method=\"get\" action=\"/admin/operation-log\"><div class=\"filter-grid\">");
    let error_of = |field: &str| -> String {
        match error {
            Some((f, words)) if f == field => format!(
                "<p class=\"field-error\" id=\"{field}-error\" data-vm-field-error=\"{field}\">{}<span>{words}</span></p>",
                Icon::Warn.svg()
            ),
            _ => String::new(),
        }
    };
    let invalid = |field: &str| -> String {
        match error {
            Some((f, _)) if f == field => {
                format!(" aria-invalid=\"true\" aria-describedby=\"{field}-error\"")
            }
            _ => String::new(),
        }
    };
    for (field, label, value) in [
        ("user", "User id", &typed.user),
        ("application", "Application", &typed.application),
        ("resource", "Resource", &typed.resource),
        ("host", "Host", &typed.host),
    ] {
        write!(
            out,
            "<div class=\"field\"><label for=\"f-{field}\">{label}</label><div class=\"control\"><input id=\"f-{field}\" type=\"text\" name=\"{field}\" value=\"{}\" autocomplete=\"off\" spellcheck=\"false\"{}></div>{}</div>",
            escape(value),
            invalid(field),
            error_of(field)
        ).ok();
    }
    write!(
        out,
        "<div class=\"field\"><label for=\"f-outcome\">Outcome</label><div class=\"control\"><select id=\"f-outcome\" name=\"outcome\"{}>",
        invalid("outcome")
    ).ok();
    for (value, words) in [
        ("", "Any"),
        ("allowed", "Allowed"),
        ("refused", "Refused"),
        ("failed", "Failed"),
        ("unfinished", "Unfinished"),
    ] {
        let selected = if typed.outcome == value {
            " selected"
        } else {
            ""
        };
        write!(out, "<option value=\"{value}\"{selected}>{words}</option>").ok();
    }
    write!(out, "</select>{CHEVRON}</div>{}</div>", error_of("outcome")).ok();
    for (field, label, value) in [
        ("since", "From (UTC)", &typed.since),
        ("until", "Before (UTC)", &typed.until),
    ] {
        write!(
            out,
            "<div class=\"field\"><label for=\"f-{field}\">{label}</label><div class=\"control\"><input id=\"f-{field}\" type=\"datetime-local\" step=\"1\" name=\"{field}\" value=\"{}\"{}></div>{}</div>",
            escape(value),
            invalid(field),
            error_of(field)
        ).ok();
    }
    out.push_str("</div><div class=\"form-actions\"><button type=\"submit\" class=\"primary\">Show entries</button>");
    if typed.any() {
        out.push_str(
            "<a class=\"btn quiet\" data-vm-clear href=\"/admin/operation-log\">Clear the filters</a>",
        );
    }
    out.push_str("</div></form>");
}

/// The mark of an outcome: its drawing, its colour and its word.
fn outcome_mark(outcome: Outcome) -> String {
    let (icon, word) = match outcome {
        Outcome::Allowed => (Icon::Check, "Allowed"),
        Outcome::Refused => (Icon::Cross, "Refused"),
        Outcome::Failed => (Icon::Warn, "Failed"),
        Outcome::Unfinished => (Icon::Pending, "Unfinished"),
    };
    theme::named(icon, word, &format!("mark {}", outcome.word()))
}

/// The entries, newest first, with the links to older and newest ones.
fn entries_html(
    out: &mut String,
    asked: &LogQuery,
    entries: &[LoggedEntry],
    earlier: Option<i64>,
    kinds: &BTreeMap<String, &'static str>,
) {
    let filters = asked_filters(asked);
    if entries.is_empty() {
        let words = if filters.is_empty() && asked.before.is_none() {
            "The Operation log has no entry yet. Each operation of an Application on a Resource or on its own database writes one.".to_owned()
        } else if filters.is_empty() {
            "No entry is older than these.".to_owned()
        } else {
            let named: Vec<String> = filters
                .iter()
                .map(|(name, value)| {
                    let label = match *name {
                        "user" => "User id",
                        "application" => "Application",
                        "resource" => "Resource",
                        "host" => "Host",
                        "outcome" => "Outcome",
                        "since" => "From",
                        _ => "Before",
                    };
                    format!("{label} <code>{}</code>", escape(value))
                })
                .collect();
            format!("No entry matches {}.", named.join(", "))
        };
        write!(
            out,
            "<div class=\"empty\" data-vm-empty><p class=\"first\">{words}</p></div>"
        )
        .ok();
    } else {
        out.push_str("<p class=\"over\">Newest first, times in UTC</p><ol class=\"entries\">");
        for entry in entries.iter().rev() {
            entry_html(out, &filters, entry, kinds);
        }
        out.push_str("</ol>");
    }
    if asked.before.is_some() || earlier.is_some() {
        out.push_str("<nav class=\"pages\" aria-label=\"Pages\">");
        if asked.before.is_some() {
            write!(
                out,
                "<a class=\"btn\" data-vm-newest href=\"{}\">{}The newest entries</a>",
                escape(&log_address(&filters, None)),
                Icon::Back.svg()
            )
            .ok();
        }
        if let Some(earlier) = earlier {
            write!(
                out,
                "<a class=\"btn next\" data-vm-older href=\"{}\">Older entries{}</a>",
                escape(&log_address(&filters, Some(earlier))),
                Icon::Forward.svg()
            )
            .ok();
        }
        out.push_str("</nav>");
    }
}

/// The address narrowing to `kind` = `value`: the other filters kept,
/// `before` dropped.
fn filter_url(filters: &[(&str, &str)], kind: &str, value: &str) -> String {
    let mut narrowed: Vec<(&str, &str)> = filters
        .iter()
        .filter(|(name, _)| *name != kind)
        .copied()
        .collect();
    narrowed.push((kind, value));
    log_address(&narrowed, None)
}

/// A link narrowing to `kind` = `value`: the other filters kept,
/// `before` dropped.
fn filter_link(filters: &[(&str, &str)], kind: &str, value: &str) -> String {
    format!(
        "<a data-vm-filter=\"{kind}\" href=\"{}\">{}</a>",
        escape(&filter_url(filters, kind, value)),
        escape(value)
    )
}

/// One entry: what is seen first, and the rest one step away.
fn entry_html(
    out: &mut String,
    filters: &[(&str, &str)],
    entry: &LoggedEntry,
    kinds: &BTreeMap<String, &'static str>,
) {
    let id = entry.id;
    let outcome = entry.outcome;
    let time = entry.time.as_str();
    // To the second: `YYYY-MM-DD HH:MM:SS`.
    let shown_time = match (time.get(..10), time.get(11..19)) {
        (Some(day), Some(second)) => format!("{day} {second}"),
        _ => time.to_owned(),
    };
    write!(
        out,
        "<li class=\"entry\" data-vm-entry=\"{id}\" data-vm-outcome=\"{}\" data-vm-time=\"{}\"><div class=\"entry-line\">{}<time datetime=\"{}\">{}</time>",
        escape(outcome.word()),
        escape(time),
        outcome_mark(outcome),
        escape(time),
        escape(&shown_time)
    ).ok();
    match entry.user.as_deref() {
        Some(user) => {
            write!(
                out,
                "<span>{}{}</span>",
                theme::icon(Icon::Person, "User"),
                filter_link(filters, "user", user)
            )
            .ok();
        }
        None => {
            write!(
                out,
                "<span>{}<span class=\"soft\">\u{2014}</span></span>",
                theme::icon(Icon::Person, "No User")
            )
            .ok();
        }
    }
    match entry.application.as_deref() {
        Some(application) => {
            let version = entry.version.map_or_else(String::new, |v| {
                format!(" <span class=\"soft\">v{v}</span>")
            });
            write!(
                out,
                "<span>{}{}{version}</span>",
                theme::icon(Icon::Window, "Application"),
                filter_link(filters, "application", application)
            )
            .ok();
        }
        None => {
            write!(
                out,
                "<span>{}<span class=\"soft\">\u{2014}</span></span>",
                theme::icon(Icon::Window, "No Application")
            )
            .ok();
        }
    }
    match entry.host.as_deref() {
        Some(host) => {
            // A fetch's entry shows where it went, where another shows its
            // Resource.
            write!(
                out,
                "<span>{icon}<a data-vm-filter=\"host\" href=\"{}\">\u{2192} {}</a></span>",
                escape(&filter_url(filters, "host", host)),
                escape(host),
                icon = theme::icon(Icon::Outbound, "Host")
            )
            .ok();
        }
        None => match entry.resource.as_deref() {
            Some(resource) => {
                // Its registered kind; a Storage operation tells its own when the
                // Resource is no longer registered.
                let kind = kinds.get(resource).copied().or_else(|| {
                    Some(entry.operation.as_str())
                        .filter(|operation| operation.starts_with("storage."))
                        .map(|_| "storage")
                });
                write!(
                    out,
                    "<span>{}{}</span>",
                    theme::icon(kind_icon(kind), "Resource"),
                    filter_link(filters, "resource", resource)
                )
                .ok();
            }
            None => {
                write!(out, "<span>{}own database</span>", Icon::Database.svg()).ok();
            }
        },
    }
    write!(
        out,
        "<span><code>{}</code></span>",
        escape(&entry.operation)
    )
    .ok();
    match (outcome, entry.reason.as_deref(), entry.error.as_deref()) {
        (Outcome::Refused, Some(reason), _) => {
            write!(
                out,
                "<span class=\"reason\"><code data-vm-reason>{}</code></span>",
                escape(reason)
            )
            .ok();
        }
        (Outcome::Failed, _, Some(error)) => {
            write!(
                out,
                "<span class=\"reason failed\"><code data-vm-error-code>{}</code></span>",
                escape(error)
            )
            .ok();
        }
        _ => {}
    }
    write!(
        out,
        "</div><details><summary>Details<span class=\"vh\"> of entry {id}</span></summary>"
    )
    .ok();
    if let Some(statement) = entry.statement.as_deref() {
        write!(out, "<pre class=\"statement\">{}</pre>", escape(statement)).ok();
    }
    out.push_str("<dl class=\"facts\">");
    write!(
        out,
        "<dt>Rows</dt><dd>{}</dd><dt>Duration</dt><dd>{}</dd>",
        entry
            .rows
            .map_or_else(|| "\u{2014}".to_owned(), |n| n.to_string()),
        entry
            .duration_ms
            .map_or_else(|| "\u{2014}".to_owned(), |n| format!("{n} ms"))
    )
    .ok();
    for (label, value) in [
        ("Request", entry.request.as_deref()),
        ("Transaction", entry.transaction.as_deref()),
        ("As", Some(entry.actor.word())),
    ] {
        let value = value.map_or_else(
            || "\u{2014}".to_owned(),
            |v| format!("<code>{}</code>", escape(v)),
        );
        write!(out, "<dt>{label}</dt><dd>{value}</dd>").ok();
    }
    write!(
        out,
        "<dt>Entry</dt><dd><code>{id}</code></dd></dl></details></li>"
    )
    .ok();
}

/// `GET /admin/installation`: what `GET /v1/installation` answers, and
/// with OIDC the connection as `GET /v1/oidc` answers it (never its
/// secret).
pub(crate) fn installation(
    viewer: &Viewer<'_>,
    domain: &str,
    sign_in: &str,
    address: Option<&str>,
    connection: Option<&Stored>,
) -> Answer {
    let mut main =
        String::from("<h1 class=\"page-title\">Installation</h1><dl class=\"facts big\">");
    write!(
        main,
        "<dt>Domain</dt><dd data-vm-domain><code>{}</code></dd>",
        escape(domain)
    )
    .ok();
    match sign_in {
        "oidc" => {
            write!(
                main,
                "<dt>Sign-in</dt><dd data-vm-sign-in=\"oidc\">OIDC, at <code>{}</code></dd>",
                escape(address.unwrap_or_default())
            ).ok();
        }
        "stand-in" => main.push_str(
            "<dt>Sign-in</dt><dd data-vm-sign-in=\"stand-in\">The stand-in, for tests and the local run: OIDC is not connected.</dd>",
        ),
        _ => main.push_str(
            "<dt>Sign-in</dt><dd data-vm-sign-in=\"none\">Nobody can sign in: OIDC is not connected.</dd>",
        ),
    }
    if let Some(connection) = connection {
        write!(
            main,
            "<dt>Issuer</dt><dd data-vm-issuer><code>{}</code></dd><dt>Administrators' Group</dt><dd data-vm-administrators-group>{}<code>{}</code></dd>",
            escape(&connection.issuer),
            Icon::Group.svg(),
            escape(&connection.administrators_group)
        ).ok();
    }
    main.push_str("</dl>");
    if let Some(connection) = connection {
        let by = if connection.connected_by == "setup-credential" {
            "the setup credential".to_owned()
        } else {
            format!(
                "<code class=\"id\">{}</code>",
                escape(&connection.connected_by)
            )
        };
        let scopes: Vec<String> = connection
            .scopes
            .iter()
            .map(|s| format!("<code>{}</code>", escape(s)))
            .collect();
        write!(
            main,
            "<details class=\"more\"><summary>The connection's details</summary><dl class=\"facts\">\
             <dt>Client id</dt><dd><code>{}</code></dd><dt>Groups claim</dt><dd><code>{}</code></dd>\
             <dt>Scopes</dt><dd>{}</dd><dt>Connected</dt><dd>on <time datetime=\"{}\">{}</time> by {by}</dd></dl></details>",
            escape(&connection.client_id),
            escape(&connection.groups_claim),
            scopes.join(" "),
            escape(&connection.connected_at),
            escape(&when(&connection.connected_at))
        ).ok();
    }
    write!(
        main,
        "<p class=\"lockline\">{}<span>The connection is changed with the command-line tool: <code class=\"cmd\">vibe admin connect-oidc</code>.</span></p>",
        Icon::Terminal.svg()
    ).ok();
    section_page(
        StatusCode::OK,
        viewer,
        Section::Installation,
        "Installation",
        &main,
    )
}

/// `GET /admin/outbound`: the outbound list, read only (blackbox/
/// CONTRACT.md, "Outbound calls: The Dashboard").
pub(crate) fn outbound(viewer: &Viewer<'_>, entries: &[crate::outbound::Kept]) -> Answer {
    let mut main = String::from("<h1 class=\"page-title\">Outbound</h1>");
    if entries.is_empty() {
        main.push_str(
            "<div class=\"empty\"><p class=\"first\">Nothing can be called yet: no host is listed, so nothing leaves an Application.</p>\
             <p>A Platform administrator allows a host with <code class=\"cmd\">vibe admin outbound add &lt;host&gt;</code>.</p></div>",
        );
    } else {
        main.push_str(
            "<p class=\"lead\">Applications may call these hosts, over https, on the port each one names (443 unless written). Read only: a Platform administrator changes the list from the command-line tool, with <code>vibe admin outbound add</code> and <code>vibe admin outbound remove</code>.</p>\
             <ul class=\"rows\" aria-label=\"Hosts\">",
        );
        for kept in entries {
            let host = escape(kept.host());
            let by = escape(kept.added_by());
            write!(
                main,
                "<li data-vm-outbound-host=\"{host}\"><span class=\"who-is\"><span class=\"lines\"><code class=\"name\">{host}</code>\
                 <span class=\"more\">added by <code class=\"id\">{by}</code> on <time datetime=\"{}\">{}</time></span></span></span></li>",
                escape(kept.added_at()),
                escape(&when(kept.added_at()))
            )
            .ok();
        }
        main.push_str("</ul>");
    }
    section_page(StatusCode::OK, viewer, Section::Outbound, "Outbound", &main)
}

/// `GET /admin/resources`: one page of every Resource as `GET
/// /v1/admin/resources` answers it, each with the first 200 of its Grants.
pub(crate) fn resources(
    viewer: &Viewer<'_>,
    read: &crate::api::AdminResourcesView,
    after: Option<&str>,
) -> Answer {
    let mut main = String::from("<h1 class=\"page-title\">Resources and Grants</h1>");
    if read.resources.is_empty() {
        if after.is_some() {
            main.push_str(
                "<div class=\"empty\"><p class=\"first\">There is no Resource after this place in the list.</p></div>",
            );
        } else {
            main.push_str(
                "<div class=\"empty\"><p class=\"first\">No Resource is registered yet.</p>\
                 <p>A Platform administrator registers one with <code>vibe admin resource register</code>.</p></div>",
            );
        }
    } else {
        main.push_str(
            "<p class=\"lead\">A Group's access is given, changed and revoked on a Resource's page; a Resource is registered with <code>vibe admin resource register</code>.</p><ul class=\"apps\">",
        );
        for view in &read.resources {
            resource_card(&mut main, view);
        }
        main.push_str("</ul>");
    }
    pager(
        &mut main,
        RESOURCES_PATH,
        after.is_some(),
        read.next.as_deref(),
    );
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
    let name = escape(name);
    section_page(
        StatusCode::NOT_FOUND,
        viewer,
        Section::Resources,
        "No such Resource",
        &format!(
            "<h1 class=\"page-title\">No such Resource</h1>\
             <p data-vm-error=\"not-found\" role=\"alert\">There is no Resource named <code>{name}</code>.</p>\
             <div class=\"actions\"><a class=\"btn primary\" data-vm-back href=\"{RESOURCES_PATH}\">{}Every Resource</a></div>",
            Icon::Back.svg()
        ),
    )
}

/// One Resource of the list: its name (the link to its page), its kind, its
/// description, whether it is usable and its first 200 Grants.
fn resource_card(out: &mut String, view: &AdminResourceView) {
    let name = escape(&view.name);
    let kind = view.kind.name();
    let unusable = view.problem.as_deref().map_or_else(String::new, |problem| {
        format!(" data-vm-unusable=\"{}\"", escape(problem))
    });
    let mark = if view.problem.is_some() {
        format!(
            "<span class=\"pill err\">{}Not usable</span>",
            Icon::Cross.svg()
        )
    } else {
        String::new()
    };
    write!(
        out,
        "<li><article class=\"card res-card\" data-vm-resource=\"{name}\" data-vm-kind=\"{kind}\"{unusable}><h2>{}<a class=\"name\" data-vm-details href=\"{RESOURCES_PATH}/{}\"><code>{name}</code></a>{mark}</h2>",
        kind_icon(Some(kind)).svg(),
        crate::percent::encode_segment(&view.name),
    ).ok();
    if !view.description.is_empty() {
        write!(out, "<p class=\"desc\">{}</p>", escape(&view.description)).ok();
    }
    if view.grants.is_empty() {
        out.push_str(
            "<p class=\"soft\">No Group holds a Grant on it, so nobody's request reaches it.</p>",
        );
    } else {
        out.push_str("<ul class=\"grants\" aria-label=\"Grants\">");
        for grant in &view.grants {
            write!(
                out,
                "<li data-vm-grant=\"{}\" data-vm-access=\"{}\">{}<span class=\"g\">{}</span> <span class=\"lv-pill\">{}</span></li>",
                escape(&grant.group),
                grant.access.word(),
                theme::icon(Icon::Group, "The Group"),
                escape(&grant.group),
                grant.access.word(),
            ).ok();
        }
        out.push_str("</ul>");
        if view.grants_more > 0 {
            write!(
                out,
                "<p class=\"soft\" data-vm-grants-more=\"{}\">And {} more: the Resource's page has them all.</p>",
                view.grants_more, view.grants_more
            ).ok();
        }
    }
    write!(
        out,
        "<details class=\"more\"><summary>Details<span class=\"vh\"> of {name}</span></summary><dl class=\"facts\">\
         <dt>Owner</dt><dd data-vm-owner>{}</dd><dt>Ask</dt><dd data-vm-contact>{}</dd><dt>Kind</dt><dd>{}</dd>\
         <dt>Registered</dt><dd>by <code class=\"id\">{}</code> on <time datetime=\"{}\">{}</time></dd></dl>\
         <a data-vm-operation-log href=\"/admin/operation-log?resource={}\">{}Its Operation log</a></details></article></li>",
        escape(&view.owner),
        escape(&view.contact),
        kind_words(Some(kind)),
        escape(&view.created_by),
        escape(&view.created_at),
        escape(&when(&view.created_at)),
        theme::query_value(&view.name),
        Icon::Log.svg()
    ).ok();
}

/// The fields of the form that sets a Grant, as the page shows them again
/// after a field was not taken: what was typed, and the errors beside the
/// fields.
#[derive(Default)]
pub(crate) struct GrantForm {
    pub(crate) group: String,
    pub(crate) access: Option<String>,
    pub(crate) group_error: Option<String>,
    pub(crate) access_error: Option<String>,
}

/// `GET /admin/resources/<name>`: the Resource, every Grant of it and the
/// form that sets one.
pub(crate) fn resource_page(
    viewer: &Viewer<'_>,
    read: &crate::api::AdminResourcePage,
    status: StatusCode,
    notice: Option<(&str, &str)>,
    form: &GrantForm,
) -> Answer {
    let name = escape(&read.name);
    let kind = read.kind.name();
    let mut main = format!("<h1 class=\"page-title\">{name}</h1>");
    if let Some((changed, group)) = notice {
        main.push_str(&notice_html(changed, group));
    }
    write!(
        main,
        "<article class=\"card res-card\" data-vm-resource=\"{name}\" data-vm-kind=\"{kind}\">"
    )
    .ok();
    write!(main, "<p class=\"over\">{}</p>", kind_words(Some(kind))).ok();
    if !read.description.is_empty() {
        write!(main, "<p class=\"desc\">{}</p>", escape(&read.description)).ok();
    }
    if let Some(problem) = read.problem {
        main.push_str(&theme::notice(
            Mark::Error,
            &format!("data-vm-unusable=\"{}\"", escape(problem)),
            &unusable_words(problem, &read.name),
        ));
    }
    main.push_str("</article>");

    // Its Grants.
    main.push_str("<section class=\"section\"><h2 id=\"grants-heading\">Grants</h2>");
    if read.grants.is_empty() {
        main.push_str(
            "<p data-vm-empty>No Group holds a Grant on this Resource, so nobody's request reaches it.</p>",
        );
    } else {
        main.push_str("<ul class=\"rows grants-list\" aria-labelledby=\"grants-heading\">");
        for grant in &read.grants {
            write!(main, "{}", grant_row(&read.name, grant)).ok();
        }
        main.push_str("</ul>");
    }
    if read.grants_more > 0 {
        write!(
            main,
            "<p class=\"soft\" data-vm-grants-more=\"{}\">And {} more: <code>vibe admin revoke</code> takes one by its Group's name.</p>",
            read.grants_more, read.grants_more
        )
        .ok();
    }
    main.push_str("</section>");

    // The form that sets one: no heading (the form is named for a screen
    // reader), the same gap between groups as above.
    main.push_str("<div class=\"section\">");
    main.push_str(&grant_form(&read.name, read.kind.name(), form));
    main.push_str("</div>");

    // One step away.
    main.push_str(&resource_details(read));
    main.push_str(&format!(
        "<div class=\"actions\"><a class=\"btn quiet back\" data-vm-back href=\"{RESOURCES_PATH}\">{}Back to the Resources</a></div>",
        Icon::Back.svg()
    ));
    section_page(status, viewer, Section::Resources, &name, &main)
}

/// One Grant of a Resource's page: the Group, its level, who set it and
/// when (or "not recorded"), and the link that confirms its revoke.
fn grant_row(resource_name: &str, grant: &crate::resources::GrantEntry) -> String {
    let group = escape(&grant.group);
    let access = level_name(grant.level);
    let (attributes, who) = match (&grant.granted_by, &grant.granted_at) {
        (Some(by), Some(at)) => (
            format!(
                " data-vm-granted-by=\"{}\" data-vm-granted-at=\"{}\"",
                escape(by),
                escape(at)
            ),
            format!(
                "set by <code class=\"id\">{}</code> on <time datetime=\"{}\">{}</time>",
                escape(by),
                escape(at),
                escape(&when(at))
            ),
        ),
        _ => (String::new(), "not recorded".to_owned()),
    };
    format!(
        "<li class=\"grant-row\" data-vm-grant=\"{group}\" data-vm-access=\"{access}\"{attributes}><span class=\"grant-name\">{}<span class=\"g\">{group}</span></span><span class=\"lv-pill\">{access}</span><span class=\"grant-who\">{who}</span><a class=\"btn quiet danger\" data-vm-revoke href=\"{RESOURCES_PATH}/{}/revoke?group={}\" aria-label=\"Revoke {group}\">{}<span>Revoke</span></a></li>",
        theme::icon(Icon::Group, "The Group"),
        crate::percent::encode_segment(resource_name),
        crate::percent::encode_segment(&grant.group),
        Icon::Cross.svg(),
    )
}

/// The form that sets a Grant on a Resource.
fn grant_form(resource_name: &str, kind: &str, form: &GrantForm) -> String {
    let segment = theme::path_segment(resource_name);
    let levels: &[(&str, &str)] = if kind == "storage" {
        &[("read", "Read"), ("write", "Write")]
    } else {
        &[
            ("structure", "Structure"),
            ("read", "Read"),
            ("write", "Write"),
        ]
    };
    let mut options = String::new();
    for (value, words) in levels {
        let selected = if form.access.as_deref() == Some(*value) {
            " selected"
        } else {
            ""
        };
        write!(
            options,
            "<option value=\"{value}\"{selected}>{words}</option>"
        )
        .ok();
    }
    let group_error = form
        .group_error
        .as_ref()
        .map_or_else(String::new, |words| field_error("group", words));
    let access_error = form
        .access_error
        .as_ref()
        .map_or_else(String::new, |words| field_error("access", words));
    format!(
        "<form class=\"card\" data-vm-form=\"grant\" aria-label=\"Access for a Group\" method=\"post\" action=\"{RESOURCES_PATH}/{segment}/grants\">\
         <div class=\"field\"><label for=\"group\">Group</label>\
         <p class=\"help\" id=\"group-help\">Written exactly as the company's directory names it.</p>\
         <div class=\"control\"><input id=\"group\" type=\"text\" name=\"group\" value=\"{}\" autocomplete=\"off\" spellcheck=\"false\" aria-describedby=\"group-help{}\"{}></div>{group_error}</div>\
         <div class=\"field\"><label for=\"access\">Access</label>\
         <div class=\"control\"><select id=\"access\" name=\"access\" aria-describedby=\"access-help{}\"{}>{options}</select>{CHEVRON}</div>\
         {access_error}</div>\
         <p class=\"help\" id=\"access-help\">Giving a Group that holds a Grant another level changes it. A Grant holds at once in every Application.</p>\
         <div class=\"form-actions\"><button type=\"submit\" class=\"primary\">Set access</button></div></form>",
        escape(&form.group),
        if form.group_error.is_some() {
            " group-error"
        } else {
            ""
        },
        if form.group_error.is_some() {
            " aria-invalid=\"true\""
        } else {
            ""
        },
        if form.access_error.is_some() {
            " access-error"
        } else {
            ""
        },
        if form.access_error.is_some() {
            " aria-invalid=\"true\""
        } else {
            ""
        },
    )
}

fn field_error(field: &str, words: &str) -> String {
    format!(
        "<p class=\"field-error\" id=\"{field}-error\" data-vm-field-error=\"{field}\">{}<span>{}</span></p>",
        Icon::Cross.svg(),
        escape(words)
    )
}

/// What is wrong with a Resource that is not usable, in words for a person,
/// and what puts it right.
fn unusable_words(problem: &str, name: &str) -> String {
    match problem {
        "no-secret-key" => "Not usable: the program was started without its key. Start it with VIBE_SECRET_KEY and the Resource is served.".to_owned(),
        "does-not-open" | "not-sealed" => format!(
            "Not usable: its logins cannot be read. Supply them again with <code>vibe admin resource logins {}</code>.",
            escape(name)
        ),
        other => format!(
            "Not usable: the directory cannot be used ({}). Fix the directory beneath the storage root.",
            escape(other)
        ),
    }
}

/// One step away on a Resource's page: its owner, whom to ask, its
/// registration, its logins or its location, and its Operation log.
fn resource_details(read: &crate::api::AdminResourcePage) -> String {
    let mut facts = format!(
        "<dt>Owner</dt><dd data-vm-owner>{}</dd><dt>Ask</dt><dd data-vm-contact>{}</dd>\
         <dt>Registered</dt><dd>by <code class=\"id\">{}</code> on <time datetime=\"{}\">{}</time></dd>",
        escape(&read.owner),
        escape(&read.contact),
        escape(&read.created_by),
        escape(&read.created_at),
        escape(&when(&read.created_at)),
    );
    if let Some(logins) = &read.logins {
        let mut held = String::new();
        for (login, has) in [
            ("read", logins.read),
            ("write", logins.write),
            ("structure", logins.structure),
        ] {
            if has {
                write!(
                    held,
                    "<span class=\"pill\" data-vm-login=\"{login}\">{login}</span> "
                )
                .ok();
            }
        }
        write!(facts, "<dt>Logins</dt><dd>{}</dd>", held.trim_end()).ok();
    }
    if let Some(location) = &read.location {
        write!(
            facts,
            "<dt>Location</dt><dd data-vm-location>{}</dd>",
            escape(&location.directory)
        )
        .ok();
    }
    format!(
        "<details class=\"more page-details\"><summary>Details</summary><dl class=\"facts big\">{facts}</dl>\
         <a data-vm-operation-log href=\"/admin/operation-log?resource={}\">{}Its Operation log</a></details>",
        theme::query_value(&read.name),
        Icon::Log.svg()
    )
}

/// The notice of `?changed=` on a Resource's page.
fn notice_html(changed: &str, group: &str) -> String {
    let group = escape(group);
    let (attributes, words) = match changed {
        "granted" => (
            "data-vm-notice=\"granted\" role=\"status\"",
            format!("The Group <code>{group}</code> was given access."),
        ),
        "changed" => (
            "data-vm-notice=\"changed\" role=\"status\"",
            format!("The Group <code>{group}</code>'s access was changed."),
        ),
        "revoked" => (
            "data-vm-notice=\"revoked\" role=\"status\"",
            format!("The Group <code>{group}</code>'s access was revoked."),
        ),
        _ => (
            "data-vm-notice=\"nothing\" role=\"status\"",
            format!("The Group <code>{group}</code> already held it: nothing changed."),
        ),
    };
    theme::notice(Mark::Info, attributes, &words)
}

/// The page that confirms revoking `group`'s Grant: its level and what a
/// revoke does; of a Group that holds none, that, with no form.
pub(crate) fn confirm_revoke(
    viewer: &Viewer<'_>,
    read: &crate::api::AdminResourcePage,
    group: &str,
    held: Option<&crate::resources::GrantEntry>,
) -> Answer {
    let name = escape(&read.name);
    let segment = theme::path_segment(&read.name);
    let group = escape(group);
    let title = format!("Revoke {group} on {name}");
    let main = match held {
        Some(grant) => {
            let level = level_name(grant.level);
            format!(
                "<div class=\"confirm\" data-vm-confirm=\"{name}\" data-vm-group=\"{group}\">\
                 {}\
                 <p class=\"lead\">The Group <code>{group}</code> holds <b>{level}</b> on <code>{name}</code>. From the moment you confirm, every Application stops reaching the Resource for the Group's members, unless another of their Groups holds a Grant. A statement or a file being sent then finishes. Nothing of the Resource is deleted; giving the Grant again restores it.</p>\
                 <div class=\"actions\"><form data-vm-form=\"revoke\" method=\"post\" action=\"{RESOURCES_PATH}/{segment}/revoke\"><input type=\"hidden\" name=\"group\" value=\"{group}\"><button type=\"submit\" class=\"danger-fill\">{}Revoke {group}</button></form>\
                 <a class=\"btn quiet\" data-vm-back href=\"{RESOURCES_PATH}/{segment}\">Keep the Grant</a></div></div>",
                theme::state_title(
                    Mark::Warn,
                    Icon::Stop,
                    &format!("Revoke {group} on {name}?")
                ),
                Icon::Stop.svg()
            )
        }
        None => format!(
            "<div class=\"confirm\" data-vm-confirm=\"{name}\" data-vm-group=\"{group}\">\
             {}\
             <p class=\"lead\">The Group <code>{group}</code> holds no Grant on <code>{name}</code>, so there is nothing to revoke.</p>\
             <div class=\"actions\"><a class=\"btn quiet\" data-vm-back href=\"{RESOURCES_PATH}/{segment}\">Back to {name}</a></div></div>",
            theme::state_title(
                Mark::Info,
                Icon::Unknown,
                &format!("Revoke {group} on {name}?")
            )
        ),
    };
    pages::page(StatusCode::OK, viewer, &title, Layout::Card, &main)
}

/// The card of a setting or a revoke that did not go through: a state
/// title (also the page's title), `paragraph` (HTML, with the error's
/// `reason`) and the way back to the Resource's page. `name` is raw.
fn write_card(
    viewer: &Viewer<'_>,
    status: StatusCode,
    state: (Mark, Icon, &str),
    reason: &str,
    paragraph: &str,
    name: &str,
) -> Answer {
    let segment = theme::path_segment(name);
    let name = escape(name);
    let (mark, icon, title) = state;
    let main = format!(
        "{}<p data-vm-error=\"{reason}\" role=\"alert\">{paragraph}</p>\
         <div class=\"actions\"><a class=\"btn primary\" data-vm-back href=\"{RESOURCES_PATH}/{segment}\">{}<span class=\"vh\">Back to </span>{name}</a></div>",
        theme::state_title(mark, icon, title),
        Icon::Back.svg()
    );
    pages::page(status, viewer, title, Layout::Card, &main)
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
        (Mark::Error, Icon::Cross, "Not changed"),
        reason,
        &escape(words),
        name,
    )
}

/// A setting or a revoke that waited out another change of the Resource:
/// nothing was sent, so nothing can have changed.
pub(crate) fn resource_busy(viewer: &Viewer<'_>, name: &str) -> Answer {
    write_card(
        viewer,
        StatusCode::SERVICE_UNAVAILABLE,
        (Mark::Warn, Icon::Later, "Try again shortly"),
        "unavailable",
        "Another change of this Resource is running now: nothing was changed. Try again shortly.",
        name,
    )
}

/// A setting or a revoke on a Resource whose Grants the program is still
/// finding out: nothing was sent, so nothing can have changed.
pub(crate) fn resource_finding_out(viewer: &Viewer<'_>, name: &str) -> Answer {
    let escaped = escape(name);
    write_card(
        viewer,
        StatusCode::SERVICE_UNAVAILABLE,
        (Mark::Warn, Icon::Later, "Try again shortly"),
        "unavailable",
        &format!(
            "The platform is finding out the Grants on the Resource <code>{escaped}</code> after a change whose answer was lost: nothing was changed. Try again shortly."
        ),
        name,
    )
}

/// A setting or a revoke whose answer was lost: it cannot be told whether
/// it was made; the Resource's page says what holds once found out.
pub(crate) fn write_unavailable(viewer: &Viewer<'_>, name: &str) -> Answer {
    write_card(
        viewer,
        StatusCode::SERVICE_UNAVAILABLE,
        (Mark::Error, Icon::Later, "Try again shortly"),
        "unavailable",
        "The platform cannot tell yet whether this change was made. Look at the Resource's page again shortly: it says what holds once the program has found out.",
        name,
    )
}

/// `400` of the page that confirms a revoke: no Group, one twice, or one
/// that is none.
pub(crate) fn revoke_malformed(viewer: &Viewer<'_>, name: &str) -> Answer {
    write_card(
        viewer,
        StatusCode::BAD_REQUEST,
        (Mark::Error, Icon::Cross, "Not changed"),
        "malformed",
        "This address does not name the Group whose Grant is revoked: give one Group, 1 to 256 bytes of UTF-8 without a control character.",
        name,
    )
}

/// `503` while the Grants on a Resource cannot be told: no Grant on a
/// guess.
pub(crate) fn grants_unknown(viewer: &Viewer<'_>, resource: &str) -> Answer {
    section_page(
        StatusCode::SERVICE_UNAVAILABLE,
        viewer,
        Section::Resources,
        "Resources and Grants",
        &format!(
            "<h1 class=\"page-title\">Resources and Grants</h1>{}",
            theme::notice(
                Mark::Warn,
                "data-vm-error=\"unavailable\" role=\"alert\"",
                &format!(
                    "The platform is finding out the Grants on the Resource <code>{}</code>: try again shortly.",
                    escape(resource)
                )
            )
        ),
    )
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;
    use crate::api::AdminResourcesView;
    use crate::user::User;
    use serde_json::json;

    fn application_declaring(declared: serde_json::Value) -> AdminApplication {
        AdminApplication {
            name: "shop".to_owned(),
            description: None,
            created_by: "u".to_owned(),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            serving_version: Some(1),
            latest_version: Some(1),
            declared_access: Some(declared),
            contributors: Vec::new(),
            everyone: false,
            groups: 0,
            people: 0,
            disabled: None,
            usage_from: "2026-01-01".to_owned(),
            requests: 0,
            users: 0,
        }
    }

    fn card_html(application: &AdminApplication) -> String {
        let mut out = String::new();
        let declared = application
            .declared_access
            .as_ref()
            .map(crate::registry::DeclaredAccess::stored);
        admin_card(&mut out, application, declared.as_ref(), 0, false);
        out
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

    fn odd_viewer(user: &User) -> Viewer<'_> {
        Viewer {
            user,
            name: None,
            sign_out: None,
            admin: true,
        }
    }

    #[tokio::test]
    async fn confirm_disable_encodes_the_name_in_its_links() {
        let user = administrator();
        let mut odd = application_declaring(json!({}));
        odd.name = ODD.to_owned();
        let (_, html) = html_of(confirm_disable(&odd_viewer(&user), &odd)).await;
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
        let form = GrantForm {
            group: String::new(),
            access: None,
            group_error: None,
            access_error: None,
        };
        let html = grant_form(ODD, "postgres", &form);
        assert!(
            html.contains("/admin/resources/a%20b%2F%22%3Cc/grants"),
            "{html}"
        );
        assert!(!html.contains(ODD), "{html}");
        assert!(!html.contains("\"<c"), "{html}");
    }

    #[tokio::test]
    async fn confirm_revoke_encodes_the_name_in_its_links() {
        let user = administrator();
        let page = crate::api::AdminResourcePage {
            name: ODD.to_owned(),
            kind: crate::resources::ResourceKind::Postgres,
            description: String::new(),
            owner: String::new(),
            contact: String::new(),
            created_by: String::new(),
            created_at: String::new(),
            usable: true,
            problem: None,
            logins: None,
            location: None,
            grants: Vec::new(),
            grants_more: 0,
        };
        let held = crate::resources::GrantEntry {
            group: "staff".to_owned(),
            level: authz::AccessLevel::Read,
            granted_by: None,
            granted_at: None,
        };
        for held in [Some(&held), None] {
            let (_, html) = html_of(confirm_revoke(&odd_viewer(&user), &page, "staff", held)).await;
            assert!(html.contains("a%20b%2F%22%3Cc"), "{html}");
            assert!(html.contains("a b/&quot;&lt;c"), "{html}");
            assert!(!html.contains(ODD), "{html}");
            assert!(!html.contains("\"<c"), "{html}");
        }
    }

    #[tokio::test]
    async fn the_card_of_a_setting_that_did_not_go_through_encodes_the_name() {
        let user = administrator();
        let (_, html) = html_of(resource_busy(&odd_viewer(&user), ODD)).await;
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
            Icon::Back.svg()
        )
    }

    fn next_page(path: &str, after: &str) -> String {
        format!(
            "<a class=\"btn next\" data-vm-next href=\"{path}?after={after}\">Next page{}</a>",
            Icon::Forward.svg()
        )
    }

    /// What the pager of a list at `path` is for each of the four ways a
    /// page can have a place before it and a place after it.
    fn expected_pagers(path: &str) -> [Option<String>; 4] {
        let wrap = |inside: String| {
            Some(format!(
                "<nav class=\"pages\" aria-label=\"Pages\">{inside}</nav>"
            ))
        };
        [
            None,
            wrap(first_page(path)),
            wrap(next_page(path, "b+c%26d%C3%A9")),
            wrap(format!(
                "{}{}",
                first_page(path),
                next_page(path, "b+c%26d%C3%A9")
            )),
        ]
    }

    const NEXT: &str = "b c&d\u{e9}";

    fn administrator() -> User {
        User {
            id: "ada".into(),
            groups: vec![],
        }
    }

    #[tokio::test]
    async fn the_pager_of_the_applications_is_unchanged() {
        let user = administrator();
        let viewer = Viewer {
            user: &user,
            name: None,
            sign_out: None,
            admin: true,
        };
        let expected = expected_pagers("/admin/applications");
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
            admin: true,
        };
        let expected = expected_pagers("/admin/resources");
        let cases = [
            (None, None),
            (Some("a"), None),
            (None, Some(NEXT)),
            (Some("a"), Some(NEXT)),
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
            admin: true,
        };
        let said = |title: &str, path: &str, what: &str| {
            format!(
                "<h1 class=\"page-title\">{title}</h1>{}\
                 <nav class=\"pages\" aria-label=\"Pages\"><a class=\"btn\" data-vm-first href=\"{path}\">{}The first page</a></nav>",
                theme::notice(
                    Mark::Error,
                    "data-vm-error=\"malformed\" role=\"alert\"",
                    &format!(
                        "This address does not name a place in the list: it names no {what} that could be."
                    )
                ),
                Icon::Back.svg()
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
        let mut html = String::new();
        super::entry_html(&mut html, &[], &refused(), &kinds);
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
        let mut html = String::new();
        super::entry_html(&mut html, &[], &failed(), &kinds);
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
        let mark = super::outcome_mark(Outcome::Unfinished);
        assert!(
            mark.contains("Unfinished") && mark.contains("mark unfinished"),
            "{mark}"
        );
        let mut entry = failed();
        entry.outcome = Outcome::Unfinished;
        entry.actor = Actor::Platform;
        let mut html = String::new();
        super::entry_html(&mut html, &[], &entry, &BTreeMap::new());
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
        let escaped = "a&lt;script&gt;b&quot;c&amp;d&#39;e";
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
            let mut html = String::new();
            super::entry_html(&mut html, &[], &entry, &BTreeMap::new());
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
        let mut html = String::new();
        super::entry_html(&mut html, &[], &entry, &BTreeMap::new());
        assert!(
            !html.contains("<script>") && !html.contains(hostile),
            "{html}"
        );
    }
}
