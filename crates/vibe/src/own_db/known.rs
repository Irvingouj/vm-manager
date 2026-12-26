use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use tokio_postgres::Row;

use crate::application_name::ApplicationName;
use crate::credentials::NotServed;
use crate::executor::IdentityKeys;
use crate::hidden::HiddenText;
use crate::log;
use crate::platform_db::FromRow;
use crate::random::{self, NoRandomness};
use crate::throttle::Throttle;

use super::problem::{Problem, steps};
use super::{FORM, VERIFIER_TIMEOUT, relay};

/// A password of an own database's role. No `Display`; its `Debug` shows
/// nothing of it.
#[derive(Debug, Clone)]
pub(super) struct Secret(HiddenText);

impl Secret {
    /// A password that was read back (opened from what was stored).
    pub(super) fn new(text: String) -> Self {
        Self(HiddenText::new(text))
    }

    /// The text, where the password is sent, sealed or hashed.
    pub(super) fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// 64 hex digits from the operating system's random source: 256 random
    /// bits.
    pub(super) fn generate() -> Result<Self, NoRandomness> {
        Ok(Self::new(random::hex::<32>()?))
    }

    /// The SCRAM-SHA-256 verifier Postgres stores: what is sent instead of
    /// the password.
    pub(super) fn verifier(&self) -> String {
        postgres_protocol::password::scram_sha_256(self.expose().as_bytes())
    }
}

impl super::OwnDatabases {
    /// The worker owns its place and password copies through all 4096
    /// rounds per role. Dropping the set aborts work still queued.
    pub(super) async fn verifiers<const N: usize>(
        places: &Arc<tokio::sync::Semaphore>,
        secrets: [&Secret; N],
    ) -> Result<[HiddenText; N], Problem> {
        let failed = || Problem::internal(steps::VERIFIERS);
        let derive = async {
            let place = Arc::clone(places)
                .acquire_owned()
                .await
                .map_err(|_| failed())?;
            // The worker can outlive its caller. Copy only after admission.
            let owned = secrets.map(Secret::clone);
            let mut deriving = tokio::task::JoinSet::new();
            #[expect(
                clippy::disallowed_methods,
                reason = "owner: own database verifier set; bound: PREPARING batches charged to OwnDatabases.deriving"
            )]
            let _worker = deriving.spawn_blocking(move || {
                let _place = place;
                owned.map(|secret| HiddenText::new(secret.verifier()))
            });
            deriving
                .join_next()
                .await
                .ok_or_else(failed)?
                .map_err(|_| failed())
        };
        Problem::within(steps::VERIFIERS, VERIFIER_TIMEOUT, derive).await?
    }
}

/// An own database that is ready.
#[derive(Debug)]
pub(super) struct Known {
    /// `n`: the Application's id.
    pub(super) number: i64,
    pub(super) platform_password: Secret,
    pub(super) runtime_password: Secret,
    /// Shared even across eviction and recreation of the runtime pool.
    pub(super) repair: parking_lot::Mutex<Arc<tokio::sync::OnceCell<crate::executor::Repair>>>,
    /// Its current keys and generation, shared across its pools and
    /// migrations and with a rotation (ADR 0053).
    pub(super) keys: Arc<IdentityKeys>,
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
    compared: Throttle,
    /// Its outbox's shipments ([`relay`]).
    pub(super) shipping: relay::Shipping,
}

impl Known {
    pub(super) fn new(number: i64, platform_password: Secret, runtime_password: Secret) -> Self {
        Self {
            number,
            platform_password,
            runtime_password,
            repair: parking_lot::Mutex::default(),
            keys: Arc::new(IdentityKeys::new()),
            in_form: AtomicBool::new(false),
            turn: tokio::sync::Mutex::new(()),
            comparing: tokio::sync::Mutex::new(()),
            compared: Throttle::default(),
            shipping: relay::Shipping::default(),
        }
    }

    /// Whether a comparison is due: never made in this run, or `every` ago.
    pub(super) fn due(&self, every: Duration) -> bool {
        self.compared.is_due(every)
    }

    pub(super) fn never_compared(&self) -> bool {
        self.compared.is_unmarked()
    }

    pub(super) fn mark_compared(&self) {
        self.compared.mark();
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
    pub(super) attempted: Throttle,
    /// When the problem was last written to the program's log: at most once
    /// a minute for each while it lasts. Held only for a check and a
    /// write, never across an await.
    said: Throttle,
}

impl Unusable {
    pub(super) fn new(number: i64, problem: NotServed) -> Self {
        Self {
            number,
            problem,
            replacing: tokio::sync::Mutex::new(()),
            attempted: Throttle::default(),
            said: Throttle::default(),
        }
    }

    /// Writes the `own-database-unusable` record now, unless one was
    /// written less than a minute ago; [`log::Mention::Always`] writes it
    /// whatever was written before (the start's record, for each).
    pub(super) fn mention(&self, application: &ApplicationName, how: log::Mention) {
        if !how.claim(&self.said) {
            return;
        }
        log::report(&OwnDatabaseUnusable {
            application: application.as_str(),
            problem: self.problem.word(),
        });
    }
}

/// How often, at most, a replacement of an own database's passwords is
/// tried, after one failed: at later uses, at most once in this time.
pub(super) const REPLACEMENT_EVERY: Duration = Duration::from_secs(10);

/// The names of `n`'s database and roles.
pub(super) struct Names {
    pub(super) number: i64,
    pub(super) database: String,
    pub(super) platform: String,
    pub(super) owner: String,
    pub(super) runtime: String,
}

/// What the platform database's server says of an own database's form.
pub(super) struct Facts {
    pub(super) form: i32,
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
 WHERE NOT a.retiring AND o.ready AND ($2::bigint IS NULL OR o.application_id = $2)";

log::record_type! {
    /// An own database cannot be used.
    OwnDatabaseUnusable<'a> = "own-database-unusable", Warn {
        application: &'a str,
        problem: &'a str,
    }
}
