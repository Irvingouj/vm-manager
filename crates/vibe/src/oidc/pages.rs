//! The platform's own answers on the way through sign-in: its pages (a
//! sign-in that failed, the sign-out page and its answer, an unknown
//! Application), its plain refusals and its redirects.
//!
//! **Every answer** carries `cache-control: no-store`,
//! `x-content-type-options: nosniff`, `referrer-policy: same-origin` (no
//! address of the platform's is told to another origin, and a form is sent
//! with the page's real origin) and a `content-security-policy` that lets
//! a page run no script, load nothing and be shown inside no other page
//! (`theme::OWN_POLICY`): `theme::own_headers`, which Ingress's own plain answers and
//! the Dashboard's pages (crate::dashboard) carry too. A page has no
//! script. Everything on a page that is not the platform's own text (an
//! Application's name, an address, a code of the provider's) is escaped by
//! `maud`, which builds every page (ADR 0034, rule 26). Nothing of a token, a code or a secret is ever on a
//! page. A page is dressed by the one theme (crate::theme): a card that
//! says one thing, under a header that links nowhere, so that the links a
//! page has are exactly those said here.

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue, LOCATION, RETRY_AFTER, SET_COOKIE,
};
use hyper::{Response, StatusCode};

use maud::{Markup, html};

use super::path::OidcPattern;
use crate::registry::ApplicationName;
use crate::theme::{self, Icon, Layout, Mark, NoticeAttrs, Place, Role};

/// What the page of a sign-in of the tool with a port lets its form lead
/// to besides: the redirect that follows the confirm, to the tool on this
/// computer (browsers hold the redirects of a form's submission to
/// `form-action` too).
fn policy_with_port(port: u16) -> String {
    let tool = crate::origin::Address {
        scheme: crate::origin::Scheme::Http,
        host: crate::origin::Host::Loopback,
        port: Some(port),
        path: "",
    };
    format!("{} {}", theme::OWN_POLICY, tool.text())
}

fn own(status: StatusCode, content_type: &'static str, body: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    theme::own_headers(headers);
    if status == StatusCode::SERVICE_UNAVAILABLE {
        theme::retry_after(headers);
    }
    response
}

/// A page of the installation `at` (its domain; `None` where it is not
/// known): `title` is the `<title>`, `heading` the one `<h1>` and `body`
/// the rest.
fn page(
    at: Option<&str>,
    status: StatusCode,
    title: &str,
    heading: &Markup,
    body: &Markup,
) -> Response<Full<Bytes>> {
    own(
        status,
        "text/html; charset=utf-8",
        Bytes::from(
            theme::page(
                title,
                Place::SignIn { installation: at },
                Layout::Card,
                &html! { (heading) (body) },
            )
            .into_string(),
        ),
    )
}

/// The way on from a page: a link to the Application's address when it is
/// known which Application the sign-in was for; else words saying to open
/// it again, and no link.
fn way_on(again: Option<&str>) -> Markup {
    match again {
        Some(again) => html! {
            div.actions { a.btn.primary href=(again) { "Try again" } }
        },
        None => html! {
            p.soft { "To try again, open the Application's address again." }
        },
    }
}

/// Whom the person is signed in as, and the sign-out when there is one:
/// the aside of the pages that refuse a person who is signed in.
fn signed_in_as(id: &str, name: Option<&str>, sign_out: Option<&str>) -> Markup {
    html! {
        div.aside.signed {
            p.small.soft {
                (Icon::Person.svg())
                span.vh { "You are signed in as " }
                @match name {
                    Some(name) => {
                        strong { (name) }
                        " "
                        code.id { (id) }
                    }
                    None => { code.id.as-name { (id) } }
                }
            }
            @if let Some(address) = sign_out {
                a.btn.quiet.compact href=(address) { "Sign out" }
            }
        }
    }
}

/// A sign-in that failed at the installation `at`: what failed, and the
/// way on ([`way_on`]).
pub fn failed(
    at: &str,
    status: StatusCode,
    what: &str,
    again: Option<&str>,
) -> Response<Full<Bytes>> {
    failed_at(Some(at), status, what, again)
}

fn failed_at(
    at: Option<&str>,
    status: StatusCode,
    what: &str,
    again: Option<&str>,
) -> Response<Full<Bytes>> {
    page(
        at,
        status,
        "Sign-in failed",
        &theme::state_title(Mark::Error, Icon::Cross, "Sign-in failed"),
        &html! {
            p role="alert" { (what) }
            (way_on(again))
        },
    )
}

/// `404`: no Application by this name, for someone signed in. No link:
/// there is no Dashboard yet to go back to.
pub fn no_application(at: &str, name: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::NOT_FOUND,
        "No such Application",
        &theme::state_title(
            Mark::Info,
            Icon::Unknown,
            html! { "No Application named " code { (name) } },
        ),
        &html! {},
    )
}

/// `403`: the Application is not shared with the person signed in. It names
/// the Application and whom they are signed in as (their id, and their
/// name when the platform knows it), all escaped, and no Contributor;
/// with OIDC one link, to the sign-in address's sign-out (`sign_out`),
/// beside whom they are signed in as.
pub fn not_shared(
    at: &str,
    application: &ApplicationName,
    id: &str,
    name: Option<&str>,
    sign_out: Option<&str>,
) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::FORBIDDEN,
        "Not shared with you",
        &theme::state_title(Mark::Info, Icon::Lock, "Not shared with you"),
        &html! {
            p { "To open " code { (application.as_str()) } ", ask one of its Contributors to share it with you." }
            (signed_in_as(id, name, sign_out))
        },
    )
}

/// `503`: a Platform administrator has disabled the Application
/// (blackbox/CONTRACT.md, "What Platform administrators see and stop: What
/// a disabled Application answers"). It names the Application and whom the
/// person is signed in as, as [`not_shared`] does (with OIDC one link, to
/// sign out), all escaped; nothing of the disable (no administrator, no
/// time). Unlike every other `503` of the program it has no `retry-after`:
/// trying again shortly changes nothing.
pub fn disabled(
    at: &str,
    application: &ApplicationName,
    id: &str,
    name: Option<&str>,
    sign_out: Option<&str>,
) -> Response<Full<Bytes>> {
    let mut response = page(
        Some(at),
        StatusCode::SERVICE_UNAVAILABLE,
        "Disabled",
        &theme::state_title(Mark::Warn, Icon::Lock, "This Application is disabled"),
        &html! {
            div data-vm-disabled=(application.as_str()) {
                p { "A Platform administrator has stopped " code { (application.as_str()) } "." }
                p.soft { "Nothing you did caused this, and you cannot undo it: ask your company's IT (its Platform administrators)." }
            }
            (signed_in_as(id, name, sign_out))
        },
    );
    response.headers_mut().remove(RETRY_AFTER);
    response
}

/// `404` of every other path of the sign-in address.
pub fn not_found(at: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::NOT_FOUND,
        "No such page",
        &theme::state_title(Mark::Info, Icon::Unknown, "No such page"),
        &sign_out_link(),
    )
}

/// `405` of a path of the sign-in address with a method it does not have.
pub fn method_not_allowed(at: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::METHOD_NOT_ALLOWED,
        "Method not allowed",
        &theme::state_title(Mark::Info, Icon::Unknown, "Method not allowed"),
        &sign_out_link(),
    )
}

/// The one link of a refusal of a path: to the sign-out page.
fn sign_out_link() -> Markup {
    html! {
        div.actions { a.btn href=(OidcPattern::SignOut.word()) { "Sign out" } }
    }
}

/// `GET /sign-out`: one button that posts.
pub fn sign_out_form(at: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::OK,
        "Sign out",
        &html! { h1 { "Sign out of every Application?" } },
        &html! {
            p.soft { "In this browser only." }
            form method="post" action=(OidcPattern::SignOut.word()) {
                div.actions {
                    button type="submit" class="primary" {
                        (Icon::Leave.svg())
                        "Sign out"
                    }
                }
            }
        },
    )
}

/// The answer to `POST /sign-out`.
pub fn signed_out(at: &str, clear: Option<HeaderValue>) -> Response<Full<Bytes>> {
    let mut response = page(
        Some(at),
        StatusCode::OK,
        "Signed out",
        &theme::state_title(Mark::Ok, Icon::Check, "Signed out"),
        &html! {
            p.soft { "Of every Application, in this browser." }
            (theme::notice(
                Mark::Warn,
                NoticeAttrs {
                    role: Some(Role::Status),
                    ..NoticeAttrs::default()
                },
                "Your company's own sign-in may still be open: sign out there too if this browser is not yours alone.",
            ))
        },
    );
    if let Some(clear) = clear {
        response.headers_mut().append(SET_COOKIE, clear);
    }
    response
}

/// A short plain-text answer.
pub fn plain(status: StatusCode, text: &'static str) -> Response<Full<Bytes>> {
    own(
        status,
        "text/plain; charset=utf-8",
        Bytes::from_static(text.as_bytes()),
    )
}

/// `503` as a page: the platform database could not be used, or no
/// randomness was to be had.
pub fn unavailable(at: &str, again: Option<&str>) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::SERVICE_UNAVAILABLE,
        "Try again shortly",
        &theme::state_title(Mark::Warn, Icon::Later, "Try again shortly"),
        &html! {
            p { "The sign-in cannot go on just now." }
            (way_on(again))
        },
    )
}

/// A JSON answer.
pub fn json(body: String) -> Response<Full<Bytes>> {
    own(StatusCode::OK, "application/json", Bytes::from(body))
}

/// The next step after a sign-in of the tool that did not happen.
fn run_again() -> Markup {
    html! {
        p.soft { "To sign the tool in, run " code { "vibe sign-in" } " again on your computer." }
    }
}

/// A sign-in of the tool that failed before it awaited an answer: what
/// failed, and to run `vibe sign-in` again. No link.
pub fn tool_failed(at: &str, status: StatusCode, what: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        status,
        "The tool was not signed in",
        &theme::state_title(Mark::Error, Icon::Cross, "The tool was not signed in"),
        &html! {
            p { (what) }
            (run_again())
        },
    )
}

/// `POST /tool` for a sign-in of the tool that is over or not known: no
/// form. Why it may be over is one step away.
pub fn tool_over(at: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::BAD_REQUEST,
        "This sign-in of the tool is over",
        &theme::state_title(Mark::Error, Icon::Cross, "This sign-in of the tool is over"),
        &html! {
            p { "Nothing was signed in." }
            (run_again())
            details.small.soft {
                summary { "Why it may be over" }
                p { "It was answered already, pushed out by a newer one, or ended after five wrong check codes or 10 minutes; or it was begun in another browser." }
            }
        },
    )
}

/// `POST /tool` with a body that is not the page's form.
pub fn tool_not_a_form(at: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::BAD_REQUEST,
        "Not the form of this page",
        &theme::state_title(Mark::Error, Icon::Cross, "Not the form of this page"),
        &html! {
            p { "This address takes only the answer of the page that asks whether to sign the tool in. Nothing was signed in." }
        },
    )
}

/// Who is being signed in, as the page of a sign-in of the tool says it.
pub struct Person<'a> {
    pub id: &'a str,
    pub name: Option<&'a str>,
    pub email: Option<&'a str>,
}

/// What the check code field of the tool's sign-in page is asked with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// Asked for the first time.
    Asked,
    /// Asked again, the last one being wrong.
    Wrong,
}

/// The page of a sign-in of the tool awaiting an answer: who, on which
/// machine, and one form that posts to `/tool`. `sign_in` is the value
/// that names it; with a `port`, the form may lead to the tool on this
/// computer, and without, it asks for the check code. Who and where are
/// two rows, each with its mark; the warning stays in words, whole: here a
/// person decides whether to trust what they approve.
pub fn tool_ask(
    at: &str,
    person: &Person<'_>,
    machine: &str,
    port: Option<u16>,
    sign_in: &str,
    code: Code,
) -> Response<Full<Bytes>> {
    let wrong_code = code == Code::Wrong;
    let id = person.id;
    let body = html! {
        ul.rows.pair {
            li {
                span.who-is {
                    (theme::icon(Icon::Person, "As:"))
                    span.lines {
                        // The first thing known of the person is their name on
                        // the page; the id is small and soft only where
                        // something stands before it.
                        @match (person.name, person.email) {
                            (Some(name), Some(email)) => {
                                span.name { (name) }
                                span.more { (email) " " code.id { (id) } }
                            }
                            (Some(name), None) => {
                                span.name { (name) }
                                span.more { code.id { (id) } }
                            }
                            (None, Some(email)) => {
                                span.name { (email) }
                                span.more { code.id { (id) } }
                            }
                            (None, None) => {
                                span.name { code.id.as-name { (id) } }
                            }
                        }
                    }
                }
            }
            li {
                span.who-is {
                    (theme::icon(Icon::Terminal, "Asks:"))
                    span.lines {
                        span {
                            "The command-line tool " code { "vibe" } " on "
                            @if machine.is_empty() {
                                "a machine that gave no name"
                            } @else {
                                "the machine " strong { (machine) }
                            }
                        }
                        @if port.is_some() {
                            span.more { "On this computer: once you confirm, this browser takes the sign-in to it." }
                        }
                    }
                }
            }
        }
        (theme::notice(
            Mark::Warn,
            NoticeAttrs::default(),
            html! {
                strong { "Go on only if you ran " code { "vibe sign-in" } " yourself, just now." }
                " If someone sent you this address, do not sign in: whoever runs that tool would act as you."
            },
        ))
        form method="post" action=(OidcPattern::Tool.word()) {
            input type="hidden" name="sign_in" value=(sign_in);
            @if port.is_none() {
                div.field {
                    label for="code" { "Check code" }
                    p.help id="code-help" { "The eight letters and digits the tool shows." }
                    @if wrong_code {
                        (theme::notice(
                            Mark::Error,
                            NoticeAttrs {
                                id: Some("code-error"),
                                role: Some(Role::Alert),
                                ..NoticeAttrs::default()
                            },
                            html! {
                                strong { "That is not the check code the tool shows." }
                                " Look at it again; after five wrong codes this sign-in ends."
                            },
                        ))
                    }
                    div.control {
                        input id="code" class="code" type="text" name="code" autocomplete="off" spellcheck="false" maxlength="32"
                            aria-describedby=(if wrong_code { "code-help code-error" } else { "code-help" })
                            aria-invalid=[wrong_code.then_some("true")];
                    }
                }
            }
            div.actions.form-actions {
                button type="submit" name="answer" value="confirm" class="primary" { "Yes, sign it in" }
                " "
                button type="submit" name="answer" value="decline" { "No" }
            }
        }
    };
    let mut response = page(
        Some(at),
        StatusCode::OK,
        "Sign the tool in?",
        &html! { h1 { "Sign the tool in?" } },
        &body,
    );
    if let Some(port) = port
        && let Ok(policy) = HeaderValue::from_str(&policy_with_port(port))
    {
        response
            .headers_mut()
            .insert(CONTENT_SECURITY_POLICY, policy);
    }
    response
}

/// The confirm of a sign-in of the tool without a port: the tool takes it.
pub fn tool_signed_in(at: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::OK,
        "The tool is signed in",
        &theme::state_title(Mark::Ok, Icon::Check, "The tool is signed in"),
        &html! { p { "Go back to it: it finishes on its own within a few seconds." } },
    )
}

/// A sign-in of the tool declined.
pub fn tool_declined(at: &str) -> Response<Full<Bytes>> {
    page(
        Some(at),
        StatusCode::OK,
        "Nothing was signed in",
        &theme::state_title(Mark::Info, Icon::Cross, "Nothing was signed in"),
        &html! {
            p { "This sign-in is over. To sign the tool in after all, run " code { "vibe sign-in" } " again." }
        },
    )
}

/// `303` to `location`: after the form of a sign-in of the tool, a `GET`.
pub fn see_other(location: &str) -> Response<Full<Bytes>> {
    let mut response = redirect(location, Vec::new());
    if response.status() == StatusCode::FOUND {
        *response.status_mut() = StatusCode::SEE_OTHER;
    }
    response
}

/// `302` to `location`, setting these cookies.
pub fn redirect(location: &str, cookies: Vec<HeaderValue>) -> Response<Full<Bytes>> {
    let mut response = own(StatusCode::FOUND, "text/plain; charset=utf-8", Bytes::new());
    let headers = response.headers_mut();
    match HeaderValue::from_str(location) {
        Ok(value) => {
            headers.insert(LOCATION, value);
        }
        Err(_) => {
            return failed_at(
                None,
                StatusCode::BAD_REQUEST,
                "The address to go on to cannot be written.",
                None,
            );
        }
    }
    for cookie in cookies {
        headers.append(SET_COOKIE, cookie);
    }
    response
}
