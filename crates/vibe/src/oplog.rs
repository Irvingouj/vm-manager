//! The Operation log (ADR 0005; blackbox/CONTRACT.md, "The Operation log"):
//! one entry per operation on a Resource or on an Application's own
//! database, allowed or refused, kept in the platform database. Written by the Operation gateway, read through the
//! platform's API.
//!
//! Interface: [`OperationLog::refused`] writes a refused operation's entry
//! whole, and [`OperationLog::failed`] the whole entry of an allowed one
//! that failed before its statement was sent ([`OperationLog::whole`] any
//! whole entry, such as the host's own `rollback`); [`OperationLog::begin`] writes an allowed one's as `unfinished`
//! before its statement is sent, and [`OperationLog::finish`] completes it.
//! A pull of a Resource's structure (crate::structure), which is no
//! Application's, has [`OperationLog::begin_structure`] and
//! [`OperationLog::refused_structure`]: `application`, `version` and
//! `statement` null.
//! Each write has [`WRITE_TIMEOUT`]. [`OperationLog::newest`] reads.
//!
//! An entry holds no value from a statement, a parameter or a row: the
//! statement it is given is already without its values (crate::statement).

use std::time::Duration;

use crate::calendar::Timestamp;
use crate::platform_db::{Client, Transaction, statement_timeout};
use crate::platform_db::{DbError, FromRow, PlatformDatabase, Statement, all, column, sql};
use crate::resource_name::ResourceName;
use crate::version_number::VersionNumber;
use crate::who::{EntryKind, NamedView};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The columns [`LoggedEntry`] reads, each by its label (`FromRow`).
macro_rules! ENTRY_COLUMNS {
    () => {
        concat!(
            "id, time, request, user_id, application, version, resource, operation,
               statement, outcome, reason, error, rows, duration_ms,
               actor, own_database, transaction_id, host, through_kind, through_name,
               dg.display_name AS through_display_name"
        )
    };
}

/// The longest writing one entry may take; past it the write has failed.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// The most entries one read gives.
pub const MAX_READ: u16 = 1000;

/// What an entry records about the operation, at its start.
#[derive(Debug)]
pub struct Entry<'a> {
    /// `None` when no request was in flight; then `user` is `None` too.
    pub request: Option<&'a str>,
    pub user: Option<&'a crate::user::UserId>,
    pub application: &'a crate::application_name::ApplicationName,
    /// The Version running the request; `None` for a number that is no
    /// Version's (0), which the log refuses to write rather than write as
    /// another number.
    pub version: Option<VersionNumber>,
    /// The Resource; `None` on the Application's own database.
    pub resource: Option<&'a str>,
    pub actor: Actor,
    pub operation: Operation,
    /// Without its values. For `begin`, `commit` and `rollback`, that word;
    /// null for a `fetch` (nothing of its address is kept).
    pub statement: Option<&'a str>,
    /// The transaction's id, for a statement in a transaction and for its
    /// `begin`, `commit` and `rollback`; `None` otherwise.
    pub transaction: Option<&'a str>,
    /// The host an outbound call went to, as the list writes it (the next
    /// stage: a `fetch`'s entry); `None` for every other operation.
    pub host: Option<&'a str>,
    /// The Grant that decided an operation that came to the check of a
    /// Grant (the one that let it through, or for `no-grant` the one that
    /// gives `held`); `None` otherwise.
    pub through: Option<&'a NamedView<'static>>,
}

/// The holder of the Grant that decided, as the columns `through_kind` and
/// `through_name` store it: both null for none.
struct ThroughColumns<'a> {
    kind: Option<EntryKind>,
    name: Option<&'a str>,
}

impl<'a> ThroughColumns<'a> {
    fn of(through: Option<&'a NamedView<'static>>) -> Self {
        match through {
            None => Self {
                kind: None,
                name: None,
            },
            Some(view) => Self {
                kind: Some(view.kind()),
                name: Some(view.name()),
            },
        }
    }
}

/// A pull of a Resource's structure, by name: who asked, in which request,
/// of which Resource. A struct, so that three texts are never in the wrong
/// order.
#[derive(Clone, Copy, Debug)]
pub struct Pull<'a> {
    pub request: &'a str,
    pub user: &'a crate::user::UserId,
    /// The Grant that decided (`through`), as [`Entry::through`].
    pub through: Option<&'a NamedView<'static>>,
    pub resource: &'a ResourceName,
}

/// How an allowed operation ended.
#[derive(Debug)]
pub struct Ending<'a> {
    /// `allowed` (it ran to its end) or `failed`.
    pub outcome: Outcome,
    /// The SQLSTATE, the limit's name or `unavailable`, when failed.
    pub error: Option<&'a str>,
    /// Rows, when it ran to its end.
    pub rows: Option<u64>,
    /// How long the statement took, from when it was sent; written as whole
    /// milliseconds (`duration_ms`).
    pub duration: Option<Duration>,
    /// A `begin` that began nothing: its entry's `transaction` becomes null.
    pub began_nothing: bool,
}

pub struct OperationLog {
    database: Arc<PlatformDatabase>,
}

/// Whether an entry is of the Application's own database: it has no
/// Resource and is neither a `fetch` nor a private file operation.
fn own_database(entry: &Entry<'_>) -> bool {
    entry.resource.is_none() && entry.operation != Operation::Fetch && !entry.operation.is_storage()
}

/// What [`OperationLog::filtered`] read: the entries, oldest first, and
/// whether an older entry matches.
pub struct Filtered {
    pub entries: Vec<LoggedEntry>,
    pub older: Older,
}

/// Whether an entry older than those read matches the filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Older {
    /// One does.
    Match,
    /// None does.
    None,
}

impl OperationLog {
    pub fn new(database: Arc<PlatformDatabase>) -> Self {
        Self { database }
    }

    /// Writes the whole entry of a refused operation.
    pub async fn refused(&self, entry: &Entry<'_>, reason: &str) -> Result<(), DbError> {
        let version = version_of(entry.version)?;
        let through = ThroughColumns::of(entry.through);
        self.write(async |client: &mut Client| {
            client
                .execute(
                    "INSERT INTO operation_log (request, user_id, application, version, resource,
                                                actor, own_database, operation, statement,
                                                transaction_id, outcome, reason, host,
                                                through_kind, through_name)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'refused', $11, $12, $13,
                             $14)",
                    &[
                        &entry.request,
                        &entry.user.map(crate::user::UserId::as_str),
                        &entry.application.as_str(),
                        &version,
                        &entry.resource,
                        &entry.actor,
                        &own_database(entry),
                        &entry.operation,
                        &entry.statement,
                        &entry.transaction,
                        &reason,
                        &entry.host,
                        &through.kind,
                        &through.name,
                    ],
                )
                .await?;
            Ok(())
        })
        .await
    }

    /// Writes the whole entry of an allowed operation that failed before
    /// its statement was sent (the statement check refused it, the Resource
    /// has no login for it): `failed`, with `error` saying why.
    pub async fn failed(&self, entry: &Entry<'_>, error: &str) -> Result<(), DbError> {
        self.whole(entry, Outcome::Failed, Some(error)).await
    }

    /// Writes the whole entry of an operation with this `outcome` and
    /// `error`, and no rows: what [`OperationLog::failed`] writes, and the
    /// `rollback` the host makes on its own (`allowed`, `error` saying why).
    pub async fn whole(
        &self,
        entry: &Entry<'_>,
        outcome: Outcome,
        error: Option<&str>,
    ) -> Result<(), DbError> {
        let version = version_of(entry.version)?;
        let through = ThroughColumns::of(entry.through);
        self.write(async |client: &mut Client| {
            client
                .execute(
                    "INSERT INTO operation_log (request, user_id, application, version, resource,
                                                actor, own_database, operation, statement,
                                                transaction_id, outcome, error, host,
                                                through_kind, through_name)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
                    &[
                        &entry.request,
                        &entry.user.map(crate::user::UserId::as_str),
                        &entry.application.as_str(),
                        &version,
                        &entry.resource,
                        &entry.actor,
                        &own_database(entry),
                        &entry.operation,
                        &entry.statement,
                        &entry.transaction,
                        &outcome,
                        &error,
                        &entry.host,
                        &through.kind,
                        &through.name,
                    ],
                )
                .await?;
            Ok(())
        })
        .await
    }

    /// Writes the entry of an allowed operation, `unfinished`, and answers
    /// its id.
    pub async fn begin(&self, entry: &Entry<'_>) -> Result<i64, DbError> {
        let version = version_of(entry.version)?;
        let through = ThroughColumns::of(entry.through);
        self.write(async |client: &mut Client| {
            let row = client
                .query_one(
                    "INSERT INTO operation_log (request, user_id, application, version, resource,
                                                actor, own_database, operation, statement,
                                                transaction_id, outcome, host, through_kind,
                                                through_name)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'unfinished', $11, $12, $13)
                     RETURNING id",
                    &[
                        &entry.request,
                        &entry.user.map(crate::user::UserId::as_str),
                        &entry.application.as_str(),
                        &version,
                        &entry.resource,
                        &entry.actor,
                        &own_database(entry),
                        &entry.operation,
                        &entry.statement,
                        &entry.transaction,
                        &entry.host,
                        &through.kind,
                        &through.name,
                    ],
                )
                .await?;
            column(&row, "id")
        })
        .await
    }

    /// Completes the entry `id`.
    pub async fn finish(&self, id: i64, ending: &Ending<'_>) -> Result<(), DbError> {
        self.finish_as(id, None, ending).await
    }

    /// Completes the entry `id`, and writes its `statement` as what was
    /// found out only now (a Storage `get`'s range, resolved against the
    /// file's size once the file is open).
    pub async fn finish_stating(
        &self,
        id: i64,
        statement: &str,
        ending: &Ending<'_>,
    ) -> Result<(), DbError> {
        self.finish_as(id, Some(statement), ending).await
    }

    async fn finish_as(
        &self,
        id: i64,
        statement: Option<&str>,
        ending: &Ending<'_>,
    ) -> Result<(), DbError> {
        let rows = ending
            .rows
            .map(i64::try_from)
            .transpose()
            .map_err(too_large)?;
        let duration = ending.duration.map(millis_of).transpose()?;
        self.write(async |client: &mut Client| {
            client
                .execute(
                    "UPDATE operation_log
                     SET outcome = $2, error = $3, rows = $4, duration_ms = $5,
                         transaction_id = CASE WHEN $6 THEN NULL ELSE transaction_id END,
                         statement = COALESCE($7::text, statement)
                     WHERE id = $1",
                    &[
                        &id,
                        &ending.outcome,
                        &ending.error,
                        &rows,
                        &duration,
                        &ending.began_nothing,
                        &statement,
                    ],
                )
                .await?;
            Ok(())
        })
        .await
    }

    /// Completes the entry `id` as refused for `reason`: a `fetch` whose
    /// name resolved to an address that is never called, found after its
    /// entry was written (blackbox/CONTRACT.md, "Outbound calls").
    pub async fn finish_refused(
        &self,
        id: i64,
        reason: &str,
        duration: Option<Duration>,
    ) -> Result<(), DbError> {
        let duration = duration.map(millis_of).transpose()?;
        self.write(async |client: &mut Client| {
            client
                .execute(
                    "UPDATE operation_log
                     SET outcome = 'refused', reason = $2, duration_ms = $3
                     WHERE id = $1",
                    &[&id, &reason, &duration],
                )
                .await?;
            Ok(())
        })
        .await
    }

    /// Writes the entry of an allowed pull of `resource`'s structure by
    /// `user` in `request`, `unfinished`, before anything is sent to the
    /// shared database, and answers its id. A database pull completes
    /// with its snapshot in [`OperationLog::allow_structure`].
    pub async fn begin_structure(&self, pull: &Pull<'_>) -> Result<i64, DbError> {
        let Pull {
            request,
            user,
            resource,
            through,
        } = *pull;
        let through = ThroughColumns::of(through);
        self.write(async |client: &mut Client| {
            let row = client
                .query_one(
                    "INSERT INTO operation_log (request, user_id, application, version, resource,
                                                actor, own_database, operation, statement, outcome,
                                                through_kind, through_name)
                     VALUES ($1, $2, NULL, NULL, $3, 'user', false, 'structure', NULL,
                             'unfinished', $4, $5)
                     RETURNING id",
                    &[
                        &request,
                        &user.as_str(),
                        &resource.as_str(),
                        &through.kind,
                        &through.name,
                    ],
                )
                .await?;
            column(&row, "id")
        })
        .await
    }

    /// Only a transition of this started pull permits publication.
    /// `query_opt` also rejects an update returning more than one row.
    pub(crate) async fn allow_structure(
        tx: &Transaction<'_>,
        id: i64,
        duration: Duration,
    ) -> Result<(), DbError> {
        match Self::complete_structure(tx, id, None, Some(duration)).await? {
            Some(Outcome::Allowed) => Ok(()),
            _ => Err(DbError::unexpected(
                "structure pull was not completed as allowed",
            )),
        }
    }

    /// A publication may have committed before its reply was lost. The
    /// conditional update waits for that transaction, then leaves an
    /// allowed entry alone. A suppressed update of an unfinished entry
    /// still needs an operation-log-unwritten record.
    pub(crate) async fn fail_structure(
        &self,
        id: i64,
        error: &str,
        duration: Option<Duration>,
    ) -> Result<(), DbError> {
        self.write(async |client: &mut Client| {
            let tx = client.transaction().await?;
            tx.batch_execute(statement_timeout(WRITE_TIMEOUT).sql()).await?;
            match Self::complete_structure(&tx, id, Some(error), duration).await? {
                Some(Outcome::Failed) => {}
                None => {
                    let row = tx.query_one(
                        "SELECT outcome FROM operation_log WHERE id = $1 AND operation = 'structure'",
                        &[&id],
                    ).await?;
                    if column::<Outcome>(&row, "outcome")? != Outcome::Allowed {
                        return Err(DbError::unexpected("failed structure pull was not recorded"));
                    }
                }
                Some(_) => return Err(DbError::unexpected("unexpected structure pull outcome")),
            }
            tx.commit().await?;
            Ok(())
        }).await
    }

    async fn complete_structure(
        tx: &Transaction<'_>,
        id: i64,
        error: Option<&str>,
        duration: Option<Duration>,
    ) -> Result<Option<Outcome>, DbError> {
        let outcome = if error.is_some() {
            Outcome::Failed
        } else {
            Outcome::Allowed
        };
        let duration = duration.map(millis_of).transpose()?;
        let row = tx
            .query_opt(
                "UPDATE operation_log SET outcome = $2, error = $3, duration_ms = $4
              WHERE id = $1 AND operation = 'structure' AND outcome = 'unfinished'
              RETURNING outcome",
                &[&id, &outcome, &error, &duration],
            )
            .await?;
        row.as_ref().map(|row| column(row, "outcome")).transpose()
    }

    /// Writes the whole entry of a refused pull of `resource`'s structure.
    pub async fn refused_structure(&self, pull: &Pull<'_>) -> Result<(), DbError> {
        let Pull {
            request,
            user,
            resource,
            through,
        } = *pull;
        let through = ThroughColumns::of(through);
        // The one refusal of a pull, which the asker has no Grant for.
        self.write(async |client: &mut Client| {
            client
                .execute(
                    "INSERT INTO operation_log (request, user_id, application, version, resource,
                                                actor, own_database, operation, statement, outcome,
                                                reason, through_kind, through_name)
                     VALUES ($1, $2, NULL, NULL, $3, 'user', false, 'structure', NULL,
                             'refused', 'no-grant', $4, $5)",
                    &[
                        &request,
                        &user.as_str(),
                        &resource.as_str(),
                        &through.kind,
                        &through.name,
                    ],
                )
                .await?;
            Ok(())
        })
        .await
    }

    async fn write<T>(
        &self,
        operation: impl AsyncFnOnce(&mut Client) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        tokio::time::timeout(WRITE_TIMEOUT, self.database.pool().run(operation))
            .await
            .map_err(|_| DbError::timed_out("writing to the Operation log", WRITE_TIMEOUT))?
    }

    /// The newest `limit` entries, oldest first, as the API answers them.
    pub async fn newest(&self, limit: u16) -> Result<Vec<LoggedEntry>, DbError> {
        let limit = i64::from(limit.min(MAX_READ));
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        concat!(
                            "SELECT ",
                            ENTRY_COLUMNS!(),
                            " FROM (SELECT * FROM operation_log ORDER BY id DESC LIMIT $1) newest
                             LEFT JOIN directory_groups dg
                                    ON newest.through_kind = 'group'
                                   AND dg.group_id = newest.through_name
                             ORDER BY newest.id"
                        ),
                        &[&limit],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        all(&rows)
    }

    /// One page of the entries that match `filter` (blackbox/CONTRACT.md,
    /// "What Platform administrators see and stop: Reading the Operation
    /// log"): the newest `filter.limit` of them, oldest first, as the API
    /// answers them, stopped before what they take written as JSON (each
    /// with a comma) would pass `max_bytes`, always at least one. Answers
    /// them and whether an older entry matches.
    ///
    /// One statement, built of the filters given (each a bound parameter),
    /// each of which an index serves with `id` (crate::platform_db::steps,
    /// step 16), in a read-only transaction whose statements Postgres ends
    /// after `limit_time`. It reads at most `limit` + 1 rows, and of them
    /// only as many as their statements' bytes let fit.
    pub async fn filtered(
        &self,
        filter: &Filter<'_>,
        max_bytes: usize,
        limit_time: Duration,
    ) -> Result<Filtered, DbError> {
        let mut conditions: Vec<Statement> = Vec::new();
        let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = Vec::new();
        for (column, value) in [
            ("user_id", &filter.user),
            ("application", &filter.application),
            ("resource", &filter.resource),
            ("host", &filter.host),
            ("outcome", &filter.outcome),
        ] {
            if let Some(value) = value {
                params.push(value);
                conditions.push(sql!("{column} = ${at}", column = column, at = params.len()));
            }
        }
        if let Some(since) = &filter.since {
            params.push(since);
            conditions.push(sql!("time >= ${at}", at = params.len()));
        }
        if let Some(until) = &filter.until {
            params.push(until);
            conditions.push(sql!("time < ${at}", at = params.len()));
        }
        if let Some(before) = &filter.before {
            params.push(before);
            conditions.push(sql!("id < ${at}", at = params.len()));
        }
        let fetched = filter.limit.saturating_add(1);
        params.push(&fetched);
        let limit_at = params.len();
        let budget = i64::try_from(max_bytes).unwrap_or(i64::MAX);
        params.push(&budget);
        let budget_at = params.len();
        let matching = if conditions.is_empty() {
            Statement::fixed("")
        } else {
            sql!(
                "WHERE {conditions}",
                conditions = Statement::join(" AND ", conditions)
            )
        };
        // The rows past what their statements alone would take beyond the
        // budget are not read (the first always is); `n` says how many
        // matched up to `limit` + 1.
        let sql = sql!(
            concat!(
                "SELECT ",
                ENTRY_COLUMNS!(),
                ", n FROM (
                    SELECT o.*, row_number() OVER w AS rn,
                           sum(coalesce(octet_length(o.statement), 0)) OVER w AS upto,
                           count(*) OVER () AS n
                    FROM (SELECT * FROM operation_log {matching} ORDER BY id DESC LIMIT ${limit_at}) o
                    WINDOW w AS (ORDER BY o.id DESC ROWS UNBOUNDED PRECEDING)
                 ) t
                 LEFT JOIN directory_groups dg
                        ON t.through_kind = 'group' AND dg.group_id = t.through_name
                 WHERE rn = 1 OR upto <= ${budget_at}
                 ORDER BY t.id DESC"
            ),
            matching = matching,
            limit_at = limit_at,
            budget_at = budget_at,
        );
        let read = self.database.pool().run(async |client: &mut Client| {
            let transaction = crate::platform_db::read_only_within(client, limit_time).await?;
            let rows = transaction.unprepared().query(sql.sql(), &params).await?;
            transaction.commit().await?;
            Ok(rows)
        });
        // Postgres ends the statement first; this is the backstop.
        let backstop = limit_time.saturating_add(Duration::from_secs(1));
        let rows = match tokio::time::timeout(backstop, read).await {
            Ok(rows) => rows?,
            Err(_) => return Err(DbError::timed_out("reading the Operation log", limit_time)),
        };
        let matched = match rows.first() {
            Some(row) => column::<i64>(row, "n")?,
            None => 0,
        };
        let limit = usize::try_from(filter.limit).unwrap_or(usize::MAX);
        let mut entries = Vec::with_capacity(rows.len().min(limit));
        let mut taken = 0_usize;
        for row in &rows {
            if entries.len() >= limit {
                break;
            }
            let entry = LoggedEntry::from_row(row)?;
            let size = serde_json::to_vec(&entry).map_or(usize::MAX, |b| b.len().saturating_add(1));
            if !entries.is_empty() && taken.saturating_add(size) > max_bytes {
                break;
            }
            taken = taken.saturating_add(size);
            entries.push(entry);
        }
        let older = if i64::try_from(entries.len()).map_or(true, |kept| kept < matched) {
            Older::Match
        } else {
            Older::None
        };
        entries.reverse();
        Ok(Filtered { entries, older })
    }

    /// The entries of the request `request`, oldest first, as the API
    /// answers them; at most [`MAX_READ`].
    pub async fn of_request(&self, request: &str) -> Result<Vec<LoggedEntry>, DbError> {
        let limit = i64::from(MAX_READ);
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        concat!(
                            "SELECT ",
                            ENTRY_COLUMNS!(),
                            " FROM operation_log o
                              LEFT JOIN directory_groups dg
                                     ON o.through_kind = 'group' AND dg.group_id = o.through_name
                              WHERE o.request = $1 ORDER BY o.id LIMIT $2"
                        ),
                        &[&request, &limit],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        all(&rows)
    }
}

/// What a reading of the Operation log by a Platform administrator asks
/// for ([`OperationLog::filtered`]): each filter given matches exactly.
#[derive(Debug, Default)]
pub struct Filter<'a> {
    pub user: Option<&'a str>,
    pub application: Option<&'a str>,
    pub resource: Option<&'a str>,
    /// The host of a `fetch`, exactly as the list writes it.
    pub host: Option<&'a str>,
    pub outcome: Option<&'a str>,
    /// Entries at or after it.
    pub since: Option<Timestamp>,
    /// Entries before it.
    pub until: Option<Timestamp>,
    /// Entries whose `id` is below it.
    pub before: Option<i64>,
    /// How many at most: 1 to [`MAX_READ`].
    pub limit: i64,
}

impl FromRow for LoggedEntry {
    type Error = DbError;

    /// One entry as the API answers it, from a row of [`ENTRY_COLUMNS`].
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        // An `actor` or an `outcome` outside the words below fails the whole
        // read: the table's CHECKs allow only those words, so another one was
        // written by a newer program, and showing it as a known word would
        // say what the entry did wrongly. Each enum reads itself (`FromSql`).
        Ok(Self {
            id: column(row, "id")?,
            time: column(row, "time")?,
            request: column(row, "request")?,
            user: column(row, "user_id")?,
            application: column(row, "application")?,
            version: column(row, "version")?,
            resource: column(row, "resource")?,
            actor: column(row, "actor")?,
            own_database: column(row, "own_database")?,
            operation: column(row, "operation")?,
            statement: column(row, "statement")?,
            outcome: column(row, "outcome")?,
            reason: column(row, "reason")?,
            error: column(row, "error")?,
            rows: column(row, "rows")?,
            duration_ms: column(row, "duration_ms")?,
            transaction: column(row, "transaction_id")?,
            host: column(row, "host")?,
            through: Through::of(
                NamedView::stored(
                    column(row, "through_kind")?,
                    column::<Option<String>>(row, "through_name")?,
                ),
                column(row, "through_display_name")?,
            ),
        })
    }
}

words! {
    /// What an entry's operation was, as the Operation log writes it
    /// (`operation`): the names of the host's own operations (a
    /// transaction's are `begin`, `commit` and `rollback`, the Application
    /// calls them `tx.begin`, ...). A stored entry's `operation` stays a text
    /// ([`LoggedEntry`]), because what a newer program wrote may be another.
    Operation {
        Query => "query",
        Execute => "execute",
        Begin => "begin",
        Commit => "commit",
        Rollback => "rollback",
        History => "history",
        Fetch => "fetch",
        StorageHead => "storage.head",
        StorageGet => "storage.get",
        StoragePut => "storage.put",
        StorageDelete => "storage.delete",
        StorageList => "storage.list",
        /// A pull of a Resource's structure, written by SQL below.
        Structure => "structure",
        /// The platform's own entry of a capture check (`own_db`).
        CaptureCheck => "capture-check",
    }
}

sql_words!(Operation, "an operation the Operation log does not know");

impl Operation {
    /// The operation a host call names, as its entry names it; `None` for a
    /// call whose statement says it (`sql`: a `query` or an `execute`) and
    /// for one that has no entry (`whoami`).
    #[must_use]
    pub fn of_call(call: crate::boundary::HostCall) -> Option<Self> {
        use crate::boundary::HostCall;
        match call {
            HostCall::Query => Some(Self::Query),
            HostCall::Execute => Some(Self::Execute),
            HostCall::Sql | HostCall::Whoami | HostCall::Enqueue => None,
            HostCall::History => Some(Self::History),
            HostCall::TxBegin => Some(Self::Begin),
            HostCall::TxCommit => Some(Self::Commit),
            HostCall::TxRollback => Some(Self::Rollback),
            HostCall::StorageHead => Some(Self::StorageHead),
            HostCall::StorageGet => Some(Self::StorageGet),
            HostCall::StoragePut => Some(Self::StoragePut),
            HostCall::StorageDelete => Some(Self::StorageDelete),
            HostCall::StorageList => Some(Self::StorageList),
        }
    }

    /// Whether it is an operation on a Storage Resource (`storage.*`).
    #[must_use]
    pub fn is_storage(self) -> bool {
        matches!(
            self,
            Self::StorageHead
                | Self::StorageGet
                | Self::StoragePut
                | Self::StorageDelete
                | Self::StorageList
        )
    }
}

words! {
    /// Who an entry's operation acted as, as the Operation log writes it
    /// (`actor`, in the platform database's CHECK). `authz::Actor` has the
    /// first two; `platform` is the platform's own entries
    /// (`capture-check`).
    Actor {
        User => "user",
        Application => "application",
        Platform => "platform",
    }
}

sql_words!(Actor, "an actor the Operation log does not know");

impl From<authz::Actor> for Actor {
    /// Exhaustive: an actor added there does not compile until it is placed.
    fn from(actor: authz::Actor) -> Self {
        match actor {
            authz::Actor::User => Self::User,
            authz::Actor::Application => Self::Application,
        }
    }
}

words! {
    /// How an entry's operation ended, as the Operation log writes it
    /// (`outcome`, in the platform database's CHECK).
    Outcome {
        Allowed => "allowed",
        Refused => "refused",
        Failed => "failed",
        /// Written before the statement was sent and not yet completed.
        Unfinished => "unfinished",
    }
}

sql_words!(Outcome, "an outcome the Operation log does not know");

/// One entry of the Operation log as it is read: what the API answers
/// (`GET /v1/operation-log`, `GET /v1/applications/<name>/..`), what the
/// Dashboard's page and the tool's lines show, and what `vibe request`
/// and `vibe local` print. One type for the writer and every reader
/// (ADR 0029). All nineteen members are always written: a member that has
/// no value is `null`, never absent. The members are in this order on the
/// wire.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoggedEntry {
    pub id: i64,
    /// RFC 3339.
    pub time: Timestamp,
    /// `null` when no request was in flight.
    pub request: Option<String>,
    /// `null` when no request was in flight.
    pub user: Option<String>,
    /// `null` for a pull of a Resource's structure.
    pub application: Option<String>,
    /// `null` for a pull of a Resource's structure.
    pub version: Option<i32>,
    /// `null` on the Application's own database, and for a `fetch`.
    pub resource: Option<String>,
    pub actor: Actor,
    pub own_database: bool,
    pub operation: String,
    /// Without its values; `null` for a `fetch`.
    pub statement: Option<String>,
    pub outcome: Outcome,
    /// The reason of a refusal; `null` otherwise.
    pub reason: Option<String>,
    /// The SQLSTATE, the limit's name or `unavailable`, when failed.
    pub error: Option<String>,
    /// `null` unless the operation ran to its end.
    pub rows: Option<i64>,
    /// `null` unless the statement was sent.
    pub duration_ms: Option<i64>,
    /// The transaction's id, for what ran in one.
    pub transaction: Option<String>,
    /// The host an outbound call went to; `null` for any other operation.
    pub host: Option<String>,
    /// The Grant that decided: `{ "user" }`, `{ "group" }` or `{
    /// "everyone": true }`; `null` for an operation that did not come to the
    /// check of a Grant or that no Grant reached, and for every entry
    /// written before Grants named a holder. A directory Group has
    /// `display_name` beside it, its name as the platform knows it when the
    /// entry is read.
    pub through: Option<Through>,
}

/// `through` of an entry as the API answers it: who the Grant that decided
/// names, and beside a directory Group its name (null when the platform was
/// never told one). What Application code is handed has no name
/// ([`NamedView`] alone).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Through {
    #[serde(flatten)]
    pub named: NamedView<'static>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::who::present"
    )]
    pub display_name: Option<Option<std::borrow::Cow<'static, str>>>,
}

impl Through {
    /// `named` with `name` beside it when it is a directory Group.
    fn of(named: Option<NamedView<'static>>, name: Option<String>) -> Option<Self> {
        let named = named?;
        let directory =
            named.group.is_some() && named.source == Some(crate::who::Source::Directory);
        Some(Self {
            display_name: directory.then(|| name.map(std::borrow::Cow::Owned)),
            named,
        })
    }

    pub fn kind(&self) -> EntryKind {
        self.named.kind()
    }
}

fn version_of(version: Option<VersionNumber>) -> Result<i32, DbError> {
    let version = version.ok_or_else(|| DbError::unexpected("an entry of no Version"))?;
    i32::try_from(version.get()).map_err(too_large)
}

/// The whole milliseconds of `duration`, as the `duration_ms` column holds them.
fn millis_of(duration: Duration) -> Result<i64, DbError> {
    i64::try_from(duration.as_millis()).map_err(too_large)
}

fn too_large<E>(_: E) -> DbError {
    DbError::unexpected("a number too large for the Operation log")
}

/// An entry to render in the tests of the modules that show one.
#[cfg(test)]
pub(crate) mod testing {
    use super::{Actor, LoggedEntry, Outcome};
    use crate::calendar::Timestamp;

    /// A refused `query` on the Resource `orders` of Version 3 of `crm`.
    pub(crate) fn refused() -> LoggedEntry {
        LoggedEntry {
            id: 41,
            time: Timestamp::parse("2026-11-29T10:11:12.345678Z")
                .unwrap_or(Timestamp::from_unix_seconds(0)),
            request: Some("req-1".to_owned()),
            user: Some("ada".to_owned()),
            application: Some("crm".to_owned()),
            version: Some(3),
            resource: Some("orders".to_owned()),
            actor: Actor::User,
            own_database: false,
            operation: "query".to_owned(),
            statement: Some("SELECT * FROM t WHERE id = $1".to_owned()),
            outcome: Outcome::Refused,
            reason: Some("no-grant".to_owned()),
            error: None,
            rows: None,
            duration_ms: None,
            transaction: None,
            host: None,
            through: None,
        }
    }

    /// A failed `execute` on an own database, with every member that can
    /// be set, set.
    pub(crate) fn failed() -> LoggedEntry {
        LoggedEntry {
            id: 42,
            resource: None,
            actor: Actor::Application,
            own_database: true,
            operation: "execute".to_owned(),
            outcome: Outcome::Failed,
            reason: None,
            error: Some("23505".to_owned()),
            rows: Some(0),
            duration_ms: Some(7),
            transaction: Some("tx-9".to_owned()),
            ..refused()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{failed, refused};
    use super::{Actor, LoggedEntry, Outcome};
    use crate::platform_db::testing::{fresh_address, limits};
    use crate::platform_db::{Cause, DbError, PlatformDatabase, column};
    use serde_json::Value;
    use tokio_postgres::types::{FromSql, Type};

    /// A row from the real server with one text column `name` holding `word`.
    async fn row_with(word: &str) -> tokio_postgres::Row {
        let database = PlatformDatabase::connect(&fresh_address(), &limits())
            .await
            .unwrap();
        let word = word.to_owned();
        database
            .pool()
            .run(async move |client: &mut crate::platform_db::Client| {
                client
                    .query_one("SELECT $1::text AS actor, $1::text AS outcome", &[&word])
                    .await
                    .map_err(DbError::from)
            })
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_actor_and_an_outcome_read_from_a_real_row_and_an_unknown_word_is_the_error_of_its_reader()
     {
        let row = row_with("failed").await;
        assert_eq!(
            column::<Outcome>(&row, "outcome").ok(),
            Some(Outcome::Failed)
        );
        let row = row_with("application").await;
        assert_eq!(
            column::<Actor>(&row, "actor").ok(),
            Some(Actor::Application)
        );
        let row = row_with("robot").await;
        let error = column::<Actor>(&row, "actor").unwrap_err();
        assert_eq!(
            error.to_string(),
            "unexpected answer from the platform database: an actor the Operation log does not know"
        );
        assert_eq!(error.cause(), &Cause::Server(None));
        let error = column::<Outcome>(&row, "outcome").unwrap_err();
        assert_eq!(
            error.to_string(),
            "unexpected answer from the platform database: an outcome the Operation log does not know"
        );
    }

    #[test]
    fn an_entry_of_a_number_that_is_no_version_is_refused_not_rewritten() {
        assert!(super::version_of(crate::version_number::VersionNumber::new(0).ok()).is_err());
        assert_eq!(
            super::version_of(crate::version_number::VersionNumber::new(3).ok()).ok(),
            Some(3)
        );
    }

    #[test]
    fn actor_and_outcome_read_themselves_from_a_text_column() {
        for actor in [Actor::User, Actor::Application, Actor::Platform] {
            assert_eq!(
                Actor::from_sql(&Type::TEXT, actor.word().as_bytes()).ok(),
                Some(actor)
            );
        }
        for outcome in [
            Outcome::Allowed,
            Outcome::Refused,
            Outcome::Failed,
            Outcome::Unfinished,
        ] {
            assert_eq!(
                Outcome::from_sql(&Type::VARCHAR, outcome.word().as_bytes()).ok(),
                Some(outcome)
            );
        }
        assert!(Actor::from_sql(&Type::TEXT, b"robot").is_err());
        assert!(Outcome::from_sql(&Type::TEXT, b"maybe").is_err());
        assert!(!Actor::accepts(&Type::INT8));
        assert!(Outcome::accepts(&Type::TEXT));
    }

    /// The nineteen members of an entry, as the API has always named them.
    const MEMBERS: [&str; 19] = [
        "id",
        "time",
        "request",
        "user",
        "application",
        "version",
        "resource",
        "actor",
        "own_database",
        "operation",
        "statement",
        "outcome",
        "reason",
        "error",
        "rows",
        "duration_ms",
        "transaction",
        "host",
        "through",
    ];

    fn written(entry: &LoggedEntry) -> Value {
        serde_json::from_str(&serde_json::to_string(entry).unwrap_or_default())
            .unwrap_or(Value::Null)
    }

    /// An entry is written with all nineteen members, in the order the type
    /// declares them, a member that has no value as `null`, never absent.
    #[test]
    fn an_entry_has_nineteen_members_and_null_is_written() {
        let text = serde_json::to_string(&refused()).unwrap_or_default();
        let mut at = 0;
        for name in MEMBERS {
            let found = text
                .get(at..)
                .and_then(|rest| rest.find(&format!("\"{name}\":")));
            assert!(found.is_some(), "{name} is not written in order in {text}");
            at += found.unwrap_or(0);
        }
        let object = written(&refused());
        let object = object.as_object().map(|o| o.len());
        assert_eq!(object, Some(19));
        let value = written(&refused());
        for name in [
            "error",
            "rows",
            "duration_ms",
            "transaction",
            "host",
            "through",
        ] {
            assert_eq!(value.get(name), Some(&Value::Null), "{name}");
        }
        assert_eq!(value.get("reason"), Some(&Value::from("no-grant")));
        assert_eq!(value.get("version"), Some(&Value::from(3)));
        assert_eq!(value.get("own_database"), Some(&Value::Bool(false)));
        let value = written(&failed());
        for name in ["resource", "reason", "host"] {
            assert_eq!(value.get(name), Some(&Value::Null), "{name}");
        }
        assert_eq!(value.get("rows"), Some(&Value::from(0)));
        assert_eq!(value.get("duration_ms"), Some(&Value::from(7)));
    }

    #[test]
    fn an_entry_is_read_back_as_it_was_written() {
        for entry in [refused(), failed()] {
            let text = serde_json::to_string(&entry).unwrap_or_default();
            let read: Result<LoggedEntry, _> = serde_json::from_str(&text);
            assert_eq!(read.ok(), Some(entry));
        }
    }

    /// The words of the two closed sets are the words of the database's
    /// CHECKs, and the method that says one is the word serde writes.
    #[test]
    fn the_words_of_actors_and_outcomes_are_those_of_the_log() {
        for (actor, word) in [
            (Actor::User, "user"),
            (Actor::Application, "application"),
            (Actor::Platform, "platform"),
        ] {
            assert_eq!(actor.word(), word);
            assert_eq!(
                serde_json::to_string(&actor).ok(),
                Some(format!("\"{word}\""))
            );
            assert_eq!(Actor::of(word), Some(actor));
        }
        for (outcome, word) in [
            (Outcome::Allowed, "allowed"),
            (Outcome::Refused, "refused"),
            (Outcome::Failed, "failed"),
            (Outcome::Unfinished, "unfinished"),
        ] {
            assert_eq!(outcome.word(), word);
            assert_eq!(
                serde_json::to_string(&outcome).ok(),
                Some(format!("\"{word}\""))
            );
            assert_eq!(Outcome::of(word), Some(outcome));
        }
        assert_eq!(Actor::of("robot"), None);
        assert_eq!(Outcome::of("done"), None);
    }
}
