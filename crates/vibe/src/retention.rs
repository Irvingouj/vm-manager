//! The installation's Application retention period (ADR 0049): one whole
//! number of days, default 30, from 1 to 365, kept in the platform database
//! (`retention`, step 31) and held in memory as the limits are.
//!
//! Interface:
//!
//! - [`Days`]: the one constructor of a period in its range.
//! - [`Installation`]: the period as the program holds it, loaded at start,
//!   changed by each successful `PUT` and `DELETE` of the API, and read by
//!   any deletion without a database round trip. A write whose answer is
//!   lost leaves memory what it was and has the table read back
//!   (`crate::read_back`): until the table is read again the period is what
//!   it was before that write, never a third value.
//! - [`View`] and [`ChangedView`]: the one JSON shape of `GET
//!   /v1/retention` and of its writes, shared by the API, the tool and the
//!   Dashboard.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::calendar::{Interval, Timestamp};
use crate::platform_db::{Client, DbError, FromRow, PlatformDatabase, Statement, column, sql};
use crate::read_back::{Read, ReadBack, ReadsBack};
use crate::user::UserId;

/// The period an installation without a stored row uses.
pub const DEFAULT_DAYS: u64 = 30;
/// The least period a Platform administrator can set.
pub const LEAST_DAYS: u64 = 1;
/// The most period a Platform administrator can set.
pub const MOST_DAYS: u64 = 365;

/// The longest an answer of the API to a change of the period may take:
/// the administrators' requests' bound.
pub const WRITE_TIME: Duration = Duration::from_secs(10);

/// The longest one read of the table may take.
pub const RELOAD_TIME: Duration = Duration::from_secs(5);

/// The pause between two read-backs while the platform database cannot be
/// read: well inside the 5 seconds after it answers again.
pub const RELOAD_PAUSE: Duration = Duration::from_millis(200);

/// A whole number of days in the retention period's range, made only by
/// [`Days::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Days(u64);

/// A number of days outside 1 to 365.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("days is a whole number from 1 to 365")]
pub struct OutOfRange;

impl Days {
    /// `value` days, when it is from 1 to 365.
    pub fn new(value: u64) -> Result<Self, OutOfRange> {
        if (LEAST_DAYS..=MOST_DAYS).contains(&value) {
            Ok(Self(value))
        } else {
            Err(OutOfRange)
        }
    }

    /// The default period, 30 days.
    #[must_use]
    pub const fn default_days() -> Self {
        Self(DEFAULT_DAYS)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// This period as one interval of 24-hour days.
    #[must_use]
    pub fn interval(self) -> Interval {
        Interval(Duration::from_secs(self.0 * 24 * 60 * 60))
    }
}

impl Default for Days {
    fn default() -> Self {
        Self::default_days()
    }
}

/// Who set the stored period and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetBy {
    pub by: UserId,
    pub at: Timestamp,
}

/// One period as the program holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Held {
    days: Days,
    /// `None` while the default holds or after the period is put back.
    set_by: Option<SetBy>,
}

/// The answer of `GET /v1/retention`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub days: u64,
    pub default: u64,
    pub least: u64,
    pub most: u64,
    /// Null while the default holds or after it is put back.
    pub set_by: Option<UserId>,
    pub set_at: Option<Timestamp>,
}

impl View {
    fn of(held: &Held) -> Self {
        Self {
            days: held.days.get(),
            default: DEFAULT_DAYS,
            least: LEAST_DAYS,
            most: MOST_DAYS,
            set_by: held.set_by.as_ref().map(|set| set.by.clone()),
            set_at: held.set_by.as_ref().map(|set| set.at),
        }
    }
}

/// The answer of `PUT` and `DELETE /v1/retention`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangedView {
    #[serde(flatten)]
    pub retention: View,
    pub changed: bool,
}

/// What a write came to.
#[derive(Clone, Debug)]
pub struct Written {
    pub view: View,
    pub changed: Changed,
}

/// Whether a write changed the stored period.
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

/// The installation's retention period as the program holds it.
pub struct Installation {
    /// The one read-back of the table, started by the first write; owned here
    /// and ended when this is dropped, before the fields below.
    read_back: ReadBack,
    database: Arc<PlatformDatabase>,
    /// One writer at a time, the read-back included: memory changes in the
    /// order the writes are answered. Held at most [`WRITE_TIME`].
    turn: tokio::sync::Mutex<()>,
    /// The period and who set it. Held only for a copy or a change, never
    /// across an await.
    current: RwLock<Held>,
}

/// A write whose answer has not come: dropped before it did, it has the
/// table read back as a write whose outcome is unknown does. Memory is not
/// changed meanwhile.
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
    /// Reads the table into memory. No stored row, or one whose value or
    /// setter cannot be read, gives the default; a table that cannot be read
    /// fails the start, as the limits' table does.
    pub async fn load(database: Arc<PlatformDatabase>) -> Result<Self, DbError> {
        let held = held_from(read_stored(&database).await?);
        Ok(Self {
            read_back: ReadBack::default(),
            database,
            turn: tokio::sync::Mutex::new(()),
            current: RwLock::new(held),
        })
    }

    /// The period later deletions use, from memory.
    #[must_use]
    pub fn days(&self) -> Days {
        self.current.read().days
    }

    /// The period as `GET /v1/retention` answers it, from memory.
    #[must_use]
    pub fn view(&self) -> View {
        View::of(&self.current.read())
    }

    /// Sets the period to `days` by `by`: in the platform database, then in
    /// memory, before this returns. A stored row already holding the same
    /// number with a valid setter is answered with who set it and when,
    /// [`Changed::No`]. A write whose outcome is not known leaves memory what
    /// it was and has the table read back.
    pub async fn set(self: &Arc<Self>, days: Days, by: &UserId) -> Result<Written, DbError> {
        self.read_back.ensure(self, RELOAD_PAUSE);
        let mut unsettled = Unsettled {
            installation: self,
            state: Settling::Open,
        };
        let written = tokio::time::timeout(WRITE_TIME, async {
            let _turn = self.turn.lock().await;
            let found = self.upsert(days, by).await?;
            let held = Held {
                days,
                set_by: Some(SetBy {
                    by: found.set_by,
                    at: found.set_at,
                }),
            };
            *self.current.write() = held.clone();
            Ok::<_, DbError>(Written {
                view: View::of(&held),
                changed: found.changed,
            })
        })
        .await;
        unsettled.state = Settling::Settled;
        self.settle(written, "setting the retention period")
    }

    /// Puts the period back to its default: the row deleted, then memory,
    /// before this returns; [`Changed::No`] when no row was stored.
    pub async fn put_back(self: &Arc<Self>) -> Result<Written, DbError> {
        self.read_back.ensure(self, RELOAD_PAUSE);
        let mut unsettled = Unsettled {
            installation: self,
            state: Settling::Open,
        };
        let written = tokio::time::timeout(WRITE_TIME, async {
            let _turn = self.turn.lock().await;
            let removed = self.delete_row().await?;
            let held = Held::default();
            let view = View::of(&held);
            *self.current.write() = held;
            Ok::<_, DbError>(Written {
                view,
                changed: if removed > 0 {
                    Changed::Yes
                } else {
                    Changed::No
                },
            })
        })
        .await;
        unsettled.state = Settling::Settled;
        self.settle(written, "putting the retention period back")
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

    /// One attempt at reading the table into memory, under the turn and
    /// within [`RELOAD_TIME`].
    async fn reload(&self) -> Result<(), DbError> {
        let attempt = tokio::time::timeout(RELOAD_TIME, async {
            let _turn = self.turn.lock().await;
            let stored = read_stored(&self.database).await?;
            *self.current.write() = held_from(stored);
            Ok::<(), DbError>(())
        })
        .await;
        match attempt {
            Ok(read) => read,
            Err(_) => Err(DbError::timed_out(
                "reading the retention period back",
                RELOAD_TIME,
            )),
        }
    }

    /// The row of `days` written, or found already holding it, in one
    /// transaction under the table's lock.
    async fn upsert(&self, days: Days, by: &UserId) -> Result<Found, DbError> {
        let by_text = by.as_str();
        let number = i64::try_from(days.get()).unwrap_or(i64::MAX);
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                transaction
                    .batch_execute(table_lock(WRITE_TIME).sql())
                    .await?;
                let there = transaction
                    .query_opt("SELECT days, set_by, set_at FROM retention WHERE one", &[])
                    .await?;
                if let Some(row) = there {
                    let stored = StoredRow::from_row(&row)?;
                    // A row whose `set_by` is no User's id (another hand's)
                    // is written anew, as a row of another number is.
                    if u64::try_from(stored.days)
                        .ok()
                        .and_then(|n| Days::new(n).ok())
                        == Some(days)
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
                        "INSERT INTO retention (one, days, set_by, set_at)
                             VALUES (true, $1, $2, now())
                         ON CONFLICT (one) DO UPDATE
                             SET days = EXCLUDED.days, set_by = EXCLUDED.set_by,
                                 set_at = EXCLUDED.set_at
                         RETURNING days, set_by, set_at",
                        &[&number, &by_text],
                    )
                    .await?;
                let stored = StoredRow::from_row(&row)?;
                let set_by = UserId::from_owned(stored.set_by)
                    .map_err(|_| DbError::unexpected("the stored retention setter"))?;
                transaction.commit().await?;
                Ok(Found {
                    set_by,
                    set_at: stored.set_at,
                    changed: Changed::Yes,
                })
            })
            .await
    }

    /// The stored row deleted, and how many rows were (none or one).
    async fn delete_row(&self) -> Result<u64, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                transaction
                    .batch_execute(table_lock(WRITE_TIME).sql())
                    .await?;
                let removed = transaction
                    .execute("DELETE FROM retention WHERE one", &[])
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

/// The columns `days`, `set_by` and `set_at` of a row (none of them null:
/// the table says so). `set_by` is the text as stored: a row another hand
/// wrote may hold one that is no User's id.
struct StoredRow {
    days: i64,
    set_by: String,
    set_at: Timestamp,
}

impl FromRow for StoredRow {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            days: column(row, "days")?,
            set_by: column(row, "set_by")?,
            set_at: column(row, "set_at")?,
        })
    }
}

/// The statements that open every transaction on the table: the server's own
/// limit on the wait for the lock and on each statement, then the table's
/// lock (`EXCLUSIVE`: plain readings pass, every transaction of this module
/// waits for the one before it).
fn table_lock(limit: Duration) -> Statement {
    sql!(
        "{timeouts}; LOCK TABLE retention IN EXCLUSIVE MODE",
        timeouts = crate::platform_db::statement_timeout(limit)
    )
}

/// The one stored row, read under the table's lock, if there is one.
async fn read_stored(database: &PlatformDatabase) -> Result<Option<StoredRow>, DbError> {
    database
        .pool()
        .run(async |client: &mut Client| {
            let transaction = client.transaction().await?;
            transaction
                .batch_execute(table_lock(RELOAD_TIME).sql())
                .await?;
            let row = transaction
                .query_opt("SELECT days, set_by, set_at FROM retention WHERE one", &[])
                .await?;
            let stored = row.as_ref().map(StoredRow::from_row).transpose()?;
            transaction.commit().await?;
            Ok(stored)
        })
        .await
}

/// The period and who set it, from the stored row; a row that cannot be read
/// gives the default.
fn held_from(stored: Option<StoredRow>) -> Held {
    let Some(stored) = stored else {
        return Held::default();
    };
    let Some(days) = u64::try_from(stored.days)
        .ok()
        .and_then(|number| Days::new(number).ok())
    else {
        return Held::default();
    };
    let Ok(by) = UserId::from_owned(stored.set_by) else {
        return Held::default();
    };
    Held {
        days,
        set_by: Some(SetBy {
            by,
            at: stored.set_at,
        }),
    }
}
