//! The service [`crate::server::serve`] drives: it tells, from the `Host`,
//! which surface a request is for, and hands it to that surface's axum
//! [`Router`] (ADR 0030). The routers are used as `tower` services only, never
//! through `axum::serve`: the connection, its bounds and its tasks stay in
//! [`crate::server`].
//!
//! **The surfaces.** The API (`api.<domain>`), the Dashboard
//! (`dashboard.<domain>`, with `vibe serve`) and OIDC's sign-in address
//! (`auth.<domain>`, while OIDC is connected) are routed by axum alone: their
//! routers answer every path of theirs (the API's an unknown path with its own
//! `404`), and one layer ([`record`], the same for each surface; the surface
//! only says what a request with no randomness is answered with) makes the
//! span, writes the `request` record and sets the request id header, after a
//! malformed stand-in sign-in is refused ([`refuse_a_malformed_stand_in`] for
//! the pages; the API's gate does it for itself, through the same
//! [`crate::sign_in::stated`]). Step 4 of a sign-in, `/_vm/session`, is OIDC's on any
//! address under the domain but the API's: it is routed here, by its path, to
//! [`crate::oidc::routes::session_routes`], before the Dashboard's or an
//! Application's own handling of the request. What the old path
//! ([`Ingress::serve`], through [`direct`]) still answers is an Application's
//! request, and the sign-in address while OIDC is not connected (where it is
//! an Application's too); its id, span and `request` record are made by the
//! same [`recorded`] as a routed request's. What is left is in ADR 0030.
//!
//! **A `204` has no `content-length`.** A router gives an answer whose body
//! has an exact size a `content-length` it had not; a `204` never has one,
//! so it is taken off ([`no_length_on_no_content`]).
//!
//! **An Application's request never enters axum, but one path.** With OIDC
//! connected, a request for `/_vm/session` (any method) on an address under the
//! domain that has a name, an Application's or the Dashboard's, is answered by
//! the session router ([`crate::oidc::routes::session_routes`]), which does not
//! read its body: it is handed over wrapped as it came and dropped unread. Every
//! other request of an Application (and one with no usable `Host`, which the old
//! path refuses) goes straight to Ingress ([`direct`]) with its own body, as it
//! does today: its body is fed from the connection only when the code asks
//! (ADR 0030, decision of 2026-11-22), and no layer may hold it.
//!
//! **Bounds.** No queue and no task of its own: a request is answered in the
//! connection's task, and a router is a value cloned per request (a handful
//! of `Arc`s).

use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_LENGTH, HOST};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use hyper::HeaderMap;
use hyper::body::Incoming;
use tower::ServiceExt;

use crate::api::{self, Api, ApiHost, Caller, Callers, Unidentified};
use crate::dashboard;
use crate::ingress::{self, Answered, Ingress, Installed, JobOutcome, Known, REQUEST_ID_HEADER};
use crate::jobs::{Deferral, Dispatch, ResultOfRun};
use crate::log::{self, RequestFacts};
use crate::oidc;
use crate::origin::{API_NAME, AUTH_NAME, DASHBOARD_NAME, Reached};
use crate::request_id::RequestId;
use crate::sent::Sent;
use crate::sign_in::{SignIn, Stated};
use crate::user::User;

/// Which surface a request's `Host` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Surface {
    /// `api.<domain>`.
    Api,
    /// `dashboard.<domain>`.
    Dashboard,
    /// `auth.<domain>`.
    Auth,
    /// Anything else: an Application's address, or no usable `Host`. Never
    /// routed by axum.
    Application,
}

impl Surface {
    /// The surface a `Host` header names, under `domain`.
    #[cfg(test)]
    fn of(headers: &hyper::HeaderMap, domain: &str) -> Self {
        Self::reaching(reached_of(headers, domain).as_ref())
    }

    /// The surface of a request that arrived as `reached`.
    fn reaching(reached: Option<&Reached>) -> Self {
        match reached.and_then(|r| r.name.as_deref()) {
            Some(API_NAME) => Surface::Api,
            Some(DASHBOARD_NAME) => Surface::Dashboard,
            Some(AUTH_NAME) => Surface::Auth,
            _ => Surface::Application,
        }
    }
}

/// Where a request arrived, from its `Host`: `None` when it has none that
/// can be read (the old path refuses it).
fn reached_of(headers: &hyper::HeaderMap, domain: &str) -> Option<Reached> {
    // One allocation for the host, lower-cased; the name under the domain,
    // when there is one, is copied once a request.
    let ingress::HostName { name: host, port } = headers.get(HOST).and_then(ingress::host_name)?;
    let name = ingress::name_under(&host, domain).map(str::to_owned);
    Some(Reached { host, name, port })
}

/// What decides, for one request, which way it goes: whether OIDC is
/// connected (the sign-in address and every address's `/_vm/session` are its
/// then) and whether the program serves the Dashboard (`vibe serve`).
#[derive(Clone, Copy, Debug)]
struct Live {
    oidc_connected: bool,
    dashboard: bool,
}

/// `response`, after a router gave it back: a `204` never has a
/// `content-length` (the contract's, "An answer that has no body on the wire
/// has none"), which axum's finishing adds to an answer whose body has an
/// exact size. No router falls through to the old path any more, so this is
/// all that is left of what once put an old-path answer back as it was.
fn no_length_on_no_content(mut response: Response) -> Response {
    if response.status() == StatusCode::NO_CONTENT {
        response.headers_mut().remove(CONTENT_LENGTH);
    }
    response
}

/// The routers of the surfaces axum routes. Each answers every path of its
/// own, so nothing of theirs falls to the old path (what the old path still
/// answers for them is an Application's request: the sign-in address with
/// OIDC not connected, and the Dashboard where the program does not serve
/// one).
#[derive(Clone)]
struct Routers {
    api: Router,
    dashboard: Router,
    /// `None` without OIDC: the address is then an Application's.
    auth: Option<Router>,
    /// Step 4 of a sign-in on any address; `None` without OIDC.
    session: Option<Router>,
}

impl Live {
    /// Neither: what the tests with no OIDC and no Dashboard say.
    #[cfg(test)]
    const NONE: Self = Self {
        oidc_connected: false,
        dashboard: false,
    };
}

impl Routers {
    /// The routers: the API's is `api`; the pages' are put by
    /// [`Routers::with_pages`].
    fn new(api: Router) -> Self {
        Self {
            api,
            dashboard: Router::new(),
            auth: None,
            session: None,
        }
    }

    /// The routers of the pages: the Dashboard's, the sign-in address's and
    /// step 4's.
    fn with_pages(
        mut self,
        dashboard: Router,
        auth: Option<Router>,
        session: Option<Router>,
    ) -> Self {
        self.dashboard = dashboard;
        self.auth = auth;
        self.session = session;
        self
    }

    /// Answers `request` through the router of the surface its `Host` names
    /// under `domain`, or, for any other host, by `direct`, which keeps the
    /// request's own body and never meets a router. `live` says what the
    /// program is now.
    async fn answer<B, D, F>(
        &self,
        domain: &str,
        live: Live,
        mut request: Request<B>,
        direct: D,
    ) -> Response
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
        D: FnOnce(Request<B>) -> F,
        F: Future<Output = Response>,
    {
        let reached = reached_of(request.headers(), domain);
        let surface = Surface::reaching(reached.as_ref());
        // Step 4 of a sign-in is the platform's on an Application's address
        // and the Dashboard's, as any: nothing of an Application's request
        // is read for it.
        let step_four = live.oidc_connected
            && request.uri().path() == crate::oidc::path::OidcPattern::Session.word()
            && reached.as_ref().is_some_and(|r| r.name.is_some())
            && matches!(surface, Surface::Application | Surface::Dashboard);
        let router = match surface {
            Surface::Api => &self.api,
            _ if step_four => match &self.session {
                Some(router) => router,
                None => return direct(request).await,
            },
            Surface::Dashboard if live.dashboard => &self.dashboard,
            Surface::Auth if live.oidc_connected => match &self.auth {
                Some(router) => router,
                None => return direct(request).await,
            },
            Surface::Dashboard | Surface::Auth | Surface::Application => {
                return direct(request).await;
            }
        };
        if let Some(reached) = reached {
            request.extensions_mut().insert(reached);
        }
        // A router's error is `Infallible`.
        match router.clone().oneshot(request.map(Body::new)).await {
            Ok(response) => no_length_on_no_content(response),
            Err(never) => match never {},
        }
    }
}

/// The platform's request service: the three routers and the old path.
pub struct Hosts {
    installed: Arc<Installed>,
    routers: Routers,
}

impl Hosts {
    /// The service over `ingress`.
    pub(crate) fn new(installed: Arc<Installed>) -> Self {
        // The record layer is on every answer of the API, its `404` for a
        // path it does not have among them.
        let api =
            api::routes(Arc::clone(&installed)).layer(from_fn_with_state(Surfaced::Api, record));
        // The pages answer every path of theirs, so their layers wrap the
        // whole router: the stand-in's headers are read first (a malformed
        // one is refused before anything else), and the record is written
        // around it all.
        let dashboard = paged(
            Arc::clone(&installed),
            dashboard::routes::routes(Arc::clone(&installed)),
        );
        let auth = installed.ingress().oidc().map(|oidc| {
            paged(
                Arc::clone(&installed),
                oidc::routes::routes(Arc::clone(oidc)),
            )
        });
        let session = installed.ingress().oidc().map(|oidc| {
            paged(
                Arc::clone(&installed),
                oidc::routes::session_routes(Arc::clone(oidc)),
            )
        });
        let routers = Routers::new(api).with_pages(dashboard, auth, session);
        Self { installed, routers }
    }

    /// Answers one request off the wire.
    pub async fn answer(&self, request: Request<Incoming>) -> Response {
        let ingress = self.installed.ingress();
        let live = Live {
            oidc_connected: ingress.oidc().is_some_and(|oidc| oidc.uses_oidc()),
            dashboard: ingress.is_installed(),
        };
        self.routers
            .answer(ingress.domain(), live, request, |request| async {
                // Not through axum: the request keeps its own body.
                direct(ingress, request).await.map(Body::new)
            })
            .await
    }
}

/// What the routes of the API ask of the program: who is calling is read as
/// the old path reads it.
impl Callers for Installed {
    fn sign_in(&self) -> &dyn SignIn {
        self.ingress().sign_in()
    }

    fn identify(
        &self,
        headers: &HeaderMap,
        stated: Stated,
    ) -> impl Future<Output = Result<Caller, Unidentified>> + Send {
        self.api().identify(headers, stated)
    }

    fn is_administrator(&self, user: &User) -> bool {
        self.api().is_administrator(user)
    }

    fn role(&self, signed: &Arc<crate::api_login::SignedUser>) -> crate::api_login::Role {
        self.api().administrator_role(signed)
    }
}

impl ApiHost for Installed {
    fn api(&self) -> &Api {
        Installed::api(self)
    }
}

/// The one thing that differs between the surfaces for the layer that writes
/// the `request` record ([`record`]): what a request is answered with when
/// there is no randomness for its id.
#[derive(Clone, Copy, Debug)]
enum Surfaced {
    Api,
    Pages,
}

impl Surfaced {
    /// The answer for a request that could not be given an id (rule 19). The
    /// API answers `503` `unavailable` in its envelope (`api::ApiError` is
    /// private to `api`, so the answer is the one for what cannot be asked
    /// just now, `Unidentified`'s: the same status and reason, another
    /// sentence); a page answers as it does when the sign-in cannot be
    /// checked, the plain `503`.
    fn without_an_id(self) -> Response {
        match self {
            Self::Api => Unidentified::SignInUnreachable.into_response(),
            Self::Pages => crate::ingress::unavailable().map(Body::new),
        }
    }
}

/// The one layer around the routes of every surface axum routes (the API's
/// and each of the pages'). It makes the request's id and hands the rest to
/// [`recorded`], as [`direct`] does for an Application's request. The User
/// of the record is what the surface's gate left in [`RequestFacts`].
async fn record(State(surface): State<Surfaced>, mut request: Request, next: Next) -> Response {
    let Ok(id) = RequestId::fresh() else {
        return surface.without_an_id();
    };
    // What the gate learns of who asked, for the record.
    let facts = Arc::new(RequestFacts::default());
    request.extensions_mut().insert(Arc::clone(&facts));
    // Share the Arc with the handler while the request record keeps its id.
    request.extensions_mut().insert(id.clone());
    // The method and the path are copied because the request moves into the
    // route: once a request, for its record.
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let served = async move {
        let response = next.run(request).await;
        Answered {
            response,
            application: None,
            version: None,
            user: facts.user().map(str::to_owned),
        }
    };
    recorded(&id, &method, &path, served).await
}

/// An Application's request (and one with no usable `Host`, which
/// [`Ingress::serve`] refuses), answered by Ingress with its own body: the
/// same id, span and `request` record as a routed request's ([`recorded`]).
/// With no randomness there is no id, and the answer is the plain `503`
/// with no record, as for every surface.
pub(crate) async fn direct<B>(ingress: &Ingress, request: Request<B>) -> hyper::Response<Sent>
where
    B: hyper::body::Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let Ok(id) = RequestId::fresh() else {
        return ingress::unavailable().map(Sent::from);
    };
    // As in `record`: the request moves into Ingress; once a request, for
    // its record.
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let served = ingress.serve(request, &id);
    recorded(&id, &method, &path, served).await
}

/// A Job has the same request span as HTTP and its own typed outcome.
pub(crate) async fn job(
    ingress: &Ingress,
    database: &crate::platform_db::PlatformDatabase,
    dispatch: Dispatch<'_>,
) -> ResultOfRun {
    let Ok(id) = RequestId::fresh() else {
        return ResultOfRun::Later(Deferral::Dispatch);
    };
    let served = ingress.serve_job(database, dispatch, &id);
    recorded(&id, JobOutcome::METHOD.as_str(), JobOutcome::PATH, served)
        .await
        .result()
}

/// What every request answered goes through, once: `served` runs inside the
/// request's span (every record made while it is served carries the id; the
/// span goes with the future across awaits, never held as a guard), then
/// the `request` record is written and the request named on its answer.
async fn recorded<T: Recorded>(
    id: &RequestId,
    method: &str,
    path: &str,
    served: impl Future<Output = Answered<T>>,
) -> T {
    let span = log::request_span(id.as_str());
    let answered = tracing::Instrument::instrument(served, span).await;
    let known = Known {
        request: id.as_str(),
        application: answered.application.as_ref(),
        version: answered.version,
        user: answered.user.as_deref(),
        method,
        path,
    };
    finish_as_it_is(&known, answered.response)
}

log::record_type! {
    /// A request was answered: the one record of it, written last.
    RequestServed<'a> = "request", Info {
        request: &'a str,
        application: Option<&'a str>,
        version: Option<u64>,
        user: Option<&'a str>,
        method: &'a str,
        path: &'a str,
        status: u16,
        /// The limit the platform ended the request at (`x-vm-limit`);
        /// no member otherwise.
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<crate::boundary::EndLimit>,
        /// `true` for a request a static file answered, no member otherwise
        /// (a wire shape that is a bool).
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        r#static: bool,
    }
}

/// The observation of an answer is separate from how it was made.
trait Recorded {
    fn status_code(&self) -> StatusCode;
    fn limit(&self) -> Option<crate::boundary::EndLimit>;
    fn served_static(&self) -> bool {
        false
    }
    fn identify(&mut self, _id: &str) {}
}

impl<B> Recorded for hyper::Response<B> {
    fn status_code(&self) -> StatusCode {
        self.status()
    }

    fn limit(&self) -> Option<crate::boundary::EndLimit> {
        self.extensions()
            .get::<crate::ingress::LimitReached>()
            .map(|reached| reached.0)
    }

    fn served_static(&self) -> bool {
        self.extensions()
            .get::<crate::ingress::StaticServed>()
            .is_some()
    }

    fn identify(&mut self, id: &str) {
        if let Ok(id) = hyper::header::HeaderValue::from_str(id) {
            self.headers_mut().insert(
                hyper::header::HeaderName::from_static(REQUEST_ID_HEADER),
                id,
            );
        }
    }
}

impl Recorded for JobOutcome {
    fn status_code(&self) -> StatusCode {
        self.status()
    }

    fn limit(&self) -> Option<crate::boundary::EndLimit> {
        if let Self::Limited(limit) = self {
            Some(*limit)
        } else {
            None
        }
    }
}

/// Writes the request record, then names the request on an HTTP answer.
fn finish_as_it_is<T: Recorded>(known: &Known<'_>, mut response: T) -> T {
    log::report(&RequestServed {
        request: known.request,
        application: known.application.map(|name| name.as_str()),
        version: known.version,
        user: known.user,
        method: known.method,
        path: known.path,
        status: response.status_code().as_u16(),
        limit: response.limit(),
        r#static: response.served_static(),
    });
    response.identify(known.request);
    response
}

/// What a page's layer asks of the program: the sign-in in use, whose
/// stand-in headers it reads.
pub(crate) trait StandsIn: Send + Sync + 'static {
    fn stands_in(&self) -> &dyn SignIn;
}

impl StandsIn for Installed {
    fn stands_in(&self) -> &dyn SignIn {
        self.ingress().sign_in()
    }
}

/// The layers every router of the pages has, from the inside out: the
/// stand-in's headers are read first (a malformed one is refused before
/// anything else), and the record is written around it all.
pub(crate) fn paged<H: StandsIn>(host: Arc<H>, router: Router) -> Router {
    router
        .layer(from_fn_with_state(host, refuse_a_malformed_stand_in::<H>))
        .layer(from_fn_with_state(Surfaced::Pages, record))
}

/// What the pages' routers do before anything else: a stand-in sign-in that
/// is malformed is `400`, whatever the address and the path (the old path
/// reads the stand-in's headers before it looks at the address).
async fn refuse_a_malformed_stand_in<H: StandsIn>(
    State(host): State<Arc<H>>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    if let Err(refusal) = crate::sign_in::stated(host.stands_in(), &parts) {
        return (*refusal).map(Body::new);
    }
    next.run(Request::from_parts(parts, body)).await
}

/// What ADR 0030 and the design study assume of axum, written from its
/// documentation, are pinned here against the real crate (axum 0.8.9): each
/// test drives a router with `oneshot`, no socket. A later batch builds on
/// these facts; if axum changes one, the test says so before a route does.
///
/// To pin when the feature is enabled (not before): `Query` on a broken `%`
/// escape (feature `query`), and `CatchPanicLayer`'s answer to a handler's
/// panic (`tower-http`, `catch-panic`).
#[cfg(test)]
#[expect(
    clippy::disallowed_types,
    reason = "the facts are about axum itself, `Path` included: what it does with an escape is why `Named` exists"
)]
mod axum_facts {
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Path;
    use axum::http::{Method, Request, StatusCode, header};
    use axum::middleware::map_response;
    use axum::response::Response;
    use axum::routing::{get, post};
    use bytes::Bytes;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn say(router: Router, method: Method, uri: &str) -> (StatusCode, Response<Body>) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .expect("a request");
        let response = router.oneshot(request).await.expect("infallible");
        (response.status(), response)
    }

    async fn text(response: Response<Body>) -> String {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("a body")
            .to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn fine() -> &'static str {
        "fine"
    }

    async fn other() -> &'static str {
        "other"
    }

    async fn marked(mut response: Response) -> Response {
        response
            .headers_mut()
            .insert("x-layer", "ran".parse().expect("a value"));
        response
    }

    #[tokio::test]
    async fn a_method_without_a_handler_is_405_with_allow_listing_the_methods_it_has() {
        let router = Router::new().route("/x", get(fine));
        let (status, response) = say(router, Method::POST, "/x").await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        // `get` also answers HEAD: the list is `GET,HEAD`, no space.
        assert_eq!(response.headers()[header::ALLOW], "GET,HEAD");
        assert!(text(response).await.is_empty());

        let router = Router::new().route("/x", get(fine).post(fine));
        let (status, response) = say(router, Method::DELETE, "/x").await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET,HEAD,POST");

        let router = Router::new().route("/x", post(fine));
        let (_, response) = say(router, Method::GET, "/x").await;
        assert_eq!(response.headers()[header::ALLOW], "POST");
    }

    #[tokio::test]
    async fn a_method_routers_fallback_receives_the_methods_it_has_no_handler_for() {
        let router = Router::new().route("/x", get(fine).fallback(other));
        let (status, response) = say(router.clone(), Method::POST, "/x").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(response).await, "other");
        // A method it does have is not taken by the fallback.
        let (_, response) = say(router, Method::GET, "/x").await;
        assert_eq!(text(response).await, "fine");
    }

    #[tokio::test]
    async fn a_layer_on_a_method_router_also_wraps_its_fallback_and_route_layer_does_too() {
        let layered =
            Router::new().route("/x", get(fine).fallback(other).layer(map_response(marked)));
        let (_, response) = say(layered.clone(), Method::POST, "/x").await;
        assert_eq!(
            response.headers().get("x-layer"),
            Some(&"ran".parse().expect("v"))
        );
        let (_, response) = say(layered, Method::GET, "/x").await;
        assert_eq!(
            response.headers().get("x-layer"),
            Some(&"ran".parse().expect("v"))
        );

        // `route_layer` on the router wraps the routes it has, including the
        // method router's fallback, and not the router's own fallback.
        let routed = Router::new()
            .route("/x", get(fine).fallback(other))
            .route_layer(map_response(marked))
            .fallback(other);
        let (_, response) = say(routed.clone(), Method::POST, "/x").await;
        assert_eq!(
            response.headers().get("x-layer"),
            Some(&"ran".parse().expect("v")),
            "route_layer wraps a method router's fallback"
        );
        let (_, response) = say(routed, Method::GET, "/nowhere").await;
        assert!(
            response.headers().get("x-layer").is_none(),
            "route_layer does not wrap the router's fallback"
        );
    }

    #[tokio::test]
    async fn the_routers_fallback_gets_unknown_paths_and_layer_wraps_it() {
        let router = Router::new()
            .route("/x", get(fine))
            .fallback(other)
            .layer(map_response(marked));
        let (status, response) = say(router.clone(), Method::GET, "/nowhere").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            response.headers().get("x-layer"),
            Some(&"ran".parse().expect("v"))
        );
        assert_eq!(text(response).await, "other");
        // Any method: the fallback answers every method on an unknown path.
        let (_, response) = say(router, Method::DELETE, "/a/b/c").await;
        assert_eq!(text(response).await, "other");
    }

    #[tokio::test]
    async fn a_known_path_with_another_method_is_405_even_with_a_router_fallback() {
        let router = Router::new().route("/x", get(fine)).fallback(other);
        let (status, response) = say(router, Method::POST, "/x").await;
        // The router's fallback is for paths no route matches: a matched
        // path with a missing method stays the method router's 405.
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET,HEAD");
    }

    /// A body whose size is not told (hyper's default hint).
    struct Inexact(Option<Bytes>);

    impl hyper::body::Body for Inexact {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
            std::task::Poll::Ready(self.0.take().map(|b| Ok(hyper::body::Frame::data(b))))
        }
    }

    /// A body that fails the test when it is polled.
    struct Untouchable;

    impl hyper::body::Body for Untouchable {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
            panic!("the body was polled");
        }
    }

    #[tokio::test]
    async fn head_on_a_get_route_runs_the_handler_sends_no_body_and_synthesizes_content_length() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let ran = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&ran);
        let router = Router::new()
            .route(
                "/exact",
                get(move || {
                    let counted = Arc::clone(&counted);
                    async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        ([("x-ran", "yes")], "fine")
                    }
                }),
            )
            .route("/empty", get(|| async {}))
            .route(
                "/inexact",
                get(|| async { Response::new(Body::new(Inexact(Some(Bytes::from("abc"))))) }),
            );
        let (status, response) = say(router.clone(), Method::HEAD, "/exact").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ran.load(Ordering::SeqCst), 1, "the handler ran for HEAD");
        assert_eq!(response.headers()["x-ran"], "yes");
        // Added by axum from the body's exact size, before the body is dropped.
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "4");
        assert!(text(response).await.is_empty());

        // An empty exact body: `content-length: 0` is added, for HEAD and GET.
        for method in [Method::HEAD, Method::GET] {
            let (_, response) = say(router.clone(), method, "/empty").await;
            assert_eq!(response.headers()[header::CONTENT_LENGTH], "0");
        }
        // GET with an exact body: the header is added too.
        let (_, response) = say(router.clone(), Method::GET, "/exact").await;
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "4");
        // A body of no told size: no header, and GET's body is not touched.
        let (_, response) = say(router.clone(), Method::HEAD, "/inexact").await;
        assert!(response.headers().get(header::CONTENT_LENGTH).is_none());
        assert!(text(response).await.is_empty());
        let (_, response) = say(router, Method::GET, "/inexact").await;
        assert!(response.headers().get(header::CONTENT_LENGTH).is_none());
        assert_eq!(text(response).await, "abc");
    }

    #[tokio::test]
    async fn head_on_a_route_with_a_method_fallback_runs_the_get_handler_not_the_fallback() {
        async fn by_get() -> ([(&'static str, &'static str); 1], &'static str) {
            ([("x-ran", "get")], "fine")
        }
        async fn by_fallback() -> ([(&'static str, &'static str); 1], &'static str) {
            ([("x-ran", "fallback")], "other")
        }
        let router = Router::new().route("/x", get(by_get).fallback(by_fallback));
        let (_, response) = say(router.clone(), Method::HEAD, "/x").await;
        assert_eq!(response.headers()["x-ran"], "get");
        let (_, response) = say(router, Method::POST, "/x").await;
        assert_eq!(response.headers()["x-ran"], "fallback");
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Marker(u8);

    #[tokio::test]
    async fn extensions_inserted_before_the_router_reach_the_fallback_and_a_matched_handler() {
        async fn seen(request: axum::extract::Request) -> String {
            format!("{:?}", request.extensions().get::<Marker>())
        }
        let router = Router::new().route("/x", get(seen)).fallback(seen);
        for uri in ["/x", "/nowhere"] {
            let request = Request::builder()
                .uri(uri)
                .extension(Marker(7))
                .body(Body::empty())
                .expect("a request");
            let response = router.clone().oneshot(request).await.expect("infallible");
            assert_eq!(text(response).await, "Some(Marker(7))", "{uri}");
        }
    }

    #[test]
    fn body_new_over_an_exact_body_keeps_its_size_hint_and_end() {
        use hyper::body::Body as _;
        let whole = http_body_util::Full::new(Bytes::from("hello"));
        let boxed = Body::new(whole);
        assert_eq!(boxed.size_hint().exact(), Some(5));
        assert!(!boxed.is_end_stream());
        let empty = Body::new(http_body_util::Full::new(Bytes::new()));
        assert_eq!(empty.size_hint().exact(), Some(0));
        assert!(empty.is_end_stream());
        let told_nothing = Body::new(Inexact(None));
        assert_eq!(told_nothing.size_hint().exact(), None);
    }

    #[tokio::test]
    async fn an_unrouted_path_without_a_fallback_is_an_empty_404() {
        let router = Router::new().route("/x", get(fine));
        let (status, response) = say(router, Method::GET, "/nowhere").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(text(response).await.is_empty());
    }

    #[tokio::test]
    async fn an_extractor_of_parts_that_refuses_runs_before_the_body_is_polled() {
        use axum::extract::FromRequestParts;
        use axum::response::IntoResponse;

        struct Refuses;

        impl<S: Send + Sync> FromRequestParts<S> for Refuses {
            type Rejection = Response;

            async fn from_request_parts(
                _: &mut axum::http::request::Parts,
                _: &S,
            ) -> Result<Self, Response> {
                Err((StatusCode::FORBIDDEN, "refused").into_response())
            }
        }

        async fn handler(_: Refuses, _body: Bytes) -> &'static str {
            "never"
        }
        let router = Router::new().route("/x", post(handler));
        let request = Request::builder()
            .method(Method::POST)
            .uri("/x")
            .body(Body::new(Untouchable))
            .expect("a request");
        let response = router.oneshot(request).await.expect("infallible");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(text(response).await, "refused");
    }

    #[tokio::test]
    async fn path_decodes_an_escape_and_refuses_a_broken_one_with_400() {
        async fn echo(Path(name): Path<String>) -> String {
            name
        }
        let router = Router::new().route("/a/{name}", get(echo));
        // `%61` is read as `a`: a name is not "as sent".
        let (status, response) = say(router.clone(), Method::GET, "/a/%61bc").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(response).await, "abc");
        // An escaped slash stays inside the segment.
        let (status, response) = say(router.clone(), Method::GET, "/a/x%2Fy").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(response).await, "x/y");
        // A broken escape is kept as text, not refused.
        let (status, response) = say(router.clone(), Method::GET, "/a/%zz").await;
        assert_eq!(
            (status, text(response).await),
            (StatusCode::OK, "%zz".to_owned())
        );
        // A byte that is not UTF-8 once decoded is a rejection.
        let (status, _) = say(router.clone(), Method::GET, "/a/%ff").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // An empty segment is no match.
        let (status, _) = say(router, Method::GET, "/a/").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

#[cfg(test)]
mod surface_tests {
    use super::*;
    use axum::http::HeaderValue;

    fn of(host: Option<&str>) -> Surface {
        let mut headers = hyper::HeaderMap::new();
        if let Some(host) = host {
            headers.insert(HOST, HeaderValue::from_str(host).expect("a header value"));
        }
        Surface::of(&headers, "example.test")
    }

    #[test]
    fn a_host_names_the_surface_under_the_domain() {
        assert_eq!(of(Some("api.example.test")), Surface::Api);
        assert_eq!(of(Some("API.example.test:8443")), Surface::Api);
        assert_eq!(of(Some("dashboard.example.test")), Surface::Dashboard);
        assert_eq!(of(Some("auth.example.test:80")), Surface::Auth);
    }

    #[test]
    fn any_other_host_is_an_applications_and_never_routed_by_axum() {
        assert_eq!(of(Some("notes.example.test")), Surface::Application);
        assert_eq!(of(Some("x.api.example.test")), Surface::Application);
        assert_eq!(of(Some("example.test")), Surface::Application);
        assert_eq!(of(Some("api.other.test")), Surface::Application);
        assert_eq!(of(Some("")), Surface::Application);
        assert_eq!(of(None), Surface::Application);
    }

    fn reached(values: &[&[u8]]) -> Option<Reached> {
        let mut headers = hyper::HeaderMap::new();
        for value in values {
            headers.append(
                HOST,
                HeaderValue::from_bytes(value).expect("a header value"),
            );
        }
        reached_of(&headers, "example.test")
    }

    fn surface_of(values: &[&[u8]]) -> Surface {
        Surface::reaching(reached(values).as_ref())
    }

    // The same reading the old path made of the `Host` (`host_name`,
    // `name_under`): these are what a crafted value comes to.
    #[test]
    fn with_two_host_headers_the_first_decides() {
        assert_eq!(
            surface_of(&[b"api.example.test", b"notes.example.test"]),
            Surface::Api
        );
        assert_eq!(
            surface_of(&[b"notes.example.test", b"api.example.test"]),
            Surface::Application
        );
    }

    #[test]
    fn a_trailing_dot_or_a_deeper_or_other_name_is_an_applications() {
        for value in [
            &b"api.example.test."[..],
            b"dashboard.example.test.",
            b"a.api.example.test",
            b"apiexample.test",
            b"api.example.test.evil.test",
            b"api.example.test:abc",
        ] {
            assert_eq!(surface_of(&[value]), Surface::Application, "{value:?}");
        }
    }

    #[test]
    fn a_port_is_the_digits_after_the_last_colon_and_is_not_part_of_the_name() {
        assert_eq!(
            reached(&[b"api.example.test:8443"]).and_then(|r| r.port),
            Some(8443)
        );
        assert_eq!(surface_of(&[b"auth.example.test:8443"]), Surface::Auth);
        // Too large for a port, or empty: no port, still that host.
        for value in [&b"api.example.test:99999"[..], b"api.example.test:"] {
            let found = reached(&[value]).expect("a host");
            assert_eq!(
                (found.host.as_str(), found.port),
                ("api.example.test", None)
            );
            assert_eq!(Surface::reaching(Some(&found)), Surface::Api);
        }
    }

    #[test]
    fn the_name_is_read_in_lower_case_and_trimmed_and_a_value_that_is_no_text_is_none() {
        let found = reached(&[b"  DASHBOARD.Example.TEST:80 "]).expect("a host");
        assert_eq!(found.host, "dashboard.example.test");
        assert_eq!(found.name.as_deref(), Some("dashboard"));
        assert_eq!(found.port, Some(80));
        assert!(reached(&[b"\xff\xfe.example.test"]).is_none());
        assert!(reached(&[b" "]).is_none());
        assert!(reached(&[b":8080"]).is_none());
        assert!(reached(&[]).is_none());
        assert_eq!(Surface::reaching(None), Surface::Application);
    }
}

/// What the layers every router of the pages has do around the real routes
/// of the Dashboard (with the test's host): which `request` record is
/// written, for whom, and the id header.
#[cfg(test)]
mod page_layer_tests {
    use super::*;
    use crate::dashboard::routes::routes;
    use crate::dashboard::routes_tests::Fake;
    use crate::sign_in::StandInSignIn;
    use http_body_util::BodyExt;

    impl StandsIn for Fake {
        fn stands_in(&self) -> &dyn SignIn {
            &StandInSignIn
        }
    }

    /// The status, the id header and the `request` records one request makes.
    fn go(method: &str, uri: &str, headers: &[(&str, String)]) -> (StatusCode, bool, Vec<String>) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .extension(Reached {
                host: "dashboard.example.test".to_owned(),
                name: Some("dashboard".to_owned()),
                port: None,
            });
        for (name, value) in headers {
            request = request.header(*name, value.as_str());
        }
        let request = request.body(Body::empty()).expect("a request");
        let mut done = None;
        let lines = crate::log::captured_in_tests(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            done = Some(runtime.block_on(async {
                let router = paged(Arc::new(Fake), routes(Arc::new(Fake)));
                let response = router.oneshot(request).await.expect("infallible");
                let status = response.status();
                let id = response.headers().contains_key("x-vm-request-id");
                drop(response.into_body().collect().await);
                (status, id)
            }));
        });
        let (status, id) = done.expect("an answer");
        let records = lines
            .into_iter()
            .filter(|line| line.contains(r#""event":"request""#))
            .collect();
        (status, id, records)
    }

    #[test]
    fn a_refusal_of_the_gate_after_the_sign_in_knows_the_user_and_before_it_does_not() {
        let ada = ("x-vm-stand-in-user", "ada".to_owned());
        // 403 (another origin): the User is known.
        let (status, id, records) = go(
            "POST",
            "/",
            &[ada.clone(), ("origin", "http://evil.test".to_owned())],
        );
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(id);
        assert_eq!(records.len(), 1, "{records:?}");
        assert!(
            records[0].contains(r#""user":"ada""#) && records[0].contains(r#""status":403"#),
            "{}",
            records[0]
        );
        // 403 for an administrator's page (not one): the User is known too.
        let (status, _, records) = go("GET", "/admin", std::slice::from_ref(&ada));
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(records[0].contains(r#""user":"ada""#), "{}", records[0]);
        // 404 and 405 of a route: the User is known.
        for (method, uri, wanted) in [("GET", "/nowhere", 404), ("PUT", "/", 405)] {
            let (status, _, records) = go(method, uri, std::slice::from_ref(&ada));
            assert_eq!(status.as_u16(), wanted);
            assert!(records[0].contains(r#""user":"ada""#), "{}", records[0]);
        }
        // 401: nobody is known.
        let (status, id, records) = go("GET", "/", &[]);
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(id);
        assert!(
            records[0].contains(r#""user":null"#) && records[0].contains(r#""status":401"#),
            "{}",
            records[0]
        );
        // 401 even from another origin: the sign-in is asked first.
        let (status, _, records) = go("POST", "/", &[("origin", "http://evil.test".to_owned())]);
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(records[0].contains(r#""user":null"#), "{}", records[0]);
    }

    #[test]
    fn a_malformed_stand_in_is_400_before_the_gate_whatever_the_path_and_is_recorded_without_a_user()
     {
        for (method, uri) in [
            ("GET", "/"),
            ("POST", "/applications/notes/sharing"),
            ("GET", "/nowhere"),
            ("GET", "/admin/x"),
        ] {
            let (status, id, records) = go(method, uri, &[("x-vm-stand-in-user", "a".repeat(300))]);
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}");
            assert!(id, "{method} {uri}");
            assert_eq!(records.len(), 1);
            assert!(
                records[0].contains(r#""user":null"#) && records[0].contains(r#""status":400"#),
                "{}",
                records[0]
            );
        }
    }
}

/// The old path's answers through the routers `Hosts::new` builds (the same
/// `Routers`, with a test fallback in place of the ingress): what axum adds
/// is taken off again, and an Application's request never meets a router.
#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use axum::http::{HeaderValue, Method, StatusCode};
    use http_body_util::BodyExt;

    async fn text(response: Response) -> String {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The API's router with two routes of its own, as `Hosts::new` builds
    /// it (the record layer on every answer).
    fn with_routes() -> Routers {
        let routes = Router::new()
            .route(
                "/v1/empty",
                axum::routing::get(|| async { StatusCode::NO_CONTENT }),
            )
            .route("/v1/said", axum::routing::get(|| async { "said" }))
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(from_fn_with_state(Surfaced::Api, record));
        Routers::new(routes)
    }

    async fn through_routes(method: Method, path: &str) -> Response {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "api.example.test")
            .body(Body::empty())
            .expect("a request");
        with_routes()
            .answer("example.test", Live::NONE, request, |_| async {
                panic!("an API request went the direct way")
            })
            .await
    }

    #[tokio::test]
    async fn a_route_of_the_api_names_its_request_and_takes_axums_finishing() {
        let response = through_routes(Method::GET, "/v1/said").await;
        let id = response.headers()[ingress::REQUEST_ID_HEADER]
            .to_str()
            .expect("text");
        assert!(uuid::Uuid::parse_str(id).is_ok(), "{id}");
        assert_eq!(response.headers()[CONTENT_LENGTH], "4");
        assert_eq!(text(response).await, "said");
        // `HEAD` of a route: axum's own finishing, the size and no body.
        let response = through_routes(Method::HEAD, "/v1/said").await;
        assert_eq!(response.headers()[CONTENT_LENGTH], "4");
        assert!(text(response).await.is_empty());
        // A `204` never has a `content-length`.
        let response = through_routes(Method::GET, "/v1/empty").await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert!(response.headers().contains_key(ingress::REQUEST_ID_HEADER));
    }

    #[tokio::test]
    async fn a_path_without_a_route_of_the_api_is_its_own_404_and_names_its_request() {
        let response = through_routes(Method::GET, "/v1/nothing").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().contains_key(ingress::REQUEST_ID_HEADER));
    }

    #[tokio::test]
    async fn an_applications_request_never_enters_a_router() {
        let routers = Routers::new(Router::new());
        for host in [
            Some("notes.example.test"),
            Some("x.api.example.test"),
            Some("example.test"),
            Some("api.other.test"),
            None,
        ] {
            let mut request = Request::builder().uri("/");
            if let Some(host) = host {
                request = request.header(HOST, host);
            }
            let request = request.body(Body::empty()).expect("a request");
            let response = routers
                .answer("example.test", Live::NONE, request, |_| async {
                    let mut response = Response::new(Body::empty());
                    response
                        .headers_mut()
                        .insert("x-direct", HeaderValue::from_static("yes"));
                    response
                })
                .await;
            assert_eq!(response.headers()["x-direct"], "yes", "{host:?}");
        }
    }
}

/// Which router a request goes to: by host, by what is live now, and for
/// step 4 of a sign-in by path. Each router says its own name.
#[cfg(test)]
mod page_routing_tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use http_body_util::BodyExt;

    fn built(auth: bool) -> Routers {
        let says = |name: &'static str| Router::new().fallback(move || async move { name });
        Routers {
            api: says("api"),
            dashboard: says("dashboard"),
            auth: auth.then(|| says("auth")),
            session: auth.then(|| says("session")),
        }
    }

    async fn went_to(routers: &Routers, live: Live, host: Option<&str>, path: &str) -> String {
        let mut request = Request::builder().uri(path);
        if let Some(host) = host {
            request = request.header(HOST, host);
        }
        let request = request.body(Body::empty()).expect("a request");
        let response = routers
            .answer("example.test", live, request, |_| async {
                (StatusCode::OK, "direct").into_response()
            })
            .await;
        let bytes = response.into_body().collect().await.expect("a body");
        String::from_utf8_lossy(&bytes.to_bytes()).into_owned()
    }

    const LIVE: Live = Live {
        oidc_connected: true,
        dashboard: true,
    };

    #[tokio::test]
    async fn each_host_goes_to_its_surface_and_an_application_never_enters_a_router() {
        let routers = built(true);
        for (host, path, wanted) in [
            ("api.example.test", "/v1/me", "api"),
            ("api.example.test", "/_vm/session", "api"),
            ("dashboard.example.test", "/", "dashboard"),
            ("auth.example.test:8443", "/sign-in", "auth"),
            ("notes.example.test", "/", "direct"),
            ("notes.example.test", "/anything", "direct"),
            ("other.test", "/_vm/session", "direct"),
        ] {
            assert_eq!(
                went_to(&routers, LIVE, Some(host), path).await,
                wanted,
                "{host}{path}"
            );
        }
        assert_eq!(went_to(&routers, LIVE, None, "/").await, "direct");
    }

    #[tokio::test]
    async fn step_four_is_the_platforms_on_an_applications_address_and_the_dashboards() {
        let routers = built(true);
        for host in ["notes.example.test", "dashboard.example.test"] {
            assert_eq!(
                went_to(&routers, LIVE, Some(host), "/_vm/session").await,
                "session",
                "{host}"
            );
            // Only that path, exactly.
            assert_ne!(
                went_to(&routers, LIVE, Some(host), "/_vm/session/").await,
                "session",
                "{host}"
            );
        }
    }

    #[tokio::test]
    async fn without_oidc_connected_the_sign_in_address_and_step_four_are_an_applications() {
        let off = Live {
            oidc_connected: false,
            ..LIVE
        };
        let routers = built(true);
        assert_eq!(
            went_to(&routers, off, Some("auth.example.test"), "/sign-in").await,
            "direct"
        );
        assert_eq!(
            went_to(&routers, off, Some("notes.example.test"), "/_vm/session").await,
            "direct"
        );
        // And with none built at all (the program has no installation key).
        let none = built(false);
        assert_eq!(
            went_to(&none, LIVE, Some("auth.example.test"), "/sign-in").await,
            "direct"
        );
        assert_eq!(
            went_to(&none, LIVE, Some("notes.example.test"), "/_vm/session").await,
            "direct"
        );
    }

    #[tokio::test]
    async fn the_dashboard_is_served_only_where_the_program_serves_one() {
        let routers = built(true);
        let off = Live {
            dashboard: false,
            ..LIVE
        };
        assert_eq!(
            went_to(&routers, off, Some("dashboard.example.test"), "/").await,
            "direct"
        );
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::log::{Severity, pin};

    #[test]
    fn the_request_record_is_written_as_it_was() {
        pin(
            &RequestServed {
                request: "r1",
                application: Some("notes"),
                version: Some(3),
                user: None,
                method: "GET",
                path: "/x",
                status: 200,
                limit: None,
                r#static: false,
            },
            Severity::Info,
            r#"{"application":"notes","event":"request","method":"GET","path":"/x","request":"r1","status":200,"time_ms":0,"user":null,"version":3}"#,
        );
        pin(
            &RequestServed {
                request: "r2",
                application: None,
                version: None,
                user: Some("u"),
                method: "POST",
                path: "/",
                status: 404,
                limit: None,
                r#static: false,
            },
            Severity::Info,
            r#"{"application":null,"event":"request","method":"POST","path":"/","request":"r2","status":404,"time_ms":0,"user":"u","version":null}"#,
        );
        pin(
            &RequestServed {
                request: "r3",
                application: Some("notes"),
                version: Some(3),
                user: Some("u"),
                method: "GET",
                path: "/spin",
                status: 500,
                limit: Some(crate::boundary::EndLimit::Cpu),
                r#static: false,
            },
            Severity::Info,
            r#"{"application":"notes","event":"request","limit":"cpu","method":"GET","path":"/spin","request":"r3","status":500,"time_ms":0,"user":"u","version":3}"#,
        );
    }
}
