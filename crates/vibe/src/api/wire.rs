//! The API's shapes that the program writes in one module and reads in
//! another (ADR 0029).
//!
//! What a refusal carries beside its `reason` and `message` is [`Extras`]:
//! written by the API's handlers (`Answer::refusal`), read by the tool
//! ([`Refusal`]), the same member types for both. The envelope around it is
//! `crate::answer::ErrorBody`, which is in `answer` and not here because the
//! module order puts `answer` before `api`.
//!
//! The extras are written as the members of the reason's own struct and are
//! read by the reason: the reader takes the envelope's `reason` and `message`
//! and then reads what is left as that reason's struct, each member of which
//! may be missing (what the tool did before: each member on its own, empty
//! when absent). `reason` stays a word in the envelope: a closed enum of
//! every reason the API says would change the ~120 `Answer::error` call
//! sites and is left to the batch that introduces the API's error type.
//!
//! Beside them, the views of Applications and Versions the API answers
//! (`*View`) and the bodies the tool sends it (`*Body`): each written by
//! the API's handlers and read by the tool as the same type. A view's texts
//! are `Cow`: borrowed from the record when the API writes, owned when the
//! tool reads. What the strict reader of a body (`forms.rs`) takes is tested
//! against what the body writes.

use crate::static_site::MAX_FILES;
use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::answer::{ErrorBody, NoExtras, RefusalReason};
use crate::calendar::{Day, Timestamp};
use crate::open::Open;
pub(crate) use crate::own_db::Recorded;
use crate::registry::{ApplicationName, DeclaredAccess, VersionRecord};
use crate::resource_changes::RemovedDeclaredBy;
use crate::resource_name::Group;
use crate::resources::{Logins, ResourceKind, ResourceName, Warning};
use crate::user::UserId;
use crate::who::HolderView;
use authz::AccessLevel;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

pub(crate) use super::extract::NoMembers;

#[derive(Serialize, Deserialize)]
pub(crate) struct Deleted {
    pub application: ApplicationName,
    pub expires_at: Timestamp,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Restored {
    pub application: ApplicationName,
}

/// Opt in to the signed-in person's details for this reply only.
pub(crate) const SHOW_IDENTITY: &str = "vibe-show-identity";
pub(crate) const SHOW_IDENTITY_VALUE: &str = "1";

/// Sent once by the administrator's tool. Only `Binding` comes back.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetSecret {
    pub host: String,
    #[serde(deserialize_with = "secret_kind")]
    pub kind: crate::credentials::application::SecretKind,
    #[serde(serialize_with = "crate::hidden::store")]
    pub value: crate::hidden::HiddenText,
}

// Only the word is accepted. Serde's enum reader would also take an
// object with a unit variant as its key.
fn secret_kind<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<crate::credentials::application::SecretKind, D::Error> {
    crate::credentials::application::SecretKind::of(&String::deserialize(d)?)
        .ok_or_else(|| serde::de::Error::custom("unknown Secret kind"))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SecretsView {
    pub secrets: Vec<crate::credentials::application::Binding>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RemovedSecret {
    pub name: crate::resource_name::SecretName,
    pub changed: bool,
}

/// The members a refusal has beside `reason` and `message`, by what it is
/// about. The enum is untagged: on the wire it is only the members of the
/// struct it holds.
#[derive(Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum Extras<'a> {
    /// `migration-failed`.
    MigrationFailed(MigrationFailed),
    /// `migration-refused`.
    MigrationRefused(MigrationRefused),
    /// `login-failed`.
    LoginFailed(LoginFailed),
    /// `no-grant`.
    NoGrant(NoGrant),
    /// `ambiguous-email`.
    Email(EmailEntry),
    /// `confirmation-needed`.
    Confirmation(ConfirmationAsked),
    /// `last-contributor` and `too-many`.
    Entries(Listed<'a>),
    /// `unknown-group`: the entry that named it.
    UnknownGroup(EntryNamed<'a>),
    /// `last-contributor` of a Group's removal: the Applications.
    Applications(Applications<'a>),
    /// A bundle that does not load: the members of its reason.
    Load(crate::load::LoadMembers),
    /// `static-refused`.
    StaticRefused(StaticRefusedMembers),
    /// `static-file-missing`.
    StaticFileMissing(StaticFileMissingMembers),
    /// No members beside `reason` and `message`.
    Nothing(NoExtras),
}

impl Extras<'static> {
    /// What `rest`, the members of a refusal beside its `reason` and its
    /// `message`, hold for `reason`: that reason's struct (a member missing
    /// is empty), and nothing for a reason that has none or that this
    /// program does not know.
    pub(crate) fn of(reason: &str, rest: &Open) -> Self {
        let read = match RefusalReason::of(reason) {
            Some(RefusalReason::MigrationFailed) => rest.to().map(Self::MigrationFailed),
            Some(RefusalReason::MigrationRefused) => rest.to().map(Self::MigrationRefused),
            Some(RefusalReason::StaticRefused) => rest.to().map(Self::StaticRefused),
            Some(RefusalReason::StaticFileMissing) => rest.to().map(Self::StaticFileMissing),
            Some(RefusalReason::LoginFailed) => rest.to().map(Self::LoginFailed),
            Some(RefusalReason::NoGrant) => rest.to().map(Self::NoGrant),
            Some(RefusalReason::AmbiguousEmail) => rest.to().map(Self::Email),
            Some(RefusalReason::ConfirmationNeeded) => rest.to().map(Self::Confirmation),
            Some(RefusalReason::LastContributor | RefusalReason::TooMany) => {
                rest.to().map(Self::Entries)
            }
            Some(other) => {
                return match crate::load::load_reason(other) {
                    Some(load) => crate::load::LoadMembers::read(load, rest)
                        .map_or(Self::Nothing(NoExtras {}), Self::Load),
                    None => Self::Nothing(NoExtras {}),
                };
            }
            None => return Self::Nothing(NoExtras {}),
        };
        read.unwrap_or(Self::Nothing(NoExtras {}))
    }
}

/// An API refusal as the tool reads it: the envelope, and the extras of its
/// reason.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(from = "RefusalBody")]
pub(crate) struct Refusal {
    /// The word as the server wrote it, kept whole: a word a newer server
    /// writes is no [`RefusalReason`] ([`Refusal::is`] is false for every one)
    /// and the tool still ends with it.
    pub reason: String,
    /// Empty when the body had none.
    pub message: String,
    pub extras: Extras<'static>,
}

impl Refusal {
    /// Whether the server refused for `reason`.
    pub(crate) fn is(&self, reason: RefusalReason) -> bool {
        RefusalReason::of(&self.reason) == Some(reason)
    }
}

/// What a refusal is read as before it is a [`Refusal`].
type RefusalBody = ErrorBody<Open>;

impl From<RefusalBody> for Refusal {
    fn from(body: RefusalBody) -> Self {
        let ErrorBody { error } = body;
        let extras = Extras::of(&error.reason, &error.extras);
        Self {
            reason: error.reason,
            message: error.message,
            extras,
        }
    }
}

/// `unknown-group`: the entry that names a Group of the platform that is
/// not there.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct EntryNamed<'a> {
    pub entry: crate::who::NamedView<'a>,
}

/// `last-contributor` of the removal of a Group: the Applications it would
/// leave with no Contributor, by name.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Applications<'a> {
    pub applications: Vec<&'a str>,
}

/// `migration-failed`: the migration, the SQLSTATE and the database's own
/// words.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MigrationFailed {
    pub migration: String,
    pub code: String,
    pub database_message: String,
}

/// `migration-refused`: the migration and the rule of the platform's it
/// breaks.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MigrationRefused {
    pub migration: String,
    pub rule: String,
}

/// `static-refused`: the rule the list of files breaks and, for a rule about
/// one file, its path.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StaticRefusedMembers {
    pub rule: crate::static_site::StaticRule,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// `static-file-missing`: the first file of the list not held, by digest and
/// path.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StaticFileMissingMembers {
    pub sha256: String,
    pub path: String,
}

/// `login-failed`: each login that failed, and why.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LoginFailed {
    pub failed: Vec<LoginFailure>,
}

/// A login of a Resource that could not be used: `read`, `write` or
/// `structure`, and `unreachable`, `refused`, `no-such-database` or
/// `timed-out`.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LoginFailure {
    pub login: String,
    pub why: String,
}

/// `no-grant`: the Resource and whom to ask for a Grant on it. The server
/// always writes the Resource (the name of the request's path); a reader
/// finds `None` where the member is absent.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct NoGrant {
    pub resource: Option<ResourceName>,
    pub contact: String,
}

/// `confirmation-needed`: the Resource, the text a person types to confirm
/// (its name), and the whole address of the Dashboard's page that asks.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ConfirmationAsked {
    /// Always written; `None` only where a reader found none.
    pub resource: Option<ResourceName>,
    pub confirm: String,
    pub page: String,
}

/// `ambiguous-email`: the entry the change named.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EmailEntry {
    pub entry: EmailOnly,
}

/// The email a change of a list named and the platform could not resolve.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EmailOnly {
    pub email: String,
}

/// `last-contributor` and `too-many`: the entries the change was about.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Listed<'a> {
    pub entries: Vec<EntryView<'a>>,
}

/// An entry of a list as the API answers it, and what it names: the one
/// writer of an entry is `who`'s.
pub(crate) use crate::who::EntryView;

/// A disable in force, as the API answers it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct DisabledView<'a> {
    pub since: Timestamp,
    pub by: Cow<'a, str>,
}

impl<'a> DisabledView<'a> {
    pub(super) fn of(disabled: &'a crate::registry::Disabled) -> Self {
        Self {
            since: disabled.since,
            by: Cow::Borrowed(&disabled.by),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct IdentifiedApplication<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_id: Option<i64>,
    #[serde(flatten)]
    pub application: ApplicationView<'a>,
}

/// An Application as the API answers it (`GET /v1/applications/<name>`,
/// and the base of what a change of a list and a disable answer).
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ApplicationView<'a> {
    pub name: Cow<'a, str>,
    pub description: Option<Cow<'a, str>>,
    pub address: Cow<'a, str>,
    pub contributors: Vec<EntryView<'a>>,
    /// `None` (null) to someone who is neither a Contributor nor a
    /// Platform administrator.
    pub shared_with: Option<Vec<EntryView<'a>>>,
    /// Whether the asker is a Contributor.
    pub contributor: bool,
    pub serving_version: Option<u64>,
    pub latest_version: Option<u64>,
    pub created_by: Cow<'a, str>,
    pub created_at: Timestamp,
    /// Null when it is not disabled.
    pub disabled: Option<DisabledView<'a>>,
}

#[cfg(test)]
impl ApplicationView<'static> {
    /// An Application for the tests of the tool's readers, written by the
    /// API's type: serving `serving`, disabled or not.
    pub(crate) fn sample(serving: Option<u64>, disabled: bool) -> Self {
        Self {
            name: Cow::Borrowed("shop"),
            description: None,
            address: Cow::Borrowed("shop.example.test"),
            contributors: Vec::new(),
            shared_with: None,
            contributor: true,
            serving_version: serving,
            latest_version: Some(3),
            created_by: Cow::Borrowed("u0"),
            created_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
            disabled: disabled.then_some(DisabledView {
                since: Timestamp::test("2026-01-01T00:00:00.000000Z"),
                by: Cow::Borrowed("admin"),
            }),
        }
    }
}

/// The answer of a change of a list: the Application as it is after, and
/// the entries this request added and removed, as kept.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChangedView<'a> {
    #[serde(flatten)]
    pub application: ApplicationView<'a>,
    /// The same id a Contributor reads with the Application after the change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_id: Option<i64>,
    pub added: Vec<EntryView<'a>>,
    pub removed: Vec<EntryView<'a>>,
}

/// The answer of a disable or an enable: the Application as it is after,
/// and whether this request changed it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SwitchedView<'a> {
    #[serde(flatten)]
    pub application: ApplicationView<'a>,
    pub changed: bool,
}

/// A Version as the API answers it. `declared_access`, `migrations` and
/// `structures` are what the platform database stores for the Version
/// (jsonb), passed through; a reader names the shape it needs of them.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct VersionView<'a> {
    pub application: Cow<'a, ApplicationName>,
    pub number: u64,
    pub declared_access: Open,
    pub git_commit: Cow<'a, str>,
    pub bundle_sha256: Cow<'a, str>,
    pub migrations: Open,
    pub structures: Open,
    pub created_by: Cow<'a, str>,
    pub created_at: Timestamp,
    /// Only for a Version that has static files.
    #[serde(default, rename = "static", skip_serializing_if = "Option::is_none")]
    pub static_files: Option<StaticSummaryView>,
}

impl<'a> VersionView<'a> {
    pub(super) fn of(version: &'a VersionRecord) -> Self {
        // The registry holds the stored members as they were read; they are
        // copied once here, into the answer, for one Version answered.
        Self {
            application: Cow::Borrowed(&version.application),
            number: version.number,
            declared_access: version.declared_access.clone(),
            git_commit: Cow::Borrowed(&version.git_commit),
            bundle_sha256: Cow::Borrowed(&version.bundle_sha256),
            migrations: version.migrations.clone(),
            structures: version.structures.clone(),
            created_by: Cow::Borrowed(&version.created_by),
            created_at: version.created_at,
            static_files: version.static_files.map(|summary| StaticSummaryView {
                not_found: summary.not_found,
                files: summary.files,
                bytes: summary.bytes,
            }),
        }
    }
}

/// `GET /v1/applications/<name>/versions`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct VersionsView<'a> {
    pub versions: Vec<VersionView<'a>>,
}

/// A receipt identifies the hosted Git history for this Version. No
/// inference is made about the bundle produced on the Builder's machine.
#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub(crate) enum VersionSource<'a> {
    Unverified,
    Hosted {
        application_id: i64,
        receipt: Cow<'a, str>,
    },
    External {
        application_id: i64,
        receipt: Cow<'a, str>,
        repository: Cow<'a, str>,
        r#ref: String,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct VersionWithSource<'a> {
    #[serde(flatten)]
    pub version: VersionView<'a>,
    pub source: VersionSource<'a>,
}

impl<'a> VersionWithSource<'a> {
    pub(super) fn of(version: &'a VersionRecord) -> Self {
        let source = match (&version.hosted_receipt, &version.external_repository) {
            (Some(receipt), Some(repository)) => VersionSource::External {
                application_id: version.application_id,
                receipt: Cow::Borrowed(receipt),
                repository: Cow::Borrowed(repository),
                r#ref: crate::hosted_git::external::reference(&version.git_commit),
            },
            (Some(receipt), None) => VersionSource::Hosted {
                application_id: version.application_id,
                receipt: Cow::Borrowed(receipt),
            },
            (None, _) => VersionSource::Unverified,
        };
        Self {
            version: VersionView::of(version),
            source,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct VersionHistory<'a> {
    pub versions: Vec<VersionWithSource<'a>>,
}

/// A missing field defaults to None. An explicit null is invalid.
pub(super) fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Upload {
    pub application_id: i64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub confirmation: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub expected: Option<String>,
    pub git_commit: String,
    pub pack: String,
    pub request_id: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Checkout {
    pub git_commit: String,
    pub pack: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Published {
    pub application_id: i64,
    pub receipt: String,
    pub application: ApplicationName,
    pub git_commit: String,
}

/// Native Git appends the discovery or RPC suffix to this remote.
pub(crate) fn git_url(domain: &str, application: &ApplicationName, id: i64) -> String {
    use crate::origin::{API_NAME, Address, Host, Scheme};
    let path = crate::api_path::git_remote(application, id);
    Address {
        scheme: Scheme::Https,
        host: Host::Under {
            label: API_NAME,
            domain,
        },
        port: None,
        path: &path,
    }
    .text()
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Pushes {
    pub application_id: i64,
    pub git_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<crate::hosted_git::external::Publication>,
    pub application: ApplicationName,
    pub pushes: Vec<crate::registry::Push>,
}

/// An Application in `GET /v1/applications`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ListedApplicationView<'a> {
    pub name: Cow<'a, str>,
    pub description: Option<Cow<'a, str>>,
    pub address: Cow<'a, str>,
    pub contributor: bool,
    pub serving_version: Option<u64>,
    /// Whether a Platform administrator has disabled it.
    pub disabled: bool,
}

/// `GET /v1/applications`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ListedApplicationsView<'a> {
    pub applications: Vec<ListedApplicationView<'a>>,
}

/// What `POST /v1/applications/<name>/go-back` answers.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct GoneBackView<'a> {
    pub application: Cow<'a, ApplicationName>,
    pub serving_version: u64,
    pub was: u64,
    pub migrations_not_undone: Vec<Cow<'a, str>>,
}

/// One Application of Platform administrators' list of every Application.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdminApplicationView<'a> {
    pub name: Cow<'a, str>,
    pub description: Option<Cow<'a, str>>,
    pub address: Cow<'a, str>,
    pub created_by: Cow<'a, str>,
    pub created_at: Timestamp,
    pub serving_version: Option<u64>,
    pub latest_version: Option<u64>,
    /// At most a bounded number of Resources, by name; `declared_more` is
    /// how many more it declares.
    pub declared_access: Option<DeclaredAccess>,
    pub declared_more: usize,
    pub contributors: Vec<EntryView<'a>>,
    pub shared_with: SharedCountsView,
    pub disabled: Option<DisabledView<'a>>,
    pub usage: UsageView,
}

/// How many it is shared with.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SharedCountsView {
    pub everyone: bool,
    pub groups: i64,
    pub people: i64,
}

/// An Application's use in the last `days` days.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct UsageView {
    pub days: u8,
    pub from: Day,
    pub requests: i64,
    pub users: i64,
}

/// `GET /v1/admin/applications`: a page, and the name to ask after it for
/// the next.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdminApplicationsView<'a> {
    pub applications: Vec<AdminApplicationView<'a>>,
    pub next: Option<Cow<'a, str>>,
}

/// The answer of `GET /v1/outbound-hosts`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct OutboundHostsView<'a> {
    pub hosts: Vec<OutboundHostView<'a>>,
}

/// One entry of `GET /v1/outbound-hosts`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct OutboundHostView<'a> {
    pub host: Cow<'a, str>,
    pub added_by: Cow<'a, str>,
    pub added_at: Timestamp,
}

/// The answer of a `PUT /v1/outbound-hosts/<entry>`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct OutboundAddedView<'a> {
    pub host: Cow<'a, str>,
    pub added_by: Cow<'a, str>,
    pub added_at: Timestamp,
    pub changed: bool,
}

/// The answer of a `DELETE /v1/outbound-hosts/<entry>`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct OutboundRemovedView<'a> {
    pub host: Cow<'a, str>,
    pub changed: bool,
}

/// A Resource as every signed-in User sees it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ResourceView<'a> {
    pub name: Cow<'a, str>,
    pub kind: ResourceKind,
    pub description: Cow<'a, str>,
    pub owner: Cow<'a, str>,
    pub contact: Cow<'a, str>,
    pub created_by: Cow<'a, str>,
    pub created_at: Timestamp,
}

/// A Resource as a signed-in User reads it: its public face and the
/// highest Access level they hold on it through their Groups (null for
/// none).
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ResourceRead<'a> {
    #[serde(flatten)]
    pub face: ResourceView<'a>,
    // Require the member even though its value is nullable. Only explicit
    // null tells the tool that the User has no Grant.
    #[serde(deserialize_with = "Option::deserialize")]
    pub your_access: Option<AccessLevel>,
}

/// Installation facts carried separately so older clients see the same list.
pub(crate) const RELEASE: &str = "vibe-version";
pub(crate) const SOURCE: &str = "vibe-source";
pub(crate) const SOURCE_PROTOCOL: &str = "2";
pub(crate) const SOURCE_INSTALLATION: &str = "vibe-source-installation";
pub(crate) const EXTERNAL_REF_UPDATE: &str = "vibe-external-ref-update";
pub(crate) const FILE_LIMIT: &str = "vibe-file-bytes";
pub(crate) const REQUEST_LIMIT: &str = "vibe-request-body-bytes";
pub(crate) const PRIVATE_STORAGE: &str = "vibe-private-storage";

words! {
    Availability {
        Available => "available",
        Unavailable => "unavailable",
        Unknown => "unknown",
        Refused => "refused",
    }
}

/// `GET /v1/resources`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ResourcesView<'a> {
    pub resources: Vec<ResourceRead<'a>>,
}

/// The answer of a registration: the Resource, and the warnings of its
/// check (always there).
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RegisteredView<'a> {
    #[serde(flatten)]
    pub resource: ResourceView<'a>,
    pub warnings: Cow<'a, [Warning]>,
}

/// Where a Storage Resource's files are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Backend {
    Directory,
}

/// A Storage Resource's place.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdminLocation {
    pub backend: Backend,
    pub directory: String,
}

/// One Grant as a Platform administrator's answer lists it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdminGrant {
    #[serde(flatten)]
    pub holder: HolderView<'static>,
    pub access: AccessLevel,
    pub granted_by: Option<String>,
    pub granted_at: Option<Timestamp>,
}

/// A Resource as a Platform administrator sees it: `GET
/// /v1/admin/resources/<name>`, an entry of the list of them, and the base
/// of what a replacement answers.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdminResourceView {
    pub name: String,
    pub kind: ResourceKind,
    pub description: String,
    pub owner: String,
    pub contact: String,
    pub created_by: String,
    pub created_at: Timestamp,
    pub usable: bool,
    /// Why it is not usable: a word of the platform's, null when it is.
    pub problem: Option<String>,
    /// A database's: which logins it has; null for Storage and for one not
    /// served.
    pub logins: Option<Logins>,
    pub location: Option<AdminLocation>,
    pub grants: Vec<AdminGrant>,
    pub grants_more: usize,
}

/// `GET /v1/admin/resources`: a page, and the name to ask after it for the
/// next.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdminResourcesView {
    pub resources: Vec<AdminResourceView>,
    pub next: Option<String>,
}

/// The answer of a replacement of logins: the administrators' view and the
/// warnings of the check.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdminChangedView {
    #[serde(flatten)]
    pub resource: AdminResourceView,
    pub warnings: Vec<Warning>,
}

/// The answer of removing a Resource.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RemoveView<'a> {
    pub name: Cow<'a, str>,
    pub kind: ResourceKind,
    pub grants_removed: u64,
    pub declared_by: Vec<RemovedDeclaredBy>,
    pub declared_by_more: u64,
    /// A Storage Resource's: whether its directory's marker was cleaned;
    /// null for a database.
    pub directory_cleaned: Option<bool>,
}

/// The answer of a change of a Storage Resource's location.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LocationChangedView<'a> {
    pub resource: Cow<'a, ResourceName>,
    pub location: AdminLocation,
    pub changed: bool,
    pub files_moved: bool,
    pub message: Cow<'a, str>,
}

/// One Grant in `GET /v1/resources/<name>/grants`: who holds it (a person
/// with their `name` and `email`), its level, who set it last and when.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct GrantView<'a> {
    #[serde(flatten)]
    pub holder: HolderView<'a>,
    pub access: AccessLevel,
    pub granted_by: Option<Cow<'a, str>>,
    pub granted_at: Option<Timestamp>,
}

/// `GET /v1/resources/<name>/grants`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct GrantsView<'a> {
    pub grants: Vec<GrantView<'a>>,
    pub grants_more: usize,
}

/// The answer of giving a holder a Grant.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct GrantSet<'a> {
    pub resource: Cow<'a, ResourceName>,
    #[serde(flatten)]
    pub holder: HolderView<'a>,
    pub access: AccessLevel,
    pub changed: bool,
    /// What the holder held before; null for nothing.
    pub was: Option<AccessLevel>,
}

/// The answer of revoking a holder's Grant.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct GrantRevoked<'a> {
    pub resource: Cow<'a, ResourceName>,
    #[serde(flatten)]
    pub holder: HolderView<'a>,
    pub changed: bool,
    pub was: Option<AccessLevel>,
}

/// One Grant in `GET /v1/admin/grants`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct GroupGrantView {
    pub resource: String,
    pub kind: ResourceKind,
    pub access: AccessLevel,
    pub granted_by: Option<String>,
    pub granted_at: Option<Timestamp>,
}

/// `GET /v1/admin/grants?<who>`: the holder, and its Grants.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct HolderGrantsView<'a> {
    #[serde(flatten)]
    pub holder: HolderView<'a>,
    pub grants: Vec<GroupGrantView>,
}

/// A column a pull types `unknown`, as the structure names it.
pub(crate) use crate::structure::Unsupported;

/// `GET /v1/resources/<name>/structure` of a database Resource.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StructureView<'a> {
    pub resource: Cow<'a, ResourceName>,
    pub kind: ResourceKind,
    pub fingerprint: Cow<'a, str>,
    pub your_access: Option<AccessLevel>,
    pub schema_ts: Cow<'a, str>,
    pub unsupported: Cow<'a, [Unsupported]>,
    pub standin_sql: Cow<'a, [String]>,
    pub contact: Cow<'a, str>,
    pub hidden: u64,
}

/// `GET /v1/resources/<name>/structure` of a Storage Resource: it has no
/// structure, so the answer is the Resource and the User's Grant.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StorageStructureView<'a> {
    pub resource: Cow<'a, ResourceName>,
    pub kind: ResourceKind,
    pub your_access: Option<AccessLevel>,
    pub contact: Cow<'a, str>,
}

/// What `GET /v1/resources/<name>/structure` answers: a database's
/// structure, or a Storage Resource's name and kind alone. Read by its
/// `kind` member, so that each answer is read as exactly its own shape.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, try_from = "Open")]
pub(crate) enum StructureAnswer<'a> {
    Database(StructureView<'a>),
    Storage(StorageStructureView<'a>),
}

impl TryFrom<Open> for StructureAnswer<'_> {
    type Error = serde_json::Error;

    /// Read by its `kind` member, so that each answer is read as exactly its
    /// own shape (written untagged, read by the tag).
    fn try_from(open: Open) -> Result<Self, serde_json::Error> {
        /// The one member that says which shape the answer has.
        #[derive(Deserialize)]
        struct Kind {
            kind: ResourceKind,
        }
        let Kind { kind } = open.to()?;
        match kind {
            ResourceKind::Postgres => open.to().map(Self::Database),
            ResourceKind::Storage => open.to().map(Self::Storage),
        }
    }
}

/// One login of a body the tool sends: its role and its password. The
/// password never prints (a `Hidden`) and is in the bytes of the one request
/// that carries it.
#[derive(Debug, Serialize)]
pub(crate) struct LoginBody {
    pub role: String,
    #[serde(serialize_with = "crate::hidden::store")]
    pub password: crate::hidden::HiddenText,
}

/// A database Resource's connection in the body of a registration.
#[derive(Debug, Serialize)]
pub(crate) struct ConnectionBody {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub read: LoginBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write: Option<LoginBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure: Option<LoginBody>,
}

/// A Storage Resource's place in a body the tool sends.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct LocationBody {
    pub backend: Backend,
    pub directory: String,
}

/// The body of `POST /v1/resources`: a database's has a `connection`, a
/// Storage Resource's a `location`.
#[derive(Debug, Serialize)]
pub(crate) struct RegisterBody {
    pub name: String,
    pub kind: ResourceKind,
    pub description: String,
    pub owner: String,
    pub contact: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<ConnectionBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<LocationBody>,
}

/// The body of `PATCH /v1/resources/<name>`: the members to change.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct PatchBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>,
}

/// The body of `PUT /v1/resources/<name>/connection`: the members to
/// replace. A `write` or `structure` that is `Some(None)` is written null:
/// the login is dropped.
#[derive(Debug, Serialize)]
pub(crate) struct LoginsBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read: Option<LoginBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write: Option<Option<LoginBody>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure: Option<Option<LoginBody>>,
}

/// The body of `POST /v1/resources/<name>/grants`.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct GrantBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<&'a Group>,
    /// Beside `group`: `platform` for a Group of the platform.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::who::Source>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<&'a UserId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub everyone: Option<bool>,
    pub access: AccessLevel,
    /// The Resource's name typed again, for `write` to everyone only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<&'a str>,
}

/// The body of `POST /v1/applications`.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct CreateApplicationBody<'a> {
    pub name: &'a str,
    /// Null when there is none.
    pub description: Option<&'a str>,
}

/// The body of `POST /v1/applications/<name>/versions`, borrowing what it
/// holds.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct VersionBody<'a> {
    pub bundle: &'a str,
    /// The Manifest's Declared access, as the project's tooling made it.
    pub declared_access: Open,
    pub git_commit: &'a str,
    pub migrations: Vec<MigrationBody<'a>>,
    pub structures: &'a BTreeMap<String, crate::structure::Fingerprint>,
    /// The static files, only when the Manifest has `static`.
    #[serde(rename = "static", skip_serializing_if = "Option::is_none")]
    pub static_files: Option<StaticBody<'a>>,
}

/// The `static` member of a Version's body as the tool writes it.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct StaticBody<'a> {
    pub not_found: crate::static_site::NotFound,
    pub files: Vec<StaticFileBody<'a>>,
}

/// A file of the `static` member of a Version's body.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct StaticFileBody<'a> {
    pub path: &'a str,
    pub sha256: &'a str,
    pub size: u64,
}

/// A migration of a Version's body.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct MigrationBody<'a> {
    pub name: &'a str,
    pub sql: &'a str,
}

/// How a person names an entry of a list (a person by email or by user id,
/// a Group, everyone): the Dashboard's sharing form's `kind`, and the tool's
/// flags (`--email`, `--user`, `--group`, `--everyone`, each the clap
/// argument's id). The members of [`EntryBody`] are the same words. It is
/// the one set of a list's entries, `who::EntryKind`.
pub(crate) use crate::who::EntryKind as ShareKind;

/// An entry of a change of a list as the tool sends it: exactly one of a
/// person by id, by email, a Group, or everyone.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EntryBody {
    User(String),
    Email(String),
    Group(String),
    /// Always `true`: the sharing of an Application with everyone.
    Everyone(bool),
    /// A Group of the platform: `{ "group": <name>, "source": "platform" }`.
    #[serde(untagged)]
    PlatformGroup {
        group: String,
        source: crate::who::Source,
    },
}

impl EntryBody {
    /// The Group of the platform `name`.
    pub(crate) fn platform_group(name: &str) -> Self {
        Self::PlatformGroup {
            group: name.to_owned(),
            source: crate::who::Source::Platform,
        }
    }
}

/// The body of `POST /v1/applications/<name>/contributors` and `.../sharing`
/// as the tool sends it: the entries to add, or the entries to remove.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct ChangeBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add: Option<Vec<EntryBody>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove: Option<Vec<EntryBody>>,
}

/// The body of `POST /v1/applications/<name>/go-back`: the serving Version
/// the tool saw, and the one to serve instead.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct GoBackBody {
    from: u64,
    to: u64,
}

impl GoBackBody {
    pub(crate) fn of(back: crate::version_number::GoBack) -> Option<Self> {
        Some(Self {
            from: back.from().get(),
            to: back.to()?.get(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        EmailEntry, EmailOnly, Extras, LoginFailed, LoginFailure, MigrationFailed,
        MigrationRefused, NoGrant, Refusal,
    };
    use hyper::StatusCode;

    use crate::answer::{Answer, ErrorBody, ErrorWords, NoExtras, RefusalReason};

    /// `extras` written beside `reason` and `message`, as the API writes
    /// them, and the wire as it is.
    fn written(reason: &str, extras: Extras<'_>) -> serde_json::Value {
        serde_json::to_value(ErrorBody {
            error: ErrorWords {
                reason: reason.to_owned(),
                message: "a sentence".to_owned(),
                extras,
            },
        })
        .expect("an envelope is written")
    }

    fn read(wire: serde_json::Value) -> Result<Refusal, serde_json::Error> {
        serde_json::from_value(wire)
    }

    /// What is written, through the real envelope type, is read back as
    /// the same extras.
    fn round_trip(reason: &str, make: impl Fn() -> Extras<'static>) -> serde_json::Value {
        let wire = written(reason, make());
        let refusal = read(wire.clone()).expect("an envelope is read");
        assert_eq!(refusal.reason, reason);
        assert_eq!(refusal.message, "a sentence");
        assert_eq!(refusal.extras, make());
        wire
    }

    /// The body `Answer::refusal` writes for these extras, as text.
    fn answered(reason: &str, extras: Extras<'_>) -> String {
        let answer = Answer::refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            RefusalReason::of(reason).expect("a word of the set"),
            "a sentence",
            extras,
        );
        String::from_utf8(answer.body.to_vec()).expect("a body is text")
    }

    /// The members are written flat beside `reason` and `message`, in this
    /// order and in these words (the flatten path of the real answer).
    #[test]
    fn answer_refusal_writes_each_reasons_members_flat() {
        assert_eq!(
            answered(
                "migration-failed",
                Extras::MigrationFailed(MigrationFailed {
                    migration: "0001_a".into(),
                    code: "42P01".into(),
                    database_message: "no table".into(),
                })
            ),
            r#"{"error":{"reason":"migration-failed","message":"a sentence","migration":"0001_a","code":"42P01","database_message":"no table"}}"#
        );
        assert_eq!(
            answered(
                "migration-refused",
                Extras::MigrationRefused(MigrationRefused {
                    migration: "0002_b".into(),
                    rule: "no-drop".into(),
                })
            ),
            r#"{"error":{"reason":"migration-refused","message":"a sentence","migration":"0002_b","rule":"no-drop"}}"#
        );
        assert_eq!(
            answered(
                "login-failed",
                Extras::LoginFailed(LoginFailed {
                    failed: vec![LoginFailure {
                        login: "read".into(),
                        why: "refused".into(),
                    }],
                })
            ),
            r#"{"error":{"reason":"login-failed","message":"a sentence","failed":[{"login":"read","why":"refused"}]}}"#
        );
        assert_eq!(
            answered(
                "no-grant",
                Extras::NoGrant(NoGrant {
                    resource: Some("orders".into()),
                    contact: "the data team".into(),
                })
            ),
            r#"{"error":{"reason":"no-grant","message":"a sentence","resource":"orders","contact":"the data team"}}"#
        );
    }

    /// An envelope is read strictly: `reason` and `message` are texts when
    /// they are there, and `message` absent is empty. A `message` that is
    /// null or not a text is not an envelope; a member of a known reason
    /// with the wrong type is read as no extras at all.
    #[test]
    fn the_envelope_is_read_strictly() {
        assert!(read(json!({"error": {"reason": "x", "message": null}})).is_err());
        assert!(read(json!({"error": {"reason": "x", "message": 3}})).is_err());
        assert!(read(json!({"error": {"reason": 3, "message": "m"}})).is_err());
        assert_eq!(
            read(json!({"error": {"reason": "x"}}))
                .expect("an envelope")
                .message,
            ""
        );
        let wrong = read(
            json!({"error": {"reason": "migration-failed", "message": "m",
            "migration": 3, "code": "42P01"}}),
        )
        .expect("an envelope");
        assert_eq!(wrong.extras, Extras::Nothing(NoExtras {}));
    }

    #[test]
    fn a_plain_refusal_has_a_reason_and_a_message_only() {
        assert_eq!(
            written("not-found", Extras::Nothing(NoExtras {})),
            json!({"error": {"reason": "not-found", "message": "a sentence"}})
        );
        let refusal = read(json!({"error": {"reason": "x", "message": "m", "something": 1}}))
            .expect("an envelope");
        assert_eq!(refusal.extras, Extras::Nothing(NoExtras {}));
    }

    #[test]
    fn migration_failed_names_its_three_members() {
        let wire = round_trip("migration-failed", || {
            Extras::MigrationFailed(MigrationFailed {
                migration: "0001_a".into(),
                code: "42P01".into(),
                database_message: "no such table".into(),
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": "migration-failed", "message": "a sentence",
                "migration": "0001_a", "code": "42P01", "database_message": "no such table"}})
        );
    }

    #[test]
    fn a_partial_migration_failed_keeps_what_it_has() {
        let refusal = read(json!({"error": {"reason": "migration-failed", "migration": "0001_a"}}))
            .expect("an envelope");
        assert_eq!(refusal.message, "");
        assert_eq!(
            refusal.extras,
            Extras::MigrationFailed(MigrationFailed {
                migration: "0001_a".into(),
                ..MigrationFailed::default()
            })
        );
    }

    #[test]
    fn migration_refused_names_its_rule() {
        let wire = round_trip("migration-refused", || {
            Extras::MigrationRefused(MigrationRefused {
                migration: "0002_b".into(),
                rule: "no-drop".into(),
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": "migration-refused", "message": "a sentence",
                "migration": "0002_b", "rule": "no-drop"}})
        );
    }

    #[test]
    fn login_failed_lists_each_login() {
        let wire = round_trip("login-failed", || {
            Extras::LoginFailed(LoginFailed {
                failed: vec![LoginFailure {
                    login: "read".into(),
                    why: "refused".into(),
                }],
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": "login-failed", "message": "a sentence",
                "failed": [{"login": "read", "why": "refused"}]}})
        );
    }

    #[test]
    fn no_grant_names_the_resource_and_the_contact() {
        let wire = round_trip("no-grant", || {
            Extras::NoGrant(NoGrant {
                resource: Some("orders".into()),
                contact: "the data team".into(),
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": "no-grant", "message": "a sentence",
                "resource": "orders", "contact": "the data team"}})
        );
    }

    #[test]
    fn an_ambiguous_email_names_the_entry() {
        let reason = "ambiguous-email";
        let wire = round_trip(reason, || {
            Extras::Email(EmailEntry {
                entry: EmailOnly {
                    email: "a@b.test".into(),
                },
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": reason, "message": "a sentence",
                "entry": {"email": "a@b.test"}}})
        );
    }

    #[test]
    fn what_is_not_an_envelope_is_not_read() {
        for wire in [
            json!({"error": "text"}),
            json!({"error": {"message": "m"}}),
            json!({"message": "m"}),
            json!([1, 2]),
            json!(null),
        ] {
            assert!(read(wire).is_err());
        }
    }

    /// A reason is read with its own members only: the members of another
    /// reason are not its extras.
    #[test]
    fn a_reason_takes_its_own_members_only() {
        let refusal = read(json!({"error": {"reason": "no-grant", "message": "m", "rule": "x"}}))
            .expect("an envelope");
        assert_eq!(refusal.extras, Extras::NoGrant(NoGrant::default()));
    }
}

#[cfg(test)]
mod entry_tests {
    use crate::calendar::Timestamp;
    use std::borrow::Cow;

    use serde_json::json;

    use super::EntryView;
    use crate::answer::{ErrorBody, ErrorWords};
    use crate::api::wire::{Extras, Listed, Refusal};
    use crate::who::{NamedView, present};

    fn entry(
        name: Option<Option<&'static str>>,
        email: Option<Option<&'static str>>,
    ) -> EntryView<'static> {
        EntryView {
            holder: crate::who::HolderView {
                named: NamedView {
                    user: Some(Cow::Owned("u1".into())),
                    group: None,
                    source: None,
                    everyone: None,
                    pending: None,
                },
                name: name.map(|n| n.map(Cow::Borrowed)),
                email: email.map(|n| n.map(Cow::Borrowed)),
                display_name: None,
            },
            added_by: Cow::Borrowed("u0"),
            added_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
        }
    }

    /// A member that is null is written null; one that is absent is not
    /// written; one that is there is text. Read back, each is as it was.
    #[test]
    fn a_name_that_is_null_an_email_that_is_absent_and_both_there_round_trip() {
        let cases = [
            (
                entry(Some(None), None),
                json!({"user": "u1", "name": null,
                    "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}),
            ),
            (
                entry(None, Some(None)),
                json!({"user": "u1", "email": null,
                    "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}),
            ),
            (
                entry(Some(Some("Ada")), Some(Some("a@b.test"))),
                json!({"user": "u1", "name": "Ada", "email": "a@b.test",
                    "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}),
            ),
        ];
        for (view, wire) in cases {
            assert_eq!(serde_json::to_value(&view).expect("written"), wire);
            let read: EntryView<'static> = serde_json::from_value(wire).expect("read");
            assert_eq!(read, view);
        }
    }

    #[test]
    fn the_helper_tells_null_from_text_and_a_missing_member_stays_none() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct Holder {
            #[serde(default, deserialize_with = "present")]
            member: Option<Option<Cow<'static, str>>>,
        }
        let read =
            |wire: serde_json::Value| -> Holder { serde_json::from_value(wire).expect("read") };
        assert_eq!(read(json!({})).member, None);
        assert_eq!(read(json!({"member": null})).member, Some(None));
        assert_eq!(
            read(json!({"member": "x"})).member,
            Some(Some(Cow::Borrowed("x")))
        );
    }

    #[test]
    fn last_contributor_and_too_many_carry_their_entries() {
        for reason in ["last-contributor", "too-many"] {
            let body = ErrorBody {
                error: ErrorWords {
                    reason: reason.to_owned(),
                    message: "m".to_owned(),
                    extras: Extras::Entries(Listed {
                        entries: vec![entry(Some(None), Some(Some("a@b.test")))],
                    }),
                },
            };
            let wire = serde_json::to_value(&body).expect("written");
            assert_eq!(
                wire["error"]["entries"][0],
                json!({"user": "u1", "name": null, "email": "a@b.test",
                    "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"})
            );
            let read: Refusal = serde_json::from_value(wire).expect("read");
            assert_eq!(read.reason, reason);
            assert_eq!(
                read.extras,
                Extras::Entries(Listed {
                    entries: vec![entry(Some(None), Some(Some("a@b.test")))],
                })
            );
        }
    }
}

#[cfg(test)]
mod view_tests {
    use crate::calendar::Timestamp;
    use std::borrow::Cow;
    use std::collections::BTreeMap;

    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use serde_json::json;

    use super::*;
    use crate::api::extract::ApiJson;
    use crate::api::forms::{
        ChangeIn, CreateIn, GoBackIn, NewApplication, OfContributors, OfSharing, read_version,
    };
    use crate::registry::{Asked, List, Named};
    use crate::who::NamedView;

    fn entry() -> EntryView<'static> {
        EntryView {
            holder: crate::who::HolderView {
                named: NamedView {
                    user: Some(Cow::Owned("u1".into())),
                    group: None,
                    source: None,
                    everyone: None,
                    pending: None,
                },
                name: Some(Some(Cow::Borrowed("Ada"))),
                email: Some(None),
                display_name: None,
            },
            added_by: Cow::Borrowed("u0"),
            added_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
        }
    }

    fn entry_wire() -> serde_json::Value {
        json!({"user": "u1", "name": "Ada", "email": null,
            "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"})
    }

    fn application() -> ApplicationView<'static> {
        ApplicationView {
            name: Cow::Borrowed("shop"),
            description: None,
            address: Cow::Borrowed("shop.example.test"),
            contributors: vec![entry()],
            shared_with: None,
            contributor: true,
            serving_version: Some(2),
            latest_version: Some(3),
            created_by: Cow::Borrowed("u0"),
            created_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
            disabled: Some(DisabledView {
                since: Timestamp::test("2026-02-01T00:00:00.000000Z"),
                by: Cow::Borrowed("admin"),
            }),
        }
    }

    fn application_wire() -> serde_json::Value {
        json!({"name": "shop", "description": null, "address": "shop.example.test",
            "contributors": [entry_wire()], "shared_with": null, "contributor": true,
            "serving_version": 2, "latest_version": 3, "created_by": "u0",
            "created_at": "2026-01-01T00:00:00.000000Z",
            "disabled": {"since": "2026-02-01T00:00:00.000000Z", "by": "admin"}})
    }

    /// What `view` writes is `wire`, member for member, and reading `wire`
    /// gives `view` back.
    fn round_trip<T>(view: &T, wire: serde_json::Value)
    where
        T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        assert_eq!(serde_json::to_value(view).expect("written"), wire);
        let read: T = serde_json::from_value(wire).expect("read");
        assert_eq!(&read, view);
    }

    #[test]
    fn an_application_names_its_members_and_keeps_null_where_it_is_null() {
        round_trip(&application(), application_wire());
        // `description`, `shared_with` and `disabled` are null, not absent.
        let mut bare = application();
        bare.disabled = None;
        let wire = serde_json::to_value(&bare).expect("written");
        assert_eq!(wire["disabled"], json!(null));
        assert_eq!(wire["description"], json!(null));
        assert_eq!(wire["shared_with"], json!(null));
        // An answer without a null member reads as that member being none.
        let mut thin = application_wire();
        if let Some(object) = thin.as_object_mut() {
            object.remove("disabled");
            object.remove("shared_with");
            object.remove("description");
        }
        let read: ApplicationView<'static> = serde_json::from_value(thin).expect("read");
        assert_eq!(
            (read.disabled, read.shared_with, read.description),
            (None, None, None)
        );
    }

    #[test]
    fn an_application_missing_a_member_it_always_has_is_not_one() {
        for gone in [
            "name",
            "address",
            "contributors",
            "contributor",
            "created_by",
        ] {
            let mut wire = application_wire();
            if let Some(object) = wire.as_object_mut() {
                object.remove(gone);
            }
            assert!(
                serde_json::from_value::<ApplicationView<'static>>(wire).is_err(),
                "{gone}"
            );
        }
        for wrong in [json!([]), json!("text"), json!({"name": 3})] {
            assert!(serde_json::from_value::<ApplicationView<'static>>(wrong).is_err());
        }
    }

    #[test]
    fn a_change_and_a_switch_are_the_application_with_their_own_members_after_it() {
        let changed = ChangedView {
            application: application(),
            application_id: Some(42),
            added: vec![entry()],
            removed: vec![],
        };
        let mut wire = application_wire();
        if let Some(object) = wire.as_object_mut() {
            object.insert("application_id".into(), json!(42));
            object.insert("added".into(), json!([entry_wire()]));
            object.insert("removed".into(), json!([]));
        }
        round_trip(&changed, wire);
        let switched = SwitchedView {
            application: application(),
            changed: true,
        };
        let mut wire = application_wire();
        if let Some(object) = wire.as_object_mut() {
            object.insert("changed".into(), json!(true));
        }
        round_trip(&switched, wire);
        // Written in the order the types declare: the Application's, then
        // the member of its own.
        let text = serde_json::to_string(&switched).expect("written");
        assert!(
            text.starts_with(r#"{"name":"shop","description":null,"#),
            "{text}"
        );
        assert!(text.ends_with(r#""changed":true}"#), "{text}");
    }

    #[test]
    fn a_version_names_its_members_and_holds_the_stored_ones_open() {
        let version = VersionView {
            application: Cow::Owned("shop".into()),
            number: 4,
            declared_access: Open::from(json!({"resources": {}})),
            git_commit: Cow::Borrowed("0123456789abcdef0123456789abcdef01234567"),
            bundle_sha256: Cow::Borrowed("ab"),
            migrations: Open::from(json!([{"name": "0001_a", "sha256": "cd"}])),
            structures: Open::from(json!({})),
            created_by: Cow::Borrowed("u0"),
            created_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
            static_files: None,
        };
        let wire = json!({"application": "shop", "number": 4,
            "declared_access": {"resources": {}},
            "git_commit": "0123456789abcdef0123456789abcdef01234567", "bundle_sha256": "ab",
            "migrations": [{"name": "0001_a", "sha256": "cd"}], "structures": {},
            "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z"});
        round_trip(&version, wire.clone());
        let recorded: Vec<Recorded> = version.migrations.to().expect("read");
        assert_eq!(
            recorded,
            vec![Recorded {
                name: "0001_a".into(),
                sha256: "cd".into()
            }]
        );
        round_trip(
            &VersionsView {
                versions: vec![version],
            },
            json!({"versions": [wire]}),
        );
    }

    #[test]
    fn the_list_of_applications_and_a_go_back_name_their_members() {
        round_trip(
            &ListedApplicationsView {
                applications: vec![ListedApplicationView {
                    name: Cow::Borrowed("shop"),
                    description: Some(Cow::Borrowed("d")),
                    address: Cow::Borrowed("shop.example.test"),
                    contributor: false,
                    serving_version: None,
                    disabled: true,
                }],
            },
            json!({"applications": [{"name": "shop", "description": "d",
                "address": "shop.example.test", "contributor": false,
                "serving_version": null, "disabled": true}]}),
        );
        round_trip(
            &GoneBackView {
                application: Cow::Owned("shop".into()),
                serving_version: 1,
                was: 2,
                migrations_not_undone: vec![Cow::Borrowed("0002_b")],
            },
            json!({"application": "shop", "serving_version": 1, "was": 2,
                "migrations_not_undone": ["0002_b"]}),
        );
    }

    #[test]
    fn the_administrators_list_of_applications_names_its_members() {
        let declared: DeclaredAccess = serde_json::from_value(json!({"resources": {
            "orders": {"kind": "postgres", "access": "read"},
            "files": {"kind": "storage", "access": "write"}}}))
        .expect("read");
        let page = AdminApplicationsView {
            applications: vec![AdminApplicationView {
                name: Cow::Borrowed("shop"),
                description: None,
                address: Cow::Borrowed("shop.example.test"),
                created_by: Cow::Borrowed("u0"),
                created_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
                serving_version: Some(1),
                latest_version: Some(1),
                declared_access: Some(declared),
                declared_more: 3,
                contributors: vec![entry()],
                shared_with: SharedCountsView {
                    everyone: false,
                    groups: 1,
                    people: 2,
                },
                disabled: None,
                usage: UsageView {
                    days: 30,
                    from: Day::test("2026-01-01"),
                    requests: 5,
                    users: 2,
                },
            }],
            next: Some(Cow::Borrowed("shop")),
        };
        round_trip(
            &page,
            json!({"applications": [{"name": "shop", "description": null,
                "address": "shop.example.test", "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z",
                "serving_version": 1, "latest_version": 1,
                "declared_access": {"resources": {
                    "files": {"kind": "storage", "access": "write"},
                    "orders": {"kind": "postgres", "access": "read"}}},
                "declared_more": 3, "contributors": [entry_wire()],
                "shared_with": {"everyone": false, "groups": 1, "people": 2},
                "disabled": null,
                "usage": {"days": 30, "from": "2026-01-01", "requests": 5, "users": 2}}],
                "next": "shop"}),
        );
    }

    /// A Declaration stored before Storage existed has no kind: it is a
    /// database's, and is written with the kind.
    #[test]
    fn a_declaration_without_a_kind_is_a_databases() {
        let declared: DeclaredAccess =
            serde_json::from_value(json!({"resources": {"r": {"access": "read"}}})).expect("read");
        assert_eq!(
            serde_json::to_value(&declared).expect("written"),
            json!({"resources": {"r": {"kind": "postgres", "access": "read"}}})
        );
        assert!(
            serde_json::from_value::<DeclaredAccess>(
                json!({"resources": {"r": {"kind": "other", "access": "read"}}})
            )
            .is_err()
        );
    }

    #[test]
    fn the_create_body_is_taken_by_the_strict_reader_with_the_same_values() {
        for description in [Some("a shop"), None] {
            let body = CreateApplicationBody {
                name: "shop",
                description,
            };
            let text = serde_json::to_vec(&body).expect("written");
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&text).expect("read"),
                json!({"name": "shop", "description": description})
            );
            let read = ApiJson::<CreateIn>::parse(&text).expect("taken");
            let NewApplication {
                name,
                description: read_description,
            } = read
                .into_name()
                .map_err(|error| error.reason().word())
                .expect("a name");
            assert_eq!(name.as_str(), "shop");
            assert_eq!(read_description.as_deref(), description);
        }
    }

    #[test]
    fn the_version_body_is_taken_by_the_strict_reader_with_the_same_values() {
        let fingerprint = crate::structure::Fingerprint::new(&format!("sha256:{}", "a".repeat(64)))
            .expect("a fingerprint");
        let structures = BTreeMap::from([("orders".to_owned(), fingerprint)]);
        let body = VersionBody {
            bundle: "bundle text",
            declared_access: Open::from(json!({"resources": {
                "orders": {"kind": "postgres", "access": "read"}}})),
            git_commit: "0123456789abcdef0123456789abcdef01234567",
            migrations: vec![MigrationBody {
                name: "0001_a",
                sql: "create table t ()",
            }],
            structures: &structures,
            static_files: None,
        };
        let text = serde_json::to_vec(&body).expect("written");
        let read = read_version(&text).expect("taken");
        assert_eq!(read.bundle, "bundle text");
        assert_eq!(read.git_commit, "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(read.migrations.len(), 1);
        assert_eq!(read.migrations[0].name, "0001_a");
        assert_eq!(read.migrations[0].sql, "create table t ()");
        assert_eq!(read.structures, structures);
        assert_eq!(
            serde_json::to_value(&read.declared_access).expect("written"),
            json!({"resources": {"orders": {"kind": "postgres", "access": "read"}}})
        );
        let wire = serde_json::to_value(&body).expect("written");
        assert_eq!(
            wire["migrations"],
            json!([{"name": "0001_a", "sql": "create table t ()"}])
        );
        for member in ["bundle", "declared_access", "git_commit", "structures"] {
            assert!(wire.get(member).is_some(), "{member}");
        }
    }

    #[test]
    fn a_change_body_is_taken_by_the_hand_reader_with_the_same_entries() {
        let entries = || {
            vec![
                EntryBody::User("u1".into()),
                EntryBody::Email("a@b.test".into()),
                EntryBody::Group("g".into()),
                EntryBody::Everyone(true),
            ]
        };
        let add = ChangeBody {
            add: Some(entries()),
            remove: None,
        };
        let wire = serde_json::to_value(&add).expect("written");
        assert_eq!(
            wire,
            json!({"add": [{"user": "u1"}, {"email": "a@b.test"}, {"group": "g"},
                {"everyone": true}]})
        );
        let change =
            ApiJson::<ChangeIn<OfSharing>>::parse(&serde_json::to_vec(&add).expect("written"))
                .expect("taken")
                .into_change(List::SharedWith)
                .expect("taken");
        assert!(change.remove.is_empty());
        assert_eq!(change.add.len(), 4);
        assert_eq!(change.add[0], Asked::Entry(Named::User("u1".into())));
        assert_eq!(change.add[1], Asked::Email("a@b.test".into()));
        assert_eq!(change.add[2], Asked::Entry(Named::Group("g".into())));
        assert_eq!(change.add[3], Asked::Entry(Named::Everyone));
        let remove = ChangeBody {
            add: None,
            remove: Some(vec![EntryBody::Group("g".into())]),
        };
        assert_eq!(
            serde_json::to_value(&remove).expect("written"),
            json!({"remove": [{"group": "g"}]})
        );
        let change = ApiJson::<ChangeIn<OfContributors>>::parse(
            &serde_json::to_vec(&remove).expect("written"),
        )
        .expect("taken")
        .into_change(List::Contributors)
        .expect("taken");
        assert_eq!(change.remove, vec![Asked::Entry(Named::Group("g".into()))]);
        assert!(change.add.is_empty());
    }

    #[test]
    fn the_go_back_body_is_taken_by_the_strict_reader_with_the_same_numbers() {
        let body = GoBackBody { from: 5, to: 2 };
        assert_eq!(
            serde_json::to_value(&body).expect("written"),
            json!({"from": 5, "to": 2})
        );
        let read = ApiJson::<GoBackIn>::parse(&serde_json::to_vec(&body).expect("written"))
            .expect("taken")
            .into_versions()
            .expect("taken");
        assert_eq!(
            (
                read.from().get(),
                read.to().map(crate::version_number::VersionNumber::get)
            ),
            (5, Some(2))
        );
    }

    #[test]
    fn the_outbound_views_name_their_members() {
        round_trip(
            &OutboundHostsView {
                hosts: vec![OutboundHostView {
                    host: Cow::Borrowed("api.example.com:8443"),
                    added_by: Cow::Borrowed("u0"),
                    added_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
                }],
            },
            json!({"hosts": [{"host": "api.example.com:8443", "added_by": "u0",
                "added_at": "2026-01-01T00:00:00.000000Z"}]}),
        );
        round_trip(
            &OutboundAddedView {
                host: Cow::Borrowed("*.example.com"),
                added_by: Cow::Borrowed("u0"),
                added_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
                changed: true,
            },
            json!({"host": "*.example.com", "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z", "changed": true}),
        );
        round_trip(
            &OutboundRemovedView {
                host: Cow::Borrowed("a.example.com"),
                changed: false,
            },
            json!({"host": "a.example.com", "changed": false}),
        );
        assert!(
            serde_json::from_value::<OutboundRemovedView<'static>>(json!({"host": "a"})).is_err()
        );
    }

    fn text_of(body: &impl Serialize) -> Vec<u8> {
        serde_json::to_vec(body).expect("written")
    }

    fn login(role: &str) -> LoginBody {
        LoginBody {
            role: role.to_owned(),
            password: crate::hidden::HiddenText::new("pw-".to_owned() + role),
        }
    }

    #[test]
    fn a_login_body_never_prints_its_password() {
        let shown = format!("{:?}", login("reader"));
        assert!(shown.contains("reader") && !shown.contains("pw-reader"));
    }

    #[test]
    fn the_registration_bodies_are_taken_by_the_strict_reader_with_the_same_values() {
        use crate::api::forms::{RegisterIn, ToRegister};
        let read_resource = |text: &[u8]| {
            ApiJson::<RegisterIn>::parse(text)
                .expect("taken")
                .into_register()
        };
        let database = RegisterBody {
            name: "orders".into(),
            kind: ResourceKind::Postgres,
            description: "d".into(),
            owner: "o".into(),
            contact: "c".into(),
            connection: Some(ConnectionBody {
                host: "db.example.test".into(),
                port: 5432,
                database: "orders".into(),
                read: login("reader"),
                write: Some(login("writer")),
                structure: None,
            }),
            location: None,
        };
        let wire = serde_json::to_value(&database).expect("written");
        assert_eq!(
            wire,
            json!({"name": "orders", "kind": "postgres", "description": "d", "owner": "o",
                "contact": "c", "connection": {"host": "db.example.test", "port": 5432,
                "database": "orders", "read": {"role": "reader", "password": "pw-reader"},
                "write": {"role": "writer", "password": "pw-writer"}}})
        );
        let Ok(ToRegister::Database {
            name,
            description,
            owner,
            contact,
            ..
        }) = read_resource(&text_of(&database))
        else {
            panic!("a database is taken");
        };
        assert_eq!(
            (name.as_str(), description.as_str(), owner.as_str()),
            ("orders", "d", "o")
        );
        assert_eq!(contact, "c");
        let storage = RegisterBody {
            name: "files".into(),
            kind: ResourceKind::Storage,
            description: "d".into(),
            owner: "o".into(),
            contact: "c".into(),
            connection: None,
            location: Some(LocationBody {
                backend: Backend::Directory,
                directory: "/srv/files".into(),
            }),
        };
        assert_eq!(
            serde_json::to_value(&storage).expect("written")["location"],
            json!({"backend": "directory", "directory": "/srv/files"})
        );
        let Ok(ToRegister::Storage {
            name, directory, ..
        }) = read_resource(&text_of(&storage))
        else {
            panic!("a storage Resource is taken");
        };
        assert_eq!((name.as_str(), directory.as_str()), ("files", "/srv/files"));
    }

    #[test]
    fn the_patch_body_writes_only_what_is_set_and_the_strict_reader_agrees() {
        use crate::api::forms::PatchIn;
        let body = PatchBody {
            description: Some("d".into()),
            owner: None,
            contact: Some("c".into()),
        };
        assert_eq!(
            serde_json::to_value(&body).expect("written"),
            json!({"description": "d", "contact": "c"})
        );
        let read = ApiJson::<PatchIn>::parse(&text_of(&body))
            .expect("taken")
            .into_change()
            .expect("taken");
        read.assert_patch_sample();
    }

    #[test]
    fn the_logins_body_writes_null_for_a_dropped_login_and_the_strict_reader_agrees() {
        use crate::api::forms::LoginsIn;
        let body = LoginsBody {
            host: Some("h.example.test".into()),
            port: Some(5433),
            database: None,
            read: Some(login("reader")),
            write: Some(None),
            structure: Some(Some(login("shaper"))),
        };
        assert_eq!(
            serde_json::to_value(&body).expect("written"),
            json!({"host": "h.example.test", "port": 5433,
                "read": {"role": "reader", "password": "pw-reader"}, "write": null,
                "structure": {"role": "shaper", "password": "pw-shaper"}})
        );
        let read = ApiJson::<LoginsIn>::parse(&text_of(&body))
            .expect("taken")
            .into_change()
            .expect("taken");
        read.assert_login_sample();
    }

    #[test]
    fn the_location_and_grant_bodies_are_taken_by_the_strict_readers() {
        use crate::api::forms::{GrantAsked, GrantIn, LocationIn};
        let location = LocationBody {
            backend: Backend::Directory,
            directory: "/srv/other".into(),
        };
        assert_eq!(
            ApiJson::<LocationIn>::parse(&text_of(&location))
                .expect("taken")
                .directory(),
            "/srv/other"
        );
        for access in [
            AccessLevel::Structure,
            AccessLevel::Read,
            AccessLevel::Write,
        ] {
            let devs = Group::new("devs").expect("a Group");
            let body = GrantBody {
                group: Some(&devs),
                user: None,
                email: None,
                everyone: None,
                source: None,
                access,
                confirm: None,
            };
            assert_eq!(
                serde_json::to_value(&body).expect("written"),
                json!({"group": "devs", "access": access.word()})
            );
            let GrantAsked {
                holder,
                level,
                confirm,
            } = ApiJson::<GrantIn>::parse(&text_of(&body))
                .expect("taken")
                .into_grant()
                .expect("taken");
            assert_eq!(
                holder,
                crate::who::Asked::Entry(crate::who::Named::Group(crate::resources::Group::from(
                    "devs"
                )))
            );
            assert_eq!(level, access);
            assert_eq!(confirm, None);
        }
    }

    fn resource_view() -> ResourceView<'static> {
        ResourceView {
            name: Cow::Owned("orders".into()),
            kind: ResourceKind::Postgres,
            description: Cow::Borrowed("d"),
            owner: Cow::Borrowed("o"),
            contact: Cow::Borrowed("c"),
            created_by: Cow::Borrowed("u0"),
            created_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
        }
    }

    fn resource_wire() -> serde_json::Value {
        json!({"name": "orders", "kind": "postgres", "description": "d", "owner": "o",
            "contact": "c", "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z"})
    }

    #[test]
    fn a_resource_names_its_members_and_your_access_is_null_when_none() {
        round_trip(&resource_view(), resource_wire());
        let mut read = resource_wire();
        read["your_access"] = json!("read");
        round_trip(
            &ResourceRead {
                face: resource_view(),
                your_access: Some(AccessLevel::Read),
            },
            read,
        );
        let mut none = resource_wire();
        none["your_access"] = json!(null);
        round_trip(
            &ResourceRead {
                face: resource_view(),
                your_access: None,
            },
            none.clone(),
        );
        round_trip(
            &ResourcesView {
                resources: vec![ResourceRead {
                    face: resource_view(),
                    your_access: None,
                }],
            },
            json!({"resources": [none]}),
        );
        let mut odd = resource_wire();
        odd["kind"] = json!("redis");
        assert!(serde_json::from_value::<ResourceView<'static>>(odd).is_err());
    }

    #[test]
    fn a_registration_always_has_its_warnings_and_a_warning_omits_absent_evidence() {
        use crate::resources::{Evidence, WarningReason};
        let view = RegisteredView {
            resource: resource_view(),
            warnings: Cow::Owned(vec![
                Warning {
                    reason: WarningReason::ReadLoginCanWrite,
                    login: AccessLevel::Read,
                    evidence: Some(vec![Evidence::Table]),
                    message: Cow::Borrowed("m"),
                },
                Warning {
                    reason: WarningReason::LoginSeesNoTable,
                    login: AccessLevel::Write,
                    evidence: None,
                    message: Cow::Borrowed("n"),
                },
            ]),
        };
        let mut wire = resource_wire();
        wire["warnings"] = json!([
            {"reason": "read-login-can-write", "login": "read", "evidence": ["table"],
                "message": "m"},
            {"reason": "login-sees-no-table", "login": "write", "message": "n"}]);
        round_trip(&view, wire);
        let mut without = resource_wire();
        assert!(
            serde_json::from_value::<RegisteredView<'static>>(without.clone()).is_err(),
            "warnings are always there"
        );
        without["warnings"] = json!([]);
        assert!(serde_json::from_value::<RegisteredView<'static>>(without).is_ok());
    }

    fn admin_resource() -> AdminResourceView {
        AdminResourceView {
            name: "orders".into(),
            kind: ResourceKind::Postgres,
            description: "d".into(),
            owner: "o".into(),
            contact: "c".into(),
            created_by: "u0".into(),
            created_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
            usable: false,
            problem: Some("no-secret-key".into()),
            logins: None,
            location: Some(AdminLocation {
                backend: Backend::Directory,
                directory: "/srv".into(),
            }),
            grants: vec![AdminGrant {
                holder: group_holder("devs"),
                access: AccessLevel::Write,
                granted_by: None,
                granted_at: None,
            }],
            grants_more: 3,
        }
    }

    #[test]
    fn a_served_resource_has_its_logins_and_no_problem() {
        let mut served = admin_resource();
        served.usable = true;
        served.problem = None;
        served.logins = Some(Logins {
            read: true,
            write: false,
            structure: true,
        });
        served.location = None;
        let mut wire = admin_resource_wire();
        wire["usable"] = json!(true);
        wire["problem"] = json!(null);
        wire["logins"] = json!({"read": true, "write": false, "structure": true});
        wire["location"] = json!(null);
        round_trip(&served, wire);
    }

    fn admin_resource_wire() -> serde_json::Value {
        json!({"name": "orders", "kind": "postgres", "description": "d", "owner": "o",
            "contact": "c", "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z", "usable": false,
            "problem": "no-secret-key", "logins": null,
            "location": {"backend": "directory", "directory": "/srv"},
            "grants": [{"group": "devs", "source": "directory", "access": "write",
                "granted_by": null, "granted_at": null}], "grants_more": 3})
    }

    #[test]
    fn the_administrators_resource_views_name_their_members_and_keep_null() {
        round_trip(&admin_resource(), admin_resource_wire());
        round_trip(
            &AdminResourcesView {
                resources: vec![admin_resource()],
                next: None,
            },
            json!({"resources": [admin_resource_wire()], "next": null}),
        );
        let mut changed = admin_resource_wire();
        changed["warnings"] = json!([]);
        round_trip(
            &AdminChangedView {
                resource: admin_resource(),
                warnings: Vec::new(),
            },
            changed,
        );
        let mut missing = admin_resource_wire();
        missing.as_object_mut().expect("an object").remove("usable");
        assert!(serde_json::from_value::<AdminResourceView>(missing).is_err());
    }

    /// The Group `group` as a holder.
    fn group_holder(group: &str) -> HolderView<'static> {
        HolderView {
            named: crate::who::NamedView {
                user: None,
                group: Some(Cow::Owned(group.to_owned())),
                source: Some(crate::who::Source::Directory),
                everyone: None,
                pending: None,
            },
            name: None,
            email: None,
            display_name: None,
        }
    }

    #[test]
    fn the_grant_remove_location_and_structure_views_name_their_members() {
        round_trip(
            &GrantsView {
                grants: vec![GrantView {
                    holder: group_holder("devs"),
                    access: AccessLevel::Read,
                    granted_by: Some(Cow::Borrowed("u0")),
                    granted_at: None,
                }],
                grants_more: 0,
            },
            json!({"grants": [{"group": "devs", "source": "directory", "access": "read",
                "granted_by": "u0", "granted_at": null}], "grants_more": 0}),
        );
        round_trip(
            &GrantSet {
                resource: Cow::Owned("orders".into()),
                holder: group_holder("devs"),
                access: AccessLevel::Write,
                changed: true,
                was: None,
            },
            json!({"resource": "orders", "group": "devs", "source": "directory",
                "access": "write", "changed": true, "was": null}),
        );
        round_trip(
            &GrantRevoked {
                resource: Cow::Owned("orders".into()),
                holder: group_holder("devs"),
                changed: true,
                was: Some(AccessLevel::Structure),
            },
            json!({"resource": "orders", "group": "devs", "source": "directory",
                "changed": true, "was": "structure"}),
        );
        round_trip(
            &HolderGrantsView {
                holder: group_holder("devs"),
                grants: vec![GroupGrantView {
                    resource: "orders".into(),
                    kind: ResourceKind::Storage,
                    access: AccessLevel::Read,
                    granted_by: None,
                    granted_at: None,
                }],
            },
            json!({"group": "devs", "source": "directory", "grants": [{"resource": "orders", "kind": "storage",
                "access": "read", "granted_by": null, "granted_at": null}]}),
        );
        round_trip(
            &RemoveView {
                name: Cow::Owned("files".into()),
                kind: ResourceKind::Storage,
                grants_removed: 2,
                declared_by: vec![RemovedDeclaredBy {
                    application: "shop".into(),
                    version: 4,
                    access: AccessLevel::Write,
                }],
                declared_by_more: 1,
                directory_cleaned: Some(true),
            },
            json!({"name": "files", "kind": "storage", "grants_removed": 2,
                "declared_by": [{"application": "shop", "version": 4, "access": "write"}],
                "declared_by_more": 1, "directory_cleaned": true}),
        );
        round_trip(
            &LocationChangedView {
                resource: Cow::Owned("files".into()),
                location: AdminLocation {
                    backend: Backend::Directory,
                    directory: "/srv".into(),
                },
                changed: false,
                files_moved: false,
                message: Cow::Borrowed("m"),
            },
            json!({"resource": "files", "location": {"backend": "directory",
                "directory": "/srv"}, "changed": false, "files_moved": false,
                "message": "m"}),
        );
        let database = StructureView {
            resource: Cow::Owned("orders".into()),
            kind: ResourceKind::Postgres,
            fingerprint: Cow::Borrowed("ff"),
            your_access: Some(AccessLevel::Read),
            schema_ts: Cow::Borrowed("export {}"),
            unsupported: Cow::Owned(vec![Unsupported {
                schema: "public".into(),
                table: "t".into(),
                column: "c".into(),
                printed: "money".into(),
            }]),
            standin_sql: Cow::Owned(vec!["select 1".into()]),
            contact: Cow::Borrowed("c"),
            hidden: 0,
        };
        let wire = json!({"resource": "orders", "kind": "postgres", "fingerprint": "ff",
            "your_access": "read", "schema_ts": "export {}",
            "unsupported": [{"schema": "public", "table": "t", "column": "c",
                "type": "money"}], "standin_sql": ["select 1"], "contact": "c", "hidden": 0});
        round_trip(&database, wire.clone());
        // A structure answer is read by its `kind`, as the shape of that
        // kind.
        let read: StructureAnswer<'static> = serde_json::from_value(wire).expect("read");
        assert!(matches!(read, StructureAnswer::Database(_)));
        let storage = json!({"resource": "files", "kind": "storage", "your_access": null,
            "contact": "c"});
        let read: StructureAnswer<'static> = serde_json::from_value(storage).expect("read");
        assert!(matches!(read, StructureAnswer::Storage(_)));
        assert!(serde_json::from_value::<StructureAnswer<'static>>(json!({})).is_err());
    }

    /// A structure answer is read by its `kind`: a database answer that
    /// lacks a member is not a database structure, and is not read as a
    /// storage one either.
    #[test]
    fn a_structure_answer_is_read_by_its_kind_as_exactly_its_own_shape() {
        let database = json!({"resource": "orders", "kind": "postgres", "fingerprint": "ff",
            "your_access": null, "schema_ts": "", "unsupported": [], "standin_sql": [],
            "contact": "c", "hidden": 0});
        let storage = json!({"resource": "files", "kind": "storage", "your_access": "read",
            "contact": "c"});
        for (wire, is_database) in [(database.clone(), true), (storage.clone(), false)] {
            let read: StructureAnswer<'static> =
                serde_json::from_value(wire.clone()).expect("read");
            assert_eq!(matches!(read, StructureAnswer::Database(_)), is_database);
            assert_eq!(serde_json::to_value(&read).expect("written"), wire);
        }
        let mut headless = database;
        headless
            .as_object_mut()
            .expect("an object")
            .remove("fingerprint");
        assert!(serde_json::from_value::<StructureAnswer<'static>>(headless).is_err());
        let mut unknown = storage.clone();
        unknown["kind"] = json!("redis");
        assert!(serde_json::from_value::<StructureAnswer<'static>>(unknown).is_err());
        let mut kindless = storage;
        kindless.as_object_mut().expect("an object").remove("kind");
        assert!(serde_json::from_value::<StructureAnswer<'static>>(kindless).is_err());
    }
}

/// `POST /v1/applications/<name>/static/missing`'s body: the digests asked
/// about, at most 2,000, each 64 lower-case hex digits.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StaticAskedIn {
    pub sha256: crate::bounded::AtMost<MAX_FILES, String>,
}

/// What `POST /v1/applications/<name>/static/missing` answers.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StaticMissingView<'a> {
    pub missing: Vec<Cow<'a, str>>,
}

/// What `PUT /v1/applications/<name>/static/files/<sha256>` answers: the file
/// that is held, by its digest and size.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StaticFileView<'a> {
    pub sha256: Cow<'a, str>,
    pub size: u64,
}

/// One file of a Version in `GET /v1/applications/<name>/versions/<number>/static`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StaticListedView<'a> {
    pub path: Cow<'a, str>,
    pub sha256: Cow<'a, str>,
    pub size: u64,
}

/// `GET /v1/applications/<name>/versions/<number>/static`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct VersionStaticView<'a> {
    pub not_found: crate::static_site::NotFound,
    pub files: Vec<StaticListedView<'a>>,
}

/// The `static` member of a Version's record (`POST` and `GET` of Versions),
/// there only for a Version that has static files.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StaticSummaryView {
    pub not_found: crate::static_site::NotFound,
    pub files: u64,
    pub bytes: u64,
}
