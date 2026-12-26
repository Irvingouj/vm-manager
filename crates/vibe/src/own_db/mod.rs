//! The Own-database provisioner and migrator (ADR 0004, ADR 0013, ADR 0016,
//! ADR 0017; blackbox/CONTRACT.md, "The Application's own database" and
//! "The platform's part of an own database is out of a migration's reach").
//!
//! Interface: [`OwnDatabases::load`] once at start, then
//! [`OwnDatabases::bring_to_form`] before the program serves;
//! [`OwnDatabases::prepare`] when a Version is sent: makes sure the
//! Application's own database exists and applies the Version's pending
//! [`Migration`]s, or says which failed or broke a rule and why
//! ([`Problem`]); [`OwnDatabases::pool`], for the Operation gateway: the
//! bounded pool of the runtime role's connections to it.
//!
//! For the Application the platform numbers `n` (its id in the platform
//! database) and the platform database `<p>`, the own database is `<p>_app_<n>`
//! with three roles beside it:
//!
//! - `<p>_app_<n>_platform`, the platform's own role for this database: it
//!   owns the database and the schema `vm` with everything in it (the keys,
//!   the Change history, the record of migrations, the capture and identity
//!   functions). It is an inheriting member of the migration role, which is
//!   what lets it put the capture triggers on the migration role's tables;
//!   it never reads an Application's table;
//! - `<p>_app_<n>_owner`, the migration role: owns what the migrations make
//!   and nothing else; `CONNECT` and `CREATE` on the database, `USAGE` and
//!   `CREATE` on `public`, in `vm` only what the host calls on its session
//!   (`own_db_schema.sql`). It cannot log in (`NOLOGIN`, no password)
//!   except while the platform applies migrations: then it is given a
//!   fresh random password, kept only in memory and valid for minutes, and
//!   is closed again (no login, no password, its sessions ended) whether
//!   the Version applied, failed or was refused, and at every start;
//! - `<p>_app_<n>_runtime`, the login Application code runs as: `CONNECT`
//!   to this database alone, `USAGE` on its schemas, rows only (`SELECT`,
//!   `INSERT`, `UPDATE`, `DELETE`, and its sequences' `USAGE` and `SELECT`)
//!   in whatever the migration role makes, through default privileges; no
//!   `CREATE`, no `TEMPORARY`, no `TRUNCATE`, member of no role.
//!
//! The platform's role and the runtime role have passwords the platform
//! generates, stores in the platform database (table `own_databases`) sealed
//! under the installation's key for the Application's row
//! (crate::credentials), and never prints; Postgres is only ever sent SCRAM
//! verifiers. Without that key no own database is served
//! (blackbox/CONTRACT.md, "Resources and Grants in full: At start"): every
//! operation that would use one fails `unavailable` without reaching it;
//! a Version sent to one, with or without migrations, is `503`
//! `unavailable` and is not recorded; and a first Version, which would make
//! one, is `409` `no-secret-key` and is not kept. One whose stored passwords
//! do not open (another key, passwords moved from another Application) gets
//! new ones at its next use — a request that uses it, or a Version sent to
//! it — set on its roles as the platform's own role, sealed, with the record
//! `own-database-passwords-replaced`; a replacement that fails is tried
//! again at a later use, at most once in 10 seconds. Nothing of the
//! Application's data or Change history is touched.
//!
//! The platform's own role (that of `VIBE_DATABASE_URL`) needs only
//! `CREATEDB` and `CREATEROLE`: it creates the three roles, makes itself
//! able to `SET ROLE` to the platform's role of the database (what Postgres
//! asks of a non-superuser creating a database for another role), and
//! creates the database with that role as its owner. It never connects to
//! an own database. Everything inside one is done over a connection logged
//! in as the database's platform role (its comment, the privileges, the
//! schema `vm`, reading the keys and the record of migrations, ending the
//! migration role's sessions), except the migrations' transaction, which
//! runs on the migration role's own session: only that session sees what
//! its transaction has not committed. There the host's own work is calls
//! of functions of `vm` that pin their search path, whose results are kept
//! in the host's memory, never in the database (see [`OwnDatabases::migrate`]).
//!
//! Provisioning is repeatable: each step is skipped or done again harmlessly
//! if a crash left it half done, and the own database is marked ready in the
//! platform database only once every step is done. Concurrent provisioning
//! of one Application takes turns on a transaction-level advisory lock.
//!
//! The form of an own database (`own_databases.form`, [`FORM`]): which
//! form of the platform's part the program last brought it to. At start,
//! and before the first use of one that is not known to be in form, an own
//! database in an earlier form (no platform role, the database or `vm`
//! owned by the migration role, an older `own_db_schema.sql`) is brought
//! to this one, its history, keys and rows unchanged; and the migration
//! role is closed. One that cannot be is not served until it can.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::platform_db::{Client, Prepared};
use parking_lot::{Mutex, RwLock};
use tokio::task::JoinSet;
use tokio_postgres::Row;

use crate::application_name::ApplicationName;
use crate::credentials::{
    NotServed, Password as WhichPassword, Vault, is_sealed_own_password, open_own_password,
    seal_own_password,
};
use crate::executor::{
    self, AuditMore, IdentityKey, IdentityKeyLease, IdentityKeyState, LeaseError, Level, Levels,
    Password, Source, Target,
};
use crate::hidden::HiddenText;
use crate::log;
use crate::platform_db::{
    DatabaseAddress, DbError, FromRow, Ident, PlatformDatabase, Statement, sql,
};

use self::known::{FACTS, Facts, Known, Secret, Unusable};
use self::relay::Asked;

mod history;
mod known;
mod migrate;
mod problem;
mod provision;
mod relay;
mod retirement;
pub(crate) use retirement::Claim;
mod structure;

#[cfg(test)]
pub(crate) use history::testing::samples as history_samples;
pub use history::{
    ChangeKind, HistoryAnswer, HistoryKey, HistoryRead, KeyValue, RecordedChange,
    recorded as recorded_changes,
};
pub use problem::{Migration, Problem, Recorded, Step, continues, steps};
pub(crate) use problem::{Mismatch, ProposedMigration, first_difference};

/// The form of the platform's part of an own database this program brings
/// every one to: 10 adds key generations, transaction-id-ordered retired key
/// history bounded to 8 pairs, and durable rotation audit; 9 pairs
/// partitioned table updates from the row
/// trigger and refuses moves between partitions as `VM007`; 8 added the
/// partition-touch triggers and strict partition migration audit; 7 asks
/// only whether a cast to json exists before checking its function in
/// `vm.capture_guard()`; 6 preserves monitored structure across upgrades
/// and handles row trigger name collisions; 5 captures new partitions
/// (4 added reading a rewrite's rows; 2 kept the history in `vm.history`).
/// Raise it whenever `own_db_schema.sql` or the roles change, so that
/// every own database is brought to the new form at the next start.
pub const FORM: i32 = 10;

/// The form that added `vm.key_rotations` and the rotation functions
/// (ADR 0053). A ready own database in an earlier form has no rotation
/// records to drain; one in this form or later keeps the table.
pub(super) const KEY_ROTATIONS_FORM: i32 = 10;

/// The SHA-256 (hex) of `own_db_schema.sql` followed by [`vm_grants`] of two
/// fixed names, as it was when [`FORM`] was last raised. A unit test holds
/// the two together: it fails when the schema or the grants change, which
/// is when `FORM` must be raised.
#[cfg(test)]
const FORM_FINGERPRINT: &str = "d9ac39356fe6a9915d65dd4f6bf0f69ae7129aaf922de57af1e97b757f478b43";

/// The longest opening a connection to an own database may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest deriving the roles' SCRAM verifiers may take.
const VERIFIER_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest setting up or bringing to form one own database may take.
const SETUP_TIMEOUT: Duration = Duration::from_secs(20);

/// The longest applying a Version's pending migrations may take, waiting
/// for another Version's migrations and reading the migrations' text
/// included. Below the server's limit on one connection (60 s), so the
/// sender is answered. Past it the statement running is cancelled and the
/// transaction rolled back.
pub const MIGRATION_TIMEOUT: Duration = Duration::from_secs(45);

/// The longest closing the migration role again may take, after the
/// migrations, whatever became of them.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a password given to the migration role is valid (`VALID
/// UNTIL`): past it, should the program have been stopped before closing
/// the role again, the password no longer logs in.
const LOGIN_VALID: Duration = Duration::from_secs(60);

/// How long ending one of the migration role's sessions is waited for
/// (`pg_terminate_backend`'s second argument is its whole milliseconds).
const TERMINATE_WAIT: Duration = Duration::from_secs(2);

/// After a cancel, how long the statement has to come back with
/// Postgres's answer before the connection is dropped (which rolls back).
const CANCEL_GRACE: Duration = Duration::from_secs(3);

/// Runtime pools held at once. Past it the least recently used is let go
/// (its idle connections close; operations running on it finish), and
/// made again when next needed. With [`RUNTIME_POOL_SIZE`], the cached
/// pools hold at most 320 connections, excluding work finishing on evicted pools.
pub const OWN_POOLS_HELD: usize = 64;

/// Connections of one own database's runtime pool, open or being opened.
/// Four transactions in one request leave room for another request's query.
pub const RUNTIME_POOL_SIZE: usize = 5;

/// How often, at most, the structure and the capture of an own database
/// are compared with what is kept, with a write (blackbox/CONTRACT.md, "What
/// something else changed").
const COMPARE_EVERY: Duration = Duration::from_secs(30);

/// Versions being sent at once in the program, across all Applications,
/// whether or not their senders still wait (blackbox/CONTRACT.md, "The
/// migration role's password": "At most 8"). Past it a Version is answered
/// unavailable at once, before anything of it is done.
const PREPARING: usize = 8;

/// The longest a Version's sender waits for it to be applied and
/// recorded: past [`MIGRATION_TIMEOUT`] and [`CLOSE_TIMEOUT`] together, and
/// below the server's limit on one connection (60 s).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(58);

/// The longest a role or database name may be: Postgres cuts longer ones.
const MAX_IDENTIFIER: usize = crate::platform_db::IDENTIFIER_BYTES;

/// The advisory lock every migration transaction, and every setting up of
/// the platform's part, takes in its own database: "vmmigrat".
const MIGRATIONS_LOCK: i64 = 0x766d_6d69_6772_6174;

/// The longest a rotation of an own database's keys may take, waiting for an
/// operation or a migration holding their read side included.
const ROTATE_TIMEOUT: Duration = Duration::from_secs(20);

/// The longest a failed rotation's reconciliation with `vm.keys` and the
/// pending key rotations may take.
const RECONCILE_KEYS_TIMEOUT: Duration = Duration::from_secs(10);

/// The most rotation audits one read selects, and the most reads one drain
/// turn performs before leaving any remainder for a later turn.
const ROTATION_AUDIT_BATCH: i64 = 16;
const ROTATION_AUDIT_BATCHES_PER_TURN: usize = 4;

/// The platform's schema `vm`, made sure of (idempotent).
const PLATFORM_SCHEMA: &str = include_str!("../own_db_schema.sql");

/// What the runtime role `runtime` and the migration role `owner` (both
/// quoted) may do in `vm`: use the schema, call `vm.identity()` and
/// `vm.transaction_key()`; the runtime role also the check before a
/// write's commit (`vm.before_commit()`); the migration role also what the
/// host calls on its session during migrations. No table: the outbox is
/// the platform's role's alone (blackbox/CONTRACT.md, "Where it is kept").
/// Not the capture's trigger functions: Postgres asks for `EXECUTE` on a
/// trigger's function of whoever makes the trigger, so a migration cannot
/// make a trigger of its own that calls one (`42501`). Nothing else.
fn vm_grants(owner: &Ident, runtime: &Ident) -> Statement {
    sql!(
        "REVOKE ALL ON SCHEMA vm FROM {runtime}, {owner};
         GRANT USAGE ON SCHEMA vm TO {runtime}, {owner};
         REVOKE ALL ON ALL TABLES IN SCHEMA vm FROM {runtime}, {owner};
         REVOKE ALL ON ALL SEQUENCES IN SCHEMA vm FROM {runtime}, {owner};
         REVOKE ALL ON ALL FUNCTIONS IN SCHEMA vm FROM {runtime}, {owner};
         GRANT EXECUTE ON FUNCTION vm.identity(), vm.transaction_key() TO {runtime}, {owner};
         GRANT EXECUTE ON FUNCTION vm.capture_new_tables(), vm.capture_state(),
             vm.capture_problems(), vm.applied_migrations(),
             vm.structure_state(), vm.record_migration(integer, text, text),
             vm.application_owned(oid), vm.structure_snapshot(),
             vm.record_structure(jsonb), vm.capture_guard(), vm.capture_touch(),
             vm.partition_touch_ok(oid),
             vm.rewrite_begin(text), vm.rewrites_seen(), vm.rewrite_after(text),
             vm.rewrite_roots(text, text[]),
             vm.rewrite_keep(text, oid, smallint, jsonb[], jsonb[]),
             vm.rewrite_read(text, oid, smallint), vm.rewrite_before(text, text[]),
             vm.rewrite_record_after(text, oid[]), vm.rewrite_record(text, oid),
             vm.rewrite_done(text, boolean), vm.partition_has_rows(oid) TO {owner};
         GRANT EXECUTE ON FUNCTION vm.before_commit() TO {runtime};",
        owner = owner,
        runtime = runtime
    )
}

/// The statements, made by Postgres with its own quoting, that give the
/// platform's role (the session's user) whatever in `vm` the migration
/// role (`$1`) owns: an own database in the form before ADR 0017, where
/// the migration role owned everything.
const TAKE_OVER_VM: &str = "
SELECT x.s FROM (
  SELECT 1 AS o, pg_catalog.format('ALTER SCHEMA vm OWNER TO %I', CURRENT_USER) AS s
    FROM pg_catalog.pg_namespace n
   WHERE n.nspname = 'vm' AND pg_catalog.pg_get_userbyid(n.nspowner) = $1
  UNION ALL
  SELECT 2, pg_catalog.format(CASE c.relkind WHEN 'm' THEN 'ALTER MATERIALIZED VIEW %s OWNER TO %I'
                                              ELSE 'ALTER TABLE %s OWNER TO %I' END,
                              c.oid::pg_catalog.regclass, CURRENT_USER)
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
   WHERE n.nspname = 'vm' AND pg_catalog.pg_get_userbyid(c.relowner) = $1
     AND (c.relkind IN ('r', 'p', 'v', 'm')
          OR (c.relkind = 'S' AND NOT EXISTS (
                SELECT FROM pg_catalog.pg_depend d
                 WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass
                   AND d.objid = c.oid AND d.deptype IN ('a', 'i'))))
  UNION ALL
  SELECT 3, pg_catalog.format('ALTER ROUTINE %s OWNER TO %I', p.oid::pg_catalog.regprocedure, CURRENT_USER)
    FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
   WHERE n.nspname = 'vm' AND pg_catalog.pg_get_userbyid(p.proowner) = $1
  UNION ALL
  SELECT 4, pg_catalog.format(CASE t.typtype WHEN 'd' THEN 'ALTER DOMAIN %s OWNER TO %I'
                                             ELSE 'ALTER TYPE %s OWNER TO %I' END,
                              t.oid::pg_catalog.regtype, CURRENT_USER)
    FROM pg_catalog.pg_type t JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
   WHERE n.nspname = 'vm' AND pg_catalog.pg_get_userbyid(t.typowner) = $1
     AND (t.typtype IN ('e', 'd', 'r')
          OR (t.typtype = 'c' AND EXISTS (SELECT FROM pg_catalog.pg_class c
                                           WHERE c.oid = t.typrelid AND c.relkind = 'c')))
) x ORDER BY x.o";

/// The own database's current keys and generation, read as the platform's
/// role.
async fn read_keys(client: &impl Prepared) -> Result<IdentityKeyState, Problem> {
    let row = client
        .query_one("SELECT generation, k1, k2 FROM vm.keys", &[])
        .await
        .map_err(|e| Problem::postgres(steps::KEYS, &e))?;
    key_state_of(KeyParts::from_row(&row).map_err(|_| Problem::internal(steps::KEYS))?)
}

/// Replaces the current pair with a fresh one made inside the own database,
/// retiring the previous pair with the open read-only transaction keys,
/// recording the durable audit and answering the new pair and generation.
/// Runs in its own transaction and parses the answer only after its commit.
async fn rotate_on(
    client: &mut Client,
    by: &str,
    readers: &[Arc<str>],
) -> Result<IdentityKeyState, Problem> {
    let transaction = client
        .transaction()
        .await
        .map_err(|e| Problem::postgres(steps::ROTATE_KEYS, &e))?;
    let readers_text: Vec<&str> = readers.iter().map(AsRef::as_ref).collect();
    let params: [&(dyn tokio_postgres::types::ToSql + Sync); 2] = [&by, &readers_text];
    let row = transaction
        .query_one(
            "SELECT generation, k1, k2 FROM vm.rotate_keys($1, $2)",
            &params,
        )
        .await
        .map_err(|e| Problem::postgres(steps::ROTATE_KEYS, &e))?;
    transaction
        .commit()
        .await
        .map_err(|e| Problem::postgres(steps::ROTATE_KEYS, &e))?;
    key_state_of(KeyParts::from_row(&row).map_err(|_| Problem::internal(steps::ROTATE_KEYS))?)
}

/// Prunes retired key pairs no active transaction can need, as the platform
/// role.
async fn prune_keys(client: &impl Prepared) -> Result<(), Problem> {
    client
        .query_one("SELECT vm.prune_key_history() AS pruned", &[])
        .await
        .map(|_| ())
        .map_err(|e| Problem::postgres(steps::KEYS, &e))
}

/// Whether another session still holds a row write lock on `vm.keys` in
/// this database, as a rotation whose connection was lost or timed out may.
/// `pg_locks.relation` is a database-local OID, so the lock's database must
/// be this one too.
async fn rotation_in_progress(client: &impl Prepared) -> Result<bool, Problem> {
    let row = client
        .query_one(
            "SELECT EXISTS (
                SELECT 1
                  FROM pg_catalog.pg_locks l
                 WHERE l.locktype = 'relation'
                   AND l.relation = pg_catalog.to_regclass('vm.keys')
                   AND l.database = (
                       SELECT oid FROM pg_catalog.pg_database
                        WHERE datname = pg_catalog.current_database()
                   )
                   AND l.pid <> pg_catalog.pg_backend_pid()
                   AND l.mode IN ('RowShareLock', 'RowExclusiveLock')
            ) AS pending",
            &[],
        )
        .await
        .map_err(|e| Problem::postgres(steps::KEYS, &e))?;
    row.try_get("pending")
        .map_err(|_| Problem::internal(steps::KEYS))
}

/// One unemitted rotation audit row of `vm.key_rotations`.
struct PendingRotation {
    generation: i64,
    by_user: String,
}

impl FromRow for PendingRotation {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            generation: row.try_get("generation")?,
            by_user: row.try_get("by_user")?,
        })
    }
}

/// Writes the program log record of unemitted rotations in bounded batches,
/// marking each row emitted only after its record was written. Answers
/// whether a full turn may have left more rows for a later turn.
async fn drain_pending_key_rotations(
    application: &ApplicationName,
    client: &impl Prepared,
) -> Result<AuditMore, DbError> {
    for _ in 0..ROTATION_AUDIT_BATCHES_PER_TURN {
        let rows = client
            .query(
                "SELECT generation, by_user
                   FROM vm.key_rotations
                  WHERE NOT emitted
                  ORDER BY generation
                  LIMIT $1",
                &[&ROTATION_AUDIT_BATCH],
            )
            .await
            .map_err(DbError::from)?;
        for row in &rows {
            let PendingRotation {
                generation,
                by_user,
            } = PendingRotation::from_row(row)
                .map_err(|_| DbError::unexpected("a pending rotation audit row"))?;
            let number = u64::try_from(generation)
                .map_err(|_| DbError::unexpected("a pending rotation generation"))?;
            log::report(&HistoryKeysRotated {
                application: application.as_str(),
                by: &by_user,
                generation: number,
            });
            client
                .execute(
                    "UPDATE vm.key_rotations SET emitted = true WHERE generation = $1",
                    &[&generation],
                )
                .await
                .map_err(DbError::from)?;
        }
        if usize::try_from(ROTATION_AUDIT_BATCH).ok() != Some(rows.len()) {
            return Ok(AuditMore::Done);
        }
    }
    Ok(AuditMore::More)
}

/// The current keys read (or rotated to) together with whether audit rows
/// remain for a later turn.
struct KeysWithAudit {
    state: IdentityKeyState,
    audit: AuditMore,
}

/// An own database that is ready, with its sealed passwords as the columns
/// `name` (the Application's), `application_id`, `platform_password` and
/// `runtime_password` hold them.
struct StoredOwn {
    /// Text: the edge. `load` makes it an `ApplicationName`, and leaves out
    /// a row whose name fails the rule (no request can carry such a name, so
    /// nothing could have asked for it).
    name: String,
    number: i64,
    platform: Option<String>,
    runtime: Option<String>,
}

impl FromRow for StoredOwn {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            name: row.try_get("name")?,
            number: row.try_get("application_id")?,
            platform: row.try_get("platform_password")?,
            runtime: row.try_get("runtime_password")?,
        })
    }
}

/// The column `platform_password` of an own database's row.
struct StoredPassword(Option<HiddenText>);

impl FromRow for StoredPassword {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        row.try_get::<_, Option<String>>("platform_password")
            .map(|text| Self(text.map(HiddenText::new)))
    }
}

/// The two halves of an own database's identity key and its generation.
struct KeyParts {
    generation: i64,
    k1: Vec<u8>,
    k2: Vec<u8>,
}

impl FromRow for KeyParts {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            generation: row.try_get("generation")?,
            k1: row.try_get("k1")?,
            k2: row.try_get("k2")?,
        })
    }
}

fn key_state_of(parts: KeyParts) -> Result<IdentityKeyState, Problem> {
    let KeyParts { generation, k1, k2 } = parts;
    let key = IdentityKey::from_parts(&k1, &k2).ok_or_else(|| Problem::internal(steps::KEYS))?;
    let generation = u64::try_from(generation).map_err(|_| Problem::internal(steps::KEYS))?;
    Ok(IdentityKeyState::new(key, generation))
}

/// The runtime pools held, with when each was last used.
struct Pools {
    /// At most [`OWN_POOLS_HELD`].
    held: HashMap<Arc<ApplicationName>, Held>,
    clock: u64,
}

struct Held {
    pool: Arc<executor::Pool>,
    used: u64,
}

/// What the capture triggers of each table were, by table: its name and
/// the identity of its triggers' catalog rows (`vm.capture_state()`).
type CaptureState = Vec<CaptureRow>;

/// A row of `vm.capture_state()`: a table's oid and name, and the identity
/// of its triggers' catalog rows.
struct CaptureRow {
    table_oid: u32,
    table_name: String,
    triggers: String,
}

pub struct OwnDatabases {
    platform: Arc<PlatformDatabase>,
    /// The installation's key, as the keys the role passwords are sealed
    /// and opened with; `None` when the program was started without it, and
    /// then no own database is served.
    vault: Option<Arc<Vault>>,
    /// Where Postgres is: the platform database's server.
    host: String,
    port: u16,
    /// `<p>`, which begins every own database's and role's name.
    prefix: String,
    limits: executor::Limits,
    /// The installation's limits, which each runtime pool's statements take
    /// theirs from.
    current: Arc<crate::limits::Current>,
    /// Every ready own database, by Application: one entry per Application
    /// that has had a Version, as the registry holds one serving Version
    /// per Application. Held only for a lookup or an insert, never across
    /// an await.
    known: RwLock<HashMap<Arc<ApplicationName>, Arc<Known>>>,
    /// Every ready own database that is not served now (no key, a password
    /// that does not open), by Application, with the reason. One whose
    /// passwords do not open gets new ones at its next use and moves to
    /// `known`. Held only for a lookup or an insert, never across an await.
    unusable: RwLock<HashMap<Arc<ApplicationName>, Arc<Unusable>>>,
    /// Each Application's forgetting, by name: a number that rises when
    /// [`OwnDatabases::forget`] lets it go, so that a provisioning or a
    /// replacement under way does not put it back into `known`. Held only
    /// for a check or a write, never across an await, and after `known`.
    forgotten: Mutex<HashMap<Arc<ApplicationName>, u64>>,
    /// Held only to find, make or let go of a pool, never across an await.
    pools: Mutex<Pools>,
    /// The Versions being sent, each a task of its own so that it runs to
    /// its end whether or not its sender waits for it
    /// ([`OwnDatabases::to_the_end`]); at most [`PREPARING`]. Each ends by
    /// itself within its time limits; any still running are ended when
    /// this is dropped. Held only to spawn or reap, never across an await.
    preparing: Mutex<JoinSet<()>>,
    /// At most PREPARING blocking parses, including any whose deadline
    /// expired while the parser was in one migration. The next submission
    /// reaps completed tasks. A full set refuses new work immediately.
    parsing: Mutex<JoinSet<()>>,
    /// Separate from migration parsing. Waiting for room and deriving
    /// together get VERIFIER_TIMEOUT, including after an earlier timeout.
    deriving: Arc<tokio::sync::Semaphore>,
    /// What every shipment needs ([`relay`]).
    courier: Arc<relay::Courier>,
    /// The shipments running, at most one per own database ([`relay`]):
    /// owned here, reaped as new ones start, ended when this is dropped.
    /// Each ends by itself once its outbox is empty or a step failed, every
    /// step within its time limit. Held only to spawn or reap, never across
    /// an await.
    shipments: Mutex<JoinSet<()>>,
}

impl OwnDatabases {
    /// Reads every ready own database from the platform database. With the
    /// key, each row's role passwords are opened; a row whose passwords do
    /// not open, a row still in clear (which the sealing at start did not
    /// reach), and every row when there is no key, is held as not served
    /// (`does-not-open`, `not-sealed`, `no-secret-key`) and written to the
    /// log once. A row with no platform password (one made before ADR 0017)
    /// gets one, sealed, now; what the row holds is what is served. Connects
    /// to none of them.
    pub async fn load(
        platform: Arc<PlatformDatabase>,
        address: &DatabaseAddress,
        vault: Option<Arc<Vault>>,
        current: Arc<crate::limits::Current>,
    ) -> Result<Self, DbError> {
        let rows = platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        "SELECT a.name, o.application_id, o.platform_password, o.runtime_password
                         FROM own_databases o JOIN applications a ON a.id = o.application_id
                         WHERE NOT a.retiring AND (a.expires_at IS NULL OR a.expires_at > now()) AND o.ready",
                        &[],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let mut known = HashMap::with_capacity(rows.len());
        let mut unusable: HashMap<Arc<ApplicationName>, Arc<Unusable>> = HashMap::new();
        for row in &rows {
            let StoredOwn {
                name,
                number,
                platform: stored_platform,
                runtime: stored_runtime,
            } = StoredOwn::from_row(row)?;
            let Ok(name) = ApplicationName::shaped(&name) else {
                continue;
            };
            let opened = match &vault {
                None => Opened::NoKey,
                Some(vault) => {
                    Self::open_passwords(
                        &platform,
                        vault,
                        number,
                        stored_platform.as_deref(),
                        stored_runtime.as_deref(),
                    )
                    .await?
                }
            };
            match opened {
                Opened::Values {
                    platform: platform_password,
                    runtime: runtime_password,
                } => {
                    known.insert(
                        Arc::new(name.clone()),
                        Arc::new(Known::new(number, platform_password, runtime_password)),
                    );
                }
                Opened::NoKey => {
                    unusable.insert(
                        Arc::new(name.clone()),
                        unusable_of(&name, number, NotServed::NoSecretKey),
                    );
                }
                Opened::Clear => {
                    unusable.insert(
                        Arc::new(name.clone()),
                        unusable_of(&name, number, NotServed::NotSealed),
                    );
                }
                Opened::DoesNotOpen => {
                    unusable.insert(
                        Arc::new(name.clone()),
                        unusable_of(&name, number, NotServed::DoesNotOpen),
                    );
                }
            }
        }
        Ok(Self {
            host: address.host().to_owned(),
            port: address.port(),
            prefix: address.database().to_owned(),
            vault,
            limits: executor::Limits {
                size: RUNTIME_POOL_SIZE,
                ..executor::Limits::default()
            },
            current,
            known: RwLock::new(known),
            unusable: RwLock::new(unusable),
            forgotten: Mutex::new(HashMap::new()),
            pools: Mutex::new(Pools {
                held: HashMap::with_capacity(OWN_POOLS_HELD),
                clock: 0,
            }),
            preparing: Mutex::new(JoinSet::new()),
            parsing: Mutex::new(JoinSet::new()),
            deriving: Arc::new(tokio::sync::Semaphore::new(PREPARING)),
            courier: Arc::new(relay::Courier::new(
                Arc::clone(&platform),
                address.host().to_owned(),
                address.port(),
            )),
            shipments: Mutex::new(JoinSet::new()),
            platform,
        })
    }

    /// The two role passwords as the row stores them, opened; a platform
    /// password that is not stored yet (a row from before ADR 0017) is
    /// chosen and sealed now, and what the row then holds is what is
    /// served (another program may have filled it meanwhile).
    async fn open_passwords(
        platform: &PlatformDatabase,
        vault: &Vault,
        number: i64,
        stored_platform: Option<&str>,
        stored_runtime: Option<&str>,
    ) -> Result<Opened, DbError> {
        // The clear form of before, which the sealing at start did not
        // reach: not served until a later start seals it.
        let Some(stored_runtime) = stored_runtime else {
            return Ok(Opened::Clear);
        };
        if !is_sealed_own_password(stored_runtime) {
            return Ok(Opened::Clear);
        }
        let platform_password = match stored_platform {
            Some(stored) => {
                if !is_sealed_own_password(stored) {
                    return Ok(Opened::Clear);
                }
                match open_own_password(vault, number, WhichPassword::Platform, stored) {
                    Some(password) => Secret::new(password),
                    None => return Ok(Opened::DoesNotOpen),
                }
            }
            None => {
                let fresh = Secret::generate().map_err(|_| {
                    DbError::unexpected(
                        "sealing an own database's password: the operating system gave no randomness",
                    )
                })?;
                let sealed =
                    seal_own_password(vault, number, WhichPassword::Platform, fresh.expose())
                        .ok_or_else(|| {
                            DbError::unexpected(
                                "sealing an own database's password: the operating system gave no randomness",
                            )
                        })?;
                // Stored under its own statement, and the value that is
                // served is what the row holds afterwards: a row another
                // program filled meanwhile is not overwritten.
                let updated: Option<HiddenText> = platform
                    .pool()
                    .run(async |client: &mut Client| {
                        let row = client
                            .query_opt(
                                "UPDATE own_databases SET platform_password = $2
                                 WHERE application_id = $1 AND platform_password IS NULL
                                 RETURNING platform_password",
                                &[&number, &sealed],
                            )
                            .await?;
                        match row {
                            // What was just stored is not NULL: a NULL here
                            // is an error, as it always was.
                            Some(row) => row
                                .try_get::<_, String>("platform_password")
                                .map(|text| Some(HiddenText::new(text)))
                                .map_err(DbError::from),
                            None => Ok(None),
                        }
                    })
                    .await?;
                let stored = match updated {
                    Some(stored) => stored,
                    None => platform
                        .pool()
                        .run(async |client: &mut Client| {
                            let row = client
                                .query_opt(
                                    "SELECT platform_password FROM own_databases
                                          WHERE application_id = $1",
                                    &[&number],
                                )
                                .await?;
                            match row {
                                Some(row) => StoredPassword::from_row(&row)
                                    .map(|stored| stored.0)
                                    .map_err(DbError::from),
                                None => Ok(None),
                            }
                        })
                        .await?
                        .unwrap_or_else(|| HiddenText::new(String::new())),
                };
                if !is_sealed_own_password(stored.as_str()) {
                    return Ok(Opened::Clear);
                }
                match open_own_password(vault, number, WhichPassword::Platform, stored.as_str()) {
                    Some(password) => Secret::new(password),
                    None => return Ok(Opened::DoesNotOpen),
                }
            }
        };
        let runtime = match open_own_password(vault, number, WhichPassword::Runtime, stored_runtime)
        {
            Some(password) => Secret::new(password),
            None => return Ok(Opened::DoesNotOpen),
        };
        Ok(Opened::Values {
            platform: platform_password,
            runtime,
        })
    }
}

/// What opening an own database's stored passwords came to.
enum Opened {
    /// Both open; the own database is served.
    Values { platform: Secret, runtime: Secret },
    /// No key was given: not served, and no value opened.
    NoKey,
    /// A password is still in the clear form of before: the sealing at
    /// start did not reach the row, which is not served until it does.
    Clear,
    /// Sealed, and does not open: another key, or a value moved from
    /// another Application's row.
    DoesNotOpen,
}

/// An own database that is ready: its Application's name as the map holds it,
/// and what is known of it.
struct KnownOwn {
    name: Arc<ApplicationName>,
    known: Arc<Known>,
}

/// An own database held as not served, its record written at start.
fn unusable_of(name: &ApplicationName, number: i64, problem: NotServed) -> Arc<Unusable> {
    let held = Arc::new(Unusable::new(number, problem));
    held.mention(name, log::Mention::Always);
    held
}

impl OwnDatabases {
    /// Before the program serves: provision Applications from before own
    /// databases, then bring every ready own database to
    /// [`FORM`] and close its migration role (the program may have been
    /// stopped while one was open). One that cannot be is logged and left
    /// out of form, so it is not served until it can be.
    pub async fn bring_to_form(&self) {
        if self.vault.is_some()
            && let Err(error) = self.provision_early_applications().await
        {
            log::report(&OwnDatabasesNotChecked {
                error: error.to_string(),
            });
        }
        let prefix = self.prefix.as_str();
        let rows = self
            .platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(FACTS, &[&prefix, &None::<i64>])
                    .await
                    .map_err(DbError::from)
            })
            .await;
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                log::report(&OwnDatabasesNotChecked {
                    error: error.to_string(),
                });
                return;
            }
        };
        for row in &rows {
            let Ok(name) = row.try_get::<_, ApplicationName>("name") else {
                continue;
            };
            let Some(KnownOwn { known, .. }) = self.known(&name) else {
                continue;
            };
            let in_form = match Facts::from_row(row) {
                Ok(facts) if !facts.earlier() && !facts.open() => {
                    known.in_form.store(true, Ordering::Release);
                    true
                }
                _ => match self.ensure_form(&name, &known).await {
                    Ok(()) => true,
                    Err(problem) => {
                        log::report(&OwnDatabaseNotInForm {
                            application: name.as_str(),
                            problem: problem.step(),
                        });
                        false
                    }
                },
            };
            if in_form {
                // Read keys, prune safely and drain one bounded turn of
                // unrecorded rotation audit before serving; any remaining
                // rows stay for later uses or starts, and an unreachable
                // own database is read again at its next use.
                let _synced = self.ensure_identity_keys(&name, &known).await;
            }
        }
    }

    /// Runs `work` to its end as a task of its own, held in
    /// [`OwnDatabases::preparing`], and answers what it came to, waited for
    /// up to [`ANSWER_TIMEOUT`]. For sending a Version: it runs to its end
    /// (the migrations committed and the Version recorded, or neither; the
    /// migration role closed again) also when its sender goes away before
    /// the answer (blackbox/CONTRACT.md, "The migration role's password").
    /// Each such task ends by itself within its own time limits. At most
    /// [`PREPARING`] at once; past it, refused at once.
    pub async fn to_the_end<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, NotToTheEnd> {
        let (done, answer) = tokio::sync::oneshot::channel();
        {
            let mut preparing = self.preparing.lock();
            while preparing.try_join_next().is_some() {}
            if preparing.len() >= PREPARING {
                return Err(NotToTheEnd::Busy);
            }
            preparing.spawn(async move {
                let outcome = work.await;
                // Nobody may be waiting any more: then the outcome is only
                // what the databases now hold.
                done.send(outcome).ok();
            });
        }
        match tokio::time::timeout(ANSWER_TIMEOUT, answer).await {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(_)) => Err(NotToTheEnd::Failed(
                "sending the Version: its task ended without an answer",
            )),
            Err(_) => Err(NotToTheEnd::Failed(
                "sending the Version: it did not finish in time",
            )),
        }
    }

    /// Makes sure the own database of the Application `name`, numbered
    /// `number`, exists, and applies the migrations of `list` it has not
    /// had, all or none, as sent by the Contributor `sender`.
    ///
    /// A first Version without the key is [`Problem::NoSecretKey`] and is
    /// not kept. A Version sent to an own database that is not served, with
    /// or without migrations, is [`Problem::NotServed`] and is not recorded;
    /// with `does-not-open`, the Version is a use that replaces the
    /// passwords first.
    pub async fn prepare(
        &self,
        number: i64,
        name: &ApplicationName,
        sender: &crate::user::UserId,
        list: &[Migration],
    ) -> Result<(), Problem> {
        // A deleted Application can still have cached credentials during
        // retention. Check the original binding before repair or migration;
        // first registration checks it again under the retirement lock.
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_one(
                        "SELECT id FROM applications WHERE id = $1 AND name = $2
                           AND expires_at IS NULL AND NOT retiring",
                        &[&number, &name.as_str()],
                    )
                    .await?;
                Ok(())
            })
            .await
            .map_err(|e| Problem::unavailable(steps::SET_UP, &e))?;
        let known = match self.replace_at_use(name, Some(number)).await? {
            Some(own) => own.known,
            None => self.provision(number, name).await?,
        };
        if known.number != number {
            return Err(Problem::NotServed);
        }
        self.migrate(&known, name, sender, list).await
    }

    /// The local run's only (blackbox/CONTRACT.md, "Test rows": the own
    /// database made anew before its test rows are loaded again; never
    /// called by `vibe serve`): forgets the own database of `application`,
    /// whose database the caller has dropped (the local run's superuser
    /// may; the platform's role may not). Its pool and what this program
    /// knows of it are let go, and its rows of `own_databases` and
    /// `own_database_states` are deleted, so that the next
    /// [`OwnDatabases::prepare`] makes it again from nothing: its roles
    /// (which stay, by their names, and get new passwords), its database,
    /// the platform's schema and keys. Answers its number when it had one.
    pub async fn forget(&self, application: &ApplicationName) -> Result<Option<i64>, DbError> {
        let Some(number) = self.let_go(application) else {
            return Ok(None);
        };
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                for statement in [
                    "DELETE FROM own_database_states WHERE application_id = $1",
                    "DELETE FROM own_databases WHERE application_id = $1",
                ] {
                    transaction.execute(statement, &[&number]).await?;
                }
                transaction.commit().await.map_err(DbError::from)
            })
            .await?;
        // Once more, now that the rows are gone: a provisioning that began
        // between the first letting go and the deletion read the rows that
        // were still there, and what it put back is not stored any more.
        self.let_go(application);
        Ok(Some(number))
    }

    /// Lets go of what this program holds of `application`'s own database
    /// (what it knows, what it holds as not served, its pool) and answers
    /// its number when it held one. Under the known map's lock, in the
    /// order every writer takes them (`known`, `unusable`, `forgotten`),
    /// and raising the Application's forgetting before either map changes:
    /// a provisioning or a replacement under way either put the own
    /// database back before this (and it is removed here) or sees the new
    /// number and does not.
    fn let_go(&self, application: &ApplicationName) -> Option<i64> {
        let number = {
            let mut all = self.known.write();
            let held = self.unusable.write().remove(application);
            let mut forgotten = self.forgotten.lock();
            let generation = forgotten.entry(Arc::new(application.clone())).or_insert(0);
            *generation = generation.saturating_add(1);
            all.remove(application)
                .map(|known| known.number)
                .or_else(|| held.map(|held| held.number))
        };
        self.pools.lock().held.remove(application);
        number
    }

    /// The name of the own database of the Application numbered `number`.
    pub fn database_name(&self, number: i64) -> String {
        format!("{}_app_{number}", self.prefix)
    }

    /// Asks for a shipment of `application`'s outbox ([`relay`]) and does
    /// not wait for it: after a write, a committed transaction or a Version
    /// was answered (blackbox/CONTRACT.md, "Shipping: When"). Nothing for an
    /// Application without an own database.
    pub fn ship(&self, application: &ApplicationName) {
        self.ask_shipment(application, None, Asked::Unawaited);
    }

    /// The Version can finish migrating after the name has been reused.
    pub(crate) fn ship_version(&self, application: &ApplicationName, number: i64) {
        self.ask_shipment(application, Some(number), Asked::Unawaited);
    }

    /// Whether `application` has a ready own database this program knows:
    /// one whose outbox [`OwnDatabases::ship_and_wait`] can ship, or one it
    /// holds as not served (no key, a password that does not open).
    pub fn has_own_database(&self, application: &ApplicationName) -> bool {
        self.known(application).is_some() || self.unusable(application).is_some()
    }

    /// Asks for a shipment of `application`'s outbox and waits for it:
    /// `true` once everything committed before this call is in
    /// `change_history`, `false` if the shipment failed or there is no own
    /// database. Before a read of the history; the caller bounds the wait
    /// (the shipment goes on by itself if it stops waiting).
    pub async fn ship_and_wait(&self, application: &ApplicationName) -> bool {
        match self.ask_shipment(application, None, Asked::Waited) {
            Some((known, Some(ticket))) => known.shipping.wait(ticket).await,
            _ => false,
        }
    }

    /// At start, after [`OwnDatabases::bring_to_form`]: a shipment of every
    /// own database's outbox, asked for and not waited for, so that serving
    /// is not delayed. Each own database has at most one task; they take
    /// turns of one batch ([`relay::AT_ONCE`] at once).
    pub fn ship_all(&self) {
        let names: Vec<Arc<ApplicationName>> = self.known.read().keys().map(Arc::clone).collect();
        for name in &names {
            self.ask_shipment(name, None, Asked::Unawaited);
        }
    }

    /// A request for a shipment, its task started unless one runs; the own
    /// database's state and, when [`Asked::Waited`] (a read's), the request's number
    /// to wait for it.
    fn ask_shipment(
        &self,
        application: &ApplicationName,
        expected: Option<i64>,
        asked: Asked,
    ) -> Option<(Arc<Known>, Option<u64>)> {
        let KnownOwn { name, known } = self.known(application)?;
        if expected.is_some_and(|id| id != known.number) {
            return None;
        }
        let relay::Asking { ticket, task } = known.shipping.ask(asked);
        if task == relay::TaskState::Running {
            return Some((known, ticket));
        }
        let Ok(names) = self.names(known.number) else {
            known.shipping.give_up();
            return Some((known, ticket));
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            known.shipping.give_up();
            return Some((known, ticket));
        };
        let route = relay::Route {
            application: name,
            database: names.database,
            role: names.platform,
            known: Arc::clone(&known),
        };
        let mut shipments = self.shipments.lock();
        while shipments.try_join_next().is_some() {}
        shipments.spawn_on(relay::run(Arc::clone(&self.courier), route), &runtime);
        Some((known, ticket))
    }

    /// The pool of the runtime role's connections to `application`'s own
    /// database, if it has one in form; `level` is the transaction it is for
    /// (a [`Level::Write`] one is a read-write transaction). Before it: the own database brought to form
    /// and its migration role closed if this program has not yet (or could
    /// not after a Version); its keys read if they are not known yet (the
    /// first operation after the program starts); and its structure and
    /// capture compared with what is kept (blackbox/CONTRACT.md, "What
    /// something else changed") at its first use in this run, and then
    /// with a write whenever the last comparison is [`COMPARE_EVERY`] old.
    pub async fn pool(
        &self,
        application: &ApplicationName,
        level: Level,
    ) -> Option<Arc<executor::Pool>> {
        match self.pool_for(application, level).await {
            Ok(pool) => pool,
            Err(problem) => {
                log::report(&crate::executor::OwnDatabaseUnavailable {
                    application,
                    problem: problem.step(),
                });
                None
            }
        }
    }

    /// [`OwnDatabases::pool`], saying why it could not be had: `Ok(None)`
    /// when the Application has no own database.
    pub async fn pool_for(
        &self,
        application: &ApplicationName,
        level: Level,
    ) -> Result<Option<Arc<executor::Pool>>, Problem> {
        let KnownOwn { name: key, known } = match self.known(application) {
            Some(found) => found,
            None => match self.replace_at_use(application, None).await? {
                Some(found) => found,
                None => return Ok(None),
            },
        };
        self.ensure_form(application, &known).await?;
        self.ensure_identity_keys(application, &known).await?;
        self.compare_at_use(application, &known, level).await;
        if let Some(pool) = self.held(application) {
            return Ok(Some(pool));
        }
        let names = self.names(known.number)?;
        let mut pools = self.pools.lock();
        pools.clock = pools.clock.saturating_add(1);
        let now = pools.clock;
        if let Some(held) = pools.held.get_mut(application) {
            held.used = now;
            return Ok(Some(Arc::clone(&held.pool)));
        }
        let role = Ident::quote(&names.runtime);
        // Copied: the pool owns its login, made once per pool, not per
        // operation.
        let target = Target::new(
            self.host.clone(),
            self.port,
            names.database,
            names.runtime,
            Password::new(known.runtime_password.expose().to_owned()),
        );
        let keys = Arc::clone(&known.keys);
        let pool = Arc::new(
            executor::Pool::new(
                Source::OwnDatabase(ApplicationName::clone(&key)),
                Levels::Both,
                target,
                self.limits.clone(),
                Arc::clone(&self.current),
            )
            .with_identity_keys(keys)
            .with_runtime_login(provision::RestoreLogin {
                platform: Arc::clone(&self.platform),
                deriving: Arc::clone(&self.deriving),
                known,
                role,
            }),
        );
        if pools.held.len() >= OWN_POOLS_HELD {
            let oldest = pools
                .held
                .iter()
                .min_by_key(|(_, held)| held.used)
                .map(|(name, _)| Arc::clone(name));
            if let Some(oldest) = oldest {
                pools.held.remove(&oldest);
            }
        }
        pools.held.insert(
            key,
            Held {
                pool: Arc::clone(&pool),
                used: now,
            },
        );
        Ok(Some(pool))
    }

    /// The pool held for `application`, marked as just used.
    fn held(&self, application: &ApplicationName) -> Option<Arc<executor::Pool>> {
        let mut pools = self.pools.lock();
        pools.clock = pools.clock.saturating_add(1);
        let now = pools.clock;
        let held = pools.held.get_mut(application)?;
        held.used = now;
        Some(Arc::clone(&held.pool))
    }

    /// Reads the own database's current keys and generation, pruning safely
    /// and draining one bounded turn of pending rotation audit, if this
    /// program has not yet or its state is stale or audit remains; later
    /// uses or starts continue any remaining audit turns.
    async fn ensure_identity_keys(
        &self,
        application: &ApplicationName,
        known: &Known,
    ) -> Result<(), Problem> {
        if known.keys.has_fresh_keys() && !known.keys.has_pending_audit() {
            return Ok(());
        }
        self.reconcile_keys(application, known).await
    }

    /// A read admission on the own database's keys for a migration, after
    /// reconciling stale keys if needed; the lease stays held through the
    /// transaction.
    async fn keys_for_use(
        &self,
        application: &ApplicationName,
        known: &Known,
        deadline: tokio::time::Instant,
    ) -> Result<IdentityKeyLease, Problem> {
        for attempt in 0..2 {
            self.ensure_identity_keys(application, known).await?;
            match known.keys.read_lease(deadline).await {
                Ok(lease) => return Ok(lease),
                Err(LeaseError::Stale | LeaseError::Unavailable) if attempt == 0 => {}
                Err(_) => return Err(Problem::internal(steps::KEYS)),
            }
        }
        Err(Problem::internal(steps::KEYS))
    }

    /// Rotates `application`'s own database keys online and answers the new
    /// generation; `Ok(None)` when it has no own database known to this
    /// program (blackbox/CONTRACT.md, "Rotating the Change history identity
    /// keys"; ADR 0053). Takes the exclusive admission, marks the keys stale
    /// before any database work, and publishes the new pair and generation
    /// only after the commit and audit drain succeed.
    pub async fn rotate_keys(
        &self,
        application: &ApplicationName,
        by: &str,
    ) -> Result<Option<u64>, Problem> {
        let Some(KnownOwn { known, .. }) = self.known(application) else {
            return if self.unusable(application).is_some() {
                Err(Problem::NotServed)
            } else {
                Ok(None)
            };
        };
        if !known.in_form.load(Ordering::Acquire) {
            return Err(Problem::NotServed);
        }
        let names = self.names(known.number)?;
        let deadline = tokio::time::Instant::now() + ROTATE_TIMEOUT;
        let owner = match known.keys.exclusive(deadline).await {
            Ok(owner) => owner,
            Err(LeaseError::TimedOut) => {
                return Err(Problem::timed_out(steps::ROTATE_KEYS, ROTATE_TIMEOUT));
            }
            Err(LeaseError::Busy) => return Err(Problem::internal(steps::ROTATE_KEYS)),
            Err(_) => return Err(Problem::internal(steps::ROTATE_KEYS)),
        };
        owner.mark_stale();
        let readers = known.keys.read_transactions();
        let rotated = tokio::time::timeout_at(deadline, async {
            let mut connection = self.connect_platform(&names, &known).await?;
            let state = rotate_on(connection.client_mut(), by, &readers).await?;
            let audit = drain_pending_key_rotations(application, connection.client())
                .await
                .map_err(|error| Problem::unavailable(steps::KEYS, &error))?;
            Ok::<KeysWithAudit, Problem>(KeysWithAudit { state, audit })
        })
        .await;
        match rotated {
            Ok(Ok(KeysWithAudit { state, audit })) => {
                let generation = state.generation();
                owner.publish(state, audit);
                drop(owner);
                Ok(Some(generation))
            }
            Ok(Err(problem)) => {
                drop(owner);
                let _reconciled = self.reconcile_keys(application, &known).await;
                Err(problem)
            }
            Err(_) => {
                drop(owner);
                let _reconciled = self.reconcile_keys(application, &known).await;
                Err(Problem::timed_out(steps::ROTATE_KEYS, ROTATE_TIMEOUT))
            }
        }
    }

    /// Reconciles the held keys and pending audit with `vm.keys` and
    /// `vm.key_rotations`: takes the exclusive admission, checks freshness
    /// again, marks stale before any database work, prunes safely, reads the
    /// current pair and generation, drains one bounded turn of pending audit
    /// and then publishes the pair and marks the state fresh while recording
    /// whether later audit turns remain. Leaves stale state untouched when
    /// another rotation still holds `vm.keys` or the own database cannot be
    /// reached (ADR 0053).
    async fn reconcile_keys(
        &self,
        application: &ApplicationName,
        known: &Known,
    ) -> Result<(), Problem> {
        let deadline = tokio::time::Instant::now() + RECONCILE_KEYS_TIMEOUT;
        let owner = match known.keys.exclusive(deadline).await {
            Ok(owner) => owner,
            Err(LeaseError::TimedOut) => {
                return Err(Problem::timed_out(steps::KEYS, RECONCILE_KEYS_TIMEOUT));
            }
            Err(LeaseError::Busy) => return Err(Problem::internal(steps::KEYS)),
            Err(_) => return Err(Problem::internal(steps::KEYS)),
        };
        if known.keys.has_fresh_keys() && !known.keys.has_pending_audit() {
            return Ok(());
        }
        owner.mark_stale();
        let names = self.names(known.number)?;
        let reconciled = tokio::time::timeout_at(deadline, async {
            let connection = self.connect_platform(&names, known).await?;
            if rotation_in_progress(connection.client()).await? {
                return Err(Problem::internal(steps::KEYS));
            }
            prune_keys(connection.client()).await?;
            let state = read_keys(connection.client()).await?;
            let audit = drain_pending_key_rotations(application, connection.client())
                .await
                .map_err(|error| Problem::unavailable(steps::KEYS, &error))?;
            Ok::<KeysWithAudit, Problem>(KeysWithAudit { state, audit })
        })
        .await;
        match reconciled {
            Ok(Ok(KeysWithAudit { state, audit })) => {
                owner.publish(state, audit);
                Ok(())
            }
            Ok(Err(problem)) => Err(problem),
            Err(_) => Err(Problem::timed_out(steps::KEYS, RECONCILE_KEYS_TIMEOUT)),
        }
    }

    fn known(&self, application: &ApplicationName) -> Option<KnownOwn> {
        self.known
            .read()
            .get_key_value(application)
            .map(|(name, known)| KnownOwn {
                name: Arc::clone(name),
                known: Arc::clone(known),
            })
    }

    fn unusable(
        &self,
        application: &ApplicationName,
    ) -> Option<(Arc<ApplicationName>, Arc<Unusable>)> {
        self.unusable
            .read()
            .get_key_value(application)
            .map(|(name, held)| (Arc::clone(name), Arc::clone(held)))
    }

    /// How many times `forget` has let `application` go: a provisioning or a
    /// replacement under way compares it before putting the own database
    /// back into memory.
    fn generation(&self, application: &ApplicationName) -> u64 {
        self.forgotten.lock().get(application).copied().unwrap_or(0)
    }
}

/// Why [`OwnDatabases::to_the_end`] answered nothing of the work's.
#[derive(Clone, Copy, Debug, thiserror::Error)]
pub enum NotToTheEnd {
    /// [`PREPARING`] are already being sent: nothing of it was begun.
    #[error("the most preparations are already being sent")]
    Busy,
    /// Begun, but no answer came: a fixed description.
    #[error("{0}")]
    Failed(&'static str),
}

log::record_type! {
    /// The own databases could not be listed to be checked.
    OwnDatabasesNotChecked = "own-databases-not-checked", Warn { error: String }
}

log::record_type! {
    /// An own database could not be brought to form.
    OwnDatabaseNotInForm<'a> = "own-database-not-in-form", Warn {
        application: &'a str,
        problem: &'a str,
    }
}

log::record_type! {
    /// A Platform administrator rotated an Application's Change history
    /// identity keys.
    HistoryKeysRotated<'a> = "history-keys-rotated", Info {
        application: &'a str,
        by: &'a str,
        generation: u64,
    }
}

#[cfg(test)]
mod tests {
    use super::migrate::changed;
    use super::*;

    /// The functions `own_db_schema.sql` creates in `vm`, by name.
    fn schema_functions() -> Vec<&'static str> {
        PLATFORM_SCHEMA
            .lines()
            .filter_map(|line| {
                let line = line.trim_start();
                let rest = line
                    .strip_prefix("CREATE OR REPLACE FUNCTION vm.")
                    .or_else(|| line.strip_prefix("CREATE FUNCTION vm."))?;
                rest.split('(').next()
            })
            .collect()
    }

    #[test]
    fn form_is_raised_when_the_schema_or_the_grants_change() {
        let text = format!(
            "{PLATFORM_SCHEMA}{}",
            vm_grants(&Ident::quote("owner"), &Ident::quote("runtime")).sql()
        );
        let now = crate::hex::encode(&crate::credentials::secret::digest(&text));
        assert_eq!(
            now, FORM_FINGERPRINT,
            "own_db_schema.sql or the grants changed: raise FORM, then set FORM_FINGERPRINT to the new hash {now}"
        );
    }

    #[test]
    fn every_function_of_vm_is_granted_or_not_granted_on_purpose() {
        /// Functions of `vm` that no role is granted: the capture's own
        /// (reached through its triggers, which Postgres runs as their
        /// owner), and what only another function of `vm` calls.
        const NOT_GRANTED_ON_PURPOSE: [&str; 15] = [
            "attached",
            "capture",
            "capture_pair",
            "json_nulls",
            "capture_truncate",
            "install_capture",
            "capture_stamp",
            "capture_whole",
            "restore_capture",
            "partition_history",
            "prune_key_history",
            "record_attachment",
            "rotate_keys",
            "rewrite_who",
            "rewrite_inherits",
        ];
        let grants = vm_grants(&Ident::quote("owner"), &Ident::quote("runtime"));
        let grants = grants.sql();
        let functions = schema_functions();
        assert!(functions.len() > 20, "the schema's functions were not read");
        for name in &functions {
            let granted = grants.contains(&format!("vm.{name}("));
            let left = NOT_GRANTED_ON_PURPOSE.contains(name);
            assert!(
                granted != left,
                "vm.{name} is {}: grant it in vm_grants, or list it as not granted on purpose",
                if granted {
                    "granted and also listed as not granted on purpose"
                } else {
                    "neither granted nor listed as not granted on purpose"
                }
            );
        }
        for name in NOT_GRANTED_ON_PURPOSE {
            assert!(functions.contains(&name), "{name} is not in the schema");
        }
    }

    #[test]
    fn a_secret_never_prints_and_is_sent_as_a_verifier() {
        let secret = Secret::generate().unwrap();
        assert_eq!(secret.expose().len(), 64);
        assert_eq!(format!("{secret:?}"), "Secret(<hidden>)");
        let verifier = secret.verifier();
        assert!(verifier.starts_with("SCRAM-SHA-256$"), "{verifier}");
        assert!(!verifier.contains(secret.expose()));
        assert_ne!(Secret::generate().unwrap().expose(), secret.expose());
    }

    #[test]
    fn a_list_continues_one_it_begins_with_exactly() {
        let list = |items: &[(&str, &str)]| -> Vec<Migration> {
            items
                .iter()
                .map(|(n, s)| Migration::new((*n).into(), (*s).into()))
                .collect()
        };
        let recorded = |migrations: &[Migration]| -> Vec<Recorded> {
            migrations
                .iter()
                .map(|m| Recorded {
                    name: m.name.clone(),
                    sha256: m.sha256.clone(),
                })
                .collect()
        };
        let earlier = recorded(&list(&[("a", "1"), ("b", "2")]));
        assert!(continues(&earlier, &list(&[("a", "1"), ("b", "2")])));
        assert!(continues(
            &earlier,
            &list(&[("a", "1"), ("b", "2"), ("c", "3")])
        ));
        assert!(continues(&[], &list(&[])));
        for other in [
            list(&[("a", "1")]),
            list(&[("a", "1"), ("b", "2 ")]),
            list(&[("a", "1"), ("c", "2")]),
            list(&[("b", "2"), ("a", "1")]),
            list(&[]),
        ] {
            assert!(!continues(&earlier, &other), "{other:?}");
        }
    }

    #[test]
    fn a_capture_trigger_changed_is_found_on_a_table_that_is_still_there() {
        let state = |rows: &[(u32, &str, &str)]| -> CaptureState {
            rows.iter()
                .map(|(o, t, g)| CaptureRow {
                    table_oid: *o,
                    table_name: (*t).to_owned(),
                    triggers: (*g).to_owned(),
                })
                .collect()
        };
        let before = state(&[
            (1, "public.a", "x"),
            (2, "public.b", "y"),
            (3, "public.c", "z"),
        ]);
        assert_eq!(changed(&before, &before), None);
        // b dropped, d new: neither is a change of capture.
        let after = state(&[
            (1, "public.a", "x"),
            (3, "public.c", "z"),
            (4, "public.d", ""),
        ]);
        assert_eq!(changed(&before, &after), None);
        let after = state(&[
            (1, "public.a", "x"),
            (2, "public.b", "y2"),
            (3, "public.c", ""),
        ]);
        assert_eq!(changed(&before, &after), Some("public.b"));
    }
}
