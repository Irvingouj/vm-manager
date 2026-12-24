//! The routes of the sign-in address (`auth.<domain>`) and of an
//! Application's `/_vm/session`, built the one way (ADR 0030): each is
//! registered once in [`routes`] or [`session_routes`] through
//! [`PageRoute`] (crate::page_routes), which takes the methods it has (`GET` also answers
//! `HEAD`, as it always did) and refuses every other with the sign-in
//! address's `405` page. What this address refuses before any route decides
//! is in [`SignInAddress`]'s `admit`, in the contract's order: a request from another origin
//! (`403`, plain text), then, when OIDC is not connected, the `404` page; the
//! stand-in's headers are read, and a malformed one refused, by the service
//! that routes (crate::hosts) before a request comes here.
//!
//! A query and a form are read by [`PageQuery`] and [`PageForm`]; a refusal
//! that is no page of a route's own is a [`PageError`], written in its one
//! `IntoResponse`, and the words and statuses are the pages' as they were.

use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::request::Parts;
use axum::http::{Extensions, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http_body_util::Full;

use super::path::OidcPattern;
use super::tool::ToolParams;
use super::{CallbackParams, Oidc, SessionParams, SignInParams, pages};
use crate::origin::{Reached, from_another_origin};
use crate::page_input::{At, FormError, PageForm, PageQuery};
use crate::page_routes::{self, Refusal, Surface};
use crate::registry::ApplicationName;
use crate::route_table::Routed;

type Answer = hyper::Response<Full<Bytes>>;

/// What the routes of the sign-in address ask of the program: the few facts
/// the gate decides on, and the steps, each handed what its route read.
/// Implemented by [`Oidc`] (a step answers `None` when no connection is in
/// use), and by a scripted one in the tests.
pub(crate) trait SignInHost: Send + Sync + 'static {
    /// Whether a connection is in use.
    fn is_connected(&self) -> bool;

    /// The sign-in address as a browser reaches it, with `port`.
    fn auth_origin(&self, port: Option<u16>) -> String;

    /// An Application's address as a browser reaches it, with `port`.
    fn app_origin(&self, application: &ApplicationName, port: Option<u16>) -> String;

    /// The installation's domain, which every page names.
    fn domain(&self) -> &str;

    /// Step 2: `GET /sign-in`.
    fn sign_in(
        &self,
        parts: &Parts,
        port: Option<u16>,
        params: SignInParams,
    ) -> impl Future<Output = Option<Answer>> + Send;

    /// Step 3: `GET /callback`.
    fn callback(
        &self,
        parts: &Parts,
        port: Option<u16>,
        params: CallbackParams,
    ) -> impl Future<Output = Option<Answer>> + Send;

    fn callback_result(&self, parts: &Parts, view: &str) -> impl Future<Output = Answer> + Send;

    /// `GET /tool`, with its query as the route read it.
    fn tool_begin(
        &self,
        parts: &Parts,
        port: Option<u16>,
        query: Result<ToolParams, FormError>,
    ) -> impl Future<Output = Option<Answer>> + Send;

    /// `POST /tool`.
    fn tool_answer(&self, parts: &Parts, form: PageForm) -> impl Future<Output = Answer> + Send;

    /// `GET /me`.
    fn me(&self, parts: &Parts) -> impl Future<Output = Answer> + Send;

    /// `POST /sign-out`.
    fn sign_out(&self, parts: &Parts) -> impl Future<Output = Answer> + Send;

    /// Step 4: `GET /_vm/session` of the Application `application`.
    fn session(
        &self,
        parts: &Parts,
        application: &ApplicationName,
        port: Option<u16>,
        params: SessionParams,
    ) -> impl Future<Output = Answer> + Send;
}

impl SignInHost for Oidc {
    fn is_connected(&self) -> bool {
        self.uses_oidc()
    }

    fn auth_origin(&self, port: Option<u16>) -> String {
        Oidc::auth_origin(self, port)
    }

    fn app_origin(&self, application: &ApplicationName, port: Option<u16>) -> String {
        Oidc::app_origin(self, application, port)
    }

    fn domain(&self) -> &str {
        &self.domain
    }

    async fn sign_in(
        &self,
        parts: &Parts,
        port: Option<u16>,
        params: SignInParams,
    ) -> Option<Answer> {
        let Some(connected) = self.connected() else {
            return Some(pages::unavailable(&self.domain, None));
        };
        Some(Oidc::sign_in(self, &connected, parts, port, params).await)
    }

    async fn callback(
        &self,
        parts: &Parts,
        port: Option<u16>,
        params: CallbackParams,
    ) -> Option<Answer> {
        Some(self.callback_step(parts, port, params).await)
    }

    async fn callback_result(&self, parts: &Parts, view: &str) -> Answer {
        self.show_result(parts, view).await
    }

    async fn tool_begin(
        &self,
        parts: &Parts,
        port: Option<u16>,
        query: Result<ToolParams, FormError>,
    ) -> Option<Answer> {
        let Some(connected) = self.connected() else {
            return Some(pages::unavailable(&self.domain, None));
        };
        Some(Oidc::tool_begin(self, &connected, parts, port, query).await)
    }

    fn tool_answer(&self, parts: &Parts, form: PageForm) -> impl Future<Output = Answer> + Send {
        Oidc::tool_answer(self, parts, form)
    }

    fn me(&self, parts: &Parts) -> impl Future<Output = Answer> + Send {
        Oidc::me(self, parts)
    }

    fn sign_out(&self, parts: &Parts) -> impl Future<Output = Answer> + Send {
        Oidc::sign_out(self, parts)
    }

    fn session(
        &self,
        parts: &Parts,
        application: &ApplicationName,
        port: Option<u16>,
        params: SessionParams,
    ) -> impl Future<Output = Answer> + Send {
        self.session_step(parts, application, port, params)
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

/// The sign-in address as a [`Surface`]: its gate is the origin rule, then
/// `404` with no connection in use; its `405` page says no `Allow` (the
/// contract gives none here).
pub(crate) struct SignInAddress<H>(PhantomData<fn() -> H>);

type PageRoute<H> = page_routes::PageRoute<SignInAddress<H>>;

impl<H: SignInHost> Surface for SignInAddress<H> {
    type Host = H;
    type Error = PageError;
    const SAYS_ALLOW: bool = false;

    fn refused(host: &H, _: &Extensions, refusal: Refusal) -> PageError {
        match refusal {
            Refusal::NotFound => not_found_of(host),
            Refusal::MethodNotAllowed { .. } => PageError::MethodNotAllowed {
                domain: host.domain().to_owned(),
            },
        }
    }

    async fn admit(host: &H, parts: &mut Parts) -> Result<(), Response> {
        let port = parts.extensions.get::<Reached>().and_then(|r| r.port);
        if from_another_origin(&parts.method, &parts.headers, &host.auth_origin(port)) {
            return Err(PageError::AnotherOrigin.into_response());
        }
        if !host.is_connected() {
            return Err(not_found_of(host).into_response());
        }
        Ok(())
    }
}

fn not_found_of<H: SignInHost>(host: &H) -> PageError {
    PageError::NotFound {
        // Once a refusal.
        domain: host.domain().to_owned(),
    }
}

/// A query that is read, or the pages' refusals in their order: with no
/// connection in use the `404` page, else, for a query that is not as the
/// page takes it, the `400` page.
fn read_unless_unconnected<H: SignInHost, T>(
    host: &H,
    query: Result<PageQuery<T>, FormError>,
    again: Option<String>,
) -> Result<T, PageError> {
    if !host.is_connected() {
        return Err(not_found_of(host));
    }
    query
        .map(|PageQuery(q)| q)
        .map_err(|_| bad_query(host, again))
}

fn bad_query<H: SignInHost>(host: &H, again: Option<String>) -> PageError {
    PageError::BadQuery {
        domain: host.domain().to_owned(),
        again,
    }
}

async fn no_such_page<H: SignInHost>(State(host): State<Arc<H>>) -> PageError {
    not_found_of(&*host)
}

/// The sign-in address's paths, each with the methods it takes, behind its
/// gate; any other path is `404`.
pub(crate) fn routes<H: SignInHost>(host: Arc<H>) -> Router {
    let pages = Router::new()
        .routed(
            OidcPattern::SignIn.word(),
            PageRoute::new().reading(sign_in::<H>).finish(),
        )
        .routed(
            OidcPattern::Callback.word(),
            PageRoute::new().reading(callback::<H>).finish(),
        )
        .routed(
            OidcPattern::Result.word(),
            PageRoute::new().reading(callback_result::<H>).finish(),
        )
        .routed(
            OidcPattern::Tool.word(),
            PageRoute::new()
                .reading(tool_begin::<H>)
                .posting(tool_answer::<H>)
                .finish(),
        )
        .routed(
            OidcPattern::Me.word(),
            PageRoute::new().reading(me::<H>).finish(),
        )
        .routed(
            OidcPattern::SignOut.word(),
            PageRoute::new()
                .reading(sign_out_form::<H>)
                .posting(sign_out::<H>)
                .finish(),
        )
        .fallback(no_such_page::<H>)
        .with_state(Arc::clone(&host));
    page_routes::gated::<SignInAddress<H>>(host, pages)
}

/// `/_vm/session` of an Application's address (and the Dashboard's): its
/// step 4, which is not behind the origin rule. Another method than `GET`
/// and `HEAD` is the `400` page of a failed sign-in.
pub(crate) fn session_routes<H: SignInHost>(host: Arc<H>) -> Router {
    let session = Router::new()
        .routed(
            OidcPattern::Session.word(),
            PageRoute::new()
                .reading(session::<H>)
                .finish_with(session_needs_a_get::<H>),
        )
        .with_state(host);
    page_routes::without_allow(session)
}

async fn sign_in<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
    query: Result<PageQuery<SignInParams>, FormError>,
    // The head is cloned for the pages, which read its cookies and address:
    // once a request, bounded by hyper's own limit on a head.
    parts: Parts,
) -> Result<Answer, PageError> {
    let params = read_unless_unconnected(&*host, query, None)?;
    host.sign_in(&parts, at.port, params)
        .await
        .ok_or_else(|| not_found_of(&*host))
}

async fn callback<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
    query: Result<PageQuery<CallbackParams>, FormError>,
    // Cloned: the head, once a request, for the cookies and address the step reads.
    parts: Parts,
) -> Result<Answer, PageError> {
    let params = match read_unless_unconnected(&*host, query, None) {
        Ok(params) => params,
        Err(PageError::BadQuery { .. }) => return Ok(super::callback::failed_redirect()),
        Err(error) => return Err(error),
    };
    host.callback(&parts, at.port, params)
        .await
        .ok_or_else(|| not_found_of(&*host))
}

#[derive(serde::Deserialize)]
struct ResultParams {
    #[serde(default)]
    view: String,
}

async fn callback_result<H: SignInHost>(
    State(host): State<Arc<H>>,
    query: Result<PageQuery<ResultParams>, FormError>,
    // Cloned once for the browser cookie, bounded by the head limit.
    parts: Parts,
) -> Result<Answer, PageError> {
    let params = read_unless_unconnected(&*host, query, None)?;
    Ok(host.callback_result(&parts, &params.view).await)
}

async fn tool_begin<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
    query: Result<PageQuery<ToolParams>, FormError>,
    // Cloned: the head, once a request, for the cookies and address the step reads.
    parts: Parts,
) -> Result<Answer, PageError> {
    host.tool_begin(&parts, at.port, query.map(|PageQuery(q)| q))
        .await
        .ok_or_else(|| not_found_of(&*host))
}

async fn tool_answer<H: SignInHost>(
    State(host): State<Arc<H>>,
    // Cloned: the head, once a request, for the cookies and address the step reads.
    parts: Parts,
    form: PageForm,
) -> Answer {
    host.tool_answer(&parts, form).await
}

async fn me<H: SignInHost>(
    State(host): State<Arc<H>>,
    // Cloned: the head, once a request, for the cookies and address the step reads.
    parts: Parts,
) -> Answer {
    host.me(&parts).await
}

async fn sign_out_form<H: SignInHost>(State(host): State<Arc<H>>) -> Answer {
    pages::sign_out_form(host.domain())
}

async fn sign_out<H: SignInHost>(
    State(host): State<Arc<H>>,
    // Cloned: the head, once a request, for the cookies and address the step reads.
    parts: Parts,
) -> Answer {
    host.sign_out(&parts).await
}

/// `GET <application address>/_vm/session`: the Application is the one whose
/// address this is.
async fn session<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
    query: Result<PageQuery<SessionParams>, FormError>,
    // Cloned: the head, once a request, for the cookies and address the step reads.
    parts: Parts,
) -> Result<Answer, PageError> {
    let Some(name) = at.name.as_deref().and_then(super::signs_in_to) else {
        return Err(not_found_of(&*host));
    };
    let again = format!("{}/", host.app_origin(&name, at.port));
    let PageQuery(params) = query.map_err(|_| bad_query(&*host, Some(again)))?;
    Ok(host.session(&parts, &name, at.port, params).await)
}

async fn session_needs_a_get<H: SignInHost>(
    State(host): State<Arc<H>>,
    at: At,
) -> Result<Answer, PageError> {
    let Some(name) = at.name.as_deref().and_then(super::signs_in_to) else {
        return Err(not_found_of(&*host));
    };
    Err(PageError::OnlyAGet {
        domain: host.domain().to_owned(),
        again: format!("{}/", host.app_origin(&name, at.port)),
    })
}
