//! The platform's API, at `api.<domain>` (blackbox/CONTRACT.md, "The
//! platform's API"): HTTP in, calls on the Application registry, JSON out.
//!
//! Interface: [`routes`] for the paths that are routed by axum (ADR 0030),
//! and [`Api::handle`] for the others, for a request whose User Ingress has
//! already signed in. The refusals are decided in the contract's order:
//! `too-large`, `not-an-administrator`, `not-found`, `method-not-allowed`,
//! `not-a-contributor`, `malformed`, then the rest. Adding an endpoint is a
//! route in [`routes`] and a handler; the paths not moved yet are a
//! [`Route`] and a handler.
//!
//! **Routed by axum**, each registered once in [`routes`], with the methods
//! it takes, behind the gate of [`extract`] (who is calling, then the body):
//! `GET /v1/me`, `GET /v1/installation`, `POST /v1/tool-sign-ins`, `POST
//! /v1/tool-credentials`, `DELETE /v1/tool-credentials/current`, and `GET`
//! and `PUT /v1/oidc`. A refusal is an [`ApiError`], written in `error`. Tool
//! credentials are made and ended there, and `GET /v1/me` says who is signed
//! in; whether a request was signed in with a tool credential comes from the
//! gate ([`SignedInWith`]).
//!
//! Resources, Grants and the Operation log are here too. A Platform
//! administrator is a member of the Group the OIDC connection in use names
//! (crate::oidc::connection), or with the stand-in of the Group named at
//! start (`--administrators-group`); without one, no one is.
//!
//! Connecting OIDC (`PUT /v1/oidc`, by a Platform administrator or with the
//! setup credential), `GET /v1/oidc`, `GET /v1/installation` and `POST
//! /v1/tool-sign-ins` (by anyone) are here too; the work of the two that
//! change anything is crate::oidc's. A body that registers a Resource holds
//! a password, so no message about it repeats anything from it: its
//! problems are told in fixed words.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::middleware::from_fn_with_state;
use axum::routing::{MethodFilter, MethodRouter, on};
use bytes::Bytes;
use hyper::body::Body;
use hyper::{HeaderMap, Method, StatusCode};

use crate::answer::Answer;
use crate::app_logs::Logs;
use crate::oidc::Oidc;
use crate::oidc::sessions::Outcome as Renewed;
use crate::oplog::OperationLog;
use crate::origin::Public;
use crate::platform_db::DbError;
use crate::platform_db::PlatformDatabase;
use crate::registry::{List, Registry};
use crate::resources::Resources;
use crate::sign_in::SignedIn;
use crate::storage::Storage;
use crate::tool_credentials::{self, Digest, Presented, ToolCredentials};
use crate::user::User;
mod admin;
mod applications;
mod credentials;
mod error;
mod extract;
mod forms;
mod inputs;
mod outbound;
mod query;
mod resources;
mod route;
pub(crate) mod wire;
pub(crate) use admin::{
    AdminRead, AdminResourcePage, AdminResourceRead, EntriesView, MAX_ADMIN_PAGE, Which,
};
pub(crate) use applications::ListChanged;
pub(crate) use error::{ApiError, Bound, Unidentified, answered};
pub(crate) use extract::{Caller, Callers, RequestFacts};
pub(crate) use forms::{FormProblem, MAX_ENTRY_BYTES, read_version};
pub(crate) use query::{LOG_FILTERS, LogFilter, LogProblem, LogQuery, query_parameters};
use route::Route;
pub(crate) use wire::{AdminResourceView, AdminResourcesView};

/// How the installation signs people in, as the API needs it.
pub struct Signing {
    /// The stand-in sign-in is on.
    pub stand_in: bool,
    /// With the stand-in, the Group whose members are Platform
    /// administrators (`--administrators-group`).
    pub administrators: Option<Arc<str>>,
    /// OIDC, when the program has an installation's key and no stand-in.
    pub oidc: Option<Arc<Oidc>>,
    /// Where the setup credential and the connection are kept.
    pub database: Arc<PlatformDatabase>,
    /// How a browser reaches the installation.
    pub public: Public,
}

/// How the request's User was signed in.
#[derive(Clone, Copy, Debug)]
pub enum SignedInWith {
    /// With a tool credential, named by its digest.
    ToolCredential(Digest),
    /// Otherwise (for now: the stand-in).
    Otherwise,
}

/// The largest request body the API reads; past it the answer is `413`.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The largest body read of a request not signed in as a User (the setup
/// credential's, and anyone's).
pub const MAX_BODY_BYTES_NOT_SIGNED_IN: usize = 64 * 1024;

/// The longest a client may take to send a request's body.
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Api {
    registry: Arc<Registry>,
    resources: Arc<Resources>,
    /// The one list of hosts Applications may call, from memory.
    outbound: Arc<crate::outbound::Outbound>,
    /// The storage root and the file threads, for registering a Storage
    /// Resource.
    storage: Arc<Storage>,
    log: Arc<OperationLog>,
    /// Applications' log entries, read here.
    logs: Arc<Logs>,
    credentials: Arc<ToolCredentials>,
    domain: Arc<str>,
    signing: Signing,
    /// The readings for Platform administrators running at once (`GET
    /// /v1/admin/applications`, `GET /v1/operation-log`): at most
    /// [`ADMIN_READINGS`]; one more is answered `503` at once.
    readings: tokio::sync::Semaphore,
    /// The checks of logins running now: at most [`CHECKS_AT_ONCE`].
    checks: tokio::sync::Semaphore,
}

/// At most this many checks of logins run at once in the program; a third
/// registration or replacement is `503 busy` at once.
pub const CHECKS_AT_ONCE: usize = 2;

/// Readings for Platform administrators at once in the program.
const ADMIN_READINGS: usize = 2;

/// The most Grants `GET /v1/resources/<name>/grants` answers.
const MAX_GRANTS_LISTED: usize = crate::resources::MAX_GRANTS;

/// The longest a request for Platform administrators reads or writes the
/// platform database (blackbox/CONTRACT.md, "What Platform administrators
/// see and stop: Bounds and costs").
const ADMIN_READ_TIME: Duration = Duration::from_secs(10);

/// `503`: [`ADMIN_READINGS`] readings for Platform administrators run.
fn readings_busy() -> Answer {
    Answer::error(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "readings for Platform administrators are running: try again shortly",
    )
}

/// Whether a reading failed because it passed its time.
fn took_too_long(error: &DbError) -> bool {
    use tokio_postgres::error::SqlState;
    error.is_timeout()
        || matches!(
            error.code(),
            Some(&SqlState::QUERY_CANCELED | &SqlState::LOCK_NOT_AVAILABLE)
        )
}

fn no_resource() -> Answer {
    ApiError::NoResource.answer()
}

fn no_application() -> Answer {
    ApiError::NoApplication.answer()
}

/// `403` `not-shared`: the asker can neither open the Application nor is
/// a Platform administrator. Names no Contributor.
fn not_shared() -> Answer {
    Answer::error(
        StatusCode::FORBIDDEN,
        "not-shared",
        "this Application is not shared with you: ask one of its Contributors to share it with you",
    )
}

/// `403` `not-a-contributor` on a list of the Application's.
fn not_a_contributor_of_lists() -> Answer {
    Answer::error(
        StatusCode::FORBIDDEN,
        "not-a-contributor",
        "you are not a Contributor of this Application, and only its Contributors may change its Contributors and whom it is shared with: ask one of them",
    )
}

/// `403` `not-a-contributor` on reading Versions.
fn not_a_reader_of_versions() -> Answer {
    Answer::error(
        StatusCode::FORBIDDEN,
        "not-a-contributor",
        "you are not a Contributor of this Application, and only its Contributors (and Platform administrators) read its Versions: ask one of them",
    )
}

fn not_a_contributor() -> Answer {
    Answer::error(
        StatusCode::FORBIDDEN,
        "not-a-contributor",
        "you are not a Contributor of this Application: ask one of its Contributors to send the Version, or to add you",
    )
}

impl Api {
    /// Each registered Resource's kind, by name: for the pages that show a
    /// Resource's mark. From memory.
    pub(crate) fn resource_kinds(&self) -> BTreeMap<String, &'static str> {
        self.resources
            .list()
            .into_iter()
            .map(|resource| (resource.name.clone(), resource.kind.name()))
            .collect()
    }

    /// Every entry of the outbound list, in the byte order of `host`, as
    /// the Dashboard's page of it shows them: from memory, as the API
    /// answers them.
    pub(crate) fn outbound_entries(&self) -> Vec<crate::outbound::Kept> {
        self.outbound.entries()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the parts the API answers from, each named, made once at start"
    )]
    pub fn new(
        registry: Arc<Registry>,
        resources: Arc<Resources>,
        outbound: Arc<crate::outbound::Outbound>,
        storage: Arc<Storage>,
        log: Arc<OperationLog>,
        logs: Arc<Logs>,
        credentials: Arc<ToolCredentials>,
        domain: Arc<str>,
        signing: Signing,
    ) -> Self {
        Self {
            registry,
            resources,
            outbound,
            storage,
            log,
            logs,
            credentials,
            domain,
            signing,
            readings: tokio::sync::Semaphore::new(ADMIN_READINGS),
            checks: tokio::sync::Semaphore::new(CHECKS_AT_ONCE),
        }
    }

    /// The Group whose members are Platform administrators now: the
    /// connection's in use, else the stand-in's.
    fn administrators(&self) -> Option<Arc<str>> {
        match self.signing.oidc.as_ref().and_then(|o| o.connected()) {
            Some(connected) => Some(Arc::clone(&connected.administrators)),
            None => self.signing.administrators.as_ref().map(Arc::clone),
        }
    }

    pub(crate) fn is_administrator(&self, user: &User) -> bool {
        self.administrators()
            .is_some_and(|group| user.is_in(&group))
    }

    /// Who a request is from: its `Authorization` header decides alone when
    /// there is one (a tool credential that is alive signs its User in, its
    /// Groups read again first when it came from a sign-in and is due; a
    /// setup credential can only connect OIDC; anything else signs nobody
    /// in, whatever stand-in headers come with it); else `stated`, the
    /// stand-in's.
    pub(crate) async fn identify(
        &self,
        headers: &HeaderMap,
        stated: SignedIn,
    ) -> Result<Caller, Unidentified> {
        match tool_credentials::presented(headers) {
            Presented::Absent => match stated {
                SignedIn::User(user) => Ok(Caller::User(user, SignedInWith::Otherwise)),
                SignedIn::NotSignedIn | SignedIn::Malformed(_) => Err(Unidentified::NotSignedIn),
            },
            Presented::Present(None) => Err(Unidentified::NotSignedIn),
            Presented::Setup(digest) => Ok(Caller::Setup(digest)),
            Presented::Present(Some(digest)) => match self.credentials.user_of(digest).await {
                Ok(Some(found)) if !found.due => Ok(Caller::User(
                    found.user,
                    SignedInWith::ToolCredential(digest),
                )),
                Ok(Some(_)) => self
                    .renewed(digest)
                    .await
                    .map(|user| Caller::User(user, SignedInWith::ToolCredential(digest))),
                Ok(None) => Err(Unidentified::NotSignedIn),
                Err(error) => Err(Unidentified::Database(error)),
            },
        }
    }

    /// The User of a tool credential from a sign-in found due, its Groups
    /// read again (crate::oidc::sessions); else the refusal: `401` when it
    /// ended, `503` when the provider (or the connection) cannot be asked.
    async fn renewed(&self, digest: Digest) -> Result<User, Unidentified> {
        let outcome = match &self.signing.oidc {
            Some(oidc) => oidc.renew_tool(*digest.bytes()).await,
            None => Renewed::Unavailable,
        };
        match outcome {
            Renewed::User(user) => Ok(user),
            Renewed::None => Err(Unidentified::NotSignedIn),
            Renewed::Unavailable => Err(Unidentified::SignInUnreachable),
        }
    }

    /// Answers one request of `user`; `request` is its id. The paths routed
    /// by axum ([`routes`]) never come here.
    pub async fn handle<B>(
        &self,
        user: &User,
        request: &str,
        method: &Method,
        path: &str,
        query: Option<&str>,
        body: B,
    ) -> Answer
    where
        B: Body<Data = Bytes> + Send,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let route = Route::of(path);
        // The requests of "Resources and Grants in full" take 64 KiB whoever
        // sends them, which is checked before the administrators'
        // (CONTRACT.md, "Who may").
        let small = matches!(
            route,
            Some(
                Route::Resources
                    | Route::Resource(_)
                    | Route::Connection(_)
                    | Route::Location(_)
                    | Route::Grants(_)
                    | Route::GrantRevoke(..)
                    | Route::AdminGrants
                    | Route::AdminResources
                    | Route::AdminResource(_)
            )
        );
        let limit = if small {
            MAX_BODY_BYTES_NOT_SIGNED_IN
        } else {
            MAX_BODY_BYTES
        };
        let body = match crate::body::read(body, limit, BODY_READ_TIMEOUT).await {
            Ok(body) => body,
            Err(crate::body::ReadFailure::TooLarge | crate::body::ReadFailure::Unreadable) => {
                let bound = if small { Bound::Small } else { Bound::Bundle };
                return ApiError::TooLarge(bound).answer();
            }
            Err(crate::body::ReadFailure::TimedOut) => return ApiError::TimedOut.answer(),
        };
        let Some(route) = route else {
            return Answer::not_found(
                "the API has no such path: its paths are /v1/me, /v1/installation, /v1/tool-credentials, /v1/tool-credentials/current, /v1/tool-sign-ins, /v1/oidc, /v1/applications, /v1/applications/<name>, /v1/applications/<name>/versions, /v1/applications/<name>/versions/<number>, /v1/applications/<name>/go-back, /v1/applications/<name>/logs, /v1/applications/<name>/contributors, /v1/applications/<name>/sharing, /v1/applications/<name>/disable, /v1/applications/<name>/enable, /v1/admin/applications, /v1/admin/resources, /v1/admin/resources/<name>, /v1/resources, /v1/resources/<name>, /v1/resources/<name>/grants, /v1/resources/<name>/grants/<group>, /v1/admin/grants, /v1/resources/<name>/structure, /v1/resources/<name>/connection, /v1/outbound-hosts, /v1/outbound-hosts/<entry> and /v1/operation-log",
            );
        };
        if route.for_administrators(method) && !self.is_administrator(user) {
            return ApiError::NotAnAdministrator.answer();
        }
        let answer = match route {
            Route::Resources => self.resources_route(user, method, &body).await,
            Route::Resource(name) => self.resource(user, method, name, &body).await,
            Route::Connection(name) => self.connection(user, method, name, &body).await,
            Route::Location(name) => self.location(user, method, name, &body).await,
            Route::AdminResources => Ok(self.admin_resources(method, query).await),
            Route::AdminResource(name) => self.admin_resource(method, name).await,
            Route::AdminGrants => Ok(self.admin_grants(method, query).await),
            Route::OutboundHosts => Ok(self.outbound_hosts(method)),
            Route::OutboundEntry(entry) => Ok(self.outbound_entry(user, method, entry).await),
            Route::Grants(name) => self.grants(user, method, name, &body).await,
            Route::GrantRevoke(name, group) => {
                Ok(self.revoke_grant(user, method, name, group, &body).await)
            }
            Route::Structure(name) => Ok(self.structure(user, request, method, name).await),
            Route::OperationLog => Ok(self.operation_log(method, query).await),
            Route::AdminApplications => Ok(self.every_application(method, query).await),
            Route::Disable(name, disable) => {
                Ok(self.disable(user, method, name, disable, &body).await)
            }
            Route::Applications => self.applications(user, method, &body).await,
            Route::Application(name) => self.application(user, method, name).await,
            Route::Versions(name) => self.versions(user, method, name, query, &body).await,
            Route::Version(name, number) => self.version(user, method, name, number).await,
            Route::GoBack(name) => self.go_back(user, method, name, &body).await,
            Route::Logs(name) => self.logs(user, method, name, query).await,
            Route::Contributors(name) => {
                self.change_list(user, method, name, List::Contributors, &body)
                    .await
            }
            Route::Sharing(name) => {
                self.change_list(user, method, name, List::SharedWith, &body)
                    .await
            }
        };
        answer.unwrap_or_else(|error| Answer::unavailable(&error))
    }
}

/// What the routes of the API that axum routes need of the program: the API
/// itself, and who is calling ([`Callers`]).
pub(crate) trait ApiHost: Callers {
    fn api(&self) -> &Api;
}

/// The paths of the API that axum routes (ADR 0030), each registered once,
/// with the methods it takes and the gate it goes through. Every other
/// method of a path here is `405` with `Allow`, after who is calling and the
/// body, as the contract orders; `HEAD` is never taken. A path that is not
/// here is not answered by this router.
pub(crate) fn routes<H: ApiHost>(host: Arc<H>) -> Router {
    use extract::{Gate, Policy, gate, only};
    let gated = |route: MethodRouter<Arc<H>>, policy: Policy| {
        route.layer(from_fn_with_state(Gate::new(&host, policy), gate::<H>))
    };
    let router = Router::new()
        .route(
            "/v1/me",
            gated(
                only(on(MethodFilter::GET, credentials::me::<H>), &[Method::GET]),
                Policy::Signed,
            ),
        )
        .route(
            "/v1/installation",
            gated(
                only(
                    on(MethodFilter::GET, credentials::installation::<H>),
                    &[Method::GET],
                ),
                Policy::Anyone,
            ),
        )
        .route(
            "/v1/tool-sign-ins",
            gated(
                only(
                    on(MethodFilter::POST, credentials::tool_sign_ins::<H>),
                    &[Method::POST],
                ),
                Policy::Anyone,
            ),
        )
        .route(
            "/v1/tool-credentials",
            gated(
                only(
                    on(MethodFilter::POST, credentials::make_credential::<H>),
                    &[Method::POST],
                ),
                Policy::Signed,
            ),
        )
        .route(
            "/v1/tool-credentials/current",
            gated(
                only(
                    on(MethodFilter::DELETE, credentials::end_credential::<H>),
                    &[Method::DELETE],
                ),
                Policy::Signed,
            ),
        )
        .route(
            "/v1/oidc",
            gated(
                on(MethodFilter::GET, credentials::oidc_read::<H>)
                    .on(MethodFilter::PUT, credentials::oidc_connect::<H>)
                    .on(MethodFilter::HEAD, credentials::oidc_other::<H>)
                    .fallback(credentials::oidc_other::<H>),
                Policy::SignedOrSetupFor(Method::PUT),
            ),
        );
    router.with_state(host)
}

#[cfg(test)]
mod tests {
    use super::forms::{CreateApplication, read_resource, read_version};
    use super::query::LogQuery;
    use super::route::version_number;
    use super::*;

    #[test]
    fn version_numbers_in_paths_are_canonical_decimals_above_zero() {
        assert_eq!(version_number("1"), Some(1));
        assert_eq!(version_number("42"), Some(42));
        for text in [
            "",
            "0",
            "01",
            "-1",
            "+1",
            "1.5",
            "1e0",
            "%31",
            "18446744073709551616",
        ] {
            assert_eq!(version_number(text), None, "{text}");
        }
    }

    #[test]
    fn bodies_are_objects_with_each_key_once() {
        assert!(CreateApplication::read(br#"{"name":"a","other":[1]}"#).is_ok());
        for body in [
            &br#"["a"]"#[..],
            br#"{"name":"a","name":"b"}"#,
            br#"{"name":5}"#,
            br#"{}"#,
            b"{\"name\":\"\xff\"}",
        ] {
            assert!(
                CreateApplication::read(body).is_err(),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        let good = br#"{"bundle":"x","declared_access":{"resources":{"r":{"kind":"postgres","access":"read"}}},"git_commit":"0123456789abcdef0123456789abcdef01234567"}"#;
        assert!(read_version(good).is_ok());
        for body in [
            r#"{"bundle":"x","declared_access":[{"resources":{}}],"git_commit":"0123456789abcdef0123456789abcdef01234567"}"#,
            r#"{"bundle":"x","declared_access":{"resources":{"r":["postgres","read"]}},"git_commit":"0123456789abcdef0123456789abcdef01234567"}"#,
            r#"{"bundle":"x","declared_access":{"resources":{"r":{"kind":"postgres","access":"read"},"r":{"kind":"postgres","access":"write"}}},"git_commit":"0123456789abcdef0123456789abcdef01234567"}"#,
            r#"{"bundle":"x","declared_access":{"resources":{}},"git_commit":"0123456789abcdef0123456789abcdef0123456"}"#,
        ] {
            assert!(read_version(body.as_bytes()).is_err(), "{body}");
        }
    }

    #[test]
    fn operation_log_limits_are_plain_numbers_from_1_to_1000() {
        let limit = |query: Option<&str>| LogQuery::read(query).ok().map(|asked| asked.limit);
        assert_eq!(limit(None), Some(100));
        assert_eq!(limit(Some("")), Some(100));
        assert_eq!(limit(Some("limit=1")), Some(1));
        assert_eq!(limit(Some("limit=1000")), Some(1000));
        for query in [
            "limit=0",
            "limit=1001",
            "limit=-1",
            "limit=abc",
            "limit=",
            "limit",
            "limit=01",
            "limit=5&limit=6",
        ] {
            assert_eq!(limit(Some(query)), None, "{query}");
        }
    }

    #[test]
    fn a_resource_body_problem_never_repeats_the_body() {
        let body =
            br#"{"name":"devops","kind":"postgres","description":"d","owner":"o","contact":"c",
            "connection":{"host":"secret-host","port":"secret-port","database":"secret-db",
            "read":{"role":"secret-role","password":"secret-password"}}}"#;
        let problem = read_resource(body)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            problem.contains("port") && !problem.contains("secret"),
            "{problem}"
        );
        let problem = read_resource(br#""secret-password""#)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(!problem.contains("secret"), "{problem}");
        let body =
            br#"{"name":"devops","kind":"postgres","description":"d","owner":"o","contact":"c",
            "connection":{"host":"h","port":5432,"database":"d",
            "read":{"role":"r","password":"p"},"write":{"role":"secret-role","password":7}}}"#;
        let problem = read_resource(body)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            problem.contains("connection.write") && !problem.contains("secret"),
            "{problem}"
        );
    }

    #[test]
    fn paths_are_matched_as_sent() {
        assert!(matches!(
            Route::of("/v1/applications"),
            Some(Route::Applications)
        ));
        assert!(matches!(
            Route::of("/v1/applications/a/versions"),
            Some(Route::Versions("a"))
        ));
        for path in [
            "/",
            "/v1",
            "/v1/",
            "/v2/applications",
            "/V1/applications",
            "/v1/applications/a/b",
            "/v1/applications/a/versions/1/x",
        ] {
            assert!(Route::of(path).is_none(), "{path}");
        }
    }
}
