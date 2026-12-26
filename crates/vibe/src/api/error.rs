//! The API's refusals: [`ApiError`] is the one type a handler or an
//! extractor of the axum-routed API refuses with (ADR 0030), and the one
//! place that writes its answer. A status and a `reason` are written here,
//! in [`ApiError::status`] and [`ApiError::reason`] (rule 12: an outsider
//! reads them, so each is an exhaustive `match`, never `Display`); the
//! `message` is a sentence for a person and may change.
//!
//! The envelope is [`crate::answer`]'s; a refusal that comes from a module
//! earlier than `api` (the OIDC connection's, the tool sign-in's) is an
//! [`Answer`] already, and [`answered`] writes both the same way: JSON, a
//! `content-type` for every status but `204`, and `retry-after` on a `503`.
//! `Allow` is written on a `405`, for the methods the path takes (`HEAD` is
//! never among them: on the API it is `405`).
//!
//! [`Unidentified`] is what the first step, who is calling, refuses with:
//! the plain-text `401` of someone not signed in, or a `503`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::header::{ALLOW, CONTENT_TYPE};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http_body_util::Full as Whole;

use super::forms::{FormProblem, list_form};
use super::wire::{
    Applications, ConfirmationAsked, EmailEntry, EmailOnly, EntryNamed, EntryView, Extras, Listed,
    LoginFailed, LoginFailure, MigrationFailed, MigrationRefused, NoGrant,
    StaticFileMissingMembers, StaticRefusedMembers,
};
use crate::answer::{Answer, NoExtras, RefusalReason};
use crate::platform_db::DbError;
use crate::registry::ApplicationName;
use crate::registry::{
    Changed, Denied, Entry, List, MAX_CONTRIBUTORS, MAX_SHARED_WITH, Named, Sent,
};
use crate::resource_name::ResourceName;
use crate::resources::Failure;
use crate::storage::directory::Refused;
use crate::version_number::VersionNumber;
use crate::who::NamedView;

/// How large a body may be on the path it came to: what the answer says of
/// the bound it passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bound {
    /// 64 KiB: a body of someone not signed in, and of the requests that
    /// take a short one whoever sends them.
    Small,
    /// 16 MiB: a bundle.
    Bundle,
    /// 25 MiB: a static file, whose body is the one the API takes in pieces.
    File,
}

/// What is wrong with a JSON body, in words that never hold a value of it:
/// at most the name of a member, which the request wrote itself, and the
/// place in the body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BodyProblem {
    /// Not JSON at all (or not UTF-8, or cut short).
    NotJson,
    /// JSON, but not an object.
    NotAnObject,
    /// A member the body must have is not there.
    Missing(String),
    /// A member the body must not have.
    Unknown(String),
    /// A list holds more than it may: where, and the most it takes.
    TooMany { path: String, most: usize },
    /// A member given twice.
    Twice(String),
    /// A member is not of the type asked for: where it is (the names of the
    /// members down to it, as `a.b[2]`; never a value) and the place in the
    /// text.
    WrongType {
        path: String,
        line: usize,
        column: usize,
    },
}

impl BodyProblem {
    /// What serde_json's `error` says, as a problem. serde's own text can
    /// hold a value (`invalid type: string "..."`), so it is never passed
    /// on: only the member's name, between the backticks serde puts it in
    /// for the three problems that are about a name, and the place.
    pub(crate) fn of(error: &serde_json::Error, path: &serde_path_to_error::Path) -> Self {
        use serde_json::error::Category;
        if error.classify() != Category::Data {
            return Self::NotJson;
        }
        let said = error.to_string();
        // A member of an object inside the body is named by where it is
        // (`read.x`), so that the answer says which object. A member the
        // body has that it must not (or has twice) is already at the end of
        // the path serde_path_to_error holds; one it lacks is in the object
        // the path ends at.
        let inside = words_of(path);
        /// Whether the name is the path's end or a member of the object the
        /// path ends at.
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Named {
            AtPathEnd,
            Member,
        }
        let named = |prefix: &str, named: Named| {
            said.strip_prefix(prefix)
                .and_then(|rest| rest.split('`').next())
                .map(|name| {
                    let name: String = name.chars().take(MOST_NAME_CHARS).collect();
                    if inside.is_empty() {
                        name
                    } else if named == Named::AtPathEnd {
                        inside.clone()
                    } else {
                        format!("{inside}.{name}")
                    }
                })
        };
        if let Some(most) = said
            .strip_prefix(super::forms::TOO_MANY)
            .map(|rest| {
                rest.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .and_then(|digits| digits.parse::<usize>().ok())
        {
            // The path ends in the element that was one too many.
            let list = inside
                .rsplit_once('[')
                .map_or(inside.as_str(), |(list, _)| list);
            Self::TooMany {
                path: list.to_owned(),
                most,
            }
        } else if let Some(name) = named("missing field `", Named::Member) {
            Self::Missing(name)
        } else if let Some(name) = named("unknown field `", Named::AtPathEnd) {
            Self::Unknown(name)
        } else if let Some(name) = named("duplicate field `", Named::AtPathEnd) {
            Self::Twice(name)
        } else if said.starts_with("invalid type:") && is_about_an_object(&said) {
            Self::NotAnObject
        } else {
            Self::WrongType {
                path: words_of(path),
                line: error.line(),
                column: error.column(),
            }
        }
    }

    /// The words, for the answer's `message`.
    fn words(&self) -> String {
        match self {
            Self::NotJson => "it is not JSON".to_owned(),
            Self::NotAnObject => "it is not a JSON object".to_owned(),
            Self::Missing(name) => format!("{name} is missing"),
            Self::Unknown(name) => format!("{name} is not a member this takes"),
            Self::TooMany { path, most } => {
                format!("{path} holds more than the {most} entries a request takes")
            }
            Self::Twice(name) => format!("{name} is given twice"),
            Self::WrongType { path, line, column } if path.is_empty() => {
                format!("the body is not of the type asked for, at line {line}, column {column}")
            }
            Self::WrongType { path, line, column } => {
                format!("{path} is not of the type asked for, at line {line}, column {column}")
            }
        }
    }
}

/// The most characters of a member's name a message repeats.
const MOST_NAME_CHARS: usize = 64;

/// The path to a member as `a.b[2]`: the names of the members of the shape,
/// and a name the request wrote itself (a key of a map) cut to
/// [`MOST_NAME_CHARS`]. Never a value.
fn words_of(path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment;
    let mut words = String::new();
    for segment in path.iter() {
        match segment {
            Segment::Seq { index } => words.push_str(&format!("[{index}]")),
            Segment::Map { key } | Segment::Enum { variant: key } => {
                if !words.is_empty() {
                    words.push('.');
                }
                words.extend(key.chars().take(MOST_NAME_CHARS));
            }
            Segment::Unknown => {}
        }
    }
    words
}

/// Whether serde's `invalid type` text ends in what [`crate::open::ObjectOnly`]
/// expects. Only a choice between two fixed sentences: the text is never
/// repeated.
fn is_about_an_object(said: &str) -> bool {
    let without_place = said
        .rsplit_once(" at line ")
        .map_or(said, |(before, _)| before);
    without_place.ends_with(", expected an object")
}

/// What a Version, a list or a log is refused to someone who is not a
/// Contributor for: which words the `403` has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Contributing {
    Source,
    /// Changing the Contributors or whom it is shared with.
    Lists,
    /// Reading the Versions.
    ReadVersions,
    /// Sending a Version.
    SendVersion,
    /// Changing which Version serves.
    GoBack,
    Delete,
    /// Reading the logs.
    ReadLogs,
    ReadSecrets,
}

/// Which name is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Taken {
    Application,
    Resource,
    /// A Group of the platform.
    Group,
}

/// What the installation's key would have sealed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sealing {
    ApplicationSecret,
    /// The OIDC client secret.
    Oidc,
    /// The Application's own database's passwords.
    OwnDatabase,
    /// A database Resource's logins, at a registration.
    Registration,
    /// A database Resource's logins, at their replacement.
    Replacement,
}

/// What is full: which list holds the most it may.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Full {
    Jobs,
    Secrets,
    Resources,
    Grants,
    Hosts,
    /// The Groups of the platform.
    Groups,
}

/// What another change of a Resource stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stopped {
    Changing,
    Removing,
}

/// Why something is answered `503` `unavailable`, in words.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unavailable {
    Git,
    /// A first connection lost its reply and the settings are being read back.
    ConnectionUnknown,
    /// The readings for Platform administrators that may run at once run.
    ReadingsBusy,
    /// A reading passed its time in the platform database.
    ReadingTookTooLong,
    /// Too many Versions are being applied at once.
    VersionsBusy,
    /// The bundle of a Version could not be loaded now.
    NoEngineForLoad,
    /// The Application's own database could not be prepared.
    OwnDatabase,
    /// The Application's own database is not served.
    OwnDatabaseNotServed,
    /// The Application's own database did not rotate its history keys now.
    HistoryKeys,
    /// Another change of the Resource holds its turn.
    ResourceBusy(Stopped),
    /// The Grants on the Resource (its name) are not known now.
    GrantsUnknown(ResourceName),
    /// The Resource's logins changed while they were being checked.
    LoginsMovedWhileChecked,
    /// The administrators' list is not known now (a change of it whose
    /// answer was lost): who is a Platform administrator is not decided.
    AdministratorsUnknown,
    /// The Groups of the platform's members are not known now (a change of
    /// them whose answer was lost): what an entry naming one decides, and
    /// what a User is told of their own, is not said on a guess.
    GroupsUnknown,
}

/// What is wrong with the Resource's kind for the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WrongKind {
    /// A Storage Resource, on the path of the logins.
    IsStorage,
    /// A database Resource, on the path of the location.
    IsDatabase,
}

/// Which write found the row changed meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Meanwhile {
    Logins,
    Location,
}

/// A pull of a structure that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PullFailed {
    /// The pulls that may run at once run.
    Busy(ResourceName),
    /// The structure is larger than a pull answers.
    TooLarge(ResourceName),
    /// The pull took longer than it has.
    Time(ResourceName),
    /// The shared database cannot be reached or does not take the login.
    Unreachable(ResourceName),
}

/// Why the API refuses a request.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ApiError {
    /// `401`: nobody is signed in, or a request that needs a User has none.
    #[error("not signed in")]
    NotSignedIn,
    /// `401`: the setup credential is not the live one.
    #[error("the setup credential is not the live one")]
    SetupRefused,
    /// `403`: only Platform administrators may.
    #[error("not a Platform administrator")]
    NotAnAdministrator,
    /// `403`: a tool credential cannot make another.
    #[error("a tool credential cannot make another")]
    NotWithAToolCredential,
    /// `403`: the Application is not shared with the asker.
    #[error("not shared")]
    NotShared,
    /// `403`: not a Contributor (of what: the words differ).
    #[error("not a Contributor")]
    NotAContributor(Contributing),
    /// `403`: the asker holds no Grant on the Resource.
    #[error("no Grant")]
    NoGrant {
        resource: ResourceName,
        contact: String,
    },
    /// `404`: the request was not signed in with a tool credential.
    #[error("no tool credential to end")]
    NoToolCredential,
    /// `404`: OIDC is not connected.
    #[error("OIDC is not connected")]
    OidcNotConnected,
    /// `404`: the API has no such path.
    #[error("no such path")]
    NoPath,
    /// `404`: no Application of this name.
    #[error("no such Application")]
    NoApplication,
    /// `404`: the Application has no own database.
    #[error("the Application has no own database")]
    NoOwnDatabase,
    #[error("no such Job")]
    NoJob,
    /// `404`: no Resource of this name.
    #[error("no such Resource")]
    NoResource,
    /// `404`: no such Version.
    #[error("no such Version")]
    NoVersion,
    #[error("no matching hosted Git source")]
    NoSource,
    /// `404`: no limit of this name.
    #[error("no such limit")]
    NoLimit,
    /// `409`: the stand-in sign-in is on, which cannot be with OIDC.
    #[error("the stand-in sign-in is on")]
    StandInSignIn,
    /// `409`: the program has no installation's key.
    #[error("no installation's key")]
    NoSecretKey(Sealing),
    /// `409`: the installation does not sign in through the browser.
    #[error("no sign-in of the tool can be confirmed")]
    SignInNotConfirmed,
    /// `405`: the path does not take this method.
    #[error("{method} is not allowed")]
    MethodNotAllowed {
        method: Method,
        allow: Arc<[Method]>,
    },
    /// `400`: the body is not the JSON asked for.
    #[error("the body is not the JSON asked for ({})", problem.words())]
    Malformed {
        problem: BodyProblem,
        form: &'static str,
    },
    /// `400`: the body is JSON of the shape asked for and a value of it is
    /// not what the path takes.
    #[error("the body is not the JSON asked for ({problem})")]
    Invalid {
        problem: FormProblem,
        form: &'static str,
    },
    /// `400`: the query is not what the path takes.
    #[error("the query is not what the path takes")]
    BadQuery(String),
    /// `400`: a segment of the path is not written as it must be.
    #[error("a segment of the path is not written as it must be")]
    BadSegment(String),
    /// `400`: an Application's name that none can have.
    #[error("not a name an Application can have")]
    InvalidName,
    /// `400`: a Resource's name that none can have.
    #[error("not a name a Resource can have")]
    InvalidResourceName,
    /// `400`: a name of the platform's own.
    #[error("a name of the platform's own")]
    ReservedName,
    /// `409`: the name is taken.
    #[error("the name is taken")]
    NameTaken(Taken),
    #[error("deletion requires confirmation")]
    ConfirmationRequired(ApplicationName),
    /// `409`: the Version's migrations do not continue the previous one's.
    #[error("the migrations diverge")]
    Diverged,
    /// `422`: the shared migration deadline expired before commit.
    #[error("the Version's migrations timed out")]
    MigrationTimedOut { serving: Option<u64> },
    /// `422`: a migration failed in the database.
    #[error("a migration failed")]
    MigrationFailed {
        migration: String,
        code: String,
        message: String,
        serving: Option<u64>,
    },
    /// `422`: the bundle does not load ("A Version is made only of a bundle
    /// that loads").
    #[error("the bundle does not load")]
    NotLoaded(Box<crate::load::Refusal>),
    /// `400`: the body of a static file ended with an error (the connection
    /// was cut before its stated length).
    #[error("the body was cut off")]
    BodyCut,
    /// `404`: the Version has no static files.
    #[error("no static files")]
    NoStaticFiles,
    /// `422`: the list of a Version's static files breaks a rule.
    #[error("the static files are refused")]
    StaticRefused(crate::static_site::Refused),
    /// `422`: a file a Version lists is not held for its Application's name.
    #[error("a static file is missing")]
    StaticFileMissing {
        digest: crate::static_site::Digest,
        path: String,
    },
    /// `422`: a static file's bytes are not the SHA-256 its path says.
    #[error("the bytes are not the file the path names")]
    Sha256Mismatch,
    /// `422`: a migration breaks a rule of the platform's.
    #[error("a migration is refused")]
    MigrationRefused {
        migration: String,
        rule: &'static str,
        message: String,
        serving: Option<u64>,
    },
    /// `409`: more than one person has the email.
    #[error("ambiguous email")]
    AmbiguousEmail(String),
    /// `409`: `write` to everyone, without the Resource's name typed again:
    /// the Resource, and the whole address of the page that asks for it.
    #[error("confirmation needed")]
    ConfirmationNeeded {
        resource: ResourceName,
        page: String,
    },
    /// `409`: the change would leave no Contributor.
    #[error("the last Contributor")]
    LastContributor(Vec<Entry>),
    /// `409`: the list would pass its bound.
    #[error("too many entries")]
    TooManyEntries { list: List, added: Vec<Entry> },
    /// `409`: the change would leave the administrators' list empty: the
    /// entries it would have removed.
    #[error("the last administrator")]
    LastAdministrator(Vec<Entry>),
    /// `409`: the administrators' list would hold more than 100: the
    /// entries the change would have added.
    #[error("too many administrators")]
    TooManyAdministrators(Vec<Entry>),
    /// `409`: a connection that would leave the administrators' list empty.
    #[error("no administrator")]
    NoAdministrator,
    /// `422`: a Group of the platform named that is not there.
    #[error("no such Group of the platform")]
    UnknownGroup(Named),
    /// `404`: no Group of the platform of the name in the path.
    #[error("no such Group of the platform")]
    NoGroup,
    /// `409`: a Group would hold more than 1,000 members: the entries the
    /// change would have added.
    #[error("too many members")]
    TooManyMembers(Vec<Entry>),
    /// `409`: removing a Group would leave these Applications with no
    /// Contributor.
    #[error("the last Contributor")]
    LastContributorOf(Vec<ApplicationName>),
    /// `409`: the serving Version is not the one the request saw.
    #[error("the serving Version changed")]
    ServingChanged {
        from: VersionNumber,
        serving: Option<u64>,
    },
    /// `409`: there is no Version before the serving one.
    #[error("no previous Version")]
    NoPreviousVersion { from: VersionNumber },
    /// `409`: a list holds the most it may.
    #[error("too many")]
    TooMany(Full),
    /// `503`: two checks of logins run already.
    #[error("two checks are running")]
    ChecksBusy,
    /// `422`: logins that could not be used.
    #[error("a login failed")]
    LoginFailed(Vec<Failure>),
    /// A Storage directory the checks refused.
    #[error("the directory is refused")]
    StorageRefused(Refused),
    /// `409`: a Resource that is not served needs a whole connection.
    #[error("the connection is incomplete")]
    ConnectionIncomplete(Vec<&'static str>),
    /// `409`: the row changed between the check and the write.
    #[error("changed meanwhile")]
    ChangedMeanwhile(Meanwhile),
    /// `409`: the Resource is of the other kind.
    #[error("the Resource is of the other kind")]
    WrongKind(WrongKind),
    /// A pull of a structure failed.
    #[error("the pull failed")]
    PullFailed(PullFailed),
    /// `503`: not now.
    #[error("not available now")]
    Unavailable(Unavailable),
    /// `413`: the body is larger than the bound.
    #[error("the body is larger than {0:?}")]
    TooLarge(Bound),
    /// `408`: the body did not arrive in time.
    #[error("the body did not arrive in time")]
    TimedOut,
    /// `503`: the platform database cannot be reached (logged when it is
    /// answered).
    #[error(transparent)]
    Database(#[from] DbError),
    /// `503`: the identity provider cannot be asked for the Groups.
    #[error("the company's sign-in cannot be asked")]
    SignInUnreachable,
    /// `503`: the platform could not make a credential.
    #[error("no randomness")]
    NoRandomness,
    /// `500`: the route was registered without what its extractors need.
    #[error("a route was registered without its gate")]
    Internal,
}

impl From<crate::registry::GroupsUnknown> for ApiError {
    fn from(_: crate::registry::GroupsUnknown) -> Self {
        Self::Unavailable(Unavailable::GroupsUnknown)
    }
}

impl ApiError {
    pub(super) fn denied_edit(why: Denied, action: Contributing) -> Self {
        match why {
            Denied::Missing => Self::NoApplication,
            Denied::NotAContributor => Self::NotAContributor(action),
            Denied::GroupsUnknown => Self::Unavailable(Unavailable::GroupsUnknown),
        }
    }

    /// The refusal of a change of a list the registry did not make.
    pub(crate) fn of_change(refused: Changed, list: List) -> Self {
        match refused {
            Changed::Changed { .. } => Self::Internal,
            Changed::Denied(why) => Self::denied_edit(why, Contributing::Lists),
            Changed::AmbiguousEmail(email) => Self::AmbiguousEmail(email),
            Changed::SameInBoth(person) => Self::Invalid {
                problem: FormProblem::SameInBoth { person },
                form: list_form(list),
            },
            Changed::LastContributor(removed) => Self::LastContributor(removed),
            Changed::TooMany(added) => Self::TooManyEntries { list, added },
            Changed::UnknownGroup(named) => Self::UnknownGroup(named),
        }
    }

    /// The refusal of a Version the registry did not take.
    pub(crate) fn of_unsent(refused: Sent) -> Self {
        match refused {
            Sent::Sent(_) => Self::Internal,
            Sent::SourceMissing => Self::NoSource,
            Sent::SourceUnavailable => Self::Unavailable(Unavailable::Git),
            Sent::Denied(why) => Self::denied_edit(why, Contributing::SendVersion),
            Sent::Diverged => Self::Diverged,
            Sent::MigrationTimedOut { serving } => Self::MigrationTimedOut { serving },
            Sent::MigrationFailed {
                migration,
                code,
                message,
                serving,
            } => Self::MigrationFailed {
                migration,
                code,
                message,
                serving,
            },
            Sent::MigrationRefused {
                migration,
                rule,
                message,
                serving,
            } => Self::MigrationRefused {
                migration,
                rule,
                message,
                serving,
            },
            Sent::Busy => Self::Unavailable(Unavailable::VersionsBusy),
            Sent::NotLoaded(refusal) => Self::NotLoaded(Box::new(refusal)),
            Sent::StaticRefused(refused) => Self::StaticRefused(refused),
            Sent::StaticFileMissing { digest, path } => Self::StaticFileMissing { digest, path },
            Sent::LoadUnavailable => Self::Unavailable(Unavailable::NoEngineForLoad),
            Sent::OwnDatabaseUnavailable { .. } => Self::Unavailable(Unavailable::OwnDatabase),
            Sent::OwnDatabaseNotServed => Self::Unavailable(Unavailable::OwnDatabaseNotServed),
            Sent::NoSecretKey => Self::NoSecretKey(Sealing::OwnDatabase),
        }
    }

    /// The Grants of the Resource `name` are not known now.
    pub(crate) fn grants_unknown(name: &ResourceName) -> Self {
        Self::Unavailable(Unavailable::GrantsUnknown(name.clone()))
    }

    /// The status the answer has.
    pub(crate) fn status(&self) -> StatusCode {
        match self {
            Self::NotSignedIn | Self::SetupRefused => StatusCode::UNAUTHORIZED,
            Self::NotAnAdministrator
            | Self::NotWithAToolCredential
            | Self::NotShared
            | Self::NotAContributor(_)
            | Self::NoGrant { .. } => StatusCode::FORBIDDEN,
            Self::NoToolCredential
            | Self::OidcNotConnected
            | Self::NoPath
            | Self::NoJob
            | Self::NoApplication
            | Self::NoOwnDatabase
            | Self::NoResource
            | Self::NoGroup
            | Self::NoVersion
            | Self::NoSource
            | Self::NoStaticFiles
            | Self::NoLimit => StatusCode::NOT_FOUND,
            Self::StandInSignIn
            | Self::NoSecretKey(_)
            | Self::SignInNotConfirmed
            | Self::ConfirmationRequired(_)
            | Self::NameTaken(_)
            | Self::Diverged
            | Self::AmbiguousEmail(_)
            | Self::ConfirmationNeeded { .. }
            | Self::LastContributor(_)
            | Self::TooManyEntries { .. }
            | Self::LastAdministrator(_)
            | Self::TooManyAdministrators(_)
            | Self::NoAdministrator
            | Self::TooManyMembers(_)
            | Self::LastContributorOf(_)
            | Self::ServingChanged { .. }
            | Self::NoPreviousVersion { .. }
            | Self::TooMany(_)
            | Self::ConnectionIncomplete(_)
            | Self::ChangedMeanwhile(_)
            | Self::WrongKind(_) => StatusCode::CONFLICT,
            Self::MethodNotAllowed { .. } => StatusCode::METHOD_NOT_ALLOWED,
            Self::Malformed { .. }
            | Self::Invalid { .. }
            | Self::BadQuery(_)
            | Self::BadSegment(_)
            | Self::BodyCut
            | Self::InvalidName
            | Self::InvalidResourceName
            | Self::ReservedName => StatusCode::BAD_REQUEST,
            Self::MigrationFailed { .. }
            | Self::MigrationTimedOut { .. }
            | Self::MigrationRefused { .. }
            | Self::NotLoaded(_)
            | Self::StaticRefused(_)
            | Self::StaticFileMissing { .. }
            | Self::Sha256Mismatch
            | Self::LoginFailed(_)
            | Self::UnknownGroup(_)
            | Self::PullFailed(PullFailed::TooLarge(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::StorageRefused(refused) => match refused {
                Refused::InUse => StatusCode::CONFLICT,
                Refused::Busy => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::UNPROCESSABLE_ENTITY,
            },
            Self::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::TimedOut => StatusCode::REQUEST_TIMEOUT,
            Self::ChecksBusy
            | Self::PullFailed(_)
            | Self::Unavailable(_)
            | Self::Database(_)
            | Self::SignInUnreachable
            | Self::NoRandomness => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The `reason`: a word, the same on every installation.
    pub(crate) fn reason(&self) -> RefusalReason {
        match self {
            Self::NotSignedIn | Self::SetupRefused => RefusalReason::NotSignedIn,
            Self::NotAnAdministrator => RefusalReason::NotAnAdministrator,
            Self::NotWithAToolCredential => RefusalReason::NotWithAToolCredential,
            Self::NotShared => RefusalReason::NotShared,
            Self::NotAContributor(_) => RefusalReason::NotAContributor,
            Self::NoGrant { .. } => RefusalReason::NoGrant,
            Self::NoToolCredential
            | Self::OidcNotConnected
            | Self::NoPath
            | Self::NoJob
            | Self::NoApplication
            | Self::NoOwnDatabase
            | Self::NoResource
            | Self::NoGroup
            | Self::NoVersion
            | Self::NoStaticFiles
            | Self::NoLimit => RefusalReason::NotFound,
            Self::NoSource => RefusalReason::NoSource,
            Self::StandInSignIn => RefusalReason::StandInSignIn,
            Self::NoSecretKey(_) => RefusalReason::NoSecretKey,
            Self::SignInNotConfirmed => RefusalReason::SignInNotConfirmed,
            Self::MethodNotAllowed { .. } => RefusalReason::MethodNotAllowed,
            Self::Malformed { .. }
            | Self::Invalid { .. }
            | Self::BadQuery(_)
            | Self::BodyCut
            | Self::BadSegment(_) => RefusalReason::Malformed,
            Self::InvalidName | Self::InvalidResourceName => RefusalReason::InvalidName,
            Self::ReservedName => RefusalReason::ReservedName,
            Self::ConfirmationRequired(_) => RefusalReason::ConfirmationRequired,
            Self::NameTaken(_) => RefusalReason::NameTaken,
            Self::Diverged => RefusalReason::MigrationsDiverged,
            Self::MigrationFailed { .. } => RefusalReason::MigrationFailed,
            Self::MigrationTimedOut { .. } => RefusalReason::MigrationTimedOut,
            Self::MigrationRefused { .. } => RefusalReason::MigrationRefused,
            Self::NotLoaded(refusal) => crate::load::refusal_reason(refusal.reason()),
            Self::StaticRefused(_) => RefusalReason::StaticRefused,
            Self::StaticFileMissing { .. } => RefusalReason::StaticFileMissing,
            Self::Sha256Mismatch => RefusalReason::Sha256Mismatch,
            Self::AmbiguousEmail(_) => RefusalReason::AmbiguousEmail,
            Self::ConfirmationNeeded { .. } => RefusalReason::ConfirmationNeeded,
            Self::LastContributor(_) | Self::LastContributorOf(_) => RefusalReason::LastContributor,
            Self::TooManyEntries { .. }
            | Self::TooMany(_)
            | Self::TooManyAdministrators(_)
            | Self::TooManyMembers(_) => RefusalReason::TooMany,
            Self::UnknownGroup(_) => RefusalReason::UnknownGroup,
            Self::LastAdministrator(_) => RefusalReason::LastAdministrator,
            Self::NoAdministrator => RefusalReason::NoAdministrator,
            Self::ServingChanged { .. } => RefusalReason::ServingChanged,
            Self::NoPreviousVersion { .. } => RefusalReason::NoPreviousVersion,
            Self::ChecksBusy => RefusalReason::Busy,
            Self::LoginFailed(_) => RefusalReason::LoginFailed,
            Self::StorageRefused(refused) => refused.reason(),
            Self::ConnectionIncomplete(_) => RefusalReason::ConnectionIncomplete,
            Self::ChangedMeanwhile(_) => RefusalReason::ChangedMeanwhile,
            Self::WrongKind(_) => RefusalReason::WrongKind,
            Self::PullFailed(PullFailed::TooLarge(_)) => RefusalReason::StructureTooLarge,
            Self::PullFailed(_) => RefusalReason::StructureUnavailable,
            Self::TooLarge(_) => RefusalReason::TooLarge,
            Self::TimedOut => RefusalReason::TimedOut,
            Self::Unavailable(_)
            | Self::Database(_)
            | Self::SignInUnreachable
            | Self::NoRandomness => RefusalReason::Unavailable,
            Self::Internal => RefusalReason::Internal,
        }
    }

    /// The sentence for a person: what the answer's `message` carries.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotSignedIn => {
                "not signed in: sign in with `vibe sign-in`, then ask again".to_owned()
            }
            Self::SetupRefused => {
                "the setup credential is used up, replaced or expired: run `vibe setup` again"
                    .to_owned()
            }
            Self::NotAnAdministrator => {
                "only Platform administrators may do this: ask one".to_owned()
            }
            Self::NotWithAToolCredential => {
                "a tool credential cannot make another: sign in again with `vibe sign-in`"
                    .to_owned()
            }
            Self::NotShared => "this Application is not shared with you: ask one of its Contributors to share it with you".to_owned(),
            Self::NotAContributor(what) => what.words().to_owned(),
            Self::NoGrant { resource, contact } => format!(
                "you hold no Grant on the Resource {resource}: ask {contact} for one, and do not build against {resource} until you have it"
            ),
            Self::NoToolCredential => "this request was not signed in with a tool credential, so there is none to end: send it with the credential in `Authorization: Bearer`".to_owned(),
            Self::OidcNotConnected => "OIDC is not connected: a Platform administrator connects it with `vibe admin connect-oidc`".to_owned(),
            Self::NoPath => "the API has no such path: its paths are /v1/me, /v1/installation, /v1/tool-credentials, /v1/tool-credentials/current, /v1/tool-sign-ins, /v1/oidc, /v1/applications, /v1/applications/<name>, /v1/applications/<name>/secrets, /v1/applications/<name>/secrets/<binding>, /v1/applications/<name>/jobs, /v1/applications/<name>/jobs/<id>, /v1/applications/<name>/drift, /v1/applications/<name>/versions, /v1/applications/<name>/versions/<number>, /v1/applications/<name>/versions/<number>/static, /v1/applications/<name>/source, /v1/applications/<name>/pushes, /v1/applications/<name>/git/<application_id>/info/refs, /v1/applications/<name>/git/<application_id>/git-upload-pack, /v1/applications/<name>/git/<application_id>/git-receive-pack, /v1/applications/<name>/static/missing, /v1/applications/<name>/static/files/<sha256>, /v1/applications/<name>/static/<application_id>/missing, /v1/applications/<name>/static/<application_id>/files/<sha256>, /v1/applications/<name>/go-back, /v1/applications/<name>/logs, /v1/applications/<name>/contributors, /v1/applications/<name>/sharing, /v1/applications/<name>/delete, /v1/admin/applications/<name>/restore, /v1/applications/<name>/disable, /v1/applications/<name>/enable, /v1/applications/<name>/history-keys/rotate, /v1/admin/applications, /v1/admin/drift, /v1/admin/resources, /v1/admin/resources/<name>, /v1/resources, /v1/resources/<name>, /v1/resources/<name>/grants, /v1/resources/<name>/grants/<group>, /v1/admin/grants, /v1/resources/<name>/structure, /v1/resources/<name>/connection, /v1/resources/<name>/location, /v1/outbound-hosts, /v1/outbound-hosts/<entry>, /v1/operation-log, /v1/administrators, /v1/groups, /v1/groups/<name>, /v1/groups/<name>/members, /v1/directory-groups, /v1/limits, /v1/limits/<name> and /v1/retention".to_owned(),
            Self::NoVersion => "no such Version: list the Application's Versions at /v1/applications/<name>/versions".to_owned(),
            Self::NoSource => "No hosted source matches this request. Check the Application and commit with vibe pushes.".to_owned(),
            Self::StandInSignIn => "this installation was started with --stand-in-sign-in, which cannot be on together with OIDC: start it without the stand-in to connect OIDC".to_owned(),
            Self::NoSecretKey(Sealing::ApplicationSecret) => "start the program with VIBE_SECRET_KEY before setting an Application Secret".to_owned(),
            Self::NoSecretKey(Sealing::Oidc) => "this installation was started without an installation's key (VIBE_SECRET_KEY), so it can keep no client secret: start it with one, then connect OIDC".to_owned(),
            Self::NoSecretKey(Sealing::OwnDatabase) => "a first Version makes the Application's own database, whose role passwords are sealed under the installation's key, and this program was started without it: start the program with VIBE_SECRET_KEY (32 random bytes in base64, as `openssl rand -base64 32` makes them), then send the Version again".to_owned(),
            Self::NoSecretKey(Sealing::Registration) => "a database Resource's logins are sealed under the installation's key, and this program was started without it: start the program with VIBE_SECRET_KEY (32 random bytes in base64, as `openssl rand -base64 32` makes them), then register the Resource again".to_owned(),
            Self::NoSecretKey(Sealing::Replacement) => "a database Resource's logins are sealed under the installation's key, and this program was started without it: start the program with VIBE_SECRET_KEY, then replace its logins".to_owned(),
            Self::SignInNotConfirmed => "no sign-in of the tool has been confirmed: this installation does not sign in through the browser".to_owned(),
            Self::MethodNotAllowed { method, allow } => {
                let methods: Vec<&str> = allow.iter().map(Method::as_str).collect();
                format!(
                    "this path does not take {method}: use {}",
                    methods.join(" or ")
                )
            }
            Self::Malformed { problem, form } => format!(
                "the body is not the JSON asked for ({}): send {form}",
                problem.words()
            ),
            Self::Invalid { problem, form } => {
                format!("the body is not the JSON asked for ({problem}): send {form}")
            }
            Self::BadQuery(words) | Self::BadSegment(words) => words.clone(),
            Self::InvalidName => "an Application's name is its subdomain: use 1 to 63 lower-case letters, digits and hyphens, not starting or ending with a hyphen, and not starting with xn--".to_owned(),
            Self::InvalidResourceName => "a Resource's name is 1 to 63 lower-case letters, digits and underscores, starting with a letter".to_owned(),
            Self::ReservedName => format!(
                "this name is one of the platform's own ({}): choose another",
                crate::origin::reserved_names_text()
            ),
            Self::ConfirmationRequired(name) => format!("Ask the Builder first. Deleting {name} stops it immediately. When the retention period ends, cleanup permanently removes the own database, Application private Storage, Secrets, Jobs and their history, Application Logs, Change history, Versions, static files and staged pieces, permissions, and the local hosted Git repository and its push records. Employees' own Git remotes are outside the platform and untouched. Backups may still contain copies made before removal. The retention period is 30 days by default, and a Platform administrator can set another period for future deletions. Only with the Builder's explicit agreement, confirm with --confirm {name}."),
            Self::NameTaken(Taken::Application) => {
                "an Application with this name exists: choose another name".to_owned()
            }
            Self::NameTaken(Taken::Resource) => {
                "a Resource with this name is registered: choose another name".to_owned()
            }
            Self::NameTaken(Taken::Group) => {
                "a Group of the platform with this name exists: choose another name".to_owned()
            }
            Self::Diverged => "the Version's migrations do not begin with exactly the previous Version's (the same names and texts, in the same order): send the Application's whole history of migrations, with new ones only at the end".to_owned(),
            Self::MigrationTimedOut { serving } => format!(
                "the Version's pending migrations exceeded their shared limit of {} seconds: nothing was applied{}; check for lock waits or slow statements and send the Version again",
                crate::own_db::MIGRATION_TIMEOUT.as_secs(),
                still_serves(*serving)
            ),
            Self::MigrationFailed { migration, code, serving, .. } => format!(
                "the migration {migration:?} failed in the database ({code}): nothing was applied{}; correct it and send the Version again",
                still_serves(*serving)
            ),
            Self::MigrationRefused { migration, rule, message, serving } => format!(
                "the migration {migration:?} breaks the platform's rule {rule}: {message}. Nothing was applied{}",
                still_serves(*serving)
            ),
            Self::AmbiguousEmail(email) => format!(
                "more than one person who signed in here has the email {email:?}: name the one you mean by their user id (`vibe whoami` shows it to them); nothing was changed"
            ),
            Self::ConfirmationNeeded { resource, page } => format!(
                "write to everyone means every person who can sign in to this installation could change what is in the Resource {resource} through any Application that declares it for writing: nothing was changed. A person confirms it at a terminal with `vibe admin grant {resource} --everyone --access write`, or on the Dashboard's page {page}"
            ),
            Self::LastContributor(removed) => format!(
                "removing {} would leave the Application with no Contributor: add another Contributor first (or in the same request); nothing was changed",
                described(removed)
            ),
            Self::TooManyEntries { list, added } => {
                let (most, what) = match list {
                    List::Contributors => (MAX_CONTRIBUTORS, "Contributors"),
                    List::SharedWith => (MAX_SHARED_WITH, "entries of whom it is shared with"),
                };
                format!(
                    "adding {} would give the Application more than {most} {what}: remove some in the same request, or share with a Group in place of many people; nothing was changed",
                    described(added)
                )
            }
            Self::LastAdministrator(removed) => format!(
                "removing {} would leave the installation with no administrator: add another first (or in the same request); nothing was changed",
                described(removed)
            ),
            Self::TooManyAdministrators(added) => format!(
                "adding {} would give the installation more than {} administrators: remove some in the same request, or name a Group in place of many people; nothing was changed",
                described(added),
                crate::administrators::MAX_ADMINISTRATORS
            ),
            Self::UnknownGroup(named) => format!(
                "no Group of the platform is named {:?}: Platform administrators make one with `vibe admin group create` or on the Dashboard's page of Groups, or name a Group from the directory without \"source\"; nothing was changed",
                named.stored_name()
            ),
            Self::NoGroup => "no such Group of the platform: `vibe groups` lists them".to_owned(),
            Self::NoLimit => format!(
                "no such limit: the limits are {}",
                crate::limits::LimitName::listed()
            ),
            Self::TooManyMembers(added) => format!(
                "adding {} would give the Group more than {} members: remove some in the same request; nothing was changed",
                described(added),
                crate::platform_groups::MAX_MEMBERS
            ),
            Self::LastContributorOf(applications) => format!(
                "removing the Group would leave {} with no Contributor: add another Contributor there first; nothing was changed",
                applications
                    .iter()
                    .map(|a| format!("the Application {:?}", a.as_str()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::NoAdministrator => "the list of administrators is empty and this connection names nobody: name a Platform administrator with --administrator-email, --administrator-user or --administrator-group (\"administrators\" in the body); nothing was changed".to_owned(),
            Self::ServingChanged { from, serving: Some(serving) } => format!(
                "Version {from} is not the serving Version: Version {serving} serves now (someone deployed or went back meanwhile). Look at the Application's Versions, then go back from Version {serving} if that is still what you want; nothing was changed"
            ),
            Self::ServingChanged { serving: None, .. } => "the Application has no Version, so none serves and there is nothing to go back from; nothing was changed".to_owned(),
            Self::NoPreviousVersion { from } => format!(
                "Version {from} serves and it is the Application's first: there is no Version before it, so nothing to go back to; nothing was changed"
            ),
            Self::TooMany(Full::Resources) => "the installation holds the 1,000 Resources it may hold: remove one before registering another".to_owned(),
            Self::TooMany(Full::Grants) => "the Resource holds the 1,000 Grants it may hold: revoke one that is no longer needed before giving another".to_owned(),
            Self::TooMany(Full::Groups) => format!(
                "the installation holds the {} Groups of the platform it may hold: remove one before making another; nothing was changed",
                crate::platform_groups::MAX_GROUPS
            ),
            Self::TooMany(Full::Jobs) => "the live Job limit has been reached: finish or cancel work before submitting more".to_owned(),
            Self::TooMany(Full::Secrets) => format!("this Application already has {} Secrets: remove one before setting another", crate::resource_name::MAX_NAMES),
            Self::TooMany(Full::Hosts) => format!(
                "the list holds {} hosts already, the most it takes: remove one with `vibe admin outbound remove <host>`, then add this one",
                crate::outbound::MOST
            ),
            Self::ChecksBusy => "two checks of a Resource's logins are running now: nothing was connected or stored; try again shortly".to_owned(),
            Self::LoginFailed(failures) => {
                let named: Vec<&str> = failures.iter().map(|f| f.login.word()).collect();
                format!(
                    "the {} login of the Resource cannot be used: nothing was stored. Look at the role and its password at the shared database, and at the host and port; then register the Resource again",
                    named.join(", ")
                )
            }
            Self::StorageRefused(refused) => refused.message().to_owned(),
            Self::ConnectionIncomplete(missing) => format!(
                "the Resource is not served, so a whole connection is needed: {} {} missing. Give the host, the port, the database and the read login, and the write and structure logins it should have",
                missing.join(", "),
                if missing.len() == 1 { "is" } else { "are" },
            ),
            Self::ChangedMeanwhile(Meanwhile::Logins) => "the Resource's logins changed between this replacement's check and its write: nothing was changed; ask again".to_owned(),
            Self::ChangedMeanwhile(Meanwhile::Location) => "the Resource's location changed between this change's finding and its write: nothing was changed; ask again".to_owned(),
            Self::WrongKind(WrongKind::IsStorage) => "this is a Storage Resource: its place is changed with `vibe admin resource location`".to_owned(),
            Self::WrongKind(WrongKind::IsDatabase) => "this is a database Resource, which has no location: its logins are replaced with PUT /v1/resources/<name>/connection".to_owned(),
            Self::PullFailed(PullFailed::Busy(name)) => format!(
                "{} pulls of the structure of {name} are running now: try again shortly",
                crate::resources::PULLS_AT_ONCE
            ),
            Self::PullFailed(PullFailed::TooLarge(name)) => format!(
                "the structure of {name} is larger than the 4 MiB a pull answers: ask its owner whether part of it can be kept in another database, or another Resource registered for the part you build against"
            ),
            Self::PullFailed(PullFailed::Time(name)) => format!(
                "reading the structure of {name} took longer than the 10 seconds a pull has: try again shortly; if it goes on, tell its owner"
            ),
            Self::PullFailed(PullFailed::Unreachable(name)) => format!(
                "the shared database of {name} cannot be reached or does not take the platform's login now: try again shortly; if it goes on, tell its owner"
            ),
            Self::Unavailable(Unavailable::ConnectionUnknown) => crate::oidc::connection::CHECKING_CONNECTION.to_owned(),
            Self::Unavailable(Unavailable::ReadingsBusy) => "readings for Platform administrators are running: try again shortly".to_owned(),
            Self::Unavailable(Unavailable::ReadingTookTooLong) => "the reading took too long (more than 10 seconds in the platform database) and was ended: narrow it, with since and until or another filter, and read again".to_owned(),
            Self::Unavailable(Unavailable::VersionsBusy) => "too many Versions are being applied at once on the platform: nothing of this one was applied; send it again shortly".to_owned(),
            Self::Unavailable(Unavailable::Git) => "Git verification is unavailable. Try again shortly.".to_owned(),
            Self::Unavailable(Unavailable::NoEngineForLoad) => "the platform could not load the bundle now (no engine process could be had for the Application): no Version was made; send it again shortly".to_owned(),
            Self::NotLoaded(refusal) => refusal.message(),
            Self::StaticRefused(refused) => static_refused_message(refused),
            Self::StaticFileMissing { digest, path } => format!(
                "the file {path:?} (sha256 {}) is not held for this Application's name: send the file for this Application first (`vibe deploy` does), then send the Version",
                digest.as_str()
            ),
            Self::Sha256Mismatch => "the bytes sent are not the file whose SHA-256 the path names: nothing was stored; send the file again (a file that changed on disk while it was read has a new SHA-256)".to_owned(),
            Self::Unavailable(Unavailable::OwnDatabase) => "the platform could not prepare the Application's own database: nothing was applied; try again shortly".to_owned(),
            Self::Unavailable(Unavailable::HistoryKeys) => "the Application's own database did not rotate its Change history keys now: try again shortly".to_owned(),
            Self::Unavailable(Unavailable::OwnDatabaseNotServed) => "the Application's own database is not served now, so nothing of this Version was applied or recorded: the program was started without the installation's key, or the own database's passwords cannot be read. A Platform administrator starts the program with VIBE_SECRET_KEY (32 random bytes in base64); with another key, the own database gets new passwords at its next use, and the Version can be sent again".to_owned(),
            Self::Unavailable(Unavailable::ResourceBusy(Stopped::Changing)) => "another change of this Resource is running now: nothing was changed; try again shortly".to_owned(),
            Self::Unavailable(Unavailable::ResourceBusy(Stopped::Removing)) => "another change of this Resource is running now: nothing was removed; try again shortly".to_owned(),
            Self::Unavailable(Unavailable::GrantsUnknown(name)) => format!(
                "the platform is finding out the Grants on the Resource {name} after a change of them whose answer was lost: try again shortly"
            ),
            Self::Unavailable(Unavailable::AdministratorsUnknown) => "the platform is finding out who its administrators are after a change of the list whose answer was lost: try again shortly".to_owned(),
            Self::Unavailable(Unavailable::GroupsUnknown) => "the platform is reading the Groups of the platform again after a change of their members whose answer was lost: try again shortly".to_owned(),
            Self::Unavailable(Unavailable::LoginsMovedWhileChecked) => "the Resource's logins changed while they were being checked: nothing was changed; ask again".to_owned(),
            Self::TooLarge(Bound::Small) => {
                "the body is larger than 64 KiB: send what this path takes".to_owned()
            }
            Self::BodyCut => "the body ended before its stated length: send the file again".to_owned(),
            Self::NoStaticFiles => "this Version has no static files".to_owned(),
            Self::TooLarge(Bound::File) => {
                "the file is larger than 25 MiB: a static file is at most 25 MiB".to_owned()
            }
            Self::TooLarge(Bound::Bundle) => {
                "the body is larger than 16 MiB: send a smaller bundle".to_owned()
            }
            Self::TimedOut => "the body did not arrive in time: send it again".to_owned(),
            Self::NoJob => "no such Job for this User and Application".to_owned(),
            Self::NoApplication => {
                "no such Application: create it with POST /v1/applications".to_owned()
            }
            Self::NoOwnDatabase => "this Application has no own database".to_owned(),
            Self::NoResource => "no such Resource: list them at /v1/resources".to_owned(),
            Self::Database(_) => {
                "the platform could not reach its database: try again shortly".to_owned()
            }
            Self::SignInUnreachable => "the company's sign-in cannot be asked for your Groups just now: try again shortly".to_owned(),
            Self::NoRandomness => {
                "the platform could not make a credential: try again shortly".to_owned()
            }
            Self::Internal => "the platform could not answer this request".to_owned(),
        }
    }

    /// What the answer carries beside its `reason` and its `message`.
    fn extras(&self) -> Extras<'_> {
        match self {
            Self::MigrationFailed {
                migration,
                code,
                message,
                ..
            } => Extras::MigrationFailed(MigrationFailed {
                migration: migration.clone(),
                code: code.clone(),
                database_message: message.clone(),
            }),
            Self::MigrationRefused {
                migration, rule, ..
            } => Extras::MigrationRefused(MigrationRefused {
                migration: migration.clone(),
                rule: (*rule).to_owned(),
            }),
            Self::AmbiguousEmail(email) => Extras::Email(EmailEntry {
                entry: EmailOnly {
                    email: email.clone(),
                },
            }),
            Self::ConfirmationNeeded { resource, page } => {
                Extras::Confirmation(ConfirmationAsked {
                    // Copied once each, into the refusal's body.
                    resource: Some(resource.clone()),
                    confirm: resource.as_str().to_owned(),
                    page: page.clone(),
                })
            }
            Self::LastContributor(entries)
            | Self::TooManyEntries { added: entries, .. }
            | Self::LastAdministrator(entries)
            | Self::TooManyMembers(entries)
            | Self::TooManyAdministrators(entries) => Extras::Entries(Listed {
                entries: entries.iter().map(EntryView::of).collect(),
            }),
            Self::UnknownGroup(named) => Extras::UnknownGroup(EntryNamed {
                entry: NamedView::of(named),
            }),
            Self::LastContributorOf(applications) => Extras::Applications(Applications {
                applications: applications.iter().map(ApplicationName::as_str).collect(),
            }),
            Self::LoginFailed(failures) => Extras::LoginFailed(LoginFailed {
                failed: failures
                    .iter()
                    .map(|failure| LoginFailure {
                        login: failure.login.word().to_owned(),
                        why: failure.why.word().to_owned(),
                    })
                    .collect(),
            }),
            Self::NotLoaded(refusal) => Extras::Load(refusal.members()),
            Self::StaticRefused(refused) => Extras::StaticRefused(StaticRefusedMembers {
                rule: refused.rule,
                path: refused.path.clone(),
            }),
            Self::StaticFileMissing { digest, path } => {
                Extras::StaticFileMissing(StaticFileMissingMembers {
                    sha256: digest.as_str().to_owned(),
                    path: path.clone(),
                })
            }
            Self::NoGrant { resource, contact } => Extras::NoGrant(NoGrant {
                // Copied once, into the refusal's body.
                resource: Some(resource.clone()),
                contact: contact.clone(),
            }),
            _ => Extras::Nothing(NoExtras {}),
        }
    }

    /// The answer, as [`Answer`] holds one.
    pub(crate) fn answer(&self) -> Answer {
        match self {
            // Also logs, once, as every other `503` of the database does.
            Self::Database(error) => Answer::unavailable(error),
            other => Answer::refusal(
                other.status(),
                other.reason(),
                &other.message(),
                other.extras(),
            ),
        }
    }
}

impl Contributing {
    fn words(self) -> &'static str {
        match self {
            Self::Lists => {
                "you are not a Contributor of this Application, and only its Contributors may change its Contributors and whom it is shared with: ask one of them"
            }
            Self::Source => {
                "Only Contributors can read or publish this Application's hosted source."
            }
            Self::ReadVersions => {
                "you are not a Contributor of this Application, and only its Contributors (and Platform administrators) read its Versions: ask one of them"
            }
            Self::SendVersion => {
                "you are not a Contributor of this Application: ask one of its Contributors to send the Version, or to add you"
            }
            Self::Delete => "only a Contributor of this Application may delete it",
            Self::GoBack => {
                "you are not a Contributor of this Application, and only its Contributors may change which Version serves: ask one of them"
            }
            Self::ReadLogs => {
                "you are not a Contributor of this Application, and only its Contributors and Platform administrators may read its logs: ask one of its Contributors"
            }
            Self::ReadSecrets => {
                "only this Application's Contributors and Platform administrators may list its Secrets"
            }
        }
    }
}

/// What a Version refused for its static files says: the rule, and the file
/// it is about.
fn static_refused_message(refused: &crate::static_site::Refused) -> String {
    use crate::static_site::StaticRule;
    let about = refused
        .path
        .as_deref()
        .map(|path| format!(" ({path:?})"))
        .unwrap_or_default();
    match refused.rule {
        StaticRule::Path => format!(
            "a path in static.files{about} is not a file's: it must be relative, with / between its parts, no empty part, no . or .. part, no control character or \\, and at most 1,024 bytes"
        ),
        StaticRule::FileTooLarge => format!("a file in static.files{about} is larger than 25 MiB"),
        StaticRule::TooManyFiles => "static.files lists more than 2,000 files".to_owned(),
        StaticRule::TooLarge => "the files in static.files add up to more than 100 MiB".to_owned(),
        StaticRule::Size => format!(
            "the size of a file in static.files{about} is not the size of the file held for its sha256: list the size of the file that was sent"
        ),
    }
}

/// What a refused Version's message says of the one serving: that it
/// still serves when one does, nothing when none does.
fn still_serves(serving: Option<u64>) -> String {
    serving
        .map(|n| format!(" and Version {n} still serves"))
        .unwrap_or_default()
}

/// Entries in a message: `the person <id>`, `the Group <Group>`,
/// `everyone`, each quoted as JSON quotes it, joined by commas.
fn described(entries: &[Entry]) -> String {
    let mut text = String::new();
    for (n, entry) in entries.iter().enumerate() {
        if n > 0 {
            text.push_str(", ");
        }
        match &entry.named {
            Named::User(id) => text.push_str(&format!("the person {:?}", id.as_str())),
            Named::Group(group) => text.push_str(&format!("the Group {:?}", group.as_str())),
            Named::PlatformGroup(group) => {
                text.push_str(&format!("the Group of the platform {:?}", group.as_str()));
            }
            Named::OddPlatformGroup(group) => {
                text.push_str(&format!("the Group of the platform {group:?}"));
            }
            Named::Everyone => text.push_str("everyone"),
            Named::OddUser(id) => text.push_str(&format!("the person {id:?}")),
            Named::OddGroup(group) => text.push_str(&format!("the Group {group:?}")),
            Named::Pending(address) => {
                text.push_str(&format!("the address {:?}", address.as_str()));
            }
            Named::OddPending(address) => text.push_str(&format!("the address {address:?}")),
        }
    }
    text
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = self.answer().into_response();
        if let Self::MethodNotAllowed { allow, .. } = &self {
            response
                .headers_mut()
                .insert(ALLOW, crate::route_table::allow_header(allow));
        }
        response
    }
}

/// An [`Answer`] as an HTTP response: JSON (not for `204`, which has no
/// body), and `retry-after` on a `503`.
pub(crate) fn answered(answer: Answer) -> hyper::Response<Whole<Bytes>> {
    let mut response = hyper::Response::new(Whole::new(answer.body));
    *response.status_mut() = answer.status;
    if answer.status != StatusCode::NO_CONTENT {
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    if answer.status == StatusCode::SERVICE_UNAVAILABLE {
        crate::theme::retry_after(response.headers_mut());
    }
    response
}

impl IntoResponse for Answer {
    fn into_response(self) -> Response {
        answered(self).map(Body::new)
    }
}

use crate::api_login::Unidentified;

impl Unidentified {
    /// The JSON answer; `None` for the plain-text `401`, which is the same
    /// on every host of the platform's own and is written by
    /// [`Unidentified::into_response`].
    pub(crate) fn answer(self) -> Option<Answer> {
        match self {
            Self::NotSignedIn => None,
            Self::Database(error) => Some(ApiError::Database(error).answer()),
            Self::SignInUnreachable => Some(ApiError::SignInUnreachable.answer()),
        }
    }
}

impl IntoResponse for Unidentified {
    fn into_response(self) -> Response {
        match self.answer() {
            Some(answer) => answer.into_response(),
            None => crate::sign_in::not_signed_in_refusal().map(Body::new),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    async fn read(response: Response) -> (StatusCode, hyper::HeaderMap, String) {
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.expect("a body").to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    #[tokio::test]
    async fn a_refusal_is_the_envelope_with_its_status_and_reason() {
        let (status, headers, body) = read(ApiError::NotAnAdministrator.into_response()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(headers[CONTENT_TYPE], "application/json");
        assert!(headers.get(ALLOW).is_none());
        assert_eq!(
            body,
            r#"{"error":{"reason":"not-an-administrator","message":"only Platform administrators may do this: ask one"}}"#
        );
    }

    #[tokio::test]
    async fn a_503_asks_to_try_again_and_a_405_says_what_the_path_takes() {
        let (status, headers, _) = read(ApiError::SignInUnreachable.into_response()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(headers["retry-after"], "10");
        let refused = ApiError::MethodNotAllowed {
            method: Method::POST,
            allow: Arc::from([Method::GET, Method::PUT]),
        };
        let (status, headers, body) = read(refused.into_response()).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(headers[ALLOW], "GET, PUT");
        assert!(headers.get("retry-after").is_none());
        assert!(body.contains("this path does not take POST: use GET or PUT"));
    }

    #[tokio::test]
    async fn the_plain_401_is_text_with_the_platforms_own_headers() {
        let (status, headers, body) = read(Unidentified::NotSignedIn.into_response()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(headers[CONTENT_TYPE], "text/plain; charset=utf-8");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, "Not signed in.\n");
    }

    #[test]
    fn every_status_has_its_reason_and_a_204_has_no_content_type() {
        let refused = [
            (ApiError::NotSignedIn, 401, "not-signed-in"),
            (ApiError::SetupRefused, 401, "not-signed-in"),
            (ApiError::NoToolCredential, 404, "not-found"),
            (ApiError::StandInSignIn, 409, "stand-in-sign-in"),
            (ApiError::TooLarge(Bound::Small), 413, "too-large"),
            (ApiError::TimedOut, 408, "timed-out"),
            (ApiError::NoRandomness, 503, "unavailable"),
            (ApiError::Internal, 500, "internal"),
        ];
        for (error, status, reason) in refused {
            assert_eq!(error.status().as_u16(), status, "{error}");
            assert_eq!(error.reason().word(), reason, "{error}");
        }
        let empty = answered(Answer {
            status: StatusCode::NO_CONTENT,
            body: Bytes::new(),
        });
        assert!(empty.headers().get(CONTENT_TYPE).is_none());
    }

    #[test]
    fn a_body_problem_names_a_member_and_never_a_value() {
        #[derive(Debug, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Asked {
            #[expect(dead_code, reason = "read only to be refused")]
            name: String,
        }
        let problem = |text: &str| {
            let mut reader = serde_json::Deserializer::from_str(text);
            serde_path_to_error::deserialize::<_, crate::open::ObjectOnly<Asked>>(&mut reader)
                .err()
                .map(|e| BodyProblem::of(e.inner(), e.path()))
        };
        assert_eq!(problem("{"), Some(BodyProblem::NotJson));
        assert_eq!(problem(""), Some(BodyProblem::NotJson));
        assert_eq!(problem("[1]"), Some(BodyProblem::NotAnObject));
        assert_eq!(problem("\"secret\""), Some(BodyProblem::NotAnObject));
        assert_eq!(problem("{}"), Some(BodyProblem::Missing("name".to_owned())));
        assert_eq!(
            problem(r#"{"name":"a","other":"secret"}"#),
            Some(BodyProblem::Unknown("other".to_owned()))
        );
        assert_eq!(
            problem(r#"{"name":"a","name":"b"}"#),
            Some(BodyProblem::Twice("name".to_owned()))
        );
        let cut = problem(r#"{"name":"secret-value-7" "#);
        assert_eq!(cut, Some(BodyProblem::NotJson));
        let wrong = problem(r#"{"name":7}"#).expect("refused");
        assert!(
            matches!(&wrong, BodyProblem::WrongType { path, .. } if path == "name"),
            "{wrong:?}"
        );
        assert!(
            wrong
                .words()
                .starts_with("name is not of the type asked for")
        );
        for text in [
            r#"{"name":"secret-value-7","x":1}"#,
            r#"{"name":["secret-value-7"]}"#,
        ] {
            let words = problem(text).map(|p| p.words()).unwrap_or_default();
            assert!(!words.contains("secret"), "{words}");
        }
    }
}
