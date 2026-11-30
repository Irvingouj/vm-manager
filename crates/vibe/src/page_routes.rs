//! The one way the platform's own pages (the Dashboard's and the sign-in
//! address's) are routed (ADR 0030): a route constructor and a gate, which a
//! surface fills in with what is its own ([`Surface`]).
//!
//! A surface registers each route once, in its `routes()`, as
//! `PageRoute::new().reading(..).posting(..).finish()`: `reading` is `GET`
//! and `HEAD` (the page without its body for `HEAD`), `posting` is `POST`,
//! and every other method, and a path with no name in it where the route has
//! `{name}`, is refused by the one fallback this makes, which asks the
//! surface for its page ([`Surface::refused`]) and says nothing else.
//!
//! The gate ([`gated`]) is a layer **outside** the router, so it decides
//! before the path and the method do, on every path: the surface's
//! [`Surface::admit`] says yes or answers. axum names the methods of a path
//! in `Allow` on any answer it gives for a method the path does not take;
//! the gate takes that header off every answer, but a `405` of a surface
//! that says `Allow` ([`Surface::SAYS_ALLOW`]), which is the page's own.
//!
//! Only the pages come here: an Application's requests never enter axum
//! (crate::hosts).

use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::handler::Handler;
use axum::http::header::ALLOW;
use axum::http::request::Parts;
use axum::http::{Extensions, HeaderValue, Method, StatusCode};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter};
use tower::Layer;

use crate::page_input::EmptyName;
use crate::route_table::{Head, Taking, allow_header};

/// What a route's own fallback refuses with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// No such page (a path with no name in it where the route has one).
    NotFound,
    /// The route does not take the method; `allow` is the methods it takes,
    /// written as the contract writes them ([`allow_header`]).
    MethodNotAllowed { allow: HeaderValue },
}

/// A surface of pages: what it asks of the program, how it refuses, and what
/// its gate lets through.
pub(crate) trait Surface: 'static {
    /// What the handlers and the gate ask of the program.
    type Host: Send + Sync + 'static;
    /// What the surface refuses with, written by its one `IntoResponse`.
    type Error: IntoResponse;
    /// Whether the `405` page of the surface says `Allow`.
    const SAYS_ALLOW: bool;

    /// The surface's refusal for `refusal`, for the person the gate found
    /// (what it left in `extensions`).
    fn refused(host: &Self::Host, extensions: &Extensions, refusal: Refusal) -> Self::Error;

    /// Everything the surface refuses before its routes decide anything, in
    /// its order: `Ok` lets the request on (the gate may leave what the
    /// handlers need in `parts.extensions`), else the answer.
    fn admit(
        host: &Self::Host,
        parts: &mut Parts,
    ) -> impl Future<Output = Result<(), Response>> + Send;
}

/// A route of a surface, built the one way ([`Taking`], which the API's routes
/// are built of too): the methods it takes, and the refusal of every other.
pub(crate) struct PageRoute<S: Surface> {
    taking: Taking<Arc<S::Host>>,
    surface: PhantomData<fn() -> S>,
}

impl<S: Surface> PageRoute<S> {
    pub(crate) fn new() -> Self {
        Self {
            // `HEAD` answers as `GET` on the pages, without the body.
            taking: Taking::new(Head::WithGet),
            surface: PhantomData,
        }
    }

    /// `GET` and `HEAD`, which answer alike (`HEAD` without the body).
    pub(crate) fn reading<T: 'static>(mut self, handler: impl Handler<T, Arc<S::Host>>) -> Self {
        self.taking = self.taking.take(
            MethodFilter::GET.or(MethodFilter::HEAD),
            &[Method::GET, Method::HEAD],
            handler,
        );
        self
    }

    pub(crate) fn posting<T: 'static>(mut self, handler: impl Handler<T, Arc<S::Host>>) -> Self {
        self.taking = self
            .taking
            .take(MethodFilter::POST, &[Method::POST], handler);
        self
    }

    /// The route, with every method it does not take refused with the
    /// surface's `405` and the `Allow` of the ones it does.
    pub(crate) fn finish(self) -> MethodRouter<Arc<S::Host>> {
        let allow = allow_header(self.taking.methods());
        self.taking
            .refuse_others(
                move |State(host): State<Arc<S::Host>>,
                      empty: EmptyName,
                      parts: Parts,
                      _: Method| {
                    // A header value is shared, not copied.
                    let allow = allow.clone();
                    async move {
                        // A path with no name in it is no page.
                        let refusal = if empty.0 {
                            Refusal::NotFound
                        } else {
                            Refusal::MethodNotAllowed { allow }
                        };
                        S::refused(&host, &parts.extensions, refusal).into_response()
                    }
                },
            )
            .into_router()
    }

    /// The route, with every method it does not take answered by `refusal`
    /// (a surface's step that has its own words for it).
    pub(crate) fn finish_with<T: 'static>(
        self,
        refusal: impl Handler<T, Arc<S::Host>>,
    ) -> MethodRouter<Arc<S::Host>> {
        self.taking.refuse_others(refusal).into_router()
    }
}

/// `pages` behind the surface's gate, which is outside the router.
pub(crate) fn gated<S: Surface>(host: Arc<S::Host>, pages: Router) -> Router {
    Router::new().fallback_service(from_fn_with_state(host, gate::<S>).layer(pages))
}

async fn gate<S: Surface>(
    State(host): State<Arc<S::Host>>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    if let Err(refusal) = S::admit(&host, &mut parts).await {
        return refusal;
    }
    let mut response = next.run(Request::from_parts(parts, body)).await;
    if !(S::SAYS_ALLOW && response.status() == StatusCode::METHOD_NOT_ALLOWED) {
        response.headers_mut().remove(ALLOW);
    }
    response
}

/// `router` with no `Allow` on any answer, for a step that is behind no gate
/// (an Application's `/_vm/session`).
pub(crate) fn without_allow(router: Router) -> Router {
    async fn strip(request: Request, next: Next) -> Response {
        let mut response = next.run(request).await;
        response.headers_mut().remove(ALLOW);
        response
    }
    Router::new().fallback_service(from_fn(strip).layer(router))
}
