//! Ingress: takes an HTTP request off the wire and answers it.
//!
//! In order (blackbox/CONTRACT.md, "Responses the program itself gives"):
//! a request id; the `Host`; a malformed stand-in sign-in ([`SignIn`]);
//! then who the User is. On the platform's API (`api.<domain>`, [`Api`]),
//! every path of it is axum's (crate::hosts, `api::routes`) and none
//! comes here; there, an `Authorization`
//! header, when there is one, decides alone ([`Api::identify`]): a tool
//! credential ([`ToolCredentials`]) that is alive signs its User in (its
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
//! Application's own is refused ([`from_another_origin`]), whatever the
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

use std::error::Error;
use std::sync::Arc;

use parking_lot::Mutex;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Body;
use hyper::header::{CONTENT_LENGTH, HOST, HeaderName, HeaderValue, SET_COOKIE, TRANSFER_ENCODING};
use hyper::http::request::Parts;
use hyper::{HeaderMap, Method, Request, Response, StatusCode};
use tokio::sync::mpsc;
use tokio_postgres::error::SqlState;

use crate::api::Api;
use crate::app_logs::{Collected, Logs};
use crate::body_streams::REQUEST_BODY_FAILED;
use crate::boundary::{
    Asked, AskedChannel, BodyAsked, BodyMessage, EndLimit, HeaderText, RequestMethod,
};
use crate::cookies;
use crate::gateway::Transactions;
use crate::jobs::{Authority, Claim, Origin, ResultOfRun, Start};
use crate::log;
use crate::oidc::sessions::Current;
use crate::oidc::{Oidc, asks_for_a_page, pages, signs_in_to};
use crate::origin::{AUTH_NAME, Address, Host, Public, Scheme, from_another_origin};
use crate::platform_groups::Reach;
use crate::registry::{ApplicationName, ForRequest, Found, Registry};
use crate::request_id::RequestId;
use crate::resources::{Resources, read_back_deadline};
use crate::runner::{AnswerBody, InFlight, Incoming, IncomingBody, Outcome, RequestRunner};
use crate::sent::{Sent, SentControl, SentStream};
use crate::sign_in::{
    RESERVED_HEADER_PREFIX, SignIn, SignedIn, not_signed_in_refusal, remove_reserved_headers,
};
use crate::task::OwnedTask;
use crate::theme::own;
use crate::tool_credentials::{self, ToolCredentials};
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

/// Where the bytes of a static file are read from.
enum StaticFrom {
    /// The platform database (`vibe serve`).
    Database,
    /// The project's disk (the local run).
    Disk(std::path::PathBuf),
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

pub struct Ingress {
    /// The installation's domain, in lower case.
    pub domain: Arc<str>,
    pub registry: Arc<Registry>,
    /// The Resources and their Grants: a request reads back the Grants
    /// memory does not know on the Resources its serving Version declares.
    pub resources: Arc<Resources>,
    pub api: Api,
    pub sign_in: Box<dyn SignIn>,
    /// OIDC sign-in and sessions, when the program has an installation's
    /// key: once connected, it alone signs a request to an Application in,
    /// and the sign-in address (`auth.<domain>`) is its.
    pub oidc: Option<Arc<Oidc>>,
    /// How a browser reaches the installation: the origin a request to an
    /// Application must come from.
    pub public: Public,
    /// Tool credentials: a sign-in on the API only.
    pub credentials: Arc<ToolCredentials>,
    pub runner: Arc<RequestRunner>,
    /// Where each request the Application's code was given gets its log
    /// entry, handed over without waiting.
    pub logs: Arc<Logs>,
    /// The largest request body read; past it the answer is 413.
    pub max_request_body_bytes: usize,
    /// Whether a request is given to an Application only when its User can
    /// open it (`vibe serve`); the local run serves every test User of the
    /// project.
    pub decides_opening: bool,
    /// Where each request the Application's code was given is counted
    /// (crate::usage), without waiting; `None` where nothing is counted
    /// (the local run).
    pub usage: Option<Arc<crate::usage::Usage>>,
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

/// An answer of [`Ingress::serve`], and what its request's record says of
/// it beyond the method and the path: `crate::hosts` writes the record.
pub(crate) struct Answered<B = Sent> {
    pub(crate) response: Response<B>,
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
            &self.domain,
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
        if self.oidc.as_ref().is_some_and(|o| o.connected().is_some()) {
            // A page of the platform's own, not a request of the
            // Application's: one read, bounded by the pool's own limits and
            // by `limit` when given.
            let read = self.registry.person_name(id);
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
                    .origin(&format!("{AUTH_NAME}.{}", self.domain), port),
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
                &self.domain,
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
        self.foreground(parts, stated, name, port)
            .await
            .map(|(user, _)| user)
    }

    async fn foreground(
        &self,
        parts: &Parts,
        stated: SignedIn,
        name: Option<&str>,
        port: Option<u16>,
    ) -> Result<(User, Origin), Box<Response<Full<Bytes>>>> {
        match self.oidc.as_ref().filter(|o| o.connected().is_some()) {
            Some(oidc) => {
                let current = match name.and_then(signs_in_to) {
                    Some(name) => oidc.user_of(parts, &name).await,
                    None => Current::None,
                };
                match current {
                    Current::User { user, session } => {
                        Ok((user, Origin::Foreground(Authority::Session(session))))
                    }
                    Current::None => Err(Box::new(
                        oidc.not_signed_in(parts, name, port)
                            .unwrap_or_else(not_signed_in_refusal),
                    )),
                    Current::Unavailable => Err(Box::new(unavailable())),
                }
            }
            // On an Application's address a tool credential is no sign-in.
            None => stated
                .into_user()
                .map(|user| {
                    (
                        user,
                        if self.sign_in.is_stand_in() {
                            Origin::Foreground(Authority::StandIn)
                        } else {
                            Origin::Local
                        },
                    )
                })
                .ok_or_else(|| Box::new(not_signed_in_refusal())),
        }
    }

    /// The answer of a `GET` or `HEAD` to a file of the serving Version: its
    /// head decided by `crate::static_site`, its body (none for a `HEAD`, a
    /// `304`, a `412` or a `416`) read from the platform database as it is
    /// sent. Nothing of the Application's code runs and no engine process
    /// is asked for.
    fn static_answer(
        &self,
        method: &Method,
        request: &HeaderMap,
        found: crate::static_site::Matched<'_>,
        from: StaticFrom,
        in_flight: &InFlight,
        control: Option<&SentControl>,
    ) -> Response<Sent> {
        let crate::static_site::Matched { path, file } = found;
        let reply = crate::static_site::reply(path, file, request);
        let mut response = match (reply.body, method) {
            (Some(span), &Method::GET) if span.length > 0 => {
                let crate::static_serve::Streaming { chunks, reader } = match from {
                    StaticFrom::Database => crate::static_serve::body(
                        Arc::clone(&self.registry),
                        in_flight.application.clone(),
                        file.clone(),
                        span,
                    ),
                    StaticFrom::Disk(place) => crate::static_serve::disk_body(place, span),
                };
                Response::new(Sent::Stream(SentStream::new(
                    chunks,
                    control.cloned(),
                    Some(Arc::clone(&in_flight.stop)),
                    vec![reader],
                )))
            }
            _ => Response::new(Sent::Whole(Full::new(Bytes::new()))),
        };
        *response.status_mut() = reply.status;
        for (name, value) in reply.headers {
            response.headers_mut().insert(name, value);
        }
        response.extensions_mut().insert(StaticServed);
        response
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
        // The connection's side of a body being sent, put there by
        // crate::server; absent in the local run's in-process requests,
        // which have no connection to end.
        let control = parts.extensions.remove::<SentControl>();
        let known = Known {
            request: id.as_str(),
            application: None,
            version: None,
            user: None,
            method: parts.method.as_str(),
            path: parts.uri.path(),
        };

        let Some(HostName { name: host, port }) = parts.headers.get(HOST).and_then(host_name)
        else {
            return finish(
                &known,
                own(StatusCode::BAD_REQUEST, "Bad request: no Host header.\n"),
            );
        };
        let stated = match crate::sign_in::stated(&*self.sign_in, &parts) {
            Ok(stated) => stated,
            Err(refusal) => return finish(&known, *refusal),
        };
        let name = name_under(&host, &self.domain);
        enum Source {
            Foreground(Origin),
            Reserved(Arc<Claim>, Arc<crate::platform_db::PlatformDatabase>),
        }
        let (user, source) = if let Some(job) = parts.extensions.remove::<Dispatch>() {
            if Some(job.claim.application.as_str()) != name || job.user.id != job.claim.user {
                return finish(&known, no_application());
            }
            (job.user, Source::Reserved(job.claim, job.database))
        } else {
            match self.foreground(&parts, stated, name, port).await {
                Ok((user, origin)) => (user, Source::Foreground(origin)),
                Err(refusal) => return finish(&known, *refusal),
            }
        };
        // After the sign-in: a request from another origin than the
        // Application's own is refused, its code not run.
        if from_another_origin(
            &parts.method,
            &parts.headers,
            &self.public.origin(&host, port),
        ) {
            let known = Known {
                user: Some(user.id.as_str()),
                ..known
            };
            return finish(
                &known,
                own(
                    StatusCode::FORBIDDEN,
                    "Refused: this request comes from another origin than the Application's own.\n",
                ),
            );
        }
        // The Application as memory holds it (no round trip to the
        // platform database): who can open it and which Version serves.
        // Memory that does not know it now (a write whose answer was lost)
        // reads it back, and nothing is served on a guess meanwhile.
        let application = name.and_then(|n| ApplicationName::new(n).ok());
        // All the readings of this request share one limit, from the first.
        let mut deadline: Option<tokio::time::Instant> = None;
        let ForRequest {
            mut found,
            mut stop,
        } = match &application {
            Some(name) => self.registry.find_for_request(name),
            None => ForRequest {
                found: Found::NoSuchApplication,
                stop: None,
            },
        };
        if let (Found::NotKnown, Some(name)) = (&found, &application) {
            let until = *deadline.get_or_insert_with(read_back_deadline);
            found = match self.registry.read_back(name, until).await {
                // Still not held (a forgetting while it was read): not
                // known, never a guess.
                Ok(_) => {
                    let again = self.registry.find_for_request(name);
                    stop = again.stop;
                    again.found
                }
                Err(error) => {
                    // A write on its way is no failure: it is waited out by
                    // asking again at a later request.
                    if error.code() != Some(&SqlState::LOCK_NOT_AVAILABLE) {
                        log::report(&crate::platform_db::PlatformDatabaseFailed {
                            error: error.to_string(),
                        });
                    }
                    Found::NotKnown
                }
            };
        }
        let kept = match found {
            Found::Known(kept) => kept,
            Found::NotKnown => {
                let known = Known {
                    user: Some(user.id.as_str()),
                    application: application.as_ref(),
                    ..known
                };
                return finish(&known, application_unknown());
            }
            Found::NoSuchApplication => {
                let known = Known {
                    user: Some(user.id.as_str()),
                    ..known
                };
                return finish(&known, no_application());
            }
        };
        // One not shared with the User is the `403`, before the Application
        // is handed anything, and before its serving Version is looked for.
        // While it hangs on the members of a Group of the platform memory
        // does not know (a write whose answer was lost), `503` as for an
        // Application memory does not know: nobody is served on a guess.
        let opens = if self.decides_opening {
            kept.opens(&user, &self.registry.membership())
        } else {
            Reach::In
        };
        if let (Reach::Unknown, Some(name)) = (opens, &application) {
            let known = Known {
                user: Some(user.id.as_str()),
                application: Some(name),
                ..known
            };
            return finish(&known, application_unknown());
        }
        if opens == Reach::Out
            && let Some(name) = &application
        {
            let known = Known {
                user: Some(user.id.as_str()),
                application: Some(name),
                ..known
            };
            let answer = if asks_for_a_page(&parts) {
                self.not_shared_page(name, user.id.as_str(), port).await
            } else {
                not_shared(name)
            };
            return finish(&known, answer);
        }
        // Disabled by a Platform administrator: told so, after the `403`
        // (only someone who can open it learns it) and before whether a
        // Version serves. Nothing of its code runs.
        if let Some(name) = &application
            && kept.disabled()
        {
            let known = Known {
                user: Some(user.id.as_str()),
                application: Some(name),
                ..known
            };
            let answer = self
                .disabled_answer(&parts, name, user.id.as_str(), port)
                .await;
            return finish(&known, answer);
        }
        // Memory knows it, so it was answered with its stop.
        let stop = stop.unwrap_or_default();
        // The request holds this Version until it ends, whatever is sent
        // meanwhile.
        let Some(serving) = kept.serving().map(Arc::clone) else {
            let known = Known {
                user: Some(user.id.as_str()),
                ..known
            };
            return finish(&known, no_application());
        };
        // The Grants memory does not know on the Resources this Version
        // declares are read back before any of its code runs, so that once a
        // write of them is settled the next request's operations are decided
        // by the Grants the database has. With nothing forgotten this costs
        // one atomic load. Readings not done in time leave those Grants not
        // known: their operations are refused `grants-unknown`.
        if self.resources.any_grants_unknown() {
            let until = *deadline.get_or_insert_with(read_back_deadline);
            for declared in serving.declared.resources.keys() {
                if let Some(resource) = self.resources.get(declared)
                    && !resource.grants_known()
                {
                    self.resources.read_back(&resource, until).await;
                }
            }
        }
        // The request's stated length, read here for the request: a put of
        // its own body checks the file's bound against it before a byte is
        // read ("Storage: Bounds"). The `413` it may call for is answered
        // after every other check, the method's `405` included (below).
        let stated_length = parts
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse::<u64>().ok());
        let origin = match source {
            Source::Foreground(origin) => origin,
            Source::Reserved(claim, database) => {
                if !serving.declared.jobs.contains(claim.name()) {
                    return finish(&known, no_application());
                }
                match claim.begin(&database, id).await {
                    Start::Begun(event) => Origin::Job(event),
                    Start::AuthorityEnded => return finish(&known, not_signed_in_refusal()),
                    Start::Obsolete => {
                        let mut response = not_signed_in_refusal();
                        response.extensions_mut().insert(ResultOfRun::Obsolete);
                        return finish(&known, response);
                    }
                    Start::Deferred(cause) => {
                        let mut response = unavailable();
                        response.extensions_mut().insert(ResultOfRun::Later(cause));
                        return finish(&known, response);
                    }
                }
            }
        };
        let in_flight = Arc::new(InFlight {
            origin,
            request: id.shared(),
            user,
            application: serving.application.clone(),
            version: serving.version,
            declared: Arc::clone(&serving.declared),
            transactions: Transactions::default(),
            collected: Collected::default(),
            bodies: std::sync::Arc::new(crate::storage::bodies::Bodies::default()),
            calls: std::sync::Arc::new(crate::gateway::RequestCalls),
            // The request's stated length: a put of its own body checks
            // the file's bound against it before a byte is read.
            content_length: stated_length,
            streams: std::sync::OnceLock::new(),
            stop,
            fetches: crate::outbound::Turns::default(),
            ends: std::sync::OnceLock::new(),
        });
        let known = Known {
            user: Some(in_flight.user.id.as_str()),
            application: Some(&in_flight.application),
            version: Some(serving.version),
            ..known
        };

        // The seven methods the code is handed, in any case of letters, as
        // the runtime's request read them before.
        let Some(http_method) = RequestMethod::of(&parts.method.as_str().to_ascii_uppercase())
        else {
            return finish(
                &known,
                own(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.\n"),
            );
        };
        // A stated length over the bound is `413` before the code runs
        // (blackbox/CONTRACT.md, "What an Application is handed"), after
        // every other check: a request that is not signed in, not shared
        // with its User, to an Application that is disabled or not there,
        // or with a method the platform does not hand on, is answered as
        // that, whatever length it states. A body that states none has its
        // bound checked as it is read, by the pump: it fails the stream,
        // and the request is answered `413` when the answer has not been
        // decided yet.
        if stated_length.is_some_and(|stated| {
            stated > u64::try_from(MAX_REQUEST_BODY_BYTES).unwrap_or(u64::MAX)
        }) {
            return finish(
                &known,
                own(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "The request body is too large.\n",
                ),
            );
        }
        // A `GET` or `HEAD` that a static file of the serving Version
        // answers is answered here, after everything above and before the
        // code is asked (blackbox/CONTRACT.md, "Static files: Serving").
        if matches!(parts.method, Method::GET | Method::HEAD) {
            let wants = crate::static_site::Wants::of(&parts.headers);
            if let Some(folder) = parts
                .extensions
                .get::<crate::static_serve::LocalFolder>()
                .cloned()
            {
                // The local run: the folder as it is on the disk now.
                if let Some(located) = folder.0.find(parts.uri.path(), wants)
                    && let Ok(file) = crate::static_serve::Disk::describe(located.place).await
                {
                    let response = self.static_answer(
                        &parts.method,
                        &parts.headers,
                        crate::static_site::Matched {
                            path: located.path,
                            file: &file,
                        },
                        StaticFrom::Disk(located.place.to_path_buf()),
                        &in_flight,
                        control.as_ref(),
                    );
                    return finish(&known, response);
                }
            } else if let Some(site) = serving.site.as_deref()
                && let Some(found) = site.lookup(parts.uri.path(), wants)
            {
                let response = self.static_answer(
                    &parts.method,
                    &parts.headers,
                    found,
                    StaticFrom::Database,
                    &in_flight,
                    control.as_ref(),
                );
                return finish(&known, response);
            }
        }
        // The body is handed to the runtime as a stream, fed from the
        // connection as the code reads it: nothing is collected here, and
        // the checks above came before its first byte. A request with no
        // body (or `content-length: 0`) is `None`, as before. Nothing is
        // read, and no clock runs, until the body is asked for (the code's
        // first read, or the response taking it to send): the request's
        // body streams say when that is, on `asked`.
        let AskedChannel {
            signal: asked_tx,
            asked: asked_rx,
        } = BodyAsked::channel();
        let (body, mut pump) = if body.is_end_stream() {
            (IncomingBody::None, None)
        } else {
            // Bound: `BODY_CHUNKS` chunks; when the channel is full the pump
            // waits, so the connection is read only as the code (or the
            // body's sending) takes its chunks.
            let (chunks_tx, chunks_rx) = mpsc::channel(BODY_CHUNKS);
            let pump = Pump::start(body, chunks_tx, self.max_request_body_bytes, asked_rx);
            (IncomingBody::Stream(chunks_rx), Some(pump))
        };
        remove_reserved_headers(&mut parts.headers);
        tool_credentials::remove_credentials(&mut parts.headers);
        cookies::remove_platform_cookies(&mut parts.headers);
        let path_and_query = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        let request = Incoming {
            method: http_method,
            url: Address {
                scheme: Scheme::Http,
                host: Host::Under {
                    label: serving.application.as_str(),
                    domain: &self.domain,
                },
                port: None,
                path: path_and_query,
            }
            .text(),
            headers: for_application(&parts.headers),
            body,
        };

        // While the code answers, the connection's own life limit waits:
        // the request's limits bound this time (`request-time` up to 300 s).
        let answering = control.as_ref().map(SentControl::answering);
        let outcome = self
            .runner
            .run(Arc::clone(&in_flight), serving, request, asked_tx)
            .await;
        drop(answering);
        // How the body ended, when it has: a failure found before the
        // answer was decided is the platform's to answer for, whatever the
        // code did; one found later ends the connection, which the client
        // can tell by the `content-length` it was promised.
        let body_failed = pump.as_ref().and_then(Pump::ended);
        let ran = matches!(
            outcome,
            Outcome::Answered(_)
                | Outcome::Failed
                | Outcome::Limit(_)
                | Outcome::Stopped { given: true }
        );
        // Disabled while it was in flight, whatever its code did: answered
        // as a disabled Application is, unless its answer had begun to go.
        let outcome = if in_flight.stop.is_stopped() {
            Outcome::Stopped { given: ran }
        } else {
            outcome
        };
        let platform_answer = match body_failed {
            Some(BodyEnd::TooLarge) => Some((
                StatusCode::PAYLOAD_TOO_LARGE,
                "The request body is too large.\n",
            )),
            Some(BodyEnd::Stalled) => Some((
                StatusCode::REQUEST_TIMEOUT,
                "The request body did not arrive in time.\n",
            )),
            Some(BodyEnd::Ended | BodyEnd::Gone | BodyEnd::GivenUp) | None => None,
        };
        // A disable comes first (CONTRACT.md, "What an Application is
        // handed"): a request to an Application disabled meanwhile is
        // answered as disabled, also when its body had failed.
        let mut response = match (outcome, platform_answer) {
            (Outcome::Stopped { .. }, _) => self
                .disabled_answer(
                    &parts,
                    &in_flight.application,
                    in_flight.user.id.as_str(),
                    port,
                )
                .await
                .map(Sent::from),
            (_, Some((status, text))) => own(status, text).map(Sent::from),
            (Outcome::Answered(answer), None) => {
                // An answer with no body on the wire has none, whatever the
                // code answered (CONTRACT.md, "What an Application is
                // handed"): nothing is sent, a `204` carries no
                // `content-length`, and a body given back is not asked for.
                let bodiless = parts.method == Method::HEAD || matches!(answer.status, 204 | 304);
                // The length the platform states for a body it sends
                // itself: a file's size; `None` for the request's own body
                // given back (its stated one, or none and the body is sent
                // chunked).
                let answer_length = match &answer.body {
                    AnswerBody::Streamed { length, .. } => *length,
                    AnswerBody::Whole(_) => None,
                };
                // What a `HEAD` says of the length the same `GET` would
                // send is the representation's and frames nothing (no
                // body follows): the code's `content-length`, when it is
                // a number, is kept for a `HEAD` (a `204` and a `304`
                // carry none). CONTRACT.md, "Storage: Reading part of a
                // file": `serve` answers a `HEAD` with what `GET` would.
                let head_length = (parts.method == Method::HEAD
                    && !matches!(answer.status, 204 | 304))
                .then(|| {
                    answer
                        .headers
                        .iter()
                        .rev()
                        .find(|(name, _)| name == CONTENT_LENGTH)
                        .map(|(_, value)| value.clone())
                        .filter(|value| {
                            !value.as_bytes().is_empty()
                                && value.as_bytes().iter().all(u8::is_ascii_digit)
                        })
                })
                .flatten();
                let mut response = match answer.body {
                    AnswerBody::Whole(_) if bodiless => {
                        Response::new(Sent::Whole(Full::new(Bytes::new())))
                    }
                    AnswerBody::Whole(body) => Response::new(Sent::Whole(Full::new(body))),
                    AnswerBody::Streamed { .. } if bodiless => {
                        // Not asked for: the runtime closed the stream, and
                        // the pump (not moved into the response) is dropped
                        // with the request, so nothing is read from the
                        // client.
                        Response::new(Sent::Whole(Full::new(Bytes::new())))
                    }
                    AnswerBody::Streamed { chunks, held, .. } => {
                        // A body the host itself feeds, which the code did
                        // not read: the host sends it, and what feeds it
                        // goes on past the request's code — the connection's
                        // own pump for the request's body given back, the
                        // file's pump taken over by the answer for a
                        // Storage file's. The connection watches the sending
                        // (see crate::sent).
                        let mut owned = held;
                        if let Some(task) = pump.as_mut().and_then(Pump::take_task) {
                            owned.push(task);
                        }
                        Response::new(Sent::Stream(SentStream::new(
                            chunks,
                            control.clone(),
                            Some(Arc::clone(&in_flight.stop)),
                            owned,
                        )))
                    }
                };
                *response.status_mut() = StatusCode::from_u16(answer.status)
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                // How the answer is framed is the platform's: the code's own
                // framing headers are never sent (CONTRACT.md, "How a
                // response is framed").
                copy_headers(response.headers_mut(), &in_flight, answer.headers);
                if bodiless {
                    response.headers_mut().remove(CONTENT_LENGTH);
                    response.headers_mut().remove(TRANSFER_ENCODING);
                    if let Some(length) = head_length {
                        response.headers_mut().insert(CONTENT_LENGTH, length);
                    }
                } else if matches!(response.body(), Sent::Stream(_)) {
                    // The host sets `content-length` itself: the file's
                    // size for a file, whatever the code set; for the
                    // request's own body given back, the request's stated
                    // one, and when the request stated none, none — and
                    // the body is sent chunked.
                    match answer_length.or(stated_length) {
                        Some(length) => {
                            if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
                                response.headers_mut().insert(CONTENT_LENGTH, value);
                            }
                        }
                        None => {
                            response.headers_mut().remove(CONTENT_LENGTH);
                        }
                    }
                }
                response
            }
            (Outcome::Failed, None) => own(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The Application failed. The reason is in the program's log.\n",
            )
            .map(Sent::from),
            (Outcome::Limit(limit), None) => {
                // The fixed `500`, saying which limit (CONTRACT.md, "A
                // request ended at a limit"): the header's word is the
                // engine's, the sentence the page's, with no number.
                let page = LimitPage(limit);
                let mut response =
                    own(StatusCode::INTERNAL_SERVER_ERROR, page.sentence()).map(Sent::from);
                response
                    .headers_mut()
                    .insert(LIMIT_HEADER, HeaderValue::from_static(limit.word()));
                response.extensions_mut().insert(LimitReached(limit));
                response
            }
            // The busy answer, one for every want of room (the program's,
            // the Application's share, its engine process's) and for the
            // wait before a process that fell starts again.
            (Outcome::RetryAfter(seconds), None) => {
                let mut response = own(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Busy: try again shortly.\n",
                )
                .map(Sent::from);
                vibe_protocol::wire::retry_after_in(
                    response.headers_mut(),
                    std::time::Duration::from_secs(seconds),
                );
                response
            }
        };
        // The Application's code was given the request: its log entry,
        // made now and handed over without waiting, before the request
        // record. The head is decided now; a body it streams goes on after
        // this, and the records do not wait for it.
        if matches!(in_flight.origin, Origin::Job(_)) {
            response.extensions_mut().insert(Attempted);
        }
        if ran {
            self.logs.request_ended(
                &in_flight,
                &parts.method,
                parts.uri.path(),
                response.status(),
            );
            response.extensions_mut().insert(GivenToCode);
            if let Some(usage) = &self.usage {
                usage.count(&in_flight.application, in_flight.user.id.as_str());
            }
        }
        finish(&known, response)
    }
}

/// Internal request extension; no path, header or body constructs one.
#[derive(Clone)]
pub(crate) struct Dispatch {
    pub user: User,
    pub claim: Arc<Claim>,
    pub database: Arc<crate::platform_db::PlatformDatabase>,
}

/// Present on every reply after the durable start, including a runner
/// refusal. Before it a transient failure spends no attempt.
#[derive(Clone)]
pub(crate) struct Attempted;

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

/// The headers as the code is handed them: one value per name, repeated
/// headers joined as the Fetch standard joins them.
fn for_application(headers: &HeaderMap) -> Vec<HeaderText> {
    headers
        .keys()
        .map(|name| HeaderText {
            name: name.as_str().to_owned(),
            value: headers
                .get_all(name)
                .iter()
                .map(|value| String::from_utf8_lossy(value.as_bytes()))
                .collect::<Vec<_>>()
                .join(", "),
        })
        .collect()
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
    in_flight: &InFlight,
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
                application: &in_flight.application,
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
    Answered {
        response: response.map(Into::into),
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
    task: Option<OwnedTask>,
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
        Self {
            task: Some(task),
            ended,
        }
    }

    /// How the body ended, once it has; `None` while it is being read.
    fn ended(&self) -> Option<BodyEnd> {
        *self.ended.lock()
    }

    /// Takes the task, for a body the response sends itself: it must go on
    /// feeding the body after the request's code has ended.
    fn take_task(&mut self) -> Option<OwnedTask> {
        self.task.take()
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
