//! The routes of the sign-in address (`auth.<domain>`) and of an
//! Application's `/_vm/session`, built the one way (ADR 0030): each is
//! registered once in [`routes`] or [`session_routes`] through
//! [`PageRoute`], which takes the methods it has (`GET` also answers
//! `HEAD`, as it always did) and refuses every other with the sign-in
//! address's `405` page. What this address refuses before any route decides
//! is in [`gate`], in the contract's order: a request from another origin
//! (`403`, plain text), then, when OIDC is not connected, the `404` page; the
//! stand-in's headers are read, and a malformed one refused, by the service
//! that routes (crate::hosts) before a request comes here.
//!
//! A query and a form are read by [`PageQuery`] and [`PageForm`]; a refusal
//! that is no page of a route's own is a [`PageError`], written in its one
//! `IntoResponse`, and the words and statuses are the pages' as they were.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::handler::Handler;
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter};
use bytes::Bytes;
use http_body_util::Full;
use tower::Layer;

use super::connection::Connected;
use super::{CallbackParams, Oidc, SessionParams, SignInParams, pages};
use crate::origin::{Reached, from_another_origin};
use crate::page_input::{At, FormError, PageForm, PageQuery};

type Answer = hyper::Response<Full<Bytes>>;

/// What the routes of the sign-in address ask of the program: the OIDC
/// in use, and the few facts the gate decides on. Implemented by [`Oidc`],
/// and by a scripted one in the tests.
pub(crate) trait SignInHost: Send + Sync + 'static {
    /// The OIDC sign-in the handlers call. A test that reaches it fails:
    /// what needs the database is pinned by the black-box files.
    fn oidc(&self) -> &Oidc;

    /// Whether a connection is in use.
    fn is_connected(&self) -> bool;

    /// The sign-in address as a browser reaches it, with `port`.
    fn auth_origin(&self, port: Option<u16>) -> String;

    /// An Application's address as a browser reaches it, with `port`.
    fn app_origin(&self, application: &str, port: Option<u16>) -> String;

    /// The installation's domain, which every page names.
    fn domain(&self) -> &str;
}

impl SignInHost for Oidc {
    fn oidc(&self) -> &Oidc {
        self
    }

    fn is_connected(&self) -> bool {
        self.connected().is_some()
    }

    fn auth_origin(&self, port: Option<u16>) -> String {
        Oidc::auth_origin(self, port)
    }

    fn app_origin(&self, application: &str, port: Option<u16>) -> String {
        Oidc::app_origin(self, application, port)
    }

    fn domain(&self) -> &str {
        &self.domain
    }
}

/// What the sign-in address refuses with, outside the pages of a route's own.
/// Its `status` is an exhaustive match; its words are the pages'.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PageError {
    /// `403`, plain text: the request is from another origin than the
    /// sign-in address's own.
    #[error("a request from another origin")]
    AnotherOrigin,
    /// `404`, the page: no connection is in use, or no such path.
    #[error("no such page")]
    NotFound { domain: String },
    /// `405`, the page, with no `Allow` (the contract gives none here).
    #[error("method not allowed")]
    MethodNotAllowed { domain: String },
    /// `400`, the page of a failed sign-in, with the way on when there is
    /// one: an Application's `/_vm/session` takes only a `GET`.
    #[error("this address takes only a GET")]
    OnlyAGet { domain: String, again: String },
    /// `400`, the page of a failed sign-in: the address is not written as the
    /// page takes it (a broken escape, or a parameter given twice).
    #[error("the address is not written as the page takes it")]
    BadQuery {
        domain: String,
        again: Option<String>,
    },
}

impl PageError {
    /// The status of the page.
    pub(crate) fn status(&self) -> StatusCode {
        match self {
            Self::AnotherOrigin => StatusCode::FORBIDDEN,
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed { .. } => StatusCode::METHOD_NOT_ALLOWED,
            Self::OnlyAGet { .. } | Self::BadQuery { .. } => StatusCode::BAD_REQUEST,
        }
    }
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        let status = self.status();
        let page = match self {
            Self::AnotherOrigin => {
                pages::plain(status, "Refused: this request comes from another origin.\n")
            }
            Self::NotFound { domain } => pages::not_found(&domain),
            Self::MethodNotAllowed { domain } => pages::method_not_allowed(&domain),
            Self::OnlyAGet { domain, again } => pages::failed(
                &domain,
                status,
                "This address takes only a GET.",
                Some(&again),
            ),
            Self::BadQuery { domain, again } => pages::failed(
                &domain,
                status,
                "The address is not written as the sign-in takes it: a parameter is given twice, or has a % that is not an escape.",
                again.as_deref(),
            ),
        };
        page.map(axum::body::Body::new)
    }
}

/// What the sign-in address refuses before its routes decide anything: a
/// request from another origin, then, with no connection in use, `404`.
async fn gate<H: SignInHost>(State(host): State<Arc<H>>, request: Request, next: Next) -> Response {
    let port = request.extensions().get::<Reached>().and_then(|r| r.port);
    if from_another_origin(request.method(), request.headers(), &host.auth_origin(port)) {
        return PageError::AnotherOrigin.into_response();
    }
    if !host.is_connected() {
        return not_found_of(&*host).into_response();
    }
    without_allow(request, next).await
}

fn not_found_of<H: SignInHost>(host: &H) -> PageError {
    PageError::NotFound {
        // Once a refusal.
        domain: host.domain().to_owned(),
    }
}

/// The connection in use, which a route that talks to the provider needs.
fn connected_of<H: SignInHost>(host: &H) -> Result<Arc<Connected>, PageError> {
    host.oidc().connected().ok_or_else(|| not_found_of(host))
}

fn bad_query<H: SignInHost>(host: &H, again: Option<String>) -> PageError {
    PageError::BadQuery {
        domain: host.domain().to_owned(),
        again,
    }
}

/// A route of the sign-in address, built the one way: the methods it takes
/// (`reading` is `GET` and `HEAD`), and the refusal of every other.
pub(crate) struct PageRoute<H> {
    router: MethodRouter<Arc<H>>,
}

impl<H: SignInHost> PageRoute<H> {
    fn new() -> Self {
        Self {
            router: MethodRouter::new(),
        }
    }

    /// `GET` and `HEAD`, which answer alike (`HEAD` without the body).
    fn reading<T: 'static>(mut self, handler: impl Handler<T, Arc<H>>) -> Self {
        self.router = self
            .router
            .on(MethodFilter::GET.or(MethodFilter::HEAD), handler);
        self
    }

    fn posting<T: 'static>(mut self, handler: impl Handler<T, Arc<H>>) -> Self {
        self.router = self.router.on(MethodFilter::POST, handler);
        self
    }

    /// The route, with every method it does not take refused.
    fn finish(self) -> MethodRouter<Arc<H>> {
        self.finish_with(refuse_method::<H>)
    }

    /// The route, with every method it does not take answered by `refusal`.
    fn finish_with<T: 'static>(self, refusal: impl Handler<T, Arc<H>>) -> MethodRouter<Arc<H>> {
        self.router.fallback(refusal)
    }
}

async fn refuse_method<H: SignInHost>(State(host): State<Arc<H>>, _: Method) -> PageError {
    PageError::MethodNotAllowed {
        domain: host.domain().to_owned(),
    }
}

async fn no_such_page<H: SignInHost>(State(host): State<Arc<H>>) -> PageError {
    not_found_of(&*host)
}

/// The sign-in address's paths, each with the methods it takes, behind
/// [`gate`]; any other path is `404`.
pub(crate) fn routes<H: SignInHost>(host: Arc<H>) -> Router {
    let pages = Router::new()
        .route("/sign-in", PageRoute::new().reading(sign_in::<H>).finish())
        .route(
            "/callback",
            PageRoute::new().reading(callback::<H>).finish(),
        )
        .route(
            "/tool",
            PageRoute::new()
                .reading(tool_begin::<H>)
                .posting(tool_answer::<H>)
                .finish(),
        )
        .route("/me", PageRoute::new().reading(me::<H>).finish())
        .route(
            "/sign-out",
            PageRoute::new()
                .reading(sign_out_form::<H>)
                .posting(sign_out::<H>)
                .finish(),
        )
        .fallback(no_such_page::<H>)
        .with_state(Arc::clone(&host));
    // The gate is outside the router, so that it decides before the path and
    // the method do, on every path.
    Router::new().fallback_service(from_fn_with_state(host, gate::<H>).layer(pages))
}

/// `/_vm/session` of an Application's address (and the Dashboard's): its
/// step 4, which is not behind the origin rule. Another method than `GET`
/// and `HEAD` is the `400` page of a failed sign-in.
pub(crate) fn session_routes<H: SignInHost>(host: Arc<H>) -> Router {
    let session = Router::new()
        .route(
            super::SESSION_PATH,
            PageRoute::new()
                .reading(session::<H>)
                .finish_with(session_needs_a_get::<H>),
        )
        .with_state(host);
    Router::new().fallback_service(from_fn(without_allow).layer(session))
}

/// What axum names on an answer it gives for a method a path does not take
/// (`Allow`) is not said by the sign-in address's pages.
async fn without_allow(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().remove(axum::http::header::ALLOW);
    response
}

async fn sign_in<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
    query: Result<PageQuery<SignInParams>, FormError>,
    // The head is cloned for the pages, which read its cookies and address:
    // once a request, bounded by hyper's own limit on a head.
    parts: Parts,
) -> Result<Answer, PageError> {
    let connected = connected_of(&*host)?;
    let PageQuery(params) = query.map_err(|_| bad_query(&*host, None))?;
    Ok(host
        .oidc()
        .sign_in(&connected, &parts, at.port, params)
        .await)
}

async fn callback<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
    query: Result<PageQuery<CallbackParams>, FormError>,
    parts: Parts,
) -> Result<Answer, PageError> {
    let connected = connected_of(&*host)?;
    let PageQuery(params) = query.map_err(|_| bad_query(&*host, None))?;
    Ok(host
        .oidc()
        .callback_step(&connected, &parts, at.port, params)
        .await)
}

async fn tool_begin<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
    query: Result<PageQuery<super::tool::ToolParams>, FormError>,
    parts: Parts,
) -> Result<Answer, PageError> {
    let connected = connected_of(&*host)?;
    Ok(host
        .oidc()
        .tool_begin(&connected, &parts, at.port, query.map(|PageQuery(q)| q))
        .await)
}

async fn tool_answer<H: SignInHost>(
    State(host): State<Arc<H>>,
    parts: Parts,
    form: PageForm,
) -> Answer {
    host.oidc().tool_answer(&parts, form).await
}

async fn me<H: SignInHost>(State(host): State<Arc<H>>, parts: Parts) -> Answer {
    host.oidc().me(&parts).await
}

async fn sign_out_form<H: SignInHost>(State(host): State<Arc<H>>) -> Answer {
    pages::sign_out_form(host.domain())
}

async fn sign_out<H: SignInHost>(State(host): State<Arc<H>>, parts: Parts) -> Answer {
    host.oidc().sign_out(&parts).await
}

/// `GET <application address>/_vm/session`: the Application is the one whose
/// address this is.
async fn session<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
    query: Result<PageQuery<SessionParams>, FormError>,
    parts: Parts,
) -> Result<Answer, PageError> {
    let Some(name) = at.name else {
        return Err(not_found_of(&*host));
    };
    let again = format!("{}/", host.app_origin(&name, at.port));
    let PageQuery(params) = query.map_err(|_| bad_query(&*host, Some(again)))?;
    Ok(host
        .oidc()
        .session_step(&parts, &name, at.port, params)
        .await)
}

async fn session_needs_a_get<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
) -> Result<Answer, PageError> {
    let Some(name) = at.name else {
        return Err(not_found_of(&*host));
    };
    Err(PageError::OnlyAGet {
        domain: host.domain().to_owned(),
        again: format!("{}/", host.app_origin(&name, at.port)),
    })
}
