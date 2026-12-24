//! Logs: what an Application's code printed and the errors it did not
//! catch, kept in the platform database request by request, for its
//! Contributors and Platform administrators (blackbox/CONTRACT.md,
//! "Versions, going back, and logs: Logs, on the platform's API").
//!
//! Interface: [`start`] once, which answers the [`Logs`] handle and the
//! [`Writer`] that owns the writing task; then, per request, its context
//! collects into [`Collected`] (held by the request in flight): first what
//! the script printed while it was loaded for the request (`loading`), then
//! the request's own lines and its uncaught errors. [`Logs::request_ended`]
//! makes the request's [`Entry`] when Ingress has its answer; from then on
//! the request's [`Collected`] takes nothing more (what code prints after
//! its request ended is in the program's log only). [`Logs::read`] answers
//! the API.
//!
//! **Never in a request's way.** An entry is handed to a bounded queue with
//! `try_send`, which neither waits nor blocks: when [`QUEUE`] entries are
//! already waiting the entry is dropped and counted for its Application,
//! and the next entry of that Application that is kept carries the count in
//! `dropped_before`. Entries the writer could not write are counted the same
//! way. The program's own log (crate::log) is written as before, whatever
//! happens here.
//!
//! **The writer.** One task, owned by [`Writer`] (aborted when it is
//! dropped), takes what is waiting, up to [`BATCH`] entries at once and
//! without waiting for more, and inserts them in one statement. An
//! Application is trimmed to its newest [`KEPT`] entries in the same
//! transaction when the batch would take it past [`TRIM_EVERY`] entries
//! written since its last trim, and at its first batch after the program
//! started: so it never has more than `KEPT + TRIM_EVERY` (5,100). Every
//! write is held to [`WRITE_TIMEOUT`] besides the pool's own limits. Since
//! one writer inserts in queue order, an entry's `id` grows with the order
//! requests ended and with when it became readable: it is the cursor.
//!
//! **Bounds**, each stated in the contract: a message is cut to
//! [`MESSAGE_BYTES`] and an uncaught error to [`UNCAUGHT_BYTES`] (at a
//! character boundary); a request keeps at most [`PRINTED_RECORDS`] printed
//! records and [`PRINTED_BYTES`] of messages, loading lines included (the
//! record that would pass it is not kept, nor any after it), and
//! [`UNCAUGHT_RECORDS`] uncaught errors. So one waiting entry holds at most
//! 64 KiB of messages and 160 KiB of errors, besides its path (as long as
//! the request's head allows) and a few hundred bytes of facts and record
//! overhead; the whole queue, [`QUEUE`] of them, at worst about 230 MiB.
//! The counts of dropped entries are one number per Application that has
//! some; the writer's counts since the last trim are one number per
//! Application that has had an entry since the program started.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::platform_db::Client;
use crate::task::OwnedTask;
use hyper::{Method, StatusCode};
use parking_lot::{Mutex, MutexGuard};
use serde::Serialize;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::sync::watch;
use tokio_postgres::types::Json;

use crate::open::Open;

use crate::calendar::Timestamp;
use crate::log;
use crate::platform_db::{DbError, FromRow, PlatformDatabase, all, column};
use crate::registry::ApplicationName;
use crate::user::UserId;

/// Entries waiting for the writer. When full, an entry is dropped and
/// counted, never waited for.
pub const QUEUE: usize = 1024;

/// Entries the writer takes and inserts at once.
const BATCH: usize = 64;

/// The longest one write (an insert, and its trimming when due) may take.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// The entries of an Application kept; older ones are deleted.
pub const KEPT: i64 = 5000;

/// The entries an Application may have written since its last trim: the
/// batch that would pass it trims.
const TRIM_EVERY: u64 = 100;

/// The longest message of a printed record kept.
pub const MESSAGE_BYTES: usize = 8192;

/// The longest uncaught error kept: the protocol's, which the engine cuts a
/// load's error by too.
pub use crate::boundary::UNCAUGHT_BYTES;

/// The printed records one request keeps.
pub const PRINTED_RECORDS: usize = 200;

/// The bytes of messages one request keeps.
pub const PRINTED_BYTES: usize = 64 * 1024;

/// The uncaught errors one request keeps.
pub const UNCAUGHT_RECORDS: usize = 10;

/// The records of the limits a request reached that its entry keeps
/// (blackbox/CONTRACT.md, "Limits per request: What the logs say"); what
/// comes after is not kept and the entry's `truncated` is true.
pub const LIMIT_RECORDS: usize = 32;

words! {
    /// A limit a request reached, as an entry's `limits` names it: the word
    /// of a call's answer `{ error: { kind: "limit", limit } }`, or of the
    /// request's own end (`x-vm-limit`).
    Reached {
        Time => "time",
        Rows => "rows",
        Bytes => "bytes",
        Transactions => "transactions",
        Redirects => "redirects",
        Headers => "headers",
        Arguments => "arguments",
        Calls => "calls",
        Operations => "operations",
        Cpu => "cpu",
        Memory => "memory",
        ResponseSize => "response-size",
        ResponseHeaders => "response-headers",
    }
}

impl From<crate::boundary::EndLimit> for Reached {
    /// The request's own end, as `x-vm-limit` names it.
    fn from(limit: crate::boundary::EndLimit) -> Self {
        use crate::boundary::EndLimit;
        match limit {
            EndLimit::Cpu => Self::Cpu,
            EndLimit::Time => Self::Time,
            EndLimit::Memory => Self::Memory,
            EndLimit::ResponseSize => Self::ResponseSize,
            EndLimit::ResponseHeaders => Self::ResponseHeaders,
        }
    }
}

/// One record of an entry's `limits`: a limit, the operation that reached it
/// (`None` for the request's own end and for a bound of the request's
/// calls), and how many times. The one shape: written to the table, answered
/// by the API, read by the tool and printed by the local run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitRecord {
    pub limit: Reached,
    pub operation: Option<crate::oplog::Operation>,
    pub times: u64,
}

/// The most entries one read answers.
pub const MAX_READ: u16 = 1000;

/// One printed record of an entry.
#[derive(Debug)]
struct Printed {
    level: ConsoleLevel,
    message: String,
    /// When it was printed.
    phase: Phase,
}

/// The level of a printed record, as Application code's `console` said it
/// (any other method reads as `log`): the boundary's, because the engine
/// says it.
pub use crate::boundary::ConsoleLevel;

/// When a line was printed in a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// While the script was loaded for the request.
    Loading,
    /// By the request's own code.
    Handling,
}

/// The Logs writer borrows only attribution and bounded observations.
/// Ingress keeps these until the response head has been decided.
pub(crate) struct Observation {
    pub application_id: Option<i64>,
    pub request: Arc<str>,
    pub application: ApplicationName,
    pub version: u64,
    pub user: UserId,
    pub collected: Arc<Collected>,
}

/// What a request's context collected for its entry. Held by the request
/// in flight; written by its context's host calls on the engine thread,
/// and taken once by Ingress when the request is answered. The lock is
/// never held across an await, and only for a push or the take.
#[derive(Debug, Default)]
pub struct Collected(Mutex<Kept>);

/// How much of what was printed or caught is kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Fill {
    /// All of it.
    #[default]
    Whole,
    /// Something was cut or left out.
    Cut,
    /// A record was not kept for the 64 KiB: none after it is either (and
    /// something was left out).
    Full,
}

impl Kept {
    fn truncated(&self) -> bool {
        self.fill != Fill::Whole
    }

    /// Something was cut or left out; a full one stays full.
    fn cut(&mut self) {
        if self.fill == Fill::Whole {
            self.fill = Fill::Cut;
        }
    }
}

#[derive(Debug, Default)]
struct Kept {
    printed: Vec<Printed>,
    uncaught: Vec<String>,
    /// The limits reached, in the order each was first reached: at most
    /// [`LIMIT_RECORDS`].
    limits: Vec<LimitRecord>,
    /// The bytes of the messages kept.
    bytes: usize,
    fill: Fill,
    /// The entry was made: nothing more is taken.
    taken: bool,
}

impl Collected {
    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.0.lock()
    }

    /// A printed record, kept within the bounds: [`Phase::Loading`] when the script
    /// printed it while it was loaded for the request. `message` is moved
    /// in, not copied. After the entry was made it is dropped.
    pub fn printed(&self, level: ConsoleLevel, mut message: String, phase: Phase) {
        let mut kept = self.lock();
        if kept.taken {
            return;
        }
        if kept.fill == Fill::Full || kept.printed.len() >= PRINTED_RECORDS {
            kept.cut();
            return;
        }
        if cut(&mut message, MESSAGE_BYTES) {
            kept.cut();
        }
        let bytes = kept.bytes.saturating_add(message.len());
        if bytes > PRINTED_BYTES {
            kept.fill = Fill::Full;
            return;
        }
        kept.bytes = bytes;
        kept.printed.push(Printed {
            level,
            message,
            phase,
        });
    }

    /// An uncaught error of the request, kept within the bounds; `cut`
    /// says whether its engine process cut it already (at the same 16,384
    /// bytes: the entry is truncated then too).
    pub fn uncaught(&self, error: &str, cut: crate::boundary::Cut) {
        let mut kept = self.lock();
        if kept.taken {
            return;
        }
        if kept.uncaught.len() >= UNCAUGHT_RECORDS {
            kept.cut();
            return;
        }
        let end = error.floor_char_boundary(UNCAUGHT_BYTES);
        if end < error.len() || !cut.is_whole() {
            kept.cut();
        }
        // Copied: the error is the caller's, and the entry outlives it. At
        // most 16 KiB, at most 10 times a request.
        let error = error.get(..end).unwrap_or_default().to_owned();
        kept.uncaught.push(error);
    }

    /// A limit the request reached: one more time of the record of `limit`
    /// and `operation`, or a new record after the others; past
    /// [`LIMIT_RECORDS`] records a new one is not kept and the entry is
    /// truncated. After the entry was made it is dropped (a limit reached by
    /// what the request left behind is in no entry).
    pub fn limit(&self, limit: Reached, operation: Option<crate::oplog::Operation>) {
        let mut kept = self.lock();
        if kept.taken {
            return;
        }
        if let Some(record) = kept
            .limits
            .iter_mut()
            .find(|record| record.limit == limit && record.operation == operation)
        {
            record.times = record.times.saturating_add(1);
            return;
        }
        if kept.limits.len() >= LIMIT_RECORDS {
            kept.cut();
            return;
        }
        kept.limits.push(LimitRecord {
            limit,
            operation,
            times: 1,
        });
    }

    /// The lines printed, in their order, kept within the bounds of an
    /// entry (for a load's refusal, "A Version is made only of a bundle
    /// that loads"); from now on nothing more is collected.
    pub fn printed_lines(&self) -> Vec<crate::load::PrintedLine> {
        self.take()
            .printed
            .into_iter()
            .map(|printed| crate::load::PrintedLine {
                level: printed.level,
                message: printed.message,
            })
            .collect()
    }

    /// What was collected; from now on nothing more is.
    fn take(&self) -> Kept {
        let mut kept = self.lock();
        let taken = std::mem::take(&mut *kept);
        kept.taken = true;
        taken
    }
}

/// Cuts `text` to at most `bytes`, at a character boundary; whether it cut.
fn cut(text: &mut String, bytes: usize) -> bool {
    if text.len() <= bytes {
        return false;
    }
    let end = text.floor_char_boundary(bytes);
    text.truncate(end);
    true
}

/// One log entry, waiting to be written.
#[derive(Debug)]
pub struct Entry {
    application_id: Option<i64>,
    application: ApplicationName,
    version: u64,
    /// When the request ended; the epoch when the clock cannot be read.
    made_at: Timestamp,
    request: Arc<str>,
    user: UserId,
    method: Method,
    path: String,
    status: u16,
    printed: Vec<Printed>,
    uncaught: Vec<String>,
    limits: Vec<LimitRecord>,
    truncated: bool,
    dropped_before: u64,
}

/// The entries dropped and not yet told, by Application. One number per
/// Application that has some; `pending` lets the common case (none) pass
/// without the lock.
#[derive(Default)]
struct Dropped {
    pending: AtomicBool,
    by_application: Mutex<HashMap<ApplicationName, u64>>,
}

impl Dropped {
    fn add(&self, application: &ApplicationName, count: u64) {
        let mut by = self.by_application.lock();
        let counted = by.entry(application.clone()).or_insert(0);
        *counted = counted.saturating_add(count);
        self.pending.store(true, Ordering::SeqCst);
    }

    /// The count for `application`, which is then told.
    fn take(&self, application: &ApplicationName) -> u64 {
        if !self.pending.load(Ordering::SeqCst) {
            return 0;
        }
        let mut by = self.by_application.lock();
        let count = by.remove(application).unwrap_or(0);
        if by.is_empty() {
            self.pending.store(false, Ordering::SeqCst);
        }
        count
    }
}

/// The handle every request uses: hands entries to the writer, and reads.
pub struct Logs {
    sender: mpsc::Sender<Entry>,
    dropped: Arc<Dropped>,
    database: Arc<PlatformDatabase>,
    /// Entries handed to the writer, and those it has done with (written
    /// or counted as dropped): for [`Logs::settled`].
    progress: Arc<Progress>,
}

/// How far the writer is. `done` is a `watch`, so that [`Logs::settled`]
/// waits for the count to reach its target and is woken by the writer, not
/// by a poll.
struct Progress {
    queued: AtomicU64,
    done: watch::Sender<u64>,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            queued: AtomicU64::new(0),
            done: watch::channel(0).0,
        }
    }
}

impl Progress {
    /// `entries` more are done with.
    fn finish(&self, entries: u64) {
        self.done
            .send_modify(|done| *done = done.saturating_add(entries));
    }
}

/// Owns the writing task: it is aborted when this is dropped.
pub struct Writer {
    task: OwnedTask,
}

impl Writer {
    /// Ends the writer once it has written what is queued: `logs` (the
    /// last handle; the caller has let go of every other) is dropped, which
    /// closes the queue, and the task is awaited up to `limit`. Answers
    /// whether it ended in time; past it, it is aborted.
    pub async fn finish(self, logs: Logs, limit: Duration) -> bool {
        drop(logs);
        self.task.ended_within(limit).await
    }
}

/// Starts the writer on the current runtime.
pub fn start(database: Arc<PlatformDatabase>) -> Started {
    // Bound: QUEUE entries waiting. When full, `keep` drops the entry and
    // counts it.
    let (sender, receiver) = mpsc::channel(QUEUE);
    let dropped = Arc::new(Dropped::default());
    let progress = Arc::new(Progress::default());
    let task = OwnedTask::spawn(write_all(
        receiver,
        Arc::clone(&database),
        Arc::clone(&dropped),
        Arc::clone(&progress),
    ));
    Started {
        logs: Logs {
            sender,
            dropped,
            database,
            progress,
        },
        writer: Writer { task },
    }
}

/// What [`start`] made: the handle that keeps entries, and the writer that
/// writes them.
pub struct Started {
    pub logs: Logs,
    pub writer: Writer,
}

impl Logs {
    /// Makes the entry of a request the Application's code was given, from
    /// what its context collected, once the request is answered `status`.
    pub(crate) fn request_ended(
        &self,
        observation: &Observation,
        method: &Method,
        path: &str,
        status: StatusCode,
    ) {
        let kept = observation.collected.take();
        self.keep(Entry {
            application_id: observation.application_id,
            application: observation.application.clone(),
            version: observation.version,
            made_at: Timestamp::now().unwrap_or(Timestamp::from_unix_seconds(0)),
            request: Arc::clone(&observation.request),
            // Copied: the entry outlives the request. The User's id is at
            // most 256 bytes; the path is as long as the request's head
            // allows; a method is a constant but for one that is not
            // standard.
            user: observation.user.clone(),
            method: method.clone(),
            path: path.to_owned(),
            status: status.as_u16(),
            truncated: kept.truncated(),
            printed: kept.printed,
            uncaught: kept.uncaught,
            limits: kept.limits,
            dropped_before: 0,
        });
    }

    /// Hands `entry` to the writer without waiting: dropped and counted
    /// when the queue is full.
    fn keep(&self, mut entry: Entry) {
        entry.dropped_before = self.dropped.take(&entry.application);
        // Counted before it is sent, so that the writer's count never
        // passes it.
        self.progress.queued.fetch_add(1, Ordering::SeqCst);
        match self.sender.try_send(entry) {
            Ok(()) => {}
            Err(TrySendError::Full(entry) | TrySendError::Closed(entry)) => {
                self.progress.finish(1);
                self.dropped
                    .add(&entry.application, entry.dropped_before.saturating_add(1));
            }
        }
    }

    /// Waits, up to `limit`, until the writer has done with every entry
    /// handed to it before this call (written it, or counted it dropped):
    /// for a caller that reads a request's entry right after it (the local
    /// run). Answers whether it had in time. The writer wakes it when its
    /// count moves.
    pub async fn settled(&self, limit: Duration) -> bool {
        let target = self.progress.queued.load(Ordering::SeqCst);
        let mut done = self.progress.done.subscribe();
        matches!(
            tokio::time::timeout(limit, done.wait_for(|done| *done >= target)).await,
            Ok(Ok(_))
        )
    }

    /// The entries of `application` that `query` asks for, oldest first,
    /// and the cursor `next`.
    pub async fn read(
        &self,
        application: &ApplicationName,
        query: &Query,
    ) -> Result<Page, DbError> {
        read(&self.database, application, query).await
    }
}

/// [`Logs::read`], on the platform database itself: for a reader that has
/// let go of its [`Logs`] (the local run, once its writer has finished).
pub async fn read(
    database: &PlatformDatabase,
    application: &ApplicationName,
    query: &Query,
) -> Result<Page, DbError> {
    let limit = i64::from(query.limit);
    let request = query.request.as_deref();
    let (rows, last) = database
        .pool()
        .run(async |client: &mut Client| {
            let rows = match &query.after {
                Some(After { id: after, .. }) => {
                    client
                        .query(
                            "SELECT e.id, e.made_at, e.request, e.version, e.user_id, e.method, e.path,
                                       e.status, e.printed, e.uncaught, e.limits, e.truncated,
                                       e.dropped_before
                                     FROM log_entries e
                                     JOIN applications a ON a.id = e.application_id
                                     WHERE a.expires_at IS NULL AND a.name = $1 AND e.id > $2
                                       AND ($3::text IS NULL OR e.request = $3)
                                     ORDER BY e.id LIMIT $4",
                            &[&application.as_str(), after, &request, &limit],
                        )
                        .await
                }
                None => {
                    client
                        .query(
                            "SELECT * FROM (SELECT e.id, e.made_at, e.request, e.version, e.user_id, e.method, e.path,
                                       e.status, e.printed, e.uncaught, e.limits, e.truncated,
                                       e.dropped_before
                                     FROM log_entries e
                                     JOIN applications a ON a.id = e.application_id
                                     WHERE a.expires_at IS NULL AND a.name = $1
                                       AND ($2::text IS NULL OR e.request = $2)
                                     ORDER BY e.id DESC LIMIT $3) newest
                                     ORDER BY id",
                            &[&application.as_str(), &request, &limit],
                        )
                        .await
                }
            }?;
            // With no entry and no `after`: a cursor after which only
            // entries made later come.
            let last = if rows.is_empty() && query.after.is_none() {
                let row = client
                    .query_one("SELECT coalesce(max(id), 0) AS last FROM log_entries", &[])
                    .await?;
                Some(row.try_get::<_, i64>("last")?)
            } else {
                None
            };
            Ok((rows, last))
        })
        .await?;
    let entries: Vec<EntryView> = all(&rows)?;
    let next = match (entries.last(), &query.after, last) {
        (Some(entry), _, _) => entry.id.to_string(),
        // Copied: the answer is written from it; a cursor is a few digits.
        (None, Some(After { given, .. }), _) => given.clone(),
        (None, None, Some(last)) => last.to_string(),
        (None, None, None) => "0".to_owned(),
    };
    Ok(Page { entries, next })
}

/// A number the database holds, as the API shows it.
fn number<T: TryInto<u64>>(stored: T) -> Result<u64, DbError> {
    stored
        .try_into()
        .map_err(|_| DbError::unexpected("a negative number in a log entry"))
}

/// A cursor given: the `id` it names, and its text as given.
#[derive(Debug)]
pub struct After {
    pub id: i64,
    pub given: String,
}

/// What a read of the logs asks for.
#[derive(Debug)]
pub struct Query {
    /// 1 to [`MAX_READ`].
    pub limit: u16,
    /// The entries after this cursor, and the cursor as given.
    pub after: Option<After>,
    /// Only the entry of this request.
    pub request: Option<String>,
}

/// A cursor as the API gives it: the decimal digits of an entry's `id`, or
/// `0`, with no sign and no leading zero. Opaque to the caller: one made up
/// in this form is taken, and answers as a place in the log.
pub fn cursor(text: &str) -> Option<i64> {
    let canonical = !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    canonical.then(|| text.parse().ok()).flatten()
}

/// One answer of a read.
#[derive(Debug, Serialize)]
pub struct Page {
    pub entries: Vec<EntryView>,
    pub next: String,
}

/// An entry as the API answers it.
#[derive(Debug, Serialize)]
pub struct EntryView {
    #[serde(serialize_with = "as_text")]
    id: i64,
    time: Timestamp,
    request: String,
    version: u64,
    user: String,
    method: String,
    path: String,
    status: u64,
    printed: Open,
    uncaught: Open,
    limits: Vec<LimitRecord>,
    truncated: bool,
    dropped_before: u64,
}

impl FromRow for EntryView {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            time: column(row, "made_at")?,
            request: column(row, "request")?,
            version: number(column::<i32>(row, "version")?)?,
            user: column(row, "user_id")?,
            method: column(row, "method")?,
            path: column(row, "path")?,
            status: number(column::<i32>(row, "status")?)?,
            printed: column::<Json<Open>>(row, "printed")?.0,
            uncaught: column::<Json<Open>>(row, "uncaught")?.0,
            limits: column::<Json<Open>>(row, "limits")?
                .0
                .to::<Vec<LimitRecord>>()
                .map_err(|_| DbError::unexpected("a log entry's limits of another shape"))?,
            truncated: column(row, "truncated")?,
            dropped_before: number(column::<i64>(row, "dropped_before")?)?,
        })
    }
}

/// A cursor is text.
fn as_text<S: serde::Serializer>(id: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(id)
}

/// An entry as the writer sends it to the database, in one JSON array.
#[derive(Debug, Serialize)]
struct Row<'a> {
    application_id: Option<i64>,
    application: &'a ApplicationName,
    version: u64,
    made_at: Timestamp,
    request: &'a str,
    user_id: &'a UserId,
    method: &'a str,
    path: &'a str,
    status: u16,
    printed: Vec<RowPrinted<'a>>,
    uncaught: Vec<Cow<'a, str>>,
    limits: &'a [LimitRecord],
    truncated: bool,
    dropped_before: u64,
}

#[derive(Debug, Serialize)]
struct RowPrinted<'a> {
    level: ConsoleLevel,
    message: Cow<'a, str>,
    loading: bool,
}

/// Postgres's `jsonb` cannot hold U+0000: it is written U+FFFD. Copied only
/// when there is one.
fn storable(text: &str) -> Cow<'_, str> {
    if text.contains('\0') {
        Cow::Owned(text.replace('\0', "\u{fffd}"))
    } else {
        Cow::Borrowed(text)
    }
}

impl<'a> Row<'a> {
    fn of(entry: &'a Entry) -> Self {
        Self {
            application_id: entry.application_id,
            application: &entry.application,
            version: entry.version,
            made_at: entry.made_at,
            request: &entry.request,
            user_id: &entry.user,
            method: entry.method.as_str(),
            path: &entry.path,
            status: entry.status,
            printed: entry
                .printed
                .iter()
                .map(|p| RowPrinted {
                    level: p.level,
                    message: storable(&p.message),
                    loading: p.phase == Phase::Loading,
                })
                .collect(),
            uncaught: entry.uncaught.iter().map(|u| storable(u)).collect(),
            limits: &entry.limits,
            truncated: entry.truncated,
            dropped_before: entry.dropped_before,
        }
    }
}

/// The writer: takes what is waiting, writes it, until every handle is
/// gone.
async fn write_all(
    mut receiver: mpsc::Receiver<Entry>,
    database: Arc<PlatformDatabase>,
    dropped: Arc<Dropped>,
    progress: Arc<Progress>,
) {
    // Entries written for each Application since its last trim: one number
    // per Application that has had an entry since the program started. An
    // Application not here has not been trimmed since then.
    let mut since_trim: HashMap<ApplicationName, u64> = HashMap::new();
    let mut batch = Vec::with_capacity(BATCH);
    loop {
        // Returns as soon as one entry waits, with up to BATCH of them: no
        // entry waits for others to come.
        if receiver.recv_many(&mut batch, BATCH).await == 0 {
            return;
        }
        let mut in_batch: BTreeMap<&ApplicationName, u64> = BTreeMap::new();
        for entry in &batch {
            *in_batch.entry(&entry.application).or_insert(0) += 1;
        }
        let due: Vec<&str> = in_batch
            .iter()
            .filter(|(application, n)| {
                since_trim
                    .get(**application)
                    .is_none_or(|since| since.saturating_add(**n) > TRIM_EVERY)
            })
            .map(|(application, _)| application.as_str())
            .collect();
        let written = tokio::time::timeout(WRITE_TIMEOUT, write(&database, &batch, &due)).await;
        let failed = match written {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(_) => Some(format!(
                "writing took longer than {} ms",
                WRITE_TIMEOUT.as_millis()
            )),
        };
        match failed {
            None => {
                for (application, n) in &in_batch {
                    let since = since_trim.entry((*application).clone()).or_insert(0);
                    *since = if due.contains(&application.as_str()) {
                        0
                    } else {
                        since.saturating_add(*n)
                    };
                }
            }
            Some(error) => {
                // Not written (or, past the time, not known to be): counted
                // as dropped, told by the next entry kept.
                for entry in &batch {
                    dropped.add(&entry.application, entry.dropped_before.saturating_add(1));
                }
                log::report(&LogEntriesUnwritten {
                    entries: batch.len(),
                    error: &error,
                });
            }
        }
        progress.finish(u64::try_from(batch.len()).unwrap_or(u64::MAX));
        batch.clear();
    }
}

/// Inserts `batch`, in its order, in one statement, and trims each
/// Application of `due` to its newest [`KEPT`] entries, in one
/// transaction. An entry of an Application that is not there is skipped.
async fn write(database: &PlatformDatabase, batch: &[Entry], due: &[&str]) -> Result<(), DbError> {
    let rows: Vec<Row<'_>> = batch.iter().map(Row::of).collect();
    let offset = KEPT - 1;
    database
        .pool()
        .run(async |client: &mut Client| {
            let transaction = client.transaction().await?;
            transaction
                .execute(
                    "INSERT INTO log_entries (application_id, version, made_at, request, user_id,
                                              method, path, status, printed, uncaught,
                                              limits, truncated, dropped_before)
                     SELECT a.id, r.version,
                            r.made_at,
                            r.request, r.user_id, r.method, r.path, r.status, r.printed,
                            r.uncaught, r.limits, r.truncated, r.dropped_before
                     FROM ROWS FROM (jsonb_to_recordset($1::jsonb) AS (
                              application_id bigint, application text, version integer, made_at timestamptz,
                              request text, user_id text, method text, path text,
                              status integer, printed jsonb, uncaught jsonb, limits jsonb,
                              truncated boolean, dropped_before bigint))
                          WITH ORDINALITY AS r(application_id, application, version, made_at, request,
                              user_id, method, path, status, printed, uncaught, limits,
                              truncated, dropped_before, ord)
                     JOIN applications a ON a.id = r.application_id AND a.name = r.application
                     ORDER BY r.ord",
                    &[&Json(&rows)],
                )
                .await?;
            if !due.is_empty() {
                transaction
                    .execute(
                        // `MATERIALIZED`: the oldest entry kept is found
                        // once for each Application. Prepared once a
                        // connection (ADR 0038), the statement soon runs
                        // on Postgres's generic plan, which otherwise put
                        // the subquery in the join's filter and ran it for
                        // every entry: 1.7 s at 4,000 entries, measured,
                        // and the writer fell behind (logs_kept.rs).
                        "WITH k AS MATERIALIZED (
                             SELECT a.id,
                                    (SELECT l.id FROM log_entries l
                                     WHERE l.application_id = a.id
                                     ORDER BY l.id DESC OFFSET $2::bigint LIMIT 1) AS oldest_kept
                             FROM applications a WHERE a.expires_at IS NULL AND a.name = ANY($1::text[]))
                         DELETE FROM log_entries e
                         USING k
                         WHERE e.application_id = k.id AND e.id < k.oldest_kept",
                        &[&due, &offset],
                    )
                    .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
        .await
}

log::record_type! {
    /// A batch of Logs entries could not be written.
    LogEntriesUnwritten<'a> = "log-entries-unwritten", Error { entries: usize, error: &'a str }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oplog::Operation;

    /// The bound of 32 records (blackbox/CONTRACT.md, "Limits per request:
    /// What the logs say"), below the seam: through what the platform serves
    /// today a request reaches fewer pairs than that.
    #[test]
    fn limits_keeps_32_records_in_their_first_order_then_truncates() {
        let collected = Collected::default();
        let operations = [
            None,
            Some(Operation::Query),
            Some(Operation::Execute),
            Some(Operation::Begin),
            Some(Operation::Fetch),
        ];
        let mut pairs = Vec::new();
        for limit in Reached::ALL {
            for operation in operations {
                pairs.push((*limit, operation));
            }
        }
        assert!(pairs.len() > LIMIT_RECORDS + 1, "the test's own check");
        for (limit, operation) in &pairs {
            collected.limit(*limit, *operation);
        }
        // A pair kept, reached again: counted, not a new record.
        collected.limit(Reached::Time, None);
        let kept = collected.take();
        assert_eq!(kept.limits.len(), LIMIT_RECORDS);
        assert!(kept.truncated());
        let first: Vec<(Reached, Option<Operation>)> = kept
            .limits
            .iter()
            .map(|record| (record.limit, record.operation))
            .collect();
        assert_eq!(first, pairs.get(..LIMIT_RECORDS).unwrap_or_default());
        assert_eq!(kept.limits.first().map(|r| r.times), Some(2));
    }

    #[test]
    fn records_of_one_pair_are_one_with_their_times_and_nothing_after_the_entry() {
        let collected = Collected::default();
        collected.limit(Reached::Rows, Some(Operation::Query));
        collected.limit(Reached::Operations, None);
        collected.limit(Reached::Rows, Some(Operation::Query));
        collected.limit(Reached::Cpu, None);
        let kept = collected.take();
        assert!(!kept.truncated());
        assert_eq!(
            serde_json::to_string(&kept.limits).ok().as_deref(),
            Some(
                r#"[{"limit":"rows","operation":"query","times":2},{"limit":"operations","operation":null,"times":1},{"limit":"cpu","operation":null,"times":1}]"#
            )
        );
        collected.limit(Reached::Rows, None);
        assert!(collected.take().limits.is_empty());
    }
}
