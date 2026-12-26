//! `vibe admin`, the commands for Platform administrators.
//!
//! `vibe admin connect-oidc` (blackbox/CONTRACT.md, "The tool signs in
//! through the browser, and OIDC is connected from the tool: Connecting
//! OIDC"): `PUT /v1/oidc` with the setup credential (`VIBE_SETUP_CREDENTIAL`,
//! to `--domain`, over HTTPS or at `--connect`) or with the tool's own credential, the
//! client secret from `VIBE_OIDC_CLIENT_SECRET`. Neither secret is printed
//! or kept: each is read from the environment, sent, and dropped.
//!
//! `vibe admin applications`, `disable`, `enable` and `operation-log`
//! (blackbox/CONTRACT.md, "What Platform administrators see and stop: The
//! tool"): one request each to the installation the tool is signed in to.
//! What can be checked before asking is checked by the command line (exit
//! code `2`, nothing asked); with `--json` the API's answer is printed as
//! it is (a projection of it for `disable` and `enable`); in words every
//! text of the installation's goes through [`Theirs`].

use std::borrow::Cow;

use authz::AccessLevel;
use bytes::Bytes;
use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};

use crate::open::{Open, lenient};

use crate::answer::RefusalReason;
use crate::api::wire::{
    AdminApplicationView, AdminApplicationsView, AdminChangedView, AdminResourceView,
    AdminResourcesView, Backend, ConnectionBody, EntryBody, EntryView, Extras, GrantBody,
    GrantRevoked, GrantSet, GrantsView, HolderGrantsView, LocationBody, LocationChangedView,
    LoginBody, LoginFailed, LoginsBody, PatchBody, RegisterBody, RegisteredView, RemoveView,
    SwitchedView,
};

use super::argument::{NOT_AN_APPLICATION_NAME, Rejected};
use super::client::{self, Installation, Sign};
use super::credential_file::{Kept, Place, Secret};
use super::theirs::Theirs;
use super::wire::SwitchOutput;
use super::{
    Done, Ending, Exit, Output, Reach, a_resource_name, call, domain, failed, get_signed_in,
    json_of, not_success, read_kept, refusal, shaped, shell_word, sign_in_expired, signed_in,
    unwritten,
};
use crate::api::{EntriesView, LogFilter, LogParams};
use crate::api_path::shape::{DirectoryGroupsQuery, HolderQuery, Joined, LimitQuery, PageQuery};
use crate::api_path::{ApiPath, ApiTarget};
use crate::calendar::Timestamp;
use crate::config::Login;
use crate::credentials::NotServed;
use crate::hidden::HiddenText;
use crate::oidc::connection::DirectoryView;
use crate::oidc::directory::{Ask as DirectoryAsk, Kind as DirectoryKind, MAX_KEY_BYTES, SeenList};
use crate::oplog::LoggedEntry;
use crate::registry::{ApplicationName, Switch};
use crate::resources::{Group, ResourceKind, ResourceName, Warning, WarningReason};
use crate::user::UserId;
use crate::who::{Address, HolderView};

/// The variable that holds the client secret.
const CLIENT_SECRET_VARIABLE: &str = crate::config::Variable::OidcClientSecret.name();

/// The variable that holds the setup credential.
const SETUP_VARIABLE: &str = crate::config::Variable::SetupCredential.name();

/// A secret of the environment, read now by `crate::config` and handed on
/// as text, or the usage error that says the variable is not text.
fn secret_variable(secret: crate::config::Secret) -> Result<Option<HiddenText>, Ending> {
    match crate::config::secret(secret) {
        Ok(found) => Ok(found),
        Err(problem) => Err(Ending::new(
            Exit::Usage,
            "usage",
            format!("{problem}, then run the command again"),
        )),
    }
}

/// `vibe admin`.
#[derive(clap::Args)]
pub struct AdminArgs {
    #[command(subcommand)]
    pub command: AdminCommand,
}

/// A command for Platform administrators.
#[derive(clap::Subcommand)]
pub enum AdminCommand {
    /// Connect OIDC, with the setup credential or as a Platform
    /// administrator signed in.
    ///
    /// With the setup credential in VIBE_SETUP_CREDENTIAL, --domain says
    /// where the installation is: over HTTPS, with --port and --resolve as
    /// for vibe sign-in, or over plain HTTP on this machine with --connect.
    /// Without it, the command goes to the installation the tool is signed
    /// in to. The client secret is read from VIBE_OIDC_CLIENT_SECRET.
    ConnectOidc(ConnectOidcArgs),
    /// List every Application of the installation, a page at a time: its
    /// Declared access, Contributors, sharing, whether it is disabled, and
    /// its usage over the last 30 days.
    Applications(ApplicationsArgs),
    /// Report shared database drift for all serving Versions, including disabled Applications.
    ///
    /// Compare each build with the latest successful pull. A missing baseline
    /// means the platform cannot say whether the change is breaking.
    Drift(super::drift::Page),
    /// Disable an Application: its address answers that it is disabled,
    /// requests in flight included, and none of its code runs, until it is
    /// enabled.
    Disable(SwitchArgs),
    /// Enable a disabled Application: it is served again by the Version
    /// that serves now.
    Enable(SwitchArgs),
    /// Restore a deleted Application within its retention period: 30 days by
    /// default, and a Platform administrator can set another period for
    /// future deletions. After the retention period ends, cleanup permanently
    /// removes the own database, Application private Storage, Secrets, Jobs
    /// and their history, Application Logs, Change history, Versions, static
    /// files and staged pieces, permissions, and hosted Git repository push
    /// records; external Git repositories are untouched.
    Restore(SwitchArgs),
    /// Read the Operation log, newest page first, filtered.
    OperationLog(OperationLogArgs),
    /// Allow Applications to call a host, or stop allowing it: add,
    /// remove.
    Outbound(super::outbound::OutboundAdminArgs),
    /// Set or remove an Application Secret for one HTTPS destination.
    Secret(super::secrets::SecretAdminArgs),
    /// Set a limit of every request, or put it back to its default: set,
    /// reset.
    Limits(super::limits::LimitsAdminArgs),
    /// Set the retention period for future deletions, or put it back to its
    /// default: set, reset.
    Retention(super::retention::RetentionAdminArgs),
    /// Every Resource of the installation, a page at a time, or one by
    /// name: its logins (never their values), whether it is served, its
    /// Grants and its place.
    Resources(ResourcesArgs),
    /// Register a Resource, replace its logins, or change its description,
    /// owner and contact.
    Resource(ResourceArgs),
    /// Give a person, a Group or everyone signed in access to a Resource,
    /// or change its level.
    Grant(GrantArgs),
    /// Take a person's, a Group's or everyone's access to a Resource away.
    Revoke(RevokeArgs),
    /// The Grants of a Resource, or the Grants a person, an address, a
    /// Group or everyone holds.
    Grants(GrantsArgs),
    /// The administrators' list: the people, addresses and Groups who are
    /// Platform administrators; add and remove change it.
    Administrators(super::administrators::AdministratorsArgs),
    /// The Groups of the platform: create, show, describe, members add and
    /// remove, remove.
    Group(super::groups::GroupArgs),
    /// The directory's Groups the platform has been told of, by name then
    /// id, each with the id a Grant or a list names it by.
    DirectoryGroups(DirectoryGroupsArgs),
}

/// `vibe admin directory-groups [--query <text>]`.
#[derive(clap::Args)]
pub struct DirectoryGroupsArgs {
    /// Only the Groups whose name, address or id holds this text, letter
    /// case ignored.
    #[arg(long, value_name = "TEXT")]
    pub query: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

/// Who holds a Grant, on the command line: exactly one of the four.
#[derive(clap::Args)]
#[command(group(
    clap::ArgGroup::new("holder")
        .args(["group", "platform_group", "user", "email", "everyone"])
        .required(true)
        .multiple(false)
))]
pub struct HolderArgs {
    /// A Group, exactly as the company's directory names it.
    #[arg(long, value_name = "GROUP", value_parser = group_name)]
    pub group: Option<Group>,
    /// A Group of the platform, by its name (vibe groups lists them).
    #[arg(long = "platform-group", value_name = "NAME", value_parser = group_name)]
    pub platform_group: Option<Group>,
    /// A person, by their user id (vibe whoami shows it).
    #[arg(long, value_name = "ID", value_parser = user_id)]
    pub user: Option<UserId>,
    /// A person, by their email address: someone who has not signed in yet
    /// holds it from their first sign-in with it.
    #[arg(long, value_name = "ADDRESS", value_parser = super::administrators::address)]
    pub email: Option<Address>,
    /// Everyone who can sign in to the installation.
    #[arg(long)]
    pub everyone: bool,
}

/// Whom a command names, read from [`HolderArgs`] once clap has made sure
/// there is exactly one.
#[derive(Clone, Copy)]
enum HolderAsked<'a> {
    Group(&'a Group),
    PlatformGroup(&'a Group),
    User(&'a UserId),
    Email(&'a Address),
    Everyone,
}

impl HolderArgs {
    /// The one holder named (clap refuses none and two).
    fn asked(&self) -> HolderAsked<'_> {
        if let Some(group) = &self.platform_group {
            return HolderAsked::PlatformGroup(group);
        }
        match (&self.group, &self.user, &self.email) {
            (Some(group), _, _) => HolderAsked::Group(group),
            (None, Some(user), _) => HolderAsked::User(user),
            (None, None, Some(email)) => HolderAsked::Email(email),
            (None, None, None) => HolderAsked::Everyone,
        }
    }
}

impl<'a> HolderAsked<'a> {
    /// As the query of `DELETE /v1/resources/<name>/grants` and `GET
    /// /v1/admin/grants` names it: the one type the server reads.
    fn query(self) -> HolderQuery<&'a str> {
        let mut query = HolderQuery {
            group: None,
            source: None,
            user: None,
            email: None,
            everyone: None,
        };
        match self {
            Self::Group(group) => query.group = Some(group.as_str()),
            Self::PlatformGroup(group) => {
                query.group = Some(group.as_str());
                query.source = Some(crate::who::Source::Platform.word());
            }
            Self::User(user) => query.user = Some(user.as_str()),
            Self::Email(email) => query.email = Some(email.as_str()),
            Self::Everyone => query.everyone = Some("true"),
        }
        query
    }

    /// The body of `POST /v1/resources/<name>/grants`.
    fn body(self, access: AccessLevel, confirm: Option<&'a str>) -> GrantBody<'a> {
        let mut body = GrantBody {
            group: None,
            source: None,
            user: None,
            email: None,
            everyone: None,
            access,
            confirm,
        };
        match self {
            Self::Group(group) => body.group = Some(group),
            Self::PlatformGroup(group) => {
                body.group = Some(group);
                body.source = Some(crate::who::Source::Platform);
            }
            Self::User(user) => body.user = Some(user),
            Self::Email(email) => body.email = Some(email.as_str()),
            Self::Everyone => body.everyone = Some(true),
        }
        body
    }
}

/// `vibe admin grant <resource> (--group | --user | --email | --everyone)
/// --access <level>`. No option supplies the confirmation of `write` to
/// everyone: it is typed at a terminal, or given on the Dashboard.
#[derive(clap::Args)]
pub struct GrantArgs {
    #[arg(value_parser = a_resource_name)]
    pub resource: ResourceName,
    #[command(flatten)]
    pub holder: HolderArgs,
    /// `structure`, `read` or `write`.
    #[arg(long, value_parser = access_level)]
    pub access: AccessLevel,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin revoke <resource> (--group | --user | --email | --everyone)`.
#[derive(clap::Args)]
pub struct RevokeArgs {
    #[arg(value_parser = a_resource_name)]
    pub resource: ResourceName,
    #[command(flatten)]
    pub holder: HolderArgs,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin grants (--resource <name> | --group | --user | --email |
/// --everyone)`.
#[derive(clap::Args)]
#[command(group(
    clap::ArgGroup::new("listed")
        .args(["resource", "group", "platform_group", "user", "email", "everyone"])
        .required(true)
        .multiple(false)
))]
pub struct GrantsArgs {
    /// The Resource whose Grants are listed.
    #[arg(long, value_parser = a_resource_name)]
    pub resource: Option<ResourceName>,
    /// A Group whose Grants are listed.
    #[arg(long, value_name = "GROUP", value_parser = group_name)]
    pub group: Option<Group>,
    /// A Group of the platform whose Grants are listed.
    #[arg(long = "platform-group", value_name = "NAME", value_parser = group_name)]
    pub platform_group: Option<Group>,
    /// A person whose own Grants are listed, by user id.
    #[arg(long, value_name = "ID", value_parser = user_id)]
    pub user: Option<UserId>,
    /// A person's Grants by email address, or the pending ones of it.
    #[arg(long, value_name = "ADDRESS", value_parser = super::administrators::address)]
    pub email: Option<Address>,
    /// Everyone's Grants.
    #[arg(long)]
    pub everyone: bool,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin resources [<name>]`.
#[derive(clap::Args)]
pub struct ResourcesArgs {
    /// One Resource by name, instead of the page of them.
    #[arg(value_parser = a_resource_name)]
    pub name: Option<ResourceName>,
    /// Only the Resources whose name comes after this one.
    #[arg(long, value_parser = a_resource_name)]
    pub after: Option<ResourceName>,
    /// How many at most (1 to 100; 100 without it).
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
    pub limit: Option<u8>,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin resource`.
#[derive(clap::Args)]
pub struct ResourceArgs {
    #[command(subcommand)]
    pub command: ResourceCommand,
}

/// What `vibe admin resource` does.
#[derive(clap::Subcommand)]
pub enum ResourceCommand {
    /// Register a Resource, its logins checked first. A database's
    /// passwords come from VIBE_RESOURCE_READ_PASSWORD,
    /// VIBE_RESOURCE_WRITE_PASSWORD and VIBE_RESOURCE_STRUCTURE_PASSWORD,
    /// never from the command line.
    Register(RegisterArgs),
    /// Replace a Resource's logins: each member optional, `--no-write` and
    /// `--no-structure` remove one. Passwords come from the environment, as
    /// for `register`.
    Logins(LoginsArgs),
    /// Change a Resource's description, owner or contact.
    Edit(EditArgs),
    /// Change a Storage Resource's directory: files are not moved, and the
    /// old directory's files stay where they are.
    Location(LocationArgs),
    /// Remove a Resource, with its Grants: `--yes` is needed.
    Remove(RemoveArgs),
}

/// `vibe admin resource register <name>`.
#[derive(clap::Args)]
#[command(
    after_help = "A database's passwords are read from VIBE_RESOURCE_READ_PASSWORD, VIBE_RESOURCE_WRITE_PASSWORD and VIBE_RESOURCE_STRUCTURE_PASSWORD, each beside its role, and are never printed."
)]
pub struct RegisterArgs {
    #[arg(value_parser = a_resource_name)]
    pub name: ResourceName,
    /// postgres or storage.
    #[arg(long, value_parser = kind)]
    pub kind: ResourceKind,
    /// What it is for.
    #[arg(long)]
    pub description: String,
    /// Whose it is.
    #[arg(long)]
    pub owner: String,
    /// Whom to ask for access.
    #[arg(long)]
    pub contact: String,
    /// The database's host (postgres).
    #[arg(long, required_if_eq("kind", "postgres"), conflicts_with = "directory")]
    pub host: Option<String>,
    /// The database's port (postgres).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=65535),
          required_if_eq("kind", "postgres"), conflicts_with = "directory")]
    pub port: Option<u16>,
    /// The database's name (postgres).
    #[arg(long, required_if_eq("kind", "postgres"), conflicts_with = "directory")]
    pub database: Option<String>,
    /// The login the platform reads with (postgres).
    #[arg(long, required_if_eq("kind", "postgres"), conflicts_with = "directory")]
    pub read_role: Option<String>,
    /// The login the platform writes with (postgres).
    #[arg(long, conflicts_with = "directory")]
    pub write_role: Option<String>,
    /// The login the platform reads the structure with (postgres).
    #[arg(long, conflicts_with = "directory")]
    pub structure_role: Option<String>,
    /// The directory, beneath the storage root (storage).
    #[arg(long, value_parser = absolute_path, required_if_eq("kind", "storage"))]
    pub directory: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin resource logins <name>`.
#[derive(clap::Args)]
#[command(
    after_help = "A role's password is read from its variable (VIBE_RESOURCE_READ_PASSWORD, VIBE_RESOURCE_WRITE_PASSWORD, VIBE_RESOURCE_STRUCTURE_PASSWORD), never printed."
)]
pub struct LoginsArgs {
    #[arg(value_parser = a_resource_name)]
    pub name: ResourceName,
    /// The new host (an address change connects every login).
    #[arg(long)]
    pub host: Option<String>,
    /// The new port.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=65535))]
    pub port: Option<u16>,
    /// The new database name.
    #[arg(long)]
    pub database: Option<String>,
    /// A new read login, with its password in its variable.
    #[arg(long)]
    pub read_role: Option<String>,
    /// A new write login, with its password in its variable.
    #[arg(long, conflicts_with = "no_write")]
    pub write_role: Option<String>,
    /// Remove the write login.
    #[arg(long)]
    pub no_write: bool,
    /// A new structure login, with its password in its variable.
    #[arg(long, conflicts_with = "no_structure")]
    pub structure_role: Option<String>,
    /// Remove the structure login.
    #[arg(long)]
    pub no_structure: bool,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin resource edit <name>`.
#[derive(clap::Args)]
pub struct EditArgs {
    #[arg(value_parser = a_resource_name)]
    pub name: ResourceName,
    /// The new description.
    #[arg(long)]
    pub description: Option<String>,
    /// The new owner.
    #[arg(long)]
    pub owner: Option<String>,
    /// The new contact.
    #[arg(long)]
    pub contact: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin resource location <name>`.
#[derive(clap::Args)]
pub struct LocationArgs {
    #[arg(value_parser = a_resource_name)]
    pub name: ResourceName,
    /// The new directory, beneath the storage root.
    #[arg(long, value_parser = absolute_path)]
    pub directory: String,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin resource remove <name>`.
#[derive(clap::Args)]
pub struct RemoveArgs {
    #[arg(value_parser = a_resource_name)]
    pub name: ResourceName,
    /// Remove it: without this, nothing is asked.
    #[arg(long, action = clap::ArgAction::Count)]
    pub yes: u8,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin applications`.
#[derive(clap::Args)]
pub struct ApplicationsArgs {
    /// Only the Applications whose name comes after this one.
    #[arg(long, value_parser = any_application_name)]
    pub after: Option<ApplicationName>,
    /// How many Applications at most (1 to 100; 100 without it).
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
    pub limit: Option<u8>,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin disable` and `vibe admin enable`.
#[derive(clap::Args)]
pub struct SwitchArgs {
    /// The Application.
    #[arg(value_parser = any_application_name)]
    pub application: ApplicationName,
    #[command(flatten)]
    pub output: Output,
}

#[derive(clap::Args)]
pub struct DeleteArgs {
    /// The Application whose name the Builder must confirm.
    #[arg(value_parser = any_application_name)]
    pub application: ApplicationName,
    /// Repeat the exact Application name after asking the Builder on this invocation.
    #[arg(long, value_name = "APPLICATION")]
    pub confirm: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

pub(super) async fn delete(
    application: &ApplicationName,
    confirm: Option<String>,
) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let name = application.as_str();
    let answer: crate::api::wire::Deleted = send_signed_in(
        &kept,
        Method::POST,
        &ApiPath::Delete(name).target(),
        &crate::api::wire::DeleteBody { confirm },
    )
    .await?;
    let words = format!(
        "Deleted {name}. A Platform administrator can restore it before {}.\n",
        answer.expires_at.text()
    );
    Ok(Done::of(&answer, words)?)
}

async fn restore(application: &ApplicationName) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let answer: crate::api::wire::Restored = send_signed_in(
        &kept,
        Method::POST,
        &ApiPath::Restore(application.as_str()).target(),
        &crate::api::wire::NoMembers {},
    )
    .await?;
    Ok(Done::of(&answer, format!("Restored {application}.\n"))?)
}

/// `vibe admin operation-log`.
#[derive(clap::Args)]
pub struct OperationLogArgs {
    /// Only the entries of this User (their id).
    #[arg(long, value_parser = user_id)]
    pub user: Option<UserId>,
    /// Only the entries of this Application.
    #[arg(long, value_parser = any_application_name)]
    pub application: Option<ApplicationName>,
    /// Only the entries on this Resource.
    #[arg(long, value_parser = a_resource_name)]
    pub resource: Option<ResourceName>,
    /// Only the entries whose host is exactly this: a fetch's host, as the
    /// list writes it.
    #[arg(long, value_parser = super::outbound::host_filter)]
    pub host: Option<String>,
    /// Only the entries of this outcome.
    #[arg(long, value_parser = ["allowed", "refused", "failed", "unfinished"])]
    pub outcome: Option<String>,
    /// Only the entries written at or after this time (RFC 3339 with an
    /// offset, such as 2026-11-21T10:00:00Z).
    #[arg(long, value_parser = time)]
    pub since: Option<String>,
    /// Only the entries written before this time (RFC 3339 with an offset).
    #[arg(long, value_parser = time)]
    pub until: Option<String>,
    /// Only the entries whose id is below this one (the `earlier` of a
    /// page).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub before: Option<u64>,
    /// How many entries at most (1 to 1000; 100 without it).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub limit: Option<u16>,
    #[command(flatten)]
    pub output: Output,
}

/// A name an Application could have (a reserved one included: it names no
/// Application, which the installation says).
pub(super) fn any_application_name(text: &str) -> Result<ApplicationName, Rejected> {
    ApplicationName::shaped(text).map_err(|_| Rejected::Fixed(NOT_AN_APPLICATION_NAME))
}

fn group_name(text: &str) -> Result<Group, Rejected> {
    Group::new(text)
        .map_err(|_| Rejected::Fixed("not a Group: 1 to 256 bytes without control characters"))
}

fn user_id(text: &str) -> Result<UserId, Rejected> {
    UserId::new(text)
        .map_err(|_| Rejected::Fixed("not a user id: 1 to 256 bytes without control characters"))
}

fn time(text: &str) -> Result<String, Rejected> {
    Timestamp::parse_asked(text).map(|_| text.to_owned()).ok_or(Rejected::Fixed(
        "not a time: RFC 3339 with a date, a time and an offset, such as 2026-11-21T10:00:00Z or 2026-11-21T11:00:00+01:00, up to microseconds",
    ))
}

/// What the command line cannot check alone: `--since` before `--until`.
/// Told as a usage error (exit code `2`), before anything is asked.
pub fn usage_problem(args: &AdminArgs) -> Option<&'static str> {
    let AdminCommand::OperationLog(args) = &args.command else {
        return None;
    };
    let since = Timestamp::parse_asked(args.since.as_deref()?)?;
    let until = Timestamp::parse_asked(args.until.as_deref()?)?;
    (since >= until).then_some("--since must be before --until")
}

/// `vibe admin connect-oidc`.
#[derive(clap::Args)]
pub struct ConnectOidcArgs {
    /// With the setup credential: the installation's domain.
    #[arg(long, value_parser = domain)]
    pub domain: Option<String>,
    /// With the setup credential: how the installation is reached.
    #[command(flatten)]
    pub reach: Reach,
    /// The identity provider's issuer, https://... (http:// only on a
    /// loopback host).
    #[arg(long)]
    pub issuer: String,
    /// The platform's client id at the identity provider.
    #[arg(long)]
    pub client_id: String,
    /// A person to put on the administrators' list, by their email
    /// address (kept until they sign in when nobody has it yet); may be
    /// given several times.
    #[arg(long, value_name = "ADDRESS", value_parser = super::administrators::address)]
    pub administrator_email: Vec<Address>,
    /// A person to put on the administrators' list, by their user id; may
    /// be given several times.
    #[arg(long, value_name = "ID", value_parser = super::administrators::user_id)]
    pub administrator_user: Vec<UserId>,
    /// A Group to put on the administrators' list: its members are Platform
    /// administrators; may be given several times. None of the three is
    /// needed when the list has an entry already.
    #[arg(long, value_name = "GROUP", value_parser = super::administrators::group)]
    pub administrator_group: Vec<Group>,
    /// A Group of the platform to put on the administrators' list, by its
    /// name; may be given several times.
    #[arg(long, value_name = "NAME", value_parser = super::administrators::group)]
    pub administrator_platform_group: Vec<Group>,
    /// The ID token's claim that holds the person's Groups (groups without
    /// it).
    #[arg(long)]
    pub groups_claim: Option<String>,
    /// The scopes asked for, separated by spaces; openid is always asked.
    /// With --directory entra, User.Read is added when it is not there.
    #[arg(long)]
    pub scopes: Option<String>,
    /// Ask the company's directory for a person's Groups: entra (Microsoft
    /// Entra ID, with the person's own access token) or google (Google
    /// Workspace, with a service account's key).
    #[arg(long, value_name = "DIRECTORY", value_parser = directory_kind)]
    pub directory: Option<DirectoryKind>,
    /// With --directory entra: when-elsewhere (only for a person whose
    /// token says their Groups are elsewhere; without it) or always.
    #[arg(long, value_name = "WHEN", value_parser = directory_ask, requires = "directory")]
    pub directory_ask: Option<DirectoryAsk>,
    /// With --directory google: the service account's key file, read by
    /// the tool and sent in the request (never printed); at most 16 KiB.
    #[arg(
        long,
        value_name = "PATH",
        requires = "directory",
        required_if_eq("directory", "google")
    )]
    pub google_key_file: Option<std::path::PathBuf>,
    /// With --directory google: the address of an administrator the
    /// service account acts as (domain-wide delegation).
    #[arg(long, value_name = "ADDRESS", requires = "google_key_file")]
    pub google_subject: Option<String>,
    /// Where the directory is asked instead of the vendor's own address
    /// (https://..., http:// only on a loopback host).
    #[arg(long, value_name = "URL", requires = "directory")]
    pub directory_endpoint: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

/// `--directory`: one of the directories the platform asks.
fn directory_kind(text: &str) -> Result<DirectoryKind, Rejected> {
    DirectoryKind::of(text).ok_or(Rejected::Fixed(
        "the directory is entra or google: give one of those",
    ))
}

/// `--directory-ask`: when Microsoft Entra ID is asked.
fn directory_ask(text: &str) -> Result<DirectoryAsk, Rejected> {
    DirectoryAsk::of(text).ok_or(Rejected::Fixed(
        "--directory-ask is when-elsewhere or always: give one of those",
    ))
}

impl AdminArgs {
    pub(super) fn dispatch(self) -> std::process::ExitCode {
        match self.command {
            AdminCommand::ConnectOidc(args) => args.output.run(connect_oidc(&args)),
            AdminCommand::Applications(args) => args.output.run(applications(&args)),
            AdminCommand::Drift(page) => page.run(None),
            AdminCommand::Disable(args) => args.output.run(switch(&args, Switch::Disable)),
            AdminCommand::Restore(args) => args.output.run(restore(&args.application)),
            AdminCommand::Enable(args) => args.output.run(switch(&args, Switch::Enable)),
            AdminCommand::OperationLog(args) => args.output.run(operation_log(&args)),
            AdminCommand::Outbound(args) => args.dispatch(),
            AdminCommand::Secret(args) => args.dispatch(),
            AdminCommand::Limits(args) => args.dispatch(),
            AdminCommand::Retention(args) => args.dispatch(),
            AdminCommand::Resources(args) => args.output.run(resources(&args)),
            AdminCommand::Resource(args) => args.dispatch(),
            AdminCommand::Grant(args) => args.output.run(grant(&args)),
            AdminCommand::Revoke(args) => args.output.run(revoke(&args)),
            AdminCommand::Grants(args) => args.output.run(grants(&args)),
            AdminCommand::Administrators(args) => args.dispatch(),
            AdminCommand::Group(args) => args.dispatch(),
            AdminCommand::DirectoryGroups(args) => args.output.run(directory_groups(&args)),
        }
    }
}

impl ResourceArgs {
    fn dispatch(self) -> std::process::ExitCode {
        match self.command {
            ResourceCommand::Register(args) => args.output.run(register(&args)),
            ResourceCommand::Logins(args) => args.output.run(logins(&args)),
            ResourceCommand::Edit(args) => args.output.run(edit(&args)),
            ResourceCommand::Location(args) => args.output.run(location(&args)),
            ResourceCommand::Remove(args) => args.output.run(remove(&args)),
        }
    }
}

/// `vibe admin directory-groups`: `GET /v1/directory-groups`, each Group a
/// line of its name and its id (the id alone when the directory gave no
/// name); with `--json` the API's answer as it is.
async fn directory_groups(args: &DirectoryGroupsArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let target = ApiPath::DirectoryGroups
        .with_query(&DirectoryGroupsQuery {
            q: args.query.as_deref(),
        })
        .map_err(unwritten)?;
    let answer = get_signed_in(&kept, &target).await?;
    let answer: SeenList = shaped(kept.at(), answer)?;
    let mut words = String::new();
    if answer.groups.is_empty() {
        say!(
            words,
            "The directory has told the platform of no Group{} so far: a Group is seen when a person in it signs in.",
            if args.query.is_some() {
                " that holds this text"
            } else {
                ""
            }
        );
    }
    for group in &answer.groups {
        let mut line = match &group.display_name {
            Some(name) => format!(
                "{}  {}",
                Theirs::from(name.as_str()),
                Theirs::from(group.group.as_str())
            ),
            None => Theirs::from(group.group.as_str()).to_string(),
        };
        if let Some(email) = &group.email {
            put!(line, "  {}", Theirs::from(email.as_str()));
        }
        say!(words, "{line}");
    }
    if answer.more {
        say!(
            words,
            "and more: give --query with part of a Group's name, address or id to find it."
        );
    }
    Ok(Done::of(&answer, words)?)
}

/// The options of `pairs` given, as a command line takes them: ` --a b`.
fn options_of(pairs: &[(&str, Option<String>)]) -> String {
    let mut options = String::new();
    for (name, value) in pairs {
        if let Some(value) = value {
            put!(options, " --{name} {}", shell_word(value));
        }
    }
    options
}

/// `vibe admin applications`: one page of `GET /v1/admin/applications`.
async fn applications(args: &ApplicationsArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let asked = PageQuery {
        limit: args.limit,
        after: args.after.as_ref().map(ApplicationName::as_str),
    };
    let target = ApiPath::AdminApplications
        .with_query(&asked)
        .map_err(unwritten)?;
    let page = get_signed_in(&kept, &target).await?;
    let page: AdminApplicationsView<'static> = shaped(kept.at(), page)?;
    let mut words = String::new();
    if page.applications.is_empty() {
        // The name given, checked to be one an Application could have, so
        // nothing in it needs escaping; with it, also when the installation
        // has none at all.
        match &args.after {
            Some(after) => say!(words, "No Application comes after {after}."),
            None => say!(words, "The installation has no Application yet."),
        }
    }
    for application in &page.applications {
        application_block(&mut words, application, kept.at());
        words.push('\n');
    }
    if let Some(next) = &page.next {
        let more = [
            ("limit", args.limit.map(|n| n.to_string())),
            ("after", Some(next.to_string())),
        ];
        say!(
            words,
            "More Applications follow: vibe admin applications{}",
            Theirs::from(options_of(&more).as_str())
        );
    }
    Ok(Done::of(&page, words)?)
}

/// One Application of the list, in words: a block of lines.
fn application_block(
    words: &mut String,
    application: &AdminApplicationView<'_>,
    at: Installation<'_>,
) {
    say!(
        words,
        "{}  {}",
        Theirs::from(&*application.name),
        at.application_url(&application.address)
    );
    if let Some(disabled) = &application.disabled {
        say!(
            words,
            "  disabled since {} by {}",
            disabled.since.text(),
            Theirs::from(&*disabled.by)
        );
    }
    match application.serving_version {
        Some(number) => say!(words, "  serving Version {number}"),
        None => say!(words, "  no Version serves"),
    }
    match application
        .declared_access
        .as_ref()
        .filter(|declared| !declared.resources.is_empty())
    {
        Some(declared) => {
            let mut text = String::new();
            for (n, (name, resource)) in declared.resources.iter().enumerate() {
                if n > 0 {
                    text.push_str(", ");
                }
                put!(
                    text,
                    "{} ({}) {}",
                    Theirs::from(name.as_str()),
                    resource.kind.word(),
                    resource.access.word()
                );
            }
            if application.declared_more > 0 {
                put!(text, ", and {} more", application.declared_more);
            }
            say!(words, "  declares {text}");
        }
        None => say!(words, "  declares no Resource"),
    }
    let contributors: Vec<String> = application.contributors.iter().map(entry_words).collect();
    say!(words, "  Contributors: {}", contributors.join(", "));
    let shared = &application.shared_with;
    let (groups, people) = (shared.groups, shared.people);
    if shared.everyone {
        say!(words, "  shared with everyone");
    } else if groups == 0 && people == 0 {
        say!(words, "  shared with nobody");
    } else {
        say!(
            words,
            "  shared with {groups} {} and {people} {}",
            if groups == 1 { "Group" } else { "Groups" },
            if people == 1 { "person" } else { "people" }
        );
    }
    say!(
        words,
        "  {} requests by {} Users in the last 30 days",
        application.usage.requests,
        application.usage.users
    );
}

/// An entry of a list in words: a person by name and email when known,
/// and by id; a Group with its source; everyone.
fn entry_words(entry: &EntryView<'_>) -> String {
    let entry = &entry.holder;
    let text = |text: Option<&Cow<'_, str>>| text.map(|text| Theirs::from(&**text));
    if let Some(id) = entry.named.user.as_ref().map(|id| Theirs::from(&**id)) {
        let name = text(entry.name.as_ref().and_then(Option::as_ref));
        let email = text(entry.email.as_ref().and_then(Option::as_ref));
        return match (name, email) {
            (Some(name), Some(email)) => format!("{name} <{email}> ({id})"),
            (Some(name), None) => format!("{name} ({id})"),
            (None, Some(email)) => format!("<{email}> ({id})"),
            (None, None) => id.to_string(),
        };
    }
    if let Some(group) = entry.named.group.as_ref() {
        return format!(
            "group {}",
            super::group_words(
                group,
                entry.named.source,
                entry.display_name.as_ref().and_then(Option::as_deref)
            )
        );
    }
    "everyone".to_owned()
}

/// `vibe admin disable` ([`Switch::Disable`]) and `vibe admin enable`.
async fn switch(args: &SwitchArgs, switch: Switch) -> Result<Done, Ending> {
    let disable = switch == Switch::Disable;
    let kept = signed_in()?;
    let name = args.application.as_str();
    let path = if disable {
        ApiPath::Disable(name)
    } else {
        ApiPath::Enable(name)
    };
    let answer = call(&kept, Method::POST, &path.target(), None, &[StatusCode::OK])
        .await?
        .map_err(|reply| not_success(kept.at(), &reply))?;
    let answer: SwitchedView<'static> = shaped(kept.at(), answer)?;
    let SwitchedView {
        application,
        changed,
    } = &answer;
    let serving = application.serving_version;
    let address = kept.at().application_url(&application.address);
    let mut words = String::new();
    if disable {
        let (since, by) = match &application.disabled {
            Some(disabled) => (
                Theirs::from(&*disabled.since.text()),
                Theirs::from(&*disabled.by),
            ),
            None => (Theirs::from(""), Theirs::from("")),
        };
        if *changed {
            say!(
                words,
                "Disabled {name}: {address} answers every request that the Application is disabled, those that were in flight included, and none of its code runs."
            );
        } else {
            say!(
                words,
                "{name} was disabled already, since {since} by {by}: nothing changed."
            );
        }
        say!(words, "vibe admin enable {name} serves it again.");
    } else if !*changed {
        say!(words, "{name} was not disabled: nothing changed.");
    } else {
        match serving {
            Some(number) => say!(
                words,
                "Enabled {name}: it serves again at {address} as Version {number}."
            ),
            None => say!(
                words,
                "Enabled {name}: it has no Version serving, so nothing is at {address} until one is deployed."
            ),
        }
    }
    Ok(Done::of(
        &SwitchOutput {
            application: &args.application,
            address: &application.address,
            disabled: application.disabled.as_ref(),
            changed: *changed,
            serving_version: (!disable).then_some(serving),
        },
        words,
    )?)
}

/// `vibe admin operation-log`: one page of `GET /v1/operation-log`.
async fn operation_log(args: &OperationLogArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let filters = [
        (
            LogFilter::User.word(),
            args.user.as_ref().map(|name| name.as_str().to_owned()),
        ),
        (
            LogFilter::Application.word(),
            args.application
                .as_ref()
                .map(|name| name.as_str().to_owned()),
        ),
        (
            LogFilter::Resource.word(),
            args.resource.as_ref().map(|name| name.as_str().to_owned()),
        ),
        (LogFilter::Host.word(), args.host.clone()),
        (LogFilter::Outcome.word(), args.outcome.clone()),
        (LogFilter::Since.word(), args.since.clone()),
        (LogFilter::Until.word(), args.until.clone()),
    ];
    let [
        (_, user),
        (_, application),
        (_, resource),
        (_, host),
        (_, outcome),
        (_, since),
        (_, until),
    ] = filters.clone();
    let asked = Joined {
        first: LogParams {
            user,
            application,
            resource,
            host,
            outcome,
            since,
            until,
            before: args.before.map(|n| n.to_string()),
        },
        second: LimitQuery { limit: args.limit },
    };
    let target = ApiPath::OperationLog
        .with_query(&asked)
        .map_err(unwritten)?;
    let answer = get_signed_in(&kept, &target).await?;
    let page: EntriesView = shaped(kept.at(), &answer)?;
    let mut words = String::new();
    if page.entries.is_empty() {
        let given = options_of(&filters);
        if given.is_empty() {
            say!(words, "no entries match");
        } else {
            say!(
                words,
                "no entries match ({})",
                Theirs::from(given.trim_start())
            );
        }
    }
    for entry in &page.entries {
        entry_line(&mut words, entry);
    }
    if let Some(earlier) = page.earlier {
        let mut again: Vec<(&str, Option<String>)> = filters.to_vec();
        again.push((LogFilter::Limit.word(), args.limit.map(|n| n.to_string())));
        again.push((LogFilter::Before.word(), Some(earlier.to_string())));
        say!(
            words,
            "Older entries match: vibe admin operation-log{}",
            Theirs::from(options_of(&again).as_str())
        );
    }
    Ok(Done::passing(answer, words))
}

/// One entry in words: a line of what it records, its statement on the
/// next, indented.
fn entry_line(words: &mut String, entry: &LoggedEntry) {
    let or_dash = |value: Option<&str>| match value {
        Some(value) => Theirs::from(value).to_string(),
        None => "-".to_owned(),
    };
    let mut line = format!(
        "{} {} {} {}",
        entry.id,
        Theirs::from(entry.time.text().as_str()),
        entry.outcome.word(),
        or_dash(entry.user.as_deref()),
    );
    match (entry.application.as_deref(), entry.version) {
        (Some(application), Some(version)) => {
            put!(line, " {} Version {version}", Theirs::from(application));
        }
        (Some(application), None) => put!(line, " {}", Theirs::from(application)),
        (None, _) => line.push_str(" -"),
    }
    match entry.host.as_deref() {
        Some(host) => put!(line, " \u{2192} {}", Theirs::from(host)),
        None => match entry.resource.as_deref() {
            Some(resource) => put!(line, " {}", Theirs::from(resource)),
            None if entry.own_database => line.push_str(" own database"),
            None => line.push_str(" -"),
        },
    }
    put!(line, " {}", Theirs::from(entry.operation.as_str()));
    for (name, value) in [
        ("reason", entry.reason.as_deref()),
        ("error", entry.error.as_deref()),
    ] {
        if let Some(value) = value {
            put!(line, " {name} {}", Theirs::from(value));
        }
    }
    for (name, value) in [("rows", entry.rows), ("duration_ms", entry.duration_ms)] {
        if let Some(value) = value {
            put!(line, " {name} {value}");
        }
    }
    say!(words, "{line}");
    if let Some(statement) = entry.statement.as_deref() {
        say!(words, "    {}", Theirs::from(statement));
    }
}

/// What `PUT /v1/oidc` is sent: the identity provider's issuer, the client
/// and its secret, and what the platform reads of the tokens. The secret is
/// in these bytes once, in the one request, and is never printed or kept.
#[derive(Serialize)]
struct OidcBody<'a> {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    administrators: Vec<EntryBody>,
    client_id: &'a str,
    #[serde(serialize_with = "crate::hidden::store")]
    client_secret: &'a HiddenText,
    #[serde(skip_serializing_if = "Option::is_none")]
    groups_claim: Option<&'a str>,
    issuer: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    scopes: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    directory: Option<DirectoryOut<'a>>,
}

/// `directory` of `PUT /v1/oidc` as the tool sends it: the key's file as
/// its JSON, in these bytes once.
#[derive(Serialize)]
struct DirectoryOut<'a> {
    kind: DirectoryKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    ask: Option<DirectoryAsk>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "crate::hidden::store_json"
    )]
    key: Option<&'a HiddenText>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<&'a str>,
}

/// The scopes `PUT /v1/oidc` is sent: as given (none: the platform's own),
/// with `User.Read` added once for Microsoft Entra ID.
fn scopes_with_directory(args: &ConnectOidcArgs) -> Option<Cow<'_, str>> {
    let given = args.scopes.as_deref();
    if args.directory != Some(DirectoryKind::Entra) {
        return given.map(Cow::Borrowed);
    }
    let scopes = given.unwrap_or(crate::oidc::settings::DEFAULT_SCOPES);
    if scopes
        .split_ascii_whitespace()
        .any(|scope| scope == USER_READ)
    {
        Some(Cow::Borrowed(scopes))
    } else {
        Some(Cow::Owned(format!("{} {USER_READ}", scopes.trim_end())))
    }
}

/// The scope Microsoft Graph's `/me` needs.
const USER_READ: &str = "User.Read";

/// The service account's key file, read whole and held hidden: the file
/// missing, unreadable, over [`MAX_KEY_BYTES`] or no UTF-8 text is exit
/// code 1, before anything is sent.
fn read_key_file(path: &std::path::Path) -> Result<HiddenText, Ending> {
    use std::io::Read;
    let cannot = |why: &str| {
        Ending::new(
            Exit::Failed,
            "key-file",
            format!(
                "the key file {} {why}: give the service account's JSON key file Google made, then run the command again",
                Theirs::from(path.to_string_lossy().as_ref())
            ),
        )
    };
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    let limit = u64::try_from(MAX_KEY_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    std::fs::File::open(path)
        .and_then(|file| file.take(limit).read_to_end(&mut bytes))
        .map_err(|_| cannot("cannot be read"))?;
    if bytes.len() > MAX_KEY_BYTES {
        return Err(cannot("is larger than 16 KiB"));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| cannot("is not text"))?;
    if crate::open::read_str::<serde::de::IgnoredAny>(text).is_err() {
        return Err(cannot("is not JSON"));
    }
    Ok(HiddenText::new(text.to_owned()))
}

/// What the words of `connect-oidc` take of the connection the API answers:
/// each member as text, empty when it is anything else.
#[derive(Default, Deserialize)]
struct Connected {
    #[serde(default, deserialize_with = "lenient")]
    client_id: String,
    #[serde(default, deserialize_with = "lenient")]
    connected_at: String,
    #[serde(default, deserialize_with = "lenient")]
    connected_by: String,
    #[serde(default, deserialize_with = "lenient")]
    groups_claim: String,
    #[serde(default, deserialize_with = "lenient")]
    issuer: String,
    #[serde(default, deserialize_with = "lenient_texts")]
    scopes: Vec<String>,
}

/// What the words of `connect-oidc` take of the connection's `directory`.
#[derive(Deserialize)]
struct ConnectedDirectory {
    #[serde(default)]
    directory: Option<DirectoryView>,
}

/// A list of texts: the texts of a list, whatever else it holds.
fn lenient_texts<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    Ok(Open::deserialize(deserializer)?
        .to::<Vec<Open>>()
        .unwrap_or_default()
        .iter()
        .filter_map(|item| item.to::<String>().ok())
        .collect())
}

async fn connect_oidc(args: &ConnectOidcArgs) -> Result<Done, Ending> {
    let Some(client_secret) = secret_variable(crate::config::Secret::OidcClientSecret)? else {
        return Err(Ending::new(
            Exit::Usage,
            "usage",
            format!(
                "{CLIENT_SECRET_VARIABLE} is not set: put the client secret the identity provider gave the platform in it (never on the command line), then run the command again"
            ),
        ));
    };
    let key = match &args.google_key_file {
        Some(path) => Some(read_key_file(path)?),
        None => None,
    };
    let scopes = scopes_with_directory(args);
    // The body that carries the client secret is bytes sent once, in the
    // one request below; it is never printed or kept.
    let body = OidcBody {
        administrators: args
            .administrator_email
            .iter()
            .map(|address| EntryBody::Email(address.as_str().to_owned()))
            .chain(
                args.administrator_user
                    .iter()
                    .map(|id| EntryBody::User(id.as_str().to_owned())),
            )
            .chain(
                args.administrator_group
                    .iter()
                    .map(|group| EntryBody::Group(group.as_str().to_owned())),
            )
            .chain(
                args.administrator_platform_group
                    .iter()
                    .map(|group| EntryBody::platform_group(group.as_str())),
            )
            .collect(),
        client_id: &args.client_id,
        client_secret: &client_secret,
        groups_claim: args.groups_claim.as_deref(),
        issuer: &args.issuer,
        scopes: scopes.as_deref(),
        directory: args.directory.map(|kind| DirectoryOut {
            kind,
            ask: args.directory_ask,
            key: key.as_ref(),
            subject: args.google_subject.as_deref(),
            endpoint: args.directory_endpoint.as_deref(),
        }),
    };
    let body = Bytes::from(serde_json::to_vec(&body).map_err(|_| {
        Ending::new(
            Exit::Failed,
            "unexpected",
            "the body could not be written".to_owned(),
        )
    })?);
    drop(client_secret);
    drop(key);
    // The setup credential is a Secret from the moment it is read; a value
    // that cannot be one is said so, never shown.
    // What is kept, when the command goes with the tool's own credential:
    // it outlives the match, which lends where it is reached.
    let kept;
    let reply = match secret_variable(crate::config::Secret::SetupCredential)?
        .map(Secret::from_hidden)
    {
        Some(setup) => {
            let Some(domain) = &args.domain else {
                return Err(Ending::new(
                    Exit::Usage,
                    "usage",
                    format!(
                        "with {SETUP_VARIABLE}, --domain says where the installation is (with --port and --resolve, or --connect for one on this machine): give it, then run the command again"
                    ),
                ));
            };
            let setup = setup.ok_or_else(|| {
                Ending::new(
                    Exit::Usage,
                    "usage",
                    format!(
                        "{SETUP_VARIABLE} does not hold a setup credential (vmsc_...): put the one `vibe setup` printed in it, then run the command again"
                    ),
                )
            })?;
            let at = Installation {
                domain,
                route: args.reach.route(),
            };
            let reply = client::send(
                &at,
                Method::PUT,
                &ApiPath::Oidc.target(),
                Sign::Credential(&setup),
                Some(body),
            )
            .await
            .map_err(|f| failed(at, f))?;
            if reply.status == StatusCode::UNAUTHORIZED {
                return Err(Ending::new(
                    Exit::Refused,
                    "setup-credential-refused",
                    format!(
                        "the installation at {at} ({domain}) refused the setup credential: it is used up, replaced by a later one or expired. Run `vibe setup` again beside the platform database, put the new one in {SETUP_VARIABLE}, then run this command again"
                    ),
                ));
            }
            (reply, at)
        }
        None => {
            if args.domain.is_some() || args.reach.given() {
                return Err(Ending::new(
                    Exit::Usage,
                    "usage",
                    format!(
                        "--domain, --port, --resolve and --connect go with the setup credential ({SETUP_VARIABLE}) only: signed in, the command goes to the installation the tool is signed in to. Leave them out, or set {SETUP_VARIABLE}"
                    ),
                ));
            }
            let place =
                Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
            kept = read_kept(&place)?;
            let reply = client::send(
                &kept.at(),
                Method::PUT,
                &ApiPath::Oidc.target(),
                Sign::Credential(&kept.credential),
                Some(body),
            )
            .await
            .map_err(|f| failed(kept.at(), f))?;
            if reply.status == StatusCode::UNAUTHORIZED {
                return Err(sign_in_expired(&kept));
            }
            (reply, kept.at())
        }
    };
    let (reply, at) = reply;
    if reply.status != StatusCode::OK {
        return Err(not_success(at, &reply));
    }
    let connection = json_of(at, reply.json)?;
    // Read as far as the words need: a member that is not text is none.
    let read = connection.to_object::<Connected>().unwrap_or_default();
    let text_of = |text: &str| Theirs::from(text);
    let scopes: Vec<Theirs> = read
        .scopes
        .iter()
        .map(|s| Theirs::from(s.as_str()))
        .collect();
    let mut text = String::new();
    say!(
        text,
        "OIDC is connected: issuer {}, client id {}.",
        text_of(&read.issuer),
        text_of(&read.client_id)
    );
    say!(
        text,
        "Groups are read from the claim {}; the scopes asked are {}.",
        text_of(&read.groups_claim),
        super::listed(&scopes, " ")
    );
    say!(
        text,
        "Connected at {} by {}.",
        text_of(&read.connected_at),
        text_of(&read.connected_by)
    );
    // Where Groups are also asked, read as far as the words need.
    let asked = connection
        .to_object::<ConnectedDirectory>()
        .ok()
        .and_then(|read| read.directory);
    match asked {
        Some(DirectoryView::Entra { ask }) => say!(
            text,
            "Microsoft Entra ID is asked for a person's Groups ({}), with the person's own access token.",
            match ask {
                DirectoryAsk::WhenElsewhere => "when their token says they are elsewhere",
                DirectoryAsk::Always => "at every sign-in and renewal",
            }
        ),
        Some(DirectoryView::Google {
            client_email,
            key_id,
            subject,
        }) => {
            say!(
                text,
                "Google Workspace is asked for a person's Groups with the key {} of {}.",
                Theirs::from(key_id.as_str()),
                Theirs::from(client_email.as_str())
            );
            if let Some(subject) = subject {
                say!(text, "It acts as {}.", Theirs::from(subject.as_str()));
            }
        }
        None => {}
    }
    // The list as it is after, read as far as the words need.
    let listed = connection
        .to_object::<super::administrators::Listed>()
        .unwrap_or_default();
    say!(text, "The administrators' list:");
    for entry in &listed.administrators {
        say!(text, "  {}", super::administrators::entry_line(entry));
    }
    Ok(Done::passing(connection, text))
}

/// `--kind`: the two kinds of Resource. A function, not `clap::ValueEnum`:
/// that would put clap's own refusal words and a possible-values list into
/// the help, and the refusal here is the tool's sentence (exit code 2 either
/// way).
fn kind(text: &str) -> Result<ResourceKind, Rejected> {
    ResourceKind::of(text).ok_or(Rejected::Fixed(
        "a Resource's kind is `postgres` or `storage`",
    ))
}

/// `--access`: one of the three Access levels, as written.
fn access_level(text: &str) -> Result<AccessLevel, Rejected> {
    AccessLevel::of(text).ok_or(Rejected::Fixed(
        "access is not one of structure, read and write: give one of those",
    ))
}

/// `--directory`: an absolute path, as a storage registration needs.
fn absolute_path(text: &str) -> Result<String, Rejected> {
    if std::path::Path::new(text).is_absolute() {
        Ok(text.to_owned())
    } else {
        Err(Rejected::Fixed("--directory is an absolute path"))
    }
}

/// A password of the environment: set and not empty, else exit code 2
/// naming the variable and never a value.
fn password(login: Login) -> Result<crate::hidden::HiddenText, Ending> {
    match crate::config::secret(crate::config::Secret::Password(login)) {
        Ok(Some(password)) => Ok(password),
        Ok(None) => Err(Ending::new(
            Exit::Usage,
            "usage",
            format!(
                "a login is given without its password: put it in {}, then run the command again",
                login.variable()
            ),
        )),
        Err(_) => Err(Ending::new(
            Exit::Usage,
            "usage",
            format!(
                "{} does not hold UTF-8: put the login's password in it as text, then run the command again",
                login.variable()
            ),
        )),
    }
}

/// One login of a body: its role, and its password from its variable.
fn login_of(role: &Option<String>, login: Login) -> Result<Option<LoginBody>, Ending> {
    match role {
        None => Ok(None),
        // Copied: the role is written once, into one request's body.
        Some(role) => Ok(Some(LoginBody {
            role: role.clone(),
            password: password(login)?,
        })),
    }
}

/// A signed-in request with a JSON body; its answer must be `200` or `201`,
/// and is read as `T`.
pub(super) async fn send_signed_in<T: for<'de> Deserialize<'de>>(
    kept: &Kept,
    method: Method,
    path: &ApiTarget,
    body: &impl Serialize,
) -> Result<T, Ending> {
    let bytes = Bytes::from(serde_json::to_vec(body).map_err(|_| {
        Ending::new(
            Exit::Failed,
            "unexpected-answer",
            "the request could not be written: run the command again".to_owned(),
        )
    })?);
    let answer = call(
        kept,
        method,
        path,
        Some(bytes),
        &[StatusCode::OK, StatusCode::CREATED],
    )
    .await?
    .map_err(|reply| reply_ending(kept, &reply))?;
    shaped(kept.at(), answer)
}

/// A refusal of the installation: `login-failed` in words, one line for
/// each login that failed, and the API's answer as it is with `--json`;
/// every other as the tool says them everywhere.
fn reply_ending(kept: &Kept, reply: &client::Reply) -> Ending {
    let (Some(body), Some(refusal)) = (reply.json.clone(), refusal(reply)) else {
        return not_success(kept.at(), reply);
    };
    if !refusal.is(RefusalReason::LoginFailed) {
        return not_success(kept.at(), reply);
    }
    let mut text = String::new();
    if let Extras::LoginFailed(LoginFailed { failed }) = &refusal.extras {
        for failure in failed {
            say!(
                text,
                "the {} login failed: {}",
                Theirs::from(failure.login.as_str()),
                Theirs::from(failure.why.as_str())
            );
        }
    }
    text.push_str(
        "Look at the role and its password at the shared database, and at the host and port; then run the command again.\n",
    );
    // An answer that names no message is told in these words.
    let message = if refusal.message.is_empty() {
        "a login of the Resource cannot be used"
    } else {
        refusal.message.as_str()
    };
    Ending::detailed(
        Exit::Refused,
        RefusalReason::LoginFailed.word(),
        message,
        Done::passing(body, text),
    )
}

/// `vibe admin resources [<name>]`.
async fn resources(args: &ResourcesArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let mut words = String::new();
    match &args.name {
        Some(name) => {
            let page =
                get_signed_in(&kept, &ApiPath::AdminResource(name.as_str()).target()).await?;
            let view: AdminResourceView = shaped(kept.at(), page)?;
            resource_block(&mut words, &view);
            Ok(Done::of(&view, words)?)
        }
        None => {
            let asked = PageQuery {
                limit: args.limit,
                after: args.after.as_ref().map(ResourceName::as_str),
            };
            let target = ApiPath::AdminResources
                .with_query(&asked)
                .map_err(unwritten)?;
            let page = get_signed_in(&kept, &target).await?;
            let page: AdminResourcesView = shaped(kept.at(), page)?;
            if page.resources.is_empty() {
                match &args.after {
                    Some(after) => say!(words, "No Resource comes after {after}."),
                    None => say!(
                        words,
                        "No Resource is registered on the installation yet. A Platform administrator registers them: vibe admin resource register <name> ..."
                    ),
                }
            }
            for resource in &page.resources {
                resource_block(&mut words, resource);
                words.push('\n');
            }
            if let Some(next) = &page.next {
                say!(
                    words,
                    "More Resources follow: vibe admin resources --after {}",
                    shell_word(next.as_str())
                );
            }
            Ok(Done::of(&page, words)?)
        }
    }
}

/// One Resource in words: its face, its logins, whether it is served, its
/// place and its Grants. Nothing of a login's value.
fn resource_block(words: &mut String, resource: &AdminResourceView) {
    say!(
        words,
        "{} ({})",
        Theirs::from(resource.name.as_str()),
        resource.kind.word()
    );
    if !resource.description.is_empty() {
        say!(words, "  {}", Theirs::from(resource.description.as_str()));
    }
    say!(words, "  Owner: {}", Theirs::from(resource.owner.as_str()));
    say!(
        words,
        "  For access, ask: {}",
        Theirs::from(resource.contact.as_str())
    );
    if let Some(logins) = &resource.logins {
        let mut held: Vec<&str> = Vec::new();
        for (has, shown) in [
            (logins.read, AccessLevel::Read.word()),
            (logins.write, AccessLevel::Write.word()),
            (logins.structure, AccessLevel::Structure.word()),
        ] {
            if has {
                held.push(shown);
            }
        }
        say!(words, "  logins: {}", held.join(", "));
    }
    if let Some(location) = &resource.location {
        say!(
            words,
            "  location: {}",
            Theirs::from(location.directory.as_str())
        );
    }
    if !resource.usable {
        let problem = resource.problem.as_deref().unwrap_or("unknown");
        say!(words, "  not usable: {problem}");
        let remedy = match NotServed::of(problem) {
            Some(NotServed::NoSecretKey) => {
                "start the program with VIBE_SECRET_KEY, then it is served".to_owned()
            }
            Some(NotServed::DoesNotOpen | NotServed::NotSealed) => {
                "supply its logins again with vibe admin resource logins".to_owned()
            }
            None => "look at its directory: the problem is the directory's, and a Platform administrator fixes it there".to_owned(),
        };
        say!(words, "  what to do: {remedy}");
    }
    if resource.grants.is_empty() {
        say!(
            words,
            "  no Group, person or address holds a Grant, nor everyone"
        );
    } else {
        for grant in &resource.grants {
            say!(
                words,
                "  {}  {}",
                holder_marked(&grant.holder),
                grant.access.word()
            );
        }
        if resource.grants_more > 0 {
            say!(words, "  and {} more", resource.grants_more);
        }
    }
}

/// Where a registered Resource is, by its kind, as clap let it through:
/// `required_if_eq` and `conflicts_with` on [`RegisterArgs`] hold that each
/// kind has its own flags and none of the other's.
enum Placement<'a> {
    Database {
        host: &'a str,
        port: u16,
        database: &'a str,
        read_role: &'a str,
    },
    Directory {
        directory: &'a str,
    },
}

/// A registration clap should not have passed: a bug, not a usage error.
#[derive(Debug, thiserror::Error)]
#[error(
    "the command line passed a {kind} registration without {flag}: that is a defect of the tool"
)]
struct NotHeldByClap {
    kind: &'static str,
    flag: &'static str,
}

impl<'a> TryFrom<&'a RegisterArgs> for Placement<'a> {
    type Error = NotHeldByClap;

    fn try_from(args: &'a RegisterArgs) -> Result<Self, NotHeldByClap> {
        let missing = |kind, flag| NotHeldByClap { kind, flag };
        match args.kind {
            ResourceKind::Postgres => Ok(Self::Database {
                host: args.host.as_deref().ok_or(missing("postgres", "--host"))?,
                port: args.port.ok_or(missing("postgres", "--port"))?,
                database: args
                    .database
                    .as_deref()
                    .ok_or(missing("postgres", "--database"))?,
                read_role: args
                    .read_role
                    .as_deref()
                    .ok_or(missing("postgres", "--read-role"))?,
            }),
            ResourceKind::Storage => Ok(Self::Directory {
                directory: args
                    .directory
                    .as_deref()
                    .ok_or(missing("storage", "--directory"))?,
            }),
        }
    }
}

/// `vibe admin resource register`.
async fn register(args: &RegisterArgs) -> Result<Done, Ending> {
    let kind = args.kind;
    // Copied: each text is written once, into one request's body.
    let mut body = RegisterBody {
        name: args.name.as_str().to_owned(),
        kind,
        description: args.description.clone(),
        owner: args.owner.clone(),
        contact: args.contact.clone(),
        connection: None,
        location: None,
    };
    // Which flags go with which kind is clap's (`required_if_eq` and
    // `conflicts_with` on `RegisterArgs`); `Placement` is the typed value
    // of what clap let through.
    match Placement::try_from(args)
        .map_err(|impossible| Ending::new(Exit::Failed, "unexpected", impossible.to_string()))?
    {
        Placement::Database {
            host,
            port,
            database,
            read_role,
        } => {
            body.connection = Some(ConnectionBody {
                // Copied: each text is written once, into one request's body.
                host: host.to_owned(),
                port,
                database: database.to_owned(),
                read: LoginBody {
                    role: read_role.to_owned(),
                    password: password(Login::Read)?,
                },
                write: login_of(&args.write_role, Login::Write)?,
                structure: login_of(&args.structure_role, Login::Structure)?,
            });
        }
        Placement::Directory { directory } => {
            body.location = Some(LocationBody {
                backend: Backend::Directory,
                directory: directory.to_owned(),
            });
        }
    }
    let kept = signed_in()?;
    let answer: RegisteredView<'static> =
        send_signed_in(&kept, Method::POST, &ApiPath::Resources.target(), &body).await?;
    let name = Theirs::from(&*answer.resource.name);
    let mut words = String::new();
    say!(words, "Registered {name}. Every login connected.");
    say_warnings(&mut words, &answer.warnings);
    say!(
        words,
        "No Group has access until a Platform administrator gives a Grant: vibe admin grant {name} --group <group> --access <level>."
    );
    Ok(Done::of(&answer, words)?)
}

/// The warnings of a registration or a replacement, one line each.
fn say_warnings(words: &mut String, warnings: &[Warning]) {
    for warning in warnings {
        let login = warning.login.word();
        let evidence = warning
            .evidence
            .iter()
            .flatten()
            .map(|kind| kind.word())
            .collect::<Vec<_>>()
            .join(", ");
        let said = match warning.reason {
            WarningReason::ReadLoginCanWrite => format!(
                "the {login} login can write ({evidence}): query still runs in a read-only transaction, and a login that cannot write is what the platform asks for"
            ),
            WarningReason::LoginSeesNoTable => format!(
                "the {login} login holds a privilege on no table: nothing is listed in a pull"
            ),
            WarningReason::StructureLoginCanRead => format!(
                "the {login} login can read rows ({evidence}): it is there so that pulls never use a login that can read rows"
            ),
            WarningReason::ProbeIncomplete => format!(
                "the probe of the {login} login did not finish: the login connected, and its warning is not known until the next change of the logins"
            ),
        };
        say!(
            words,
            "warning: {said}. {}",
            Theirs::from(&*warning.message)
        );
    }
}

/// `vibe admin resource logins`.
async fn logins(args: &LoginsArgs) -> Result<Done, Ending> {
    let body = LoginsBody {
        host: args.host.clone(),
        port: args.port,
        database: args.database.clone(),
        read: login_of(&args.read_role, Login::Read)?,
        // `--no-write` drops the login: written null.
        write: if args.no_write {
            Some(None)
        } else {
            login_of(&args.write_role, Login::Write)?.map(Some)
        },
        structure: if args.no_structure {
            Some(None)
        } else {
            login_of(&args.structure_role, Login::Structure)?.map(Some)
        },
    };
    if body.host.is_none()
        && body.port.is_none()
        && body.database.is_none()
        && body.read.is_none()
        && body.write.is_none()
        && body.structure.is_none()
    {
        return Err(Ending::new(
            Exit::Usage,
            "usage",
            "a replacement gives at least one member: --host, --port, --database, --read-role, --write-role, --no-write, --structure-role or --no-structure".to_owned(),
        ));
    }
    let kept = signed_in()?;
    let path = ApiPath::AdminResource(args.name.as_str()).target();
    let before = get_signed_in(&kept, &path)
        .await
        .ok()
        .and_then(|page| page.to::<AdminResourceView>().ok());
    let was_not_served = before.map(|view| view.usable) != Some(true);
    let answer: AdminChangedView = send_signed_in(
        &kept,
        Method::PUT,
        &ApiPath::Connection(args.name.as_str()).target(),
        &body,
    )
    .await?;
    let mut words = String::new();
    say_warnings(&mut words, &answer.warnings);
    say!(
        words,
        "The new logins hold from the next operation on, in every Application; no Application is deployed again."
    );
    if was_not_served && answer.resource.usable {
        say!(words, "The Resource is served now.");
    }
    Ok(Done::of(&answer, words)?)
}

/// `vibe admin resource edit`.
async fn edit(args: &EditArgs) -> Result<Done, Ending> {
    let body = PatchBody {
        description: args.description.clone(),
        owner: args.owner.clone(),
        contact: args.contact.clone(),
    };
    if body.description.is_none() && body.owner.is_none() && body.contact.is_none() {
        return Err(Ending::new(
            Exit::Usage,
            "usage",
            "an edit gives at least one of --description, --owner or --contact".to_owned(),
        ));
    }
    let kept = signed_in()?;
    let answer: AdminResourceView = send_signed_in(
        &kept,
        Method::PATCH,
        &ApiPath::Resource(args.name.as_str()).target(),
        &body,
    )
    .await?;
    let mut changed: Vec<&str> = Vec::new();
    if args.description.is_some() {
        changed.push("description");
    }
    if args.owner.is_some() {
        changed.push("owner");
    }
    if args.contact.is_some() {
        changed.push("contact");
    }
    let mut words = String::new();
    say!(
        words,
        "{}: {} changed.",
        Theirs::from(answer.name.as_str()),
        changed.join(", ")
    );
    Ok(Done::of(&answer, words)?)
}

/// `vibe admin resource location`.
async fn location(args: &LocationArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let answer: LocationChangedView<'static> = send_signed_in(
        &kept,
        Method::PUT,
        &ApiPath::Location(args.name.as_str()).target(),
        &LocationBody {
            backend: Backend::Directory,
            directory: args.directory.clone(),
        },
    )
    .await?;
    let directory = Theirs::from(answer.location.directory.as_str());
    let resource = Theirs::from(&*answer.resource);
    let mut words = String::new();
    if answer.changed {
        say!(
            words,
            "{resource}: its location is now {directory}; its files were not moved, and the old directory's files stay where they are."
        );
    } else {
        say!(
            words,
            "{resource}: it is already on {directory}; nothing was changed, and its files stay where they are."
        );
    }
    Ok(Done::of(&answer, words)?)
}

/// `vibe admin resource remove`.
async fn remove(args: &RemoveArgs) -> Result<Done, Ending> {
    if args.yes != 1 {
        return Err(Ending::new(
            Exit::Usage,
            "usage",
            "remove needs --yes: it removes the Resource and its Grants, and nothing can undo it"
                .to_owned(),
        ));
    }
    let kept = signed_in()?;
    // The request has no body: it is sent as JSON `null`, as it was.
    let answer: RemoveView<'static> = send_signed_in(
        &kept,
        Method::DELETE,
        &ApiPath::Resource(args.name.as_str()).target(),
        &(),
    )
    .await?;
    let name = Theirs::from(&*answer.name);
    let grants = answer.grants_removed;
    let mut words = String::new();
    say!(
        words,
        "{name} removed; {grants} {} went with it.",
        if grants == 1 { "Grant" } else { "Grants" }
    );
    for entry in &answer.declared_by {
        say!(
            words,
            "  {} (Version {}, declared at {}) is stopped: operations on {name} are refused, and nothing is deployed again.",
            Theirs::from(entry.application.as_str()),
            entry.version,
            entry.access.word()
        );
    }
    if answer.declared_by_more > 0 {
        say!(
            words,
            "  and {} more Applications declare it and are stopped.",
            answer.declared_by_more
        );
    }
    if answer.kind == ResourceKind::Storage {
        match answer.directory_cleaned {
            Some(true) => say!(
                words,
                "  Its files were not touched; the directory's `.vibe-resource` and an empty `.vibe-staging/` were removed."
            ),
            Some(false) => say!(
                words,
                "  Its files were not touched; `.vibe-resource` and an empty `.vibe-staging/` were left where they were, so another name sees the directory in use until `.vibe-resource` is removed by hand."
            ),
            None => {}
        }
    }
    Ok(Done::of(&answer, words)?)
}

/// What `vibe admin grant` does after the API asked for a confirmation of
/// `write` to everyone.
enum Confirming {
    /// Standard input and standard error are a terminal: ask the person.
    Ask,
    /// They are not: ask nothing, and say where a person confirms it.
    SayWhere,
}

impl Confirming {
    /// Whether a person can be asked here: standard input and standard
    /// error both a terminal.
    fn here() -> Self {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
            Self::Ask
        } else {
            Self::SayWhere
        }
    }
}

/// What the person typed, read: the Resource's name exactly, or anything
/// else (the input's end too).
enum Typed {
    /// Send the Grant with the name as `confirm`.
    Send,
    /// Send nothing.
    Refuse,
}

/// The longest the tool waits for a person to type the name (chosen by the
/// agent): then nothing is sent, as at the input's end.
const TYPING_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// Reads one line of standard input, off the async workers (the read
/// blocks), within [`TYPING_WAIT`]; the line end dropped and nothing else.
/// `None` at the input's end, on a read that failed, or past the wait.
async fn line_typed() -> Option<String> {
    let mut reading = tokio::task::JoinSet::new();
    #[expect(
        clippy::disallowed_methods,
        reason = "owner: line_typed reading set; bound: one stdin read at a time, timeout ends command"
    )]
    let _worker = reading.spawn_blocking(|| {
        let mut line = String::new();
        match std::io::BufRead::read_line(&mut std::io::stdin().lock(), &mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line),
        }
    });
    let read = tokio::time::timeout(TYPING_WAIT, reading.join_next()).await;
    let mut line = read.ok().flatten().and_then(Result::ok).flatten()?;
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Some(line)
}

/// `vibe admin grant <resource> (--group | --user | --email | --everyone)
/// --access <level>`. Sent without `confirm`; when the API asks for the
/// confirmation of `write` to everyone, a person at a terminal is asked for
/// the Resource's name, and anywhere else the tool says where it is given.
async fn grant(args: &GrantArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let resource = args.resource.as_str();
    let target = ApiPath::Access(resource).target();
    let holder = args.holder.asked();
    let first = call(
        &kept,
        Method::POST,
        &target,
        Some(json_body(&holder.body(args.access, None))?),
        &[StatusCode::OK],
    )
    .await?;
    let answer: GrantSet<'static> = match first {
        Ok(answer) => shaped(kept.at(), answer)?,
        Err(reply) => {
            let Some(asked) = confirmation_asked(&reply) else {
                return Err(reply_ending(&kept, &reply));
            };
            let typed = match Confirming::here() {
                Confirming::SayWhere => return Err(confirm_elsewhere(&kept, &reply, &asked)),
                Confirming::Ask => ask_the_name(&asked, &args.resource).await,
            };
            match typed {
                Typed::Refuse => {
                    return Err(Ending::new(
                        Exit::Refused,
                        RefusalReason::ConfirmationNeeded.word(),
                        format!(
                            "what was typed is not the Resource's name {resource}: nothing was sent, and nothing was changed"
                        ),
                    ));
                }
                Typed::Send => {
                    send_signed_in(
                        &kept,
                        Method::POST,
                        &target,
                        &holder.body(args.access, Some(resource)),
                    )
                    .await?
                }
            }
        }
    };
    let resource = Theirs::from(answer.resource.as_str());
    let holder = holder_words(&answer.holder);
    let access = answer.access.word();
    let mut words = String::new();
    match (answer.changed, answer.was) {
        (true, Some(was)) => say!(
            words,
            "{holder} held {} on {resource} and holds {access} from now on, in every Application.",
            was.word()
        ),
        (true, None) => say!(
            words,
            "{holder} holds {access} on {resource} from now on, in every Application."
        ),
        _ => say!(
            words,
            "{holder} already held {access} on {resource}: nothing changed."
        ),
    }
    if answer.holder.named.pending == Some(true) {
        say!(
            words,
            "Nobody holds it until then: the person holds it from their first sign-in with that address."
        );
    }
    if answer.holder.named.everyone == Some(true) {
        say!(words, "Every person who can sign in holds it.");
    }
    Ok(Done::of(&answer, words)?)
}

/// `body` as the bytes of a request.
fn json_body(body: &impl Serialize) -> Result<Bytes, Ending> {
    Ok(Bytes::from(serde_json::to_vec(body).map_err(|_| {
        Ending::new(
            Exit::Failed,
            "unexpected-answer",
            "the request could not be written: run the command again".to_owned(),
        )
    })?))
}

/// What a `confirmation-needed` said: its message, and the members beside
/// it. `None` for any other answer.
fn confirmation_asked(reply: &client::Reply) -> Option<Asked> {
    let refused = refusal(reply)?;
    if !refused.is(RefusalReason::ConfirmationNeeded) {
        return None;
    }
    let Extras::Confirmation(confirmation) = refused.extras else {
        return None;
    };
    Some(Asked {
        message: refused.message,
        page: confirmation.page,
    })
}

/// The API's `confirmation-needed`, read.
struct Asked {
    message: String,
    page: String,
}

/// The API's `confirmation-needed` where no person can be asked: exit code
/// `3`, the API's refusal as it came with `--json`, and in words where a
/// person confirms it.
fn confirm_elsewhere(kept: &Kept, reply: &client::Reply, asked: &Asked) -> Ending {
    let mut ending = not_success(kept.at(), reply);
    let text = format!(
        "{}\nThis Grant is confirmed by a person: at a terminal, with this same command, or on the Dashboard's page {}. Nothing was changed.\n",
        Theirs::from(asked.message.as_str()),
        Theirs::from(asked.page.as_str())
    );
    if let Some(json) = &reply.json {
        ending.detail = Some(Box::new(Done::passing(json.clone(), text)));
    }
    ending
}

/// Writes to standard error what `write` to everyone means (the API's
/// message) and asks for the Resource's name; reads one line.
async fn ask_the_name(asked: &Asked, resource: &ResourceName) -> Typed {
    super::say_on_stderr(&Theirs::from(asked.message.as_str()).to_string());
    super::say_on_stderr(&format!(
        "Type the Resource's name ({resource}) to give everyone write access, or anything else to give nothing:"
    ));
    match line_typed().await {
        Some(line) if line == resource.as_str() => Typed::Send,
        _ => Typed::Refuse,
    }
}

/// `vibe admin revoke <resource> (--group | --user | --email |
/// --everyone)`: a Group by the path, as before; any holder by the query.
async fn revoke(args: &RevokeArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let holder = args.holder.asked();
    let target = match holder {
        HolderAsked::Group(group) => ApiPath::GroupAccess {
            resource: args.resource.as_str(),
            group: group.as_str(),
        }
        .target(),
        other => ApiPath::Access(args.resource.as_str())
            .with_query(&other.query())
            .map_err(unwritten)?,
    };
    let answer: GrantRevoked<'static> = send_signed_in(&kept, Method::DELETE, &target, &()).await?;
    let resource = Theirs::from(&*answer.resource);
    let holder = holder_words(&answer.holder);
    let mut words = String::new();
    match (answer.changed, answer.was) {
        (true, was) => say!(
            words,
            "{holder} no longer holds a Grant on {resource}: it held {}. This holds from now on in every Application; vibe admin grant gives it again.",
            was.map_or("", AccessLevel::word)
        ),
        (false, _) => say!(words, "{holder} held none on {resource}: nothing changed."),
    }
    Ok(Done::of(&answer, words)?)
}

/// A holder in a sentence: the Group, the person by name and id, the
/// pending address, or everyone who can sign in.
fn holder_words(holder: &HolderView<'_>) -> String {
    let text = |text: Option<&Cow<'_, str>>| text.map(|text| Theirs::from(&**text));
    if let Some(group) = &holder.named.group {
        return format!(
            "The Group {}",
            super::group_words(
                group,
                holder.named.source,
                holder.display_name.as_ref().and_then(Option::as_deref)
            )
        );
    }
    if let Some(id) = &holder.named.user {
        let id = Theirs::from(&**id);
        return match text(holder.name.as_ref().and_then(Option::as_ref)) {
            Some(name) => format!("{name} ({id})"),
            None => format!("The person {id}"),
        };
    }
    if holder.named.pending == Some(true)
        && let Some(address) = text(holder.email.as_ref().and_then(Option::as_ref))
    {
        return format!("The address {address}");
    }
    "Everyone who can sign in".to_owned()
}

/// The options of the tool that name a holder: `--group sre`, `--user
/// <id>`, `--email <address>`, `--everyone`.
fn holder_option(holder: &HolderView<'_>) -> String {
    let marked = holder_marked(holder);
    if let Some(group) = &holder.named.group {
        return match holder.named.source {
            Some(crate::who::Source::Platform) => {
                format!("--platform-group {}", Theirs::from(&**group))
            }
            _ => format!("--group {}", Theirs::from(&**group)),
        };
    }
    if let Some(id) = &holder.named.user {
        return format!("--user {}", Theirs::from(&**id));
    }
    match marked.strip_prefix("pending ") {
        Some(address) => format!("--email {address}"),
        None => "--everyone".to_owned(),
    }
}

/// A holder marked with its kind, for a line of a list (a Resource's
/// Grants, in `vibe admin grants` and in the blocks of `vibe admin
/// resources`): `group sre (directory)`, `user <id> (<name>)`, `pending
/// <address>`, `everyone`.
fn holder_marked(holder: &HolderView<'_>) -> String {
    let text = |text: Option<&Cow<'_, str>>| text.map(|text| Theirs::from(&**text));
    if let Some(group) = &holder.named.group {
        return format!(
            "group {}",
            super::group_words(
                group,
                holder.named.source,
                holder.display_name.as_ref().and_then(Option::as_deref)
            )
        );
    }
    if let Some(id) = &holder.named.user {
        let id = Theirs::from(&**id);
        return match text(holder.name.as_ref().and_then(Option::as_ref)) {
            Some(name) => format!("user {id} ({name})"),
            None => format!("user {id}"),
        };
    }
    if holder.named.pending == Some(true)
        && let Some(address) = text(holder.email.as_ref().and_then(Option::as_ref))
    {
        return format!("pending {address}");
    }
    "everyone".to_owned()
}

/// A Grant in words: who set it and when, or `not recorded` for one from
/// before stage three.
fn grant_line(
    words: &mut String,
    what: &str,
    access: AccessLevel,
    by: Option<&str>,
    at: Option<Timestamp>,
) {
    match (by, at) {
        (Some(by), Some(at)) => say!(
            words,
            "  {what}  {}  set by {} on {}",
            access.word(),
            Theirs::from(by),
            at.day()
        ),
        _ => say!(words, "  {what}  {}  not recorded", access.word()),
    }
}

/// `vibe admin grants (--resource <name> | --group | --user | --email |
/// --everyone)`.
async fn grants(args: &GrantsArgs) -> Result<Done, Ending> {
    let platform = args.platform_group.as_ref();
    let holder = match (&args.resource, &args.group, &args.user, &args.email) {
        (Some(resource), ..) => Listed::Resource(resource),
        (None, ..) if let Some(group) = platform => {
            Listed::Holder(HolderAsked::PlatformGroup(group))
        }
        (None, Some(group), ..) => Listed::Holder(HolderAsked::Group(group)),
        (None, None, Some(user), _) => Listed::Holder(HolderAsked::User(user)),
        (None, None, None, Some(email)) => Listed::Holder(HolderAsked::Email(email)),
        (None, None, None, None) => Listed::Holder(HolderAsked::Everyone),
    };
    let kept = signed_in()?;
    let mut words = String::new();
    match holder {
        Listed::Resource(resource) => {
            let answer = get_signed_in(&kept, &ApiPath::Access(resource.as_str()).target()).await?;
            let answer: GrantsView<'static> = shaped(kept.at(), answer)?;
            if answer.grants.is_empty() {
                say!(
                    words,
                    "No Group, person or address holds a Grant on {resource}, nor everyone: a Platform administrator gives one with vibe admin grant {resource} --group <group> --access <level> (or --user, --email, --everyone)."
                );
            } else {
                for grant in &answer.grants {
                    grant_line(
                        &mut words,
                        &holder_marked(&grant.holder),
                        grant.access,
                        grant.granted_by.as_deref(),
                        grant.granted_at,
                    );
                }
                if answer.grants_more > 0 {
                    say!(words, "  and {} more", answer.grants_more);
                }
            }
            Ok(Done::of(&answer, words)?)
        }
        Listed::Holder(holder) => {
            let target = ApiPath::AdminGrants
                .with_query(&holder.query())
                .map_err(unwritten)?;
            let answer = get_signed_in(&kept, &target).await?;
            let answer: HolderGrantsView<'static> = shaped(kept.at(), answer)?;
            let who = holder_marked(&answer.holder);
            if answer.grants.is_empty() {
                say!(
                    words,
                    "{} holds none: a Platform administrator gives one with vibe admin grant <resource> {} --access <level>.",
                    holder_words(&answer.holder),
                    holder_option(&answer.holder)
                );
            } else {
                say!(words, "{who}:");
                for grant in &answer.grants {
                    // The Resource and its kind stand where the holder does
                    // in a Resource's list.
                    let what = format!(
                        "{} ({})",
                        Theirs::from(grant.resource.as_str()),
                        grant.kind.word()
                    );
                    grant_line(
                        &mut words,
                        &what,
                        grant.access,
                        grant.granted_by.as_deref(),
                        grant.granted_at,
                    );
                }
            }
            Ok(Done::of(&answer, words)?)
        }
    }
}

/// Which list `grants` was asked for.
enum Listed<'a> {
    Resource(&'a ResourceName),
    Holder(HolderAsked<'a>),
}

#[cfg(test)]
mod tests {
    use super::{absolute_path, any_application_name, entry_line, group_name, kind, time, user_id};
    use crate::oplog::testing::{failed, refused};

    /// The sentences are those of the HEAD parsers (they returned a `String` as the error).
    #[test]
    fn the_parsers_refuse_in_the_words_they_had() {
        let name = any_application_name("-no").map_err(|e| e.to_string());
        assert_eq!(name, Err("not an Application's name: 1 to 63 lower-case letters, digits and hyphens, not starting or ending with a hyphen, and not beginning with xn--".to_owned()));
        assert_eq!(
            group_name("").map_err(|e| e.to_string()),
            Err("not a Group: 1 to 256 bytes without control characters".to_owned())
        );
        assert_eq!(
            user_id("").map_err(|e| e.to_string()),
            Err("not a user id: 1 to 256 bytes without control characters".to_owned())
        );
        assert_eq!(
            time("yesterday").map_err(|e| e.to_string()),
            Err("not a time: RFC 3339 with a date, a time and an offset, such as 2026-11-21T10:00:00Z or 2026-11-21T11:00:00+01:00, up to microseconds".to_owned())
        );
        assert_eq!(
            kind("x").map_err(|e| e.to_string()),
            Err("a Resource's kind is `postgres` or `storage`".to_owned())
        );
        assert_eq!(
            absolute_path("a/b").map_err(|e| e.to_string()),
            Err("--directory is an absolute path".to_owned())
        );
    }

    /// `vibe admin operation-log` prints an entry as a line and, below it,
    /// its statement indented.
    #[test]
    fn an_entry_is_a_line_and_its_statement() {
        let mut words = String::new();
        entry_line(&mut words, &refused());
        assert_eq!(
            words,
            "41 2026-11-29T10:11:12.345678Z refused ada crm Version 3 orders query reason no-grant\n    SELECT * FROM t WHERE id = $1\n"
        );
        let mut words = String::new();
        entry_line(&mut words, &failed());
        assert_eq!(
            words,
            "42 2026-11-29T10:11:12.345678Z failed ada crm Version 3 own database execute error 23505 rows 0 duration_ms 7\n    SELECT * FROM t WHERE id = $1\n"
        );
        let mut nobody = failed();
        nobody.user = None;
        nobody.application = None;
        nobody.version = None;
        nobody.statement = None;
        nobody.own_database = false;
        nobody.host = Some("api.example.com".to_owned());
        let mut words = String::new();
        entry_line(&mut words, &nobody);
        assert_eq!(
            words,
            "42 2026-11-29T10:11:12.345678Z failed - - \u{2192} api.example.com execute error 23505 rows 0 duration_ms 7\n"
        );
    }

    /// An entry of the platform's own (`actor` `platform`) is a line like
    /// any other.
    #[test]
    fn a_platform_entry_is_a_line() {
        use crate::oplog::Actor;
        let mut entry = failed();
        entry.actor = Actor::Platform;
        entry.user = None;
        entry.request = None;
        let mut words = String::new();
        entry_line(&mut words, &entry);
        assert!(
            words.starts_with("42 2026-11-29T10:11:12.345678Z failed - crm Version 3 own database execute error 23505"),
            "{words}"
        );
    }

    /// What the platform sent is neutralised in the line: a control
    /// character, an escape sequence and a bidirectional override are
    /// printed as `\u{..}`, in every member the line shows.
    #[test]
    fn an_entry_line_neutralises_what_the_platform_sent() {
        let hostile = "x\u{1b}[31m\n<script>\"&\u{202e}y";
        let mut entry = refused();
        entry.user = Some(hostile.to_owned());
        entry.application = Some(hostile.to_owned());
        entry.resource = Some(hostile.to_owned());
        entry.operation = hostile.to_owned();
        entry.reason = Some(hostile.to_owned());
        entry.error = Some(hostile.to_owned());
        entry.statement = Some(hostile.to_owned());
        let mut words = String::new();
        entry_line(&mut words, &entry);
        for raw in ['\u{1b}', '\u{202e}'] {
            assert!(!words.contains(raw), "{words:?}");
        }
        // The only line ends are the line's own and the statement's.
        assert_eq!(words.matches('\n').count(), 2, "{words:?}");
        assert!(
            words.contains("x\\u{1b}[31m\\u{a}<script>\"&\\u{202e}y"),
            "{words}"
        );
    }

    /// A page whose entry has an outcome the Operation log does not have is
    /// an unexpected answer, not a panic and not a guess.
    #[test]
    fn a_page_with_an_unknown_outcome_is_an_unexpected_answer() {
        use super::super::client::{Installation, Route};
        use crate::api::EntriesView;
        let mut entry = serde_json::to_value(refused()).unwrap_or_default();
        entry["outcome"] = serde_json::json!("vanished");
        let page = serde_json::json!({"entries": [entry], "earlier": null});
        let at = Installation {
            domain: "example.test",
            route: Route::Plain(std::net::SocketAddr::from(([127, 0, 0, 1], 1))),
        };
        let read: Result<EntriesView, _> = super::shaped(at, &page);
        let ending = read.err();
        assert_eq!(ending.as_ref().map(|e| e.code), Some(1));
        assert_eq!(
            ending.map(|e| e.reason),
            Some("unexpected-answer".to_owned())
        );
    }

    mod login_failed {
        use hyper::StatusCode;
        use serde_json::json;

        use super::super::reply_ending;
        use crate::tool::client::{Reply, Route};
        use crate::tool::credential_file::{Kept, Secret};
        use crate::tool::theirs::Theirs;

        fn kept() -> Kept {
            Kept {
                domain: "example.test".to_owned(),
                route: Route::Plain(std::net::SocketAddr::from(([127, 0, 0, 1], 1))),
                user: Theirs::from("u"),
                groups: Vec::new(),
                credential: Secret::new("a".repeat(43)).unwrap_or_else(|| unreachable!()),
                expires_at: Theirs::from("t"),
                through_browser: false,
            }
        }

        fn reply(json: Option<serde_json::Value>) -> Reply {
            Reply {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                json: json.map(crate::open::Open::from),
            }
        }

        #[test]
        fn each_failed_login_is_a_line_and_the_answer_is_printed_as_it_is() {
            let wire = json!({"error": {"reason": "login-failed", "message": "bad logins",
                "failed": [{"login": "read", "why": "refused"}, {"login": "write", "why": "timed-out"}]}});
            let ending = reply_ending(&kept(), &reply(Some(wire.clone())));
            let (code, done) = ending.printed();
            assert_eq!(code, 3);
            assert!(done.text.starts_with(
                "the read login failed: refused\nthe write login failed: timed-out\nLook at the role"
            ));
            assert_eq!(
                serde_json::to_value(&done.json).expect("a report is written"),
                wire
            );
        }

        #[test]
        fn without_its_list_the_refusal_still_ends_in_words() {
            let wire = json!({"error": {"reason": "login-failed", "message": "bad logins"}});
            let (code, done) = reply_ending(&kept(), &reply(Some(wire))).printed();
            assert_eq!(code, 3);
            assert!(done.text.starts_with("Look at the role"));
        }

        /// A `login-failed` that names no message ended with exit 3 and
        /// these words, as it did.
        #[test]
        fn without_a_message_the_refusal_is_told_in_the_default_sentence() {
            let wire = json!({"error": {"reason": "login-failed",
                "failed": [{"login": "read", "why": "refused"}]}});
            let ending = reply_ending(&kept(), &reply(Some(wire)));
            assert_eq!((ending.code, ending.reason.as_str()), (3, "login-failed"));
            assert_eq!(
                ending.message.words(),
                "a login of the Resource cannot be used"
            );
            let (code, done) = ending.printed();
            assert_eq!(code, 3);
            assert!(done.text.starts_with("the read login failed: refused\n"));
        }

        #[test]
        fn another_reason_and_a_body_that_is_no_envelope_are_the_tools_usual() {
            let other = json!({"error": {"reason": "too-many", "message": "m"}});
            assert_eq!(
                reply_ending(&kept(), &reply(Some(other))).reason,
                "too-many"
            );
            for json in [None, Some(json!({"error": "x"}))] {
                assert_eq!(
                    reply_ending(&kept(), &reply(json)).reason,
                    "unexpected-answer"
                );
            }
        }
    }
}

#[cfg(test)]
mod application_view_tests {
    use std::net::SocketAddr;

    use serde_json::json;

    use super::super::client::{Installation, Route};
    use super::{application_block, shaped};
    use crate::api::wire::{AdminApplicationsView, ApplicationView, SwitchedView};

    fn at() -> Installation<'static> {
        Installation {
            domain: "example.test",
            route: Route::Plain(SocketAddr::from(([127, 0, 0, 1], 1))),
        }
    }

    fn page() -> serde_json::Value {
        json!({"applications": [{"name": "shop", "description": null,
            "address": "shop.example.test", "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z",
            "serving_version": 3, "latest_version": 3,
            "declared_access": {"resources": {
                "files": {"kind": "storage", "access": "write"},
                "orders": {"access": "read"}}},
            "declared_more": 2,
            "contributors": [{"user": "u1", "name": "Ada", "email": null,
                "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}, {"group": "devs",
                "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}],
            "shared_with": {"everyone": false, "groups": 1, "people": 2},
            "disabled": {"since": "2026-01-01T00:00:00.000000Z", "by": "admin"},
            "usage": {"days": 30, "from": "2026-01-01", "requests": 5, "users": 2}}],
            "next": "shop"})
    }

    /// An Application of the list is told in the words it had: a kind
    /// stored before Storage existed is a database's.
    #[test]
    fn an_application_of_the_list_is_told_in_its_words() {
        let page: AdminApplicationsView<'static> =
            shaped(at(), page()).unwrap_or_else(|_| unreachable!());
        let mut words = String::new();
        let [application] = page.applications.as_slice() else {
            unreachable!()
        };
        let browser = Installation {
            route: Route::Plain(SocketAddr::from(([127, 0, 0, 1], 80))),
            ..at()
        };
        application_block(&mut words, application, browser);
        assert_eq!(
            words,
            "shop  http://shop.example.test/\n  disabled since 2026-01-01T00:00:00.000000Z by admin\n  serving Version 3\n  declares files (storage) write, orders (postgres) read, and 2 more\n  Contributors: Ada (u1), group devs (directory)\n  shared with 1 Group and 2 people\n  5 requests by 2 Users in the last 30 days\n"
        );
        assert_eq!(page.next.as_deref(), Some("shop"));
    }

    /// An answer without its list, or with a member of the wrong type, is
    /// an unexpected one, as before; so is a switch that does not say
    /// whether it changed.
    #[test]
    fn answers_of_another_shape_are_unexpected() {
        for wire in [
            json!({}),
            json!({"applications": 3}),
            json!([]),
            json!(null),
        ] {
            let ending = shaped::<AdminApplicationsView<'static>>(at(), wire)
                .err()
                .unwrap_or_else(|| unreachable!());
            assert_eq!(
                (ending.reason.as_str(), ending.code),
                ("unexpected-answer", 1)
            );
        }
        let ending = shaped::<SwitchedView<'static>>(at(), json!({"changed": true}))
            .err()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(ending.reason, "unexpected-answer");
    }

    /// A disable and an enable, as the API's own type writes them (the
    /// Application disabled and serving none, and serving again), are read
    /// back as they were written.
    #[test]
    fn a_switched_application_is_read_as_written() {
        for (serving, disabled, changed) in [
            (None, true, true),
            (Some(2), false, true),
            (None, false, false),
        ] {
            let written = SwitchedView {
                application: ApplicationView::sample(serving, disabled),
                changed,
            };
            let wire = serde_json::to_value(&written).unwrap_or_default();
            let read: SwitchedView<'static> = shaped(at(), wire).unwrap_or_else(|_| unreachable!());
            assert_eq!(read, written);
        }
    }
}

#[cfg(test)]
mod resource_view_tests {
    use std::net::SocketAddr;

    use serde_json::json;

    use super::super::client::{Installation, Route};
    use super::{resource_block, say_warnings, shaped};
    use crate::api::wire::{
        AdminChangedView, AdminResourceView, AdminResourcesView, GrantRevoked, GrantSet,
        GrantsView, HolderGrantsView, LocationChangedView, RegisteredView, RemoveView,
    };
    use crate::resources::{Evidence, Warning, WarningReason};
    use authz::AccessLevel;

    fn at() -> Installation<'static> {
        Installation {
            domain: "example.test",
            route: Route::Plain(SocketAddr::from(([127, 0, 0, 1], 1))),
        }
    }

    fn resource() -> serde_json::Value {
        json!({"name": "orders", "kind": "postgres", "description": "the orders",
            "owner": "ops", "contact": "ops@example.test", "created_by": "u0",
            "created_at": "2026-01-01T00:00:00.000000Z", "usable": false, "problem": "no-secret-key",
            "logins": {"read": true, "write": false, "structure": true},
            "location": null,
            "grants": [{"group": "devs", "access": "write", "granted_by": "u0",
                "granted_at": "2026-01-01T00:00:00.000000Z"}], "grants_more": 2})
    }

    /// Every answer the tool reads here is the API's type: an answer that
    /// is not that shape is an unexpected one (exit code 1), as before.
    fn unexpected<T: for<'de> serde::Deserialize<'de>>(wire: serde_json::Value) {
        let ending = shaped::<T>(at(), wire)
            .err()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(
            (ending.reason.as_str(), ending.code),
            ("unexpected-answer", 1)
        );
    }

    #[test]
    fn a_resource_is_told_in_the_words_it_had() {
        let view: AdminResourceView = shaped(at(), resource()).unwrap_or_else(|_| unreachable!());
        let mut words = String::new();
        resource_block(&mut words, &view);
        assert_eq!(
            words,
            "orders (postgres)\n  the orders\n  Owner: ops\n  For access, ask: ops@example.test\n  logins: read, structure\n  not usable: no-secret-key\n  what to do: start the program with VIBE_SECRET_KEY, then it is served\n  group devs (directory)  write\n  and 2 more\n"
        );
    }

    #[test]
    fn the_resource_answers_are_read_as_the_apis_types() {
        let page: AdminResourcesView =
            shaped(at(), json!({"resources": [resource()], "next": "x"}))
                .unwrap_or_else(|_| unreachable!());
        assert_eq!((page.resources.len(), page.next.as_deref()), (1, Some("x")));
        let mut changed = resource();
        changed["warnings"] = json!([]);
        let changed: AdminChangedView = shaped(at(), changed).unwrap_or_else(|_| unreachable!());
        assert!(changed.warnings.is_empty());
        let mut registered = resource();
        registered["warnings"] = json!([{"reason": "probe-incomplete", "login": "read",
            "message": "m"}]);
        let registered: RegisteredView<'static> =
            shaped(at(), registered).unwrap_or_else(|_| unreachable!());
        assert_eq!(registered.warnings.len(), 1);
        let grants: GrantsView<'static> = shaped(
            at(),
            json!({"grants": [{"group": "devs", "access": "read", "granted_by": null,
                "granted_at": null}], "grants_more": 0}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert_eq!(grants.grants.len(), 1);
        let by_group: HolderGrantsView<'static> = shaped(
            at(),
            json!({"group": "devs", "grants": [{"resource": "orders", "kind": "postgres",
                "access": "read", "granted_by": null, "granted_at": null}]}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert_eq!(by_group.grants.len(), 1);
        let set: GrantSet<'static> = shaped(
            at(),
            json!({"resource": "orders", "group": "devs", "access": "read",
                "changed": true, "was": null}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert!(set.changed);
        let revoked: GrantRevoked<'static> = shaped(
            at(),
            json!({"resource": "orders", "group": "devs", "changed": false, "was": null}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert!(!revoked.changed);
        let removed: RemoveView<'static> = shaped(
            at(),
            json!({"name": "orders", "kind": "postgres", "grants_removed": 0,
                "declared_by": [], "declared_by_more": 0, "directory_cleaned": null}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert_eq!(removed.directory_cleaned, None);
        let moved: LocationChangedView<'static> = shaped(
            at(),
            json!({"resource": "files", "location": {"backend": "directory",
                "directory": "/srv"}, "changed": true, "files_moved": false, "message": "m"}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert!(moved.changed);
    }

    #[test]
    fn answers_of_another_shape_are_unexpected() {
        for wire in [json!({}), json!([]), json!(null), json!({"resources": 3})] {
            unexpected::<AdminResourcesView>(wire.clone());
            unexpected::<AdminResourceView>(wire.clone());
            unexpected::<GrantsView<'static>>(wire.clone());
            unexpected::<HolderGrantsView<'static>>(wire.clone());
            unexpected::<RegisteredView<'static>>(wire.clone());
            unexpected::<AdminChangedView>(wire.clone());
            unexpected::<RemoveView<'static>>(wire.clone());
            unexpected::<GrantSet<'static>>(wire.clone());
            unexpected::<GrantRevoked<'static>>(wire.clone());
            unexpected::<LocationChangedView<'static>>(wire);
        }
        // A word of a closed set the API does not write is not read.
        let mut odd = resource();
        odd["kind"] = json!("redis");
        unexpected::<AdminResourceView>(odd);
    }

    #[test]
    fn every_warning_is_said_with_its_login_and_the_installations_message() {
        let mut words = String::new();
        let warnings: Vec<Warning> = [
            WarningReason::ReadLoginCanWrite,
            WarningReason::LoginSeesNoTable,
            WarningReason::StructureLoginCanRead,
            WarningReason::ProbeIncomplete,
        ]
        .into_iter()
        .map(|reason| Warning {
            reason,
            login: AccessLevel::Write,
            evidence: Some(vec![Evidence::Table, Evidence::Schema]),
            message: "the message".into(),
        })
        .collect();
        say_warnings(&mut words, &warnings);
        let lines: Vec<&str> = words.lines().collect();
        assert_eq!(lines.len(), 4);
        for line in &lines {
            assert!(line.starts_with("warning: the "), "{line}");
            assert!(line.contains("write login"), "{line}");
            assert!(line.ends_with(". the message"), "{line}");
        }
        assert!(lines[0].contains("can write (table, schema)"));
        assert!(lines[2].contains("can read rows (table, schema)"));
    }

    /// Where the tool prints the API's answer again as its view, an answer
    /// with every member prints as the same JSON. The view is the one type
    /// the API writes, so a member added to it is printed by construction;
    /// this pins the members it has today.
    #[test]
    fn a_printed_view_is_the_answer_it_was_read_from() {
        use super::Done;
        let page = json!({"resources": [resource()], "next": "x"});
        let view: AdminResourcesView =
            shaped(at(), page.clone()).unwrap_or_else(|_| unreachable!());
        let done = Done::of(&view, String::new()).unwrap_or_else(|_| unreachable!());
        let printed: serde_json::Value =
            serde_json::from_str(&done.json.compact()).unwrap_or_default();
        assert_eq!(printed, page);
        let set = json!({"resource": "orders", "group": "devs", "access": "write",
            "changed": true, "was": "read"});
        let view: GrantSet<'static> = shaped(at(), set.clone()).unwrap_or_else(|_| unreachable!());
        let done = Done::of(&view, String::new()).unwrap_or_else(|_| unreachable!());
        let printed: serde_json::Value =
            serde_json::from_str(&done.json.compact()).unwrap_or_default();
        assert_eq!(printed, set);
    }

    #[test]
    fn the_arguments_are_parsed_to_their_types() {
        use authz::AccessLevel;
        assert_eq!(super::access_level("read").ok(), Some(AccessLevel::Read));
        assert_eq!(
            super::kind("storage").ok(),
            Some(crate::resources::ResourceKind::Storage)
        );
        for bad in ["Read", "admin", ""] {
            assert_eq!(
                super::access_level(bad).map_err(|e| e.to_string()),
                Err("access is not one of structure, read and write: give one of those".to_owned())
            );
        }
    }
}
