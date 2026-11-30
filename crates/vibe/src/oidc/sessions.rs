//! Sessions in the platform database (blackbox/CONTRACT.md, "Sign-in and
//! sessions"): the User's record, the platform sessions, the sessions of
//! each Application made from them, and the one-time codes between the
//! two; and the renewal that reads a session's Groups again.
//!
//! **What is stored.** Only the SHA-256 of a cookie value or a code: what
//! is here signs nobody in. A session's refresh token is sealed
//! (crate::credentials::seal). Every time is the platform database's clock
//! (`now()`), so a session ends at its time whatever the program holds.
//!
//! **What bounds the tables.** A User holds at most [`MAX_SESSIONS`]
//! sessions: the oldest ends when one more begins. Every ended session,
//! anyone's, is deleted whenever anyone signs in (by the index on
//! `ends_at`), its sealed refresh token with it. An Application session is deleted with its
//! session (`ON DELETE CASCADE`), and a new one of the same session for
//! the same Application replaces the one before. A code is deleted when it
//! is shown, and those older than a minute whenever a code is made.
//!
//! **Renewal.** A session last renewed more than `--session-renewal` ago
//! is renewed before the request that finds it so goes on, with its
//! refresh token. The renewal is a task of the platform's, not the
//! request's ([`Sessions::renew`]):
//!
//! - **One per session.** The first request to find its session due
//!   starts the task; every request of that session that comes before it
//!   ends waits for it and takes its outcome (the User, no session, or
//!   unavailable). The provider is asked once, also when it fails.
//! - **Bounded.** At most [`MAX_RENEWALS`] (256, a quarter of the
//!   connections served at once) sessions are being renewed at
//!   once; a request whose session's renewal cannot begin is
//!   [`Current::Unavailable`] (`503`). Every call to the provider ends by
//!   the renewal's deadline, [`RENEWAL_LIMIT`] after it began; a request
//!   waits at most [`RENEWAL_WAIT`], which is that and a second for the
//!   platform database's two calls.
//! - **Owned.** The tasks are held in a `JoinSet` of the [`Sessions`],
//!   reaped as new ones start. A request that goes away does not end its
//!   renewal: the new refresh token is written whatever became of the
//!   request. When the program stops, the [`Sessions`] go with the
//!   Ingress that holds them once every connection has ended, and the set
//!   ends every renewal still running then.
//! - **No lock across an await.** The map of renewals under way is behind
//!   a `std` mutex held only to look up, insert or remove; the outcome
//!   goes to the waiters through a `watch` channel.
//!
//! The Groups read before are never used past their time: a provider that
//! does not answer is [`Current::Unavailable`] for every request, and the
//! session stays.
//!
//! **Tool credentials from a sign-in** (crate::oidc::tool) are renewed the
//! same way, by the same tasks under the same bound ([`Subject::Tool`]):
//! their own refresh token, sealed with their digest as the associated
//! data; one that ends at a renewal is deleted and logged as
//! `tool-credential-ended` with its reason only.
//!
//! Each renewal takes the connection in use when it runs
//! (crate::oidc::connection::Live): after a new connection with the same
//! issuer and client id, it is made with the new settings. With none in
//! use it is [`Current::Unavailable`].

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_postgres::{Client, Row};

use super::connection::Live;
use super::provider::Problem;
use super::token::Claims;
use crate::credentials::seal::Sealer;
use crate::credentials::secret::Secret;
use crate::log;
use crate::platform_db::{DbError, FromRow, PlatformDatabase, column, rfc3339};
use crate::registry::ApplicationName;
use crate::tool_credentials::end_by_digest;
use crate::user::{ProviderGroup, User, UserId};

/// The most sessions a User holds.
pub const MAX_SESSIONS: i64 = 20;

/// How long a one-time code is good for, in seconds.
pub const CODE_SECONDS: i64 = 60;

/// The longest a renewal may take with the provider, from its start: the
/// configuration, the token endpoint and the keys together.
pub const RENEWAL_LIMIT: Duration = Duration::from_secs(10);

/// The longest a request waits for its session's renewal: the renewal's
/// limit, and a second for its reads and writes in the platform database
/// (each of which has its own limit besides). Past it the request is
/// [`Current::Unavailable`]; the renewal goes on to its end.
pub const RENEWAL_WAIT: Duration = Duration::from_secs(11);

/// The most sessions being renewed at once.
///
/// A quarter of the connections `vibe serve` serves at once
/// (crate::server::CONNECTIONS, which is checked against it where it is
/// defined: changing one without the other does not compile). Each request
/// waiting for a renewal holds its connection for up to [`RENEWAL_WAIT`];
/// with a provider that does not answer, as many waiting requests as
/// connections would leave none for anyone else, the signed-out included.
/// A quarter leaves three quarters answered at once meanwhile.
pub const MAX_RENEWALS: usize = 256;

/// A session found by a cookie.
pub struct Found {
    pub id: i64,
    pub user: User,
    /// Whether it is due for renewal.
    pub due: bool,
}

/// What a request's session comes to.
pub enum Current {
    /// A session, its User as they are now.
    User { session: i64, user: User },
    /// None (none at all, ended, or ended at this renewal).
    None,
    /// It cannot be known now: the platform database or the provider did
    /// not answer.
    Unavailable,
}

/// A one-time code shown, used up.
pub struct TakenCode {
    pub session: i64,
    pub application: ApplicationName,
    pub state_digest: Vec<u8>,
    /// Whether it was at most [`CODE_SECONDS`] old.
    pub fresh: bool,
}

/// What a renewal came to, for every request that waited for it.
#[derive(Clone)]
pub enum Outcome {
    User(User),
    None,
    Unavailable,
}

/// What is renewed: a session, or a tool credential by its digest.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Subject {
    Session(i64),
    Tool([u8; 32]),
}

/// The renewal's work, shared with its tasks.
struct Renewal {
    database: Arc<PlatformDatabase>,
    live: Arc<Live>,
    sealer: Sealer,
    renewal_seconds: i64,
    /// The renewals under way, by what is renewed: where each one's
    /// outcome comes. At most [`MAX_RENEWALS`]; an entry goes when its task
    /// ends, however it ends ([`Entry`]).
    under_way: Mutex<HashMap<Subject, watch::Receiver<Option<Outcome>>>>,
}

/// A task's entry in [`Renewal::under_way`], removed when the task ends
/// (after its outcome is sent) or is ended.
struct Entry {
    renewal: Arc<Renewal>,
    subject: Subject,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.renewal.under_way.lock().remove(&self.subject);
    }
}

/// The sessions.
pub struct Sessions {
    database: Arc<PlatformDatabase>,
    renewal: Arc<Renewal>,
    lifetime_seconds: i64,
    /// The renewals' tasks, owned here (see the module's text).
    tasks: Mutex<JoinSet<()>>,
}

/// A session by the columns `id`, `user_id`, `groups` and `due`.
impl FromRow for Found {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            user: User::new(
                UserId::from_owned(column(row, "user_id")?)
                    .map_err(|_| DbError::unexpected("a stored user id"))?,
                ProviderGroup::all(column(row, "groups")?),
            ),
            due: column(row, "due")?,
        })
    }
}

/// A one-time code by the columns `session_id`, `application`,
/// `state_digest` and `fresh`.
impl FromRow for TakenCode {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            session: column(row, "session_id")?,
            application: column(row, "application")?,
            state_digest: column(row, "state_digest")?,
            fresh: column(row, "fresh")?,
        })
    }
}

/// What a renewal reads of a session or a tool credential: `user_id`,
/// `groups`, `due`, `refresh_token` and `digest`.
impl FromRow for RenewalState {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let digest: Vec<u8> = column(row, "digest")?;
        Ok(Self {
            user: User::new(
                UserId::from_owned(column(row, "user_id")?)
                    .map_err(|_| DbError::unexpected("a stored user id"))?,
                ProviderGroup::all(column(row, "groups")?),
            ),
            due: column(row, "due")?,
            refresh_token: column(row, "refresh_token")?,
            digest: <[u8; 32]>::try_from(digest.as_slice())
                .map_err(|_| DbError::unexpected("a session's digest"))?,
        })
    }
}

/// `/me`'s columns: the User and the session's times.
struct UserRecord {
    id: String,
    name: Option<String>,
    email: Option<String>,
    groups: Vec<String>,
    first_sign_in: String,
    session_started: String,
    session_renewed: String,
}

impl FromRow for UserRecord {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            name: column(row, "name")?,
            email: column(row, "email")?,
            groups: column(row, "groups")?,
            first_sign_in: column(row, "first_sign_in")?,
            session_started: column(row, "session_started")?,
            session_renewed: column(row, "session_renewed")?,
        })
    }
}

impl Sessions {
    pub fn new(
        database: Arc<PlatformDatabase>,
        live: Arc<Live>,
        sealer: Sealer,
        renewal: Duration,
        lifetime: Duration,
    ) -> Self {
        let seconds = |d: Duration| i64::try_from(d.as_secs()).unwrap_or(i64::MAX).max(1);
        Self {
            renewal: Arc::new(Renewal {
                database: Arc::clone(&database),
                live,
                sealer,
                renewal_seconds: seconds(renewal),
                under_way: Mutex::new(HashMap::new()),
            }),
            database,
            lifetime_seconds: seconds(lifetime),
            tasks: Mutex::new(JoinSet::new()),
        }
    }

    /// `token` sealed with `bound` as the associated data; `None` when the
    /// operating system gives no randomness.
    pub fn seal_token(&self, token: &Secret, bound: &[u8; 32]) -> Option<Vec<u8>> {
        self.renewal.sealer.seal(token, bound)
    }

    /// The token sealed in `sealed` with `bound`; `None` when it does not
    /// open.
    pub fn open_token(&self, sealed: &[u8], bound: &[u8; 32]) -> Option<Secret> {
        self.renewal.sealer.open(sealed, bound)
    }

    /// Begins a platform session for the person of `claims`, under the
    /// cookie whose SHA-256 is `digest`: their record made or brought up to
    /// date, every ended session (anyone's) deleted, and theirs past the
    /// newest [`MAX_SESSIONS`] ended. Answers the session's id.
    pub async fn begin(
        &self,
        digest: &[u8; 32],
        claims: &Claims,
        refresh_token: Option<&Secret>,
    ) -> Result<i64, DbError> {
        let sealed = match refresh_token {
            Some(token) => Some(
                self.renewal
                    .sealer
                    .seal(token, digest)
                    .ok_or_else(|| DbError::unexpected("no randomness to seal a refresh token"))?,
            ),
            None => None,
        };
        let lifetime = self.lifetime_seconds;
        self.database
            .pool()
            .run(async |client: &mut Client| {
                // The User's row, made or updated first, is locked to the
                // end: two sign-ins of one User take turns.
                let transaction = client.transaction().await?;
                transaction
                    .execute(
                        "INSERT INTO users (id, name, email) VALUES ($1, $2, $3)
                         ON CONFLICT (id) DO UPDATE
                             SET name = excluded.name, email = excluded.email, updated_at = now()",
                        &[&claims.sub.as_str(), &claims.name, &claims.email],
                    )
                    .await?;
                transaction
                    .execute("DELETE FROM sessions WHERE ends_at <= now()", &[])
                    .await?;
                let row = transaction
                    .query_one(
                        "INSERT INTO sessions (digest, user_id, groups, refresh_token, ends_at)
                         VALUES ($1, $2, $3, $4, now() + $5::bigint * interval '1 second')
                         RETURNING id",
                        &[
                            &digest.as_slice(),
                            &claims.sub.as_str(),
                            &claims.groups,
                            &sealed,
                            &lifetime,
                        ],
                    )
                    .await?;
                transaction
                    .execute(
                        "DELETE FROM sessions WHERE user_id = $1 AND id IN (
                             SELECT id FROM sessions WHERE user_id = $1
                             ORDER BY id DESC OFFSET $2)",
                        &[&claims.sub.as_str(), &MAX_SESSIONS],
                    )
                    .await?;
                transaction.commit().await?;
                row.try_get("id")
                    .map_err(|_| DbError::unexpected("a session's id"))
            })
            .await
    }

    /// The platform session of a cookie, if it has not ended.
    pub async fn platform(&self, digest: &[u8; 32]) -> Result<Option<Found>, DbError> {
        let renewal = self.renewal.renewal_seconds;
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT id, user_id, groups,
                                renewed_at + $2::bigint * interval '1 second' <= now() AS due
                         FROM sessions WHERE digest = $1 AND ends_at > now()",
                        &[&digest.as_slice(), &renewal],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        row.as_ref().map(Found::from_row).transpose()
    }

    /// The session of an Application's cookie, if it is that Application's
    /// and its platform session has not ended.
    pub async fn application(
        &self,
        digest: &[u8; 32],
        application: &ApplicationName,
    ) -> Result<Option<Found>, DbError> {
        let renewal = self.renewal.renewal_seconds;
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT s.id, s.user_id, s.groups,
                                s.renewed_at + $3::bigint * interval '1 second' <= now() AS due
                         FROM application_sessions a JOIN sessions s ON s.id = a.session_id
                         WHERE a.digest = $1 AND a.application = $2 AND s.ends_at > now()",
                        &[&digest.as_slice(), &application.as_str(), &renewal],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        row.as_ref().map(Found::from_row).transpose()
    }

    /// The session as it is now: renewed first when it is due.
    pub async fn current(&self, found: Result<Option<Found>, DbError>) -> Current {
        match found {
            Ok(Some(found)) if !found.due => Current::User {
                session: found.id,
                user: found.user,
            },
            Ok(Some(found)) => match self.renew(Subject::Session(found.id)).await {
                // Copied: each request that waited takes its own User; once
                // a renewal per request, a name and the Groups.
                Outcome::User(user) => Current::User {
                    session: found.id,
                    user,
                },
                Outcome::None => Current::None,
                Outcome::Unavailable => Current::Unavailable,
            },
            Ok(None) => Current::None,
            Err(error) => {
                log_database(&error);
                Current::Unavailable
            }
        }
    }

    /// The outcome of the renewal of a tool credential found due
    /// (crate::tool_credentials): as a session's.
    pub async fn renew_tool(&self, digest: [u8; 32]) -> Outcome {
        self.renew(Subject::Tool(digest)).await
    }

    /// The outcome of the renewal: the one under way, or one begun now (see
    /// the module's text).
    async fn renew(&self, subject: Subject) -> Outcome {
        let (mut outcome, start) = {
            let mut under_way = self.renewal.under_way.lock();
            if let Some(outcome) = under_way.get(&subject) {
                (outcome.clone(), None)
            } else if under_way.len() >= MAX_RENEWALS {
                return Outcome::Unavailable;
            } else {
                let (sender, outcome) = watch::channel(None);
                under_way.insert(subject, outcome.clone());
                (outcome, Some(sender))
            }
        };
        if let Some(sender) = start {
            let entry = Entry {
                renewal: Arc::clone(&self.renewal),
                subject,
            };
            let mut tasks = self.tasks.lock();
            while tasks.try_join_next().is_some() {}
            tasks.spawn(async move {
                let came = entry.renewal.run(subject).await;
                sender.send_replace(Some(came));
                // The entry goes after the outcome is sent: a request that
                // comes later reads the session anew.
                drop(entry);
            });
        }
        let waited = tokio::time::timeout(RENEWAL_WAIT, outcome.wait_for(Option::is_some)).await;
        let Ok(Ok(came)) = waited else {
            return Outcome::Unavailable;
        };
        // Copied: each request that waited takes its own; once a renewal
        // per request, a name and the Groups.
        came.as_ref().map_or(Outcome::Unavailable, Outcome::clone)
    }

    /// Ends a session, and every Application session made from it.
    pub async fn end(&self, session: i64) -> Result<(), DbError> {
        end_session(&self.database, session).await
    }

    /// Ends the platform session of a cookie, if there is one.
    pub async fn end_by_cookie(&self, digest: &[u8; 32]) -> Result<(), DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "DELETE FROM sessions WHERE digest = $1",
                        &[&digest.as_slice()],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        Ok(())
    }

    /// Makes a one-time code for `application` from `session`, bound to the
    /// step-1 cookie's value by its SHA-256; deletes the codes older than a
    /// minute.
    pub async fn make_code(
        &self,
        session: i64,
        application: &ApplicationName,
        code: &[u8; 32],
        state: &[u8; 32],
    ) -> Result<(), DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "DELETE FROM session_codes
                         WHERE made_at < now() - $1::bigint * interval '1 second'",
                        &[&CODE_SECONDS],
                    )
                    .await?;
                client
                    .execute(
                        "INSERT INTO session_codes (digest, session_id, application, state_digest)
                         VALUES ($1, $2, $3, $4)",
                        &[
                            &code.as_slice(),
                            &session,
                            &application.as_str(),
                            &state.as_slice(),
                        ],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        Ok(())
    }

    /// The code whose SHA-256 is `code`, used up whatever comes of it.
    pub async fn take_code(&self, code: &[u8; 32]) -> Result<Option<TakenCode>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "DELETE FROM session_codes WHERE digest = $1
                         RETURNING session_id, application, state_digest,
                                   made_at > now() - $2::bigint * interval '1 second' AS fresh",
                        &[&code.as_slice(), &CODE_SECONDS],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(TakenCode::from_row(&row)?))
    }

    /// Begins `application`'s session from `session` under the cookie whose
    /// SHA-256 is `digest`, replacing the one before; `false` when the
    /// platform session has ended.
    pub async fn begin_application(
        &self,
        session: i64,
        application: &ApplicationName,
        digest: &[u8; 32],
    ) -> Result<bool, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                transaction
                    .execute(
                        "DELETE FROM application_sessions WHERE session_id = $1 AND application = $2",
                        &[&session, &application.as_str()],
                    )
                    .await
                    ?;
                let made = transaction
                    .execute(
                        "INSERT INTO application_sessions (digest, session_id, application)
                         SELECT $3, id, $2 FROM sessions WHERE id = $1 AND ends_at > now()",
                        &[&session, &application.as_str(), &digest.as_slice()],
                    )
                    .await
                    ?;
                transaction.commit().await?;
                Ok(made == 1)
            })
            .await
    }

    /// `/me`'s answer for a session.
    pub async fn record(&self, session: i64) -> Result<Option<Value>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        concat!(
                            "SELECT u.id, u.name, u.email, s.groups, ",
                            rfc3339!("u.first_sign_in"),
                            " AS first_sign_in, ",
                            rfc3339!("s.started_at"),
                            " AS session_started, ",
                            rfc3339!("s.renewed_at"),
                            " AS session_renewed FROM sessions s JOIN users u ON u.id = s.user_id
                              WHERE s.id = $1 AND s.ends_at > now()"
                        ),
                        &[&session],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let Some(row) = row else { return Ok(None) };
        let record = UserRecord::from_row(&row)?;
        Ok(Some(json!({
            "id": record.id,
            "name": record.name,
            "email": record.email,
            "groups": record.groups,
            "first_sign_in": record.first_sign_in,
            "session_started": record.session_started,
            "session_renewed": record.session_renewed,
        })))
    }
}

impl Renewal {
    /// One renewal, to its end: the provider asked at most once, every call
    /// ended by [`RENEWAL_LIMIT`] from now.
    async fn run(&self, session: Subject) -> Outcome {
        let deadline = Instant::now() + RENEWAL_LIMIT;
        let state = match self.renewal_state(session).await {
            Ok(Some(state)) => state,
            Ok(None) => return Outcome::None,
            Err(error) => {
                log_database(&error);
                return Outcome::Unavailable;
            }
        };
        if !state.due {
            // Renewed meanwhile, by a renewal that ended before this began.
            return Outcome::User(state.user);
        }
        let Some(sealed) = state.refresh_token.as_deref() else {
            return self.end_at_renewal(session, "no-refresh-token").await;
        };
        let Some(token) = self.sealer.open(sealed, &state.digest) else {
            return self
                .end_at_renewal(session, "unreadable-refresh-token")
                .await;
        };
        let Some(connected) = self.live.get() else {
            return Outcome::Unavailable;
        };
        let tokens = match connected.provider.refresh(&token, deadline).await {
            Ok(tokens) if tokens.claims.sub.as_str() == state.user.id => tokens,
            Ok(_) => return self.end_at_renewal(session, "another-sub").await,
            Err(Problem::Unanswered(_)) => return Outcome::Unavailable,
            Err(Problem::Refused) => return self.end_at_renewal(session, "refused").await,
            Err(Problem::NoIdToken) => return self.end_at_renewal(session, "no-id-token").await,
            Err(Problem::Invalid(_)) => {
                return self.end_at_renewal(session, "invalid-id-token").await;
            }
        };
        let sealed = match &tokens.refresh_token {
            Some(token) => match self.sealer.seal(token, &state.digest) {
                Some(sealed) => Some(sealed),
                None => return Outcome::Unavailable,
            },
            None => None,
        };
        match self.renewed(session, &tokens.claims, sealed).await {
            Ok(true) => Outcome::User(User::new(
                tokens.claims.sub,
                ProviderGroup::all(tokens.claims.groups),
            )),
            Ok(false) => Outcome::None,
            Err(error) => {
                log_database(&error);
                Outcome::Unavailable
            }
        }
    }

    async fn end_at_renewal(&self, subject: Subject, why: &'static str) -> Outcome {
        let ended = match subject {
            Subject::Session(session) => {
                log::report(&SessionEnded {
                    session,
                    reason: why,
                });
                end_session(&self.database, session).await
            }
            Subject::Tool(digest) => {
                log::report(&ToolCredentialEnded { reason: why });
                end_by_digest(&self.database, &digest).await
            }
        };
        match ended {
            Ok(()) => Outcome::None,
            Err(error) => {
                log_database(&error);
                Outcome::Unavailable
            }
        }
    }

    async fn renewal_state(&self, subject: Subject) -> Result<Option<RenewalState>, DbError> {
        let renewal = self.renewal_seconds;
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| match subject {
                Subject::Session(session) => client
                    .query_opt(
                        "SELECT user_id, groups,
                                    renewed_at + $2::bigint * interval '1 second' <= now() AS due,
                                    refresh_token, digest
                             FROM sessions WHERE id = $1 AND ends_at > now()",
                        &[&session, &renewal],
                    )
                    .await
                    .map_err(DbError::from),
                Subject::Tool(digest) => client
                    .query_opt(
                        "SELECT user_id, groups,
                                    renewed_at + $2::bigint * interval '1 second' <= now() AS due,
                                    refresh_token, digest
                             FROM tool_credentials
                             WHERE digest = $1 AND expires_at > now() AND from_sign_in",
                        &[&digest.as_slice(), &renewal],
                    )
                    .await
                    .map_err(DbError::from),
            })
            .await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(RenewalState::from_row(&row)?))
    }

    /// Records a renewal; `false` when the session or the tool credential
    /// ended meanwhile.
    async fn renewed(
        &self,
        subject: Subject,
        claims: &Claims,
        refresh_token: Option<Vec<u8>>,
    ) -> Result<bool, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let updated = match subject {
                    Subject::Session(session) => {
                        transaction
                            .execute(
                                "UPDATE sessions
                             SET groups = $2, renewed_at = now(),
                                 refresh_token = coalesce($3, refresh_token)
                             WHERE id = $1 AND ends_at > now()",
                                &[&session, &claims.groups, &refresh_token],
                            )
                            .await?
                    }
                    Subject::Tool(digest) => {
                        transaction
                            .execute(
                                "UPDATE tool_credentials
                             SET groups = $2, renewed_at = now(),
                                 refresh_token = coalesce($3, refresh_token)
                             WHERE digest = $1 AND expires_at > now()",
                                &[&digest.as_slice(), &claims.groups, &refresh_token],
                            )
                            .await?
                    }
                };
                transaction
                    .execute(
                        "UPDATE users SET name = $2, email = $3, updated_at = now() WHERE id = $1",
                        &[&claims.sub.as_str(), &claims.name, &claims.email],
                    )
                    .await?;
                transaction.commit().await?;
                Ok(updated == 1)
            })
            .await
    }
}

/// Ends a session, and every Application session made from it.
async fn end_session(database: &PlatformDatabase, session: i64) -> Result<(), DbError> {
    database
        .pool()
        .run(async |client: &mut Client| {
            client
                .execute("DELETE FROM sessions WHERE id = $1", &[&session])
                .await
                .map_err(DbError::from)
        })
        .await?;
    Ok(())
}

struct RenewalState {
    user: User,
    due: bool,
    refresh_token: Option<Vec<u8>>,
    digest: [u8; 32],
}

/// The platform database could not be used: the log says why (its message
/// holds no value of a request's).
pub fn log_database(error: &DbError) {
    log::report(&SessionsUnavailable {
        error: error.to_string(),
    });
}

log::record_type! {
    /// A session was ended at its renewal.
    SessionEnded = "session-ended", Warn { session: i64, reason: &'static str }
}

log::record_type! {
    /// A tool credential was ended at its renewal.
    ToolCredentialEnded = "tool-credential-ended", Info { reason: &'static str }
}

log::record_type! {
    /// The platform database could not be used for sessions.
    SessionsUnavailable = "sessions-unavailable", Error { error: String }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::log::{Severity, pin};

    #[test]
    fn the_records_are_written_as_the_by_name_code_wrote_them() {
        pin(
            &SessionEnded {
                session: 7,
                reason: "refused",
            },
            Severity::Warn,
            r#"{"event":"session-ended","reason":"refused","session":7,"time_ms":0}"#,
        );
        pin(
            &ToolCredentialEnded { reason: "refused" },
            Severity::Info,
            r#"{"event":"tool-credential-ended","reason":"refused","time_ms":0}"#,
        );
        pin(
            &SessionsUnavailable { error: "e".into() },
            Severity::Error,
            r#"{"error":"e","event":"sessions-unavailable","time_ms":0}"#,
        );
    }
}
