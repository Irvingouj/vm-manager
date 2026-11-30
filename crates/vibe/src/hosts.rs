//! The service [`crate::server::serve`] drives: it tells, from the `Host`,
//! which surface a request is for, and hands it to that surface's axum
//! [`Router`] (ADR 0030). The routers are used as `tower` services only, never
//! through `axum::serve`: the connection, its bounds and its tasks stay in
//! [`crate::server`].
//!
//! **The surfaces.** The Dashboard (`dashboard.<domain>`, with `vibe serve`)
//! and OIDC's sign-in address (`auth.<domain>`, while OIDC is connected) are
//! routed by axum alone: their routers answer every path of theirs, and their
//! layers make the span, write the `request` record and set the request id
//! header ([`record_page_request`]), after a malformed stand-in sign-in is
//! refused ([`refuse_a_malformed_stand_in`]). Step 4 of a sign-in,
//! `/_vm/session`, is OIDC's on any address under the domain but the API's: it
//! is routed here, by its path, to [`crate::oidc::routes::session_routes`],
//! before the Dashboard's or an Application's own handling of the request.
//! What the old path ([`Ingress::handle`]) still answers is an Application's
//! request, and the sign-in address while OIDC is not connected (where it is an
//! Application's too). The API's router has routes of its own
//! ([`crate::api::routes`]) and the old path as the fallback of the paths not
//! moved yet: its routes get [`record_request`], and the old path writes its
//! own. What is left is in ADR 0030.
//!
//! **What axum adds is taken off again.** A router, as the top of a request,
//! gives an answer whose body has an exact size a `content-length` it had not
//! (axum 0.8.9, `routing/route.rs`), and for `HEAD` swaps the body for an
//! empty one. Hyper alone does neither, so the old path's answer is noted as
//! it left it ([`Handled`]) and put back after the router ([`restore`]): no
//! header axum added, and for `HEAD` a body that is empty but says the size
//! the old body said.
//!
//! **An Application's request never enters axum, but one path.** With OIDC
//! connected, a request for `/_vm/session` (any method) on an address under the
//! domain that has a name, an Application's or the Dashboard's, is answered by
//! the session router ([`crate::oidc::routes::session_routes`]), which does not
//! read its body: it is handed over wrapped as it came and dropped unread. Every
//! other request of an Application (and one with no usable `Host`, which the old
//! path refuses) goes straight to [`Ingress::handle`] with its own body, as it
//! does today: its body is fed from the connection only when the code asks
//! (ADR 0030, decision of 2026-11-22), and no layer may hold it.
//!
//! **Bounds.** No queue and no task of its own: a request is answered in the
//! connection's task, and a router is a value cloned per request (a handful
//! of `Arc`s).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::handler::Handler as AxumHandler;
use axum::http::header::{CONTENT_LENGTH, HOST};
use axum::http::{Method, StatusCode};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use hyper::HeaderMap;
use hyper::body::{Frame, Incoming, SizeHint};
use tower::ServiceExt;

use crate::api::{self, Api, ApiHost, Caller, Callers, RequestFacts, Unidentified};
use crate::dashboard;
use crate::ingress::{self, Ingress, Known, finish_as_it_is};
use crate::oidc;
use crate::origin::{API_NAME, AUTH_NAME, DASHBOARD_NAME, Reached};
use crate::page_input::Visited;
use crate::sign_in::{SignIn, SignedIn};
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
    let (host, port) = headers.get(HOST).and_then(ingress::host_name)?;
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

/// How the old path's answer left it, kept in the answer's extensions across
/// the router: whether it had set a `content-length`, and what its body said
/// of its size.
#[derive(Clone, Debug)]
struct Handled {
    had_content_length: bool,
    size: SizeHint,
}

/// Notes how `response` is, as the old path made it.
fn note_handled(mut response: Response) -> Response {
    let handled = Handled {
        had_content_length: response.headers().contains_key(CONTENT_LENGTH),
        size: hyper::body::Body::size_hint(response.body()),
    };
    response.extensions_mut().insert(handled);
    response
}

/// An empty body that says the size another had: what a `HEAD` answer's
/// body is put back as (it is never sent; the connection reads its size).
struct Said(SizeHint);

impl hyper::body::Body for Said {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        self.0.exact() == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        self.0
    }
}

/// `response`, as the old path made it, after a router gave it back for a
/// request with `method`: no `content-length` the router added, and a `HEAD`
/// answer's body saying again the size the old body said.
fn restore(method: &Method, mut response: Response) -> Response {
    let Some(handled) = response.extensions_mut().remove::<Handled>() else {
        // Not the old path's answer: a route's own, which takes axum's
        // finishing, but for a `204`, which never has a `content-length`.
        if response.status() == StatusCode::NO_CONTENT {
            response.headers_mut().remove(CONTENT_LENGTH);
        }
        return response;
    };
    if !handled.had_content_length {
        response.headers_mut().remove(CONTENT_LENGTH);
    }
    if method == Method::HEAD {
        *response.body_mut() = Body::new(Said(handled.size));
    }
    response
}

/// The routers of the surfaces axum routes. The API's has the old path as the
/// fallback of the paths it has no route of yet; the Dashboard's and the
/// sign-in address's answer every path of theirs themselves, so nothing of
/// theirs falls to the old path (what the old path still answers for them is
/// an Application's request: the sign-in address with OIDC not connected, and
/// the Dashboard where the program does not serve one).
#[derive(Clone)]
struct Routers {
    api: Router,
    dashboard: Router,
    /// `None` without OIDC: the address is then an Application's.
    auth: Option<Router>,
    /// Step 4 of a sign-in on any address; `None` without OIDC.
    session: Option<Router>,
}

/// `routes`, with the old path as the fallback of the paths they do not have,
/// noted by [`note_handled`].
fn with_fallback<H, T>(routes: Router, fallback: H) -> Router
where
    H: AxumHandler<T, ()>,
    T: 'static,
{
    routes.fallback_service(ServiceExt::<Request>::map_response(
        fallback.with_state(()),
        note_handled,
    ))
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
    /// The routers: the API's with `api` as its routes and `fallback` for
    /// the rest; the pages' are put by [`Routers::with_pages`].
    fn new<H, T>(fallback: H, api: Router) -> Self
    where
        H: AxumHandler<T, ()> + Clone,
        T: 'static,
    {
        Self {
            api: with_fallback(api, fallback),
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
            && request.uri().path() == crate::oidc::SESSION_PATH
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
        let method = request.method().clone();
        // A router's error is `Infallible`.
        match router.clone().oneshot(request.map(Body::new)).await {
            Ok(response) => restore(&method, response),
            Err(never) => match never {},
        }
    }
}

/// The platform's request service: the three routers and the old path.
pub struct Hosts {
    ingress: Arc<Ingress>,
    routers: Routers,
}

impl Hosts {
    /// The service over `ingress`.
    pub fn new(ingress: Arc<Ingress>) -> Self {
        let old = Arc::clone(&ingress);
        // The record layer is on the routes only, not on the fallback: the
        // old path writes its own.
        let api = api::routes(Arc::clone(&ingress)).route_layer(from_fn(record_request));
        // The pages answer every path of theirs, so their layers wrap the
        // whole router: the stand-in's headers are read first (a malformed
        // one is refused before anything else), and the record is written
        // around it all.
        let dashboard = paged(
            Arc::clone(&ingress),
            dashboard::routes::routes(Arc::clone(&ingress)),
        );
        let auth = ingress
            .oidc
            .as_ref()
            .map(|oidc| paged(Arc::clone(&ingress), oidc::routes::routes(Arc::clone(oidc))));
        let session = ingress.oidc.as_ref().map(|oidc| {
            paged(
                Arc::clone(&ingress),
                oidc::routes::session_routes(Arc::clone(oidc)),
            )
        });
        let routers = Routers::new(
            move |request: Request| {
                let ingress = Arc::clone(&old);
                async move { ingress.handle(request).await.into_response() }
            },
            api,
        )
        .with_pages(dashboard, auth, session);
        Self { ingress, routers }
    }

    /// Answers one request off the wire.
    pub async fn answer(&self, request: Request<Incoming>) -> Response {
        let live = Live {
            oidc_connected: self
                .ingress
                .oidc
                .as_ref()
                .is_some_and(|oidc| oidc.connected().is_some()),
            dashboard: self.ingress.decides_opening,
        };
        self.routers
            .answer(&self.ingress.domain, live, request, |request| async {
                // Not through axum: the request keeps its own body.
                self.ingress.handle(request).await.map(Body::new)
            })
            .await
    }
}

/// What the routes of the API ask of the program: who is calling is read as
/// the old path reads it.
impl Callers for Ingress {
    fn sign_in(&self) -> &dyn SignIn {
        &*self.sign_in
    }

    fn identify(
        &self,
        headers: &HeaderMap,
        stated: SignedIn,
    ) -> impl Future<Output = Result<Caller, Unidentified>> + Send {
        self.api.identify(headers, stated)
    }

    fn is_administrator(&self, user: &User) -> bool {
        self.api.is_administrator(user)
    }
}

impl ApiHost for Ingress {
    fn api(&self) -> &Api {
        &self.api
    }
}

/// The layer around the routes of the API: what [`Ingress::handle`] does
/// around every request it answers, once, for a request a route answers. It
/// makes the request's id, opens its span (every record made while the
/// request is served carries the id), and, after the answer is made, writes
/// the `request` record and names the request on the answer.
async fn record_request(mut request: Request, next: Next) -> Response {
    // No randomness is no id: the API answers as it does for a platform it
    // cannot reach, `503` `unavailable` in its envelope (rule 19).
    let Ok(id) = crate::random::uuid() else {
        return api::ApiError::NoRandomness.into_response();
    };
    let id: Arc<str> = id.to_string().into();
    let span = crate::log::request_span(&id);
    // What the gate learns of who asked, for the record.
    let facts = Arc::new(RequestFacts::default());
    request.extensions_mut().insert(Arc::clone(&facts));
    // The method and the path are copied because the request moves into the
    // route: once a request, for its record.
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let served = async move {
        let response = next.run(request).await;
        let known = Known {
            request: &id,
            application: None,
            version: None,
            user: facts.user(),
            method: &method,
            path: &path,
        };
        finish_as_it_is(&known, response)
    };
    tracing::Instrument::instrument(served, span).await
}

/// What a page's layer asks of the program: the sign-in in use, whose
/// stand-in headers it reads.
pub(crate) trait StandsIn: Send + Sync + 'static {
    fn stands_in(&self) -> &dyn SignIn;
}

impl StandsIn for Ingress {
    fn stands_in(&self) -> &dyn SignIn {
        &*self.sign_in
    }
}

/// The layers every router of the pages has, from the inside out: the
/// stand-in's headers are read first (a malformed one is refused before
/// anything else), and the record is written around it all.
pub(crate) fn paged<H: StandsIn>(host: Arc<H>, router: Router) -> Router {
    router
        .layer(from_fn_with_state(host, refuse_a_malformed_stand_in::<H>))
        .layer(from_fn(record_page_request))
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
    if let SignedIn::Malformed(_) = host.stands_in().user_of(&parts) {
        return crate::sign_in::malformed_refusal().map(Body::new);
    }
    next.run(Request::from_parts(parts, body)).await
}

/// [`record_request`] for the pages: the same span, record and header, the
/// User from what the surface's gate learned ([`Visited`]).
async fn record_page_request(mut request: Request, next: Next) -> Response {
    // No randomness is no id: a page answers as it does when the sign-in
    // cannot be checked, the plain `503` (rule 19).
    let Ok(id) = crate::random::uuid() else {
        return crate::ingress::unavailable().map(Body::new);
    };
    let id: Arc<str> = id.to_string().into();
    let span = crate::log::request_span(&id);
    let visited = Arc::new(Visited::default());
    request.extensions_mut().insert(Arc::clone(&visited));
    // The method and the path are copied because the request moves into the
    // route: once a request, for its record.
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let served = async move {
        let response = next.run(request).await;
        let known = Known {
            request: &id,
            application: None,
            version: None,
            user: visited.user(),
            method: &method,
            path: &path,
        };
        finish_as_it_is(&known, response)
    };
    tracing::Instrument::instrument(served, span).await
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
    use axum::http::{HeaderValue, StatusCode};
    use http_body_util::BodyExt;

    /// A body of no told size.
    struct Inexact(Option<Bytes>);

    impl hyper::body::Body for Inexact {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            Poll::Ready(self.0.take().map(|b| Ok(Frame::data(b))))
        }
    }

    /// The old path stand-in: answers by the request's path.
    async fn old(request: Request) -> Response {
        match request.uri().path() {
            "/empty" => Response::new(Body::empty()),
            "/sized" => Response::new(Body::from("hello")),
            "/stated" => {
                let mut response = Response::new(Body::from("hello"));
                response
                    .headers_mut()
                    .insert(CONTENT_LENGTH, HeaderValue::from_static("5"));
                response
            }
            _ => Response::new(Body::new(Inexact(Some(Bytes::from("streamed"))))),
        }
    }

    async fn asked(method: Method, path: &str) -> Response {
        let routers = Routers::new(old, Router::new());
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "api.example.test")
            .body(Body::empty())
            .expect("a request");
        routers
            .answer("example.test", Live::NONE, request, |_| async {
                panic!("an API request went the direct way")
            })
            .await
    }

    async fn text(response: Response) -> String {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn head_with_an_empty_body_has_no_content_length() {
        let response = asked(Method::HEAD, "/empty").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert!(text(response).await.is_empty());
    }

    #[tokio::test]
    async fn head_keeps_what_the_old_path_set_and_the_size_its_body_said() {
        let response = asked(Method::HEAD, "/stated").await;
        assert_eq!(response.headers()[CONTENT_LENGTH], "5");
        let response = asked(Method::HEAD, "/sized").await;
        // Not set by the old path: not set now; the body, empty, says 5.
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert_eq!(
            hyper::body::Body::size_hint(response.body()).exact(),
            Some(5)
        );
        assert!(text(response).await.is_empty());
        // And a streamed one says nothing, as before.
        let response = asked(Method::HEAD, "/streamed").await;
        assert_eq!(hyper::body::Body::size_hint(response.body()).exact(), None);
    }

    #[tokio::test]
    async fn get_with_an_exact_body_is_unchanged() {
        let response = asked(Method::GET, "/sized").await;
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert_eq!(
            hyper::body::Body::size_hint(response.body()).exact(),
            Some(5)
        );
        assert_eq!(text(response).await, "hello");
        let response = asked(Method::GET, "/stated").await;
        assert_eq!(response.headers()[CONTENT_LENGTH], "5");
        let response = asked(Method::GET, "/empty").await;
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
    }

    #[tokio::test]
    async fn get_with_a_streamed_body_passes_it_through_whole_and_unbuffered() {
        let response = asked(Method::GET, "/streamed").await;
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert_eq!(hyper::body::Body::size_hint(response.body()).exact(), None);
        assert_eq!(text(response).await, "streamed");
    }

    /// The API's router with two routes of its own, as `Hosts::new` builds
    /// it (the record layer on the routes only).
    fn with_routes() -> Routers {
        let routes = Router::new()
            .route(
                "/v1/empty",
                axum::routing::get(|| async { StatusCode::NO_CONTENT }),
            )
            .route("/v1/said", axum::routing::get(|| async { "said" }))
            .route_layer(from_fn(record_request));
        Routers::new(old, routes)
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
    async fn a_path_without_a_route_goes_to_the_old_path_which_names_its_own_request() {
        let response = through_routes(Method::GET, "/v1/applications").await;
        // The stand-in for the old path answers, with the old rules: no
        // header of the new layer, and what axum would add taken off.
        assert!(response.headers().get(ingress::REQUEST_ID_HEADER).is_none());
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert_eq!(text(response).await, "streamed");
    }

    #[tokio::test]
    async fn an_applications_request_never_enters_a_router() {
        let routers = Routers::new(
            |_: Request| async {
                panic!("an Application's request entered a router");
                #[expect(unreachable_code, reason = "gives the closure its response type")]
                Response::new(Body::empty())
            },
            Router::new(),
        );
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
