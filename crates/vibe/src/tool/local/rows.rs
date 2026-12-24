//! Test rows (blackbox/CONTRACT.md, "The local loop, kept running: Test
//! rows"): `test-rows/<resource>.sql` loaded into the stand-in of a pulled
//! Resource, `test-rows/own-database.sql` into the local own database.
//!
//! **What was loaded last** is kept in the private Postgres itself, in the
//! table [`TABLE`] of its maintenance database `postgres`, which only its
//! superuser reaches: for each target, the database it was loaded into (its
//! `oid`, so that a database made anew is told from the one before) and the
//! SHA-256 of the file loaded, or null when the target holds no file's rows
//! (emptied, or a loading that failed). Nothing of it is in the project.
//! One connection to that database serves a whole loading. A target is
//! remembered as holding no file's rows before it is emptied, so that the
//! record never says rows are there that are not.
//!
//! **Only files.** A `test-rows/<name>.sql` that is not a file (a link, a
//! folder) is `test-rows-failed`: no link is followed.
//!
//! **A stand-in.** Its tables are emptied and their sequences and
//! identities started again by the private Postgres's superuser, the role
//! that can (`TRUNCATE ... RESTART IDENTITY`): the write login gains no
//! right. Then the file's statements are run in order, in one transaction,
//! by the stand-in's write login, so that they can do what it can (insert,
//! update, delete, use the sequences) and nothing else.
//!
//! **The own database.** The file's statements are run in order in one
//! transaction of the runtime role (the role the Application's own
//! statements run as), through the executor's own pool, which attaches the
//! signed identity by the host's own means (`user_id` `test-rows`, `actor`
//! `application`, a `request` `test-rows-<uuid>`), so that the capture
//! records each row in the Change history; nothing goes through the
//! Operation gateway, so nothing is in the Operation log. When a file other
//! than the one loaded last is to be loaded into an own database that has
//! been loaded before, the own database is made anew first ([`remake`]).
//!
//! **Bounds.** A file is at most [`MAX_FILE_BYTES`]; each statement runs
//! at most [`STATEMENT_WAIT`] (a stand-in's: `statement_timeout` too; the
//! own database's: its pool's statement limit); one file's loading at most
//! [`LOAD_WAIT`]. A file is split by Postgres's own scanner, off the async
//! workers. No statement that begins, commits or ends a transaction is
//! run: the file is one transaction.

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::time::Duration;

use tokio::time::Instant;
use tokio_postgres::SimpleQueryMessage;

use super::super::Ending;
use super::super::deploy;
use super::super::project_tools::Who;
use super::super::test_users::BUILDER;
use super::super::wire::Notice;
use super::postgres::{CONNECT_WAIT, HOST};
use super::run::{
    Live, Pg, Said, migration_failed, migration_refused, migration_timed_out, off_thread,
    own_database_unavailable, read_failed,
};
use super::standins::{self, Standin};
use super::{PgFailed, database_failed};
use crate::executor::{Failure, Finish, Label, LabelActor, Level, Values};
use crate::own_db::{Migration, Problem};
use crate::platform_db::{
    Cause, Connection, DatabaseAddress, DbError, FromRow, Ident, Verbatim, sql,
};
use crate::registry::ApplicationName;
use crate::user::UserId;

/// The folder of the project's test rows.
const FOLDER: &str = "test-rows";

/// The own database's file, in [`FOLDER`].
const OWN_FILE: &str = "own-database.sql";

/// The table of what was loaded last, in the maintenance database: a macro,
/// so that the statements that name it are literals.
macro_rules! TABLE {
    () => {
        "vm_local_test_rows"
    };
}

/// The largest file loaded.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The longest one statement may take.
const STATEMENT_WAIT: Duration = Duration::from_secs(30);

/// The longest the loading of one file may take, its emptying included.
const LOAD_WAIT: Duration = Duration::from_secs(120);

/// The longest the shipping of the own database's changes is waited for
/// before it is made anew.
const SHIP_WAIT: Duration = Duration::from_secs(10);

/// What `statement`, a statement of step `step` (`what`, in words), comes
/// to: its answer, or the ending of a statement that did not end within
/// `limit`, or that failed.
async fn within<T>(
    step: &'static str,
    what: &str,
    limit: Duration,
    name: &str,
    statement: impl Future<Output = Result<T, tokio_postgres::Error>>,
) -> Result<T, Ending> {
    tokio::time::timeout(limit, statement)
        .await
        .map_err(|_| PgFailed::timed_out(step, what, limit).ending(name))?
        .map_err(|e| PgFailed::postgres(step, what, &e).ending(name))
}

/// Makes the table of what was loaded last, unless it is there, on
/// `memory` (the maintenance database, as the superuser). Step
/// `test-rows-table`.
async fn make_table(memory: &Connection, name: &str) -> Result<(), Ending> {
    const WHAT: &str = "making the table of the test rows loaded";
    const STATEMENT: &str = concat!(
        "CREATE TABLE IF NOT EXISTS ",
        TABLE!(),
        " (target text PRIMARY KEY, database oid NOT NULL, sha256 text)"
    );
    within(
        "test-rows-table",
        WHAT,
        STATEMENT_WAIT,
        name,
        memory.client().batch_execute(STATEMENT),
    )
    .await
}

/// Where test rows are loaded.
pub(super) struct Target<'a> {
    pub project: &'a Path,
    pub pg: &'a Pg,
    pub live: &'a Live,
    pub application: &'a ApplicationName,
    /// The project's migrations: an own database made anew gets them all.
    pub migrations: &'a [Migration],
    pub who: &'a Who,
}

/// A file of test rows loaded, and how many rows it changed.
pub(super) struct LoadedFile {
    pub name: String,
    pub rows: u64,
}

/// What a loading did.
pub(super) struct Loaded {
    /// The files loaded, in name order, with the rows each changed.
    pub files: Vec<LoadedFile>,
    /// When the own database was made anew: every migration, applied
    /// again.
    pub remade: Option<Vec<String>>,
}

/// A file of test rows, read.
struct RowsFile {
    /// `test-rows/<name>.sql`, as it is named in the output.
    name: String,
    text: String,
    sha256: String,
}

/// What was loaded last into a target.
struct Last {
    database: u32,
    sha256: Option<String>,
}

/// Loads the test rows that changed: each stand-in's (of `standins`), then
/// the own database's. A file for a Resource that is not pulled, or for an
/// own database the Application does not have, is a note. One connection
/// to the maintenance database serves the whole loading.
pub(super) async fn load(
    target: &Target<'_>,
    standins: &[Standin],
    kinds: &std::collections::BTreeMap<String, String>,
    said: &mut Said,
) -> Result<Loaded, Ending> {
    let name = target.who.command;
    let (pulled, stems) = {
        // Copied: the reads own their path and the Manifest's kinds on
        // their own thread; once a loading.
        let project = target.project.to_path_buf();
        let kinds = kinds.clone();
        off_thread(move || {
            (
                standins::pulled(&project, &kinds, name),
                sql_files(&project),
            )
        })
        .await
        .ok_or_else(|| read_failed(name))?
    };
    let stems =
        stems.map_err(|not_a_file| failed(&not_a_file.file, "", &not_a_file.to_string(), name))?;
    let mut known: Vec<String> = pulled
        .files
        .iter()
        .map(|f| f.resource.as_str().to_owned())
        .collect();
    known.extend(
        pulled
            .warnings
            .iter()
            .filter_map(|w| w.member::<String>("resource")),
    );
    let own_stem = OWN_FILE.trim_end_matches(".sql");
    for stem in &stems {
        if stem == own_stem {
            if !has_own_tables(target) {
                said.notes.push(
                    Notice::new(
                        "test-rows-without-own-database",
                        format!(
                            "{FOLDER}/{OWN_FILE} holds rows for the own database, and {} has no tables of its own there (the project has no migration): it is not loaded. Describe the tables in src/db/schema.ts and run vibe generate to have them, or remove the file",
                            target.application
                        ),
                    )
                    .with("file", &format!("{FOLDER}/{OWN_FILE}")),
                );
            }
        } else if !known.contains(stem) {
            said.notes.push(
                Notice::new(
                    "test-rows-without-resource",
                    format!(
                        "{FOLDER}/{stem}.sql is for a Resource named {stem}, which is not pulled: it is not loaded. Run vibe pull {stem} to have its stand-in, or remove the file"
                    ),
                )
                .with("file", &format!("{FOLDER}/{stem}.sql"))
                .with("resource", stem),
            );
        }
    }
    let memory = open(
        &target.pg.superuser("postgres"),
        "test-rows-connect",
        "connecting as its superuser to load the test rows",
        name,
    )
    .await?;
    make_table(&memory, name).await?;
    let mut loaded = Loaded {
        files: Vec::new(),
        remade: None,
    };
    for standin in standins {
        let file = read_named(target.project, &format!("{}.sql", standin.resource), name).await?;
        let oid = database_oid(&memory, &standin.database, name).await?;
        let key = format!("resource:{}", standin.resource);
        let last = last(&memory, &key, name).await?;
        let fresh = last.as_ref().map(|l| l.database) != Some(oid);
        let last_sha = last.and_then(|l| l.sha256);
        match file {
            Some(file) if fresh || last_sha.as_deref() != Some(file.sha256.as_str()) => {
                // Remembered as empty first, then emptied: whatever fails
                // after, the record never says rows are there that are not,
                // and the next run loads the file again.
                remember(&memory, &key, oid, None, name).await?;
                empty(target.pg, &standin.database, name).await?;
                let rows = load_standin(target.pg, standin, &file, name).await?;
                remember(&memory, &key, oid, Some(&file.sha256), name).await?;
                loaded.files.push(LoadedFile {
                    name: file.name,
                    rows,
                });
            }
            Some(_) => {}
            None => {
                if fresh || last_sha.is_some() {
                    remember(&memory, &key, oid, None, name).await?;
                }
                if !fresh && last_sha.is_some() {
                    empty(target.pg, &standin.database, name).await?;
                }
            }
        }
    }
    if let Some(remade) = own_rows(target, &memory, &mut loaded).await? {
        loaded.remade = Some(remade);
    }
    drop(memory);
    loaded.files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(loaded)
}

/// Whether the Application has an own database to load rows into: one it
/// made tables in. Every Application is given its own database with its
/// first Version, but one whose project has no migration has nothing of
/// its own in it, so `own-database.sql` is for an own database it does not
/// have.
fn has_own_tables(target: &Target<'_>) -> bool {
    !target.migrations.is_empty() && target.live.own.has_own_database(target.application)
}

/// The own database's test rows; the migrations applied again when it was
/// made anew.
async fn own_rows(
    target: &Target<'_>,
    memory: &Connection,
    loaded: &mut Loaded,
) -> Result<Option<Vec<String>>, Ending> {
    let name = target.who.command;
    let live = target.live;
    if !has_own_tables(target) {
        return Ok(None);
    }
    let Some(number) = application_number(live, target.application, name).await? else {
        return Ok(None);
    };
    let database = live.own.database_name(number);
    let key = format!("own:{}", target.application);
    let file = read_named(target.project, OWN_FILE, name).await?;
    let oid = database_oid(memory, &database, name).await?;
    let last = last(memory, &key, name).await?;
    let fresh = last.as_ref().map(|l| l.database) != Some(oid);
    let last_sha = last.and_then(|l| l.sha256);
    let wanted = file.as_ref().map(|f| f.sha256.as_str());
    if !fresh && last_sha.as_deref() == wanted {
        return Ok(None);
    }
    let mut remade = None;
    let mut oid = oid;
    if !fresh {
        remade = Some(remake(target, memory, number, &database).await?);
        oid = database_oid(memory, &database, name).await?;
    }
    remember(memory, &key, oid, None, name).await?;
    if let Some(file) = file {
        let rows = load_own(target, &file).await?;
        remember(memory, &key, oid, Some(&file.sha256), name).await?;
        loaded.files.push(LoadedFile {
            name: file.name,
            rows,
        });
    }
    Ok(remade)
}

/// A test-rows file that is not a file: a link, or a folder. `file` is its
/// name, or the folder's when the folder is a link.
#[derive(Debug, thiserror::Error)]
#[error(
    "it is not a file (a link, or a folder): test rows are files of the project, and a link is not followed"
)]
struct NotAFile {
    file: String,
}

/// Why a test-rows file was not read: what is said after the file's name.
#[derive(Debug, thiserror::Error)]
enum Unreadable {
    #[error("it cannot be read ({0})")]
    Io(std::io::Error),
    #[error(transparent)]
    NotAFile(#[from] NotAFile),
    #[error("it is larger than {} MiB", MAX_FILE_BYTES / (1024 * 1024))]
    TooLarge,
    #[error("it could not be read")]
    Lost,
}

/// The stems of `test-rows/*.sql`, in name order. `Err` names the first
/// that is not a file (a link, a folder; no link is followed), or the
/// folder itself when it is a link.
fn sql_files(project: &Path) -> Result<Vec<String>, NotAFile> {
    let folder = project.join(FOLDER);
    match fs::symlink_metadata(&folder) {
        Ok(meta) if meta.is_dir() => {}
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(NotAFile {
                file: FOLDER.to_owned(),
            });
        }
        _ => return Ok(Vec::new()),
    }
    let mut stems = Vec::new();
    let mut not_files = Vec::new();
    for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(stem) = file_name.strip_suffix(".sql") else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        // The entry's own type: a link is not followed.
        if entry.file_type().is_ok_and(|t| t.is_file()) {
            stems.push(stem.to_owned());
        } else {
            not_files.push(format!("{FOLDER}/{file_name}"));
        }
    }
    not_files.sort();
    if let Some(file) = not_files.into_iter().next() {
        return Err(NotAFile { file });
    }
    stems.sort();
    Ok(stems)
}

/// What `test-rows-failed` carries beside its reason and its message.
#[derive(serde::Serialize)]
struct TestRowsFailed<'a> {
    file: &'a str,
    statement: &'a str,
    error: &'a str,
}

/// `test-rows-failed` for `file`, beside `statement` (its first line) and
/// `error` (the database's message, or what is wrong).
fn failed(file: &str, statement: &str, error: &str, name: &str) -> Ending {
    let message = if statement.is_empty() {
        format!(
            "The test rows of {file} cannot be loaded: {error}. Nothing of the file was loaded. Correct it, then run {name} again"
        )
    } else {
        format!(
            "A statement of {file} failed, so nothing of the file was loaded: {error}. The statement: {statement}. Correct it (test rows can only insert, update and delete rows, as the Application could), then run {name} again"
        )
    };
    deploy::detailed_refusal(
        "test-rows-failed",
        &message,
        TestRowsFailed {
            file,
            statement,
            error,
        },
    )
}

/// `test-rows/<file>`, when it is a file (a link is not followed), read
/// off the async workers; at most [`MAX_FILE_BYTES`].
async fn read_named(project: &Path, file: &str, command: &str) -> Result<Option<RowsFile>, Ending> {
    let path = project.join(FOLDER).join(file);
    let name = format!("{FOLDER}/{file}");
    let shown = name.clone();
    let read = off_thread(move || -> Result<Option<Vec<u8>>, Unreadable> {
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Unreadable::Io(error)),
        };
        if !meta.is_file() {
            return Err(NotAFile { file: shown }.into());
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(Unreadable::TooLarge);
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .and_then(|f| {
                f.take(MAX_FILE_BYTES.saturating_add(1))
                    .read_to_end(&mut bytes)
            })
            .map_err(Unreadable::Io)?;
        if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_FILE_BYTES) {
            return Err(Unreadable::TooLarge);
        }
        Ok(Some(bytes))
    })
    .await
    .unwrap_or(Err(Unreadable::Lost));
    let bytes = match read {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(why) => return Err(failed(&name, "", &why.to_string(), command)),
    };
    let text =
        String::from_utf8(bytes).map_err(|_| failed(&name, "", "it is not UTF-8 text", command))?;
    let sha256 = crate::hex::sha256(text.as_bytes());
    Ok(Some(RowsFile { name, text, sha256 }))
}

/// A statement of a file, owned, as the scanner split it.
struct Owned {
    text: String,
    first_line: String,
    kind: StatementKind,
}

/// What a statement of a file does that the loading cares about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatementKind {
    /// It begins, commits or ends a transaction: refused.
    Transaction,
    /// It changes rows: `INSERT`, `UPDATE`, `DELETE`, `MERGE`; its count is
    /// counted.
    Counts,
    /// Any other.
    Other,
}

/// The statements of `file`, split by Postgres's scanner off the async
/// workers.
async fn split(file: &RowsFile, name: &str) -> Result<Vec<Owned>, Ending> {
    // Copied: the work moves to a blocking thread; at most 16 MiB, once a
    // loading.
    let text = file.text.clone();
    let split = off_thread(move || {
        standins::statements(&text).map(|list| {
            list.into_iter()
                .map(|statement| {
                    // Each top-level statement's node, as the parser's own
                    // `statement_types` reads them (by `NodeEnum`, not by
                    // its names for them).
                    let kinds: Vec<StatementKind> = pg_query::parse(statement.text, 0)
                        .map(|parsed| {
                            parsed
                                .protobuf
                                .stmts
                                .iter()
                                .filter_map(|raw| raw.stmt.as_ref()?.node.as_ref())
                                .map(|node| match node {
                                    pg_query::NodeEnum::TransactionStmt(_) => {
                                        StatementKind::Transaction
                                    }
                                    pg_query::NodeEnum::InsertStmt(_)
                                    | pg_query::NodeEnum::UpdateStmt(_)
                                    | pg_query::NodeEnum::DeleteStmt(_)
                                    | pg_query::NodeEnum::MergeStmt(_) => StatementKind::Counts,
                                    _ => StatementKind::Other,
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Owned {
                        text: statement.text.to_owned(),
                        first_line: statement.first_line.to_owned(),
                        kind: if kinds.contains(&StatementKind::Transaction) {
                            StatementKind::Transaction
                        } else if kinds.contains(&StatementKind::Counts) {
                            StatementKind::Counts
                        } else {
                            StatementKind::Other
                        },
                    }
                })
                .collect::<Vec<Owned>>()
        })
    })
    .await
    .flatten();
    let list = split.ok_or_else(|| {
        failed(
            &file.name,
            "",
            "Postgres's scanner cannot split it into statements",
            name,
        )
    })?;
    if let Some(statement) = list.iter().find(|s| s.kind == StatementKind::Transaction) {
        return Err(failed(
            &file.name,
            &statement.first_line,
            "a file of test rows is loaded in one transaction of its own: it may not begin, commit or end one",
            name,
        ));
    }
    Ok(list)
}

/// The `oid` of `database`. Step `test-rows-database`.
async fn database_oid(memory: &Connection, database: &str, name: &str) -> Result<u32, Ending> {
    const STEP: &str = "test-rows-database";
    const WHAT: &str = "finding the database the test rows are loaded into";
    let row = within(
        STEP,
        WHAT,
        STATEMENT_WAIT,
        name,
        memory.client().query_opt(
            "SELECT oid FROM pg_catalog.pg_database WHERE datname = $1",
            &[&database],
        ),
    )
    .await?;
    row.and_then(|row| row.try_get::<_, u32>("oid").ok())
        .ok_or_else(|| {
            PgFailed::new(STEP, WHAT, Cause::Server(None))
                .said(format!("the database {database} is not there"))
                .ending(name)
        })
}

/// A connection to `address`, at step `step` (`what`, in words).
async fn open(
    address: &DatabaseAddress,
    step: &'static str,
    what: &str,
    name: &str,
) -> Result<Connection, Ending> {
    Connection::open(&address.config(CONNECT_WAIT), CONNECT_WAIT)
        .await
        .map_err(|e| database_failed(step, what, &e, name))
}

/// What was loaded last into `key`.
async fn last(memory: &Connection, key: &str, name: &str) -> Result<Option<Last>, Ending> {
    let row = within(
        "test-rows-record",
        "reading the record of the test rows loaded",
        STATEMENT_WAIT,
        name,
        memory.client().query_opt(
            concat!(
                "SELECT database, sha256 FROM ",
                TABLE!(),
                " WHERE target = $1"
            ),
            &[&key],
        ),
    )
    .await?;
    Ok(row.and_then(|row| Last::from_row(&row).ok()))
}

impl FromRow for Last {
    type Error = tokio_postgres::Error;

    /// The columns `database` and `sha256` of the record of the test rows.
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            database: row.try_get("database")?,
            sha256: row.try_get("sha256")?,
        })
    }
}

/// Remembers that `key`'s database `oid` holds the rows of the file of
/// `sha256` (none: no file's rows).
async fn remember(
    memory: &Connection,
    key: &str,
    oid: u32,
    sha256: Option<&str>,
    name: &str,
) -> Result<(), Ending> {
    within(
        "test-rows-record",
        "writing the record of the test rows loaded",
        STATEMENT_WAIT,
        name,
        memory.client().execute(
            concat!(
                "INSERT INTO ",
                TABLE!(),
                " (target, database, sha256) VALUES ($1, $2, $3)
                 ON CONFLICT (target) DO UPDATE SET database = EXCLUDED.database, sha256 = EXCLUDED.sha256"
            ),
            &[&key, &oid, &sha256],
        ),
    )
    .await?;
    Ok(())
}

/// Empties every table of the stand-in database `database` and starts its
/// sequences and identities again, as the superuser.
async fn empty(pg: &Pg, database: &str, name: &str) -> Result<(), Ending> {
    const STEP: &str = "test-rows-empty";
    const WHAT: &str = "emptying a stand-in";
    let connection = open(&pg.superuser(database), STEP, WHAT, name).await?;
    const STATEMENT: &str = "DO $$ DECLARE t text; BEGIN
        SELECT pg_catalog.string_agg(pg_catalog.format('%I.%I', n.nspname, c.relname), ', ')
          INTO t
          FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p') AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema';
        IF t IS NOT NULL THEN
          EXECUTE 'TRUNCATE ' || t || ' RESTART IDENTITY CASCADE';
        END IF;
      END $$";
    within(
        STEP,
        WHAT,
        LOAD_WAIT,
        name,
        connection.client().batch_execute(STATEMENT),
    )
    .await
}

/// The database's own message of `error`.
fn database_message(error: &tokio_postgres::Error) -> String {
    error
        .as_db_error()
        .map_or_else(|| error.to_string(), |db| db.message().to_owned())
}

/// Runs `file`'s statements in one transaction as the stand-in's write
/// login; the rows they changed.
async fn load_standin(
    pg: &Pg,
    standin: &Standin,
    file: &RowsFile,
    name: &str,
) -> Result<u64, Ending> {
    let list = split(file, name).await?;
    let address = DatabaseAddress::new(
        HOST,
        pg.port,
        &standin.write.role,
        standin.write.secret.copy(),
        &standin.database,
    );
    let connection = open(
        &address,
        "test-rows-connect",
        "connecting as the stand-in's login that writes",
        name,
    )
    .await?;
    let client = connection.client();
    let deadline = Instant::now() + LOAD_WAIT;
    let begin = sql!(
        "BEGIN; SET LOCAL statement_timeout = {ms}",
        ms = STATEMENT_WAIT.as_millis()
    );
    tokio::time::timeout_at(deadline, client.batch_execute(begin.sql()))
        .await
        .map_err(|_| failed(&file.name, "", "the loading did not begin in time", name))?
        .map_err(|e| failed(&file.name, "", &database_message(&e), name))?;
    let mut rows: u64 = 0;
    for statement in &list {
        let ran = tokio::time::timeout_at(
            deadline,
            client.simple_query(Verbatim::as_written(&statement.text).sql()),
        )
        .await;
        let messages = match ran {
            Ok(Ok(messages)) => messages,
            Ok(Err(error)) => {
                return Err(failed(
                    &file.name,
                    &statement.first_line,
                    &database_message(&error),
                    name,
                ));
            }
            Err(_) => {
                return Err(failed(
                    &file.name,
                    &statement.first_line,
                    &format!(
                        "the loading of the file did not end within {} s",
                        LOAD_WAIT.as_secs()
                    ),
                    name,
                ));
            }
        };
        if statement.kind == StatementKind::Counts {
            for message in messages {
                if let SimpleQueryMessage::CommandComplete(count) = message {
                    rows = rows.saturating_add(count);
                }
            }
        }
    }
    tokio::time::timeout_at(deadline, client.batch_execute("COMMIT"))
        .await
        .map_err(|_| failed(&file.name, "", "the loading did not commit in time", name))?
        .map_err(|e| failed(&file.name, "", &database_message(&e), name))?;
    // The connection is dropped: a transaction left open by a failure
    // above is rolled back with it.
    drop(connection);
    Ok(rows)
}

/// The Application's number in the local platform database.
async fn application_number(
    live: &Live,
    application: &ApplicationName,
    name: &str,
) -> Result<Option<i64>, Ending> {
    live.database()
        .pool()
        .run(async |client: &mut crate::platform_db::Client| {
            client
                .query_opt(
                    "SELECT id FROM applications WHERE name = $1",
                    &[&application.as_str()],
                )
                .await
                .map_err(DbError::from)
                .map(|row| row.and_then(|row| row.try_get::<_, i64>("id").ok()))
        })
        .await
        .map_err(|e| {
            database_failed(
                "test-rows-own-database",
                "reading the Application's number",
                &e,
                name,
            )
        })
}

/// Runs `file`'s statements in one transaction of the own database's
/// runtime role, with the identity of test rows attached; the rows they
/// changed. Their changes are shipped to the Change history after.
/// The local run's own user `text` (the Builder, the test rows' loader) as a
/// User's id. Each is a constant that is one, so the refusal is not
/// expected; it is said as the tool's other failures are.
fn local_user(text: &str, name: &str) -> Result<UserId, Ending> {
    UserId::new(text).map_err(|_| {
        Ending::new(
            super::super::Exit::Failed,
            "failed",
            format!("{name}: {text:?} is not a user id. Run {name} again"),
        )
    })
}

async fn load_own(target: &Target<'_>, file: &RowsFile) -> Result<u64, Ending> {
    let name = target.who.command;
    let loader = local_user("test-rows", name)?;
    let live = target.live;
    let list = split(file, name).await?;
    const STEP: &str = "test-rows-own-database";
    const WHAT: &str = "beginning to load the own database's test rows";
    let pool = match live.own.pool_for(target.application, Level::Write).await {
        Ok(Some(pool)) => pool,
        Ok(None) => {
            return Err(PgFailed::new(STEP, WHAT, Cause::Server(None))
                .said("the local own database is not there")
                .ending(name));
        }
        Err(Problem::Unavailable { step, cause }) => {
            return Err(own_database_unavailable(step, cause, name));
        }
        Err(_) => {
            return Err(PgFailed::new(STEP, WHAT, Cause::Server(None)).ending(name));
        }
    };
    let request_id = crate::random::uuid().map_err(|why| {
        // The operating system's fault, not the database's: the ending the
        // tool's other commands make when it gave no randomness
        // (`Exit::Failed`, `failed`).
        Ending::new(
            super::super::Exit::Failed,
            "failed",
            format!("{name} could not make the label of its test rows: {why}. Run {name} again"),
        )
    })?;
    let request = format!("test-rows-{request_id}");
    let label = Label {
        user: &loader,
        application: target.application,
        request: &request,
        actor: Some(LabelActor::Application),
    };
    let deadline = Instant::now() + LOAD_WAIT;
    let mut held = pool
        .checkout_or_cause(Level::Write)
        .await
        .map_err(|cause| PgFailed::new(STEP, WHAT, cause).ending(name))?;
    held.begin_or_cause(None, label)
        .await
        .map_err(|cause| PgFailed::new(STEP, WHAT, cause).ending(name))?;
    let mut rows: u64 = 0;
    for statement in &list {
        let outcome = held
            .run(
                Verbatim::as_written(&statement.text).sql(),
                &[],
                Values::Typed,
                deadline,
            )
            .await;
        match outcome.result {
            Ok(result) => {
                if statement.kind == StatementKind::Counts {
                    rows = rows.saturating_add(result.affected.unwrap_or(0));
                }
            }
            Err(failure) => {
                let error = match failure {
                    Failure::Database { message, .. } => message,
                    Failure::Limit(limit) => format!("it passed the limit of {}", limit.word()),
                    Failure::Unavailable => "the own database could not be reached".to_owned(),
                };
                if held.is_open() {
                    held.finish(Finish::Rollback).await.ok();
                }
                return Err(failed(&file.name, &statement.first_line, &error, name));
            }
        }
    }
    match held.finish(Finish::Commit).await {
        Ok(()) => {}
        Err(Failure::Database { message, .. }) => {
            return Err(failed(&file.name, "", &message, name));
        }
        Err(_) => {
            return Err(failed(
                &file.name,
                "",
                "the own database did not commit the test rows",
                name,
            ));
        }
    }
    drop(pool);
    // Shipped now, so that the Change history has them when the command
    // (or the request) that follows reads it.
    tokio::time::timeout(SHIP_WAIT, live.own.ship_and_wait(target.application))
        .await
        .ok();
    Ok(rows)
}

/// Makes the own database anew: what it recorded shipped first, its
/// database dropped (by the superuser) and forgotten, made again from
/// nothing, its outbox's ids taken on after those already in the Change
/// history, and every migration applied again by the same code as at a
/// deploy. Answers their names.
async fn remake(
    target: &Target<'_>,
    memory: &Connection,
    number: i64,
    database: &str,
) -> Result<Vec<String>, Ending> {
    let name = target.who.command;
    let builder = local_user(BUILDER, name)?;
    let live = target.live;
    let own = &live.own;
    tokio::time::timeout(SHIP_WAIT, own.ship_and_wait(target.application))
        .await
        .ok();
    const STEP: &str = "test-rows-remake";
    own.forget(target.application).await.map_err(|e| {
        database_failed(
            STEP,
            "forgetting the own database to make it anew",
            &e,
            name,
        )
    })?;
    within(
        STEP,
        "dropping the own database to make it anew",
        LOAD_WAIT,
        name,
        memory.client().batch_execute(
            sql!(
                "DROP DATABASE IF EXISTS {database} WITH (FORCE)",
                database = Ident::quote(database)
            )
            .sql(),
        ),
    )
    .await?;
    let problem = |problem: Problem| match problem {
        Problem::MigrationTimedOut => migration_timed_out(name),
        Problem::Failed {
            migration,
            code,
            message,
        } => migration_failed(&migration, &code, &message, name),
        Problem::Refused {
            migration,
            rule,
            message,
        } => migration_refused(&migration, rule.word(), &message, name),
        Problem::Unavailable { step, cause } => own_database_unavailable(step, cause, name),
        Problem::Diverged => {
            PgFailed::new(STEP, "making the own database anew", Cause::Server(None))
                .said("the own database made anew has migrations already")
                .ending(name)
        }
        // The local run always has its own key, so neither is expected.
        Problem::NotServed | Problem::NoSecretKey => {
            PgFailed::new(STEP, "making the own database anew", Cause::Server(None)).ending(name)
        }
    };
    own.prepare(number, target.application, &builder, &[])
        .await
        .map_err(problem)?;
    let next: i64 = live
        .database()
        .pool()
        .run(async |client: &mut crate::platform_db::Client| {
            client
                .query_one(
                    "SELECT coalesce(max(id), 0) + 1 AS next FROM change_history WHERE application = $1",
                    &[&target.application.as_str()],
                )
                .await
                .and_then(|row| row.try_get("next"))
                .map_err(DbError::from)
        })
        .await
        .map_err(|e| database_failed(STEP, "reading where the Change history is", &e, name))?;
    let inside = open(
        &target.pg.superuser(database),
        STEP,
        "connecting to the own database made anew",
        name,
    )
    .await?;
    within(
        STEP,
        "readying the own database made anew",
        STATEMENT_WAIT,
        name,
        inside.client().batch_execute(
            sql!(
                "ALTER TABLE vm.outbox ALTER COLUMN id RESTART WITH {next}",
                next = next
            )
            .sql(),
        ),
    )
    .await?;
    drop(inside);
    own.prepare(number, target.application, &builder, target.migrations)
        .await
        .map_err(problem)?;
    own.ship(target.application);
    Ok(target.migrations.iter().map(|m| m.name.clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::{NotAFile, Unreadable};

    /// `test-rows-failed` is written as this literal: reason, message, then
    /// the three members.
    #[test]
    fn test_rows_failed_is_written_as_this_literal() {
        let (code, done) = super::failed("a.sql", "insert 1", "bad", "vibe dev").printed();
        assert_eq!(code, 1);
        let wire: serde_json::Value =
            serde_json::from_str(&done.json.compact()).expect("a report is JSON");
        assert_eq!(wire["error"]["reason"], "test-rows-failed");
        assert_eq!(wire["error"]["file"], "a.sql");
        assert_eq!(wire["error"]["statement"], "insert 1");
        assert_eq!(wire["error"]["error"], "bad");
        assert_eq!(wire["error"].as_object().map(|o| o.len()), Some(5));
    }

    /// The sentences are those of the HEAD closure (they returned a `String` as the error).
    #[test]
    fn a_file_that_cannot_be_read_is_told_in_the_words_it_was() {
        assert_eq!(
            Unreadable::Io(std::io::Error::other("no")).to_string(),
            "it cannot be read (no)"
        );
        let link = "it is not a file (a link, or a folder): test rows are files of the project, and a link is not followed";
        assert_eq!(
            Unreadable::from(NotAFile {
                file: "x".to_owned()
            })
            .to_string(),
            link
        );
        assert_eq!(
            NotAFile {
                file: "test-rows/a.sql".to_owned()
            }
            .to_string(),
            link
        );
        assert_eq!(Unreadable::TooLarge.to_string(), "it is larger than 16 MiB");
        assert_eq!(Unreadable::Lost.to_string(), "it could not be read");
    }
}
