//! The platform's API, at `api.<domain>` (blackbox/CONTRACT.md, "The
//! platform's API"): HTTP in, calls on the Application registry, JSON out.
//!
//! Interface: [`routes`], the one router of the API (ADR 0030), for a request
//! whose headers the gate reads itself. Every path is registered there once,
//! through [`extract::ApiRoute`]: for each method it takes, who may
//! ([`extract::Who`]) and the handler, behind the gate of [`extract`] (who is
//! calling, then the body's bound, then who may). The refusals are decided in
//! the contract's order: `too-large`, `not-an-administrator`, `not-found`,
//! `method-not-allowed`, `not-a-contributor`, `malformed`, then the rest. A
//! refusal is an [`ApiError`], written in `error`; a body is an
//! [`extract::ApiJson`], read (`read`) by the handler once what comes before
//! it has been checked; a query, a name and a segment are the types of
//! `inputs`. Adding an endpoint is a route in [`routes`] and a handler.
//!
//! Tool credentials are made and ended here, and `GET /v1/me` says who is
//! signed in; whether a request was signed in with a tool credential comes
//! from the gate ([`SignedInWith`]).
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
use hyper::HeaderMap;

use crate::administrators::{ADMIN_READ_TIME, Standing};
pub use crate::api_login::SignedInWith;
pub(crate) use crate::api_login::{Caller, Unidentified};
use crate::api_path::ApiPattern;
use crate::app_logs::Logs;
use crate::oidc::Oidc;
use crate::oplog::OperationLog;
use crate::origin::Public;
use crate::own_db::OwnDatabases;
use crate::platform_db::DbError;
use crate::platform_db::PlatformDatabase;
use crate::registry::Registry;
use crate::resource_changes::Changes;
use crate::resource_name::ResourceName;
use crate::resources::{ResourceKind, Resources};
use crate::route_table;
use crate::sign_in::Stated;
use crate::storage::Storage;
use crate::tool_credentials::{Digest, ToolCredentials};
use crate::user::User;
mod admin;
mod administrators;
mod applications;
mod credentials;
pub(crate) mod drift;
mod error;
mod extract;
mod forms;
mod groups;
mod inputs;
mod jobs;
mod limits;
mod outbound;
mod queries;
mod resources;
mod retention;
#[cfg(test)]
mod routes_tests;
mod secrets;
mod source;
mod static_files;
pub(crate) mod wire;
pub(crate) use admin::{
    AdminRead, AdminResourcePage, CutDeclared, EntriesView, MAX_ADMIN_PAGE, Which,
};
pub use administrators::made_on_host;
pub(crate) use error::ApiError;
pub(crate) use extract::Callers;
use extract::{Administrators, Anyone, ApiRoute, Finished, SetupOrAdministrators, Then, Users};
pub(crate) use forms::{DescribeIn, GroupIn, LimitIn, RetentionIn};
pub(crate) use forms::{FormProblem, MAX_ENTRY_BYTES, read_version};
pub(crate) use inputs::group_segment;
pub(crate) use queries::{
    Given, HolderProblem, HolderQuery, LogFilter, LogParams, LogProblem, LogQuery,
};
pub(crate) use wire::{AdminResourceView, AdminResourcesView};

/// An installation can prepare OIDC before its first connection. A
/// stand-in Group exists only with the stand-in sign-in method.
#[derive(Clone)]
pub(crate) enum Authentication {
    StandIn {
        group: Option<Arc<crate::user::ProviderGroup<'static>>>,
    },
    Oidc(Arc<Oidc>),
    NoKey,
}

impl Authentication {
    pub(crate) fn oidc(&self) -> Option<&Arc<Oidc>> {
        match self {
            Self::Oidc(oidc) => Some(oidc),
            Self::StandIn { .. } | Self::NoKey => None,
        }
    }

    pub(crate) fn stand_in(&self) -> bool {
        matches!(self, Self::StandIn { .. })
    }

    fn group(&self) -> Option<&str> {
        match self {
            Self::StandIn { group } => group.as_deref().map(crate::user::ProviderGroup::as_str),
            Self::Oidc(_) | Self::NoKey => None,
        }
    }
}

/// The identities and installation facts used by the API.
pub(crate) struct Signing {
    pub(crate) method: Authentication,
    pub(crate) administrators: Arc<crate::administrators::Administrators>,
    pub(crate) database: Arc<PlatformDatabase>,
    pub(crate) public: Public,
    pub(crate) everyone_write_page: fn(&str) -> String,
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
    secrets: Arc<crate::credentials::application::Secrets>,
    /// The installation's limits, from memory.
    limits: Arc<crate::limits::Installation>,
    /// The retention period for future deletions, from memory.
    retention: Arc<crate::retention::Installation>,
    changes: Arc<Changes>,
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
    /// The Groups of the platform.
    groups: crate::groups::Groups,
    /// The Applications' own databases, for their keys' rotation.
    own: Arc<OwnDatabases>,
}

pub use crate::resource_changes::CHECKS_AT_ONCE;

/// Readings for Platform administrators at once in the program.
const ADMIN_READINGS: usize = 2;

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
    pub(crate) fn resource_kinds(&self) -> BTreeMap<ResourceName, ResourceKind> {
        self.resources
            .list()
            .into_iter()
            .map(|resource| (resource.name.clone(), resource.kind))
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
    pub(crate) fn new(
        registry: Arc<Registry>,
        resources: Arc<Resources>,
        outbound: Arc<crate::outbound::Outbound>,
        secrets: Arc<crate::credentials::application::Secrets>,
        limits: Arc<crate::limits::Installation>,
        retention: Arc<crate::retention::Installation>,
        storage: Arc<Storage>,
        log: Arc<OperationLog>,
        logs: Arc<Logs>,
        credentials: Arc<ToolCredentials>,
        domain: Arc<str>,
        signing: Signing,
        own: Arc<OwnDatabases>,
    ) -> Self {
        let groups = crate::groups::Groups::new(
            Arc::clone(&signing.database),
            Arc::clone(&signing.administrators),
            Arc::clone(&resources),
            Arc::clone(&registry),
        );
        Self {
            changes: Changes::new(Arc::clone(&resources), storage),
            groups,
            registry,
            resources,
            outbound,
            secrets,
            limits,
            retention,
            log,
            logs,
            credentials,
            domain,
            signing,
            readings: tokio::sync::Semaphore::new(ADMIN_READINGS),
            own,
        }
    }

    pub(crate) fn database(&self) -> &Arc<PlatformDatabase> {
        &self.signing.database
    }

    pub(crate) fn authentication(&self) -> &Authentication {
        &self.signing.method
    }

    pub(crate) fn administration(&self) -> crate::api_login::Administration<'_> {
        crate::api_login::Administration::new(
            &self.signing.administrators,
            self.signing.method.group(),
        )
    }

    /// Whether `user` is a Platform administrator now: the one decision
    /// (crate::administrators), of the list, the User and the stand-in's
    /// Group.
    pub(crate) fn administrator_standing(&self, user: &User) -> Standing {
        self.administration().standing(user)
    }

    pub(crate) fn administrator_role(
        &self,
        signed: &Arc<crate::api_login::SignedUser>,
    ) -> crate::api_login::Role {
        self.administration().role(signed)
    }

    /// The Groups of the platform.
    pub(crate) fn groups(&self) -> &crate::groups::Groups {
        &self.groups
    }

    /// The administrators' list.
    pub(crate) fn administrators(&self) -> &crate::administrators::Administrators {
        &self.signing.administrators
    }

    /// How many people's Groups were read in each state.
    pub(crate) async fn groups_counts(
        &self,
    ) -> Result<crate::oidc::connection::GroupsCounts, DbError> {
        crate::oidc::connection::groups_counts(&self.signing.database).await
    }

    /// The directory Groups seen whose name, address or id holds `query`:
    /// what `GET /v1/directory-groups` and the Groups section list.
    pub(crate) async fn directory_groups(
        &self,
        query: Option<&str>,
    ) -> Result<crate::oidc::directory::SeenList, DbError> {
        crate::oidc::directory::seen(&self.signing.database, query).await
    }

    /// What the installation's page says beside the directory.
    pub(crate) async fn directory_notes(
        &self,
    ) -> Result<crate::oidc::connection::DirectoryNotes, DbError> {
        crate::oidc::connection::directory_notes(&self.signing.database).await
    }

    /// Whether `user` is a Platform administrator now, known: a list that
    /// is not known now makes nobody one.
    pub(crate) fn is_administrator(&self, user: &User) -> bool {
        self.administrator_standing(user) == Standing::Administrator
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
        stated: Stated,
    ) -> Result<Caller, Unidentified> {
        crate::api_login::identify(
            &self.credentials,
            self.signing.method.oidc().map(Arc::as_ref),
            headers,
            stated,
        )
        .await
    }

    pub(crate) async fn tool_user(&self, digest: Digest) -> Result<User, Unidentified> {
        crate::api_login::tool_user(
            &self.credentials,
            self.signing.method.oidc().map(Arc::as_ref),
            digest,
        )
        .await
    }
}

/// What the routes of the API that axum routes need of the program: the API
/// itself, and who is calling ([`Callers`]).
pub(crate) trait ApiHost: Callers {
    fn api(&self) -> &Api;
}

/// The router being built, and the paths registered in it (`routes()` drops
/// the list; the tests read it to hold the table of who may against it).
struct Table<H> {
    router: Router<Arc<H>>,
    paths: Vec<&'static str>,
}

impl<H: ApiHost> Table<H> {
    /// Registers `route` at `pattern`, and at every form of it with some of
    /// its captures empty ([`route_table::register`], which the pages' routes
    /// are registered by too). Only what [`ApiRoute::finish`] makes is taken.
    fn register(&mut self, pattern: ApiPattern, route: &Finished<H>) {
        self.paths.push(pattern.word());
        self.router = route_table::register(
            std::mem::take(&mut self.router),
            pattern.word(),
            route.router(),
        );
    }
}

/// The paths of the API that axum routes (ADR 0030), each registered once,
/// with, for each method it takes, who may and the handler, behind the gate
/// that enforces it. Every other method of a path here is `405` with
/// `Allow`, after who is calling and the body, as the contract orders;
/// `HEAD` is never taken. A path that is not here is the API's own `404`,
/// after who is calling.
pub(crate) fn routes<H: ApiHost>(host: Arc<H>) -> Router {
    built(host).0
}

/// [`routes`], and the paths it registered, each once.
fn built<H: ApiHost>(host: Arc<H>) -> (Router, Vec<&'static str>) {
    let route = || ApiRoute::new(&host);
    let mut table = Table {
        router: Router::new(),
        paths: Vec::new(),
    };
    table.register(
        ApiPattern::Me,
        &route().get(Users, credentials::me::<H>).finish(),
    );
    table.register(
        ApiPattern::Installation,
        &route().get(Anyone, credentials::installation::<H>).finish(),
    );
    table.register(
        ApiPattern::ToolSignIns,
        &route()
            .post(Anyone, credentials::tool_sign_ins::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::ToolCredentials,
        &route()
            .post(Users, credentials::make_credential::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::CurrentToolCredential,
        &route()
            .delete(Users, credentials::end_credential::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Oidc,
        &route()
            .administrators()
            .get(Administrators, credentials::oidc_read::<H>)
            .put(SetupOrAdministrators, credentials::oidc_connect::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Applications,
        &route()
            .get(Users, applications::list::<H>)
            .post(Users, applications::create::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Application,
        &route()
            .get(Users, applications::show::<H>)
            .refusing(Then::Application)
            .finish(),
    );
    table.register(
        ApiPattern::Jobs,
        &route()
            .small()
            .get(Users, jobs::list::<H>)
            .post(Users, jobs::submit::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Job,
        &route().small().post(Users, jobs::change::<H>).finish(),
    );
    table.register(
        ApiPattern::Secrets,
        &route().small().get(Users, secrets::list::<H>).finish(),
    );
    table.register(
        ApiPattern::Secret,
        &route()
            .small()
            .signed_in_others()
            .put(Administrators, secrets::set::<H>)
            .delete(Administrators, secrets::remove::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Drift,
        &route().small().get(Users, drift::application::<H>).finish(),
    );
    table.register(
        ApiPattern::AdminDrift,
        &route()
            .small()
            .get(Administrators, drift::all::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::GitDiscovery,
        &route().small().get(Users, source::discovery::<H>).finish(),
    );
    table.register(
        ApiPattern::GitUpload,
        &route().post(Users, source::upload_pack::<H>).finish(),
    );
    table.register(
        ApiPattern::GitReceive,
        &route().post(Users, source::receive_pack::<H>).finish(),
    );
    table.register(
        ApiPattern::Source,
        &route()
            .get(Users, source::checkout::<H>)
            .post(Users, source::publish::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Pushes,
        &route().small().get(Users, source::pushes::<H>).finish(),
    );
    table.register(
        ApiPattern::Versions,
        &route()
            .get(Users, applications::versions::<H>)
            .post(Users, applications::send_version::<H>)
            .refusing(Then::Application)
            .finish(),
    );
    table.register(
        ApiPattern::Version,
        &route()
            .get(Users, applications::version::<H>)
            .refusing(Then::ApplicationVersion)
            .finish(),
    );
    table.register(
        ApiPattern::VersionStatic,
        &route()
            .get(Users, static_files::version_static::<H>)
            .refusing(Then::ApplicationVersion)
            .finish(),
    );
    table.register(
        ApiPattern::StaticMissing,
        &route().post(Users, static_files::missing::<H>).finish(),
    );
    table.register(
        ApiPattern::StaticFile,
        &route()
            .streamed()
            .put(Users, static_files::send_file::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::StaticMissingById,
        &route()
            .post(Users, static_files::missing_by_id::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::StaticFileById,
        &route()
            .streamed()
            .put(Users, static_files::send_file_by_id::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::GoBack,
        &route()
            .post(Users, applications::go_back::<H>)
            .refusing(Then::Application)
            .finish(),
    );
    table.register(
        ApiPattern::Logs,
        &route()
            .get(Users, applications::logs::<H>)
            .refusing(Then::Application)
            .finish(),
    );
    table.register(
        ApiPattern::Contributors,
        &route()
            .post(Users, applications::contributors::<H>)
            .refusing(Then::Application)
            .finish(),
    );
    table.register(
        ApiPattern::Sharing,
        &route()
            .post(Users, applications::sharing::<H>)
            .refusing(Then::Application)
            .finish(),
    );
    table.register(
        ApiPattern::Delete,
        &route()
            .post(Users, applications::delete::<H>)
            .refusing(Then::Application)
            .finish(),
    );
    table.register(
        ApiPattern::Restore,
        &route()
            .post(Administrators, applications::restore::<H>)
            .administrators()
            .finish(),
    );
    table.register(
        ApiPattern::Disable,
        &route()
            .post(Administrators, applications::disable::<H>)
            .refusing(Then::ApplicationSwitch)
            .finish(),
    );
    table.register(
        ApiPattern::Enable,
        &route()
            .post(Administrators, applications::enable::<H>)
            .refusing(Then::ApplicationSwitch)
            .finish(),
    );
    table.register(
        ApiPattern::RotateHistory,
        &route()
            .post(Administrators, applications::rotate_history_keys::<H>)
            .refusing(Then::ApplicationHistoryKeys)
            .finish(),
    );
    table.register(
        ApiPattern::AdminApplications,
        &route()
            .get(Administrators, admin::applications::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::AdminResources,
        &route()
            .small()
            .get(Administrators, admin::resources_list::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::AdminResource,
        &route()
            .small()
            .get(Administrators, admin::resource::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::AdminGrants,
        &route()
            .small()
            .get(Administrators, admin::grants::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::DirectoryGroups,
        &route()
            .get(Administrators, admin::directory_groups::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::OperationLog,
        &route()
            .get(Administrators, admin::operation_log::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Resources,
        &route()
            .small()
            .administrators()
            .get(Users, resources::list::<H>)
            .post(Administrators, resources::register::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Resource,
        &route()
            .small()
            .get(Users, resources::show::<H>)
            .patch(Administrators, resources::patch::<H>)
            .delete(Administrators, resources::remove::<H>)
            .refusing(Then::Resource)
            .finish(),
    );
    table.register(
        ApiPattern::Grants,
        &route()
            .small()
            .administrators()
            .get(Administrators, resources::grants_list::<H>)
            .post(Administrators, resources::grants_give::<H>)
            .delete(Administrators, resources::grants_revoke_holder::<H>)
            .refusing(Then::ResourceGrants)
            .finish(),
    );
    table.register(
        ApiPattern::Grant,
        &route()
            .small()
            .delete(Administrators, resources::grant_revoke::<H>)
            .finish(),
    );
    // Not a path of "Resources and Grants in full": 16 MiB, as any other.
    table.register(
        ApiPattern::Structure,
        &route()
            .get(Users, resources::structure::<H>)
            .refusing(Then::Resource)
            .finish(),
    );
    table.register(
        ApiPattern::Connection,
        &route()
            .small()
            .put(Administrators, resources::connection::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Location,
        &route()
            .small()
            .put(Administrators, resources::location::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Administrators,
        &route()
            .administrators()
            .get(Administrators, administrators::list::<H>)
            .post(Administrators, administrators::change::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Groups,
        &route()
            .administrators()
            .get(Users, groups::list::<H>)
            .post(Administrators, groups::create::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Group,
        &route()
            .administrators()
            .get(Administrators, groups::show::<H>)
            .post(Administrators, groups::describe::<H>)
            .delete(Administrators, groups::remove::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::GroupMembers,
        &route()
            .administrators()
            .post(Administrators, groups::members::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::OutboundHosts,
        &route().get(Users, outbound::list::<H>).finish(),
    );
    table.register(
        ApiPattern::OutboundHost,
        &route()
            .put(Administrators, outbound::add::<H>)
            .delete(Administrators, outbound::remove::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Limits,
        &route().get(Users, limits::list::<H>).finish(),
    );
    table.register(
        ApiPattern::Limit,
        &route()
            .small()
            .administrators()
            .put(Administrators, limits::set::<H>)
            .delete(Administrators, limits::put_back::<H>)
            .finish(),
    );
    table.register(
        ApiPattern::Retention,
        &route()
            .signed_in_others()
            .get(Users, retention::show::<H>)
            .put(Administrators, retention::set::<H>)
            .delete(Administrators, retention::put_back::<H>)
            .finish(),
    );
    let router = table
        .router
        .fallback_service(ApiRoute::unknown_path(&host))
        .with_state(host);
    (router, table.paths)
}

/// The paths `routes()` registers, from the code.
#[cfg(test)]
pub(crate) fn registered_paths<H: ApiHost>(host: Arc<H>) -> Vec<&'static str> {
    built(host).1
}

#[cfg(test)]
mod tests {
    use super::extract::ApiJson;
    use super::forms::{CreateIn, RegisterIn, read_version};
    use super::inputs::{PathName, VersionPath};

    fn version_number(text: &str) -> Option<u64> {
        VersionPath::read(text).map(|number| number.0.get())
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
        assert!(ApiJson::<CreateIn>::parse(br#"{"name":"a","description":"d"}"#).is_ok());
        for body in [
            &br#"["a"]"#[..],
            br#"{"name":"a","name":"b"}"#,
            br#"{"name":"a","other":[1]}"#,
            br#"{"name":5}"#,
            br#"{}"#,
            b"{\"name\":\"\xff\"}",
        ] {
            assert!(
                ApiJson::<CreateIn>::parse(body).is_err(),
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
            ApiJson::<RegisterIn>::parse(body)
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
            "read":{"role":"r","password":"secret-password"},"member-it-wrote":"secret-value"}}"#,
        );
        // An unknown key is echoed (the request wrote it, and the answer
        // names it by its place); its value never is.
        assert!(problem.contains("connection.member-it-wrote"), "{problem}");
        assert!(
            !problem.contains("secret-password") && !problem.contains("secret-value"),
            "{problem}"
        );
        // And a key is echoed only capped: 64 characters of 300.
        let long = "k".repeat(300);
        let body = format!(
            r#"{{"name":"d","kind":"postgres","description":"d","owner":"o","contact":"c","{long}":"secret-value"}}"#
        );
        let problem = said(body.as_bytes());
        assert!(problem.contains(&"k".repeat(64)), "{problem}");
        assert!(!problem.contains(&"k".repeat(65)), "{problem}");
        assert!(!problem.contains("secret-value"), "{problem}");
    }
}
