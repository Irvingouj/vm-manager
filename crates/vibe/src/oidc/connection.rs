//! The OIDC connection (blackbox/CONTRACT.md, "Connecting OIDC"; ADR 0018):
//! the platform's registration at the identity provider, kept in the
//! platform database, its client secret sealed under the installation's key
//! (crate::credentials::seal, [`Use::ClientSecret`](super::seal::Use)).
//!
//! **Live.** The running program holds the connection in use in [`Live`]: a
//! short lock held only to clone or replace an `Arc`, never across an
//! await. A connection made (`PUT /v1/oidc`) is stored first, then put in
//! use with a fresh [`Provider`] (nothing of the earlier one's kept
//! configuration or keys); each request takes the connection in use when
//! it begins. Each stored connection has a generation, one more than the
//! one before under the row's lock, and the program takes one only over an
//! older one, so two connections made at once end with the later one in
//! use.
//!
//! **The administrators.** A connection names whom it adds to the
//! administrators' list (crate::administrators), in the same transaction as
//! it is stored; one that would leave the list empty is refused before the
//! provider is asked. The list is no part of the connection.
//!
//! **Over an earlier one.** When the issuer or the client id differ, every
//! session (with its Application sessions and codes), every tool
//! credential that came from a sign-in and every sign-in of the tool
//! awaiting an answer is deleted in the same transaction as the connection
//! is stored. Otherwise they stay, and their next renewal is made with the
//! new settings (the renewal takes the connection in use when it runs).

use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;

use crate::platform_db::Client;
use hyper::StatusCode;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::Oidc;
use super::directory::Kind as DirectoryKind;
use super::directory::{
    Ask, Columns, Directory, Endpoint, KeyProblem, Kid, Kind, Setting, StoredKey,
};
use super::provider::{Claim, Provider};
use super::settings::{self, DEFAULT_GROUPS_CLAIM, Settings};
use crate::administrators::{self, AddedBy, Applied, Change, Empty, Made};
use crate::answer::{Answer, RefusalReason};
use crate::bounded::AtMost;
use crate::calendar::Timestamp;
use crate::credentials::secret::ClientSecret;
use crate::hidden::HiddenText;
use crate::log;
use crate::open::ObjectOnly;
use crate::platform_db::{DbError, FromRow, PendingWrite, PlatformDatabase, Transaction, column};
use crate::read_back::{Read, ReadsBack};
use crate::trust::ConfigError;
use crate::user::UserId;
use crate::who::{Address, Asked as WhoAsked, Entry, EntryIn, EntryView, Takes};
use url::Url;

/// The longest client id taken, in bytes.
pub const MAX_CLIENT_ID: usize = 256;

/// The longest client secret taken, in bytes.
pub const MAX_CLIENT_SECRET: usize = 1024;

/// The longest Group (and claim name) taken, in bytes.
pub const MAX_GROUP: usize = 256;

/// The longest issuer or scopes taken, in bytes.
const MAX_TEXT: usize = 2048;

/// What `connected_by` says of a connection made with the setup credential.
pub const BY_SETUP: &str = "setup-credential";

/// The associated data of the sealed client secret: the digest of a fixed
/// label, so a value sealed for another use does not open as it.
fn binding() -> [u8; 32] {
    Sha256::digest(b"vm: the OIDC connection's client secret at rest").into()
}

/// The associated data of the sealed key of a Google directory.
fn key_binding() -> [u8; 32] {
    Sha256::digest(b"vm: the OIDC connection's directory key at rest").into()
}

/// A connection as the platform database holds it.
pub struct Stored {
    pub issuer: String,
    pub client_id: String,
    /// Sealed.
    pub client_secret: Vec<u8>,
    pub groups_claim: String,
    pub scopes: Vec<String>,
    pub connected_at: Timestamp,
    pub connected_by: String,
    pub generation: i64,
    /// Where a person's Groups come from; none: the claim alone.
    pub directory: Option<StoredDirectory>,
}

/// A connection's directory as the platform database holds it.
pub struct StoredDirectory {
    pub kind: Kind,
    pub ask: Option<Ask>,
    pub endpoint: Option<String>,
    /// The key's private half, sealed (Google).
    pub sealed: Option<Vec<u8>>,
    pub client_email: Option<String>,
    pub key_id: Option<Kid>,
    pub token_uri: Option<Url>,
    pub subject: Option<String>,
}

/// A connection's directory as `GET /v1/oidc` and `PUT`'s answer say it:
/// what an administrator needs to tell which key is in use, and nothing
/// that signs.
#[derive(Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DirectoryView {
    Entra {
        ask: Ask,
    },
    Google {
        client_email: String,
        key_id: Kid,
        subject: Option<String>,
    },
}

impl StoredDirectory {
    /// What is answered of it. Copied once a read of the connection, a
    /// few short texts.
    pub fn view(&self) -> DirectoryView {
        match self.kind {
            Kind::Entra => DirectoryView::Entra {
                ask: self.ask.unwrap_or(Ask::WhenElsewhere),
            },
            Kind::Google => DirectoryView::Google {
                client_email: self.client_email.clone().unwrap_or_default(),
                key_id: self.key_id.clone().unwrap_or_default(),
                subject: self.subject.clone(),
            },
        }
    }
}

impl Stored {
    /// What `GET /v1/oidc` and `PUT /v1/oidc` answer: never the secret.
    pub fn view(&self) -> ConnectionView<'_> {
        ConnectionView {
            administrators: None,
            groups_read: None,
            client_id: &self.client_id,
            connected_at: self.connected_at,
            connected_by: &self.connected_by,
            groups_claim: &self.groups_claim,
            issuer: &self.issuer,
            scopes: &self.scopes,
            directory: self.directory.as_ref().map(StoredDirectory::view),
        }
    }
}

/// What `GET /v1/oidc` and `PUT /v1/oidc` answer (members in the order they
/// are written, by name): `PUT`'s with the administrators' list as it is
/// after, `GET`'s with how people's Groups were read.
#[derive(Serialize)]
pub struct ConnectionView<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    administrators: Option<Vec<EntryView<'a>>>,
    client_id: &'a str,
    connected_at: Timestamp,
    connected_by: &'a str,
    groups_claim: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    groups_read: Option<GroupsCounts>,
    issuer: &'a str,
    scopes: &'a [String],
    directory: Option<DirectoryView>,
}

impl<'a> ConnectionView<'a> {
    /// With how many people's Groups were read in each state (`GET`).
    #[must_use]
    pub fn with_counts(mut self, counts: GroupsCounts) -> Self {
        self.groups_read = Some(counts);
        self
    }

    /// With the administrators' list (`PUT`).
    #[must_use]
    pub fn with_administrators(mut self, list: &'a [Entry]) -> Self {
        self.administrators = Some(list.iter().map(EntryView::of).collect());
        self
    }
}

/// The people who have signed in, counted by the state their Groups were
/// read in at their last sign-in or renewal (blackbox/CONTRACT.md, "Group
/// information that is missing is said"). Someone who has not signed in
/// since the state was kept is in none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct GroupsCounts {
    pub read: i64,
    pub elsewhere: i64,
    pub unreadable: i64,
    pub absent: i64,
    pub asked: i64,
    pub refused: i64,
}

impl FromRow for GroupsCounts {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            read: column(row, "read")?,
            elsewhere: column(row, "elsewhere")?,
            unreadable: column(row, "unreadable")?,
            absent: column(row, "absent")?,
            asked: column(row, "asked")?,
            refused: column(row, "refused")?,
        })
    }
}

/// The counts of [`GroupsCounts`], read.
pub async fn groups_counts(database: &PlatformDatabase) -> Result<GroupsCounts, DbError> {
    let row = database
        .pool()
        .run(async |client: &mut Client| {
            client
                .query_one(
                    "SELECT count(*) FILTER (WHERE groups_read = 'read') AS read,
                            count(*) FILTER (WHERE groups_read = 'elsewhere') AS elsewhere,
                            count(*) FILTER (WHERE groups_read = 'unreadable') AS unreadable,
                            count(*) FILTER (WHERE groups_read = 'absent') AS absent,
                            count(*) FILTER (WHERE groups_read = 'asked') AS asked,
                            count(*) FILTER (WHERE groups_read = 'refused') AS refused
                       FROM users",
                    &[],
                )
                .await
                .map_err(DbError::from)
        })
        .await?;
    GroupsCounts::from_row(&row)
}

/// What the directory answered last to a person it refused: the status and
/// its code (empty when the answer had none).
#[derive(Debug, PartialEq, Eq)]
pub struct LastRefusal {
    pub status: i32,
    pub code: String,
}

/// Whether an entry (a Grant, a sharing, a Contributor, an administrator)
/// names a Group of the source `directory`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectoryEntries {
    None,
    Some,
}

/// What the installation's page says beside the directory.
#[derive(Debug, PartialEq, Eq)]
pub struct DirectoryNotes {
    /// What the directory answered last to somebody now `refused`.
    pub refused: Option<LastRefusal>,
    pub entries: DirectoryEntries,
}

impl FromRow for DirectoryNotes {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        let status: Option<i32> = column(row, "status")?;
        let code: Option<String> = column(row, "code")?;
        let entries: bool = column(row, "entries")?;
        Ok(Self {
            refused: status.map(|status| LastRefusal {
                status,
                code: code.unwrap_or_default(),
            }),
            entries: if entries {
                DirectoryEntries::Some
            } else {
                DirectoryEntries::None
            },
        })
    }
}

/// [`DirectoryNotes`], read in one statement.
pub async fn directory_notes(database: &PlatformDatabase) -> Result<DirectoryNotes, DbError> {
    let row = database
        .pool()
        .run(async |client: &mut Client| {
            client
                .query_one(
                    "SELECT last.status, last.code,
                            (EXISTS (SELECT 1 FROM grants WHERE grants.kind = 'group')
                             OR EXISTS (SELECT 1 FROM application_entries
                                         WHERE application_entries.kind = 'group')
                             OR EXISTS (SELECT 1 FROM administrators
                                         WHERE administrators.kind = 'group')) AS entries
                       FROM (VALUES (1)) AS one (n)
                       LEFT JOIN LATERAL (
                            SELECT directory_refused_status AS status,
                                   directory_refused_code AS code
                              FROM users
                             WHERE groups_read = 'refused'
                               AND directory_refused_status IS NOT NULL
                             ORDER BY users.updated_at DESC
                             LIMIT 1) AS last ON true",
                    &[],
                )
                .await
                .map_err(DbError::from)
        })
        .await?;
    DirectoryNotes::from_row(&row)
}

/// The columns [`Stored`] reads, each by its label.
macro_rules! COLUMNS {
    () => {
        concat!(
            "issuer, client_id, client_secret, groups_claim, scopes, connected_at, connected_by, generation,
             directory_kind, directory_ask, directory_endpoint, google_key, google_client_email,
             google_key_id, google_token_uri, google_subject"
        )
    };
}

/// The connection before a replacement: `issuer`, `client_id` and the
/// kind of its directory.
struct Earlier {
    issuer: String,
    client_id: String,
    directory: Option<Kind>,
    endpoint: Option<String>,
    client_email: Option<String>,
    subject: Option<String>,
}

/// What says which directory a connection is of: its identity provider,
/// and, for a directory that is asked, its kind, its endpoint, and for
/// Google the key's account and the person it acts as.
struct DirectoryOf<'a> {
    issuer: &'a str,
    kind: Option<Kind>,
    endpoint: Option<&'a str>,
    client_email: Option<&'a str>,
    subject: Option<&'a str>,
}

/// Whether the connection `now` is of another directory than `earlier`:
/// then the ids of the directory Groups the platform was told mean nothing
/// in it (blackbox/CONTRACT.md, "the directory behind it"). Another client
/// id or secret alone, or the same key put again, is the same directory.
fn is_another_directory(earlier: &Earlier, now: &DirectoryOf<'_>) -> bool {
    earlier.directory != now.kind
        || earlier.issuer != now.issuer
        || earlier.endpoint.as_deref() != now.endpoint
        || earlier.client_email.as_deref() != now.client_email
        || earlier.subject.as_deref() != now.subject
}

impl FromRow for Earlier {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            issuer: column(row, "issuer")?,
            client_id: column(row, "client_id")?,
            directory: column(row, "directory_kind")?,
            endpoint: column(row, "directory_endpoint")?,
            client_email: column(row, "google_client_email")?,
            subject: column(row, "google_subject")?,
        })
    }
}

impl FromRow for Stored {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            issuer: column(row, "issuer")?,
            client_id: column(row, "client_id")?,
            client_secret: column(row, "client_secret")?,
            groups_claim: column(row, "groups_claim")?,
            scopes: column(row, "scopes")?,
            connected_at: column(row, "connected_at")?,
            connected_by: column(row, "connected_by")?,
            generation: column(row, "generation")?,
            directory: match column::<Option<Kind>>(row, "directory_kind")? {
                None => None,
                Some(kind) => Some(StoredDirectory {
                    kind,
                    ask: column(row, "directory_ask")?,
                    endpoint: column(row, "directory_endpoint")?,
                    sealed: column(row, "google_key")?,
                    client_email: column(row, "google_client_email")?,
                    key_id: column::<Option<String>>(row, "google_key_id")?.map(Kid::new),
                    token_uri: column::<Option<String>>(row, "google_token_uri")?
                        .and_then(|text| Url::parse(&text).ok()),
                    subject: column(row, "google_subject")?,
                }),
            },
        })
    }
}

/// The connection the platform database holds, if any.
pub async fn read(database: &PlatformDatabase) -> Result<Option<Stored>, DbError> {
    let row = database
        .pool()
        .run(async |client: &mut Client| {
            client
                .query_opt(
                    concat!("SELECT ", COLUMNS!(), " FROM oidc_connection WHERE id = 1"),
                    &[],
                )
                .await
                .map_err(DbError::from)
        })
        .await?;
    row.as_ref().map(Stored::from_row).transpose()
}

/// Who makes a connection.
#[derive(Clone, Copy)]
pub enum By<'a> {
    /// The setup credential whose SHA-256 this is.
    Setup(&'a [u8; 32]),
    /// A Platform administrator.
    User(&'a UserId),
}

impl By<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Setup(_) => BY_SETUP,
            Self::User(id) => id.as_str(),
        }
    }

    /// Who adds the entries the connection names.
    fn adding(&self) -> administrators::By<'_> {
        match self {
            Self::Setup(_) => administrators::By::Agent(AddedBy::SetupCredential),
            Self::User(id) => administrators::By::User(id),
        }
    }
}

/// A connection in use: its settings, its provider and its directory.
pub struct Connected {
    pub settings: Arc<Settings>,
    pub provider: Arc<Provider>,
    /// None: the claim alone.
    pub directory: Option<Directory>,
}

impl Connected {
    /// The error is a message for the operator.
    pub fn new(settings: Settings, directory: Option<Setting>) -> Result<Self, ConfigError> {
        let settings = Arc::new(settings);
        // Entra asked for every person: the claim is not read at all.
        let claim = match &directory {
            Some(Setting::Entra {
                ask: Ask::Always, ..
            }) => Claim::NotRead,
            Some(
                Setting::Entra {
                    ask: Ask::WhenElsewhere,
                    ..
                }
                | Setting::Google { .. },
            )
            | None => Claim::Read,
        };
        Ok(Self {
            provider: Arc::new(Provider::new(Arc::clone(&settings), claim)?),
            settings,
            directory: directory.map(Directory::new).transpose()?,
        })
    }
}

/// The settings used for an exchange stay paired with their stored
/// generation. Only Live can issue a snapshot to a callback or renewal.
pub(super) struct Pinned {
    generation: i64,
    connected: Arc<Connected>,
}

impl Pinned {
    pub(super) fn connection(&self) -> &Connected {
        &self.connected
    }

    pub(super) fn generation(&self) -> i64 {
        self.generation
    }

    /// Acquire after any binding locks and before the session row. A
    /// replacement takes the generation and connection locks in that order.
    pub(super) async fn lock(&self, transaction: &Transaction<'_>) -> Result<(), DbError> {
        let row = transaction
            .query_opt(
                "SELECT generation FROM oidc_connection WHERE id = 1 AND generation = $1 FOR SHARE",
                &[&self.generation],
            )
            .await?;
        row.ok_or_else(|| DbError::unexpected("the OIDC connection changed during sign-in"))?;
        Ok(())
    }
}

/// A loss can recur at the same generation if an earlier attempt rolled
/// back. The read-back must still belong to this particular loss.
struct Loss {
    generation: i64,
}

#[derive(Default)]
enum State {
    #[default]
    NotConfigured,
    Ready(Pinned),
    Unknown(Arc<Loss>),
}

pub(crate) const CHECKING_CONNECTION: &str =
    "the platform is checking the OIDC connection after a change: try again shortly";

/// Routing can distinguish an installation with no provider from one
/// waiting to learn which settings committed, without seeing any settings.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    NotConfigured,
    Ready,
    RecoveringFirst,
    RecoveringReplacement,
}

impl Status {
    pub(super) fn recovering(self) -> bool {
        match self {
            Self::NotConfigured | Self::Ready => false,
            Self::RecoveringFirst | Self::RecoveringReplacement => true,
        }
    }
}

#[derive(Default)]
pub struct Live(RwLock<State>);

impl Live {
    pub(super) fn get(&self) -> Option<Arc<Connected>> {
        self.pin().map(|pin| pin.connected)
    }

    pub(super) fn pin(&self) -> Option<Pinned> {
        match &*self.0.read() {
            State::Ready(current) => Some(Pinned {
                generation: current.generation,
                connected: Arc::clone(&current.connected),
            }),
            State::NotConfigured | State::Unknown(_) => None,
        }
    }

    pub(super) fn status(&self) -> Status {
        match &*self.0.read() {
            State::NotConfigured => Status::NotConfigured,
            State::Ready(_) => Status::Ready,
            // Generation one is the initial INSERT. Either outcome of
            // any subsequent write still leaves OIDC configured.
            State::Unknown(loss) if loss.generation == 1 => Status::RecoveringFirst,
            State::Unknown(_) => Status::RecoveringReplacement,
        }
    }

    fn set(&self, current: Pinned) {
        let mut state = self.0.write();
        if state.accepts(current.generation) {
            *state = State::Ready(current);
        }
    }

    fn lost(&self, generation: i64) {
        let mut state = self.0.write();
        if state.accepts(generation) {
            *state = State::Unknown(Arc::new(Loss { generation }));
        }
    }
}

impl State {
    fn accepts(&self, generation: i64) -> bool {
        match self {
            Self::NotConfigured => true,
            Self::Ready(current) => generation > current.generation,
            Self::Unknown(lost) => generation >= lost.generation,
        }
    }
}

impl ReadsBack for Oidc {
    async fn read_back(&self) -> Read {
        let loss = match &*self.live.0.read() {
            State::Unknown(loss) => Arc::clone(loss),
            _ => return Read::Done,
        };
        let Ok(stored) = self.read_settled().await else {
            return Read::Again;
        };
        let recovered = match stored {
            None => State::NotConfigured,
            Some(stored) => match self.open_stored(&stored) {
                Ok(Some(connection)) => State::Ready(connection),
                Ok(None) | Err(_) => return Read::Again,
            },
        };
        let mut state = self.live.0.write();
        if let State::Unknown(current) = &*state
            && Arc::ptr_eq(current, &loss)
        {
            *state = recovered;
        }
        Read::Done
    }
}

/// A connection asked for, checked.
struct Asked {
    settings: Settings,
    directory: Option<Setting>,
    /// Whom it adds to the administrators' list, in the body's order.
    administrators: Vec<WhoAsked>,
}

/// The most entries `administrators` holds.
const MAX_NAMED: usize = 100;

/// The body of `PUT /v1/oidc`, read: an object with exactly these members.
/// It holds the client secret, so it has no `Debug`, and no message about it
/// repeats anything of it.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionBody {
    issuer: String,
    client_id: String,
    client_secret: crate::hidden::HiddenText,
    #[serde(default, deserialize_with = "crate::who::given")]
    administrators: Option<AtMost<MAX_NAMED, ObjectOnly<EntryIn>>>,
    groups_claim: Option<String>,
    scopes: Option<String>,
    #[serde(default)]
    directory: Option<ObjectOnly<DirectoryBody>>,
}

/// `directory` of `PUT /v1/oidc`: the members of every kind, each checked
/// against the kind ([`check_directory`]). The key is held hidden from the
/// moment it is read, as its file's JSON text.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryBody {
    kind: DirectoryKind,
    #[serde(default)]
    ask: Option<Ask>,
    #[serde(default, deserialize_with = "key_text")]
    key: Option<HiddenText>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
}

/// The key file's JSON as it was sent, hidden (its size is checked on
/// this text).
fn key_text<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<HiddenText>, D::Error> {
    let raw: Option<Box<serde_json::value::RawValue>> =
        serde::Deserialize::deserialize(deserializer)?;
    Ok(raw.map(|raw| HiddenText::new(String::from(Box::<str>::from(raw)))))
}

/// What the body `PUT /v1/oidc` takes looks like, for the answer to one that
/// does not.
pub const FORM: &str = r#"{ "issuer": "<URL>", "client_id": "<id>", "client_secret": "<secret>", "administrators": [ { "user": "<user id>" } | { "group": "<Group>" } | { "email": "<address>" }, ... ] (optional, 1 to 100), "groups_claim": "<claim>" (optional), "scopes": "<scope> <scope> ..." (optional), "directory": { "kind": "entra", "ask": "when-elsewhere" | "always" } | { "kind": "google", "key": { <the service account's key file> }, "subject": "<address>" (optional) } (optional; each may have "endpoint": "<URL>") }"#;

fn malformed(problem: &str) -> Answer {
    Answer::error(
        StatusCode::BAD_REQUEST,
        RefusalReason::Malformed,
        &format!("the body is not the JSON asked for ({problem}): send {FORM}"),
    )
}

/// The body of `PUT /v1/oidc`, checked; the refusal when it is not valid. No
/// message repeats anything of the body: it holds the client secret.
fn check_body(body: ConnectionBody) -> Result<Asked, Answer> {
    let issuer = body.issuer.as_str();
    let client_id = body.client_id.as_str();
    let client_secret = body.client_secret.as_str();
    let groups_claim = body.groups_claim.as_deref();
    let scopes = body.scopes.as_deref();
    if !crate::resources::fits_text(client_id, MAX_CLIENT_ID) {
        return Err(malformed(
            "client_id must be 1 to 256 bytes without control characters",
        ));
    }
    if !crate::resources::fits_text(client_secret, MAX_CLIENT_SECRET) {
        return Err(malformed(
            "client_secret must be 1 to 1,024 bytes without control characters",
        ));
    }
    if groups_claim.is_some_and(|claim| !crate::resources::fits_text(claim, MAX_GROUP)) {
        return Err(malformed(
            "groups_claim must be 1 to 256 bytes without control characters",
        ));
    }
    if scopes.is_some_and(|s| s.len() > MAX_TEXT || s.chars().any(char::is_control)) {
        return Err(malformed(
            "scopes must be one string of scopes separated by spaces",
        ));
    }
    if issuer.len() > MAX_TEXT {
        return Err(invalid_issuer("it is longer than 2,048 bytes"));
    }
    let mut administrators = Vec::new();
    if let Some(AtMost(entries)) = body.administrators {
        if entries.is_empty() || entries.len() > MAX_NAMED {
            return Err(malformed("administrators must be 1 to 100 entries"));
        }
        for (index, ObjectOnly(entry)) in entries.into_iter().enumerate() {
            administrators.push(
                entry
                    .read(Takes::Administrators)
                    .map_err(|problem| malformed(&format!("administrators[{index}]: {problem}")))?,
            );
        }
    }
    settings::check_issuer(issuer).map_err(invalid_issuer)?;
    let directory = body
        .directory
        .map(|ObjectOnly(directory)| check_directory(directory))
        .transpose()?;
    Ok(Asked {
        directory,
        settings: Settings {
            issuer: issuer.to_owned(),
            client_id: client_id.to_owned(),
            client_secret: ClientSecret::new(client_secret.to_owned()),
            groups_claim: groups_claim.unwrap_or(DEFAULT_GROUPS_CLAIM).to_owned(),
            scopes: settings::scopes(scopes),
        },
        administrators,
    })
}

/// `directory` of the body, checked: `400` `malformed` for a member its
/// kind does not have, a key that is no service account's or a subject
/// that is no address; `400` `invalid-endpoint` for an address that is not
/// `https`, nor `http` on a loopback address.
fn check_directory(body: DirectoryBody) -> Result<Setting, Answer> {
    match body.kind {
        Kind::Entra => {
            if body.key.is_some() || body.subject.is_some() {
                return Err(malformed(
                    "directory: entra has kind, ask and endpoint, not key or subject",
                ));
            }
            let endpoint = Endpoint::of(body.endpoint, Kind::Entra).ok_or_else(invalid_endpoint)?;
            Ok(Setting::Entra {
                ask: body.ask.unwrap_or(Ask::WhenElsewhere),
                endpoint,
            })
        }
        Kind::Google => {
            if body.ask.is_some() {
                return Err(malformed(
                    "directory: google has kind, key, subject and endpoint, not ask",
                ));
            }
            let Some(text) = body.key else {
                return Err(malformed(
                    "directory: google needs the service account's key",
                ));
            };
            let key = match StoredKey::from_file(&text) {
                Ok(key) => key,
                Err(KeyProblem::TokenUri) => return Err(invalid_endpoint()),
                Err(problem) => {
                    return Err(malformed(&format!(
                        "directory.key is not a service account's key: {problem}"
                    )));
                }
            };
            if let Some(subject) = &body.subject
                && Address::check(subject).is_err()
            {
                return Err(malformed("directory.subject is not an address"));
            }
            let endpoint =
                Endpoint::of(body.endpoint, Kind::Google).ok_or_else(invalid_endpoint)?;
            Ok(Setting::Google {
                key: Box::new(key),
                subject: body.subject,
                endpoint,
            })
        }
    }
}

fn invalid_endpoint() -> Answer {
    Answer::error(
        StatusCode::BAD_REQUEST,
        RefusalReason::InvalidEndpoint,
        "a directory's endpoint or its key's token_uri cannot be used: give an https address, or an http one on a loopback host (127.0.0.1, [::1], localhost), with no user, query or fragment",
    )
}

fn invalid_issuer(why: impl std::fmt::Display) -> Answer {
    Answer::error(
        StatusCode::BAD_REQUEST,
        RefusalReason::InvalidIssuer,
        &format!(
            "the issuer cannot be used ({why}): give https://<host>..., or http:// on a loopback host (127.0.0.1, [::1], localhost), with no user, query or fragment"
        ),
    )
}

/// Why a connection asked for was not taken, when the API says it in its
/// own words (crate::api); nothing was changed.
#[derive(Debug)]
pub enum NotConnected {
    /// The setup credential named was not the live one when the connection
    /// was stored (used up, replaced or expired in between): `401`.
    SetupUsedUp,
    /// The administrators' list would be empty: `409` `no-administrator`.
    NoAdministrator,
    /// More than one person has this address: `409` `ambiguous-email`.
    AmbiguousEmail(String),
    /// The list would hold more than 100: `409` `too-many`, with the
    /// entries it would have added.
    TooMany(Vec<Entry>),
    /// A Group of the platform named that is not there: `422`
    /// `unknown-group`.
    UnknownGroup(crate::who::Named),
}

/// What storing a connection came to.
enum Storing {
    Stored(Box<Stored>, Made),
    NotConnected(NotConnected),
}

log::record_type! {
    /// The platform could not prepare its calls to the identity provider.
    OidcConnectFailed = "oidc-connect-failed", Warn { error: String }
}

log::record_type! {
    /// An OIDC connection was stored and put in use (nothing of the secret).
    OidcConnected<'a> = "oidc-connected", Info {
        issuer: &'a str,
        client_id: &'a str,
        by: &'a str,
    }
}

impl Oidc {
    /// Takes the connection the platform database holds into use, at
    /// start; `false` when its client secret or its directory's key does
    /// not open with this installation's key (it was made under another).
    pub fn take_stored(&self, stored: &Stored) -> Result<bool, ConfigError> {
        let Some(connection) = self.open_stored(stored)? else {
            return Ok(false);
        };
        self.live.set(connection);
        Ok(true)
    }

    /// Every replacement locks this permanent row before touching the
    /// settings, even for the first INSERT. Read the connection in a fresh
    /// statement snapshot while the lock is held.
    async fn read_settled(&self) -> Result<Option<Stored>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // A read that took only locks need not wait for replication.
                transaction
                    .batch_execute("SET LOCAL synchronous_commit = off")
                    .await?;
                transaction
                    .query_one(
                        "SELECT generation FROM administrators_generation
                          WHERE id = 1 FOR SHARE NOWAIT",
                        &[],
                    )
                    .await?;
                let row = transaction
                    .query_opt(
                        concat!("SELECT ", COLUMNS!(), " FROM oidc_connection WHERE id = 1"),
                        &[],
                    )
                    .await?;
                transaction.commit().await?;
                row.as_ref().map(Stored::from_row).transpose()
            })
            .await
    }

    fn open_stored(&self, stored: &Stored) -> Result<Option<Pinned>, ConfigError> {
        let Some(secret) = self
            .client_secrets
            .open_bytes(&stored.client_secret, &binding())
            .and_then(|plain| String::from_utf8(plain).ok())
        else {
            return Ok(None);
        };
        let directory = match &stored.directory {
            None => None,
            Some(directory) => match self.stored_directory(directory) {
                Some(setting) => Some(setting),
                None => return Ok(None),
            },
        };
        let connected = Connected::new(
            Settings {
                issuer: stored.issuer.clone(),
                client_id: stored.client_id.clone(),
                client_secret: ClientSecret::new(secret),
                groups_claim: stored.groups_claim.clone(),
                scopes: stored.scopes.clone(),
            },
            directory,
        )?;
        Ok(Some(Pinned {
            generation: stored.generation,
            connected: Arc::new(connected),
        }))
    }

    /// The directory of a stored connection, its key opened; none when it
    /// does not open or read.
    fn stored_directory(&self, stored: &StoredDirectory) -> Option<Setting> {
        let endpoint = Endpoint::of(stored.endpoint.clone(), stored.kind)?;
        match stored.kind {
            Kind::Entra => Some(Setting::Entra {
                ask: stored.ask.unwrap_or(Ask::WhenElsewhere),
                endpoint,
            }),
            Kind::Google => {
                // The PEM's bytes, as the client secret's are sealed.
                let private_key = self
                    .client_secrets
                    .open_bytes(stored.sealed.as_deref()?, &key_binding())
                    .and_then(|plain| String::from_utf8(plain).ok())
                    .map(HiddenText::new)?;
                let key = StoredKey::from_parts(
                    stored.client_email.clone()?,
                    stored.key_id.clone()?,
                    stored.token_uri.as_ref()?.as_str(),
                    private_key,
                )
                .ok()?;
                Some(Setting::Google {
                    key: Box::new(key),
                    subject: stored.subject.clone(),
                    endpoint,
                })
            }
        }
    }

    /// `PUT /v1/oidc`, once who asks has been let through and the program
    /// can take a connection: the body (`400`), the provider (`422`), then
    /// the connection stored and put in use. A refusal changes nothing.
    pub async fn connect(
        self: &Arc<Self>,
        body: ConnectionBody,
        by: By<'_>,
    ) -> Result<Answer, NotConnected> {
        let asked = match check_body(body) {
            Ok(asked) => asked,
            Err(refused) => return Ok(refused),
        };
        // A connection that names nobody over an empty list is refused
        // before the provider is asked (it is asked again, under the list's
        // lock, when the connection is stored).
        if asked.administrators.is_empty() {
            let empty = self
                .database
                .pool()
                .run(async |client: &mut Client| administrators::is_empty(client).await)
                .await;
            match empty {
                Ok(true) => return Err(NotConnected::NoAdministrator),
                Ok(false) => {}
                Err(error) => return Ok(Answer::unavailable(&error)),
            }
        }
        // The key is sealed before it goes into the connection's
        // directory: the columns and the sealed key are what is stored.
        let sealed_key = match asked.directory.as_ref().and_then(Setting::private_key) {
            None => None,
            Some(private_key) => {
                // The PEM's bytes, as the client secret's are sealed.
                match self
                    .client_secrets
                    .seal_bytes(private_key.as_str().as_bytes().to_vec(), &key_binding())
                {
                    Some(sealed) => Some(sealed),
                    None => {
                        log::report(&crate::random::RandomnessFailed {
                            wanted: crate::random::Wanted::OidcConnection,
                        });
                        return Ok(Answer::error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            RefusalReason::Unavailable,
                            "the platform could not seal the directory's key: try again shortly",
                        ));
                    }
                }
            }
        };
        let columns = asked
            .directory
            .as_ref()
            .map(|setting| Owned::of(&setting.columns()));
        let connected = match Connected::new(asked.settings, asked.directory) {
            Ok(connected) => connected,
            Err(message) => {
                log::report(&OidcConnectFailed {
                    error: message.to_string(),
                });
                return Ok(Answer::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    RefusalReason::Unavailable,
                    "the platform could not prepare its calls to the identity provider: try again shortly",
                ));
            }
        };
        // The provider is asked first; the configuration fetched is kept
        // by the provider that goes into use.
        if let Err(problem) = connected.provider.configuration(None).await {
            return Ok(Answer::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                RefusalReason::IdentityProviderUnusable,
                &format!(
                    "the identity provider at {} cannot be used: {}. Nothing was changed",
                    connected.settings.issuer,
                    problem.reason()
                ),
            ));
        }
        let Some(sealed) = self.client_secrets.seal_bytes(
            connected
                .settings
                .client_secret
                .expose()
                .as_bytes()
                .to_vec(),
            &binding(),
        ) else {
            log::report(&crate::random::RandomnessFailed {
                wanted: crate::random::Wanted::OidcConnection,
            });
            return Ok(Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                RefusalReason::Unavailable,
                "the platform could not seal the client secret: try again shortly",
            ));
        };
        let change = Change {
            add: asked.administrators,
            remove: Vec::new(),
        };
        let directory = DirectoryRow {
            columns: columns.as_ref(),
            sealed: sealed_key.as_deref(),
        };
        self.read_back.ensure(self, Duration::from_millis(200));
        let (stored, made) = match store(self, connected, &sealed, &directory, by, change).await {
            Ok(Storing::Stored(stored, made)) => (*stored, made),
            Ok(Storing::NotConnected(why)) => return Err(why),
            Err(error) => return Ok(Answer::unavailable(&error)),
        };
        log::report(&OidcConnected {
            issuer: &stored.issuer,
            client_id: &stored.client_id,
            by: &stored.connected_by,
        });
        made.report(by.name());
        let view = stored.view().with_administrators(&made.list);
        Ok(Answer::json(StatusCode::OK, &view))
    }
}

/// The directory's columns, owned: taken before the setting goes into the
/// connection in use. Copied once a connection, a few short texts.
struct Owned {
    kind: Kind,
    ask: Option<Ask>,
    endpoint: Option<String>,
    client_email: Option<String>,
    key_id: Option<Kid>,
    token_uri: Option<Url>,
    subject: Option<String>,
}

impl Owned {
    fn of(columns: &Columns<'_>) -> Self {
        Self {
            kind: columns.kind,
            ask: columns.ask,
            endpoint: columns.endpoint.map(str::to_owned),
            client_email: columns.client_email.map(str::to_owned),
            key_id: columns.key_id.cloned(),
            token_uri: columns.token_uri.cloned(),
            subject: columns.subject.map(str::to_owned),
        }
    }
}

/// What is stored of a connection's directory: its columns and its sealed
/// key; none of either for the claim alone.
struct DirectoryRow<'a> {
    columns: Option<&'a Owned>,
    sealed: Option<&'a [u8]>,
}

/// Stores the connection in one transaction: the setup credential used up
/// (refused when it is not live any more), the entries it names added to
/// the administrators' list (refused when the list would be empty or past
/// its bound, or an address is two people's), the connection written, and
/// when the issuer or the client id changed, what came from the earlier
/// one deleted (the list stays).
async fn store(
    oidc: &Oidc,
    connected: Connected,
    sealed: &[u8],
    directory: &DirectoryRow<'_>,
    by: By<'_>,
    change: Change,
) -> Result<Storing, DbError> {
    let columns = directory.columns;
    let kind = columns.map(|c| c.kind);
    let ask = columns.and_then(|c| c.ask);
    let endpoint = columns.and_then(|c| c.endpoint.as_deref());
    let client_email = columns.and_then(|c| c.client_email.as_deref());
    let key_id = columns.and_then(|c| c.key_id.as_ref()).map(Kid::as_str);
    let token_uri = columns.and_then(|c| c.token_uri.as_ref()).map(Url::as_str);
    let subject = columns.and_then(|c| c.subject.as_deref());
    let by_name = by.name();
    let names_anyone = !change.add.is_empty();
    let mut pending = PendingWrite::new(None, |generation| {
        if names_anyone {
            oidc.administrators.lost();
        }
        if let Some(generation) = generation {
            oidc.live.lost(*generation);
            oidc.read_back.later();
        }
    });
    let result = oidc
        .database
        .pool()
        .run(async |client: &mut Client| {
            let transaction = client.transaction().await?;
            if let By::Setup(digest) = by {
                let used = transaction
                    .execute(
                        "DELETE FROM setup_credentials WHERE digest = $1 AND expires_at > now()",
                        &[&digest.as_slice()],
                    )
                    .await?;
                if used != 1 {
                    return Ok(Storing::NotConnected(NotConnected::SetupUsedUp));
                }
            }
            let made = match administrators::apply(
                &transaction,
                by.adding(),
                change,
                Empty::NoAdministrator,
            )
            .await?
            {
                Applied::Made(made) => made,
                Applied::NoAdministrator | Applied::LastAdministrator(_) => {
                    return Ok(Storing::NotConnected(NotConnected::NoAdministrator));
                }
                Applied::AmbiguousEmail(email) => {
                    return Ok(Storing::NotConnected(NotConnected::AmbiguousEmail(email)));
                }
                Applied::TooMany(added) => {
                    return Ok(Storing::NotConnected(NotConnected::TooMany(added)));
                }
                Applied::UnknownGroup(named) => {
                    return Ok(Storing::NotConnected(NotConnected::UnknownGroup(named)));
                }
                // The body's reader refuses both before (an address that is
                // none; the same entry twice is one).
                Applied::NotAnAddress | Applied::SameInBoth(_) => {
                    return Err(DbError::unexpected("an entry the body's reader took"));
                }
            };
            let settings = &connected.settings;
            let earlier = transaction
                .query_opt(
                    "SELECT issuer, client_id, directory_kind, directory_endpoint,
                            google_client_email, google_subject
                       FROM oidc_connection WHERE id = 1 FOR UPDATE",
                    &[],
                )
                .await?;
            let row = transaction
                .query_one(
                    concat!(
                        "INSERT INTO oidc_connection (id, issuer, client_id, client_secret,
                             groups_claim, scopes, connected_by, directory_kind, directory_ask,
                             directory_endpoint, google_key, google_client_email, google_key_id,
                             google_token_uri, google_subject)
                         VALUES (1, $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
                         ON CONFLICT (id) DO UPDATE SET
                             issuer = excluded.issuer, client_id = excluded.client_id,
                             client_secret = excluded.client_secret,
                             groups_claim = excluded.groups_claim, scopes = excluded.scopes,
                             connected_by = excluded.connected_by, connected_at = now(),
                             directory_kind = excluded.directory_kind,
                             directory_ask = excluded.directory_ask,
                             directory_endpoint = excluded.directory_endpoint,
                             google_key = excluded.google_key,
                             google_client_email = excluded.google_client_email,
                             google_key_id = excluded.google_key_id,
                             google_token_uri = excluded.google_token_uri,
                             google_subject = excluded.google_subject,
                             generation = oidc_connection.generation + 1
                         RETURNING ",
                        COLUMNS!()
                    ),
                    &[
                        &settings.issuer,
                        &settings.client_id,
                        &sealed,
                        &settings.groups_claim,
                        &settings.scopes,
                        &by_name,
                        &kind,
                        &ask,
                        &endpoint,
                        &directory.sealed,
                        &client_email,
                        &key_id,
                        &token_uri,
                        &subject,
                    ],
                )
                .await?;
            let earlier = earlier.as_ref().map(Earlier::from_row);
            let changed = earlier.as_ref().is_some_and(|earlier| match earlier {
                Ok(earlier) => {
                    earlier.issuer != settings.issuer || earlier.client_id != settings.client_id
                }
                // What cannot be read is not the same.
                Err(_) => true,
            });
            // The names a directory told are of its own Groups: another
            // directory (or the claim alone) starts with none.
            let now = DirectoryOf {
                issuer: &settings.issuer,
                kind,
                endpoint,
                client_email,
                subject,
            };
            let other_directory = match &earlier {
                Some(Ok(earlier)) => is_another_directory(earlier, &now),
                Some(Err(_)) | None => true,
            };
            if other_directory {
                transaction
                    .execute("DELETE FROM directory_groups", &[])
                    .await?;
            }
            if changed {
                for statement in [
                    "DELETE FROM sessions",
                    // An exchange consumes the sign-in before inserting a
                    // credential. Wait for it here, then the next statement
                    // sees its new credential too.
                    "DELETE FROM tool_sign_ins",
                    "DELETE FROM tool_credentials WHERE from_sign_in",
                ] {
                    transaction.execute(statement, &[]).await?;
                }
            }
            let stored = Stored::from_row(&row)?;
            let list = oidc.administrators.pending_change(&made);
            pending.affected = Some(stored.generation);
            pending
                .commit(transaction, |_| {
                    list.publish();
                    oidc.live.set(Pinned {
                        generation: stored.generation,
                        connected: Arc::new(connected),
                    });
                })
                .await?;
            Ok(Storing::Stored(Box::new(stored), made))
        })
        .await;
    pending.answer(result)
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::log::{Severity, pin};

    #[test]
    fn the_records_are_written_as_the_by_name_code_wrote_them() {
        pin(
            &OidcConnectFailed { error: "e".into() },
            Severity::Warn,
            r#"{"error":"e","event":"oidc-connect-failed","time_ms":0}"#,
        );
        pin(
            &OidcConnected {
                issuer: "https://i",
                client_id: "c",
                by: "u",
            },
            Severity::Info,
            r#"{"by":"u","client_id":"c","event":"oidc-connected","issuer":"https://i","time_ms":0}"#,
        );
    }
}
