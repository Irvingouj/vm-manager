//! What one request may use (blackbox/CONTRACT.md, "Limits per request";
//! ADR 0042): the one table of the eight limits (name, unit, default, least,
//! most), a value in its range, the installation's set held in memory in
//! step with the platform database, and what a request and a statement take
//! of it.
//!
//! Interface:
//!
//! - [`LimitName`] and [`LimitName::range`]: the table. The API's answer, the
//!   tool's check of a name, the Dashboard, the local file's reader and the
//!   refusal's message all read it here.
//! - [`LimitValue::new`]: the one constructor of a value in range; nothing
//!   else compares a number with a least or a most.
//! - [`LimitSet`]: the eight values, `Copy`, with what each means as the
//!   engine and the executor take it (a `Duration`, bytes).
//! - [`Current`]: the set a request and a statement read, once, from memory
//!   (a read lock taken for the copy of 64 bytes, never across an await, no
//!   database).
//! - [`Installation`]: the set as the program holds it: read at start, changed
//!   by each `PUT` and `DELETE` of the API that succeeded, its rows in
//!   `limits`; a write whose answer is lost leaves memory what it was and
//!   has the table read back (crate::read_back, as the outbound list does).

use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::calendar::Timestamp;
use crate::platform_db::{Client, DbError, FromRow, PlatformDatabase, Statement, all, column, sql};
use crate::read_back::{Read, ReadBack, ReadsBack};
use crate::user::UserId;

words! {
    /// The limits, in the table's order (blackbox/CONTRACT.md, "Limits per
    /// request: The limits").
    LimitName {
        RequestTime => "request-time",
        RequestCpu => "request-cpu",
        RequestMemory => "request-memory",
        RequestOperations => "request-operations",
        ResponseSize => "response-size",
        StatementTime => "statement-time",
        StatementRows => "statement-rows",
        StatementSize => "statement-size",
    }
}

words! {
    /// The unit a limit's whole number is in.
    LimitUnit {
        Seconds => "seconds",
        Milliseconds => "milliseconds",
        Mebibytes => "mebibytes",
        Calls => "calls",
        Rows => "rows",
    }
}

/// A limit's row of the table: its unit, its default, and the least and the
/// most it may be set to (chosen by the agent: the least is what a request
/// that does nothing still needs, the most what one engine process of 2 GiB
/// and one program can carry).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub unit: LimitUnit,
    pub default: u64,
    pub least: u64,
    pub most: u64,
}

const MIB: u64 = 1024 * 1024;

impl LimitName {
    /// The limit's row of the table: the one place its numbers are written.
    #[must_use]
    pub const fn range(self) -> Range {
        let (unit, default, least, most) = match self {
            Self::RequestTime => (LimitUnit::Seconds, 30, 1, 300),
            Self::RequestCpu => (LimitUnit::Milliseconds, 2_000, 50, 60_000),
            Self::RequestMemory => (LimitUnit::Mebibytes, 64, 16, 512),
            Self::RequestOperations => (LimitUnit::Calls, 10_000, 1, 1_000_000),
            Self::ResponseSize => (LimitUnit::Mebibytes, 8, 1, 64),
            Self::StatementTime => (LimitUnit::Seconds, 10, 1, 300),
            Self::StatementRows => (LimitUnit::Rows, 10_000, 1, 1_000_000),
            Self::StatementSize => (LimitUnit::Mebibytes, 8, 1, 64),
        };
        Range {
            unit,
            default,
            least,
            most,
        }
    }

    /// Every name, as a person reads the list: `request-time, request-cpu,
    /// ...` (the tool's message for a name that is none).
    #[must_use]
    pub fn listed() -> String {
        let names: Vec<&str> = Self::ALL.iter().map(|name| name.word()).collect();
        names.join(", ")
    }
}

/// A whole number of a limit's unit, in its range: made only by
/// [`LimitValue::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitValue {
    name: LimitName,
    value: u64,
}

/// A number outside a limit's range.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("{} is not in the range of {}", .value, .name.word())]
pub struct OutOfRange {
    pub name: LimitName,
    pub value: u64,
}

impl OutOfRange {
    /// What a person is told: the limit's range and unit (the API's `400`,
    /// the tool's and the local file's message).
    #[must_use]
    pub fn words(&self) -> String {
        range_words(self.name)
    }
}

/// `request-time is a whole number of seconds from 1 to 300`.
#[must_use]
pub fn range_words(name: LimitName) -> String {
    let range = name.range();
    format!(
        "{} is a whole number of {} from {} to {}",
        name.word(),
        range.unit.word(),
        range.least,
        range.most
    )
}

impl LimitValue {
    /// `value` of `name`, when it is in the limit's range.
    pub fn new(name: LimitName, value: u64) -> Result<Self, OutOfRange> {
        let range = name.range();
        if value < range.least || value > range.most {
            return Err(OutOfRange { name, value });
        }
        Ok(Self { name, value })
    }

    /// The limit's default.
    #[must_use]
    pub const fn default_of(name: LimitName) -> Self {
        Self {
            name,
            value: name.range().default,
        }
    }

    #[must_use]
    pub const fn name(self) -> LimitName {
        self.name
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.value
    }
}

/// The eight values, one of each limit: what a request takes when its code
/// is given it, and a statement when it begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitSet {
    /// Whole seconds (rule 31: a length of time is a `Duration`).
    request_time: Duration,
    request_cpu: u64,
    request_memory: u64,
    request_operations: u64,
    response_size: u64,
    /// Whole seconds.
    statement_time: Duration,
    statement_rows: u64,
    statement_size: u64,
}

impl Default for LimitSet {
    fn default() -> Self {
        Self::DEFAULTS
    }
}

impl LimitSet {
    /// Every limit at its default.
    pub const DEFAULTS: Self = Self {
        request_time: Duration::from_secs(LimitName::RequestTime.range().default),
        request_cpu: LimitName::RequestCpu.range().default,
        request_memory: LimitName::RequestMemory.range().default,
        request_operations: LimitName::RequestOperations.range().default,
        response_size: LimitName::ResponseSize.range().default,
        statement_time: Duration::from_secs(LimitName::StatementTime.range().default),
        statement_rows: LimitName::StatementRows.range().default,
        statement_size: LimitName::StatementSize.range().default,
    };

    /// The value of `name`.
    #[must_use]
    pub const fn of(self, name: LimitName) -> LimitValue {
        let value = match name {
            LimitName::RequestTime => self.request_time.as_secs(),
            LimitName::RequestCpu => self.request_cpu,
            LimitName::RequestMemory => self.request_memory,
            LimitName::RequestOperations => self.request_operations,
            LimitName::ResponseSize => self.response_size,
            LimitName::StatementTime => self.statement_time.as_secs(),
            LimitName::StatementRows => self.statement_rows,
            LimitName::StatementSize => self.statement_size,
        };
        LimitValue { name, value }
    }

    /// The same set with `value` for its limit.
    #[must_use]
    pub const fn with(mut self, value: LimitValue) -> Self {
        let slot = match value.name {
            LimitName::RequestTime => {
                self.request_time = Duration::from_secs(value.value);
                return self;
            }
            LimitName::StatementTime => {
                self.statement_time = Duration::from_secs(value.value);
                return self;
            }
            LimitName::RequestCpu => &mut self.request_cpu,
            LimitName::RequestMemory => &mut self.request_memory,
            LimitName::RequestOperations => &mut self.request_operations,
            LimitName::ResponseSize => &mut self.response_size,
            LimitName::StatementRows => &mut self.statement_rows,
            LimitName::StatementSize => &mut self.statement_size,
        };
        *slot = value.value;
        self
    }

    /// `request-time`: the longest a request may take, `waitUntil` work
    /// included.
    #[must_use]
    pub const fn request_time(self) -> Duration {
        self.request_time
    }

    /// `request-cpu`: the CPU time a request's code may use.
    #[must_use]
    pub const fn request_cpu(self) -> Duration {
        Duration::from_millis(self.request_cpu)
    }

    /// `request-memory`, in mebibytes: the heap, and apart from it the
    /// buffers, of a request's code may each hold this much.
    #[must_use]
    pub fn request_memory_mib(self) -> usize {
        usize::try_from(self.request_memory).unwrap_or(usize::MAX)
    }

    /// `request-operations`: the calls a request may make to the host.
    #[must_use]
    pub const fn request_operations(self) -> u64 {
        self.request_operations
    }

    /// `response-size`, in bytes.
    #[must_use]
    pub fn response_size_bytes(self) -> usize {
        bytes(self.response_size)
    }

    /// `statement-time`: the longest one statement may run.
    #[must_use]
    pub const fn statement_time(self) -> Duration {
        self.statement_time
    }

    /// `statement-rows`: the rows one statement may answer.
    #[must_use]
    pub fn statement_rows(self) -> usize {
        usize::try_from(self.statement_rows).unwrap_or(usize::MAX)
    }

    /// `statement-size`, in bytes: what one statement's result may take as
    /// it arrives.
    #[must_use]
    pub fn statement_bytes(self) -> usize {
        bytes(self.statement_size)
    }
}

/// Mebibytes as bytes.
fn bytes(mebibytes: u64) -> usize {
    usize::try_from(mebibytes.saturating_mul(MIB)).unwrap_or(usize::MAX)
}

/// The set a request and a statement read: one for the program, shared by the
/// runner, the pools and [`Installation`] (which alone changes it).
#[derive(Debug)]
pub struct Current(RwLock<LimitSet>);

impl Current {
    /// A set nobody changes while the program runs: the local run's (its
    /// file's), a test's, `vibe check`'s load (the defaults).
    #[must_use]
    pub fn fixed(set: LimitSet) -> Arc<Self> {
        Arc::new(Self(RwLock::new(set)))
    }

    /// The set as it is now: a read lock held for a copy of 64 bytes, never
    /// across an await, and no database.
    #[must_use]
    pub fn now(&self) -> LimitSet {
        *self.0.read()
    }

    fn put(&self, set: LimitSet) {
        *self.0.write() = set;
    }
}

/// The longest an answer of the API to a write of a limit may take: the
/// administrators' requests' bound (blackbox/CONTRACT.md, "Reading and setting
/// them").
pub const WRITE_TIME: Duration = Duration::from_secs(10);

/// The longest one read of the table may take.
pub const RELOAD_TIME: Duration = Duration::from_secs(5);

/// The pause between two read-backs while the platform database cannot be
/// read: well inside the 5 seconds after it answers again.
pub const RELOAD_PAUSE: Duration = Duration::from_millis(200);

/// Who set a limit and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetBy {
    pub by: UserId,
    pub at: Timestamp,
}

/// One limit as the program holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub value: LimitValue,
    /// `None` for a limit nobody set (its value is its default).
    pub set_by: Option<SetBy>,
}

/// A limit as the API, the tool and the Dashboard show it (the one shape,
/// written by the API and read by the tool). No `deny_unknown_fields`: it is
/// flattened into [`ChangedView`], whose `changed` it would refuse.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LimitView {
    pub name: LimitName,
    pub value: u64,
    pub default: u64,
    pub unit: LimitUnit,
    pub least: u64,
    pub most: u64,
    /// Null for a limit nobody set (or that was put back).
    pub set_by: Option<UserId>,
    pub set_at: Option<Timestamp>,
}

impl LimitView {
    #[must_use]
    pub fn of(held: &Held) -> Self {
        let name = held.value.name();
        let range = name.range();
        Self {
            name,
            value: held.value.get(),
            default: range.default,
            unit: range.unit,
            least: range.least,
            most: range.most,
            set_by: held.set_by.as_ref().map(|set| set.by.clone()),
            set_at: held.set_by.as_ref().map(|set| set.at),
        }
    }
}

/// The answer of `GET /v1/limits`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsView {
    pub limits: Vec<LimitView>,
}

/// The answer of `PUT` and `DELETE /v1/limits/<name>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangedView {
    #[serde(flatten)]
    pub limit: LimitView,
    pub changed: bool,
}

/// What a write came to.
#[derive(Clone, Debug)]
pub struct Written {
    pub held: Held,
    /// Whether the table changed.
    pub changed: Changed,
}

/// Whether a write changed the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    Yes,
    /// It already was so.
    No,
}

impl Changed {
    #[must_use]
    pub const fn is_yes(self) -> bool {
        matches!(self, Self::Yes)
    }
}

/// The installation's limits as the program holds them.
pub struct Installation {
    /// The one read-back of the table, started by the first write; owned here
    /// and ended when this is dropped, before the fields below.
    read_back: ReadBack,
    database: Arc<PlatformDatabase>,
    /// One writer at a time, the read-back included: memory changes in the
    /// order the writes are answered. Held at most [`WRITE_TIME`].
    turn: tokio::sync::Mutex<()>,
    /// What requests and statements read.
    current: Arc<Current>,
    /// Who set each limit that is set. Held only for a lookup or a change,
    /// never across an await.
    marks: RwLock<Vec<Mark>>,
}

/// A limit somebody set: by whom and when.
#[derive(Clone, Debug)]
struct Mark {
    name: LimitName,
    set_by: SetBy,
}

/// A write whose answer has not come: dropped before it did (the
/// administrator's connection closed), it has the table read back, as a write
/// whose outcome is not known does. Memory is not changed meanwhile.
struct Unsettled<'a> {
    installation: &'a Installation,
    state: Settling,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Settling {
    Open,
    Settled,
}

impl Drop for Unsettled<'_> {
    fn drop(&mut self) {
        if self.state == Settling::Open {
            self.installation.read_back.later();
        }
    }
}

impl Installation {
    /// Reads the table into memory. A row that is no limit's, or whose value
    /// is outside its range, sets nothing: the program starts all the same,
    /// and its log says `limit-unreadable` once for each such row, without
    /// the row's text. A table that cannot be read fails the start, as the
    /// outbound list's does.
    pub async fn load(database: Arc<PlatformDatabase>) -> Result<Self, DbError> {
        let rows = read_rows(&database).await?;
        let (set, marks) = held_from(rows);
        Ok(Self {
            read_back: ReadBack::default(),
            database,
            turn: tokio::sync::Mutex::new(()),
            current: Current::fixed(set),
            marks: RwLock::new(marks),
        })
    }

    /// What requests and statements read.
    #[must_use]
    pub fn current(&self) -> &Arc<Current> {
        &self.current
    }

    /// Every limit, in the table's order, from memory.
    #[must_use]
    pub fn all(&self) -> Vec<Held> {
        let set = self.current.now();
        let marks = self.marks.read();
        LimitName::ALL
            .iter()
            .map(|name| Held {
                value: set.of(*name),
                set_by: marks
                    .iter()
                    .find(|mark| mark.name == *name)
                    .map(|mark| mark.set_by.clone()),
            })
            .collect()
    }

    /// One limit, from memory.
    #[must_use]
    pub fn one(&self, name: LimitName) -> Held {
        Held {
            value: self.current.now().of(name),
            set_by: self
                .marks
                .read()
                .iter()
                .find(|mark| mark.name == name)
                .map(|mark| mark.set_by.clone()),
        }
    }

    /// The local run's set: its file's (or the defaults), held in memory
    /// only. The local platform database's table is not written: the file is
    /// the set (blackbox/CONTRACT.md, "Limits per request: The local run").
    pub(crate) fn hold_for_local_run(
        &self,
        project: &crate::platform_db::project::Project,
        set: LimitSet,
    ) -> Result<(), DbError> {
        project.check(&self.database)?;
        self.current.put(set);
        self.marks.write().clear();
        Ok(())
    }

    /// Sets `value` by `by`: in the platform database, then in memory, before
    /// this returns. The value it already had is answered with who set it and
    /// when, [`Changed::No`]. A write whose outcome is not known leaves memory
    /// what it was and has the table read back.
    pub async fn set(self: &Arc<Self>, value: LimitValue, by: &UserId) -> Result<Written, DbError> {
        self.read_back.ensure(self, RELOAD_PAUSE);
        let mut unsettled = Unsettled {
            installation: self,
            state: Settling::Open,
        };
        let written = tokio::time::timeout(WRITE_TIME, async {
            let _turn = self.turn.lock().await;
            let found = self.upsert(value, by).await?;
            let set_by = SetBy {
                by: found.set_by,
                at: found.set_at,
            };
            // Memory is what the table holds now, whether this write made
            // it so or it already was (a write sent again after one whose
            // answer was lost).
            self.current.put(self.current.now().with(value));
            self.mark(value.name(), Some(set_by.clone()));
            Ok::<_, DbError>(Written {
                held: Held {
                    value,
                    set_by: Some(set_by),
                },
                changed: found.changed,
            })
        })
        .await;
        unsettled.state = Settling::Settled;
        self.settle(written, "setting a limit")
    }

    /// Puts `name` back to its default: the row deleted, then memory, before
    /// this returns; [`Changed::No`] when nobody had set it.
    pub async fn put_back(self: &Arc<Self>, name: LimitName) -> Result<Written, DbError> {
        self.read_back.ensure(self, RELOAD_PAUSE);
        let mut unsettled = Unsettled {
            installation: self,
            state: Settling::Open,
        };
        let written = tokio::time::timeout(WRITE_TIME, async {
            let _turn = self.turn.lock().await;
            let removed = self.delete_row(name).await?;
            let value = LimitValue::default_of(name);
            self.current.put(self.current.now().with(value));
            self.mark(name, None);
            Ok::<_, DbError>(Written {
                held: Held {
                    value,
                    set_by: None,
                },
                changed: if removed > 0 {
                    Changed::Yes
                } else {
                    Changed::No
                },
            })
        })
        .await;
        unsettled.state = Settling::Settled;
        self.settle(written, "putting a limit back")
    }

    /// A write's answer: an error, or the time passing with the statement
    /// possibly sent, has the table read back; memory stays what it was.
    fn settle(
        &self,
        written: Result<Result<Written, DbError>, tokio::time::error::Elapsed>,
        what: &str,
    ) -> Result<Written, DbError> {
        match written {
            Ok(Ok(written)) => Ok(written),
            Ok(Err(error)) => {
                self.read_back.later();
                Err(error)
            }
            Err(_) => {
                self.read_back.later();
                Err(DbError::timed_out(what, WRITE_TIME))
            }
        }
    }

    /// Who set `name` (`None`: nobody). The caller holds the turn.
    fn mark(&self, name: LimitName, set_by: Option<SetBy>) {
        let mut marks = self.marks.write();
        marks.retain(|mark| mark.name != name);
        if let Some(set_by) = set_by {
            marks.push(Mark { name, set_by });
        }
    }

    /// One attempt at reading the whole table into memory, under the turn and
    /// within [`RELOAD_TIME`].
    async fn reload(&self) -> Result<(), DbError> {
        let attempt = tokio::time::timeout(RELOAD_TIME, async {
            let _turn = self.turn.lock().await;
            let rows = read_rows(&self.database).await?;
            let (set, marks) = held_from(rows);
            self.current.put(set);
            *self.marks.write() = marks;
            Ok::<(), DbError>(())
        })
        .await;
        match attempt {
            Ok(read) => read,
            Err(_) => Err(DbError::timed_out("reading the limits back", RELOAD_TIME)),
        }
    }

    /// The row of `value` written, or found already holding it, in one
    /// transaction under the table's lock.
    async fn upsert(&self, value: LimitValue, by: &UserId) -> Result<Found, DbError> {
        let by_text = by.as_str();
        let name = value.name().word();
        let number = i64::try_from(value.get()).unwrap_or(i64::MAX);
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                transaction
                    .batch_execute(table_lock(WRITE_TIME).sql())
                    .await?;
                let there = transaction
                    .query_opt(
                        "SELECT value, set_by, set_at FROM limits WHERE name = $1",
                        &[&name],
                    )
                    .await?;
                if let Some(row) = there {
                    let stored = StoredSet::from_row(&row)?;
                    // A row whose `set_by` is no User's id (another hand's)
                    // is written anew, as a row of another value is.
                    if stored.value == number
                        && let Ok(set_by) = UserId::from_owned(stored.set_by)
                    {
                        transaction.commit().await?;
                        return Ok(Found {
                            set_by,
                            set_at: stored.set_at,
                            changed: Changed::No,
                        });
                    }
                }
                let row = transaction
                    .query_one(
                        "INSERT INTO limits (name, value, set_by, set_at)
                             VALUES ($1, $2, $3, now())
                         ON CONFLICT (name) DO UPDATE
                             SET value = EXCLUDED.value, set_by = EXCLUDED.set_by,
                                 set_at = EXCLUDED.set_at
                         RETURNING value, set_by, set_at",
                        &[&name, &number, &by_text],
                    )
                    .await?;
                let stored = StoredSet::from_row(&row)?;
                transaction.commit().await?;
                Ok(Found {
                    // What was just written: `by` itself.
                    set_by: by.clone(),
                    set_at: stored.set_at,
                    changed: Changed::Yes,
                })
            })
            .await
    }

    /// The row of `name` deleted, and how many were.
    async fn delete_row(&self, name: LimitName) -> Result<u64, DbError> {
        let name = name.word();
        self.database
            .pool()
            .run(async |client: &mut Client| {
                // In a transaction that takes the table's lock first, as a
                // write of the outbound list: a delete whose bytes reach the
                // database after the table was read back cannot take effect
                // then.
                let transaction = client.transaction().await?;
                transaction
                    .batch_execute(table_lock(WRITE_TIME).sql())
                    .await?;
                let removed = transaction
                    .execute("DELETE FROM limits WHERE name = $1", &[&name])
                    .await?;
                transaction.commit().await?;
                Ok(removed)
            })
            .await
    }
}

impl ReadsBack for Installation {
    async fn read_back(&self) -> Read {
        match self.reload().await {
            Ok(()) => Read::Done,
            Err(_) => Read::Again,
        }
    }
}

/// What a write found or made.
struct Found {
    set_by: UserId,
    set_at: Timestamp,
    changed: Changed,
}

/// The columns `value`, `set_by` and `set_at` of a row (none of them null:
/// the table says so). `set_by` is the text as stored: a row another hand
/// wrote may hold one that is no User's id, and such a row is unreadable.
struct StoredSet {
    value: i64,
    set_by: String,
    set_at: Timestamp,
}

impl FromRow for StoredSet {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            value: column(row, "value")?,
            set_by: column(row, "set_by")?,
            set_at: column(row, "set_at")?,
        })
    }
}

/// A row of `limits`, read whatever its name: a name that is no limit's is
/// `None` (a row another hand, or a program with other limits, wrote).
struct StoredRow {
    limit: Option<LimitName>,
    stored: StoredSet,
}

impl FromRow for StoredRow {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        let word: &str = column(row, "name")?;
        Ok(Self {
            limit: LimitName::of(word),
            stored: StoredSet::from_row(row)?,
        })
    }
}

/// The statements that open every transaction on the table: the server's own
/// limit on the wait for the lock and on each statement, then the table's
/// lock (`EXCLUSIVE`: plain readings pass, every transaction of this module
/// waits for the one before it).
fn table_lock(limit: Duration) -> Statement {
    sql!(
        "{timeouts}; LOCK TABLE limits IN EXCLUSIVE MODE",
        timeouts = crate::platform_db::statement_timeout(limit)
    )
}

/// The most rows of names that are no limit's said `limit-unreadable` at one
/// read of the table: a table that holds more says this many, and the rest
/// are not counted.
pub const OTHER_ROWS_SAID: i64 = 100;

/// What one read of the table found: the rows of the program's own names
/// (eight at most, read by name), and how many rows of other names there are
/// (counted to [`OTHER_ROWS_SAID`], never read).
struct TableRead {
    rows: Vec<StoredRow>,
    others: i64,
}

/// The rows of the table, read under its lock: a write in flight finishes
/// before the read, so what is read is the table after it. Rows of other
/// names, however many and however they sort, cannot hide a limit's row.
async fn read_rows(database: &PlatformDatabase) -> Result<TableRead, DbError> {
    let names: Vec<&'static str> = LimitName::ALL.iter().map(|name| name.word()).collect();
    database
        .pool()
        .run(async |client: &mut Client| {
            let transaction = client.transaction().await?;
            transaction
                .batch_execute(table_lock(RELOAD_TIME).sql())
                .await?;
            let rows = transaction
                .query(
                    "SELECT name, value, set_by, set_at FROM limits WHERE name = ANY($1::text[])",
                    &[&names],
                )
                .await?;
            let counted = transaction
                .query_one(
                    "SELECT count(*) AS others FROM (
                         SELECT 1 FROM limits WHERE NOT (name = ANY($1::text[])) LIMIT $2
                     ) AS other_rows",
                    &[&names, &OTHER_ROWS_SAID],
                )
                .await?;
            transaction.commit().await?;
            Ok(TableRead {
                rows: all::<StoredRow>(&rows)?,
                others: column(&counted, "others")?,
            })
        })
        .await
}

/// The set and who set what, from the rows; a row that cannot be read as a
/// limit sets nothing and is said once in the program's log, without its
/// text.
fn held_from(read: TableRead) -> (LimitSet, Vec<Mark>) {
    for _ in 0..read.others {
        crate::log::report(&LimitUnreadable {});
    }
    let mut set = LimitSet::DEFAULTS;
    let mut marks = Vec::new();
    for row in read.rows {
        let held = row.limit.and_then(|name| {
            let value = u64::try_from(row.stored.value)
                .ok()
                .and_then(|number| LimitValue::new(name, number).ok())?;
            let by = UserId::from_owned(row.stored.set_by).ok()?;
            Some((value, by))
        });
        let Some((value, by)) = held else {
            crate::log::report(&LimitUnreadable {});
            continue;
        };
        set = set.with(value);
        marks.push(Mark {
            name: value.name(),
            set_by: SetBy {
                by,
                at: row.stored.set_at,
            },
        });
    }
    (set, marks)
}

crate::log::record_type! {
    /// A row of the limits' table could not be read as a limit: the event
    /// only, never the row's text.
    LimitUnreadable = "limit-unreadable", Warn {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_the_contract_s() {
        let rows: Vec<(&str, &str, u64, u64, u64)> = LimitName::ALL
            .iter()
            .map(|name| {
                let r = name.range();
                (name.word(), r.unit.word(), r.default, r.least, r.most)
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("request-time", "seconds", 30, 1, 300),
                ("request-cpu", "milliseconds", 2000, 50, 60_000),
                ("request-memory", "mebibytes", 64, 16, 512),
                ("request-operations", "calls", 10_000, 1, 1_000_000),
                ("response-size", "mebibytes", 8, 1, 64),
                ("statement-time", "seconds", 10, 1, 300),
                ("statement-rows", "rows", 10_000, 1, 1_000_000),
                ("statement-size", "mebibytes", 8, 1, 64),
            ]
        );
    }

    #[test]
    fn a_value_is_in_its_range_or_none() {
        for name in LimitName::ALL {
            let r = name.range();
            assert!(LimitValue::new(*name, r.least).is_ok());
            assert!(LimitValue::new(*name, r.most).is_ok());
            assert!(LimitValue::new(*name, r.least - 1).is_err());
            assert!(LimitValue::new(*name, r.most + 1).is_err());
        }
        let words = LimitValue::new(LimitName::RequestTime, 0)
            .err()
            .map(|e| e.words());
        assert_eq!(
            words.as_deref(),
            Some("request-time is a whole number of seconds from 1 to 300")
        );
    }

    #[test]
    fn a_set_holds_each_value_and_says_it_in_the_engine_s_terms() {
        let set = LimitSet::DEFAULTS;
        assert_eq!(set.request_time(), Duration::from_secs(30));
        assert_eq!(set.request_cpu(), Duration::from_millis(2000));
        assert_eq!(set.request_memory_mib(), 64);
        assert_eq!(set.response_size_bytes(), 8 * 1024 * 1024);
        assert_eq!(set.statement_rows(), 10_000);
        assert_eq!(set.statement_bytes(), 8 * 1024 * 1024);
        for name in LimitName::ALL {
            let most = LimitValue::new(*name, name.range().most).unwrap();
            let changed = set.with(most);
            assert_eq!(changed.of(*name), most);
            for other in LimitName::ALL.iter().filter(|o| *o != name) {
                assert_eq!(changed.of(*other), set.of(*other), "{other:?}");
            }
        }
    }

    #[test]
    fn a_row_that_is_no_limit_sets_nothing() {
        let row = |name: &str, value: i64| StoredRow {
            limit: LimitName::of(name),
            stored: StoredSet {
                value,
                set_by: "ada".to_owned(),
                set_at: Timestamp::from_unix_seconds(1),
            },
        };
        let mut not_a_user = row("statement-time", 20);
        not_a_user.stored.set_by = String::new();
        let (set, marks) = held_from(TableRead {
            rows: vec![
                row("no-such-limit", 5),
                row("request-cpu", 10),
                row("statement-rows", 2_000_000),
                row("request-time", -1),
                row("response-size", 2),
                not_a_user,
            ],
            others: 3,
        });
        let mut wanted = LimitSet::DEFAULTS;
        wanted = wanted.with(LimitValue::new(LimitName::ResponseSize, 2).unwrap());
        assert_eq!(set, wanted);
        assert_eq!(marks.len(), 1);
    }

    #[test]
    fn the_unreadable_record_says_no_more_than_its_name() {
        crate::log::pin(
            &LimitUnreadable {},
            crate::log::Severity::Warn,
            r#"{"event":"limit-unreadable","time_ms":0}"#,
        );
    }
}
