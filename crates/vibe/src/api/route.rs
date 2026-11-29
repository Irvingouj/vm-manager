use hyper::Method;

/// The paths the API has.
pub(super) enum Route<'a> {
    /// `/v1/applications`
    Applications,
    /// `/v1/applications/<name>`
    Application(&'a str),
    /// `/v1/applications/<name>/versions`
    Versions(&'a str),
    /// `/v1/applications/<name>/versions/<number>`; `None` when the number
    /// cannot name a Version.
    Version(&'a str, Option<u64>),
    /// `/v1/applications/<name>/go-back`
    GoBack(&'a str),
    /// `/v1/applications/<name>/logs`
    Logs(&'a str),
    /// `/v1/applications/<name>/contributors`
    Contributors(&'a str),
    /// `/v1/applications/<name>/sharing`
    Sharing(&'a str),
    /// `/v1/applications/<name>/disable` (`true`) and `/enable`
    Disable(&'a str, bool),
    /// `/v1/admin/applications`
    AdminApplications,
    /// `/v1/resources`
    Resources,
    /// `/v1/resources/<name>`
    Resource(&'a str),
    /// `/v1/resources/<name>/grants`
    Grants(&'a str),
    /// `/v1/resources/<name>/grants/<group>`, the Group as it was written
    /// in the path (percent-encoded), not decoded yet.
    GrantRevoke(&'a str, &'a str),
    /// `/v1/resources/<name>/structure`
    Structure(&'a str),
    /// `/v1/resources/<name>/connection`
    Connection(&'a str),
    /// `/v1/resources/<name>/location`
    Location(&'a str),
    /// `/v1/admin/resources`
    AdminResources,
    /// `/v1/admin/resources/<name>`
    AdminResource(&'a str),
    /// `/v1/admin/grants`
    AdminGrants,
    /// `/v1/outbound-hosts`
    OutboundHosts,
    /// `/v1/outbound-hosts/<entry>`, the entry as it was written in the
    /// path (percent-encoded), not decoded yet.
    OutboundEntry(&'a str),
    /// `/v1/operation-log`
    OperationLog,
    /// `/v1/me`
    Me,
    /// `/v1/tool-credentials`
    ToolCredentials,
    /// `/v1/tool-credentials/current`
    CurrentToolCredential,
    /// `/v1/oidc`
    Oidc,
    /// `/v1/installation`
    Installation,
    /// `/v1/tool-sign-ins`
    ToolSignIns,
}

impl Route<'_> {
    /// Only Platform administrators may use it, whatever the method.
    pub(super) fn for_administrators(&self, method: &Method) -> bool {
        match self {
            Self::Resources => method != Method::GET,
            // One path, two kinds of request: `GET` is for every signed-in
            // User, and `PATCH` and `DELETE` are the administrators'.
            Self::Resource(_) => matches!(*method, Method::PATCH | Method::DELETE),
            Self::Grants(_)
            | Self::GrantRevoke(..)
            | Self::Connection(_)
            | Self::Location(_)
            | Self::AdminResources
            | Self::AdminResource(_)
            | Self::AdminGrants
            | Self::OperationLog
            | Self::Oidc
            | Self::Disable(..)
            | Self::AdminApplications
            | Self::OutboundEntry(_) => true,
            _ => false,
        }
    }
}

impl<'a> Route<'a> {
    /// The route of a path, or `None` for a path the API does not have.
    /// The path is matched as sent: nothing is decoded or normalised, so
    /// `..`, `%2F` or an empty segment never reach another route.
    pub(super) fn of(path: &'a str) -> Option<Self> {
        let rest = path.strip_prefix("/v1/")?;
        let segments: Vec<&str> = rest.split('/').collect();
        match segments.as_slice() {
            ["applications"] => Some(Self::Applications),
            ["applications", name] => Some(Self::Application(name)),
            ["applications", name, "versions"] => Some(Self::Versions(name)),
            ["applications", name, "versions", number] => {
                Some(Self::Version(name, version_number(number)))
            }
            ["applications", name, "go-back"] => Some(Self::GoBack(name)),
            ["applications", name, "logs"] => Some(Self::Logs(name)),
            ["applications", name, "contributors"] => Some(Self::Contributors(name)),
            ["applications", name, "sharing"] => Some(Self::Sharing(name)),
            ["applications", name, "disable"] => Some(Self::Disable(name, true)),
            ["applications", name, "enable"] => Some(Self::Disable(name, false)),
            ["admin", "applications"] => Some(Self::AdminApplications),
            ["resources"] => Some(Self::Resources),
            ["resources", name] => Some(Self::Resource(name)),
            ["resources", name, "grants"] => Some(Self::Grants(name)),
            ["resources", name, "grants", group] => Some(Self::GrantRevoke(name, group)),
            ["resources", name, "structure"] => Some(Self::Structure(name)),
            ["resources", name, "connection"] => Some(Self::Connection(name)),
            ["resources", name, "location"] => Some(Self::Location(name)),
            ["admin", "resources"] => Some(Self::AdminResources),
            ["admin", "resources", name] => Some(Self::AdminResource(name)),
            ["admin", "grants"] => Some(Self::AdminGrants),
            ["outbound-hosts"] => Some(Self::OutboundHosts),
            ["outbound-hosts", entry] => Some(Self::OutboundEntry(entry)),
            ["operation-log"] => Some(Self::OperationLog),
            ["me"] => Some(Self::Me),
            ["tool-credentials"] => Some(Self::ToolCredentials),
            ["tool-credentials", "current"] => Some(Self::CurrentToolCredential),
            ["oidc"] => Some(Self::Oidc),
            ["installation"] => Some(Self::Installation),
            ["tool-sign-ins"] => Some(Self::ToolSignIns),
            _ => None,
        }
    }
}

/// A Version number as written in a path: digits, no sign, no leading
/// zero, above 0.
pub(super) fn version_number(text: &str) -> Option<u64> {
    let canonical =
        !text.is_empty() && !text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit());
    canonical.then(|| text.parse().ok()).flatten()
}
