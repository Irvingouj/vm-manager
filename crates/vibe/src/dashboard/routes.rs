//! The Dashboard's routes (`dashboard.<domain>`), built the one way (ADR
//! 0030): each is registered once in [`routes`] through [`PageRoute`], which
//! takes the methods it has (`GET` also answers `HEAD`, the page without its
//! body) and refuses every other with the `405` page and its `Allow`.
//!
//! **What this address refuses before any route decides**, in the order the
//! contract gives ([`gate`], a layer on the whole router, so on a path the
//! Dashboard has no page of too): who is signed in (a page without a session
//! is sent to sign in, anything else is `401`, `503` while the sign-in
//! cannot be checked), the origin rule (`403`, plain text), then, for a path
//! that is `/admin` or under it, whether the person is a Platform
//! administrator (the refusal page, whatever the path, the method and the
//! body). The stand-in's headers are read, and a malformed one refused, by
//! the service that routes (crate::hosts) before a request comes here.
//!
//! What a request holds is read by the extractors: [`PageQuery`] (a query,
//! strictly), [`PageForm`] (a form's body, bounded to 4 KiB within 10
//! seconds, read when the page asks, because the contract orders what is
//! refused: a Resource that is not there is `404` before a form that is too
//! large is `400`), [`Name`] (the name in the path, as sent) and [`Stand`]
//! (whom the page is for, as the gate found them). A refusal that is no
//! page of a route's own is a [`PageError`], written in its one
//! `IntoResponse`.

use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::extract::{FromRequestParts, Request, State};
use axum::handler::Handler;
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter};
use bytes::Bytes;
use http_body_util::Full;
use tower::Layer;

use super::admin::{AfterParams, LogParams, ResourceParams, RevokeParams, is_admin_path};
use super::admin_pages;
use super::pages::{self, Viewer};
use super::{ListParams, NoticeParams};
use crate::ingress::Ingress;
use crate::origin::{DASHBOARD_NAME, Reached, from_another_origin};
use crate::page_input::{At, EmptyName, FormError, Name, PageForm, PageQuery, Visited};
use crate::sign_in::{SignIn, SignedIn};
use crate::theme::own;
use crate::user::User;

type Answer = hyper::Response<Full<Bytes>>;

/// Whom a page is for, as the gate found them: the User, their name when the
/// platform knows it, the sign-in address's sign-out with OIDC, and whether
/// they are a Platform administrator.
#[derive(Debug)]
pub(crate) struct Standing {
    pub(crate) user: User,
    pub(crate) name: Option<String>,
    pub(crate) sign_out: Option<String>,
    pub(crate) admin: bool,
}

impl Standing {
    /// The viewer a page is written for.
    pub(crate) fn viewer(&self) -> Viewer<'_> {
        Viewer {
            user: &self.user,
            // Copied: the person's name and the sign-out address, once a
            // request, for the page.
            name: self.name.clone(),
            sign_out: self.sign_out.clone(),
            admin: self.admin,
        }
    }
}

/// What the routes of the Dashboard ask of the program: who is signed in at
/// its address, whom a page is for, and the Dashboard's own address for the
/// origin rule. Implemented by the program's ingress, and by a scripted one
/// in the tests.
pub(crate) trait PageHost: Send + Sync + 'static {
    /// The program, which the handlers call. A test that reaches it fails:
    /// what needs the database is pinned by the black-box files.
    fn ingress(&self) -> &Ingress;

    /// The sign-in the program uses: the stand-in's headers, or the local
    /// run's.
    fn sign_in(&self) -> &dyn SignIn;

    /// Who a request to the Dashboard's address is signed in as, or the
    /// answer that says why nobody is (a page is sent to sign in, anything
    /// else is `401`, `503` while it cannot be checked).
    fn signed_in(
        &self,
        parts: &Parts,
        stated: SignedIn,
        port: Option<u16>,
    ) -> impl Future<Output = Result<User, Box<Answer>>> + Send;

    /// The origin a request to `host` must come from.
    fn own_origin(&self, host: &str, port: Option<u16>) -> String;

    /// Whom a page is for.
    fn standing(&self, user: User, port: Option<u16>) -> impl Future<Output = Standing> + Send;
}

impl PageHost for Ingress {
    fn ingress(&self) -> &Ingress {
        self
    }

    fn sign_in(&self) -> &dyn SignIn {
        &*self.sign_in
    }

    fn signed_in(
        &self,
        parts: &Parts,
        stated: SignedIn,
        port: Option<u16>,
    ) -> impl Future<Output = Result<User, Box<Answer>>> + Send {
        Ingress::signed_in(self, parts, stated, Some(DASHBOARD_NAME), port)
    }

    fn own_origin(&self, host: &str, port: Option<u16>) -> String {
        self.public.origin(host, port)
    }

    fn standing(&self, user: User, port: Option<u16>) -> impl Future<Output = Standing> + Send {
        Ingress::standing(self, user, port)
    }
}

/// What the Dashboard refuses with outside the pages of a route's own. Its
/// `status` is an exhaustive match; its words are the pages'.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PageError {
    /// `403`, plain text: the request is from another origin than the
    /// Dashboard's own.
    #[error("a request from another origin")]
    AnotherOrigin,
    /// `403`, the page: the person is not a Platform administrator.
    #[error("not a Platform administrator")]
    NotAnAdministrator(Arc<Standing>),
    /// `404`, the page.
    #[error("no such page")]
    NotFound(Arc<Standing>),
    /// `405`, the page, with `Allow`.
    #[error("method not allowed")]
    MethodNotAllowed {
        standing: Arc<Standing>,
        allow: &'static str,
    },
    /// The gate found no one: a route that is reached without it. Never
    /// written for a person.
    #[error("the gate did not run")]
    NoGate,
}

impl PageError {
    /// The status of the answer.
    pub(crate) fn status(&self) -> StatusCode {
        match self {
            Self::AnotherOrigin | Self::NotAnAdministrator(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed { .. } => StatusCode::METHOD_NOT_ALLOWED,
            Self::NoGate => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        let status = self.status();
        let page = match self {
            Self::AnotherOrigin => own(
                status,
                "Refused: this request comes from another origin than the Application's own.\n",
            ),
            Self::NotAnAdministrator(standing) => {
                admin_pages::not_an_administrator(&standing.viewer())
            }
            Self::NotFound(standing) => pages::not_found(&standing.viewer()),
            Self::MethodNotAllowed { standing, allow } => {
                pages::method_not_allowed(&standing.viewer(), allow)
            }
            Self::NoGate => own(status, "Unavailable.\n"),
        };
        page.map(axum::body::Body::new)
    }
}

/// Whom the page is for: what the gate left in the request.
pub(crate) struct Stand(pub(crate) Arc<Standing>);

impl<S: Send + Sync> FromRequestParts<S> for Stand {
    type Rejection = PageError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, PageError> {
        parts
            .extensions
            .get::<Arc<Standing>>()
            .map(|standing| Self(Arc::clone(standing)))
            .ok_or(PageError::NoGate)
    }
}

/// What the Dashboard refuses before its routes decide anything: nobody
/// signed in, a request from another origin, and, under `/admin`, anyone who
/// is not a Platform administrator.
async fn gate<H: PageHost>(State(host): State<Arc<H>>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let port = parts.extensions.get::<Reached>().and_then(|r| r.port);
    // Copied: the host, once a request, to name the Dashboard's own origin.
    let own_host = parts
        .extensions
        .get::<Reached>()
        .map(|r| r.host.clone())
        .unwrap_or_default();
    let stated = host.sign_in().user_of(&parts);
    let user = match host.signed_in(&parts, stated, port).await {
        Ok(user) => user,
        Err(refusal) => return (*refusal).map(axum::body::Body::new),
    };
    if let Some(visited) = parts.extensions.get::<Arc<Visited>>() {
        visited.know_user(&user.id);
    }
    if from_another_origin(
        &parts.method,
        &parts.headers,
        &host.own_origin(&own_host, port),
    ) {
        return PageError::AnotherOrigin.into_response();
    }
    let standing = Arc::new(host.standing(user, port).await);
    if is_admin_path(parts.uri.path()) && !standing.admin {
        return PageError::NotAnAdministrator(standing).into_response();
    }
    parts.extensions.insert(standing);
    let mut response = next.run(Request::from_parts(parts, body)).await;
    // axum names the methods of a path on any answer it gives for a method
    // the path does not take; only the `405` page says them (the way the
    // contract writes them).
    if response.status() != StatusCode::METHOD_NOT_ALLOWED {
        response.headers_mut().remove(axum::http::header::ALLOW);
    }
    response
}

/// A route of the Dashboard, built the one way: the methods it takes
/// (`reading` is `GET` and `HEAD`), and the refusal of every other with the
/// `405` page and the `Allow` those methods make.
pub(crate) struct PageRoute<H> {
    router: MethodRouter<Arc<H>>,
    reads: bool,
    posts: bool,
}

impl<H: PageHost> PageRoute<H> {
    fn new() -> Self {
        Self {
            router: MethodRouter::new(),
            reads: false,
            posts: false,
        }
    }

    /// `GET` and `HEAD`, which answer alike (`HEAD` without the body).
    fn reading<T: 'static>(mut self, handler: impl Handler<T, Arc<H>>) -> Self {
        self.router = self
            .router
            .on(MethodFilter::GET.or(MethodFilter::HEAD), handler);
        self.reads = true;
        self
    }

    fn posting<T: 'static>(mut self, handler: impl Handler<T, Arc<H>>) -> Self {
        self.router = self.router.on(MethodFilter::POST, handler);
        self.posts = true;
        self
    }

    /// The route, with every method it does not take refused with the `Allow`
    /// of the ones it does.
    fn finish(self) -> MethodRouter<Arc<H>> {
        let allow = match (self.reads, self.posts) {
            (true, false) => "GET, HEAD",
            (false, true) => "POST",
            (true, true) => "GET, HEAD, POST",
            (false, false) => "",
        };
        self.router.fallback(
            move |stand: Stand, empty: EmptyName, _: Method| async move {
                // A path with no name in it is no page of the Dashboard's.
                if empty.0 {
                    PageError::NotFound(stand.0)
                } else {
                    PageError::MethodNotAllowed {
                        standing: stand.0,
                        allow,
                    }
                }
            },
        )
    }
}

async fn no_such_page(stand: Stand) -> PageError {
    PageError::NotFound(stand.0)
}

/// The Dashboard's paths, each with the methods it takes, behind [`gate`];
/// any other path is the `404` page.
pub(crate) fn routes<H: PageHost>(host: Arc<H>) -> Router {
    let pages = Router::new()
        .route("/", PageRoute::new().reading(list::<H>).finish())
        .route(
            "/applications/{name}",
            PageRoute::new().reading(application::<H>).finish(),
        )
        .route(
            "/applications/{name}/sharing",
            PageRoute::new().posting(sharing::<H>).finish(),
        )
        .route("/admin", PageRoute::new().reading(admin_root::<H>).finish())
        .route(
            "/admin/applications",
            PageRoute::new().reading(every_application::<H>).finish(),
        )
        .route(
            "/admin/operation-log",
            PageRoute::new().reading(operation_log::<H>).finish(),
        )
        .route(
            "/admin/resources",
            PageRoute::new().reading(resources::<H>).finish(),
        )
        .route(
            "/admin/resources/{name}",
            PageRoute::new().reading(resource::<H>).finish(),
        )
        .route(
            "/admin/outbound",
            PageRoute::new().reading(outbound::<H>).finish(),
        )
        .route(
            "/admin/installation",
            PageRoute::new().reading(installation::<H>).finish(),
        )
        .route(
            "/admin/applications/{name}/disable",
            PageRoute::new()
                .reading(confirm_disable::<H>)
                .posting(disable::<H>)
                .finish(),
        )
        .route(
            "/admin/applications/{name}/enable",
            PageRoute::new().posting(enable::<H>).finish(),
        )
        .route(
            "/admin/resources/{name}/grants",
            PageRoute::new().posting(set_grant::<H>).finish(),
        )
        .route(
            "/admin/resources/{name}/revoke",
            PageRoute::new()
                .reading(confirm_revoke::<H>)
                .posting(revoke::<H>)
                .finish(),
        )
        .fallback(no_such_page)
        .with_state(Arc::clone(&host));
    // The gate is outside the router, so that it decides before the path and
    // the method do, on every path.
    Router::new().fallback_service(from_fn_with_state(host, gate::<H>).layer(pages))
}

/// A name in the path that cannot be read (never: the route has `{name}`) is
/// the `404` page.
fn named(name: Result<Name, FormError>, stand: &Stand) -> Result<String, PageError> {
    name.map(|Name(name)| name)
        .map_err(|_| PageError::NotFound(Arc::clone(&stand.0)))
}

async fn list<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    at: At,
    query: Result<PageQuery<ListParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.ingress()
        .list(&viewer, query.map(|PageQuery(q)| q), at.port)
        .await
}

async fn application<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    at: At,
    name: Result<Name, FormError>,
    query: Result<PageQuery<NoticeParams>, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host
        .ingress()
        .application(&viewer, &name, query.map(|PageQuery(q)| q), at.port)
        .await)
}

async fn sharing<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.ingress().sharing(&viewer, &name, form).await)
}

/// `GET /admin`: on to the Applications.
async fn admin_root<H: PageHost>(_: Stand) -> Answer {
    pages::see_other("/admin/applications")
}

async fn every_application<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    query: Result<PageQuery<AfterParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.ingress()
        .every_application_page(&viewer, query.map(|PageQuery(q)| q))
        .await
}

async fn operation_log<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    query: Result<PageQuery<LogParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.ingress()
        .operation_log_page(&viewer, query.map(|PageQuery(q)| q))
        .await
}

async fn resources<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    query: Result<PageQuery<AfterParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.ingress()
        .resources_page(&viewer, query.map(|PageQuery(q)| q))
        .await
}

async fn resource<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    query: Result<PageQuery<ResourceParams>, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host
        .ingress()
        .resource_page(&viewer, &name, query.map(|PageQuery(q)| q))
        .await)
}

async fn outbound<H: PageHost>(State(host): State<Arc<H>>, stand: Stand) -> Answer {
    let viewer = stand.0.viewer();
    host.ingress().outbound_page(&viewer).await
}

async fn installation<H: PageHost>(State(host): State<Arc<H>>, stand: Stand) -> Answer {
    let viewer = stand.0.viewer();
    host.ingress().installation_page(&viewer).await
}

async fn confirm_disable<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.ingress().confirm_disable(&viewer, &name).await)
}

async fn disable<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.ingress().switch(&viewer, &name, true, form).await)
}

async fn enable<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.ingress().switch(&viewer, &name, false, form).await)
}

async fn set_grant<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.ingress().set_grant(&viewer, &name, form).await)
}

async fn confirm_revoke<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    query: Result<PageQuery<RevokeParams>, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host
        .ingress()
        .confirm_revoke(&viewer, &name, query.map(|PageQuery(q)| q))
        .await)
}

async fn revoke<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.ingress().revoke(&viewer, &name, form).await)
}
