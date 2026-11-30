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
use crate::answer::{Answer, RefusalReason};
use crate::calendar::Timestamp;
use crate::credentials::secret::ClientSecret;
use crate::log;
use crate::platform_db::{DbError, FromRow, PlatformDatabase, column};
use crate::trust::ConfigError;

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
    pub administrators_group: String,
    pub connected_at: Timestamp,
    pub connected_by: String,
    pub generation: i64,
}

impl Stored {
    /// What `GET /v1/oidc` and `PUT /v1/oidc` answer: never the secret.
    pub fn view(&self) -> ConnectionView<'_> {
        ConnectionView {
            administrators_group: &self.administrators_group,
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
/// are written, by name).
#[derive(Serialize)]
pub struct ConnectionView<'a> {
    administrators_group: &'a str,
    client_id: &'a str,
    connected_at: Timestamp,
    connected_by: &'a str,
    groups_claim: &'a str,
    issuer: &'a str,
    scopes: &'a [String],
}

/// The columns [`Stored`] reads, each by its label.
macro_rules! COLUMNS {
    () => {
        concat!(
            "issuer, client_id, client_secret, groups_claim, scopes, administrators_group, connected_at, connected_by, generation"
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
            administrators_group: column(row, "administrators_group")?,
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
    User(&'a str),
}

impl By<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Setup(_) => BY_SETUP,
            Self::User(id) => id,
        }
    }
}

/// A connection in use: its settings, its provider, and the Group whose
/// members are Platform administrators.
pub struct Connected {
    pub settings: Arc<Settings>,
    pub provider: Arc<Provider>,
    pub administrators: Arc<str>,
}

impl Connected {
    /// The error is a message for the operator.
    pub fn new(settings: Settings, administrators: &str) -> Result<Self, ConfigError> {
        let settings = Arc::new(settings);
        Ok(Self {
            provider: Arc::new(Provider::new(Arc::clone(&settings))?),
            settings,
            administrators: Arc::from(administrators),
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
    administrators_group: String,
}

/// The body of `PUT /v1/oidc`, read: an object with exactly these members.
/// It holds the client secret, so it has no `Debug`, and no message about it
/// repeats anything of it.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionBody {
    issuer: String,
    client_id: String,
    client_secret: crate::hidden::HiddenText,
    administrators_group: String,
    groups_claim: Option<String>,
    scopes: Option<String>,
}

/// What the body `PUT /v1/oidc` takes looks like, for the answer to one that
/// does not.
pub const FORM: &str = r#"{ "issuer": "<URL>", "client_id": "<id>", "client_secret": "<secret>", "administrators_group": "<Group>", "groups_claim": "<claim>" (optional), "scopes": "<scope> <scope> ..." (optional) }"#;

fn malformed(problem: &str) -> Answer {
    Answer::error(
        StatusCode::BAD_REQUEST,
        RefusalReason::Malformed,
        &format!("the body is not the JSON asked for ({problem}): send {FORM}"),
    )
}

/// The body of `PUT /v1/oidc`, checked; the refusal when it is not valid. No
/// message repeats anything of the body: it holds the client secret.
fn check_body(body: &ConnectionBody) -> Result<Asked, Answer> {
    let issuer = body.issuer.as_str();
    let client_id = body.client_id.as_str();
    let client_secret = body.client_secret.as_str();
    let administrators_group = body.administrators_group.as_str();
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
    if !crate::resources::fits_text(administrators_group, MAX_GROUP) {
        return Err(malformed(
            "administrators_group must be a Group: 1 to 256 bytes without control characters",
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
    settings::check_issuer(issuer).map_err(invalid_issuer)?;
    Ok(Asked {
        settings: Settings {
            issuer: issuer.to_owned(),
            client_id: client_id.to_owned(),
            client_secret: ClientSecret::new(client_secret.to_owned()),
            groups_claim: groups_claim.unwrap_or(DEFAULT_GROUPS_CLAIM).to_owned(),
            scopes: settings::scopes(scopes),
        },
        administrators_group: administrators_group.to_owned(),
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

/// The setup credential named was not the live one when the connection was
/// stored (used up, replaced or expired in between): the caller answers `401`.
#[derive(Debug, thiserror::Error)]
#[error("the setup credential is not the live one")]
pub struct SetupUsedUp;

log::record_type! {
    /// The platform could not prepare its calls to the identity provider.
    OidcConnectFailed = "oidc-connect-failed", Warn { error: String }
}

log::record_type! {
    /// An OIDC connection was stored and put in use (nothing of the secret).
    OidcConnected<'a> = "oidc-connected", Info {
        issuer: &'a str,
        client_id: &'a str,
        administrators_group: &'a str,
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
        let connected = Connected::new(
            Settings {
                issuer: stored.issuer.clone(),
                client_id: stored.client_id.clone(),
                client_secret: ClientSecret::new(secret),
                groups_claim: stored.groups_claim.clone(),
                scopes: stored.scopes.clone(),
            },
            &stored.administrators_group,
        )?;
        self.live.set(stored.generation, Arc::new(connected));
        Ok(true)
    }

    /// `PUT /v1/oidc`, once who asks has been let through and the program
    /// can take a connection: the body (`400`), the provider (`422`), then
    /// the connection stored and put in use. A refusal changes nothing.
    pub async fn connect(&self, body: ConnectionBody, by: By<'_>) -> Result<Answer, SetupUsedUp> {
        let asked = match check_body(&body) {
            Ok(asked) => asked,
            Err(refused) => return Ok(refused),
        };
        let connected = match Connected::new(asked.settings, &asked.administrators_group) {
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
        let stored = match store(&self.database, &connected, &sealed, by).await {
            Ok(Some(stored)) => stored,
            Ok(None) => return Err(SetupUsedUp),
            Err(error) => return Ok(Answer::unavailable(&error)),
        };
        log::report(&OidcConnected {
            issuer: &stored.issuer,
            client_id: &stored.client_id,
            administrators_group: &stored.administrators_group,
            by: &stored.connected_by,
        });
        let view = stored.view();
        self.live.set(stored.generation, Arc::new(connected));
        Ok(Answer::json(StatusCode::OK, &view))
    }
}

/// Stores the connection in one transaction: the setup credential used up
/// (`None` when it is not live any more), the connection written, and when
/// the issuer or the client id changed, what came from the earlier one
/// deleted.
async fn store(
    database: &PlatformDatabase,
    connected: &Connected,
    sealed: &[u8],
    by: By<'_>,
) -> Result<Option<Stored>, DbError> {
    let settings = &connected.settings;
    let administrators: &str = &connected.administrators;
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
                    return Ok(None);
                }
            }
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
                             groups_claim, scopes, administrators_group, connected_by)
                         VALUES (1, $1, $2, $3, $4, $5, $6, $7)
                         ON CONFLICT (id) DO UPDATE SET
                             issuer = excluded.issuer, client_id = excluded.client_id,
                             client_secret = excluded.client_secret,
                             groups_claim = excluded.groups_claim, scopes = excluded.scopes,
                             administrators_group = excluded.administrators_group,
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
                        &administrators,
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
            transaction.commit().await?;
            Stored::from_row(&row).map(Some)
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
                administrators_group: "g",
                by: "u",
            },
            Severity::Info,
            r#"{"administrators_group":"g","by":"u","client_id":"c","event":"oidc-connected","issuer":"https://i","time_ms":0}"#,
        );
    }
}
