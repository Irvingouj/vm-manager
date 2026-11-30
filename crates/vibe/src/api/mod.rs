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
use hyper::{HeaderMap, Method};

use crate::app_logs::Logs;
use crate::oidc::Oidc;
use crate::oidc::sessions::Outcome as Renewed;
use crate::oplog::OperationLog;
use crate::origin::Public;
use crate::platform_db::DbError;
use crate::platform_db::PlatformDatabase;
use crate::registry::Registry;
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
mod queries;
mod resources;
#[cfg(test)]
mod routes_tests;
pub(crate) mod wire;
pub(crate) use admin::{
    AdminRead, AdminResourcePage, AdminResourceRead, EntriesView, MAX_ADMIN_PAGE, Which,
};
pub(crate) use applications::ListChanged;
pub(crate) use error::Unidentified;
use extract::{ApiRoute, Policy};
pub(crate) use extract::{Caller, Callers, RequestFacts, RequestId};
pub(crate) use forms::{FormProblem, MAX_ENTRY_BYTES, read_version};
pub(crate) use queries::{LOG_FILTERS, LogFilter, LogProblem, LogQuery, query_parameters};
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

/// Whether a reading failed because it passed its time.
fn took_too_long(error: &DbError) -> bool {
    use tokio_postgres::error::SqlState;
    error.is_timeout()
        || matches!(
            error.code(),
            Some(&SqlState::QUERY_CANCELED | &SqlState::LOCK_NOT_AVAILABLE)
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
    let route = |policy: Policy| ApiRoute::new(&host, policy);
    let signed = || route(Policy::Signed);
    let router = Router::new()
        .route("/v1/me", signed().get(credentials::me::<H>).finish())
        .route(
            "/v1/installation",
            route(Policy::Anyone)
                .get(credentials::installation::<H>)
                .finish(),
        )
        .route(
            "/v1/tool-sign-ins",
            route(Policy::Anyone)
                .post(credentials::tool_sign_ins::<H>)
                .finish(),
        )
        .route(
            "/v1/tool-credentials",
            signed().post(credentials::make_credential::<H>).finish(),
        )
        .route(
            "/v1/tool-credentials/current",
            signed().delete(credentials::end_credential::<H>).finish(),
        )
        .route(
            "/v1/oidc",
            route(Policy::SignedOrSetupFor(Method::PUT))
                .administrators()
                .get(credentials::oidc_read::<H>)
                .put(credentials::oidc_connect::<H>)
                .finish(),
        )
        .route(
            "/v1/applications",
            signed()
                .get(applications::list::<H>)
                .post(applications::create::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}",
            signed()
                .get(applications::show::<H>)
                .refusing(applications::standing_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}/versions",
            signed()
                .get(applications::versions::<H>)
                .post(applications::send_version::<H>)
                .refusing(applications::standing_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}/versions/{number}",
            signed()
                .get(applications::version::<H>)
                .refusing(applications::version_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}/go-back",
            signed()
                .post(applications::go_back::<H>)
                .refusing(applications::standing_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}/logs",
            signed()
                .get(applications::logs::<H>)
                .refusing(applications::standing_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}/contributors",
            signed()
                .post(applications::contributors::<H>)
                .refusing(applications::standing_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}/sharing",
            signed()
                .post(applications::sharing::<H>)
                .refusing(applications::standing_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}/disable",
            signed()
                .post(applications::disable::<H>)
                .refusing(applications::switch_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/applications/{name}/enable",
            signed()
                .post(applications::enable::<H>)
                .refusing(applications::switch_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/admin/applications",
            signed()
                .administrators()
                .get(admin::applications::<H>)
                .finish(),
        )
        .route(
            "/v1/admin/resources",
            signed()
                .small()
                .administrators()
                .get(admin::resources_list::<H>)
                .finish(),
        )
        .route(
            "/v1/admin/resources/{name}",
            signed()
                .small()
                .administrators()
                .get(admin::resource::<H>)
                .finish(),
        )
        .route(
            "/v1/admin/grants",
            signed()
                .small()
                .administrators()
                .get(admin::grants::<H>)
                .finish(),
        )
        .route(
            "/v1/operation-log",
            signed()
                .administrators()
                .get(admin::operation_log::<H>)
                .finish(),
        )
        .route(
            "/v1/resources",
            signed()
                .small()
                .administrators()
                .get(resources::list::<H>)
                .post(resources::register::<H>)
                .finish(),
        )
        .route(
            "/v1/resources/{name}",
            signed()
                .small()
                .get(resources::show::<H>)
                .patch(resources::patch::<H>)
                .delete(resources::remove::<H>)
                .refusing(resources::found_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/resources/{name}/grants",
            signed()
                .small()
                .get(resources::grants_list::<H>)
                .post(resources::grants_give::<H>)
                .refusing(resources::grants_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/resources/{name}/grants/{group}",
            signed()
                .small()
                .administrators()
                .delete(resources::grant_revoke::<H>)
                .finish(),
        )
        .route(
            "/v1/resources/{name}/structure",
            signed()
                .small()
                .get(resources::structure::<H>)
                .refusing(resources::found_then_405::<H>)
                .finish(),
        )
        .route(
            "/v1/resources/{name}/connection",
            signed()
                .small()
                .administrators()
                .put(resources::connection::<H>)
                .finish(),
        )
        .route(
            "/v1/resources/{name}/location",
            signed()
                .small()
                .administrators()
                .put(resources::location::<H>)
                .finish(),
        )
        .route(
            "/v1/outbound-hosts",
            signed().get(outbound::list::<H>).finish(),
        )
        .route(
            "/v1/outbound-hosts/{entry}",
            signed()
                .administrators()
                .put(outbound::add::<H>)
                .delete(outbound::remove::<H>)
                .finish(),
        )
        .fallback_service(ApiRoute::unknown_path(&host).with_state(Arc::clone(&host)));
    router.with_state(host)
}

#[cfg(test)]
mod tests {
    use super::extract::ApiJson;
    use super::forms::{CreateIn, RegisterIn, read_version};
    use super::inputs::{PathName, VersionNumber};

    fn version_number(text: &str) -> Option<u64> {
        VersionNumber::read(text).map(|number| number.0)
    }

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
    fn bodies_are_objects_with_each_key_once_and_no_other_member() {
        assert!(ApiJson::<CreateIn>::read(br#"{"name":"a","description":"d"}"#).is_ok());
        for body in [
            &br#"["a"]"#[..],
            br#"{"name":"a","name":"b"}"#,
            br#"{"name":"a","other":[1]}"#,
            br#"{"name":5}"#,
            br#"{}"#,
            b"{\"name\":\"\xff\"}",
        ] {
            assert!(
                ApiJson::<CreateIn>::read(body).is_err(),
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
    fn a_resource_body_problem_never_repeats_the_body() {
        let said = |body: &[u8]| {
            ApiJson::<RegisterIn>::read(body)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default()
        };
        let problem = said(
            br#"{"name":"devops","kind":"postgres","description":"d","owner":"o","contact":"c",
            "connection":{"host":"secret-host","port":"secret-port","database":"secret-db",
            "read":{"role":"secret-role","password":"secret-password"}}}"#,
        );
        assert!(
            problem.contains("port") && !problem.contains("secret"),
            "{problem}"
        );
        let problem = said(br#""secret-password""#);
        assert!(!problem.contains("secret"), "{problem}");
        let problem = said(
            br#"{"name":"devops","kind":"postgres","description":"d","owner":"o","contact":"c",
            "connection":{"host":"h","port":5432,"database":"d",
            "read":{"role":"r","password":"p"},"write":{"role":"secret-role","password":7}}}"#,
        );
        assert!(
            problem.contains("connection.write") && !problem.contains("secret"),
            "{problem}"
        );
        let problem = said(
            br#"{"name":"devops","kind":"postgres","description":"d","owner":"o","contact":"c",
            "connection":{"host":"h","port":5432,"database":"d",
            "read":{"role":"r","password":"p"},"secret-member":1}}"#,
        );
        assert!(!problem.contains("secret-password"), "{problem}");
    }
}
