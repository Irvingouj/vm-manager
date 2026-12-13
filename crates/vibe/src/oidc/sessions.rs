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
//! **A renewal the provider or the directory does not answer** is not
//! tried again at once. When it ends, what was renewed (a session or a
//! tool credential) is marked ([`Renewal::not_answered`]); until the
//! `Retry-After` of a `503` has passed (crate::theme::RETRY_AFTER_WAIT,
//! 10 seconds) every request of it is [`Current::Unavailable`] at once,
//! nobody asked. The first request after that begins the next renewal: the
//! provider asked for a new token with the refresh token (the one it gave
//! last, when it answered), then, where the connection asks one, the
//! directory, both within that renewal's one [`RENEWAL_LIMIT`]. So while
//! either does not answer, a session in use asks the provider at most once
//! in each renewal's time and ten seconds, whatever the number of its
//! requests; at most [`MAX_RENEWALS`] renewals run at once (past them a
//! request is `503` at once). The marks are at most [`MAX_UNANSWERED`]: a
//! mark goes at the first request after its time, at any new mark (every
//! mark whose time has passed is dropped then), and when a renewal of it
//! is answered; with that many held, a new one is not kept. A renewal
//! that was answered leaves nothing behind.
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

use crate::platform_db::Client;
use serde::Serialize;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_postgres::Row;

use super::connection::Live;
use super::directory::{self, Asked, DirectoryRefused, NamedGroup, Stopped, Told};
use super::provider::Problem;
use super::settings::DEFAULT_GROUPS_CLAIM;
use super::token::Claims;
use crate::administrators::Administrators;
use crate::calendar::{Interval, Timestamp, whole_seconds};
use crate::credentials::seal::Sealer;
use crate::credentials::secret::Secret;
use crate::log;
use crate::platform_db::Prepared;
use crate::platform_db::{DbError, FromRow, PlatformDatabase, column};
use crate::registry::ApplicationName;
use crate::registry::{BoundLists, Registry};
use crate::resources::Resources;
use crate::theme::RETRY_AFTER_WAIT;
use crate::throttle::Throttle;
use crate::tool_credentials::end_by_digest;
use crate::user::{GroupsRead, ProviderGroup, User, UserId};
use crate::who::{Bound, SignedInPerson, When, bind_at_sign_in};

/// The most sessions a User holds.
pub const MAX_SESSIONS: i64 = 20;

/// How long a one-time code is good for, in seconds.
pub const CODE_LIFETIME: Duration = Duration::from_secs(60);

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

/// The most renewals that were not answered remembered at once, each until
/// its [`RETRY_AFTER_WAIT`] has passed: a subject and a mark, about a
/// hundred bytes each, so at most about 1.6 MB.
pub const MAX_UNANSWERED: usize = 16_384;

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
    /// Whether it was at most [`CODE_LIFETIME`] old.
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
    /// The lists a sign-in or a renewal may bind a pending address in.
    lists: Arc<PendingLists>,
    sealer: Sealer,
    renewal: Duration,
    /// The renewals under way, by what is renewed: where each one's
    /// outcome comes. At most [`MAX_RENEWALS`]; an entry goes when its task
    /// ends, however it ends ([`Entry`]).
    under_way: Mutex<HashMap<Subject, watch::Receiver<Option<Outcome>>>>,
    /// The renewals the provider or the directory did not answer, by what
    /// was renewed: when each ended. At most [`MAX_UNANSWERED`]; a mark
    /// goes when its [`RETRY_AFTER_WAIT`] has passed ([`Renewal::held`],
    /// [`Renewal::not_answered`]) or when a renewal of it was answered.
    unanswered: Mutex<HashMap<Subject, Throttle>>,
}

impl Renewal {
    /// Whether a renewal of `subject` that was not answered ended less than
    /// [`RETRY_AFTER_WAIT`] ago: then it is not tried again yet. A mark
    /// whose time has passed is dropped here.
    fn held(&self, subject: Subject) -> bool {
        let mut unanswered = self.unanswered.lock();
        match unanswered.get(&subject) {
            Some(mark) if !mark.is_due(RETRY_AFTER_WAIT) => true,
            Some(_) => {
                unanswered.remove(&subject);
                false
            }
            None => false,
        }
    }

    /// Marks `subject`'s renewal as not answered now. The marks whose time
    /// has passed are dropped first; when [`MAX_UNANSWERED`] are still
    /// held, this one is not kept (that subject's next request renews at
    /// once, as before this mark existed).
    fn not_answered(&self, subject: Subject) {
        let mut unanswered = self.unanswered.lock();
        unanswered.retain(|_, mark| !mark.is_due(RETRY_AFTER_WAIT));
        if unanswered.len() < MAX_UNANSWERED || unanswered.contains_key(&subject) {
            unanswered.entry(subject).or_default().mark();
        }
    }

    /// A renewal of `subject` was answered (renewed, or ended): nothing of
    /// it is left.
    fn answered(&self, subject: Subject) {
        self.unanswered.lock().remove(&subject);
    }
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
    lifetime: Duration,
    /// The renewals' tasks, owned here (see the module's text).
    tasks: Mutex<JoinSet<()>>,
}

/// A session by the columns `id`, `user_id`, `groups`, `groups_read` and
/// `due`.
impl FromRow for Found {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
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
/// `groups`, `groups_read`, `due`, `refresh_token` and `digest`.
impl FromRow for RenewalState {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let digest: Vec<u8> = column(row, "digest")?;
        Ok(Self {
            user: User::new(
                UserId::from_owned(column(row, "user_id")?)
                    .map_err(|_| DbError::unexpected("a stored user id"))?,
                ProviderGroup::all(column(row, "groups")?),
            )
            .read_as(column(row, "groups_read")?),
            due: column(row, "due")?,
            refresh_token: column(row, "refresh_token")?,
            digest: <[u8; 32]>::try_from(digest.as_slice())
                .map_err(|_| DbError::unexpected("a session's digest"))?,
        })
    }
}

/// `/me`'s columns: the User and the session's times, and what `/me`
/// answers (the members in the order they are written, by name).
#[derive(Serialize)]
pub struct UserRecord {
    email: Option<String>,
    first_sign_in: Timestamp,
    groups: Vec<String>,
    groups_read: GroupsRead,
    id: String,
    name: Option<String>,
    /// The Groups of the platform the User is a member of now, by name:
    /// from memory, not from the row.
    platform_groups: Vec<String>,
    session_renewed: Timestamp,
    session_started: Timestamp,
    /// `groups` with their names, in their order.
    directory_groups: Vec<NamedGroup>,
}

impl UserRecord {
    /// The User's id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// With the Groups of the platform the User is a member of now.
    #[must_use]
    pub fn with_platform_groups(self, platform_groups: Vec<String>) -> Self {
        Self {
            platform_groups,
            ..self
        }
    }
}

impl FromRow for UserRecord {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let groups: Vec<String> = column(row, "groups")?;
        let names: Vec<Option<String>> = column(row, "group_names")?;
        // Copied once a read of `/me`: at most 1,000 short ids.
        let directory_groups = groups
            .iter()
            .zip(names.into_iter().chain(std::iter::repeat(None)))
            .map(|(group, display_name)| NamedGroup {
                group: crate::resource_name::Group::from_stored(group.clone()),
                display_name,
            })
            .collect();
        Ok(Self {
            id: column(row, "id")?,
            name: column(row, "name")?,
            email: column(row, "email")?,
            directory_groups,
            groups,
            groups_read: column(row, "groups_read")?,
            platform_groups: Vec::new(),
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
        lists: Arc<PendingLists>,
        sealer: Sealer,
        renewal: Duration,
        lifetime: Duration,
    ) -> Self {
        Self {
            renewal: Arc::new(Renewal {
                database: Arc::clone(&database),
                live,
                lists,
                sealer,
                renewal: whole_seconds(renewal),
                under_way: Mutex::new(HashMap::new()),
                unanswered: Mutex::new(HashMap::new()),
            }),
            database,
            lifetime: whole_seconds(lifetime),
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
        told: &Told,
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
        let lifetime = Interval(self.lifetime);
        let claim = self.renewal.claim_name();
        let mut binding: Option<Binding> = None;
        let made = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                // The User's row, made or updated first, is locked to the
                // end: two sign-ins of one User take turns. A pending
                // address of any list is bound in the same transaction, so
                // the session holds what it was given from its first
                // request.
                let transaction = client.transaction().await?;
                binding =
                    Some(person_signed_in(&transaction, claims, told, When::SignIn, &claim).await?);
                transaction
                    .execute("DELETE FROM sessions WHERE ends_at <= now()", &[])
                    .await?;
                let row = transaction
                    .query_one(
                        "INSERT INTO sessions (digest, user_id, groups, groups_read, refresh_token,
                                               ends_at)
                         VALUES ($1, $2, $3, $4, $5, now() + $6::interval)
                         RETURNING id",
                        &[
                            &digest.as_slice(),
                            &claims.sub.as_str(),
                            &claims.groups,
                            &claims.groups_read,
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
                row.try_get::<_, i64>("id")
                    .map_err(|_| DbError::unexpected("a session's id"))
            })
            .await;
        self.renewal
            .lists
            .settle(binding, made.as_ref().map(|_| ()));
        if made.is_ok() {
            keep_told(&self.database, told).await;
        }
        made
    }

    /// The directory Groups a sign-in of the tool was told of, kept with
    /// their names once its transaction committed ([`keep_seen`]).
    pub(super) async fn keep_seen(&self, told: &Told) {
        keep_told(&self.database, told).await;
    }

    /// The person's record written at a sign-in in `client`'s transaction,
    /// for a sign-in of the tool (crate::oidc::tool), as [`Self::begin`]
    /// writes it, with what it bound.
    pub(super) async fn person_signed_in<C: Prepared>(
        &self,
        client: &C,
        claims: &Claims,
        told: &Told,
    ) -> Result<Binding, DbError> {
        person_signed_in(
            client,
            claims,
            told,
            When::SignIn,
            &self.renewal.claim_name(),
        )
        .await
    }

    /// The transaction of a binding came to `outcome`: what it bound is put
    /// in each list's memory, or forgotten there when the outcome is not
    /// known ([`PendingLists::settle`]).
    pub(super) fn settle(&self, binding: Option<Binding>, outcome: Result<(), &DbError>) {
        self.renewal.lists.settle(binding, outcome);
    }

    /// A Job refers to the platform session, not its cookie.
    pub(super) async fn by_id(&self, id: i64) -> Result<Option<Found>, DbError> {
        let renewal = Interval(self.renewal.renewal);
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client.query_opt(
                "SELECT id, user_id, groups, groups_read, renewed_at + $2::interval <= now() AS due
                 FROM sessions WHERE id=$1 AND ends_at > now()",
                &[&id, &renewal],
            ).await.map_err(DbError::from)
            })
            .await?;
        row.as_ref().map(Found::from_row).transpose()
    }

    /// The platform session of a cookie, if it has not ended.
    pub async fn platform(&self, digest: &[u8; 32]) -> Result<Option<Found>, DbError> {
        let renewal = Interval(self.renewal.renewal);
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT id, user_id, groups, groups_read,
                                renewed_at + $2::interval <= now() AS due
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
        let renewal = Interval(self.renewal.renewal);
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT s.id, s.user_id, s.groups, s.groups_read,
                                s.renewed_at + $3::interval <= now() AS due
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
        // Within the wait of a renewal that was not answered nobody is
        // asked: the request is unavailable, its Groups never used past
        // their time.
        if self.renewal.held(subject) {
            return Outcome::Unavailable;
        }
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
                match came {
                    Outcome::User(_) | Outcome::None => entry.renewal.answered(subject),
                    Outcome::Unavailable => {}
                }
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
                         WHERE made_at < now() - $1::interval",
                        &[&Interval(CODE_LIFETIME)],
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
                                   made_at > now() - $2::interval AS fresh",
                        &[&code.as_slice(), &Interval(CODE_LIFETIME)],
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
    pub async fn record(&self, session: i64) -> Result<Option<UserRecord>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT u.id, u.name, u.email, s.groups, s.groups_read, u.first_sign_in AS first_sign_in, s.started_at AS session_started, s.renewed_at AS session_renewed,
                                ARRAY(SELECT d.display_name
                                      FROM unnest(s.groups) WITH ORDINALITY AS g (id, n)
                                      LEFT JOIN directory_groups d ON d.group_id = g.id
                                      ORDER BY g.n) AS group_names
                         FROM sessions s JOIN users u ON u.id = s.user_id
                              WHERE s.id = $1 AND s.ends_at > now()",
                        &[&session],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(UserRecord::from_row(&row)?))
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
        let mut tokens = match connected.provider.refresh(&token, deadline).await {
            Ok(tokens) if tokens.claims.sub.as_str() == state.user.id.as_str() => tokens,
            Ok(_) => return self.end_at_renewal(session, "another-sub").await,
            Err(Problem::Unanswered(_)) => {
                self.not_answered(session);
                return Outcome::Unavailable;
            }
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
        // Where the Groups were read from the token until now: the
        // directory, when the connection asks one, by the renewal's
        // deadline.
        let asked = match &connected.directory {
            Some(directory) => {
                directory
                    .ask(&tokens.claims, tokens.access_token.as_ref(), deadline)
                    .await
            }
            None => Asked::NotAsked,
        };
        let told = match Told::of(asked, &mut tokens.claims) {
            Ok(told) => told,
            Err(Stopped::NotAnswered(_)) => {
                // The provider renewed: its new refresh token is kept, and
                // the session stays due, its Groups not used past their
                // time.
                if let Err(error) = self.keep_refresh_token(session, sealed).await {
                    log_database(&error);
                }
                self.not_answered(session);
                return Outcome::Unavailable;
            }
            Err(Stopped::Invalid(_)) => {
                return self
                    .end_at_renewal(session, "invalid-directory-groups")
                    .await;
            }
        };
        // The claim's name of the connection that was asked, not of one
        // put in use meanwhile.
        let claim = &connected.settings.groups_claim;
        match self
            .renewed(session, claim, &tokens.claims, &told, sealed)
            .await
        {
            Ok(true) => {
                let state = tokens.claims.groups_read;
                Outcome::User(
                    User::new(tokens.claims.sub, ProviderGroup::all(tokens.claims.groups))
                        .read_as(state),
                )
            }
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
        let renewal = Interval(self.renewal);
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| match subject {
                Subject::Session(session) => client
                    .query_opt(
                        "SELECT user_id, groups, groups_read,
                                    renewed_at + $2::interval <= now() AS due,
                                    refresh_token, digest
                             FROM sessions WHERE id = $1 AND ends_at > now()",
                        &[&session, &renewal],
                    )
                    .await
                    .map_err(DbError::from),
                Subject::Tool(digest) => client
                    .query_opt(
                        "SELECT user_id, groups, groups_read,
                                    renewed_at + $2::interval <= now() AS due,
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
    /// ended meanwhile. A pending address the renewal brings is bound in
    /// the same transaction, and each list's memory settled.
    /// A new refresh token kept, the renewal not recorded: the session
    /// stays due.
    async fn keep_refresh_token(
        &self,
        subject: Subject,
        refresh_token: Option<Vec<u8>>,
    ) -> Result<(), DbError> {
        if refresh_token.is_none() {
            return Ok(());
        }
        self.database
            .pool()
            .run(async |client: &mut Client| {
                match subject {
                    Subject::Session(session) => {
                        client
                            .execute(
                                "UPDATE sessions SET refresh_token = $2 WHERE id = $1",
                                &[&session, &refresh_token],
                            )
                            .await?
                    }
                    Subject::Tool(digest) => {
                        client
                            .execute(
                                "UPDATE tool_credentials SET refresh_token = $2 WHERE digest = $1",
                                &[&digest.as_slice(), &refresh_token],
                            )
                            .await?
                    }
                };
                Ok(())
            })
            .await
    }

    async fn renewed(
        &self,
        subject: Subject,
        claim: &str,
        claims: &Claims,
        told: &Told,
        refresh_token: Option<Vec<u8>>,
    ) -> Result<bool, DbError> {
        let mut binding: Option<Binding> = None;
        let renewed = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let updated = match subject {
                    Subject::Session(session) => {
                        transaction
                            .execute(
                                "UPDATE sessions
                             SET groups = $2, groups_read = $4, renewed_at = now(),
                                 refresh_token = coalesce($3, refresh_token)
                             WHERE id = $1 AND ends_at > now()",
                                &[
                                    &session,
                                    &claims.groups,
                                    &refresh_token,
                                    &claims.groups_read,
                                ],
                            )
                            .await?
                    }
                    Subject::Tool(digest) => {
                        transaction
                            .execute(
                                "UPDATE tool_credentials
                             SET groups = $2, groups_read = $4, renewed_at = now(),
                                 refresh_token = coalesce($3, refresh_token)
                             WHERE digest = $1 AND expires_at > now()",
                                &[
                                    &digest.as_slice(),
                                    &claims.groups,
                                    &refresh_token,
                                    &claims.groups_read,
                                ],
                            )
                            .await?
                    }
                };
                if updated == 1 {
                    let bound =
                        person_signed_in(&transaction, claims, told, When::Renewal, claim).await?;
                    // A request waits for a renewal only so long
                    // (`RENEWAL_WAIT`) and may be answered before this
                    // commit's outcome: from here the lists it bound are
                    // not decided by what memory held.
                    self.lists.on_its_way(&bound);
                    binding = Some(bound);
                }
                transaction.commit().await?;
                Ok(updated == 1)
            })
            .await;
        self.lists.settle(binding, renewed.as_ref().map(|_| ()));
        if matches!(renewed, Ok(true)) {
            keep_told(&self.database, told).await;
        }
        renewed
    }

    /// The name of the Groups claim of the connection in use, for the
    /// `groups-not-read` record.
    fn claim_name(&self) -> String {
        // Copied once a sign-in or renewal, a short name.
        self.live.get().map_or_else(
            || DEFAULT_GROUPS_CLAIM.to_owned(),
            |connected| connected.settings.groups_claim.clone(),
        )
    }
}

/// The person's record at a sign-in or a renewal, in `client`'s
/// transaction: made or brought up to date (name, address, the state of
/// their Groups), `groups-not-read` written when the Groups were not read
/// (at a renewal only when the state changed), and every pending entry of
/// their address bound to them, in every list (crate::who), with the
/// lists of the Applications it changed read again in the same
/// transaction. What the binding made, for each list's memory once the
/// transaction's outcome is known.
async fn person_signed_in<C: Prepared>(
    client: &C,
    claims: &Claims,
    told: &Told,
    when: When,
    claim: &str,
) -> Result<Binding, DbError> {
    let state = claims.groups_read;
    let refusal = told.refusal();
    let refused_status = refusal.map(|r| i32::from(r.status));
    let refused_code = refusal.map(|r| r.code.as_str());
    let changed = match when {
        When::SignIn => {
            client
                .execute(
                    "INSERT INTO users (id, name, email, groups_read, email_verified,
                                        directory_refused_status, directory_refused_code)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     ON CONFLICT (id) DO UPDATE
                         SET name = excluded.name, email = excluded.email,
                             groups_read = excluded.groups_read,
                             email_verified = excluded.email_verified,
                             directory_refused_status = excluded.directory_refused_status,
                             directory_refused_code = excluded.directory_refused_code,
                             updated_at = now()",
                    &[
                        &claims.sub.as_str(),
                        &claims.name,
                        &claims.email,
                        &state,
                        &claims.verified,
                        &refused_status,
                        &refused_code,
                    ],
                )
                .await?;
            true
        }
        When::Renewal => {
            let before = client
                .query_opt(
                    "SELECT groups_read FROM users WHERE id = $1 FOR UPDATE",
                    &[&claims.sub.as_str()],
                )
                .await?;
            let before: Option<GroupsRead> = match &before {
                Some(row) => column(row, "groups_read")?,
                None => None,
            };
            client
                .execute(
                    "UPDATE users SET name = $2, email = $3, groups_read = $4,
                         email_verified = $5, directory_refused_status = $6,
                         directory_refused_code = $7, updated_at = now()
                     WHERE id = $1",
                    &[
                        &claims.sub.as_str(),
                        &claims.name,
                        &claims.email,
                        &state,
                        &claims.verified,
                        &refused_status,
                        &refused_code,
                    ],
                )
                .await?;
            before != Some(state)
        }
    };
    if changed {
        match state {
            GroupsRead::Elsewhere | GroupsRead::Unreadable | GroupsRead::Absent => {
                log::report(&GroupsNotRead {
                    user: claims.sub.as_str(),
                    state,
                    claim,
                });
            }
            GroupsRead::Refused => {
                if let Some(refusal) = refusal {
                    log::report(&DirectoryRefused {
                        user: claims.sub.as_str(),
                        kind: refusal.kind,
                        status: refusal.status,
                        error: &refusal.code,
                    });
                }
            }
            GroupsRead::Read | GroupsRead::Asked => {}
        }
    }
    let bound = bind_at_sign_in(
        client,
        &SignedInPerson {
            user: &claims.sub,
            email: claims.email.as_deref(),
            verified: claims.verified,
        },
        when,
    )
    .await?;
    let lists = Registry::lists_bound(client, &bound.applications).await?;
    Ok(Binding {
        // Copied once a sign-in that binds.
        person: claims.sub.clone(),
        bound,
        lists,
    })
}

/// The lists a sign-in binds a pending address in, each with the memory
/// that holds it (blackbox/CONTRACT.md, "Naming a person by their address,
/// in every list": binding).
pub struct PendingLists {
    pub administrators: Arc<Administrators>,
    pub resources: Arc<Resources>,
    pub registry: Arc<Registry>,
}

/// What a binding wrote in its transaction, kept until its commit's answer:
/// whom it bound to, what it bound, and the lists of the Applications it
/// changed as the transaction left them.
pub(super) struct Binding {
    person: UserId,
    bound: Bound,
    lists: BoundLists,
}

impl PendingLists {
    /// A binding written and not yet committed, whose request may be
    /// answered before its commit's outcome (a renewal): the administrators'
    /// list and the Groups of the platform it bound are unknown from now
    /// until [`Self::settle`] installs what it bound or the follower reads
    /// them again, so that nobody is decided by what memory held meanwhile.
    pub(super) fn on_its_way(&self, binding: &Binding) {
        if binding.bound.groups.is_some() {
            self.administrators.groups_lost();
        }
        if binding.bound.administrators.is_some() {
            self.administrators.lost();
        }
    }

    /// Settles each list's memory after the transaction of `binding` came
    /// to `outcome`. Committed: what it bound is put in memory before the
    /// sign-in is answered, so the session it makes is served by it from
    /// its first request. Not known (an error after the binding was
    /// written: the commit may have landed): memory never holds what it
    /// bound; the Resources and the Applications it bound on are forgotten
    /// at once and read back at their next request, and the administrators'
    /// list and the Groups of the platform it bound are unknown until the
    /// follower has read them again. Nothing to do when nothing was bound.
    pub(super) fn settle(&self, binding: Option<Binding>, outcome: Result<(), &DbError>) {
        let Some(binding) = binding else {
            return;
        };
        if binding.bound.is_empty() {
            return;
        }
        match outcome {
            Ok(()) => {
                // Committed: the bindings are said now, and only now.
                binding.bound.report(&binding.person);
                if let Some(groups) = &binding.bound.groups {
                    self.administrators.groups_bound(groups);
                }
                if let Some(administrators) = binding.bound.administrators {
                    self.administrators.bound(administrators);
                }
                self.resources.bound(&binding.person, &binding.bound.grants);
                self.registry.bound(binding.lists);
            }
            // Not known whether the commit landed: no `pending-email-bound`
            // is said. The sign-in's own failure record says what failed; a
            // binding that did land is then not recorded in the log (the
            // lists, read back, show it).
            Err(_) => {
                if binding.bound.groups.is_some() {
                    self.administrators.groups_lost();
                }
                // The list may name the person now: unknown, not `403` on
                // a guess, until the follower has read it again.
                if binding.bound.administrators.is_some() {
                    self.administrators.lost();
                }
                self.resources.binding_lost(&binding.bound.grants);
                self.registry.binding_lost(&binding.lists);
            }
        }
    }
}

/// The directory Groups `told` brought, kept with their names right after
/// the transaction that wrote the person ([`directory::keep_seen`]): a
/// failure is logged, and the sign-in or the renewal stands.
async fn keep_told(database: &PlatformDatabase, told: &Told) {
    if let Err(error) = directory::keep_seen(database, told).await {
        log_database(&error);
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
    /// A sign-in or a renewal read no Groups of the person, and why: at
    /// each sign-in whose state is not `read`, at a renewal only when the
    /// state changed.
    GroupsNotRead<'a> = "groups-not-read", Warn {
        user: &'a str,
        state: GroupsRead,
        claim: &'a str,
    }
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
