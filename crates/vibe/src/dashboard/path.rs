//! The Dashboard's paths, written once (ADR 0030): the pattern each route is
//! registered at ([`DashboardPattern`]), and the path of a link, a form's
//! action or a redirect to it, built of the same table with its parts written
//! as segments ([`DashboardPath`]). A page does not write a path of its own.

use std::fmt;

words! {
    /// A path of the Dashboard as its router registers it, one variant a
    /// route.
    DashboardPattern {
        Application => "/applications/{name}",
        Sharing => "/applications/{name}/sharing",
        Admin => "/admin",
        AdminApplications => "/admin/applications",
        OperationLog => "/admin/operation-log",
        AdminResources => "/admin/resources",
        AdminResource => "/admin/resources/{name}",
        Outbound => "/admin/outbound",
        Installation => "/admin/installation",
        Disable => "/admin/applications/{name}/disable",
        Enable => "/admin/applications/{name}/enable",
        Grants => "/admin/resources/{name}/grants",
        Revoke => "/admin/resources/{name}/revoke",
        EveryoneWrite => "/admin/resources/{name}/everyone-write",
        AdminAdministrators => "/admin/administrators",
        RemoveAdministrator => "/admin/administrators/remove",
        /// The Groups of the platform.
        AdminGroups => "/admin/groups",
        AdminGroup => "/admin/groups/{name}",
        GroupMembers => "/admin/groups/{name}/members",
        RemoveMember => "/admin/groups/{name}/members/remove",
        RemoveGroup => "/admin/groups/{name}/remove",
    }
}

/// The path of the page that asks before everyone is given `write` on the
/// Resource `name`: what the API names in `confirmation-needed`, handed to it
/// at start (the API comes before the Dashboard in the module map).
pub fn everyone_write(name: &str) -> String {
    DashboardPath::EveryoneWrite(name).to_string()
}

impl DashboardPattern {
    /// The list of Applications. Not a word of the set: `"/"` is the word
    /// of other sets' text too (the gateway's delimiter), and a literal that
    /// is a word of a set is a copy `structure_values` refuses.
    pub(crate) const ROOT: &'static str = "/";
}

/// A path of the Dashboard with the name that fills its capture, written as
/// one segment: `to_string()` is what a link holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DashboardPath<'a> {
    Application(&'a str),
    Sharing(&'a str),
    AdminResource(&'a str),
    Disable(&'a str),
    Enable(&'a str),
    /// The form that gives a Group access to a Resource.
    Access(&'a str),
    Revoke(&'a str),
    /// The page that asks before everyone is given `write`.
    EveryoneWrite(&'a str),
    /// A Group of the platform's page.
    Group(&'a str),
    /// The form that changes its members.
    GroupMembers(&'a str),
    /// The page that asks before a member is taken out.
    RemoveMember(&'a str),
    /// The page that asks before the Group is removed.
    RemoveGroup(&'a str),
}

impl DashboardPath<'_> {
    /// The pattern this is a path of.
    pub(crate) fn pattern(&self) -> DashboardPattern {
        match self {
            Self::Application(_) => DashboardPattern::Application,
            Self::Sharing(_) => DashboardPattern::Sharing,
            Self::AdminResource(_) => DashboardPattern::AdminResource,
            Self::Disable(_) => DashboardPattern::Disable,
            Self::Enable(_) => DashboardPattern::Enable,
            Self::Access(_) => DashboardPattern::Grants,
            Self::Revoke(_) => DashboardPattern::Revoke,
            Self::EveryoneWrite(_) => DashboardPattern::EveryoneWrite,
            Self::Group(_) => DashboardPattern::AdminGroup,
            Self::GroupMembers(_) => DashboardPattern::GroupMembers,
            Self::RemoveMember(_) => DashboardPattern::RemoveMember,
            Self::RemoveGroup(_) => DashboardPattern::RemoveGroup,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Application(name)
            | Self::Sharing(name)
            | Self::AdminResource(name)
            | Self::Disable(name)
            | Self::Enable(name)
            | Self::Access(name)
            | Self::Revoke(name)
            | Self::EveryoneWrite(name)
            | Self::Group(name)
            | Self::GroupMembers(name)
            | Self::RemoveMember(name)
            | Self::RemoveGroup(name) => name,
        }
    }
}

impl fmt::Display for DashboardPath<'_> {
    /// The pattern with its one `{name}` written as a segment.
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (before, rest) = self
            .pattern()
            .word()
            .split_once("{name}")
            .unwrap_or((self.pattern().word(), ""));
        out.write_str(before)?;
        out.write_str(&crate::percent::encode_segment(self.name()))?;
        out.write_str(rest)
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

    use super::{DashboardPath, DashboardPattern};

    const HARD: &str = "a b/c?d#e%f\u{e9}";

    fn every(name: &str) -> Vec<DashboardPath<'_>> {
        vec![
            DashboardPath::Application(name),
            DashboardPath::Sharing(name),
            DashboardPath::AdminResource(name),
            DashboardPath::Disable(name),
            DashboardPath::Enable(name),
            DashboardPath::Access(name),
            DashboardPath::Revoke(name),
            DashboardPath::EveryoneWrite(name),
            DashboardPath::Group(name),
            DashboardPath::GroupMembers(name),
            DashboardPath::RemoveMember(name),
            DashboardPath::RemoveGroup(name),
        ]
    }

    #[tokio::test]
    async fn a_link_built_for_every_path_with_a_name_reaches_the_pattern_it_is_of() {
        let router = DashboardPattern::ALL
            .iter()
            .map(|pattern| pattern.word())
            .chain([DashboardPattern::ROOT])
            .fold(Router::new(), |router, pattern| {
                router.route(
                    pattern,
                    get(|matched: MatchedPath| async move { matched.as_str().to_owned() }),
                )
            });
        for name in ["notes", HARD] {
            for path in every(name) {
                let sent = path.to_string();
                assert!(!sent.contains(['?', '#', ' ']), "{sent}");
                let request = Request::builder().uri(&sent).body(Body::empty());
                let Ok(request) = request else {
                    panic!("{sent} is not a uri");
                };
                let Ok(response) = router.clone().oneshot(request).await;
                assert_eq!(response.status(), StatusCode::OK, "{sent}");
                let bytes = axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .unwrap_or_default();
                assert_eq!(
                    String::from_utf8_lossy(&bytes),
                    path.pattern().word(),
                    "{sent}"
                );
            }
        }
    }

    #[test]
    fn a_name_is_written_as_one_segment() {
        assert_eq!(
            DashboardPath::Application("a b/\"<c").to_string(),
            "/applications/a%20b%2F%22%3Cc"
        );
        assert_eq!(
            DashboardPath::Disable("a b").to_string(),
            "/admin/applications/a%20b/disable"
        );
    }
}
