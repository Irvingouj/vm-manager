//! Tool credentials (blackbox/CONTRACT.md, "The tool: The credential" and
//! "On the platform's API"): what the Builder's command-line tool signs in
//! with on `api.<domain>`.
//!
//! - A credential is made by the installation from the operating system's
//!   randomness ([`CREDENTIAL_BYTES`] bytes), handed out once, in the answer
//!   that makes it, and never again. It is a [`Credential`], a type that does
//!   not print.
//! - The platform database keeps only its SHA-256 ([`Digest`]), with the
//!   User and the Groups of the moment it was made and when it expires. A
//!   presented credential is looked up by its digest; with 256 random bits
//!   behind it, nothing is learnt from how long a lookup takes.
//! - Whether it has expired is decided by the platform database's clock at
//!   each request (`expires_at > now()`), so a credential ends at its time
//!   whatever the program has in memory.
//! - What bounds the table: a credential signed out is deleted at once;
//!   every time a credential is made the expired ones are deleted, and the
//!   User's live ones past the newest [`MAX_LIVE`] (those made longest ago).
//!   What is left is at most [`MAX_LIVE`] live credentials a User, each for
//!   at most the lifetime.
//! - A credential made by a sign-in of the tool through the browser
//!   ([`ToolCredentials::make_from_sign_in`]) keeps its own refresh token,
//!   sealed with its digest as the associated data, and its Groups are read
//!   again at each renewal like a session's (crate::oidc::sessions): a
//!   presented one is due when it was last renewed more than
//!   `--session-renewal` ago ([`Found::due`]), by the database's clock.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::platform_db::Client;
use hyper::HeaderMap;
use hyper::header::{AUTHORIZATION, Entry, HeaderValue};

use crate::calendar::{Interval, Timestamp, whole_seconds};
use crate::hidden::HiddenText;
use crate::platform_db::{DbError, FromRow, PlatformDatabase, column};
use crate::random::{self, NoRandomness};
use crate::user::{ProviderGroup, User, UserId};

/// How many random bytes a credential is made of.
pub const CREDENTIAL_BYTES: usize = 32;

/// What every credential's text starts with, so that one found somewhere it
/// should not be can be recognised.
pub const PREFIX: &str = "vmtc_";

/// The longest presented credential, verifier or grant looked at; anything
/// longer is not used.
pub(crate) const MAX_PRESENTED: usize = 512;

/// The most live credentials a User holds: one a machine, as many machines
/// as anyone uses. Making one more ends the one made longest ago.
pub const MAX_LIVE: i64 = 16;

/// The first key of the advisory lock taken per User while a credential is
/// made: "vm tc".
const USER_LOCK: i32 = 0x766d_7463;

/// A credential lives this long unless `vibe serve --tool-credential-lifetime`
/// says otherwise: 30 days.
pub const DEFAULT_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// A tool credential's text. It has no `Display`, and its `Debug` shows
/// `Credential(<hidden>)` (a derived one over a [`HiddenText`]): the only way
/// to its text is [`Credential::expose`], called where the one answer that
/// holds it is written.
#[derive(Debug)]
pub struct Credential(HiddenText);

impl Credential {
    /// A new credential from the operating system's randomness.
    fn new() -> Result<Self, NoRandomness> {
        let bytes = random::bytes::<CREDENTIAL_BYTES>()?;
        let mut text = String::with_capacity(PREFIX.len() + 2 * CREDENTIAL_BYTES);
        text.push_str(PREFIX);
        crate::hex::push(&mut text, &bytes);
        Ok(Self(HiddenText::new(text)))
    }

    /// The text, where its digest is made.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// The secret itself, for the one answer that hands it out (written
    /// through `hidden::store`).
    pub fn hidden(&self) -> &HiddenText {
        &self.0
    }
}

/// The SHA-256 of a credential's text: what the platform database keeps,
/// and how the credential of a request is named once it is signed in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Digest([u8; 32]);

impl Digest {
    pub(crate) fn stored(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
    fn of(text: &str) -> Self {
        Self(crate::credentials::secret::digest(text))
    }

    /// The SHA-256 itself.
    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Not the digest itself: nothing is gained by printing it.
impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Digest(..)")
    }
}

/// A credential just made, and what was made with it.
pub struct Made {
    pub credential: Credential,
    pub expires_at: Timestamp,
}

/// How much of the signed-in person's identity the caller requested.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IdentityDetails {
    IdOnly,
    NameAndEmail,
}

/// The one answer that hands a credential out, once: `POST
/// /v1/tool-credentials` (`api::credentials`) and a confirmed sign-in of the
/// tool through the browser (`POST /v1/tool-sign-ins`, `oidc::tool`). The
/// credential is written only by `hidden::store`.
#[derive(serde::Serialize)]
pub struct MadeView<'a> {
    #[serde(serialize_with = "crate::hidden::store")]
    pub credential: &'a HiddenText,
    pub user: &'a UserId,
    #[serde(flatten)]
    pub person: crate::who::PersonShown,
    pub groups: &'a [String],
    pub platform_administrator: bool,
    pub expires_at: Timestamp,
}

/// Why a credential could not be made.
#[derive(Debug, thiserror::Error)]
pub enum MakeError {
    /// The operating system gave no randomness.
    #[error("the operating system gave no randomness")]
    Randomness,
    #[error("the platform database could not be used")]
    Database(#[from] DbError),
}

/// What the `Authorization` header of a request says.
pub enum Presented {
    /// There is none: the request is signed in some other way, or not.
    Absent,
    /// There is one, and it decides alone. `None` when it cannot be a
    /// credential at all (another scheme, empty, given twice, too long).
    Present(Option<Digest>),
    /// A setup credential (crate::setup, [`SETUP_PREFIX`]), by its SHA-256:
    /// it can only connect OIDC.
    Setup(Digest),
}

/// What every setup credential's text starts with.
pub const SETUP_PREFIX: &str = "vmsc_";

/// The tool credentials in the platform database.
pub struct ToolCredentials {
    database: Arc<PlatformDatabase>,
    /// How long a credential lives, at least a second.
    lifetime: Duration,
    /// How long the Groups of a credential from a sign-in are used before
    /// they are read again, at least a second.
    renewal: Duration,
    /// Whether a credential made without a sign-in of the tool (with the
    /// stand-in, or in the local run) signs anyone in: it states its own
    /// User and Groups, which nobody checked.
    unchecked: Unchecked,
}

/// Whether credentials made without a sign-in of the tool are taken.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unchecked {
    /// The program runs with the stand-in, or is the local run: they are.
    Taken,
    /// The program runs without the stand-in: they sign nobody in (`401`,
    /// as unknown ones), and are good again at a start with the stand-in.
    Refused,
}

/// A presented credential that is alive, by the columns `user_id`, `groups`,
/// `groups_read` and `due`.
impl FromRow for Found {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            user: User::new(
                UserId::from_owned(column(row, "user_id")?)
                    .map_err(|_| DbError::unexpected("a stored user id"))?,
                ProviderGroup::all(column(row, "groups")?),
            )
            .read_as(column(row, "groups_read")?),
            due: column(row, "due")?,
        })
    }
}

/// A presented credential that is alive.
pub struct Found {
    /// Its User, with the Groups as last read.
    pub user: User,
    /// Whether its Groups must be read again first (one from a sign-in,
    /// last renewed longer ago than the renewal period).
    pub due: bool,
}

/// Seals the sign-in's refresh token to the credential whose SHA-256 it
/// is given: the sealed bytes, `None` when there was no refresh token,
/// `Err` when it cannot be sealed.
pub type Seal<'a> = dyn Fn(&[u8; 32]) -> Result<Option<Vec<u8>>, NotSealed> + Sync + 'a;

/// The refresh token could not be sealed (no randomness for the seal).
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("the refresh token could not be sealed")]
pub struct NotSealed;

/// What a credential made by a sign-in of the tool keeps besides.
pub struct FromSignIn<'a> {
    /// The id of the sign-in awaiting an answer it is made from, deleted
    /// in the same transaction.
    pub sign_in: i64,
    /// Seals the refresh token with the new credential's digest as the
    /// associated data: `Err` when it cannot be sealed, `Ok(None)` when
    /// there is none.
    pub seal: &'a Seal<'a>,
}

impl ToolCredentials {
    /// `lifetime` is how long each credential made lives, `renewal` how
    /// long the Groups of one made by a sign-in are used; each at least a
    /// second.
    pub fn new(
        database: Arc<PlatformDatabase>,
        lifetime: Duration,
        renewal: Duration,
        unchecked: Unchecked,
    ) -> Self {
        Self {
            database,
            lifetime: whole_seconds(lifetime),
            renewal: whole_seconds(renewal),
            unchecked,
        }
    }

    /// Makes a credential for `user`, as they and their Groups are now, and
    /// deletes every expired one.
    pub async fn make(&self, user: &User) -> Result<Made, MakeError> {
        Ok(self
            .make_with(user, None)
            .await?
            .ok_or_else(|| DbError::unexpected("a tool credential"))?)
    }

    /// Makes a credential for `user` from the confirmed sign-in of the tool
    /// `from.sign_in`, which is deleted in the same transaction; `None` when
    /// that sign-in is not there any more (taken by another request).
    pub async fn make_from_sign_in(
        &self,
        user: &User,
        from: &FromSignIn<'_>,
    ) -> Result<Option<Made>, MakeError> {
        self.make_with(user, Some(from)).await
    }

    async fn make_with(
        &self,
        user: &User,
        from: Option<&FromSignIn<'_>>,
    ) -> Result<Option<Made>, MakeError> {
        let credential = Credential::new().map_err(|_| MakeError::Randomness)?;
        let digest = Digest::of(credential.expose());
        let sealed = match from {
            Some(from) => (from.seal)(&digest.0).map_err(|NotSealed| MakeError::Randomness)?,
            None => None,
        };
        let sign_in = from.map(|f| f.sign_in);
        let lifetime = Interval(self.lifetime);
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                // One transaction, under a lock per User held to its end:
                // two sign-ins of one User at once take turns, so neither
                // counts without the other's credential and the User never
                // holds more than MAX_LIVE.
                let transaction = client.transaction().await?;
                if let Some(sign_in) = sign_in {
                    let taken = transaction
                        .execute(
                            "DELETE FROM tool_sign_ins WHERE id = $1 AND confirmed",
                            &[&sign_in],
                        )
                        .await?;
                    if taken != 1 {
                        return Ok(None);
                    }
                }
                transaction
                    .execute(
                        "SELECT pg_advisory_xact_lock($1, hashtext($2))",
                        &[&USER_LOCK, &user.id.as_str()],
                    )
                    .await?;
                transaction
                    .execute(
                        "DELETE FROM tool_credentials WHERE expires_at <= now()",
                        &[],
                    )
                    .await?;
                let row = transaction
                    .query_one(
                        "INSERT INTO tool_credentials
                                 (digest, user_id, groups, expires_at, refresh_token, from_sign_in,
                                  groups_read)
                             VALUES ($1, $2, $3, now() + $4::interval, $5, $6, $7)
                             RETURNING expires_at",
                        &[
                            &digest.0.as_slice(),
                            &user.id.as_str(),
                            &user.groups,
                            &lifetime,
                            &sealed,
                            &sign_in.is_some(),
                            &user.groups_read,
                        ],
                    )
                    .await?;
                // The User's live credentials past the newest MAX_LIVE end:
                // those made longest ago.
                transaction
                    .execute(
                        "DELETE FROM tool_credentials
                         WHERE user_id = $1 AND made IN (
                             SELECT made FROM tool_credentials
                             WHERE user_id = $1 AND expires_at > now()
                             ORDER BY made DESC OFFSET $2)",
                        &[&user.id.as_str(), &MAX_LIVE],
                    )
                    .await?;
                transaction.commit().await?;
                Ok(Some(row))
            })
            .await?;
        let Some(row) = row else { return Ok(None) };
        let expires_at: Timestamp = row
            .try_get("expires_at")
            .map_err(|_| DbError::unexpected("a tool credential's expiry"))?;
        Ok(Some(Made {
            credential,
            expires_at,
        }))
    }

    /// The User a credential signs in, with the Groups as last read, and
    /// whether they must be read again first; `None` when it is unknown,
    /// expired, signed out, or made without a sign-in where those are
    /// [`Unchecked::Refused`].
    pub async fn user_of(&self, digest: Digest) -> Result<Option<Found>, DbError> {
        let renewal = Interval(self.renewal);
        let unchecked = self.unchecked == Unchecked::Taken;
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT user_id, groups, groups_read,
                                from_sign_in
                                AND renewed_at + $2::interval <= now() AS due
                         FROM tool_credentials
                         WHERE digest = $1 AND expires_at > now()
                           AND (from_sign_in OR $3)",
                        &[&digest.0.as_slice(), &renewal, &unchecked],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(Found::from_row(&row)?))
    }

    /// Ends a credential at once.
    pub async fn end(&self, digest: Digest) -> Result<(), DbError> {
        end_by_digest(&self.database, &digest.0).await
    }
}

/// Ends the credential whose SHA-256 is `digest` at once: the one statement
/// that deletes a credential's row, for [`ToolCredentials::end`] and for the
/// renewal that finds a credential's sign-in over (crate::oidc::sessions).
pub(crate) async fn end_by_digest(
    database: &PlatformDatabase,
    digest: &[u8; 32],
) -> Result<(), DbError> {
    database
        .pool()
        .run(async |client: &mut Client| {
            client
                .execute(
                    "DELETE FROM tool_credentials WHERE digest = $1",
                    &[&digest.as_slice()],
                )
                .await
                .map_err(DbError::from)
        })
        .await?;
    Ok(())
}

/// What the `Authorization` headers of a request present. Only `Bearer
/// <credential>` (the scheme in any letter case), once, can sign in.
pub fn presented(headers: &HeaderMap) -> Presented {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let Some(value) = values.next() else {
        return Presented::Absent;
    };
    if values.next().is_some() || value.len() > MAX_PRESENTED {
        return Presented::Present(None);
    }
    let digest = value
        .to_str()
        .ok()
        .and_then(|text| text.split_once(' '))
        .filter(|(scheme, _)| {
            scheme.eq_ignore_ascii_case(crate::credentials::application::SecretKind::Bearer.word())
        })
        .map(|(_, credential)| credential.trim())
        .filter(|credential| !credential.is_empty());
    match digest {
        Some(setup) if setup.starts_with(SETUP_PREFIX) => Presented::Setup(Digest::of(setup)),
        other => Presented::Present(other.map(Digest::of)),
    }
}

/// Takes out of `headers` every `Authorization` value that holds, or looks
/// like, a tool credential, so that none reaches an Application's code
/// (blackbox/CONTRACT.md, "The tool: On the platform's API"); the others are
/// left as they were, in their order. Decided by the prefix alone: nothing
/// is looked up.
///
/// The rule is wider than what [`presented`] reads, so that whatever it
/// would take for a credential is never handed on: each comma-separated
/// part of each value, trimmed, whose scheme (up to the first whitespace)
/// is `Bearer` in any letter case and whose rest, trimmed, begins with
/// [`PREFIX`] in any letter case. A value that is not UTF-8 is read with
/// its stray bytes replaced, which changes no ASCII.
pub fn remove_credentials(headers: &mut HeaderMap) {
    let holds = |value: &HeaderValue| {
        String::from_utf8_lossy(value.as_bytes())
            .split(',')
            .any(looks_like_credential)
    };
    if !headers.get_all(AUTHORIZATION).iter().any(holds) {
        return;
    }
    // Only when there is one to take out: the rest are moved back, not
    // copied.
    let kept: Vec<HeaderValue> = match headers.entry(AUTHORIZATION) {
        Entry::Occupied(entry) => entry.remove_entry_mult().1.filter(|v| !holds(v)).collect(),
        Entry::Vacant(_) => Vec::new(),
    };
    for value in kept {
        headers.append(AUTHORIZATION, value);
    }
}

fn looks_like_credential(part: &str) -> bool {
    let part = part.trim();
    let Some((scheme, rest)) = part.split_once(char::is_whitespace) else {
        return false;
    };
    let starts = |prefix: &str| {
        rest.trim()
            .as_bytes()
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
    };
    scheme.eq_ignore_ascii_case(crate::credentials::application::SecretKind::Bearer.word())
        && (starts(PREFIX) || starts(SETUP_PREFIX))
}
