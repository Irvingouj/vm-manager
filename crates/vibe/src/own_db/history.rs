//! Reading the Change history: the operation `history` (blackbox/CONTRACT.md,
//! "Reading: the operation `history`"; research part D).
//!
//! A read ships the Application's outbox first ([`super::relay`]), so that it
//! holds every change committed before it began. Then:
//!
//! 1. in the own database, as the runtime role, in a read-only transaction
//!    (the request's identity attached, as for any `query`), every name
//!    qualified and the search path the runtime role's: the table as it is now (its
//!    columns, which of them are `json` or `jsonb`, its primary key), or
//!    `42P01`; and the key, if one is given and names exactly the primary
//!    key's columns, read into those columns' types and turned back into
//!    `jsonb` under the settings the capture pins, so that it is compared
//!    as the key columns compare values (research D4);
//! 2. in the platform database: the changes of that table of the
//!    Application in flight, newest first, at most `limit`, older than
//!    `before`; with a key, that row's and every `structure` entry; with a
//!    key that is not the primary key, the `structure` entries only. What it
//!    reads of `old` and `new` is bounded by the answer's byte limit;
//! 3. in the own database again, in the same transaction: each `old` and
//!    `new` read into the table's present row type
//!    (`jsonb_populate_record`), a `json` or `jsonb` column the capture saw
//!    holding JSON `null` given as JSON `null`, each value as `query` gives
//!    a value of that column.
//!
//! The caller bounds the whole of it in time (the shipment goes on by
//! itself past that); the statements in the own database are cut at the
//! same deadline. Nothing is answered unless all of it is.

use crate::platform_db::Client;
use serde::Serialize;
use tokio::time::Instant;
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use super::OwnDatabases;
use crate::application_name::ApplicationName;
use crate::calendar::Timestamp;
use crate::executor::{
    self, Failure, Finish, GiveUp, Held, Label, Level, Limit, Param, Rows, Values,
};
use crate::log;
use crate::open::Open;
use crate::platform_db::{DbError, FromRow, Ident, Literal, Statement, column, sql};
use crate::structure::TableName;

/// The most bytes of `old` and `new` (as `jsonb` text) a read takes from
/// the platform database: an answer larger than the operation's byte
/// limit (blackbox/CONTRACT.md, "Limits": 8 MiB) is refused whole, without
/// reading the rest.
const ANSWER_BYTES: i64 = 8 * 1024 * 1024;

words! {
    /// What a change of the Change history was: the word the platform
    /// database holds in `vm.outbox.kind`, written only by the capture's
    /// triggers (`own_db_schema.sql`). A word outside these fails the read
    /// (and is logged): another one was written by a newer program.
    ChangeKind {
        Insert => "insert",
        Update => "update",
        Delete => "delete",
        Structure => "structure",
    }
}

sql_words!(
    ChangeKind,
    "a kind of change the Change history does not know"
);

/// What a `history` call asks for, its arguments read.
#[derive(Debug)]
pub struct HistoryRead {
    pub schema: String,
    pub table: String,
    /// The key's columns and values, as given.
    pub key: Option<HistoryKey>,
    pub limit: i64,
    /// Only changes with a lesser id; `i64::MAX` when not given.
    pub before: i64,
    pub values: Values,
}

/// One value of a history's `key`: null, a string, a number or a boolean,
/// written back as the same JSON. `Text` is tried first: an untagged enum
/// writes the whole value into an error for each variant that does not fit,
/// and a long string must not pay for three of those on the request's thread.
#[derive(Debug, serde::Deserialize, Serialize)]
#[serde(untagged)]
pub enum KeyValue {
    Text(String),
    Null(()),
    Bool(bool),
    Number(serde_json::Number),
}

/// A history's `key`: each key column's name and its value, in the order of
/// the names (written as one JSON object, in that order).
pub type HistoryKey = std::collections::BTreeMap<String, KeyValue>;

/// What a read answered: `{ columns, types?, changes }`, and how many
/// changes.
#[derive(Debug)]
pub struct HistoryAnswer {
    pub answer: Open,
    pub changes: u64,
}

words! {
    /// A column's type, where a read of the history cares about it: the
    /// word the statement of `table` writes for it, which is the type's
    /// qualified name, cast to in `shape_statement`.
    JsonType {
        Json => "pg_catalog.json",
        Jsonb => "pg_catalog.jsonb",
    }
}

/// The table as it is now.
struct Table {
    /// Its columns in order: name, and whether it is `json` or `jsonb`
    /// (none for any other type).
    columns: Vec<(String, Option<JsonType>)>,
    /// The names of its primary key's columns; empty when it has none.
    key: Vec<String>,
}

/// Which changes of the table a read answers.
enum Which {
    All,
    /// That row's (by its key as the capture recorded it, `jsonb` text) and
    /// every `structure` entry.
    Row(String),
    /// Only the `structure` entries: a key that is not the primary key.
    Structure,
}

/// A [`Kept`] with the size of what the changes up to it are of `old` and
/// `new` (`running`).
struct Running {
    running: i64,
    change: Kept,
}

impl FromRow for Running {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            running: column(row, "running")?,
            change: Kept::from_row(row)?,
        })
    }
}

impl FromRow for Kept {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            at: column(row, "at_text")?,
            kind: column(row, "kind")?,
            key: column(row, "key")?,
            changed: column(row, "changed")?,
            user_id: column(row, "user_id")?,
            actor: column(row, "actor")?,
            request: column(row, "request")?,
            migration: column(row, "migration")?,
            structure: column(row, "structure")?,
            old: column(row, "old_doc")?,
            new: column(row, "new_doc")?,
        })
    }
}

/// One change as the platform database holds it, for the answer.
struct Kept {
    id: String,
    at: Timestamp,
    kind: ChangeKind,
    key: Option<String>,
    changed: Option<String>,
    user_id: String,
    actor: String,
    request: Option<String>,
    migration: Option<String>,
    structure: Option<String>,
    /// `{"j": old, "z": [json-null columns]}` as text, if there is an old
    /// row; the same of `new`.
    old: Option<String>,
    new: Option<String>,
}

/// The changes of the table, newest first, with the size of what they are
/// of `old` and `new`, and that size counted from the newest: a read stops
/// taking rows once past [`ANSWER_BYTES`].
macro_rules! changes_query {
    ($filter:literal) => {
        concat!(
            "SELECT y.id::text AS id, y.at_text, y.kind, y.key::text AS key, y.changed::text AS changed,
                    y.user_id, y.actor,
                    y.request, y.migration, y.structure::text AS structure, y.old_doc, y.new_doc, y.running
               FROM (SELECT x.*, sum(x.size) OVER (ORDER BY x.id DESC) AS running
                       FROM (SELECT h.id, h.at AS at_text, h.kind, h.key, h.changed, h.user_id, h.actor, h.request,
                                    h.migration, h.structure,
                                    CASE WHEN h.old IS NULL THEN NULL ELSE jsonb_build_object(
                                        'j', h.old, 'z', coalesce(h.json_nulls -> 'old', '[]'::jsonb))::text END AS old_doc,
                                    CASE WHEN h.new IS NULL THEN NULL ELSE jsonb_build_object(
                                        'j', h.new, 'z', coalesce(h.json_nulls -> 'new', '[]'::jsonb))::text END AS new_doc,
                                    coalesce(octet_length(h.old::text), 0)
                                      + coalesce(octet_length(h.new::text), 0) AS size
                               FROM ",
            $filter,
            " ) x) y
              WHERE y.running - y.size <= $6
              ORDER BY y.id DESC"
        )
    };
}

/// Every change of the table.
const ALL: &str = changes_query!(
    "(SELECT * FROM change_history
       WHERE application = $1 AND schema_name = $2 AND table_name = $3 AND id < $4
       ORDER BY id DESC LIMIT $5) h WHERE $7::text IS NULL"
);

/// A row's changes and the `structure` entries.
const ROW: &str = changes_query!(
    "(SELECT * FROM (
        (SELECT * FROM change_history
          WHERE application = $1 AND schema_name = $2 AND table_name = $3 AND id < $4
            AND jsonb_hash_extended(key, 0) = jsonb_hash_extended($7::text::jsonb, 0)
            AND key = $7::text::jsonb
          ORDER BY id DESC LIMIT $5)
        UNION ALL
        (SELECT * FROM change_history
          WHERE application = $1 AND schema_name = $2 AND table_name = $3 AND id < $4
            AND kind = 'structure'
          ORDER BY id DESC LIMIT $5)) u
       ORDER BY id DESC LIMIT $5) h"
);

/// Only the `structure` entries.
const STRUCTURE: &str = changes_query!(
    "(SELECT * FROM change_history
       WHERE application = $1 AND schema_name = $2 AND table_name = $3 AND id < $4
         AND kind = 'structure'
       ORDER BY id DESC LIMIT $5) h WHERE $7::text IS NULL"
);

/// The settings the capture pins (crate::own_db's `own_db_schema.sql`,
/// `vm.capture()`), under which a key is turned back into `jsonb`.
const CAPTURE_SETTINGS: [Setting<'static>; 5] = [
    Setting::new("TimeZone", "UTC"),
    Setting::new("extra_float_digits", "1"),
    Setting::new("IntervalStyle", "postgres"),
    Setting::new("DateStyle", "ISO, YMD"),
    Setting::new("bytea_output", "hex"),
];

/// A setting of the session and the value it is set to.
#[derive(Clone, Copy)]
struct Setting<'a> {
    name: &'a str,
    value: &'a str,
}

impl<'a> Setting<'a> {
    const fn new(name: &'a str, value: &'a str) -> Self {
        Self { name, value }
    }
}

impl OwnDatabases {
    /// Waits, by `deadline` and unless `stop` gives it up, until what
    /// `application` committed before now is in its Change history (a
    /// shipment asked for): before a read of the history. `Unavailable`
    /// when the shipment failed or there is no own database. The read holds
    /// no place of the operations while it waits (blackbox/CONTRACT.md, "A
    /// read of `history` that waits for a shipment holds no place while it
    /// waits"): the caller asks for its place after this.
    pub async fn wait_for_shipment(
        &self,
        application: &ApplicationName,
        deadline: Instant,
        stop: &impl GiveUp,
    ) -> Result<std::sync::Arc<executor::Pool>, Failure> {
        // Resolve an own database first, including one discovered at use.
        // No connection is checked out until the query has both places.
        let pool = bounded(deadline, stop, self.pool(application, Level::Read))
            .await?
            .ok_or(Failure::Unavailable)?;
        if bounded(deadline, stop, self.ship_and_wait(application)).await? {
            Ok(pool)
        } else {
            Err(Failure::Unavailable)
        }
    }

    /// Reads the history of `read`'s table of `application`'s own database
    /// (whose runtime pool is `pool`), labelled `label`, all of it by
    /// `deadline`, once [`OwnDatabases::wait_for_shipment`] has answered;
    /// see the module's comment.
    pub async fn read_history(
        &self,
        application: &ApplicationName,
        pool: &executor::Pool,
        read: &HistoryRead,
        label: Label<'_>,
        deadline: Instant,
        stop: &impl GiveUp,
    ) -> Result<HistoryAnswer, Failure> {
        let mut held = bounded(deadline, stop, pool.checkout(Level::Read)).await??;
        bounded(deadline, stop, held.begin(None, label)).await??;
        let read_whole = self
            .read_in(application, &mut held, read, deadline, stop)
            .await;
        // Read-only: nothing to keep. A connection a limit already ended is
        // given up either way.
        held.finish(Finish::Rollback).await.ok();
        read_whole
    }

    async fn read_in(
        &self,
        application: &ApplicationName,
        held: &mut Held<'_>,
        read: &HistoryRead,
        deadline: Instant,
        stop: &impl GiveUp,
    ) -> Result<HistoryAnswer, Failure> {
        // The search path is the runtime role's, as for any `query`: the
        // Application's code this runs (a domain's check, a type's input)
        // finds its own objects by it. Every name these statements use is
        // qualified, and none of them runs with more than the runtime
        // role's rights.
        let table = describe(held, read, deadline, stop).await?;
        let relation = sql!(
            "{schema}.{table}",
            schema = Ident::quote(&read.schema),
            table = Ident::quote(&read.table)
        );
        let which = match &read.key {
            None => Which::All,
            Some(key) => {
                let names_the_key = !table.key.is_empty()
                    && key.len() == table.key.len()
                    && table.key.iter().all(|c| key.contains_key(c));
                if names_the_key {
                    Which::Row(as_captured(held, &relation, &table, key, deadline, stop).await?)
                } else {
                    Which::Structure
                }
            }
        };
        let kept = bounded(deadline, stop, self.changes(application, read, &which))
            .await?
            .map_err(|_| {
                // Never the row's data: the table's name, and the column.
                log::report(&HistoryNotRead {
                    application: application.as_str(),
                    table: Some(&read.table),
                    problem: "the changes of the table could not be read from the platform database: an error of the database, or a word in its column `kind` that this program does not know",
                });
                Failure::Unavailable
            })?
            .ok_or(Failure::Limit(Limit::Bytes))?;
        // The rows of the changes, `old` and `new` in turn, as one JSON
        // array: the text the platform database gave, put together once
        // (copied: it is sent on as one parameter).
        let mut docs = String::with_capacity(
            kept.iter()
                .map(|k| {
                    k.old
                        .as_ref()
                        .map_or(0, String::len)
                        .saturating_add(k.new.as_ref().map_or(0, String::len))
                        .saturating_add(2)
                })
                .sum::<usize>()
                .saturating_add(2),
        );
        docs.push('[');
        for doc in kept.iter().flat_map(|k| [&k.old, &k.new]).flatten() {
            if docs.len() > 1 {
                docs.push(',');
            }
            docs.push_str(doc);
        }
        docs.push(']');
        let shaped = run(
            held,
            &shape_statement(&relation, &table),
            vec![Param::Text(docs)],
            read.values,
            deadline,
            stop,
        )
        .await?;
        let count = kept.len();
        let answered = answer(application, kept, shaped, read.values).ok_or_else(|| {
            // Never a row's values left out: the read fails whole.
            log::report(&HistoryNotRead {
                application: application.as_str(),
                table: None,
                problem: "the own database gave back another number of rows than the changes hold",
            });
            Failure::Unavailable
        })?;
        Ok(HistoryAnswer::of(answered, count))
    }

    /// The changes from the platform database, newest first; `None` when
    /// what they are of `old` and `new` passes the answer's byte limit.
    async fn changes(
        &self,
        application: &ApplicationName,
        read: &HistoryRead,
        which: &Which,
    ) -> Result<Option<Vec<Kept>>, DbError> {
        let (sql, key): (&'static str, Option<&str>) = match which {
            Which::All => (ALL, None),
            Which::Row(key) => (ROW, Some(key.as_str())),
            Which::Structure => (STRUCTURE, None),
        };
        let rows = self
            .platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        sql,
                        &[
                            &application.as_str(),
                            &read.schema,
                            &read.table,
                            &read.before,
                            &read.limit,
                            &ANSWER_BYTES,
                            &key,
                        ],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let mut kept = Vec::with_capacity(rows.len());
        for row in &rows {
            let Running { running, change } = Running::from_row(row)?;
            if running > ANSWER_BYTES {
                return Ok(None);
            }
            kept.push(change);
        }
        Ok(Some(kept))
    }
}

/// One statement in the read's transaction, cut at `deadline`, given up
/// (cancelled by the executor, the read answered `unavailable`) when `stop`
/// says so: its request ended.
async fn run(
    held: &mut Held<'_>,
    sql: &Statement,
    params: Vec<Param>,
    values: Values,
    deadline: Instant,
    stop: &impl GiveUp,
) -> Result<Rows, Failure> {
    // A history's rows are bounded by the read's own limits ("Reading: the
    // operation `history`"), not counted among the results held.
    held.run_until(sql.sql(), &params, values, deadline, None, stop)
        .await
        .map_err(|_| Failure::Unavailable)?
        .result
}

/// `work`, cut at `deadline` (`time`), given up when `stop` says so
/// (`unavailable`: its caller sees that the request is over).
async fn bounded<T>(
    deadline: Instant,
    stop: &impl GiveUp,
    work: impl Future<Output = T>,
) -> Result<T, Failure> {
    tokio::select! {
        biased;
        _ = stop.given_up() => Err(Failure::Unavailable),
        done = tokio::time::timeout_at(deadline, work) => {
            done.map_err(|_| Failure::Limit(Limit::Time))
        }
    }
}

/// The table `read` names as it is now, or `42P01` when there is no table
/// of that name. The zero-based positions after the key in `indkey`
/// describe INCLUDE columns, which cannot be supplied as a history key.
async fn describe(
    held: &mut Held<'_>,
    read: &HistoryRead,
    deadline: Instant,
    stop: &impl GiveUp,
) -> Result<Table, Failure> {
    let rows = run(
        held,
        &Statement::fixed(
            "SELECT (c.oid IS NOT NULL)::text, a.attname::text,
                CASE a.atttypid WHEN 'pg_catalog.json'::pg_catalog.regtype THEN 'pg_catalog.json'
                                WHEN 'pg_catalog.jsonb'::pg_catalog.regtype THEN 'pg_catalog.jsonb' END,
                coalesce(pg_catalog.array_position(i.indkey::pg_catalog.int2[], a.attnum)
                         < i.indnkeyatts, false)::text
           FROM (SELECT pg_catalog.to_regclass(pg_catalog.format('%I.%I', $1::pg_catalog.text,
                                                                 $2::pg_catalog.text)) AS oid) t
           LEFT JOIN pg_catalog.pg_class c ON c.oid = t.oid AND c.relkind IN ('r', 'p')
           LEFT JOIN pg_catalog.pg_attribute a
                  ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
           LEFT JOIN pg_catalog.pg_index i ON i.indrelid = c.oid AND i.indisprimary
          ORDER BY a.attnum",
        ),
        // Copied: the parameters are the statement's own.
        vec![
            Param::Text(read.schema.clone()),
            Param::Text(read.table.clone()),
        ],
        Values::Text,
        deadline,
        stop,
    )
    .await?;
    let exists = rows.first_text(0).is_some_and(|e| e == "true");
    if !exists {
        return Err(Failure::Database {
            code: "42P01".to_owned(),
            message: format!(
                "relation {}.{} does not exist",
                Ident::quote(&read.schema),
                Ident::quote(&read.table)
            ),
        });
    }
    let mut table = Table {
        columns: Vec::with_capacity(rows.rows.len()),
        key: Vec::new(),
    };
    for row in 0..rows.rows.len() {
        let Some(name) = rows.text_at(row, 1) else {
            continue;
        };
        let json = rows.text_at(row, 2).as_deref().and_then(JsonType::of);
        if rows.text_at(row, 3).is_some_and(|k| k == "true") {
            table.key.push(name.clone());
        }
        table.columns.push((name, json));
    }
    Ok(table)
}

/// The key as the capture recorded it: the given values read into the key
/// columns' types (`jsonb_populate_record` of the table's row type), and
/// turned back into `jsonb` (`jsonb_build_object` of each column, as
/// `to_jsonb` of the row gives it) under the settings the capture pins,
/// which are put back as they were afterwards. A value a column's type
/// refuses fails the read with that SQLSTATE.
async fn as_captured(
    held: &mut Held<'_>,
    relation: &Statement,
    table: &Table,
    key: &HistoryKey,
    deadline: Instant,
    stop: &impl GiveUp,
) -> Result<String, Failure> {
    let current = Statement::join(
        ", ",
        CAPTURE_SETTINGS.iter().map(|setting| {
            sql!(
                "pg_catalog.current_setting({name})",
                name = Literal::quote(setting.name)
            )
        }),
    );
    let saved = run(
        held,
        &sql!("SELECT {current}", current = current),
        Vec::new(),
        Values::Text,
        deadline,
        stop,
    )
    .await?;
    let saved: Vec<String> = saved.first_texts();
    let set = |values: &mut dyn Iterator<Item = Setting<'_>>| {
        let each = Statement::join(
            ", ",
            values.map(|setting| {
                sql!(
                    "pg_catalog.set_config({name}, {value}, true)",
                    name = Literal::quote(setting.name),
                    value = Literal::quote(setting.value)
                )
            }),
        );
        sql!("SELECT {each}", each = each)
    };
    let pin = set(&mut CAPTURE_SETTINGS.iter().copied());
    run(held, &pin, Vec::new(), Values::Text, deadline, stop).await?;
    let built = Statement::join(
        ", ",
        table.columns.iter().filter_map(|(c, json)| {
            if !key.contains_key(c) {
                return None;
            }
            let name = Literal::quote(c);
            // Drizzle sends JSON as driver text. populate_record would keep
            // that text as a JSON string. Parse it once, including the quotes
            // of a JSON string and the literal null of a JSON null.
            Some(match json {
                Some(kind) => sql!(
                    "{name}, ($1::pg_catalog.jsonb OPERATOR(pg_catalog.->>) {name})::{kind}",
                    name = name,
                    kind = kind.word()
                ),
                None => sql!(
                    "{name}, vm_r.{column}",
                    name = name,
                    column = Ident::quote(c)
                ),
            })
        }),
    );
    let key_text = serde_json::to_string(key).map_err(|_| Failure::Unavailable)?;
    let captured = run(
        held,
        &sql!(
            "SELECT pg_catalog.jsonb_build_object({built})::pg_catalog.text
               FROM pg_catalog.jsonb_populate_record(NULL::{relation}, $1::pg_catalog.jsonb) AS vm_r",
            built = built,
            relation = relation
        ),
        vec![Param::Text(key_text)],
        Values::Text,
        deadline,
        stop,
    )
    .await?;
    if saved.len() == CAPTURE_SETTINGS.len() {
        let back = set(&mut CAPTURE_SETTINGS
            .iter()
            .zip(&saved)
            .map(|(setting, value)| Setting::new(setting.name, value.as_str())));
        run(held, &back, Vec::new(), Values::Text, deadline, stop).await?;
    }
    captured.first_text(0).ok_or(Failure::Unavailable)
}

/// A row of [`recorded`]'s statement, as the JSON object the tool shows.
#[derive(Debug, Serialize)]
pub struct RecordedChange {
    pub actor: Option<String>,
    pub at: Option<Timestamp>,
    pub changed: Open,
    pub id: Option<String>,
    pub key: Open,
    pub kind: Option<ChangeKind>,
    pub migration: Option<String>,
    pub new: Open,
    pub old: Open,
    pub request: Option<String>,
    pub schema: Option<String>,
    pub structure: Open,
    pub table: Option<String>,
    pub user_id: Option<String>,
}

impl FromRow for RecordedChange {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        // A column that is NULL is JSON `null`, whatever its type.
        let json = |read: Option<Json<Open>>| read.map(|Json(open)| open).unwrap_or_default();
        Ok(Self {
            actor: column(row, "actor")?,
            at: column(row, "at")?,
            changed: json(column(row, "changed")?),
            id: column(row, "id")?,
            key: json(column(row, "key")?),
            kind: column(row, "kind")?,
            migration: column(row, "migration")?,
            new: json(column(row, "new")?),
            old: json(column(row, "old")?),
            request: column(row, "request")?,
            schema: column(row, "schema_name")?,
            structure: json(column(row, "structure")?),
            table: column(row, "table_name")?,
            user_id: column(row, "user_id")?,
        })
    }
}

/// The statement that reads `$1`, an array of `{"j": row, "z": [json-null
/// columns]}`, into the table's present row type, one row each, in order.
fn shape_statement(relation: &Statement, table: &Table) -> Statement {
    let columns = Statement::join(
        ", ",
        table.columns.iter().map(|(name, json)| {
            let column = Ident::quote(name);
            match json {
                None => sql!("vm_r.{column}", column = column),
                Some(kind) => sql!(
                    "CASE WHEN (vm_u.e OPERATOR(pg_catalog.->) 'z') OPERATOR(pg_catalog.?) {name} \
                     THEN 'null'::{kind} ELSE vm_r.{column} END AS {column}",
                    name = Literal::quote(name),
                    kind = kind.word(),
                    column = column,
                ),
            }
        }),
    );
    sql!(
        "SELECT {columns}
           FROM pg_catalog.jsonb_array_elements($1::pg_catalog.jsonb) WITH ORDINALITY AS vm_u(e, n)
          CROSS JOIN LATERAL pg_catalog.jsonb_populate_record(
                NULL::{relation}, vm_u.e OPERATOR(pg_catalog.->) 'j') AS vm_r
          ORDER BY vm_u.n",
        columns = columns,
        relation = relation
    )
}

/// The answer, from the changes kept and their rows shaped (in the order
/// of the changes, `old` before `new`); `None` unless there is exactly one
/// shaped row for each `old` and `new` there is.
fn answer(
    application: &ApplicationName,
    kept: Vec<Kept>,
    shaped: Rows,
    values: Values,
) -> Option<Open> {
    let mut rows = shaped.rows.into_iter();
    let count = kept.len();
    let parse = |text: Option<String>| {
        text.and_then(|t| Open::read_str(&t).ok())
            .unwrap_or_default()
    };
    let mut changes = Vec::with_capacity(count);
    for k in kept {
        let old = match k.old {
            Some(_) => rows.next()?,
            None => Open::default(),
        };
        let new = match k.new {
            Some(_) => rows.next()?,
            None => Open::default(),
        };
        changes.push(ChangeView {
            actor: k.actor,
            application: application.as_str(),
            at: k.at,
            changed: parse(k.changed),
            id: k.id,
            key: parse(k.key),
            kind: k.kind,
            migration: k.migration,
            new,
            old,
            request: k.request,
            structure: parse(k.structure),
            user_id: k.user_id,
        });
    }
    if rows.next().is_some() {
        return None;
    }
    let view = ChangesView {
        changes,
        columns: shaped.columns,
        types: (values == Values::Text).then_some(shaped.types),
    };
    Open::from_typed(&view).ok()
}

/// What a `history` call answers: `{ changes, columns, types? }`.
#[derive(Serialize)]
struct ChangesView<'a> {
    changes: Vec<ChangeView<'a>>,
    columns: Vec<String>,
    /// The column types' OIDs, when the values are text.
    #[serde(skip_serializing_if = "Option::is_none")]
    types: Option<Vec<u32>>,
}

/// One change of the answer; `old`, `new` and the JSON columns are `null`
/// when there is none.
#[derive(Serialize)]
struct ChangeView<'a> {
    actor: String,
    application: &'a str,
    at: Timestamp,
    changed: Open,
    id: String,
    key: Open,
    kind: ChangeKind,
    migration: Option<String>,
    new: Open,
    old: Open,
    request: Option<String>,
    structure: Open,
    user_id: String,
}

impl HistoryAnswer {
    fn of(answer: Open, changes: usize) -> Self {
        Self {
            answer,
            changes: u64::try_from(changes).unwrap_or(u64::MAX),
        }
    }
}

/// The newest `limit` changes of the Change history, newest first, of every
/// Application and table, or of the table `table`: each
/// as it is recorded, `old` and `new` the rows by column name, `id` as
/// text. For the local run's `vibe local change-history`, which reads the
/// private platform database whole.
pub async fn recorded(
    platform: &crate::platform_db::PlatformDatabase,
    table: Option<&TableName>,
    limit: u16,
) -> Result<Vec<RecordedChange>, DbError> {
    let limit = i64::from(limit);
    let schema = table.map(|t| t.schema.as_str());
    let name = table.map(|t| t.name.as_str());
    let rows = platform
        .pool()
        .run(async |client: &mut Client| {
            client
                .query(
                    "SELECT id::text AS id, at, schema_name, table_name, kind, key, old, new, changed, user_id,
                           actor, request, migration, structure
                         FROM change_history
                         WHERE ($1::text IS NULL OR (schema_name = $1 AND table_name = $2))
                         ORDER BY change_history.at DESC, change_history.id DESC
                         LIMIT $3",
                    &[&schema, &name, &limit],
                )
                .await
                .map_err(DbError::from)
        })
        .await?;
    let mut changes = Vec::with_capacity(rows.len());
    for row in &rows {
        changes.push(RecordedChange::from_row(row)?);
    }
    Ok(changes)
}

log::record_type! {
    /// A change history could not be read whole.
    HistoryNotRead<'a> = "history-not-read", Warn {
        application: &'a str,
        /// The table, when the read of its changes is what failed.
        #[serde(skip_serializing_if = "Option::is_none")]
        table: Option<&'a str>,
        problem: &'a str
    }
}

/// What `sdk/wire-samples.json` holds of `history` (test only): one answer
/// asked with `values: "text"`, made by [`answer`] from changes of every
/// kind and of every change of structure there is, for the SDK's reader of
/// the history to read.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use serde_json::Value;

    pub(crate) fn samples() -> Vec<Open> {
        let kept = |id: &str, kind: ChangeKind, actor: &str| Kept {
            id: id.to_owned(),
            at: Timestamp::test("2026-11-29T10:00:00.000000Z"),
            kind,
            key: Some(r#"{"id": 1}"#.to_owned()),
            changed: None,
            user_id: "u-1".to_owned(),
            actor: actor.to_owned(),
            request: Some("req-1".to_owned()),
            migration: None,
            structure: None,
            old: None,
            new: None,
        };
        let row = |cells: [&str; 2]| {
            Value::Array(
                cells
                    .iter()
                    .map(|c| Value::String((*c).to_owned()))
                    .collect(),
            )
        };
        let mut changes = Vec::new();
        let mut shaped = Vec::new();
        let mut insert = kept("9", ChangeKind::Insert, "user");
        insert.new = Some("{}".to_owned());
        shaped.push(row(["1", "a"]));
        changes.push(insert);
        let mut update = kept("8", ChangeKind::Update, "application");
        update.old = Some("{}".to_owned());
        update.new = Some("{}".to_owned());
        update.changed = Some(r#"["name"]"#.to_owned());
        shaped.push(row(["1", "a"]));
        shaped.push(row(["1", "b"]));
        changes.push(update);
        let mut delete = kept("7", ChangeKind::Delete, "user");
        delete.old = Some("{}".to_owned());
        shaped.push(row(["1", "b"]));
        changes.push(delete);
        for (i, structure) in [
        r#"{"change":"column-type","column":"name","from":"text","to":"integer"}"#,
        r#"{"change":"column-dropped","column":"name"}"#,
        r#"{"change":"table-dropped"}"#,
        r#"{"change":"table-replaced"}"#,
        r#"{"change":"table-rewritten"}"#,
        r#"{"change":"enum-value-renamed","type":"mood","from":"ok","to":"fine","columns":["mood"]}"#,
        r#"{"change":"partition-attached","partition":"t_2026"}"#,
        r#"{"change":"partition-detached","partition":"t_2025"}"#,
    ]
    .iter()
    .enumerate()
    {
        let mut change = kept(&format!("{}", 6 - i.min(5)), ChangeKind::Structure, "migration");
        change.key = None;
        change.request = None;
        change.migration = Some("0001".to_owned());
        change.structure = Some((*structure).to_owned());
        changes.push(change);
    }
        let shaped = Rows {
            columns: vec!["id".to_owned(), "name".to_owned()],
            types: vec![23, 25],
            rows: shaped.into_iter().map(Open::from).collect(),
            affected: None,
        };
        answer(
            &ApplicationName::new("tickets").expect("a name"),
            changes,
            shaped,
            Values::Text,
        )
        .into_iter()
        .collect()
    }
}
