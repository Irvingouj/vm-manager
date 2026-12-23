//! The Dashboard's routes (`dashboard.<domain>`), built the one way (ADR
//! 0030): each is registered once in [`routes`] through [`PageRoute`] (crate::page_routes), which
//! takes the methods it has (`GET` also answers `HEAD`, the page without its
//! body) and refuses every other with the `405` page and its `Allow`.
//!
//! **What this address refuses before any route decides**, in the order the
//! contract gives (`Dashboard`'s `admit`, behind a layer on the whole router, so on a path the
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
use std::marker::PhantomData;
use std::sync::Arc;

use axum::Router;
use axum::extract::{FromRequestParts, RawQuery, State};
use axum::http::request::Parts;
use axum::http::{Extensions, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http_body_util::Full;

use super::admin::{
    AfterParams, InstallationParams, LogParams, ResourceParams, RevokeParams, WhoParams,
    is_admin_path,
};
use super::admin_pages;
use super::groups::{GroupParams, MemberParams};
use super::pages::{self, Viewer};
use super::path::DashboardPattern;
use super::{ListParams, NoticeParams};
use crate::ingress::Installed;
use crate::log::RequestFacts;
use crate::origin::{DASHBOARD_NAME, Reached, from_another_origin};
use crate::page_input::{At, FormError, Name, PageForm, PageQuery};
use crate::page_routes::{self, Refusal, Surface};
use crate::registry::Switch;
use crate::route_table::Routed;
use crate::sign_in::{SignIn, SignedIn};
use crate::theme::own;
use crate::user::User;

type Answer = hyper::Response<Full<Bytes>>;

/// Whom a page is for, as the gate found them: the User, their name when the
/// platform knows it, the sign-in address's sign-out with OIDC, and whether
/// they are a Platform administrator, not one, or not known now (the one
/// decision of crate::administrators, which the API's gate takes too).
#[derive(Debug)]
pub(crate) struct Standing {
    pub(crate) user: User,
    pub(crate) name: Option<String>,
    pub(crate) sign_out: Option<String>,
    pub(crate) admin: crate::administrators::Admission,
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
            // Where being one only adds to a page, not known is not one.
            admin: match &self.admin {
                crate::administrators::Admission::Approved(approval) => Some(approval),
                crate::administrators::Admission::NotAnAdministrator
                | crate::administrators::Admission::NotKnown => None,
            },
        }
    }
}

/// What the routes of the Dashboard ask of the program: who is signed in at
/// its address, whom a page is for, and the Dashboard's own address for the
/// origin rule. Implemented by the program's ingress, and by a scripted one
/// in the tests.
pub(crate) trait PageHost: Send + Sync + 'static {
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

    // The pages, one a route. Each is handed what its route read (a query
    // as a `Result`, a name, a form not yet read) and answers; the program's
    // own answer them (`Installed`), and a test's records what it was handed.

    /// `GET /`.
    fn list(
        &self,
        viewer: &Viewer<'_>,
        query: Result<ListParams, FormError>,
        port: Option<u16>,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /applications/{name}`.
    fn application(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<NoticeParams, FormError>,
        port: Option<u16>,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /applications/{name}/sharing`.
    fn sharing(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/applications`.
    fn every_application(
        &self,
        viewer: &Viewer<'_>,
        query: Result<AfterParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/operation-log`, with the query as it was written.
    fn operation_log(
        &self,
        viewer: &Viewer<'_>,
        query: Result<LogParams, FormError>,
        raw: &str,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/resources`.
    fn resources(
        &self,
        viewer: &Viewer<'_>,
        query: Result<AfterParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/resources/{name}`.
    fn resource(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<ResourceParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/outbound`.
    fn outbound(&self, viewer: &Viewer<'_>) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/installation`.
    fn installation(
        &self,
        viewer: &Viewer<'_>,
        query: Result<InstallationParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/administrators`.
    fn add_administrator(
        &self,
        viewer: &Viewer<'_>,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/administrators/remove`.
    fn confirm_remove_administrator(
        &self,
        viewer: &Viewer<'_>,
        query: Result<WhoParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/administrators/remove`.
    fn remove_administrator(
        &self,
        viewer: &Viewer<'_>,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/applications/{name}/disable`.
    fn confirm_disable(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/applications/{name}/disable` ([`Switch::Disable`]) and `.../enable`.
    fn switch(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        switch: Switch,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/resources/{name}/grants`.
    fn set_grant(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/resources/{name}/everyone-write`.
    fn everyone_write(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/resources/{name}/revoke`.
    fn confirm_revoke(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<RevokeParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/resources/{name}/revoke`.
    fn revoke(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/groups`.
    fn groups(
        &self,
        viewer: &Viewer<'_>,
        query: Result<GroupParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/groups`.
    fn make_group(
        &self,
        viewer: &Viewer<'_>,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/groups/{name}`.
    fn group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<GroupParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/groups/{name}`: its description.
    fn describe_group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/groups/{name}/members`.
    fn add_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/groups/{name}/members/remove`.
    fn confirm_remove_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<MemberParams, FormError>,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/groups/{name}/members/remove`.
    fn remove_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
    /// `GET /admin/groups/{name}/remove`.
    fn confirm_remove_group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
    ) -> impl Future<Output = Answer> + Send;
    /// `POST /admin/groups/{name}/remove`.
    fn remove_group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send;
}

impl PageHost for Installed {
    fn sign_in(&self) -> &dyn SignIn {
        self.ingress().sign_in()
    }

    fn signed_in(
        &self,
        parts: &Parts,
        stated: SignedIn,
        port: Option<u16>,
    ) -> impl Future<Output = Result<User, Box<Answer>>> + Send {
        self.ingress()
            .signed_in(parts, stated, Some(DASHBOARD_NAME), port)
    }

    fn own_origin(&self, host: &str, port: Option<u16>) -> String {
        self.ingress().public.origin(host, port)
    }

    fn standing(&self, user: User, port: Option<u16>) -> impl Future<Output = Standing> + Send {
        Installed::standing(self, user, port)
    }

    fn list(
        &self,
        viewer: &Viewer<'_>,
        query: Result<ListParams, FormError>,
        port: Option<u16>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::list(self, viewer, query, port)
    }

    fn application(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<NoticeParams, FormError>,
        port: Option<u16>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::application(self, viewer, name, query, port)
    }

    fn sharing(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::sharing(self, viewer, name, form)
    }

    fn every_application(
        &self,
        viewer: &Viewer<'_>,
        query: Result<AfterParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::every_application_page(self, viewer, query)
    }

    fn operation_log(
        &self,
        viewer: &Viewer<'_>,
        query: Result<LogParams, FormError>,
        raw: &str,
    ) -> impl Future<Output = Answer> + Send {
        Installed::operation_log_page(self, viewer, query, raw)
    }

    fn resources(
        &self,
        viewer: &Viewer<'_>,
        query: Result<AfterParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::resources_page(self, viewer, query)
    }

    fn resource(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<ResourceParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::resource_page(self, viewer, name, query)
    }

    fn outbound(&self, viewer: &Viewer<'_>) -> impl Future<Output = Answer> + Send {
        Installed::outbound_page(self, viewer)
    }

    fn installation(
        &self,
        viewer: &Viewer<'_>,
        query: Result<InstallationParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::installation_page(self, viewer, query)
    }

    fn add_administrator(
        &self,
        viewer: &Viewer<'_>,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::add_administrator(self, viewer, form)
    }

    fn confirm_remove_administrator(
        &self,
        viewer: &Viewer<'_>,
        query: Result<WhoParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::confirm_remove_administrator(self, viewer, query)
    }

    fn remove_administrator(
        &self,
        viewer: &Viewer<'_>,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::remove_administrator(self, viewer, form)
    }

    fn confirm_disable(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
    ) -> impl Future<Output = Answer> + Send {
        Installed::confirm_disable(self, viewer, name)
    }

    fn switch(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        switch: Switch,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::switch(self, viewer, name, switch, form)
    }

    fn set_grant(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::set_grant(self, viewer, name, form)
    }

    fn everyone_write(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
    ) -> impl Future<Output = Answer> + Send {
        Installed::everyone_write_page(self, viewer, name)
    }

    fn confirm_revoke(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<RevokeParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::confirm_revoke(self, viewer, name, query)
    }

    fn revoke(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::revoke(self, viewer, name, form)
    }

    fn groups(
        &self,
        viewer: &Viewer<'_>,
        query: Result<GroupParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::groups_page(self, viewer, query)
    }

    fn make_group(
        &self,
        viewer: &Viewer<'_>,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::make_group(self, viewer, form)
    }

    fn group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<GroupParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::group_page(self, viewer, name, query)
    }

    fn describe_group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::describe_group(self, viewer, name, form)
    }

    fn add_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::add_member(self, viewer, name, form)
    }

    fn confirm_remove_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<MemberParams, FormError>,
    ) -> impl Future<Output = Answer> + Send {
        Installed::confirm_remove_member(self, viewer, name, query)
    }

    fn remove_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::remove_member(self, viewer, name, form)
    }

    fn confirm_remove_group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
    ) -> impl Future<Output = Answer> + Send {
        Installed::confirm_remove_group(self, viewer, name)
    }

    fn remove_group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        form: PageForm,
    ) -> impl Future<Output = Answer> + Send {
        Installed::remove_group(self, viewer, name, form)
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
    /// `503`, the page, with `retry-after`: the administrators' list is not
    /// known now, so nobody is decided a Platform administrator or not.
    #[error("the administrators' list is not known now")]
    ListNotKnown(Arc<Standing>),
    /// `404`, the page.
    #[error("no such page")]
    NotFound(Arc<Standing>),
    /// `405`, the page, with `Allow`.
    #[error("method not allowed")]
    MethodNotAllowed {
        standing: Arc<Standing>,
        allow: HeaderValue,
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
            Self::ListNotKnown(_) => StatusCode::SERVICE_UNAVAILABLE,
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
            Self::ListNotKnown(standing) => pages::unavailable(&standing.viewer()),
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

/// The Dashboard as a [`Surface`]: its gate is who is signed in, the origin
/// rule, and, under `/admin`, whether the person is a Platform administrator;
/// its `405` page says `Allow`.
pub(crate) struct Dashboard<H>(PhantomData<fn() -> H>);

type PageRoute<H> = page_routes::PageRoute<Dashboard<H>>;

impl<H: PageHost> Surface for Dashboard<H> {
    type Host = H;
    type Error = PageError;
    const SAYS_ALLOW: bool = true;

    fn refused(_: &H, extensions: &Extensions, refusal: Refusal) -> PageError {
        let Some(standing) = extensions.get::<Arc<Standing>>() else {
            return PageError::NoGate;
        };
        // Shared, not copied.
        let standing = Arc::clone(standing);
        match refusal {
            Refusal::NotFound => PageError::NotFound(standing),
            Refusal::MethodNotAllowed { allow } => PageError::MethodNotAllowed { standing, allow },
        }
    }

    /// Nobody signed in, a request from another origin, and, under `/admin`,
    /// anyone who is not a Platform administrator, in that order.
    async fn admit(host: &H, parts: &mut Parts) -> Result<(), Response> {
        let port = parts.extensions.get::<Reached>().and_then(|r| r.port);
        // Copied: the host, once a request, to name the Dashboard's own origin.
        let own_host = parts
            .extensions
            .get::<Reached>()
            .map(|r| r.host.clone())
            .unwrap_or_default();
        // Read again, not refused again: a malformed stand-in header was
        // refused by `hosts` before this layer ran (`sign_in::stated`, the one
        // copy of that refusal), so what is read here is never `Malformed`.
        let stated = host.sign_in().user_of(parts);
        let user = match host.signed_in(parts, stated, port).await {
            Ok(user) => user,
            Err(refusal) => return Err((*refusal).map(axum::body::Body::new)),
        };
        if let Some(facts) = parts.extensions.get::<Arc<RequestFacts>>() {
            facts.know_user(user.id.as_str());
        }
        if from_another_origin(
            &parts.method,
            &parts.headers,
            &host.own_origin(&own_host, port),
        ) {
            return Err(PageError::AnotherOrigin.into_response());
        }
        let standing = Arc::new(host.standing(user, port).await);
        if is_admin_path(parts.uri.path()) {
            match &standing.admin {
                crate::administrators::Admission::Approved(_) => {}
                crate::administrators::Admission::NotAnAdministrator => {
                    return Err(PageError::NotAnAdministrator(standing).into_response());
                }
                // The list is not known now (a change whose answer was
                // lost): nobody is decided one, or not one, meanwhile.
                crate::administrators::Admission::NotKnown => {
                    return Err(PageError::ListNotKnown(standing).into_response());
                }
            }
        }
        parts.extensions.insert(standing);
        Ok(())
    }
}

async fn no_such_page(stand: Stand) -> PageError {
    PageError::NotFound(stand.0)
}

/// The Dashboard's paths, each with the methods it takes, behind [`gate`];
/// any other path is the `404` page.
pub(crate) fn routes<H: PageHost>(host: Arc<H>) -> Router {
    let pages = Router::new()
        .routed(
            DashboardPattern::ROOT,
            PageRoute::new().reading(list::<H>).finish(),
        )
        .routed(
            DashboardPattern::Application.word(),
            PageRoute::new().reading(application::<H>).finish(),
        )
        .routed(
            DashboardPattern::Sharing.word(),
            PageRoute::new().posting(sharing::<H>).finish(),
        )
        .routed(
            DashboardPattern::Admin.word(),
            PageRoute::new().reading(admin_root::<H>).finish(),
        )
        .routed(
            DashboardPattern::AdminApplications.word(),
            PageRoute::new().reading(every_application::<H>).finish(),
        )
        .routed(
            DashboardPattern::OperationLog.word(),
            PageRoute::new().reading(operation_log::<H>).finish(),
        )
        .routed(
            DashboardPattern::AdminResources.word(),
            PageRoute::new().reading(resources::<H>).finish(),
        )
        .routed(
            DashboardPattern::AdminResource.word(),
            PageRoute::new().reading(resource::<H>).finish(),
        )
        .routed(
            DashboardPattern::Outbound.word(),
            PageRoute::new().reading(outbound::<H>).finish(),
        )
        .routed(
            DashboardPattern::Installation.word(),
            PageRoute::new().reading(installation::<H>).finish(),
        )
        .routed(
            DashboardPattern::AdminAdministrators.word(),
            PageRoute::new().posting(add_administrator::<H>).finish(),
        )
        .routed(
            DashboardPattern::RemoveAdministrator.word(),
            PageRoute::new()
                .reading(confirm_remove_administrator::<H>)
                .posting(remove_administrator::<H>)
                .finish(),
        )
        .routed(
            DashboardPattern::Disable.word(),
            PageRoute::new()
                .reading(confirm_disable::<H>)
                .posting(disable::<H>)
                .finish(),
        )
        .routed(
            DashboardPattern::Enable.word(),
            PageRoute::new().posting(enable::<H>).finish(),
        )
        .routed(
            DashboardPattern::Grants.word(),
            PageRoute::new().posting(set_grant::<H>).finish(),
        )
        .routed(
            DashboardPattern::EveryoneWrite.word(),
            PageRoute::new().reading(everyone_write::<H>).finish(),
        )
        .routed(
            DashboardPattern::Revoke.word(),
            PageRoute::new()
                .reading(confirm_revoke::<H>)
                .posting(revoke::<H>)
                .finish(),
        )
        .routed(
            DashboardPattern::AdminGroups.word(),
            PageRoute::new()
                .reading(groups::<H>)
                .posting(make_group::<H>)
                .finish(),
        )
        .routed(
            DashboardPattern::AdminGroup.word(),
            PageRoute::new()
                .reading(group::<H>)
                .posting(describe_group::<H>)
                .finish(),
        )
        .routed(
            DashboardPattern::GroupMembers.word(),
            PageRoute::new().posting(add_member::<H>).finish(),
        )
        .routed(
            DashboardPattern::RemoveMember.word(),
            PageRoute::new()
                .reading(confirm_remove_member::<H>)
                .posting(remove_member::<H>)
                .finish(),
        )
        .routed(
            DashboardPattern::RemoveGroup.word(),
            PageRoute::new()
                .reading(confirm_remove_group::<H>)
                .posting(remove_group::<H>)
                .finish(),
        )
        .fallback(no_such_page)
        .with_state(Arc::clone(&host));
    // The gate is outside the router, so that it decides before the path and
    // the method do, on every path.
    page_routes::gated::<Dashboard<H>>(host, pages)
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
    host.list(&viewer, query.map(|PageQuery(q)| q), at.port)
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
    Ok(host.sharing(&viewer, &name, form).await)
}

/// `GET /admin`: on to the Applications.
async fn admin_root<H: PageHost>(_: Stand) -> Answer {
    pages::see_other(DashboardPattern::AdminApplications.word())
}

async fn every_application<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    query: Result<PageQuery<AfterParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.every_application(&viewer, query.map(|PageQuery(q)| q))
        .await
}

async fn operation_log<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    RawQuery(raw): RawQuery,
    query: Result<PageQuery<LogParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.operation_log(
        &viewer,
        query.map(|PageQuery(q)| q),
        raw.as_deref().unwrap_or(""),
    )
    .await
}

async fn resources<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    query: Result<PageQuery<AfterParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.resources(&viewer, query.map(|PageQuery(q)| q)).await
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
        .resource(&viewer, &name, query.map(|PageQuery(q)| q))
        .await)
}

async fn outbound<H: PageHost>(State(host): State<Arc<H>>, stand: Stand) -> Answer {
    let viewer = stand.0.viewer();
    host.outbound(&viewer).await
}

async fn installation<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    query: Result<PageQuery<InstallationParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.installation(&viewer, query.map(|PageQuery(q)| q))
        .await
}

async fn add_administrator<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    form: PageForm,
) -> Answer {
    let viewer = stand.0.viewer();
    host.add_administrator(&viewer, form).await
}

async fn confirm_remove_administrator<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    query: Result<PageQuery<WhoParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.confirm_remove_administrator(&viewer, query.map(|PageQuery(q)| q))
        .await
}

async fn remove_administrator<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    form: PageForm,
) -> Answer {
    let viewer = stand.0.viewer();
    host.remove_administrator(&viewer, form).await
}

async fn confirm_disable<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.confirm_disable(&viewer, &name).await)
}

async fn disable<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.switch(&viewer, &name, Switch::Disable, form).await)
}

async fn enable<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.switch(&viewer, &name, Switch::Enable, form).await)
}

async fn set_grant<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.set_grant(&viewer, &name, form).await)
}

async fn everyone_write<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.everyone_write(&viewer, &name).await)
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
    Ok(host.revoke(&viewer, &name, form).await)
}

async fn groups<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    query: Result<PageQuery<GroupParams>, FormError>,
) -> Answer {
    let viewer = stand.0.viewer();
    host.groups(&viewer, query.map(|PageQuery(q)| q)).await
}

async fn make_group<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    form: PageForm,
) -> Answer {
    let viewer = stand.0.viewer();
    host.make_group(&viewer, form).await
}

async fn group<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    query: Result<PageQuery<GroupParams>, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host
        .group(&viewer, &name, query.map(|PageQuery(q)| q))
        .await)
}

async fn describe_group<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.describe_group(&viewer, &name, form).await)
}

async fn add_member<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.add_member(&viewer, &name, form).await)
}

async fn confirm_remove_member<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    query: Result<PageQuery<MemberParams>, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host
        .confirm_remove_member(&viewer, &name, query.map(|PageQuery(q)| q))
        .await)
}

async fn remove_member<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.remove_member(&viewer, &name, form).await)
}

async fn confirm_remove_group<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.confirm_remove_group(&viewer, &name).await)
}

async fn remove_group<H: PageHost>(
    State(host): State<Arc<H>>,
    stand: Stand,
    name: Result<Name, FormError>,
    form: PageForm,
) -> Result<Answer, PageError> {
    let name = named(name, &stand)?;
    let viewer = stand.0.viewer();
    Ok(host.remove_group(&viewer, &name, form).await)
}
