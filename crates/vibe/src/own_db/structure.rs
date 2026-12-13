use std::collections::BTreeMap;

use crate::executor::Level;
use crate::open::{Member, ObjectOnly};
use sha2::{Digest, Sha256};
use tokio_postgres::types::Json;

use crate::application_name::ApplicationName;
use crate::log;
use crate::oplog::WRITE_TIMEOUT;
use crate::platform_db::{Client, Connection, DbError, FromRow, Prepared, all};

use super::known::{Known, Names};
use super::problem::{Problem, Recorded, steps};
use super::{COMPARE_EVERY, OwnDatabases, SETUP_TIMEOUT};

impl OwnDatabases {
    pub(super) async fn compare_at_use(
        &self,
        application: &ApplicationName,
        known: &Known,
        level: Level,
    ) {
        let occasion = if known.never_compared() {
            Occasion::FirstUse
        } else if level == Level::Write && known.due(COMPARE_EVERY) {
            Occasion::Write
        } else {
            return;
        };
        // Runtime operations never take a connection of the platform role.
        drop(self.compare_logged(application, known, occasion).await);
    }

    /// The read-only snapshot is over. A deployment can read the current
    /// record on this session after the comparison turn has been released.
    /// Repair and failure always leave the caller needing a new connection.
    pub(super) async fn compare_for_version(
        &self,
        application: &ApplicationName,
        known: &Known,
        names: &Names,
    ) -> Result<Connection, Problem> {
        match self
            .compare_logged(application, known, Occasion::Version)
            .await
        {
            Some(connection) if !connection.client().is_closed() => Ok(connection),
            _ => self.connect_platform(names, known).await,
        }
    }

    /// [`OwnDatabases::compare`] at `occasion`, its failure logged
    /// (`own-database-not-compared`): the operation or Version that met it
    /// goes on as it would have, and it is made again at the next occasion
    /// (a start, a Version, or a write [`COMPARE_EVERY`] later;
    /// blackbox/CONTRACT.md, "What something else changed"). Holds its
    /// caller up for at most [`SETUP_TIMEOUT`], waiting for a comparison
    /// under way or a Version being committed included. A comparison that
    /// could not be made, or not begun for that wait, still counts as tried
    /// (`mark_compared`): the operations that follow within
    /// [`COMPARE_EVERY`] are not held up again by it.
    async fn compare_logged(
        &self,
        application: &ApplicationName,
        known: &Known,
        occasion: Occasion,
    ) -> Option<Connection> {
        let compared = tokio::time::timeout(SETUP_TIMEOUT, async {
            let _turn = match occasion {
                // A write does not wait for a comparison under way (or a
                // Version being committed).
                Occasion::Write => match known.comparing.try_lock() {
                    Ok(turn) => turn,
                    Err(_) => return Ok(None),
                },
                Occasion::FirstUse | Occasion::Version => known.comparing.lock().await,
            };
            // Another operation's comparison may have been made while this
            // one waited for its turn.
            let made = match occasion {
                Occasion::FirstUse => !known.never_compared(),
                Occasion::Write => !known.due(COMPARE_EVERY),
                Occasion::Version => false,
            };
            if made {
                return Ok(None);
            }
            let compared = self.compare(application, known).await;
            known.mark_compared();
            compared
        })
        .await
        .unwrap_or_else(|_| {
            known.mark_compared();
            Err(Problem::timed_out(steps::COMPARE, SETUP_TIMEOUT))
        });
        match compared {
            Ok(connection) => connection,
            Err(problem) => {
                log::report(&OwnDatabaseNotCompared {
                    application: application.as_str(),
                    problem: problem.step(),
                });
                None
            }
        }
    }

    /// Compares the structure and the capture of `application`'s own
    /// database with what is kept in the platform database
    /// (blackbox/CONTRACT.md, "What something else changed"), its
    /// `comparing` turn held by the caller. What is kept is the state after
    /// the last Version's migrations, or the pending one if the own
    /// database's record of migrations shows that their commit was made
    /// (the program may have been stopped between that commit and keeping
    /// it). Nothing kept yet: what is found is kept. When tables differ:
    /// the capture is put back (`vm.restore_capture()`), what is then found
    /// is kept, and it is said once, in the Operation log and the program's
    /// log. All of it as the platform's role of the database.
    async fn compare(
        &self,
        application: &ApplicationName,
        known: &Known,
    ) -> Result<Option<Connection>, Problem> {
        let names = self.names(known.number)?;
        let mut connection = self.connect_platform(&names, known).await?;
        let (record, found) = read_structure(connection.client_mut()).await?;
        let expected = match self.kept(known.number).await? {
            None => {
                self.keep(known.number, &found).await?;
                return Ok(Some(connection));
            }
            Some(Kept {
                pending: Some((pending, pending_record)),
                ..
            }) if pending_record == record => {
                self.settle_pending(known.number, &record).await?;
                pending
            }
            Some(kept) => kept.tables,
        };
        let tables = differing(&expected, &found);
        if tables.is_empty() {
            return Ok(Some(connection));
        }
        let uncaptured: Vec<String> = {
            let transaction = connection
                .client_mut()
                .transaction()
                .await
                .map_err(|e| Problem::postgres(steps::CAPTURE, &e))?;
            let rows = transaction
                .query("SELECT * FROM vm.restore_capture()", &[])
                .await
                .map_err(|e| Problem::postgres(steps::CAPTURE, &e))?;
            transaction
                .commit()
                .await
                .map_err(|e| Problem::postgres(steps::CAPTURE, &e))?;
            rows.iter()
                .filter_map(|row| row.try_get::<_, String>("uncaptured").ok())
                .collect()
        };
        let (_, now) = read_structure(connection.client_mut()).await?;
        // The entry and what is kept are written together: when the entry
        // cannot be written, nothing is kept, and the next comparison finds
        // the change again against what was kept before it (the capture
        // already put back has new triggers, so the same tables still
        // differ) and says it then, once.
        self.keep_said(known.number, application, &now).await?;
        log::report(&CaptureChangedOutside {
            application: application.as_str(),
            tables,
            uncaptured,
        });
        Ok(None)
    }

    /// Keeps `structure` as what `number`'s own database (of the
    /// Application `application`) is, nothing pending, in the same
    /// statement as the Operation log's `capture-check` entry that says it
    /// was changed outside: both or neither.
    async fn keep_said(
        &self,
        number: i64,
        application: &ApplicationName,
        structure: &Structure,
    ) -> Result<(), Problem> {
        let tables = Json(structure);
        let kept = Problem::within(
            steps::CAPTURE_CHECK,
            WRITE_TIMEOUT,
            self.platform.pool().run(async |client: &mut Client| {
                client
                    .query_one(
                        "WITH entry AS (
                           INSERT INTO operation_log (application, version, actor, own_database,
                                                      operation, statement, outcome, error)
                           SELECT $2, coalesce(max(number), 0), 'platform', true,
                                  'capture-check', 'capture-check', 'failed', 'changed-outside'
                             FROM versions WHERE application_id = $1
                           RETURNING id)
                         , kept AS (
                           INSERT INTO own_database_states (application_id, tables)
                           SELECT $1, $3 FROM entry
                           ON CONFLICT (application_id) DO UPDATE
                           SET tables = excluded.tables, pending = NULL, pending_record = NULL
                           RETURNING application_id)
                         SELECT count(*) AS count FROM kept",
                        &[&number, &application.as_str(), &tables],
                    )
                    .await
                    .and_then(|row| row.try_get::<_, i64>("count"))
                    .map_err(DbError::from)
            }),
        )
        .await?
        .map_err(|e| Problem::unavailable(steps::CAPTURE_CHECK, &e))?;
        if kept == 1 {
            Ok(())
        } else {
            Err(Problem::internal(steps::CAPTURE_CHECK.said(
                "writing the capture-check entry: what is kept was not written with it",
            )))
        }
    }

    /// What is kept of `number`'s own database's structure, if anything.
    async fn kept(&self, number: i64) -> Result<Option<Kept>, Problem> {
        let row = self
            .platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT tables, pending, pending_record FROM own_database_states
                         WHERE application_id = $1",
                        &[&number],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::KEPT, &e))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let unreadable = |_| {
            Problem::internal(
                steps::KEPT.said("reading what is kept of the own database: not as written"),
            )
        };
        Ok(Some(Kept::from_row(&row).map_err(unreadable)?))
    }

    /// Keeps `structure` as what `number`'s own database is; nothing
    /// pending.
    async fn keep(&self, number: i64, structure: &Structure) -> Result<(), Problem> {
        let tables = Json(structure);
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "INSERT INTO own_database_states (application_id, tables) VALUES ($1, $2)
                         ON CONFLICT (application_id) DO UPDATE
                         SET tables = excluded.tables, pending = NULL, pending_record = NULL",
                        &[&number, &tables],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await
            .map(|_| ())
            .map_err(|e| Problem::unavailable(steps::STRUCTURE_KEEP, &e))
    }

    /// Keeps `structure` as what `number`'s own database is once the
    /// migrations being applied are committed, with `record` the digest of
    /// its record of migrations then.
    pub(super) async fn keep_pending(
        &self,
        number: i64,
        structure: &Structure,
        record: &str,
    ) -> Result<(), Problem> {
        let pending = Json(structure);
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "INSERT INTO own_database_states (application_id, tables, pending, pending_record)
                         VALUES ($1, $2, $2, $3)
                         ON CONFLICT (application_id) DO UPDATE
                         SET pending = excluded.pending, pending_record = excluded.pending_record",
                        &[&number, &pending, &record],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await
            .map(|_| ())
            .map_err(|e| Problem::unavailable(steps::STRUCTURE_KEEP, &e))
    }

    /// The migrations whose record is `record` were committed: what was
    /// pending is what the own database is.
    pub(super) async fn settle_pending(&self, number: i64, record: &str) -> Result<(), Problem> {
        let changed = self
            .platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "UPDATE own_database_states
                         SET tables = pending, pending = NULL, pending_record = NULL
                         WHERE application_id = $1 AND pending_record = $2",
                        &[&number, &record],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::STRUCTURE_KEEP, &e))?;
        if changed == 1 {
            Ok(())
        } else {
            Err(Problem::internal(steps::STRUCTURE_KEEP))
        }
    }

    /// Keeps what `number`'s own database's structure is now, read as its
    /// platform role: after it was made, or brought to form (whose capture
    /// triggers the platform itself made).
    pub(super) async fn keep_found(&self, names: &Names, known: &Known) -> Result<(), Problem> {
        let mut connection = self.connect_platform(names, known).await?;
        let (_, found) = read_structure(connection.client_mut()).await?;
        self.keep(known.number, &found).await
    }
}

/// When a comparison is made (blackbox/CONTRACT.md, "What something else
/// changed").
#[derive(Clone, Copy)]
enum Occasion {
    /// The first operation on the own database in this run.
    FirstUse,
    /// A write, [`COMPARE_EVERY`] after the last comparison.
    Write,
    /// A Version sent, before its migrations.
    Version,
}

/// The structure and the capture of an own database's tables, by
/// `"<schema>.<table>"`: a digest each (`vm.structure_state()`).
type Structure = BTreeMap<String, String>;

/// What the platform database keeps of an own database's structure.
struct Kept {
    tables: Structure,
    /// What it is once the migrations being applied are committed, and the
    /// digest of the record of migrations then.
    pending: Option<(Structure, String)>,
}

/// A structure as the platform database keeps it (a `jsonb` column): what
/// is not an object is none, an entry whose digest is not text is left out.
#[derive(serde::Deserialize)]
#[serde(from = "StoredDigests")]
struct StoredStructure(Structure);

/// What the column is read as before it is a [`StoredStructure`].
type StoredDigests = Member<ObjectOnly<BTreeMap<String, Member<String>>>>;

impl From<StoredDigests> for StoredStructure {
    /// An entry that is no text does not fail the others.
    fn from(read: Member<ObjectOnly<BTreeMap<String, Member<String>>>>) -> Self {
        Self(
            read.into_is()
                .map(|only| only.0)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(table, digest)| Some((table, digest.into_is()?)))
                .collect(),
        )
    }
}

/// The tables whose digest is not the one expected, or that are on one
/// side only.
fn differing(expected: &Structure, found: &Structure) -> Vec<String> {
    let mut tables: Vec<String> = expected
        .iter()
        .filter(|(table, digest)| found.get(*table) != Some(*digest))
        .map(|(table, _)| table.clone())
        .chain(
            found
                .keys()
                .filter(|table| !expected.contains_key(*table))
                .cloned(),
        )
        .collect();
    tables.sort();
    tables
}

/// The digest of a record of migrations: of each one's name and sha256,
/// in order.
pub(super) fn record_digest<'a>(record: impl Iterator<Item = &'a Recorded>) -> String {
    let mut digest = Sha256::new();
    for migration in record {
        digest.update(migration.name.as_bytes());
        digest.update(b"\t");
        digest.update(migration.sha256.as_bytes());
        digest.update(b"\n");
    }
    crate::hex::encode(&digest.finalize())
}

/// The own database's record of migrations (its digest) and its structure,
/// read together in one read-only snapshot.
async fn read_structure(client: &mut Client) -> Result<(String, Structure), Problem> {
    let fail = |e: tokio_postgres::Error| Problem::postgres(steps::STRUCTURE_READ, &e);
    let transaction = client
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only()
        .start()
        .await
        .map_err(fail)?;
    let record = transaction
        .query(
            "SELECT name, sha256 FROM vm.migrations ORDER BY position",
            &[],
        )
        .await
        .map_err(fail)?;
    let migrations = all::<Recorded>(&record).map_err(fail)?;
    let structure = structure_rows(&transaction).await.map_err(fail)?;
    transaction.commit().await.map_err(fail)?;
    Ok((record_digest(migrations.iter()), structure))
}

/// A row of `vm.structure_state()`: a table (`table_name`) and its `digest`.
struct TableDigest {
    table: String,
    digest: String,
}

impl FromRow for TableDigest {
    type Error = tokio_postgres::Error;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            table: row.try_get("table_name")?,
            digest: row.try_get("digest")?,
        })
    }
}

/// What is kept of an own database's structure: the columns `tables`,
/// `pending` and `pending_record`.
impl FromRow for Kept {
    type Error = tokio_postgres::Error;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, tokio_postgres::Error> {
        let Json(StoredStructure(tables)) = row.try_get("tables")?;
        let pending = row
            .try_get::<_, Option<Json<StoredStructure>>>("pending")?
            .map(|Json(StoredStructure(p))| p);
        let pending_record: Option<String> = row.try_get("pending_record")?;
        Ok(Self {
            tables,
            pending: pending.zip(pending_record),
        })
    }
}

/// `vm.structure_state()`, on whichever session.
pub(super) async fn structure_rows(
    client: &impl Prepared,
) -> Result<Structure, tokio_postgres::Error> {
    let rows = client
        .query("SELECT * FROM vm.structure_state()", &[])
        .await?;
    let mut structure = Structure::new();
    for TableDigest { table, digest } in all::<TableDigest>(&rows)? {
        structure.insert(table, digest);
    }
    Ok(structure)
}

log::record_type! {
    /// An own database's structure could not be compared with what is kept.
    OwnDatabaseNotCompared<'a> = "own-database-not-compared", Warn {
        application: &'a str,
        problem: &'a str,
    }
}

log::record_type! {
    /// Something other than the program changed an own database's tables.
    CaptureChangedOutside<'a> = "capture-changed-outside", Error {
        application: &'a str,
        tables: Vec<String>,
        uncaptured: Vec<String>,
    }
}
