use std::fmt;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use tokio::time::Instant;
use tokio_postgres::Row;

use crate::credentials::NotServed;
use crate::executor::IdentityKey;
use crate::log;
use crate::platform_db::FromRow;

use super::problem::{Problem, steps};
use super::{FORM, VERIFIER_TIMEOUT, relay};

/// A password of an own database's role. No `Display`; its `Debug` shows
/// nothing of it.
pub(super) struct Secret(pub(super) String);

impl Secret {
    /// 64 hex digits from the operating system's random source (two
    /// version 4 UUIDs: 244 random bits).
    pub(super) fn generate() -> Self {
        Self(format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ))
    }

    /// The SCRAM-SHA-256 verifier Postgres stores: what is sent instead of
    /// the password.
    pub(super) fn verifier(&self) -> String {
        postgres_protocol::password::scram_sha_256(self.0.as_bytes())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<hidden>)")
    }
}

/// Derives the verifiers of `secrets` off the async workers (4096 rounds
/// each), within [`VERIFIER_TIMEOUT`]. The task is awaited here, so it has
/// an owner.
pub(super) async fn verifiers<const N: usize>(
    secrets: [&Secret; N],
) -> Result<[String; N], Problem> {
    // Copied: the blocking thread needs passwords of its own; once per
    // role change, not per operation.
    let owned: [Secret; N] = secrets.map(|s| Secret(s.0.clone()));
    let derived = tokio::task::spawn_blocking(move || owned.map(|s| s.verifier()));
    match Problem::within(steps::VERIFIERS, VERIFIER_TIMEOUT, derived).await? {
        Ok(verifiers) => Ok(verifiers),
        Err(_) => Err(Problem::internal(steps::VERIFIERS)),
    }
}

/// An own database that is ready.
#[derive(Debug)]
pub(super) struct Known {
    /// `n`: the Application's id.
    pub(super) number: i64,
    pub(super) platform_password: Secret,
    pub(super) runtime_password: Secret,
    /// Its keys, once read.
    pub(super) key: OnceLock<Arc<IdentityKey>>,
    /// Brought to [`FORM`], its migration role closed, in this program's
    /// run.
    pub(super) in_form: AtomicBool,
    /// Held while the migration role may log in, and while the own
    /// database is brought to form: one at a time per own database, so
    /// that closing the migration role never ends another Version's
    /// migrations.
    pub(super) turn: tokio::sync::Mutex<()>,
    /// Held while the structure and the capture are compared with what is
    /// kept (`own_database_states`), and while a Version's migrations are
    /// committed and what they leave is kept: one at a time, so that a
    /// comparison never reads the own database and what is kept on either
    /// side of a commit.
    pub(super) comparing: tokio::sync::Mutex<()>,
    /// When this program last compared, or last tried to and could not, if
    /// it has: a comparison that could not be made is not tried again by
    /// every operation that follows, only at the next occasion.
    compared: Mutex<Option<Instant>>,
    /// Its outbox's shipments ([`relay`]).
    pub(super) shipping: relay::Shipping,
}

impl Known {
    pub(super) fn new(number: i64, platform_password: Secret, runtime_password: Secret) -> Self {
        Self {
            number,
            platform_password,
            runtime_password,
            key: OnceLock::new(),
            in_form: AtomicBool::new(false),
            turn: tokio::sync::Mutex::new(()),
            comparing: tokio::sync::Mutex::new(()),
            compared: Mutex::new(None),
            shipping: relay::Shipping::default(),
        }
    }

    /// Whether a comparison is due: never made in this run, or `every` ago.
    pub(super) fn due(&self, every: Duration) -> bool {
        self.compared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none_or(|at| at.elapsed() >= every)
    }

    pub(super) fn never_compared(&self) -> bool {
        self.compared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
    }

    pub(super) fn mark_compared(&self) {
        *self.compared.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }
}

/// A ready own database that is not served now, and why.
#[derive(Debug)]
pub(super) struct Unusable {
    /// `n`: the Application's id.
    pub(super) number: i64,
    /// `no-secret-key`, `does-not-open` or `not-sealed` (blackbox/CONTRACT.md,
    /// "Resources and Grants in full: At start").
    pub(super) problem: NotServed,
    /// Held while its passwords are replaced, so that two uses choose once.
    pub(super) replacing: tokio::sync::Mutex<()>,
    /// When a replacement was last tried: at most once in
    /// [`REPLACEMENT_EVERY`] for one own database (blackbox/CONTRACT.md,
    /// "Resources and Grants in full: At start"). Held only for a check and
    /// a write, never across an await.
    pub(super) attempted: Mutex<Option<Instant>>,
    /// When the problem was last written to the program's log: at most once
    /// a minute for each while it lasts. Held only for a check and a
    /// write, never across an await.
    said: log::Mention,
}

impl Unusable {
    pub(super) fn new(number: i64, problem: NotServed) -> Self {
        Self {
            number,
            problem,
            replacing: tokio::sync::Mutex::new(()),
            attempted: Mutex::new(None),
            said: log::Mention::default(),
        }
    }

    /// Writes the `own-database-unusable` record now, unless one was
    /// written less than a minute ago; `force` writes it whatever was
    /// written before (the start's record, for each).
    pub(super) fn mention(&self, application: &str, force: bool) {
        if !self.said.due(force) {
            return;
        }
        log::report(&OwnDatabaseUnusable {
            application,
            problem: self.problem.as_str(),
        });
    }
}

/// How often, at most, a replacement of an own database's passwords is
/// tried, after one failed: at later uses, at most once in this time.
pub(super) const REPLACEMENT_EVERY: Duration = Duration::from_secs(10);

/// The names of `n`'s database and roles.
pub(super) struct Names {
    pub(super) database: String,
    pub(super) platform: String,
    pub(super) owner: String,
    pub(super) runtime: String,
}

/// What the platform database's server says of an own database's form.
pub(super) struct Facts {
    form: i32,
    platform_role: bool,
    owned_by_platform_role: bool,
    owner_can_log_in: bool,
    owner_sessions: i64,
}

impl FromRow for Facts {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            form: row.try_get("form")?,
            platform_role: row.try_get("platform_role")?,
            owned_by_platform_role: row.try_get("owned")?,
            owner_can_log_in: row.try_get("owner_login")?,
            owner_sessions: row.try_get("owner_sessions")?,
        })
    }
}

impl Facts {
    /// Whether the own database must be brought to [`FORM`].
    pub(super) fn earlier(&self) -> bool {
        self.form < FORM || !self.platform_role || !self.owned_by_platform_role
    }

    /// Whether the migration role must be closed.
    pub(super) fn open(&self) -> bool {
        self.owner_can_log_in || self.owner_sessions > 0
    }
}

/// The facts of every ready own database (`$2` null) or of one (`$2` its
/// number), `$1` being `<p>`.
pub(super) const FACTS: &str = "
SELECT a.name, o.form,
       pr.oid IS NOT NULL AS platform_role,
       coalesce(pg_catalog.pg_get_userbyid(d.datdba) = $1 || '_app_' || o.application_id::text || '_platform', false) AS owned,
       coalesce(ow.rolcanlogin, false) AS owner_login,
       (SELECT pg_catalog.count(*) FROM pg_catalog.pg_stat_activity s
         WHERE s.usename = $1 || '_app_' || o.application_id::text || '_owner') AS owner_sessions
  FROM own_databases o
  JOIN applications a ON a.id = o.application_id
  LEFT JOIN pg_catalog.pg_roles pr ON pr.rolname = $1 || '_app_' || o.application_id::text || '_platform'
  LEFT JOIN pg_catalog.pg_roles ow ON ow.rolname = $1 || '_app_' || o.application_id::text || '_owner'
  LEFT JOIN pg_catalog.pg_database d ON d.datname = $1 || '_app_' || o.application_id::text
 WHERE o.ready AND ($2::bigint IS NULL OR o.application_id = $2)";

log::record_type! {
    /// An own database cannot be used.
    OwnDatabaseUnusable<'a> = "own-database-unusable", Warn {
        application: &'a str,
        problem: &'a str,
    }
}
