//! What `vibe dev` answers by itself (blackbox/CONTRACT.md, "Which requests
//! it serves", "Choosing the test User", "The project as it is now"): its
//! pages, its redirects, its refusals.
//!
//! **Every answer** carries `cache-control: no-store`,
//! `x-content-type-options: nosniff` and a `content-security-policy` that
//! lets a page run no script, load nothing and be shown inside no other
//! page (`theme::OWN_POLICY`). A page has no script.
//! Everything of the project's or the Builder's on a page (an id, a name,
//! a message) is escaped by `maud`, which builds every page (ADR 0034, rule 26),
//! in text and in attributes alike; a `Location` holds only bytes from `!` to `~`; what is
//! percent-encoded keeps only letters, digits, `-`, `.`, `_` and `~` (and
//! `/` in a path). A page is dressed by the one theme (crate::theme).

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue, LOCATION, SET_COOKIE,
    X_CONTENT_TYPE_OPTIONS,
};
use hyper::{Response, StatusCode};

use super::super::test_users::{TestUser, TestUsersFile};
use super::super::wire::Rest;
use super::standins::PulledName;
use crate::answer::ErrorWords;
use crate::registry::ApplicationName;
use crate::resource_name::ResourceName;
use crate::resources::{Group, ResourceKind};
use crate::theme::{self, Icon, Layout, Mark, NoticeAttrs, Place, Role};
use authz::AccessLevel;
use maud::{Markup, html};

use crate::query::Field;

/// The cookie that holds the chosen test User.
pub(super) const COOKIE: &str = "vm_test_user";

/// The page that chooses the test User.
pub(super) const CHOOSER: &str = super::path::LocalPath::Chooser.word();

/// The fields of a form (`application/x-www-form-urlencoded`) or a query.
pub(super) fn form_fields(text: &str) -> Vec<Field> {
    text.split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some(Field {
                name: crate::percent::decode_with(name, crate::percent::Plus::Space)?,
                value: crate::percent::decode_with(value, crate::percent::Plus::Space)?,
            })
        })
        .collect()
}

/// `next` when the browser may be sent there: a path of this address,
/// beginning with one `/` and not `//` or `/\`, of bytes from `!` to `~`;
/// else `/`.
pub(super) fn local_path(next: Option<&str>) -> String {
    match next {
        Some(next)
            if next.starts_with('/')
                && !next.starts_with("//")
                && !next.starts_with("/\\")
                && next.bytes().all(|b| (0x21..=0x7e).contains(&b)) =>
        {
            next.to_owned()
        }
        _ => "/".to_owned(),
    }
}

/// An answer of the local run's own, with its headers.
fn own(status: StatusCode, content_type: &'static str, body: String) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(theme::OWN_POLICY),
    );
    response
}

/// A whole page: `title` (the platform's own text), `heading` (its one
/// `<h1>`) and `body`, as one card or, with `layout`, in a column.
fn page(
    status: StatusCode,
    title: &str,
    heading: &Markup,
    layout: Layout,
    body: &Markup,
) -> Response<Full<Bytes>> {
    own(
        status,
        "text/html; charset=utf-8",
        theme::page(
            title,
            Place::LocalRun,
            layout,
            &html! { (heading) "\n" (body) },
        )
        .into_string(),
    )
}

/// `text/plain`.
pub(super) fn plain(status: StatusCode, text: String) -> Response<Full<Bytes>> {
    own(status, "text/plain; charset=utf-8", text)
}

/// `200`, `application/json`: what a command of the tool's prints.
pub(super) fn json(body: String) -> Response<Full<Bytes>> {
    own(StatusCode::OK, "application/json", body)
}

/// A redirect to `location`, which holds only bytes from `!` to `~`.
pub(super) fn redirect(status: StatusCode, location: &str) -> Response<Full<Bytes>> {
    let mut response = own(status, "text/plain; charset=utf-8", String::new());
    let value = HeaderValue::from_str(location).unwrap_or_else(|_| HeaderValue::from_static("/"));
    response.headers_mut().insert(LOCATION, value);
    response
}

/// `303` to `location`, choosing the test User `id`.
pub(super) fn chosen(location: &str, id: &str) -> Response<Full<Bytes>> {
    let mut response = redirect(StatusCode::SEE_OTHER, location);
    let cookie = format!(
        "{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax",
        crate::percent::encode_segment(id)
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(SET_COOKIE, value);
    }
    response
}

/// `404`: the same answer for every path under `/_vm/` that is nothing,
/// and for a control request without the secret.
pub(super) fn not_found() -> Response<Full<Bytes>> {
    page(
        StatusCode::NOT_FOUND,
        "Not found",
        &theme::state_title(Mark::Info, Icon::Unknown, "No such page"),
        Layout::Card,
        &html! {
            p { "The local run's page is " a href=(CHOOSER) { (CHOOSER) } ", where the test User is chosen." }
        },
    )
}

/// `421`: a `Host` that is not the Application's.
pub(super) fn misdirected(address: &str) -> Response<Full<Bytes>> {
    page(
        StatusCode::MISDIRECTED_REQUEST,
        "Not this address",
        &theme::state_title(Mark::Info, Icon::Unknown, "Not this address"),
        Layout::Card,
        &html! {
            p { "The local run answers only at the Application's own address: " a href=(address) { (address) } ". Nothing was done." }
        },
    )
}

/// `405` for a method the page does not take.
pub(super) fn method_not_allowed() -> Response<Full<Bytes>> {
    let mut response = page(
        StatusCode::METHOD_NOT_ALLOWED,
        "Method not allowed",
        &theme::state_title(Mark::Info, Icon::Unknown, "Method not allowed"),
        Layout::Card,
        &html! { p { "This page takes GET and POST." } },
    );
    response.headers_mut().insert(
        hyper::header::ALLOW,
        HeaderValue::from_static("GET, HEAD, POST"),
    );
    response
}

/// `403`: a choice posted from another site's page.
pub(super) fn other_origin() -> Response<Full<Bytes>> {
    page(
        StatusCode::FORBIDDEN,
        "Not from this address",
        &theme::state_title(Mark::Error, Icon::Cross, "Not from this address"),
        Layout::Card,
        &html! { p { "A test User is chosen only from the local run's own page. Nothing was chosen." } },
    )
}

/// `401`, `text/plain`: no test User is chosen.
pub(super) fn no_user(address: &str) -> Response<Full<Bytes>> {
    plain(
        StatusCode::UNAUTHORIZED,
        format!(
            "No test User is chosen, so the Application was not given the request. Choose one at {address}_vm/test-user, or send the header Cookie: {COOKIE}=<id> with the id of a test User of vibe.dev.json.\n"
        ),
    )
}

/// `503`: the local run could not take the request now.
pub(super) fn unavailable(why: &str) -> Response<Full<Bytes>> {
    page(
        StatusCode::SERVICE_UNAVAILABLE,
        "Not now",
        &theme::state_title(Mark::Warn, Icon::Later, "Not now"),
        Layout::Card,
        &html! { p { (why) } },
    )
}

/// `500`: the project as it is now does not build (or its test Users, its
/// migrations or its test rows fail): the reason and the message the
/// command gives. The reason and the other facts of the failure are a
/// list of name and value under the title, the message after them.
pub(super) fn failed(error: Option<&ErrorWords<Rest>>) -> Response<Full<Bytes>> {
    let reason = error.map_or("failed", |error| error.reason.as_str());
    let message = error.map_or("", |error| error.message.as_str());
    let extras: Vec<(&str, String)> = error
        .iter()
        .flat_map(|error| &error.extras)
        .filter_map(|(name, value)| Some((name.as_str(), value.to::<String>().ok()?)))
        .collect();
    let body = html! {
        dl.facts {
            dt { "Reason" }
            dd { code { (reason) } }
            @for (name, value) in &extras {
                dt { (name) }
                dd { code { (value) } }
            }
        }
        "\n"
        pre.message { (message) }
        "\n"
        p.lead { "Every request is answered with this page until the project is corrected; the first request after a change tries again." }
    };
    page(
        StatusCode::INTERNAL_SERVER_ERROR,
        "The project does not build",
        &theme::state_title(Mark::Error, Icon::Cross, "The project does not build"),
        Layout::Column,
        &body,
    )
}

/// The access the Grants of `file` give `user` on `resource`, of `kind`:
/// the highest of its Groups', or `none`. A Grant at `structure` holds
/// nothing on a Storage Resource (blackbox/CONTRACT.md, "Storage: The local
/// loop").
fn access(
    file: &TestUsersFile,
    user: &TestUser,
    resource: &ResourceName,
    kind: ResourceKind,
) -> &'static str {
    let best = file
        .grants
        .iter()
        .filter(|g| g.resource == *resource && user.groups.contains(&g.group))
        .map(|g| g.access)
        .max();
    match best {
        Some(AccessLevel::Structure) if kind == ResourceKind::Storage => "none",
        Some(level) => level.word(),
        None => "none",
    }
}

/// What the chooser says of what happened, above the list.
pub(super) enum Said<'a> {
    Nothing,
    NotInFile(&'a str),
}

pub(super) struct Choices {
    pub version: u64,
    pub file: TestUsersFile,
    pub pulled: Vec<PulledName>,
}

/// The page that chooses the test User of `application`: every User of
/// `file`, each with its id, its name and email when it has them, its
/// Groups, its access on each pulled Resource of `pulled` (with the kind
/// the Manifest declares), and a button; `chosen` marked by its card's edge
/// and a check.
pub(super) fn chooser(
    status: StatusCode,
    application: &ApplicationName,
    choices: &Choices,
    chosen: Option<&str>,
    next: &str,
    said: &Said<'_>,
) -> Response<Full<Bytes>> {
    let Choices {
        version,
        file,
        pulled,
    } = choices;
    let body = html! {
        @if let Said::NotInFile(id) = said {
            (theme::notice(
                Mark::Error,
                NoticeAttrs {
                    role: Some(Role::Alert),
                    ..NoticeAttrs::default()
                },
                html! { code { (id) } " is not a test User of vibe.dev.json: choose one of those below." },
            ))
        }
        p.lead {
            code { (application) } " · local Version " (version)
            br;
            "Bookmark " a href=(CHOOSER) { (CHOOSER) } " to switch test Users later."
        }
        "\n"
        ul.users {
            "\n"
            @for user in &file.users {
                @let is_chosen = chosen == Some(user.id.as_str());
                @let name = user.display_name.as_deref();
                @let shown = name.unwrap_or(user.id.as_str());
                // The form holds the whole card, its hidden `user` first: one
                // button for each User, and everything said of them inside it.
                li.card {
                    form method="post" action=(CHOOSER) {
                        input type="hidden" name="user" value=(user.id);
                        input type="hidden" name="next" value=(next);
                        div.text {
                            div.user-head {
                                span.name { (shown) }
                                @if is_chosen {
                                    span.pill.on {
                                        (Icon::Check.svg())
                                        "Chosen"
                                    }
                                }
                            }
                            @if user.email.is_some() || name.is_some() {
                                p.ident {
                                    @if let Some(email) = &user.email { (email) }
                                    @if name.is_some() { code.id { (user.id) } }
                                }
                            }
                            ul.tags {
                                li {
                                    (theme::icon(Icon::Group, "Groups:"))
                                    @if user.groups.is_empty() {
                                        "no Group"
                                    } @else {
                                        (user.groups.iter().map(Group::as_str).collect::<Vec<_>>().join(", "))
                                    }
                                }
                                @for each in pulled {
                                    li { code { (each.resource) } " " (access(file, user, &each.resource, each.kind)) }
                                }
                            }
                        }
                        button type="submit" {
                            // The contract promises one button for each User,
                            // the chosen one included: there it goes on as
                            // them, it does not choose.
                            (if is_chosen { "Go on as this User" } else { "Be this User" })
                            span.vh { " " (shown) }
                        }
                    }
                }
                "\n"
            }
        }
        "\n"
    };
    page(
        status,
        "Choose the test User",
        &html! { h1 { "Choose the test User" } },
        Layout::Column,
        &body,
    )
}
