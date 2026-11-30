//! The service [`crate::server::serve`] drives: it tells, from the `Host`,
//! which surface a request is for, and hands it to that surface's axum
//! [`Router`] (ADR 0030). The routers are used as `tower` services only, never
//! through `axum::serve`: the connection, its bounds and its tasks stay in
//! [`crate::server`].
//!
//! **Batch 0, the strangler.** Each of the three surfaces the platform
//! routes itself (the API at `api.<domain>`, the Dashboard at
//! `dashboard.<domain>`, OIDC's sign-in at `auth.<domain>`) has a router whose
//! only route is its fallback, and the fallback is the old path,
//! [`Ingress::handle`]. A request's span, its `request` record and the
//! request id header are still made there, once, as before: nothing an
//! outsider can observe changes. What is left to the next batches is in
//! ADR 0030: the span and the record move here when a surface's identity is an
//! extractor and the old path no longer writes them for it.
//!
//! **What axum adds is taken off again.** A router, as the top of a request,
//! gives an answer whose body has an exact size a `content-length` it had not
//! (axum 0.8.9, `routing/route.rs`), and for `HEAD` swaps the body for an
//! empty one. Hyper alone does neither, so the old path's answer is noted as
//! it left it ([`Handled`]) and put back after the router ([`restore`]): no
//! header axum added, and for `HEAD` a body that is empty but says the size
//! the old body said.
//!
//! **An Application's request never enters axum.** A request for any other
//! host (an Application's, or one with no usable `Host`, which the old path
//! refuses) goes straight to [`Ingress::handle`] with its own body, as it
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
use axum::extract::Request;
use axum::handler::Handler as AxumHandler;
use axum::http::Method;
use axum::http::header::{CONTENT_LENGTH, HOST};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use hyper::body::{Frame, Incoming, SizeHint};
use tower::ServiceExt;

use crate::ingress::{self, Ingress};
use crate::origin::{API_NAME, AUTH_NAME, DASHBOARD_NAME};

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
    fn of(headers: &hyper::HeaderMap, domain: &str) -> Self {
        // One allocation: the lower-cased host. The old path reads and
        // lower-cases the `Host` again (`Ingress::serve`) until the
        // surface's identity moves into `hosts` (batch 1), after which
        // this is the only reading.
        let Some((host, _)) = headers.get(HOST).and_then(ingress::host_name) else {
            return Surface::Application;
        };
        match ingress::name_under(&host, domain) {
            Some(API_NAME) => Surface::Api,
            Some(DASHBOARD_NAME) => Surface::Dashboard,
            Some(AUTH_NAME) => Surface::Auth,
            _ => Surface::Application,
        }
    }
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
        // Not the old path's answer (a router's own: none yet).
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

/// The three routers, each with `fallback` as its only route.
#[derive(Clone)]
struct Routers {
    api: Router,
    dashboard: Router,
    auth: Router,
}

/// One surface's router: no route yet, only the old path as its fallback,
/// noted by [`note_handled`].
fn surface_router<H, T>(fallback: H) -> Router
where
    H: AxumHandler<T, ()>,
    T: 'static,
{
    Router::new().fallback_service(ServiceExt::<Request>::map_response(
        fallback.with_state(()),
        note_handled,
    ))
}

impl Routers {
    fn new<H, T>(fallback: H) -> Self
    where
        H: AxumHandler<T, ()> + Clone,
        T: 'static,
    {
        Self {
            api: surface_router(fallback.clone()),
            dashboard: surface_router(fallback.clone()),
            auth: surface_router(fallback),
        }
    }

    /// Answers `request` through the router of the surface its `Host` names
    /// under `domain`, or, for any other host, by `direct`, which keeps the
    /// request's own body and never meets a router.
    async fn answer<B, D, F>(&self, domain: &str, request: Request<B>, direct: D) -> Response
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
        D: FnOnce(Request<B>) -> F,
        F: Future<Output = Response>,
    {
        let router = match Surface::of(request.headers(), domain) {
            Surface::Api => &self.api,
            Surface::Dashboard => &self.dashboard,
            Surface::Auth => &self.auth,
            Surface::Application => return direct(request).await,
        };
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
        let routers = Routers::new(move |request: Request| {
            let ingress = Arc::clone(&old);
            async move { ingress.handle(request).await.into_response() }
        });
        Self { ingress, routers }
    }

    /// Answers one request off the wire.
    pub async fn answer(&self, request: Request<Incoming>) -> Response {
        self.routers
            .answer(&self.ingress.domain, request, |request| async {
                // Not through axum: the request keeps its own body.
                self.ingress.handle(request).await.map(Body::new)
            })
            .await
    }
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
        let routers = Routers::new(old);
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "api.example.test")
            .body(Body::empty())
            .expect("a request");
        routers
            .answer("example.test", request, |_| async {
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

    #[tokio::test]
    async fn an_applications_request_never_enters_a_router() {
        let routers = Routers::new(|_: Request| async {
            panic!("an Application's request entered a router");
            #[expect(unreachable_code, reason = "gives the closure its response type")]
            Response::new(Body::empty())
        });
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
                .answer("example.test", request, |_| async {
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
