//! The OIDC connection (blackbox/CONTRACT.md, "Connecting OIDC"; ADR 0018):
//! the platform's registration at the identity provider, kept in the
//! platform database, its client secret sealed under the installation's key
//! (crate::credentials::seal, [`Use::ClientSecret`](super::seal::Use)).
//!
//! **Live.** The running program holds the connection in use in [`Live`]: a
//! `std` lock held only to clone or replace an `Arc`, never across an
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

use parking_lot::RwLock;

use crate::platform_db::Client;
use hyper::StatusCode;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::Oidc;
use super::provider::Provider;
use super::settings::{self, DEFAULT_GROUPS_CLAIM, Settings};
use crate::administrators::{self, AddedBy, Applied, Change, Empty, Made};
use crate::answer::{Answer, RefusalReason};
use crate::bounded::AtMost;
use crate::calendar::Timestamp;
use crate::credentials::secret::ClientSecret;
use crate::log;
use crate::open::ObjectOnly;
use crate::platform_db::{DbError, FromRow, PlatformDatabase, column};
use crate::trust::ConfigError;
use crate::user::UserId;
use crate::who::{Asked as WhoAsked, Entry, EntryIn, EntryView, Takes};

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
}

impl FromRow for GroupsCounts {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            read: column(row, "read")?,
            elsewhere: column(row, "elsewhere")?,
            unreadable: column(row, "unreadable")?,
            absent: column(row, "absent")?,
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
                            count(*) FILTER (WHERE groups_read = 'absent') AS absent
                       FROM users",
                    &[],
                )
                .await
                .map_err(DbError::from)
        })
        .await?;
    GroupsCounts::from_row(&row)
}

/// The columns [`Stored`] reads, each by its label.
macro_rules! COLUMNS {
    () => {
        concat!(
            "issuer, client_id, client_secret, groups_claim, scopes, connected_at, connected_by, generation"
        )
    };
}

/// The connection before a replacement: `issuer` and `client_id`.
struct Earlier {
    issuer: String,
    client_id: String,
}

impl FromRow for Earlier {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            issuer: column(row, "issuer")?,
            client_id: column(row, "client_id")?,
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

/// A connection in use: its settings and its provider.
pub struct Connected {
    pub settings: Arc<Settings>,
    pub provider: Arc<Provider>,
}

impl Connected {
    /// The error is a message for the operator.
    pub fn new(settings: Settings) -> Result<Self, ConfigError> {
        let settings = Arc::new(settings);
        Ok(Self {
            provider: Arc::new(Provider::new(Arc::clone(&settings))?),
            settings,
        })
    }
}

/// The connection in use, with its generation.
#[derive(Default)]
pub struct Live(RwLock<Option<(i64, Arc<Connected>)>>);

impl Live {
    pub fn get(&self) -> Option<Arc<Connected>> {
        self.0
            .read()
            .as_ref()
            .map(|(_, connected)| Arc::clone(connected))
    }

    /// Puts `connected` in use, unless one of a later generation is.
    fn set(&self, generation: i64, connected: Arc<Connected>) {
        let mut current = self.0.write();
        if current.as_ref().is_none_or(|(g, _)| generation > *g) {
            *current = Some((generation, connected));
        }
    }
}

/// A connection asked for, checked.
struct Asked {
    settings: Settings,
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
}

/// What the body `PUT /v1/oidc` takes looks like, for the answer to one that
/// does not.
pub const FORM: &str = r#"{ "issuer": "<URL>", "client_id": "<id>", "client_secret": "<secret>", "administrators": [ { "user": "<user id>" } | { "group": "<Group>" } | { "email": "<address>" }, ... ] (optional, 1 to 100), "groups_claim": "<claim>" (optional), "scopes": "<scope> <scope> ..." (optional) }"#;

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
    Ok(Asked {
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
    /// start; `false` when its client secret does not open with this
    /// installation's key (it was made under another).
    pub fn take_stored(&self, stored: &Stored) -> Result<bool, ConfigError> {
        let Some(secret) = self
            .client_secrets
            .open_bytes(&stored.client_secret, &binding())
            .and_then(|plain| String::from_utf8(plain).ok())
        else {
            return Ok(false);
        };
        let connected = Connected::new(Settings {
            issuer: stored.issuer.clone(),
            client_id: stored.client_id.clone(),
            client_secret: ClientSecret::new(secret),
            groups_claim: stored.groups_claim.clone(),
            scopes: stored.scopes.clone(),
        })?;
        self.live.set(stored.generation, Arc::new(connected));
        Ok(true)
    }

    /// `PUT /v1/oidc`, once who asks has been let through and the program
    /// can take a connection: the body (`400`), the provider (`422`), then
    /// the connection stored and put in use. A refusal changes nothing.
    pub async fn connect(&self, body: ConnectionBody, by: By<'_>) -> Result<Answer, NotConnected> {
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
        let connected = match Connected::new(asked.settings) {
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
        // A lost answer of this write leaves the list's memory as it was:
        // a connection only adds, so memory never grants what the platform
        // database does not, and the follower reads the list within its
        // second.
        let (stored, made) = match store(&self.database, &connected, &sealed, by, change).await {
            Ok(Storing::Stored(stored, made)) => (*stored, made),
            Ok(Storing::NotConnected(why)) => return Err(why),
            Err(error) => return Ok(Answer::unavailable(&error)),
        };
        self.administrators.made(&made);
        log::report(&OidcConnected {
            issuer: &stored.issuer,
            client_id: &stored.client_id,
            by: &stored.connected_by,
        });
        made.report(by.name());
        let view = stored.view().with_administrators(&made.list);
        self.live.set(stored.generation, Arc::new(connected));
        Ok(Answer::json(StatusCode::OK, &view))
    }
}

/// Stores the connection in one transaction: the setup credential used up
/// (refused when it is not live any more), the entries it names added to
/// the administrators' list (refused when the list would be empty or past
/// its bound, or an address is two people's), the connection written, and
/// when the issuer or the client id changed, what came from the earlier
/// one deleted (the list stays).
async fn store(
    database: &PlatformDatabase,
    connected: &Connected,
    sealed: &[u8],
    by: By<'_>,
    change: Change,
) -> Result<Storing, DbError> {
    let settings = &connected.settings;
    let by_name = by.name();
    database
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
            let earlier = transaction
                .query_opt(
                    "SELECT issuer, client_id FROM oidc_connection WHERE id = 1 FOR UPDATE",
                    &[],
                )
                .await?;
            let row = transaction
                .query_one(
                    concat!(
                        "INSERT INTO oidc_connection (id, issuer, client_id, client_secret,
                             groups_claim, scopes, connected_by)
                         VALUES (1, $1, $2, $3, $4, $5, $6)
                         ON CONFLICT (id) DO UPDATE SET
                             issuer = excluded.issuer, client_id = excluded.client_id,
                             client_secret = excluded.client_secret,
                             groups_claim = excluded.groups_claim, scopes = excluded.scopes,
                             connected_by = excluded.connected_by, connected_at = now(),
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
                    ],
                )
                .await?;
            let changed = earlier.is_some_and(|row| match Earlier::from_row(&row) {
                Ok(earlier) => {
                    earlier.issuer != settings.issuer || earlier.client_id != settings.client_id
                }
                // What cannot be read is not the same.
                Err(_) => true,
            });
            if changed {
                for statement in [
                    "DELETE FROM sessions",
                    "DELETE FROM tool_credentials WHERE from_sign_in",
                    "DELETE FROM tool_sign_ins",
                ] {
                    transaction.execute(statement, &[]).await?;
                }
            }
            let stored = Stored::from_row(&row)?;
            transaction.commit().await?;
            Ok(Storing::Stored(Box::new(stored), made))
        })
        .await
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
