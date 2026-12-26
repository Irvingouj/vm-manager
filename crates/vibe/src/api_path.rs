//! The API's paths, written once (ADR 0030): what the server registers and
//! what the tool requests are the same table, so that a path the server
//! renames is a compile error in the tool and not a failure at a run.
//!
//! - [`ApiPattern`] is a path as the server registers it: the axum pattern
//!   with its `{captures}`, one variant a route. `api::routes` registers
//!   `ApiPattern::X.word()` and nothing else.
//! - [`ApiPath`] is a concrete path a client requests: the same variants with
//!   the parts that fill the captures, each written as one path segment by
//!   [`crate::percent::encode_segment`] (a part is text the Builder typed,
//!   and the API's own refusal says what is wrong with it, so a part is not
//!   checked here). [`ApiPath::pattern`] is the pattern it is a path of.
//! - [`shape`] holds the queries those paths take: each a type that the
//!   server reads (`Deserialize`, with its own checked types for the members)
//!   and the tool writes (`Serialize`, with text and numbers), over
//!   [`crate::query`]. The names of the parameters are written once, here.
//!
//! A test below sends every variant's path, with names that need encoding,
//! through an axum router registered by the patterns, and holds which pattern
//! matched and what each capture was.

use std::fmt;

use serde::Serialize;

words! {
    /// A path of the API as the server registers it, one variant a route.
    ApiPattern {
        Me => "/v1/me",
        Installation => "/v1/installation",
        ToolSignIns => "/v1/tool-sign-ins",
        ToolCredentials => "/v1/tool-credentials",
        CurrentToolCredential => "/v1/tool-credentials/current",
        Oidc => "/v1/oidc",
        Applications => "/v1/applications",
        Application => "/v1/applications/{name}",
        Secrets => "/v1/applications/{name}/secrets",
        Jobs => "/v1/applications/{name}/jobs",
        Job => "/v1/applications/{name}/jobs/{id}",
        Secret => "/v1/applications/{name}/secrets/{binding}",
        Versions => "/v1/applications/{name}/versions",
        Source => "/v1/applications/{name}/source",
        Pushes => "/v1/applications/{name}/pushes",
        GitDiscovery => "/v1/applications/{name}/git/{application_id}/info/refs",
        GitUpload => "/v1/applications/{name}/git/{application_id}/git-upload-pack",
        GitReceive => "/v1/applications/{name}/git/{application_id}/git-receive-pack",
        Drift => "/v1/applications/{name}/drift",
        AdminDrift => "/v1/admin/drift",
        Version => "/v1/applications/{name}/versions/{number}",
        VersionStatic => "/v1/applications/{name}/versions/{number}/static",
        StaticMissing => "/v1/applications/{name}/static/missing",
        StaticFile => "/v1/applications/{name}/static/files/{sha256}",
        StaticMissingById => "/v1/applications/{name}/static/{application_id}/missing",
        StaticFileById => "/v1/applications/{name}/static/{application_id}/files/{sha256}",
        GoBack => "/v1/applications/{name}/go-back",
        Logs => "/v1/applications/{name}/logs",
        Contributors => "/v1/applications/{name}/contributors",
        Sharing => "/v1/applications/{name}/sharing",
        Delete => "/v1/applications/{name}/delete",
        Restore => "/v1/admin/applications/{name}/restore",
        Disable => "/v1/applications/{name}/disable",
        Enable => "/v1/applications/{name}/enable",
        RotateHistory => "/v1/applications/{name}/history-keys/rotate",
        AdminApplications => "/v1/admin/applications",
        AdminResources => "/v1/admin/resources",
        AdminResource => "/v1/admin/resources/{name}",
        AdminGrants => "/v1/admin/grants",
        OperationLog => "/v1/operation-log",
        Resources => "/v1/resources",
        Resource => "/v1/resources/{name}",
        Grants => "/v1/resources/{name}/grants",
        Grant => "/v1/resources/{name}/grants/{group}",
        Structure => "/v1/resources/{name}/structure",
        Connection => "/v1/resources/{name}/connection",
        Location => "/v1/resources/{name}/location",
        OutboundHosts => "/v1/outbound-hosts",
        OutboundHost => "/v1/outbound-hosts/{entry}",
        Administrators => "/v1/administrators",
        Groups => "/v1/groups",
        Group => "/v1/groups/{name}",
        GroupMembers => "/v1/groups/{name}/members",
        DirectoryGroups => "/v1/directory-groups",
        Limits => "/v1/limits",
        Limit => "/v1/limits/{name}",
        Retention => "/v1/retention",
    }
}

/// A concrete path of the API, built of the parts that fill the captures of
/// its [`ApiPattern`]: `to_string()` is what a client requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApiPath<'a> {
    Me,
    Installation,
    ToolSignIns,
    ToolCredentials,
    CurrentToolCredential,
    Oidc,
    Applications,
    Application(&'a str),
    Jobs(&'a str),
    Job {
        application: &'a str,
        id: &'a str,
    },
    Secrets {
        application: &'a str,
    },
    Secret {
        application: &'a str,
        binding: &'a str,
    },
    Versions(&'a str),
    Source(&'a str),
    Pushes(&'a str),
    GitDiscovery(&'a str, i64),
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Native Git builds this service path")
    )]
    GitUpload(&'a str, i64),
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Native Git builds this service path")
    )]
    GitReceive(&'a str, i64),
    Drift(&'a str),
    AdminDrift,
    Version(&'a str, u64),
    /// A Version's static files, listed.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the tool does not list a Version's files; the tests pin the path"
        )
    )]
    VersionStatic(&'a str, u64),
    /// Which static files an Application's name lacks.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "legacy clients use the name-only static paths; the tool uses the identity paths"
        )
    )]
    StaticMissing(&'a str),
    /// A static file sent for an Application's name, by its SHA-256.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "legacy clients use the name-only static paths; the tool uses the identity paths"
        )
    )]
    StaticFile {
        application: &'a str,
        sha256: &'a str,
    },
    /// Which static files an Application's identity lacks.
    StaticMissingById {
        application: &'a str,
        id: i64,
    },
    /// A static file sent for an Application's identity, by its SHA-256.
    StaticFileById {
        application: &'a str,
        id: i64,
        sha256: &'a str,
    },
    GoBack(&'a str),
    Logs(&'a str),
    Contributors(&'a str),
    Sharing(&'a str),
    Delete(&'a str),
    Restore(&'a str),
    Disable(&'a str),
    Enable(&'a str),
    /// Rotates an Application's Change history identity keys.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the tool has no command for rotating history keys; the tests pin the path"
        )
    )]
    RotateHistory(&'a str),
    AdminApplications,
    AdminResources,
    AdminResource(&'a str),
    AdminGrants,
    OperationLog,
    Resources,
    Resource(&'a str),
    /// A Resource's Grants, listed or given.
    Access(&'a str),
    /// A Grant of a Resource to a Group, ended.
    GroupAccess {
        resource: &'a str,
        group: &'a str,
    },
    Structure(&'a str),
    Connection(&'a str),
    Location(&'a str),
    OutboundHosts,
    OutboundHost(&'a str),
    Administrators,
    /// The Groups of the platform, listed or one made.
    Groups,
    /// A Group of the platform, by name.
    Group(&'a str),
    /// Its members, changed.
    GroupMembers(&'a str),
    /// The directory Groups the platform was told of.
    DirectoryGroups,
    /// The installation's limits.
    Limits,
    /// One limit, by name, set or put back.
    Limit(&'a str),
    /// The installation's retention period for future deletions.
    Retention,
}

impl ApiPath<'_> {
    /// The pattern this is a path of.
    pub(crate) fn pattern(&self) -> ApiPattern {
        match self {
            Self::Me => ApiPattern::Me,
            Self::Installation => ApiPattern::Installation,
            Self::ToolSignIns => ApiPattern::ToolSignIns,
            Self::ToolCredentials => ApiPattern::ToolCredentials,
            Self::CurrentToolCredential => ApiPattern::CurrentToolCredential,
            Self::Oidc => ApiPattern::Oidc,
            Self::Applications => ApiPattern::Applications,
            Self::Application(_) => ApiPattern::Application,
            Self::Secrets { .. } => ApiPattern::Secrets,
            Self::Jobs(_) => ApiPattern::Jobs,
            Self::Job { .. } => ApiPattern::Job,
            Self::Secret { .. } => ApiPattern::Secret,
            Self::Versions(_) => ApiPattern::Versions,
            Self::Source(_) => ApiPattern::Source,
            Self::Pushes(_) => ApiPattern::Pushes,
            Self::GitDiscovery(..) => ApiPattern::GitDiscovery,
            Self::GitUpload(..) => ApiPattern::GitUpload,
            Self::GitReceive(..) => ApiPattern::GitReceive,
            Self::Drift(_) => ApiPattern::Drift,
            Self::AdminDrift => ApiPattern::AdminDrift,
            Self::Version(..) => ApiPattern::Version,
            Self::VersionStatic(..) => ApiPattern::VersionStatic,
            Self::StaticMissing(_) => ApiPattern::StaticMissing,
            Self::StaticFile { .. } => ApiPattern::StaticFile,
            Self::StaticMissingById { .. } => ApiPattern::StaticMissingById,
            Self::StaticFileById { .. } => ApiPattern::StaticFileById,
            Self::GoBack(_) => ApiPattern::GoBack,
            Self::Logs(_) => ApiPattern::Logs,
            Self::Contributors(_) => ApiPattern::Contributors,
            Self::Sharing(_) => ApiPattern::Sharing,
            Self::Delete(_) => ApiPattern::Delete,
            Self::Restore(_) => ApiPattern::Restore,
            Self::Disable(_) => ApiPattern::Disable,
            Self::Enable(_) => ApiPattern::Enable,
            Self::RotateHistory(_) => ApiPattern::RotateHistory,
            Self::AdminApplications => ApiPattern::AdminApplications,
            Self::AdminResources => ApiPattern::AdminResources,
            Self::AdminResource(_) => ApiPattern::AdminResource,
            Self::AdminGrants => ApiPattern::AdminGrants,
            Self::OperationLog => ApiPattern::OperationLog,
            Self::Resources => ApiPattern::Resources,
            Self::Resource(_) => ApiPattern::Resource,
            Self::Access(_) => ApiPattern::Grants,
            Self::GroupAccess { .. } => ApiPattern::Grant,
            Self::Structure(_) => ApiPattern::Structure,
            Self::Connection(_) => ApiPattern::Connection,
            Self::Location(_) => ApiPattern::Location,
            Self::OutboundHosts => ApiPattern::OutboundHosts,
            Self::OutboundHost(_) => ApiPattern::OutboundHost,
            Self::Administrators => ApiPattern::Administrators,
            Self::Groups => ApiPattern::Groups,
            Self::Group(_) => ApiPattern::Group,
            Self::GroupMembers(_) => ApiPattern::GroupMembers,
            Self::DirectoryGroups => ApiPattern::DirectoryGroups,
            Self::Limits => ApiPattern::Limits,
            Self::Limit(_) => ApiPattern::Limit,
            Self::Retention => ApiPattern::Retention,
        }
    }

    /// This path as what a request is sent to.
    pub(crate) fn target(&self) -> ApiTarget {
        ApiTarget(self.to_string())
    }

    /// This path with `query` after it (`?a=b`, nothing when no member of it
    /// is given): the one way a client writes a query, from the type the
    /// server reads it as.
    pub(crate) fn with_query<Q: Serialize>(
        &self,
        query: &Q,
    ) -> Result<ApiTarget, crate::query::Unwritable> {
        let text = crate::query::write(query)?;
        Ok(ApiTarget(if text.is_empty() {
            self.to_string()
        } else {
            format!("{self}?{text}")
        }))
    }
}

/// What a request to the API is sent to: a path of [`ApiPath`], with its
/// query when it has one. The one type the tool's client takes, so that a
/// path written by hand is not one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApiTarget(String);

impl ApiTarget {
    /// The request target as it is written in the request line.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// A part as one path segment.
struct Part<'a>(&'a str);

impl fmt::Display for Part<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&crate::percent::encode_segment(self.0))
    }
}

impl fmt::Display for ApiPath<'_> {
    /// The pattern with each `{capture}` filled by its part, in order.
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let number;
        let (first, second, third): (Option<&str>, Option<&str>, Option<&str>) = match self {
            Self::Application(a)
            | Self::Jobs(a)
            | Self::Secrets { application: a }
            | Self::Versions(a)
            | Self::Source(a)
            | Self::Pushes(a)
            | Self::Drift(a)
            | Self::StaticMissing(a)
            | Self::GoBack(a)
            | Self::Logs(a)
            | Self::Contributors(a)
            | Self::Sharing(a)
            | Self::Delete(a)
            | Self::Restore(a)
            | Self::Disable(a)
            | Self::Enable(a)
            | Self::RotateHistory(a)
            | Self::AdminResource(a)
            | Self::Resource(a)
            | Self::Access(a)
            | Self::Structure(a)
            | Self::Connection(a)
            | Self::Location(a)
            | Self::OutboundHost(a)
            | Self::Group(a)
            | Self::GroupMembers(a)
            | Self::Limit(a) => (Some(a), None, None),
            Self::GitDiscovery(a, n)
            | Self::GitUpload(a, n)
            | Self::GitReceive(a, n)
            | Self::StaticMissingById {
                application: a,
                id: n,
            } => {
                number = n.to_string();
                (Some(a), Some(number.as_str()), None)
            }
            Self::Version(a, n) | Self::VersionStatic(a, n) => {
                number = n.to_string();
                (Some(a), Some(number.as_str()), None)
            }
            Self::StaticFileById {
                application,
                id,
                sha256,
            } => {
                number = id.to_string();
                (Some(application), Some(number.as_str()), Some(sha256))
            }
            Self::GroupAccess { resource, group } => (Some(resource), Some(group), None),
            Self::Job { application, id } => (Some(application), Some(id), None),
            Self::Secret {
                application,
                binding,
            } => (Some(application), Some(binding), None),
            Self::StaticFile {
                application,
                sha256,
            } => (Some(application), Some(sha256), None),
            Self::Me
            | Self::Installation
            | Self::ToolSignIns
            | Self::ToolCredentials
            | Self::CurrentToolCredential
            | Self::Oidc
            | Self::Applications
            | Self::AdminApplications
            | Self::AdminDrift
            | Self::AdminResources
            | Self::AdminGrants
            | Self::OperationLog
            | Self::Resources
            | Self::OutboundHosts
            | Self::Administrators
            | Self::Groups
            | Self::DirectoryGroups
            | Self::Limits
            | Self::Retention => (None, None, None),
        };
        let mut parts = [first, second, third].into_iter().flatten();
        let mut rest = self.pattern().word();
        // A capture with no part would be a variant that does not carry
        // what its pattern has: written as nothing (and found by the test
        // of every variant), never an error that `to_string` would panic on.
        while let Some((before, from)) = rest.split_once('{') {
            out.write_str(before)?;
            rest = from.split_once('}').map_or("", |(_, after)| after);
            if let Some(part) = parts.next() {
                write!(out, "{}", Part(part))?;
            }
        }
        out.write_str(rest)
    }
}

/// Git builds each service path from this remote.
pub(crate) fn git_remote(
    application: &crate::application_name::ApplicationName,
    id: i64,
) -> String {
    let discovery = ApiPath::GitDiscovery(application, id).to_string();
    discovery.trim_end_matches("/info/refs").to_owned()
}

/// The queries the API's paths take, one type each, which the server reads
/// and the tool writes (ADR 0030). A member's type is a parameter: the server
/// reads each as the checked type of its own (a [`crate`] `Limit`, a name
/// that an Application could have), the tool writes text and numbers as the
/// Builder gave them, so that the API's refusal is what the Builder reads.
pub(crate) mod shape {
    use serde::{Deserialize, Serialize};

    #[derive(Deserialize, Serialize)]
    pub(crate) struct SourceQuery<T> {
        pub(crate) commit: Option<T>,
    }

    #[derive(Deserialize, Serialize)]
    pub(crate) struct DriftQuery<A> {
        pub(crate) after: Option<A>,
    }

    /// `?limit` alone: `GET /v1/applications/<name>/versions`, and the
    /// `limit` of the Operation log's reading beside the filters.
    #[derive(Debug, Deserialize, Serialize)]
    pub(crate) struct LimitQuery<L> {
        pub(crate) limit: Option<L>,
    }

    /// `GET /v1/applications/<name>/logs`: `?limit`, `?after` and
    /// `?request`.
    #[derive(Debug, Deserialize, Serialize)]
    pub(crate) struct LogsQuery<L, A, R> {
        pub(crate) limit: Option<L>,
        pub(crate) after: Option<A>,
        pub(crate) request: Option<R>,
    }

    /// `GET /v1/admin/applications` and `GET /v1/admin/resources`: `?limit`
    /// and `?after`, a name.
    #[derive(Debug, Deserialize, Serialize)]
    pub(crate) struct PageQuery<L, A> {
        pub(crate) limit: Option<L>,
        pub(crate) after: Option<A>,
    }

    /// Who holds a Grant, as a query names them: exactly one of `?group`
    /// (with `?source=platform` for a Group of the platform), `?user`,
    /// `?email` and `?everyone=true`. `GET /v1/admin/grants` and
    /// `DELETE /v1/resources/<name>/grants`.
    #[derive(Debug, Deserialize, Serialize)]
    pub(crate) struct HolderQuery<T> {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub(crate) group: Option<T>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub(crate) user: Option<T>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub(crate) email: Option<T>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub(crate) everyone: Option<T>,
        /// Beside `group`: `directory` (as when absent) or `platform`.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub(crate) source: Option<T>,
    }

    /// `GET /v1/directory-groups`: `?q`, the text a Group's name, address or
    /// id holds.
    #[derive(Debug, Deserialize, Serialize)]
    pub(crate) struct DirectoryGroupsQuery<Q> {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub(crate) q: Option<Q>,
    }

    /// Two queries written as one, for what the server reads as two types
    /// that one query holds (the Operation log's filters, which the Dashboard
    /// reads too, and its `limit`).
    #[derive(Debug, Serialize)]
    pub(crate) struct Joined<A, B> {
        #[serde(flatten)]
        pub(crate) first: A,
        #[serde(flatten)]
        pub(crate) second: B,
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::extract::MatchedPath;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt;

    use super::shape::{HolderQuery, Joined, LimitQuery, LogsQuery, PageQuery};
    use super::{ApiPath, ApiPattern, ApiTarget};
    use crate::route_table;

    /// A name with every kind of byte a segment must write as `%XX`.
    const HARD: &str = "a b/c?d#e%f\u{e9}+&=";

    /// Every variant, built from `name` (and `group`).
    fn every<'a>(name: &'a str, group: &'a str) -> Vec<ApiPath<'a>> {
        vec![
            ApiPath::Me,
            ApiPath::Installation,
            ApiPath::ToolSignIns,
            ApiPath::ToolCredentials,
            ApiPath::CurrentToolCredential,
            ApiPath::Oidc,
            ApiPath::Applications,
            ApiPath::Application(name),
            ApiPath::GitDiscovery(name, 7),
            ApiPath::GitUpload(name, 7),
            ApiPath::GitReceive(name, 7),
            ApiPath::Source(name),
            ApiPath::Pushes(name),
            ApiPath::Versions(name),
            ApiPath::Version(name, 7),
            ApiPath::VersionStatic(name, 7),
            ApiPath::StaticMissing(name),
            ApiPath::StaticFile {
                application: name,
                sha256: group,
            },
            ApiPath::StaticMissingById {
                application: name,
                id: 7,
            },
            ApiPath::StaticFileById {
                application: name,
                id: 7,
                sha256: group,
            },
            ApiPath::GoBack(name),
            ApiPath::Delete(name),
            ApiPath::Logs(name),
            ApiPath::Drift(name),
            ApiPath::Contributors(name),
            ApiPath::Sharing(name),
            ApiPath::Secrets { application: name },
            ApiPath::Secret {
                application: name,
                binding: group,
            },
            ApiPath::Jobs(name),
            ApiPath::Job {
                application: name,
                id: group,
            },
            ApiPath::Disable(name),
            ApiPath::Enable(name),
            ApiPath::Restore(name),
            ApiPath::RotateHistory(name),
            ApiPath::AdminApplications,
            ApiPath::AdminDrift,
            ApiPath::AdminResources,
            ApiPath::AdminResource(name),
            ApiPath::AdminGrants,
            ApiPath::OperationLog,
            ApiPath::Resources,
            ApiPath::Resource(name),
            ApiPath::Access(name),
            ApiPath::GroupAccess {
                resource: name,
                group,
            },
            ApiPath::Structure(name),
            ApiPath::Connection(name),
            ApiPath::Location(name),
            ApiPath::OutboundHosts,
            ApiPath::OutboundHost(name),
            ApiPath::Administrators,
            ApiPath::Groups,
            ApiPath::Group(name),
            ApiPath::GroupMembers(name),
            ApiPath::DirectoryGroups,
            ApiPath::Limits,
            ApiPath::Limit(name),
            ApiPath::Retention,
        ]
    }

    /// The router the server's patterns make, each answering which pattern
    /// matched and the captures as sent (`route_table::segment`, which is how
    /// the API reads them), for the one path of that pattern.
    fn router() -> Router {
        ApiPattern::ALL
            .iter()
            .fold(Router::new(), |router, pattern| {
                let word = pattern.word();
                route_table::register(
                    router,
                    word,
                    &get(
                        |matched: MatchedPath, parts: axum::http::request::Parts| async move {
                            let seen: Vec<String> = [
                                "name",
                                "number",
                                "application_id",
                                "group",
                                "entry",
                                "sha256",
                                "binding",
                                "id",
                            ]
                            .iter()
                            .filter_map(|capture| {
                                route_table::segment(&parts, capture)
                                    .map(|part| format!("{capture}={part}"))
                            })
                            .collect();
                            format!("{} {}", matched.as_str(), seen.join(" "))
                        },
                    ),
                )
            })
    }

    async fn answer(path: &str) -> (StatusCode, String) {
        let request = Request::builder().uri(path).body(Body::empty());
        let Ok(request) = request else {
            return (StatusCode::BAD_REQUEST, format!("not a uri: {path}"));
        };
        let Ok(response) = router().oneshot(request).await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap_or_default();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// `Display` writes a capture with no part as nothing (never an error:
    /// `to_string` would panic on the tool's path), so a variant that carries
    /// fewer parts than its pattern has captures is found here: every
    /// capture of every variant's pattern is filled, by the part in its place.
    #[test]
    fn every_variant_carries_exactly_the_parts_its_pattern_has_captures() {
        for path in every("P1", "P2") {
            let pattern = path.pattern().word();
            let captures = pattern.matches('{').count();
            let sent = path.to_string();
            assert!(!sent.contains("//") && !sent.contains('{'), "{sent}");
            let filled = sent.matches("P1").count()
                + sent.matches("P2").count()
                + usize::from(sent.ends_with("/7") || sent.contains("/7/"));
            assert_eq!(filled, captures, "{sent} for {pattern}");
            // The pattern's static segments are all there, in order.
            let statics: Vec<&str> = pattern.split('/').filter(|s| !s.starts_with('{')).collect();
            let wrote: Vec<&str> = sent.split('/').collect();
            assert_eq!(statics.len() + captures, wrote.len(), "{sent}");
        }
    }

    #[test]
    fn every_pattern_has_a_variant_and_the_other_way_round() {
        let paths = every("n", "g");
        assert_eq!(paths.len(), ApiPattern::ALL.len());
        let mut made: Vec<&str> = paths.iter().map(|path| path.pattern().word()).collect();
        made.sort_unstable();
        let mut written: Vec<&str> = ApiPattern::ALL.iter().map(|p| p.word()).collect();
        written.sort_unstable();
        assert_eq!(made, written);
        written.dedup();
        assert_eq!(written.len(), ApiPattern::ALL.len(), "a pattern twice");
    }

    #[tokio::test]
    async fn the_path_a_client_builds_for_every_variant_matches_the_pattern_the_server_registers() {
        for (name, group) in [("shop", "staff"), (HARD, "a b/\u{e9}%2F")] {
            for path in every(name, group) {
                let sent = path.to_string();
                assert!(sent.starts_with("/v1/"), "{sent}");
                assert!(
                    !sent.contains(['?', '#', ' ']) && sent.matches('/').count() >= 2,
                    "{sent}: a part leaked"
                );
                let (status, said) = answer(&sent).await;
                assert_eq!(status, StatusCode::OK, "{sent}: {said}");
                let (matched, captures) = said.split_once(' ').unwrap_or((&said, ""));
                assert_eq!(matched, path.pattern().word(), "{sent}");
                let encoded = |text: &str| crate::percent::encode_segment(text);
                let expected = match path {
                    ApiPath::Version(..) | ApiPath::VersionStatic(..) => {
                        format!("name={} number=7", encoded(name))
                    }
                    ApiPath::GitDiscovery(..)
                    | ApiPath::GitUpload(..)
                    | ApiPath::GitReceive(..)
                    | ApiPath::StaticMissingById { .. } => {
                        format!("name={} application_id=7", encoded(name))
                    }
                    ApiPath::StaticFileById { .. } => {
                        format!(
                            "name={} application_id=7 sha256={}",
                            encoded(name),
                            encoded(group)
                        )
                    }
                    ApiPath::StaticFile { .. } => {
                        format!("name={} sha256={}", encoded(name), encoded(group))
                    }
                    ApiPath::GroupAccess { .. } => {
                        format!("name={} group={}", encoded(name), encoded(group))
                    }
                    ApiPath::Secret { .. } => {
                        format!("name={} binding={}", encoded(name), encoded(group))
                    }
                    ApiPath::Job { .. } => {
                        format!("name={} id={}", encoded(name), encoded(group))
                    }
                    ApiPath::OutboundHost(_) => format!("entry={}", encoded(name)),
                    ApiPath::Me
                    | ApiPath::Installation
                    | ApiPath::ToolSignIns
                    | ApiPath::ToolCredentials
                    | ApiPath::CurrentToolCredential
                    | ApiPath::Oidc
                    | ApiPath::Applications
                    | ApiPath::AdminApplications
                    | ApiPath::AdminDrift
                    | ApiPath::AdminResources
                    | ApiPath::AdminGrants
                    | ApiPath::OperationLog
                    | ApiPath::Resources
                    | ApiPath::OutboundHosts
                    | ApiPath::Administrators
                    | ApiPath::Groups
                    | ApiPath::DirectoryGroups
                    | ApiPath::Limits
                    | ApiPath::Retention => String::new(),
                    _ => format!("name={}", encoded(name)),
                };
                assert_eq!(captures, expected, "{sent}");
                // What the API reads back from the segment is the text.
                for part in captures.split(' ').filter_map(|c| c.split_once('=')) {
                    let text = crate::percent::decode_with(part.1, crate::percent::Plus::Kept);
                    assert!(
                        text.as_deref() == Some(name)
                            || text.as_deref() == Some(group)
                            || text.as_deref() == Some("7"),
                        "{sent}: {part:?} is not a part given"
                    );
                }
            }
        }
    }

    #[test]
    fn a_query_is_written_from_the_type_the_server_reads_and_only_what_is_given() {
        let path = ApiPath::Logs("shop");
        let all: LogsQuery<u16, &str, &str> = LogsQuery {
            limit: Some(5),
            after: Some("12"),
            request: Some("a b&c=d"),
        };
        assert_eq!(
            path.with_query(&all).ok().as_ref().map(ApiTarget::as_str),
            Some("/v1/applications/shop/logs?limit=5&after=12&request=a+b%26c%3Dd")
        );
        let none: LogsQuery<u16, &str, &str> = LogsQuery {
            limit: None,
            after: None,
            request: None,
        };
        assert_eq!(
            path.with_query(&none).ok().as_ref().map(ApiTarget::as_str),
            Some("/v1/applications/shop/logs")
        );
        let page: PageQuery<u16, String> = PageQuery {
            limit: None,
            after: Some("zed".to_owned()),
        };
        assert_eq!(
            ApiPath::AdminResources
                .with_query(&page)
                .ok()
                .as_ref()
                .map(ApiTarget::as_str),
            Some("/v1/admin/resources?after=zed")
        );
        let limit = LimitQuery { limit: Some(3u16) };
        assert_eq!(
            ApiPath::Versions("shop")
                .with_query(&limit)
                .ok()
                .as_ref()
                .map(ApiTarget::as_str),
            Some("/v1/applications/shop/versions?limit=3")
        );
        let group = HolderQuery {
            group: Some("a b/c"),
            user: None,
            email: None,
            everyone: None,
            source: None,
        };
        assert_eq!(
            ApiPath::AdminGrants
                .with_query(&group)
                .ok()
                .as_ref()
                .map(ApiTarget::as_str),
            Some("/v1/admin/grants?group=a+b%2Fc")
        );
        let joined = Joined {
            first: HolderQuery {
                group: Some("g"),
                user: None,
                email: None,
                everyone: None,
                source: None,
            },
            second: LimitQuery { limit: Some(2u8) },
        };
        assert_eq!(
            ApiPath::OperationLog
                .with_query(&joined)
                .ok()
                .as_ref()
                .map(ApiTarget::as_str),
            Some("/v1/operation-log?group=g&limit=2")
        );
    }

    #[test]
    fn what_is_written_is_read_back_by_the_one_reader_as_the_same_type() {
        let page: PageQuery<u16, String> = PageQuery {
            limit: Some(9),
            after: Some("a b&c".to_owned()),
        };
        let Ok(text) = crate::query::write(&page) else {
            panic!("not written");
        };
        let read: Result<PageQuery<String, String>, crate::query::Unread<serde::de::value::Error>> =
            crate::query::read(&text);
        let Ok(read) = read else {
            panic!("not read: {text}");
        };
        assert_eq!(read.limit.as_deref(), Some("9"));
        assert_eq!(read.after.as_deref(), Some("a b&c"));
    }
}
