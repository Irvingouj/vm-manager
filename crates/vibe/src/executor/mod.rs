//! The Database executor for shared databases (ADR 0013;
//! docs/research/what-postgres-sees.md): runs one Application statement as
//! one transaction on a connection logged in directly as the Access level's
//! login, never switching role.
//!
//! Interface: a [`Pool`] per Resource and [`Level`], or one per
//! Application's own database ([`Levels::Both`]: one runtime role serves
//! both kinds of transaction), made from a [`Target`] (where the database
//! is and the login, which never prints) and [`Limits`]; [`Pool::run`] runs
//! one statement with its [`Param`]s and the identity [`Label`] in one
//! transaction, read-only at [`Level::Read`] and read-write at
//! [`Level::Write`], and answers an [`Outcome`]: the rows, or
//! a [`Failure`] (Postgres refused it, a [`Limit`] ended it, or the
//! database could not be reached), with when the statement was sent and
//! ended. A write is committed only when its statement succeeded; otherwise
//! it is rolled back.
//!
//! A connection serves one pool all its life, so it is never shared
//! between a shared database's levels or between databases, and it goes
//! back to its pool only shown
//! clean: its transaction ended and its session reset according to the
//! pool. A shared Resource pool sends `DISCARD ALL` (clearing cached plans
//! too); an own database's runtime pool sends the selective reset that
//! clears settings, search path, temp tables, prepared statements, cursors,
//! advisory locks, `LISTEN` and any role change while keeping cached
//! function plans. Both must be answered without error and leave the
//! connection idle; otherwise it is closed. The program never sends
//! `SET ROLE` or `SET SESSION AUTHORIZATION` except to reset the session to
//! its default user.
//!
//! A transaction that stays open between operations (blackbox/CONTRACT.md,
//! "Transactions") takes a connection with [`Pool::checkout`] and holds it
//! as a [`Held`] until it ends: begun once ([`Held::begin`]: its label, and
//! on an own database its signed identity, set for all of it), then one
//! statement at a time ([`Held::run`]), each under the same limits, its time
//! also cut at the transaction's cap. The same rule holds at its end: back
//! to the pool only shown clean.
//!
//! A pool opens no connection until it is used (registering a Resource
//! does not connect). The statement check (crate::check) is not here: it
//! is hygiene, decided before an operation reaches the executor, and
//! nothing here relies on it.

mod identity;
pub(crate) mod oid;
mod wire;

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::Instant;

use crate::application_name::ApplicationName;
use crate::limits::{Current, LimitSet};
use crate::log;
use crate::platform_db::{Cause, sql};
use crate::shares::Holding;
pub use identity::{
    AuditMore, ExclusiveKeys, IdentityKey, IdentityKeyLease, IdentityKeyState, IdentityKeys,
    LabelActor, LeaseError, ReadTransaction, RewriteToken, identity,
};
pub use wire::PgBool;
use wire::{Connection, Exchange, Reset, WireError};

pub use crate::platform_db::Password;

/// Where a shared database is and the login to use. Never printed: its
/// `Debug` shows nothing (where it is and as which role are not shown either,
/// least exposure), and no error made from it repeats any of it.
pub struct Target {
    host: String,
    port: u16,
    database: String,
    role: String,
    password: Password,
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Target(<hidden>)")
    }
}

impl Target {
    pub fn new(
        host: String,
        port: u16,
        database: String,
        role: String,
        password: Password,
    ) -> Self {
        Self {
            host,
            port,
            database,
            role,
            password,
        }
    }
}

/// The pool's bounds. The three limits of one statement are not here: they
/// are the installation's (crate::limits), taken by each statement when it
/// begins ([`Pool::run_limits`]).
#[derive(Clone, Debug)]
pub struct Limits {
    /// Connections open at once, idle or in use.
    pub size: usize,
    /// The longest an operation waits for a free connection.
    pub checkout: Duration,
    /// The longest opening a connection may take, login included.
    pub connect: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            size: 8,
            checkout: Duration::from_secs(5),
            connect: Duration::from_secs(5),
        }
    }
}

/// The grace: after a cancel, how long a statement has to end before its
/// connection is ended from outside (blackbox/CONTRACT.md, "Limits per
/// request: A statement that does not end when it is cancelled"; chosen by
/// the agent, not a limit of the table); also the time allowed for ending a
/// transaction. Said once, here.
pub const GRACE: Duration = Duration::from_secs(2);

/// How long ending a connection from outside may take, the connection that
/// sends `pg_terminate_backend` opened and answered: past it the database is
/// taken not to answer, and the connection is dropped from the program's
/// side (`how` `dropped`).
pub const END_FROM_OUTSIDE: Duration = Duration::from_secs(5);

/// How long a new operation or a transaction's begin waits for a rotation of
/// the own database's keys to commit. A rotation waits for operations already
/// holding the read side, so this is above the default statement limit and
/// bounded.
const KEY_WAIT: Duration = Duration::from_secs(30);

words! {
    /// Why a statement was cancelled: the `reason` of the program's
    /// `statement-terminated` record (blackbox/CONTRACT.md, "A statement
    /// that does not end when it is cancelled"). Every cancel takes the one
    /// path of [`Connection::stop`](wire::Connection) with one of these.
    Cancelled {
        Time => "time",
        Rows => "rows",
        Bytes => "bytes",
        TransactionTime => "transaction-time",
        RequestEnded => "request-ended",
        ApplicationDisabled => "application-disabled",
    }
}

impl Cancelled {
    /// The cancel of a statement that reached `limit`.
    #[must_use]
    pub fn of_limit(limit: Limit) -> Self {
        match limit {
            Limit::Rows => Self::Rows,
            Limit::Bytes => Self::Bytes,
            Limit::Time => Self::Time,
        }
    }
}

words! {
    /// How a statement past its grace was ended from outside: the database
    /// ended its connection, or did not answer within
    /// [`END_FROM_OUTSIDE`] and the connection was dropped.
    EndedHow {
        Ended => "ended",
        Dropped => "dropped",
    }
}

/// What gives up a statement before its end, and why: the one signal of a
/// request's end and of its Application's disable (crate::gateway's
/// `RequestEnd`), or none ([`Never`]). Asked anew for each wait.
pub trait GiveUp: Sync {
    /// Ends when what runs is to be given up, with the reason.
    fn given_up(&self) -> impl Future<Output = Cancelled> + Send;
}

/// Nothing gives the statement up but its own limits.
#[derive(Clone, Copy, Debug)]
pub struct Never;

impl GiveUp for Never {
    fn given_up(&self) -> impl Future<Output = Cancelled> + Send {
        std::future::pending()
    }
}

/// What one statement runs under, taken when it begins: the three limits of
/// a statement (blackbox/CONTRACT.md, "Operations on a shared database":
/// `statement-time`, `statement-rows`, `statement-size`). The grace after a
/// cancel is [`GRACE`].
#[derive(Clone, Copy, Debug)]
pub struct RunLimits {
    /// The longest a statement may run, from when it is sent.
    pub statement: Duration,
    /// The most rows a result may have.
    pub max_rows: usize,
    /// The most bytes a result's rows may take as they arrive.
    pub max_bytes: usize,
}

impl RunLimits {
    /// The statement limits of `set`.
    #[must_use]
    pub fn of(set: LimitSet) -> Self {
        Self {
            statement: set.statement_time(),
            max_rows: set.statement_rows(),
            max_bytes: set.statement_bytes(),
        }
    }
}

/// Which login a pool logs in as, and the transaction its operations run
/// in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// The read login, in a read-only transaction.
    Read,
    /// The write login, in a read-write transaction.
    Write,
}

/// The identity label (blackbox/CONTRACT.md, "The identity label"): set by
/// the host's first statement in each transaction as the transaction-local
/// settings `vm.user`, `vm.application` and `vm.request`, and on an
/// Application's own database `vm.actor` too, sent as parameters. A label
/// only: Application SQL can overwrite it in its own transaction, and
/// nothing on the platform relies on it. On an own database whose pool
/// has the keys ([`Pool::with_identity_keys`]) the same values are also
/// attached signed, as `vm.ctx`, which is what `vm.identity()` and the
/// Change history rely on.
#[derive(Clone, Copy, Debug)]
pub struct Label<'a> {
    pub user: &'a crate::user::UserId,
    pub application: &'a crate::application_name::ApplicationName,
    pub request: &'a str,
    /// `user` or `application`, on an own database; `None` on a shared one.
    pub actor: Option<LabelActor>,
}

words! {
    /// The isolation level a transaction is begun at (blackbox/CONTRACT.md,
    /// "Transactions: Through the raw interface"). Without one, the
    /// database's default. The words are the three names the contract gives.
    Isolation {
        ReadCommitted => "read committed",
        RepeatableRead => "repeatable read",
        Serializable => "serializable",
    }
}

/// Which transactions a pool's login runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Levels {
    /// Only this one: a shared database's login of that Access level.
    Only(Level),
    /// Both: an own database's runtime role, which is the boundary whatever
    /// the transaction (ADR 0013), so one pool serves both.
    Both,
}

impl Levels {
    fn permit(self, level: Level) -> bool {
        match self {
            Self::Only(only) => only == level,
            Self::Both => true,
        }
    }
}

/// What a pool connects to, for the program's log. Never a credential.
#[derive(Clone, Debug)]
pub enum Source {
    /// A Resource, by name.
    Resource(crate::resource_name::ResourceName),
    /// An Application's own database, by the Application's name.
    OwnDatabase(crate::application_name::ApplicationName),
}

/// A parameter, sent as text for the server to interpret. It holds what
/// Application code passed, so it has no `Debug`.
pub enum Param {
    Null,
    Text(String),
}

/// How the values of a result reach Application code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Values {
    /// Typed as blackbox/CONTRACT.md, "Operations on a shared database",
    /// says: booleans, some numbers and JSON as themselves, the rest as text.
    #[default]
    Typed,
    /// Every value as the text Postgres printed for it, and the type of
    /// each column, for the SDK to read as Drizzle's columns expect
    /// (blackbox/CONTRACT.md, "The SDK: Values").
    Text,
}

/// A result's columns and rows; each row is an `Open` array of cells, each
/// cell made from its column's type as it is decoded (`Open::boolean`,
/// `Open::text`, ..., `wire::decode`).
#[derive(Debug)]
pub struct Rows {
    pub columns: Vec<String>,
    /// The type (its OID) of each column, in the order of `columns`.
    pub types: Vec<u32>,
    pub rows: Vec<crate::open::Open>,
    /// The count in Postgres's command tag (`INSERT 0 3`, `UPDATE 2`,
    /// `SELECT 5`), if it gave one.
    pub affected: Option<u64>,
}

impl Rows {
    /// The text in cell `at` of the first row (the rows of a statement run
    /// with [`Values::Text`]); `None` when there is none, or it is no text.
    pub fn first_text(&self, at: usize) -> Option<String> {
        self.text_at(0, at)
    }

    /// The text in cell `cell` of row `row`; `None` when there is none, or
    /// it is no text.
    pub fn text_at(&self, row: usize, cell: usize) -> Option<String> {
        crate::open::cell_text(&self.rows, row, cell)
    }

    /// The boolean in cell `cell` of row `row`: [`Flag::Missing`] when there
    /// is none, or it is no boolean.
    pub fn flag_at(&self, row: usize, cell: usize) -> crate::open::Flag {
        crate::open::cell_flag(&self.rows, row, cell)
    }

    /// The first row's cells as text; a cell that is none is empty. Empty
    /// when there is no row.
    pub fn first_texts(&self) -> Vec<String> {
        crate::open::first_row_texts(&self.rows)
    }

    /// `{ columns, rows, row_count }`, `rows_affected` when `affected` is
    /// [`Affected::Included`], and `types` when the values are
    /// [`Values::Text`], as Application code receives it.
    pub fn into_wire(self, affected: Affected, values: Values) -> crate::open::Open {
        let rows_affected = (affected == Affected::Included).then(|| {
            self.affected
                .unwrap_or_else(|| u64::try_from(self.rows.len()).unwrap_or(u64::MAX))
        });
        let head = RowsHead {
            row_count: self.rows.len(),
            rows_affected,
            columns: &self.columns,
            types: (values == Values::Text).then_some(self.types.as_slice()),
        };
        // The names and types are written again (a few short texts); the
        // rows, up to the byte limit, are moved in, never written again (a
        // copy of every cell measured 1.6 ms and a second 8 MB at the
        // limits: structure_json.rs, `VALUE_AND_MAP`). A struct of numbers
        // and texts always writes; the default (`null`) is never reached.
        crate::open::Open::from_typed(&head)
            .unwrap_or_default()
            .with_member("rows", crate::open::Open::array(self.rows))
    }
}

/// What a query answers Application code, but its rows: `{ row_count,
/// rows_affected?, columns, types? }`, and `rows` moved in after
/// (`Rows::into_wire`).
#[derive(serde::Serialize)]
struct RowsHead<'a> {
    row_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    rows_affected: Option<u64>,
    columns: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    types: Option<&'a [u32]>,
}

/// Whether a statement's answer says how many rows it affected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Affected {
    /// `rows_affected` is written (an `execute`).
    Included,
    /// It is not (a `query`).
    Omitted,
}

words! {
    /// Which limit ended a statement.
    Limit {
        Rows => "rows",
        Bytes => "bytes",
        Time => "time",
    }
}

/// Why a statement gave no rows.
#[derive(Debug, thiserror::Error)]
pub enum Failure {
    /// Postgres refused or failed it: its SQLSTATE and primary message.
    #[error("the database refused the statement ({code})")]
    Database { code: String, message: String },
    /// A limit ended it.
    #[error("a limit ended it ({})", .0.word())]
    Limit(Limit),
    /// The database could not be reached, refused the login, or the
    /// connection failed. Nothing about the connection is said.
    #[error("the database could not be reached")]
    Unavailable,
}

/// What came of one operation.
#[derive(Debug)]
pub struct Outcome {
    pub result: Result<Rows, Failure>,
    /// From when the statement was sent until it ended; `None` if it was
    /// never sent.
    pub duration: Option<Duration>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Repair {
    Restored,
    Failed,
}

/// Capture the current repair generation before login. The pool polls
/// this future only when that login fails with an invalid password.
pub(crate) trait RuntimeLogin: Send + Sync {
    fn at_open(&self, deadline: Instant) -> Pin<Box<dyn Future<Output = Repair> + Send + '_>>;
}

/// A bounded pool of connections to one database as one login.
pub struct Pool {
    /// What it connects to, for the program's log. Not a credential.
    source: Source,
    levels: Levels,
    target: Target,
    limits: Limits,
    /// The installation's limits, of which each statement takes the three
    /// of a statement when it begins.
    current: Arc<Current>,
    /// Bound: `limits.size` permits, one per connection open or being
    /// opened. When all are taken an operation waits up to
    /// `limits.checkout`, then is answered unavailable.
    permits: Semaphore,
    /// Connections not in use: at most `limits.size`, since each stands for
    /// a permit given back.
    idle: Mutex<Vec<Connection>>,
    /// What every connection of this pool sends after a transaction before
    /// it returns: `DISCARD ALL` for a shared Resource, the selective reset
    /// that keeps cached function plans for an own database.
    reset: Reset,
    /// An own database's keys and rotation gate: with them, every operation
    /// whose label has an actor gets the signed identity attached, not only
    /// the label.
    keys: Option<Arc<IdentityKeys>>,
    runtime_login: Option<Box<dyn RuntimeLogin>>,
}

impl fmt::Debug for Pool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pool")
            .field("source", &self.source)
            .field("levels", &self.levels)
            .finish_non_exhaustive()
    }
}

impl Pool {
    /// A pool for `source`'s database, running `levels`, whose login
    /// `target` is; it connects on first use.
    pub fn new(
        source: Source,
        levels: Levels,
        target: Target,
        limits: Limits,
        current: Arc<Current>,
    ) -> Self {
        let size = limits.size.max(1);
        let reset = match &source {
            Source::OwnDatabase(_) => Reset::KeepFunctionPlans,
            Source::Resource(_) => Reset::DiscardAll,
        };
        Self {
            source,
            levels,
            target,
            limits,
            current,
            permits: Semaphore::new(size),
            idle: Mutex::new(Vec::with_capacity(size)),
            reset,
            keys: None,
            runtime_login: None,
        }
    }

    /// What a statement that begins now runs under: the installation's
    /// three limits of a statement as they are now (crate::limits), read
    /// from memory.
    #[must_use]
    pub fn run_limits(&self) -> RunLimits {
        RunLimits::of(self.current.now())
    }

    /// The same pool, attaching a signed identity with the own database's
    /// shared keys to every operation on it (blackbox/CONTRACT.md,
    /// "Identity"; ADR 0053).
    #[must_use]
    pub fn with_identity_keys(mut self, keys: Arc<IdentityKeys>) -> Self {
        self.keys = Some(keys);
        self
    }

    /// Runs `sql` in a transaction of `level`, labelled `label`, its
    /// result's values read as `values` says. A level the pool's login is
    /// not for is never run: answered unavailable.
    pub async fn run(
        &self,
        level: Level,
        sql: &str,
        params: &[Param],
        values: Values,
        label: Label<'_>,
    ) -> Outcome {
        match self
            .run_until(level, sql, params, values, label, None, &Never)
            .await
        {
            Ok(outcome) => outcome,
            Err(_) => unavailable(),
        }
    }

    /// [`Pool::run`], given up when `stop` says so first (its request
    /// ended, or its Application was disabled: blackbox/CONTRACT.md,
    /// "Limits per request: When a request ends, what it left under way is
    /// ended"): what runs is cancelled, the connection closed (ended from
    /// outside if it has not come back within [`GRACE`]), nothing
    /// committed, and the reason answered.
    #[expect(
        clippy::too_many_arguments,
        reason = "one statement: what it is, whose, what its result counts against, what gives it up"
    )]
    pub async fn run_until(
        &self,
        level: Level,
        sql: &str,
        params: &[Param],
        values: Values,
        label: Label<'_>,
        results: Option<&Holding>,
        stop: &impl GiveUp,
    ) -> Result<Outcome, Cancelled> {
        if !self.levels.permit(level) {
            self.report("an operation of a level this login is not for");
            return Ok(unavailable());
        }
        // A read admission on an own database's keys lives until the
        // statement ends: a rotation waits for it, and new work waits for a
        // rotation to commit before it uses a key.
        let key_lease = match &self.keys {
            Some(keys) => {
                let deadline = Instant::now() + KEY_WAIT;
                let leasing = keys.read_lease(deadline);
                let leased = tokio::select! {
                    biased;
                    reason = stop.given_up() => return Err(reason),
                    lease = leasing => lease,
                };
                match leased {
                    Ok(lease) => Some(lease),
                    Err(LeaseError::Stale) => {
                        self.report("the own database's keys are being reconciled");
                        return Ok(unavailable());
                    }
                    Err(LeaseError::Unavailable) => {
                        self.report("the own database's keys are not known");
                        return Ok(unavailable());
                    }
                    Err(LeaseError::TimedOut) => {
                        self.report("the own database's keys were not free in time");
                        return Ok(unavailable());
                    }
                    Err(LeaseError::Busy) => {
                        self.report("the own database's keys have too many waiting admissions");
                        return Ok(unavailable());
                    }
                }
            }
            None => None,
        };
        let checkout = self.limits.checkout;
        let acquired = tokio::select! {
            biased;
            reason = stop.given_up() => return Err(reason),
            acquired = tokio::time::timeout(checkout, self.permits.acquire()) => acquired,
        };
        let Ok(Ok(_permit)) = acquired else {
            self.report("no connection was free in time");
            return Ok(unavailable());
        };
        let (mut connection, stage) = match self.take_idle() {
            Some(connection) => (connection, Stage::Reused),
            None => match self.open_until(stop).await? {
                Ok(connection) => (connection, Stage::Opened),
                Err(_) => return Ok(unavailable()),
            },
        };
        // The own database's first exchange starts the statement clock.
        // Replacing a stale connection cannot restart it.
        let limits = self.run_limits();
        let operation = wire::Operation {
            level,
            sql,
            params,
            values,
            label,
            own: key_lease.as_ref().map(|lease| wire::Keyed {
                key: lease.key(),
                deadline: Instant::now() + limits.statement,
            }),
            results,
        };
        let whose = Some(label.application);
        let ran = tokio::select! {
            biased;
            reason = stop.given_up() => Err(reason),
            run = connection.operate(&operation, &limits) => Ok(run),
        };
        let mut run = match ran {
            Ok(run) => run,
            Err(reason) => {
                self.halt(connection, reason, whose).await;
                return Err(reason);
            }
        };
        let stale_setup = run.sent.is_none() && matches!(run.result, Err(Failure::Unavailable));
        if (run.left == wire::Left::Stale || stale_setup) && stage == Stage::Reused {
            // An idle connection the server had closed: the statement did
            // not reach it (and nothing is committed without the host's own
            // COMMIT), so it goes once more on a new one.
            drop(connection);
            let opened = match &operation.own {
                Some(own) => {
                    match tokio::time::timeout_at(own.deadline, self.open_until(stop)).await {
                        Ok(opened) => opened?,
                        Err(_) => {
                            return Ok(Outcome {
                                result: Err(Failure::Limit(Limit::Time)),
                                duration: None,
                            });
                        }
                    }
                }
                None => self.open_until(stop).await?,
            };
            connection = match opened {
                Ok(connection) => connection,
                Err(_) => return Ok(unavailable()),
            };
            let ran = tokio::select! {
                biased;
                reason = stop.given_up() => Err(reason),
                run = connection.operate(&operation, &limits) => Ok(run),
            };
            run = match ran {
                Ok(run) => run,
                Err(reason) => {
                    self.halt(connection, reason, whose).await;
                    return Err(reason);
                }
            };
        }
        if matches!(run.result, Err(Failure::Unavailable)) {
            self.report("the connection failed during the statement");
        }
        if let Some(stuck) = run.stuck {
            drop(connection);
            self.end_from_outside(stuck, whose).await;
        } else if run.left.is_reusable() {
            self.give_back(connection);
        }
        Ok(Outcome {
            duration: run
                .sent
                .map(|sent| run.ended.saturating_duration_since(sent)),
            result: run.result,
        })
    }

    /// A connection given up in the middle of an operation, for `reason`:
    /// what runs is cancelled, it is closed (which rolls back), and ended
    /// from outside if it does not come back within [`GRACE`]. It is never
    /// given back to the pool: the permit its caller holds is freed when
    /// the caller returns, and the next operation opens a new connection.
    async fn halt(
        &self,
        mut connection: Connection,
        reason: Cancelled,
        whose: Option<&ApplicationName>,
    ) {
        let stuck = connection.halt(reason).await;
        drop(connection);
        if let Some(stuck) = stuck {
            self.end_from_outside(stuck, whose).await;
        }
    }

    /// Takes a connection for a transaction that stays open until it is
    /// ended ([`Held`]), within the checkout wait, as [`Pool::run`] does. It
    /// holds one of the pool's permits until then. Nothing is sent yet.
    pub async fn checkout(&self, level: Level) -> Result<Held<'_>, Failure> {
        self.checkout_or_cause(level)
            .await
            .map_err(|_| Failure::Unavailable)
    }

    /// [`Pool::checkout`], left at once when `stop` gives the operation up
    /// while it waits for a place or for its connection to open
    /// (blackbox/CONTRACT.md, "A call that is still waiting when its request
    /// ends stops waiting at once"): the place is not taken, and a
    /// connection half made is dropped, which closes it.
    pub async fn checkout_until(
        &self,
        level: Level,
        stop: &impl GiveUp,
    ) -> Result<Result<Held<'_>, Failure>, Cancelled> {
        tokio::select! {
            biased;
            reason = stop.given_up() => Err(reason),
            held = self.checkout(level) => Ok(held),
        }
    }

    /// [`Pool::checkout`], saying why it could not (the local run says it).
    pub async fn checkout_or_cause(&self, level: Level) -> Result<Held<'_>, Cause> {
        if !self.levels.permit(level) {
            self.report("a transaction of a level this login is not for");
            return Err(Cause::Server(None));
        }
        let checkout = self.limits.checkout;
        let Ok(Ok(permit)) = tokio::time::timeout(checkout, self.permits.acquire()).await else {
            self.report("no connection was free in time");
            return Err(Cause::TimedOut(checkout));
        };
        let (connection, stage) = match self.take_idle() {
            Some(connection) => (connection, Stage::Reused),
            None => (self.open_or_cause().await?, Stage::Opened),
        };
        Ok(Held {
            pool: self,
            _permit: permit,
            level,
            connection: Some(connection),
            stage,
            whose: None,
            read_transaction: None,
        })
    }

    pub(crate) fn with_runtime_login(mut self, login: impl RuntimeLogin + 'static) -> Self {
        self.runtime_login = Some(Box::new(login));
        self
    }

    /// Both attempts and the repair belong to this open. Dropping it
    /// stops waiting at any stage, before a statement can be sent.
    async fn new_connection(&self) -> Result<Connection, WireError> {
        let (Source::OwnDatabase(_), Some(login)) = (&self.source, &self.runtime_login) else {
            return Connection::open(&self.target, self.limits.connect, self.reset).await;
        };
        let deadline = Instant::now() + self.limits.connect;
        let repair = login.at_open(deadline);
        let open = async {
            match Connection::open_now(&self.target, self.reset).await {
                Err(WireError::InvalidPassword) => match repair.await {
                    Repair::Restored => {
                        if deadline.saturating_duration_since(Instant::now()).is_zero() {
                            return Err(WireError::TimedOut);
                        }
                        Connection::open_now(&self.target, self.reset).await
                    }
                    Repair::Failed => Err(WireError::InvalidPassword),
                },
                result => result,
            }
        };
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(deadline) => Err(WireError::TimedOut),
            result = open => result,
        }
    }

    /// A new connection; [`Failure::Unavailable`] when it could not be had
    /// (the program's log has said why).
    async fn open(&self) -> Result<Connection, Failure> {
        self.new_connection().await.map_err(|error| {
            self.report(error.describe());
            Failure::Unavailable
        })
    }

    /// [`Pool::open`], left at once when `stop` gives the operation up
    /// (blackbox/CONTRACT.md, "A call that is still waiting when its request
    /// ends stops waiting at once"): the connection half made is dropped,
    /// which closes it, and nothing was sent on it.
    async fn open_until(
        &self,
        stop: &impl GiveUp,
    ) -> Result<Result<Connection, Failure>, Cancelled> {
        tokio::select! {
            biased;
            reason = stop.given_up() => Err(reason),
            opened = self.open() => Ok(opened),
        }
    }

    /// [`Pool::open`], saying why it could not.
    async fn open_or_cause(&self) -> Result<Connection, Cause> {
        self.new_connection().await.map_err(|error| {
            self.report(error.describe());
            match error {
                WireError::Io => Cause::Connection,
                WireError::TimedOut => Cause::TimedOut(self.limits.connect),
                WireError::Protocol
                | WireError::InvalidPassword
                | WireError::Refused
                | WireError::NotNow
                | WireError::NoSuchDatabase
                | WireError::Unsupported => Cause::Server(None),
            }
        })
    }

    /// Ends from outside a statement that did not come back within the
    /// grace after its cancel (blackbox/CONTRACT.md, "A statement that does
    /// not end when it is cancelled"): its backend is ended by
    /// `pg_terminate_backend` from a connection of its own, as the same
    /// login (a role may end its own backends), all within
    /// [`END_FROM_OUTSIDE`]; past that the database is taken not to answer
    /// and what is left is the connection already closed from the
    /// program's side (`dropped`). The one place a statement is ended from
    /// outside, so the one place its `statement-terminated` record is made:
    /// the Application `whose` it is, as its caller gave it, and the
    /// Resource this pool is for (none for an own database).
    ///
    /// The caller has dropped the stuck connection already and holds its
    /// permit until this returns: the connection never goes back to the
    /// pool, and the next operation opens a new one, so the pool's size is
    /// kept by its permits, not by its connections.
    async fn end_from_outside(&self, stuck: wire::Stuck, whose: Option<&ApplicationName>) {
        let process_id = stuck.process_id;
        let ended = tokio::time::timeout(END_FROM_OUTSIDE, async {
            let mut connection =
                Connection::open(&self.target, END_FROM_OUTSIDE, self.reset).await?;
            let sql = sql!(
                "SELECT pg_terminate_backend({process_id})",
                process_id = process_id
            );
            connection.simple(sql.sql()).await
        })
        .await;
        let how = if matches!(ended, Ok(Ok(true))) {
            EndedHow::Ended
        } else {
            self.report("a statement past its grace could not be ended from outside");
            EndedHow::Dropped
        };
        log::report(&StatementTerminated {
            application: whose,
            resource: match &self.source {
                Source::Resource(resource) => Some(resource),
                Source::OwnDatabase(_) => None,
            },
            reason: stuck.reason,
            how,
        });
    }

    /// A record in the program's log. Names the Resource or the
    /// Application and a fixed description, never anything of its
    /// connection.
    fn report(&self, problem: &str) {
        match &self.source {
            Source::Resource(resource) => {
                log::report(&SharedDatabaseUnavailable { resource, problem })
            }
            Source::OwnDatabase(application) => log::report(&OwnDatabaseUnavailable {
                application,
                problem,
            }),
        }
    }

    /// The permits free now: the pool's size less the connections in use
    /// (for the races below the seam, `runner::race_tests`).
    #[cfg(test)]
    pub(crate) fn free_in_tests(&self) -> usize {
        self.permits.available_permits()
    }

    /// The connections idle now, kept to serve the next operation.
    #[cfg(test)]
    pub(crate) fn idle_in_tests(&self) -> usize {
        self.idle.lock().len()
    }

    fn take_idle(&self) -> Option<Connection> {
        self.idle.lock().pop()
    }

    fn give_back(&self, connection: Connection) {
        self.idle.lock().push(connection);
    }
}

/// A connection held by one transaction, from its begin to its end
/// (blackbox/CONTRACT.md, "Transactions"), with one of its pool's permits:
/// between them it runs nothing but that transaction's statements, one at a
/// time (each takes `&mut self`). Whoever holds it ends it: [`Held::finish`]
/// (the connection goes back to its pool only shown clean, as after any
/// operation), [`Held::halt`] when it was left in the middle of a
/// statement, or [`Held::release`] before it was begun. Dropped otherwise,
/// the connection is closed, which rolls its transaction back.
pub struct Held<'p> {
    pool: &'p Pool,
    _permit: SemaphorePermit<'p>,
    level: Level,
    /// `None` once given up: the transaction is over.
    connection: Option<Connection>,
    stage: Stage,
    /// The Application whose transaction it is, from its label at
    /// [`Held::begin`], for a `statement-terminated` record; none for the
    /// Structure puller's.
    whose: Option<ApplicationName>,
    /// A read-only transaction's registration in the shared keys, from its
    /// start until it ends.
    read_transaction: Option<ReadTransaction>,
}

/// Where a held connection is in its transaction. A transaction is begun
/// once, and then a statement Postgres refused leaves it aborted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Taken from the idle ones, nothing begun: the server may have closed
    /// it meanwhile.
    Reused,
    /// A new connection, nothing begun.
    Opened,
    /// A `BEGIN` was tried, and the transaction is open (or was given up).
    Begun,
    /// Begun, and a statement Postgres refused left the transaction aborted.
    Aborted,
}

impl Stage {
    /// Whether a `BEGIN` was tried.
    fn is_begun(self) -> bool {
        matches!(self, Self::Begun | Self::Aborted)
    }
}

/// How a transaction ends: `COMMIT`, or `ROLLBACK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    Commit,
    Rollback,
}

impl fmt::Debug for Held<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Held")
            .field("pool", &self.pool)
            .field("level", &self.level)
            .field("open", &self.connection.is_some())
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

impl Held<'_> {
    /// Begins the transaction, read-only or read-write as the checkout's
    /// level says, at `isolation`, labelled `label` (and on an own database
    /// with the signed identity attached, once, for all of it). A reused
    /// connection the server had closed is replaced once by a new one.
    /// Answers how long it took; on a failure the connection is given up.
    pub async fn begin(
        &mut self,
        isolation: Option<Isolation>,
        label: Label<'_>,
    ) -> Result<Duration, Failure> {
        self.begin_or_cause(isolation, label)
            .await
            .map_err(|_| Failure::Unavailable)
    }

    /// [`Held::begin`], left at once when `stop` gives the transaction up
    /// before it has begun (blackbox/CONTRACT.md, "A call that is still
    /// waiting when its request ends stops waiting at once"). The caller
    /// then halts it ([`Held::halt`]): what the connection was sent is
    /// cancelled and the connection is never used again.
    pub async fn begin_until(
        &mut self,
        isolation: Option<Isolation>,
        label: Label<'_>,
        stop: &impl GiveUp,
    ) -> Result<Result<Duration, Failure>, Cancelled> {
        tokio::select! {
            biased;
            reason = stop.given_up() => Err(reason),
            began = self.begin(isolation, label) => Ok(began),
        }
    }

    /// [`Held::begin`], saying why it could not (the local run says it).
    pub async fn begin_or_cause(
        &mut self,
        isolation: Option<Isolation>,
        label: Label<'_>,
    ) -> Result<Duration, Cause> {
        let limit = self.pool.current.now().statement_time();
        let started = Instant::now();
        let deadline = started + limit;
        // The name is an `Arc`: shared, not copied.
        self.whose = Some(label.application.clone());
        // A transaction takes a read admission through its identity
        // attachment and registers its read-only transaction key before
        // releasing it, so a rotation that acquires the exclusive gate sees
        // every open read-only transaction (ADR 0053).
        let lease = match &self.pool.keys {
            Some(keys) => match keys.read_lease(deadline).await {
                Ok(lease) => Some(lease),
                Err(error) => {
                    self.connection = None;
                    let (message, cause) = match error {
                        LeaseError::Stale => (
                            "the own database's keys are being reconciled",
                            Cause::Server(None),
                        ),
                        LeaseError::Unavailable => {
                            ("the own database's keys are not known", Cause::Server(None))
                        }
                        LeaseError::TimedOut => (
                            "the own database's keys were not free in time",
                            Cause::TimedOut(limit),
                        ),
                        LeaseError::Busy => (
                            "the own database's keys have too many waiting admissions",
                            Cause::Server(None),
                        ),
                    };
                    self.pool.report(message);
                    return Err(cause);
                }
            },
            None => None,
        };
        let began = {
            let begin = wire::Begin {
                level: self.level,
                isolation,
                label,
                key: lease.as_ref().map(IdentityKeyLease::key),
            };
            let Some(connection) = self.connection.as_mut() else {
                return Err(Cause::Connection);
            };
            let was_reused = self.stage == Stage::Reused;
            self.stage = Stage::Begun;
            // A stale checkout gets one replacement within the original begin
            // deadline, including the time to connect and authenticate.
            let mut began = connection.begin_transaction(&begin, deadline).await;
            if matches!(began, Err(Exchange::Stale | Exchange::Shutdown)) && was_reused {
                self.connection = None;
                let mut fresh = tokio::time::timeout_at(deadline, self.pool.open_or_cause())
                    .await
                    .map_err(|_| Cause::TimedOut(limit))??;
                began = fresh.begin_transaction(&begin, deadline).await;
                self.connection = Some(fresh);
            }
            began
        };
        match began {
            Ok(transaction_key) => {
                if self.level == Level::Read
                    && let Some(keys) = &self.pool.keys
                    && let Some(transaction_key) = transaction_key
                {
                    self.read_transaction = Some(keys.register_read_transaction(transaction_key));
                }
                drop(lease);
                Ok(started.elapsed())
            }
            Err(exchange) => {
                self.connection = None;
                self.read_transaction = None;
                self.pool.report("a transaction could not be begun");
                Err(match exchange {
                    Exchange::TimedOut => Cause::TimedOut(limit),
                    Exchange::Refused => Cause::Server(None),
                    Exchange::Stale | Exchange::Shutdown | Exchange::Failed => Cause::Connection,
                })
            }
        }
    }

    /// Begins a read-only transaction at `isolation` with nothing of the
    /// host's in it: no label, no identity, only the `BEGIN` (the Structure
    /// puller's, crate::structure, which is no operation of an
    /// Application's and changes no setting but its own session's). A
    /// checkout of
    /// [`Level::Write`] is refused. A reused connection the server had
    /// closed is replaced once by a new one; on a failure the connection is
    /// given up.
    pub async fn begin_unlabelled(&mut self, isolation: Option<Isolation>) -> Result<(), Failure> {
        if self.level != Level::Read {
            return Err(Failure::Unavailable);
        }
        let limit = self.pool.current.now().statement_time();
        let Some(connection) = self.connection.as_mut() else {
            return Err(Failure::Unavailable);
        };
        let was_reused = self.stage == Stage::Reused;
        self.stage = Stage::Begun;
        let mut began = connection.begin_plain(Level::Read, isolation, limit).await;
        if matches!(began, Err(Exchange::Stale)) && was_reused {
            self.connection = None;
            let mut fresh = self.pool.open().await?;
            began = fresh.begin_plain(Level::Read, isolation, limit).await;
            self.connection = Some(fresh);
        }
        began.map_err(|_| {
            self.connection = None;
            self.pool.report("a transaction could not be begun");
            Failure::Unavailable
        })
    }

    /// As [`Held::run`], every value as text, with no bound on the rows
    /// but `max_bytes` on what the rows take as they arrive (counted as
    /// [`Held::run`] counts them): past it the statement is stopped with
    /// [`Limit::Bytes`] before more is held.
    pub async fn run_bounded(
        &mut self,
        sql: &str,
        params: &[Param],
        cap: Instant,
        max_bytes: usize,
    ) -> Outcome {
        let limits = RunLimits {
            max_rows: usize::MAX,
            max_bytes,
            ..self.pool.run_limits()
        };
        match self
            .run_within(sql, params, Values::Text, cap, &limits, None, &Never)
            .await
        {
            Ok(outcome) => outcome,
            Err(_) => unavailable(),
        }
    }

    /// Ends the transaction where it stands: its connection closed, which
    /// rolls it back, and never given back to the pool. For a transaction
    /// whose statement ran but whose answer cannot be given.
    pub fn close(&mut self) {
        self.connection = None;
        self.read_transaction = None;
    }

    /// Whether the transaction is still open on its connection.
    pub fn is_open(&self) -> bool {
        self.connection.is_some()
    }

    /// Whether Postgres has the transaction aborted: a statement failed.
    pub fn aborted(&self) -> bool {
        self.stage == Stage::Aborted
    }

    /// Runs `sql` in the transaction, under the pool's limits, its time cut
    /// at `cap` if that comes first. A statement Postgres refuses leaves the
    /// transaction open and aborted. A statement a limit ended, or a
    /// connection that failed, ends the transaction: rolled back, and the
    /// connection given up (its backend ended from another connection if
    /// it does not come back from the cancel).
    pub async fn run(
        &mut self,
        sql: &str,
        params: &[Param],
        values: Values,
        cap: Instant,
    ) -> Outcome {
        match self.run_until(sql, params, values, cap, None, &Never).await {
            Ok(outcome) => outcome,
            Err(_) => unavailable(),
        }
    }

    /// [`Held::run`], given up when `stop` says so first (as
    /// [`Pool::run_until`]): what runs is cancelled, the transaction is
    /// over (rolled back, its connection closed and ended from outside past
    /// the grace), and the reason answered.
    pub async fn run_until(
        &mut self,
        sql: &str,
        params: &[Param],
        values: Values,
        cap: Instant,
        results: Option<&Holding>,
        stop: &impl GiveUp,
    ) -> Result<Outcome, Cancelled> {
        let limits = self.pool.run_limits();
        self.run_within(sql, params, values, cap, &limits, results, stop)
            .await
    }

    /// [`Held::run_until`] under `limits`.
    #[expect(
        clippy::too_many_arguments,
        reason = "one statement in a transaction: what it is, its bounds, what its result counts against, what gives it up"
    )]
    async fn run_within(
        &mut self,
        sql: &str,
        params: &[Param],
        values: Values,
        cap: Instant,
        limits: &RunLimits,
        results: Option<&Holding>,
        stop: &impl GiveUp,
    ) -> Result<Outcome, Cancelled> {
        let Some(connection) = self.connection.as_mut() else {
            return Ok(unavailable());
        };
        let statement = wire::Statement {
            sql,
            params,
            values,
            results,
        };
        let ran = tokio::select! {
            biased;
            reason = stop.given_up() => Err(reason),
            run = connection.statement(&statement, limits, cap) => Ok(run),
        };
        let run = match ran {
            Ok(run) => run,
            Err(reason) => {
                self.read_transaction = None;
                if let Some(connection) = self.connection.take() {
                    self.pool
                        .halt(connection, reason, self.whose.as_ref())
                        .await;
                }
                return Err(reason);
            }
        };
        if matches!(run.result, Err(Failure::Unavailable)) {
            self.pool
                .report("the connection failed during a statement in a transaction");
        }
        if run.left.is_reusable() {
            self.stage = match (run.left, self.stage) {
                (wire::Left::Aborted, _) => Stage::Aborted,
                // Not aborted any more; a statement does not begin it.
                (_, Stage::Aborted) => Stage::Begun,
                (_, stage) => stage,
            };
        } else {
            self.connection = None;
            self.read_transaction = None;
            if let Some(stuck) = run.stuck {
                self.pool.end_from_outside(stuck, self.whose.as_ref()).await;
            }
        }
        Ok(Outcome {
            duration: run
                .sent
                .map(|sent| run.ended.saturating_duration_since(sent)),
            result: run.result,
        })
    }

    /// Ends the transaction: `COMMIT` for [`Finish::Commit`], else `ROLLBACK`,
    /// with the session reset, within the grace period. The connection goes
    /// back to its pool only if both were answered without error and it is
    /// idle; otherwise it is closed. A `COMMIT` Postgres refused is its
    /// failure.
    pub async fn finish(mut self, finish: Finish) -> Result<(), Failure> {
        let Some(mut connection) = self.connection.take() else {
            return Err(Failure::Unavailable);
        };
        // A read-write transaction on an own database is committed only
        // after the check (blackbox/CONTRACT.md, "What a migration leaves
        // behind").
        let checking = if self.pool.keys.is_some() && self.level == Level::Write {
            wire::Checking::Checked
        } else {
            wire::Checking::Unchecked
        };
        let ended = connection.end_transaction(finish, checking, GRACE).await;
        self.read_transaction = None;
        if ended.left == wire::Left::Reusable {
            self.pool.give_back(connection);
        }
        ended.result
    }

    /// Ends a transaction whose connection was left in an unknown state,
    /// for `reason`: cancels what runs, waits up to [`GRACE`] for it, rolls
    /// back, and closes the connection; if it did not come back, it is
    /// ended from outside.
    pub async fn halt(mut self, reason: Cancelled) {
        self.read_transaction = None;
        let Some(connection) = self.connection.take() else {
            return;
        };
        self.pool
            .halt(connection, reason, self.whose.as_ref())
            .await;
    }

    /// Lets go of a connection on which nothing was begun: back to its pool.
    pub fn release(mut self) {
        if let Some(connection) = self.connection.take()
            && !self.stage.is_begun()
        {
            self.pool.give_back(connection);
        }
    }
}

fn unavailable() -> Outcome {
    Outcome {
        result: Err(Failure::Unavailable),
        duration: None,
    }
}

log::record_type! {
    /// A statement that did not end within the grace after its cancel was
    /// ended from outside (blackbox/CONTRACT.md, "A statement that does not
    /// end when it is cancelled").
    StatementTerminated<'a> = "statement-terminated", Warn {
        application: Option<&'a ApplicationName>,
        resource: Option<&'a crate::resource_name::ResourceName>,
        reason: Cancelled,
        how: EndedHow,
    }
}

log::record_type! {
    /// A shared database could not be used.
    SharedDatabaseUnavailable<'a> = "shared-database-unavailable", Warn {
        resource: &'a crate::resource_name::ResourceName,
        problem: &'a str,
    }
}

log::record_type! {
    /// An own database could not be used.
    OwnDatabaseUnavailable<'a> = "own-database-unavailable", Warn {
        application: &'a crate::application_name::ApplicationName,
        problem: &'a str,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_of_a_target_is_printed() {
        let target = Target::new(
            "db.example".into(),
            6543,
            "secret_db".into(),
            "secret_role".into(),
            Password::new("secret-password".into()),
        );
        let printed = format!("{target:?}");
        for hidden in [
            "db.example",
            "6543",
            "secret_db",
            "secret_role",
            "secret-password",
        ] {
            assert!(!printed.contains(hidden), "{printed}");
        }
        let pool = Pool::new(
            Source::Resource("devops".into()),
            Levels::Only(Level::Write),
            target,
            Limits::default(),
            crate::limits::Current::fixed(LimitSet::DEFAULTS),
        );
        assert!(!format!("{pool:?}").contains("secret"));
    }
}

/// The catalogue path the pull's statements set: no schema of the shared
/// database's own is searched, so no operator or function of it is found.
const CATALOG_PATH: &str = "SET LOCAL search_path = pg_catalog, pg_temp";

/// Why a check of a Resource's login could not use it (blackbox/CONTRACT.md,
/// "Resources and Grants in full: Registering a database, checked").
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.why().word())]
pub enum ProbeFailure {
    /// The name does not resolve, nothing answers, the connection is refused
    /// or cut, or the server answered in another way.
    Unreachable,
    /// The server refused the role or its password, or the role may not
    /// connect.
    Refused,
    /// The server has no database of that name.
    NoSuchDatabase,
    /// No answer within the connection's time.
    TimedOut,
    /// The login connected; the probe did not finish.
    Incomplete,
}

words! {
    /// Why a login could not be used, as the check's answer and the log say
    /// it: a connection that connected and whose probe did not finish is
    /// `timed-out` too.
    ProbeWhy {
        Unreachable => "unreachable",
        Refused => "refused",
        NoSuchDatabase => "no-such-database",
        TimedOut => "timed-out",
    }
}

impl ProbeFailure {
    /// What the check's answer and log say of it.
    pub fn why(self) -> ProbeWhy {
        match self {
            Self::Unreachable => ProbeWhy::Unreachable,
            Self::Refused => ProbeWhy::Refused,
            Self::NoSuchDatabase => ProbeWhy::NoSuchDatabase,
            Self::TimedOut | Self::Incomplete => ProbeWhy::TimedOut,
        }
    }
}

fn probe_failure(error: WireError) -> ProbeFailure {
    match error {
        WireError::Io | WireError::Protocol | WireError::Unsupported | WireError::NotNow => {
            ProbeFailure::Unreachable
        }
        WireError::Refused | WireError::InvalidPassword => ProbeFailure::Refused,
        WireError::NoSuchDatabase => ProbeFailure::NoSuchDatabase,
        WireError::TimedOut => ProbeFailure::TimedOut,
    }
}

/// Connects as `target` and closes: the check of a write login, which is
/// asked nothing. The socket is read only by the wire's bounded parser.
pub async fn reach(target: &Target, limit: Duration) -> Result<(), ProbeFailure> {
    Connection::open(target, limit, Reset::DiscardAll)
        .await
        .map(|_| ())
        .map_err(probe_failure)
}

/// Connects as `target`, begins a read-only transaction with the catalogue
/// search path alone, runs one statement, and rolls back: the check's probe.
/// The socket is read only by the wire's bounded parser, which refuses a
/// message past its bound from its header; no message of the server's is
/// kept or reported.
pub async fn probe(
    target: &Target,
    sql: &str,
    params: &[Param],
    connect: Duration,
    statement: Duration,
    by: Instant,
) -> Result<Rows, ProbeFailure> {
    // The probe of a Resource's login is the platform's own statement, not
    // an Application's: its time is the caller's, its rows and bytes the
    // defaults of a statement.
    let limits = RunLimits {
        statement,
        ..RunLimits::of(LimitSet::DEFAULTS)
    };
    let mut connection = Connection::open(target, connect, Reset::DiscardAll)
        .await
        .map_err(probe_failure)?;
    // The probe's time runs from when the login connected, and is one time
    // for the transaction's start, its search path and the statement; it
    // ends at `by` at the latest, the caller's time for the whole check.
    let deadline = (Instant::now() + statement).min(by);
    let remaining = || deadline.saturating_duration_since(Instant::now());
    connection
        .begin_plain(Level::Read, None, remaining())
        .await
        .map_err(|_| ProbeFailure::Incomplete)?;
    let path = connection
        .statement(
            &wire::Statement {
                sql: CATALOG_PATH,
                params: &[],
                values: Values::Typed,
                results: None,
            },
            &limits,
            deadline,
        )
        .await;
    if path.result.is_err() {
        let _ended = tokio::time::timeout(remaining(), connection.simple("ROLLBACK")).await;
        return Err(ProbeFailure::Incomplete);
    }
    let run = connection
        .statement(
            &wire::Statement {
                sql,
                params,
                values: Values::Typed,
                results: None,
            },
            &limits,
            deadline,
        )
        .await;
    // A read-only transaction ends with ROLLBACK, and the connection is
    // dropped: nothing is kept, so no session reset is needed.
    let _ended = tokio::time::timeout(remaining(), connection.simple("ROLLBACK")).await;
    run.result.map_err(|_| ProbeFailure::Incomplete)
}
