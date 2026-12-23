//! Ingress can report whether the request belongs to an installation.
//!
//! ```
//! use vibe::ingress::Ingress;
//!
//! fn installed(admitted: &Ingress) -> bool {
//!     admitted.is_installed()
//! }
//! ```
//!
//! An owner of installed Ingress cannot turn off the sharing check.
//!
//! ```compile_fail,E0609
//! use vibe::ingress::Ingress;
//!
//! fn bypass(admitted: &mut Ingress) {
//!     admitted.decides_opening = false;
//! }
//! ```

//! Ingress admits Application requests and internal Jobs through the same
//! access and Version checks. Only HTTP follows the steps below. A Job
//! arrives with a refreshed User and a borrowed reservation (see `job`).
//!
//! In order (blackbox/CONTRACT.md, "Responses the program itself gives"):
//! a request id; the `Host`; a malformed stand-in sign-in ([`SignIn`]);
//! then who the User is. On the platform's API (`api.<domain>`, [`Api`]),
//! every path of it is axum's (crate::hosts, `api::routes`) and none
//! comes here; there, an `Authorization`
//! header, when there is one, decides alone ([`Api::identify`]): a tool
//! credential ([`crate::tool_credentials::ToolCredentials`]) that is alive signs its User in (its
//! Groups read again first when it came from a sign-in and is due), a
//! setup credential can only connect OIDC (a route of axum's), and anything
//! else is the `401` of anyone not signed in, whatever stand-in headers
//! come with it. With
//! OIDC connected ([`Oidc`]) the sign-in address
//! (`auth.<domain>`) and every address's `/_vm/session` are its (routed by
//! crate::hosts, which keeps them from here), and
//! on an Application's address (`<application>.<domain>`) only that
//! Application's session cookie signs a request in ([`Ingress::signed_in`],
//! which the Dashboard's gate asks too); without, only the
//! [`SignIn`] counts. Then a request from another origin than the
//! Application's own is refused ([`crate::origin::from_another_origin`]), whatever the
//! sign-in; (the Dashboard, `dashboard.<domain>`, is routed by crate::hosts
//! to crate::dashboard and does not come here under `vibe serve`;) then the Application
//! as the registry holds it in memory ([`Registry::find`]; read back, or
//! `503`, when memory does not know it now); then whether the User can open it (a Contributor, or someone it
//! is shared with), so that one it is not shared with gets the `403` of the
//! platform's own before the Application is handed anything (the local run
//! serves every test User and does not ask); then its serving Version is
//! run by the Request runner, the platform's cookies taken
//! out of the request and kept out of the answer ([`cookies`]). Its own
//! refusals are short plain text. Every answer carries `x-vm-request-id`,
//! and the request's `request` record is written just before the answer
//! goes, after everything the Application did with it.
//!
//! **The request's body** is not collected: after every check above, it is
//! handed to the runtime as a stream fed from the connection as the code
//! reads it ([`Pump`]). Nothing is read, and no clock runs, until the body
//! is asked for — the code's first read, or the response taking it to send
//! — so a body nobody asks for is not read and not timed, and `100
//! Continue` is not sent. A stated `content-length` over
//! [`MAX_REQUEST_BODY_BYTES`] is the `413` before the code runs; a body
//! with no stated length that passes it, and a body no byte of which
//! arrives for [`BODY_STALLED_AFTER`] while it is being read, fail its
//! stream, and the request is answered `413`/`408` when the answer has not
//! been decided yet (a disable first). A body the code never reads is
//! dropped with the request. How an answer is framed is the platform's, and
//! a `HEAD`, `204` or `304` answer has no body on the wire
//! (blackbox/CONTRACT.md, "What an Application is handed").

mod job;
mod request;
mod response;

pub(crate) use job::JobOutcome;

use std::error::Error;
use std::ops::ControlFlow::{Break, Continue};
use std::sync::Arc;

use parking_lot::Mutex;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Body;
use hyper::header::{HeaderName, HeaderValue, SET_COOKIE};
use hyper::http::request::Parts;
use hyper::{HeaderMap, Method, Request, Response, StatusCode};
use tokio::sync::mpsc;

use crate::api::Api;
use crate::app_logs::{Logs, Observation};
use crate::body_streams::REQUEST_BODY_FAILED;
use crate::boundary::{Asked, BodyAsked, BodyMessage, EndLimit};
use crate::cookies;
use crate::log;
use crate::oidc::BrowserSignIn;
use crate::oidc::{Oidc, asks_for_a_page, pages, signs_in_to};
use crate::origin::{AUTH_NAME, Public};
use crate::registry::{ApplicationName, Registry};
use crate::request_id::RequestId;
use crate::resources::Resources;
use crate::runner::RequestRunner;
use crate::runner::admission::{Admission, Foreground};
use crate::sent::{Sent, SentControl};
use crate::sign_in::{
    ChosenTestUser, RESERVED_HEADER_PREFIX, SignIn, SignedIn, Stated as SignInEvidence,
    not_signed_in_refusal,
};
use crate::task::OwnedTask;
use crate::theme::own;
use crate::user::User;

/// The header that names a request, in every answer and every record.
pub const REQUEST_ID_HEADER: &str = "x-vm-request-id";

/// The header that names the limit a request was ended at: written by the
/// platform only, on its fixed `500` (an Application's own is dropped with
/// every `x-vm-` header it sets).
pub const LIMIT_HEADER: HeaderName = HeaderName::from_static("x-vm-limit");

/// Marks, in a response's extensions (never sent), the limit the platform
/// ended the request at: the `request` record's `limit` (crate::hosts).
#[derive(Clone, Copy, Debug)]
pub struct LimitReached(pub EndLimit);

/// The page of a request ended at a limit: its sentence for a person names
/// the limit and where the request is found, never the limit's number.
#[derive(Clone, Copy, Debug)]
pub struct LimitPage(pub EndLimit);

impl LimitPage {
    /// The body of the fixed `500` for this limit (at most 200 bytes).
    pub fn sentence(self) -> &'static str {
        match self.0 {
            EndLimit::Cpu => {
                "The platform stopped the Application: this request used more CPU time than its limit allows. Its developers can find it in the Application's logs by the ID in the x-vm-request-id header.\n"
            }
            EndLimit::Time => {
                "The platform stopped the Application: this request ran longer than its time limit allows. Its developers can find it in the Application's logs by the ID in the x-vm-request-id header.\n"
            }
            EndLimit::Memory => {
                "The platform stopped the Application: this request used more memory than its limit allows. Its developers can find it in the Application's logs by the ID in the x-vm-request-id header.\n"
            }
            EndLimit::ResponseSize => {
                "The platform stopped the Application: this request made a response body larger than its limit allows. Its developers can find it in the Application's logs by the ID in the x-vm-request-id header.\n"
            }
            EndLimit::ResponseHeaders => {
                "The platform stopped the Application: this request made more response headers than its limit allows. Its developers can find it in the Application's logs by the ID in the x-vm-request-id header.\n"
            }
        }
    }
}

/// Marks, in a response's extensions (never sent), an answer a static file
/// of the serving Version made: the request's record says so
/// (crate::hosts), and nothing of the code's was run.
#[derive(Clone, Copy, Debug)]
pub struct StaticServed;

/// Marks, in a response's extensions (never sent), an answer to a request
/// the Application's code was given: for the local run's lines of what it
/// served (crate::tool's `local`).
#[derive(Clone, Copy, Debug)]
pub struct GivenToCode;

/// The longest a disabled Application's page waits for the person's name
/// (see [`Ingress::disabled_answer`] for the budget it fits in).
const NAME_READ_WAIT: Duration = Duration::from_millis(300);

/// The largest a request's body may be, under `vibe serve` and in the local
/// run alike (blackbox/CONTRACT.md, "What an Application is handed"): 5 GiB
/// and 64 KiB (5,368,774,656 bytes); exactly that is taken.
pub const MAX_REQUEST_BODY_BYTES: usize = 5 * 1024 * 1024 * 1024 + 64 * 1024;

/// A chunk of a request's body on its way to the code: at most 64 KiB
/// (blackbox/CONTRACT.md, "Storage: Bounds"). A frame from the connection
/// may be larger, and is sent in pieces of this size.
const BODY_CHUNK: usize = 64 * 1024;

/// Chunks of a request's body in flight between the connection and the
/// request's own body stream: when the channel is full the pump waits, so
/// the connection is read only as the code (or the host, for a body being
/// sent) takes chunks. Two here, and the request's body stream holds at
/// most `body_streams::QUEUE + 1` = 17 chunks between its pump and the code: at
/// most 19 × 64 KiB ≈ 1.2 MiB is read ahead of the reader, under the 4 MiB
/// the contract states.
const BODY_CHUNKS: usize = 2;

/// How long a read of the request's body may take without a byte while it is
/// being read, before its stream fails and the request is answered `408`
/// (blackbox/CONTRACT.md, "What an Application is handed").
const BODY_STALLED_AFTER: Duration = Duration::from_secs(10);

/// Common services for Application requests. Only platform startup
/// constructs them. Neither owner lets the caller replace a service.
pub(crate) struct Applications {
    pub(crate) domain: Arc<str>,
    pub(crate) registry: Arc<Registry>,
    pub(crate) resources: Arc<Resources>,
    pub(crate) runner: Arc<RequestRunner>,
    pub(crate) logs: Arc<Logs>,
}

enum Access {
    Local,
    Installed {
        usage: Arc<crate::usage::Usage>,
        method: crate::api::Authentication,
    },
}

pub struct Ingress {
    applications: Applications,
    access: Access,
    pub(crate) public: Public,
}

/// Only this owner can serve the API and Dashboard or run the Scheduler.
pub(crate) struct Installed {
    ingress: Ingress,
    api: Api,
}

impl Installed {
    pub(crate) fn new(
        applications: Applications,
        api: Api,
        public: Public,
        usage: Arc<crate::usage::Usage>,
    ) -> Self {
        let access = Access::Installed {
            usage,
            method: api.authentication().clone(),
        };
        Self {
            ingress: Ingress {
                applications,
                public,
                access,
            },
            api,
        }
    }

    pub(crate) fn ingress(&self) -> &Ingress {
        &self.ingress
    }

    pub(crate) fn resources(&self) -> &Arc<Resources> {
        &self.ingress.applications.resources
    }

    pub(crate) fn api(&self) -> &Api {
        &self.api
    }
}

impl Ingress {
    pub(crate) fn local(
        applications: Applications,
        project: &crate::platform_db::project::Project,
    ) -> Result<Self, crate::platform_db::DbError> {
        applications.registry.project_versions(project)?;
        applications.resources.stand_ins(project)?;
        Ok(Self {
            applications,
            access: Access::Local,
            public: Public::local(),
        })
    }

    pub fn is_installed(&self) -> bool {
        matches!(self.access, Access::Installed { .. })
    }

    pub(crate) fn sign_in(&self) -> &dyn SignIn {
        match &self.access {
            Access::Local => &crate::sign_in::LocalSignIn,
            Access::Installed { method, .. } if method.stand_in() => &crate::sign_in::StandInSignIn,
            Access::Installed { .. } => &crate::sign_in::NoSignIn,
        }
    }

    pub(crate) fn oidc(&self) -> Option<&Arc<Oidc>> {
        match &self.access {
            Access::Local => None,
            Access::Installed { method, .. } => method.oidc(),
        }
    }

    pub(crate) fn registry(&self) -> &Arc<Registry> {
        &self.applications.registry
    }

    pub(crate) fn domain(&self) -> &str {
        &self.applications.domain
    }

    pub(crate) fn logs(&self) -> &Logs {
        &self.applications.logs
    }

    pub(crate) fn into_logs(self) -> Arc<Logs> {
        self.applications.logs
    }

    pub(crate) async fn stop(&self, limit: Duration) {
        self.applications.runner.stop(limit).await;
    }
}

/// What the request record knows.
pub(crate) struct Known<'a> {
    pub(crate) request: &'a str,
    pub(crate) application: Option<&'a ApplicationName>,
    pub(crate) version: Option<u64>,
    pub(crate) user: Option<&'a str>,
    pub(crate) method: &'a str,
    pub(crate) path: &'a str,
}

/// An HTTP response or a Job outcome, with the facts for `crate::hosts`.
pub(crate) struct Answered<T = Response<Sent>> {
    pub(crate) response: T,
    pub(crate) application: Option<ApplicationName>,
    pub(crate) version: Option<u64>,
    pub(crate) user: Option<String>,
}

/// What is known of the person a page is for: their name and the address
/// that signs them out.
struct Person {
    name: Option<String>,
    sign_out: Option<String>,
}

impl Ingress {
    /// The `403` page of an Application not shared with `id`. With OIDC
    /// the person's name is read for it (when that fails, the page shows
    /// the id alone) and it links to the sign-in address's sign-out; the
    /// stand-in keeps no record of people and has no sign-out.
    async fn not_shared_page(
        &self,
        application: &ApplicationName,
        id: &str,
        port: Option<u16>,
    ) -> Response<Full<Bytes>> {
        let person = self.who_is_signed_in(id, port, None).await;
        pages::not_shared(
            &self.applications.domain,
            application,
            id,
            person.name.as_deref(),
            person.sign_out.as_deref(),
        )
    }

    /// With OIDC, the name of the person `id` (read for a page; when that
    /// fails, the page shows the id alone) and the sign-in address's
    /// sign-out; the stand-in keeps no record of people and has no
    /// sign-out.
    /// With `limit`, the read of the person's name is given that long at
    /// most, and the page names them by id alone when it does not come.
    async fn who_is_signed_in(
        &self,
        id: &str,
        port: Option<u16>,
        limit: Option<Duration>,
    ) -> Person {
        if self.oidc().is_some_and(|o| o.uses_oidc()) {
            // A page of the platform's own, not a request of the
            // Application's: one read, bounded by the pool's own limits and
            // by `limit` when given.
            let read = self.applications.registry.person_name(id);
            let name = match limit {
                Some(limit) => tokio::time::timeout(limit, read)
                    .await
                    .ok()
                    .and_then(Result::ok),
                None => read.await.ok(),
            }
            .flatten();
            let sign_out = format!(
                "{}{}",
                self.public
                    .origin(&format!("{AUTH_NAME}.{}", self.applications.domain), port),
                crate::oidc::path::OidcPattern::SignOut.word()
            );
            Person {
                name,
                sign_out: Some(sign_out),
            }
        } else {
            Person {
                name: None,
                sign_out: None,
            }
        }
    }

    /// What a disabled Application answers: its page to a page's request,
    /// else one sentence (blackbox/CONTRACT.md, "What Platform
    /// administrators see and stop: What a disabled Application answers").
    ///
    /// The read of the person's name is bounded by [`NAME_READ_WAIT`]: a
    /// request stopped in flight is answered within 1 second of the
    /// disable's `200`, and the runner may already have waited its 500 ms
    /// for the engine (crate::runner's `STOPPED_WAIT`): 500 + 300 ms leaves
    /// 200 ms for the rest.
    async fn disabled_answer(
        &self,
        parts: &hyper::http::request::Parts,
        application: &ApplicationName,
        id: &str,
        port: Option<u16>,
    ) -> Response<Full<Bytes>> {
        if asks_for_a_page(parts) {
            let person = self.who_is_signed_in(id, port, Some(NAME_READ_WAIT)).await;
            pages::disabled(
                &self.applications.domain,
                application,
                id,
                person.name.as_deref(),
                person.sign_out.as_deref(),
            )
        } else {
            disabled(application)
        }
    }

    /// Who a request to the address of `name` is signed in as, or the answer
    /// that says why nobody is. With OIDC connected only the Application's
    /// own cookie, and only on its own address, signs a request in (a page
    /// without one is sent to sign in, anything else is `401`); without, only
    /// `stated`, the stand-in's, counts. The Dashboard's address is signed in
    /// to as an Application's is (crate::dashboard).
    ///
    /// The `Err` is boxed because the answer is a whole `Response`, far larger
    /// than the `User` of the `Ok` (clippy's `result_large_err`); it is read
    /// once, to be sent.
    pub(crate) async fn signed_in(
        &self,
        parts: &Parts,
        stated: SignedIn,
        name: Option<&str>,
        port: Option<u16>,
    ) -> Result<User, Box<Response<Full<Bytes>>>> {
        if let Some(oidc) = self.oidc().filter(|o| o.uses_oidc()) {
            let browser = Self::browser(oidc, parts, name, port).await?;
            return Ok(browser.into_session().user);
        }
        stated
            .into_user()
            .ok_or_else(|| Box::new(not_signed_in_refusal()))
    }

    async fn browser(
        oidc: &Oidc,
        parts: &Parts,
        name: Option<&str>,
        port: Option<u16>,
    ) -> Result<crate::oidc::Browser, Box<Response<Full<Bytes>>>> {
        let current = match name.and_then(signs_in_to) {
            Some(name) => oidc.browser(parts, name).await,
            None => BrowserSignIn::None,
        };
        match current {
            BrowserSignIn::Signed(browser) => Ok(browser),
            BrowserSignIn::None => Err(Box::new(
                oidc.not_signed_in(parts, name, port)
                    .unwrap_or_else(not_signed_in_refusal),
            )),
            BrowserSignIn::Unavailable => Err(Box::new(unavailable())),
        }
    }

    async fn foreground(
        &self,
        parts: &Parts,
        stated: SignInEvidence,
        name: Option<&str>,
        port: Option<u16>,
    ) -> Result<Foreground, Box<Response<Full<Bytes>>>> {
        if let Some(oidc) = self.oidc().filter(|o| o.uses_oidc()) {
            return Self::browser(oidc, parts, name, port)
                .await
                .map(Foreground::Browser);
        }
        // The local run alone installs a test identity. An installation
        // cannot acquire local access from a header or a tool credential.
        match stated {
            SignInEvidence::StandIn(verified) => Ok(Foreground::StandIn(verified)),
            SignInEvidence::Other(SignedIn::User(user))
                if !self.is_installed()
                    && parts
                        .extensions
                        .get::<ChosenTestUser>()
                        .is_some_and(|chosen| chosen.0 == user) =>
            {
                Ok(Foreground::Local(ChosenTestUser(user)))
            }
            SignInEvidence::Other(_) => Err(Box::new(not_signed_in_refusal())),
        }
    }

    fn admission<'a>(&'a self, id: &'a RequestId) -> Admission<'a> {
        Admission {
            id,
            registry: &self.applications.registry,
            resources: &self.applications.resources,
        }
    }

    /// Answers one request of an Application (or one no router takes), off
    /// the wire (`vibe serve`, whose body is [`hyper::body::Incoming`]) or
    /// handed over in the process (the local run's), under the id `id`.
    /// `crate::hosts::direct` makes the id and the span around it and writes
    /// the `request` record of what it answers, as for every surface.
    pub(crate) async fn serve<B>(&self, request: Request<B>, id: &RequestId) -> Answered
    where
        B: Body<Data = Bytes> + Send + Unpin + 'static,
        B::Error: Into<Box<dyn Error + Send + Sync>>,
    {
        let (mut parts, body) = request.into_parts();
        let known = Known {
            request: id.as_str(),
            application: None,
            version: None,
            user: None,
            method: parts.method.as_str(),
            path: parts.uri.path(),
        };

        let identified = match self.identify(&parts, &known).await {
            Continue(identified) => identified,
            Break(answer) => return answer,
        };
        let checked = match identified.check(self, id, &parts, &known).await {
            Continue(checked) => checked,
            Break(answer) => return answer,
        };
        let port = checked.port;
        let control = parts.extensions.remove::<SentControl>();
        let request::Handling { prepared, pump } = checked.prepare(self, &mut parts, body);

        // The request deadline bounds Application execution. The
        // connection's own lifetime resumes once the answer is decided.
        let answering = control.as_ref().map(SentControl::answering);
        let completed = self.applications.runner.run(prepared).await;
        drop(answering);
        self.respond(&parts, port, control, pump, completed).await
    }

    fn account(&self, observation: &Observation, method: &Method, path: &str, status: StatusCode) {
        self.applications
            .logs
            .request_ended(observation, method, path, status);
        if let Access::Installed { usage, .. } = &self.access {
            usage.count(&observation.application, observation.user.as_str());
        }
    }
}

impl<T> Answered<T> {
    fn executed(observation: Observation, response: T) -> Self {
        Self {
            response,
            application: Some(observation.application),
            version: Some(observation.version),
            user: Some(observation.user.into_string()),
        }
    }
}

/// The one label a lower-case `host` has under `domain` (`api` for
/// `api.<domain>`); `None` for the domain itself, for a deeper name and for
/// another domain.
pub(crate) fn name_under<'a>(host: &'a str, domain: &str) -> Option<&'a str> {
    host.strip_suffix(domain)
        .and_then(|rest| rest.strip_suffix('.'))
        .filter(|name| !name.contains('.'))
}

/// The `Host` without its port, in lower case, and its port; `None` when
/// there is none.
///
/// Kept by hand and not moved to [`crate::host_port::split`] (checked on
/// 2026-11-30, `host_name_is_what_it_was` pins every case): this routes by
/// the `Host` and keeps what split would change. A bracketed address keeps
/// its brackets in the name (`[::1]:80` is `[::1]`, split gives `::1`), a
/// port that is not all digits leaves the whole text as the name (`[::1]:x`
/// and `a:b` are names, split gives a port `x` and `b`), and a `]` followed by
/// anything is still a name. Each of those is a different Application
/// route, so the change would be a change of what a request reaches.
pub(crate) fn host_name(value: &HeaderValue) -> Option<HostName> {
    let text = value.to_str().ok()?.trim();
    let (name, port) = match text.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => (name, port.parse().ok()),
        _ => (text, None),
    };
    (!name.is_empty()).then(|| HostName {
        name: name.to_ascii_lowercase(),
        port,
    })
}

/// A `Host` read: the name, lower-cased, and the port written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HostName {
    pub name: String,
    pub port: Option<u16>,
}

/// The `404` of an address that is no Application's, or of one with no
/// serving Version.
fn no_application() -> Response<Full<Bytes>> {
    own(
        StatusCode::NOT_FOUND,
        "Not found: no Application at this address.\n",
    )
}

/// The `503` of a request to an Application the program does not know now
/// (who may open it, or which Version serves it) and cannot read back.
fn application_unknown() -> Response<Full<Bytes>> {
    let mut response = own(
        StatusCode::SERVICE_UNAVAILABLE,
        "Unavailable: this Application cannot be served just now. Try again shortly.\n",
    );
    crate::theme::retry_after(response.headers_mut());
    response
}

/// The `403` of an Application not shared with the User, for a request
/// that is not a page: one sentence naming the Application (a DNS label of
/// at most 63 characters, so the body is at most 160 bytes), nothing of
/// the User's.
fn not_shared(application: &ApplicationName) -> Response<Full<Bytes>> {
    let mut response = own(StatusCode::FORBIDDEN, "");
    *response.body_mut() = Full::new(Bytes::from(format!(
        "The Application {application} is not shared with you: ask one of its Contributors to share it.\n"
    )));
    response
}

/// A disabled Application's answer to a request that is not a page: one
/// sentence naming it (a DNS label of at most 63 characters, so the body
/// is at most 133 bytes), and no `retry-after`.
fn disabled(application: &ApplicationName) -> Response<Full<Bytes>> {
    let mut response = own(StatusCode::SERVICE_UNAVAILABLE, "");
    *response.body_mut() = Full::new(Bytes::from(format!(
        "The Application {application} has been disabled by a Platform administrator.\n"
    )));
    response
}

/// `503`: whether the request is signed in cannot be known now.
pub(crate) fn unavailable() -> Response<Full<Bytes>> {
    let mut response = own(
        StatusCode::SERVICE_UNAVAILABLE,
        "Unavailable: the sign-in cannot be checked just now. Try again shortly.\n",
    );
    crate::theme::retry_after(response.headers_mut());
    response
}

/// The headers a response's body is framed with: the platform's to set,
/// never the code's (blackbox/CONTRACT.md, "How a response is framed").
const FRAMING_HEADERS: [&str; 7] = [
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
];

/// The Application's own headers on its answer: the platform's headers are
/// the platform's to set, the framing headers are the platform's alone, and
/// no code sets the platform's cookies or a cookie the other Applications
/// would be sent.
fn copy_headers(
    headers: &mut HeaderMap,
    application: &ApplicationName,
    code: Vec<(HeaderName, HeaderValue)>,
) {
    for (name, value) in code {
        if name.as_str().starts_with(RESERVED_HEADER_PREFIX) {
            continue;
        }
        if FRAMING_HEADERS.contains(&name.as_str()) {
            continue;
        }
        if name == SET_COOKIE
            && let Some(dropped) = cookies::judge_set_cookie(value.as_bytes())
        {
            log::report(&SetCookieDropped {
                application,
                reason: dropped.word(),
            });
            continue;
        }
        headers.append(name, value);
    }
}

log::record_type! {
    /// A `Set-Cookie` of an Application was dropped.
    SetCookieDropped<'a> = "set-cookie-dropped", Warn { application: &'a str, reason: &'a str }
}

/// The answer, with what its record says of it (`crate::hosts` writes the
/// record and names the request on the answer). The User's id and the
/// Application's name are kept past the request's own values: the id is
/// copied (once a request, for its record), the name's `Arc` shared.
fn finish<B: Into<Sent>>(known: &Known<'_>, response: Response<B>) -> Answered {
    answer(known, response.map(Into::into))
}

fn answer<T>(known: &Known<'_>, response: T) -> Answered<T> {
    // The request record outlives the handler and needs its own User id.
    Answered {
        response,
        application: known.application.cloned(),
        version: known.version,
        user: known.user.map(str::to_owned),
    }
}

/// How a request's body ended, as far as the platform must answer for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyEnd {
    /// The body arrived whole.
    Ended,
    /// The body was given up before its end: nobody asked for it, or its
    /// reader went away, or the sending stopped. Nothing is owed for it
    /// (CONTRACT.md, "What an Application is handed": a body nobody has
    /// asked for is not read and not timed; a body the code stopped reading
    /// is dropped).
    GivenUp,
    /// A body with no stated length passed [`MAX_REQUEST_BODY_BYTES`].
    TooLarge,
    /// No byte arrived for [`BODY_STALLED_AFTER`] while it was being read.
    Stalled,
    /// The client's side failed otherwise (it went away, say): no answer of
    /// the platform's is owed for it.
    Gone,
}

/// The request's body, read off the connection into its body stream by
/// a task of its own, with an owner: dropping the [`Pump`] ends the task,
/// which drops the rest of the body unread. The task is handed to the
/// response when the response is the body itself, so that a body being sent
/// goes on being read after the code has ended.
struct Pump {
    task: OwnedTask,
    ended: Arc<Mutex<Option<BodyEnd>>>,
}

impl Pump {
    /// Starts reading `body` into `chunks`, at most `max` bytes, once
    /// `asked` says the body is wanted.
    fn start<B>(body: B, chunks: mpsc::Sender<BodyMessage>, max: usize, asked: BodyAsked) -> Self
    where
        B: Body<Data = Bytes> + Send + Unpin + 'static,
        B::Error: Into<Box<dyn Error + Send + Sync>>,
    {
        let ended = Arc::new(Mutex::new(None));
        let reported = Arc::clone(&ended);
        let task = OwnedTask::spawn(async move {
            read_body(body, chunks, max, reported, asked).await;
        });
        Self { task, ended }
    }

    /// How the body ended, once it has; `None` while it is being read.
    fn ended(&self) -> Option<BodyEnd> {
        *self.ended.lock()
    }
}

/// Reads the request's body into `chunks` a piece of at most [`BODY_CHUNK`]
/// at a time, under the body's bound and the no-byte wait, once `asked` says
/// the code (or the response) wants it. The body's end is said here, as
/// [`BodyMessage::End`], when it arrived whole, and nowhere else: a reader
/// whose channel closes with no word takes the body as failed (the
/// connection went away under it, and this task with it). A failure is put
/// on the stream (the code's read fails with it) and kept for the platform's
/// answer ([`Pump::ended`]).
async fn read_body<B>(
    body: B,
    chunks: mpsc::Sender<BodyMessage>,
    max: usize,
    ended: Arc<Mutex<Option<BodyEnd>>>,
    mut asked: BodyAsked,
) where
    B: Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    // Nothing is taken from the client, and no clock runs, before the body
    // is asked for. This wait has no timeout of its own and needs none: its
    // owner ends it. The signal's sender is dropped when the request is
    // never given to the code (the runner answers `Busy`, or the
    // Application is disabled while the request waits), and the pump task
    // itself is aborted when the request's handling ends (`Pump` is dropped,
    // or the `SentStream` that took it).
    if asked.wait().await == Asked::Never {
        finish_body(&ended, BodyEnd::GivenUp);
        return;
    }
    // The length the request stated, when it stated one: its body ends whole
    // only when that many bytes were read (hyper's body reads as ended when
    // its sender is dropped, whatever was stated).
    let stated = Stated::of(body.size_hint().exact());
    let mut read: u64 = 0;
    let mut body = Limited::new(body, max);
    loop {
        let frame = match tokio::time::timeout(BODY_STALLED_AFTER, body.frame()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(None) => {
                if stated.reached_by(read) == Reached::Yes {
                    finish_body(&ended, BodyEnd::Ended);
                    // As below: bounded by the reader or by the pump's owner.
                    chunks.send(BodyMessage::End).await.ok();
                } else {
                    finish_body(&ended, BodyEnd::Gone);
                    chunks
                        .send(BodyMessage::Failure(REQUEST_BODY_FAILED.to_owned()))
                        .await
                        .ok();
                }
                return;
            }
            Ok(Some(Err(error))) => {
                // Only the bound has an answer of the platform's; another
                // failure is the client's own (it went away).
                let kind = if error.downcast_ref::<LengthLimitError>().is_some() {
                    BodyEnd::TooLarge
                } else {
                    BodyEnd::Gone
                };
                finish_body(&ended, kind);
                // No timeout of its own: when the code is reading, the
                // runtime takes the chunk at once; otherwise the message is
                // dropped with the receiver, and the pump is aborted at the
                // request's end, or (for a body being sent) by the 30-second
                // watchdog or the response body being dropped.
                chunks
                    .send(BodyMessage::Failure(REQUEST_BODY_FAILED.to_owned()))
                    .await
                    .ok();
                return;
            }
            Err(_) => {
                finish_body(&ended, BodyEnd::Stalled);
                // As above: bounded by the reader or by the pump's owner,
                // not by a timeout here.
                chunks
                    .send(BodyMessage::Failure(REQUEST_BODY_FAILED.to_owned()))
                    .await
                    .ok();
                return;
            }
        };
        let Some(bytes) = frame.into_data().ok() else {
            // Trailers: nothing of the body itself.
            continue;
        };
        // `split_to` is a view of the frame, never a copy: the frame from
        // the connection may be larger than a chunk, and each piece is at
        // most `BODY_CHUNK`.
        let mut rest = bytes;
        while !rest.is_empty() {
            let take = rest.len().min(BODY_CHUNK);
            let piece = rest.split_to(take);
            read = read.saturating_add(u64::try_from(take).unwrap_or(u64::MAX));
            // Waits while the room is full (backpressure), and is ended by
            // its owner: the receiver going away (the code stopped reading,
            // the request ended) makes it fail at once; a body being sent
            // cannot stall here for ever either (the response body's drop,
            // or its 30-second watchdog, aborts the pump).
            if chunks.send(BodyMessage::Chunk(piece)).await.is_err() {
                // The body was dropped before it was read: nothing more.
                finish_body(&ended, BodyEnd::GivenUp);
                return;
            }
        }
    }
}

/// The length a request's body stated, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stated {
    Length(u64),
    Unstated,
}

/// Whether the bytes read reached what was stated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reached {
    Yes,
    No,
}

impl Stated {
    fn of(exact: Option<u64>) -> Self {
        exact.map_or(Self::Unstated, Self::Length)
    }

    /// A body with no stated length ends where its framing says; one with a
    /// stated length only when that many bytes were read.
    fn reached_by(self, read: u64) -> Reached {
        match self {
            Self::Length(length) if read != length => Reached::No,
            Self::Length(_) | Self::Unstated => Reached::Yes,
        }
    }
}

/// Notes how the body ended, once.
fn finish_body(ended: &Mutex<Option<BodyEnd>>, kind: BodyEnd) {
    let mut ended = ended.lock();
    if ended.is_none() {
        *ended = Some(kind);
    }
}

#[cfg(test)]
mod host_name_tests {
    use super::{HostName, host_name};
    use hyper::header::HeaderValue;

    fn of(text: &str) -> Option<HostName> {
        host_name(&HeaderValue::from_str(text).unwrap())
    }

    /// What `host_name` answered before it was looked at again: the cases a
    /// route depends on, port, case, trailing dot, brackets, empty.
    #[test]
    fn host_name_is_what_it_was() {
        let name = |n: &str, p: Option<u16>| {
            Some(HostName {
                name: n.to_owned(),
                port: p,
            })
        };
        assert_eq!(of("board.example.com"), name("board.example.com", None));
        assert_eq!(
            of("Board.Example.COM:8080"),
            name("board.example.com", Some(8080))
        );
        assert_eq!(
            of("  board.example.com:80 "),
            name("board.example.com", Some(80))
        );
        assert_eq!(of("board.example.com."), name("board.example.com.", None));
        assert_eq!(
            of("board.example.com.:81"),
            name("board.example.com.", Some(81))
        );
        assert_eq!(of("[::1]"), name("[::1]", None));
        assert_eq!(of("[::1]:80"), name("[::1]", Some(80)));
        assert_eq!(of("[::1]:x"), name("[::1]:x", None));
        assert_eq!(of("a:b"), name("a:b", None));
        assert_eq!(of("a:"), name("a", None));
        assert_eq!(of("a:99999"), name("a", None));
        assert_eq!(of(":80"), None);
        assert_eq!(of(""), None);
        assert_eq!(of("   "), None);
        assert_eq!(of(":"), None);
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::log::{Severity, pin};

    #[test]
    fn the_records_are_written_as_the_by_name_code_wrote_them() {
        pin(
            &SetCookieDropped {
                application: "notes",
                reason: "domain",
            },
            Severity::Warn,
            r#"{"application":"notes","event":"set-cookie-dropped","reason":"domain","time_ms":0}"#,
        );
    }
}

#[cfg(test)]
mod read_body_tests {
    use super::{BodyEnd, Mutex, read_body};
    use crate::body_streams::REQUEST_BODY_FAILED;
    use crate::boundary::{AskedChannel, BodyAsked, BodyMessage};
    use bytes::Bytes;
    use hyper::body::{Body, Frame, SizeHint};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use tokio::sync::mpsc;

    /// A body that states `stated` bytes and gives `given`, then reads as
    /// ended: hyper's body when its connection's task is dropped.
    struct Short {
        given: Option<Bytes>,
        stated: u64,
    }

    impl Body for Short {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            Poll::Ready(self.given.take().map(|bytes| Ok(Frame::data(bytes))))
        }

        fn size_hint(&self) -> SizeHint {
            SizeHint::with_exact(self.stated)
        }
    }

    /// What `read_body` says of `body`, asked at once, and how it noted
    /// the end.
    async fn said_of(body: Short) -> (Vec<BodyMessage>, Option<BodyEnd>) {
        let (sender, mut receiver) = mpsc::channel(8);
        let AskedChannel { signal, asked } = BodyAsked::channel();
        signal.give();
        let ended = Arc::new(Mutex::new(None));
        read_body(body, sender, 1 << 20, Arc::clone(&ended), asked).await;
        let mut said = Vec::new();
        while let Some(message) = receiver.recv().await {
            said.push(message);
        }
        let end = *ended.lock();
        (said, end)
    }

    #[tokio::test]
    async fn a_body_read_whole_says_its_end() {
        let (said, end) = said_of(Short {
            given: Some(Bytes::from_static(b"whole")),
            stated: 5,
        })
        .await;
        assert!(
            matches!(said.as_slice(), [BodyMessage::Chunk(_), BodyMessage::End]),
            "{said:?}"
        );
        assert_eq!(end, Some(BodyEnd::Ended));
    }

    #[tokio::test]
    async fn a_body_that_ends_before_its_stated_length_failed() {
        let (said, end) = said_of(Short {
            given: Some(Bytes::from_static(b"part")),
            stated: 4_194_304,
        })
        .await;
        assert!(
            matches!(said.as_slice(), [BodyMessage::Chunk(_), BodyMessage::Failure(words)] if words == REQUEST_BODY_FAILED),
            "{said:?}"
        );
        assert_eq!(end, Some(BodyEnd::Gone));
    }
}

#[cfg(test)]
mod limit_page_tests {
    use super::{EndLimit, LimitPage};

    #[test]
    fn each_sentence_is_short_names_no_number_and_points_to_the_request_id() {
        for limit in EndLimit::ALL {
            let sentence = LimitPage(*limit).sentence();
            assert!(sentence.len() <= 200, "{limit:?}: {} bytes", sentence.len());
            assert!(!sentence.chars().any(|c| c.is_ascii_digit()), "{sentence}");
            assert!(sentence.starts_with("The platform stopped the Application"));
            assert!(sentence.contains("x-vm-request-id header"), "{sentence}");
        }
    }
}
