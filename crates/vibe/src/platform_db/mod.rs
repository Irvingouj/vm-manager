//! The platform database: where the program keeps everything it must
//! remember (ADR 0015), on the Postgres `VIBE_DATABASE_URL` names.
//!
//! Interface:
//!
//! - [`DatabaseAddress`]: `VIBE_DATABASE_URL` read, a type that never prints
//!   its password.
//! - [`PlatformDatabase::open`]: at start, connects (creating the database
//!   if it does not exist), brings its structure up to date ([`steps`]), and
//!   answers a pool, or a message naming the problem. Before anything is
//!   written to the server, its version is looked at: a Postgres whose
//!   major version is not [`POSTGRES_MAJOR`] is refused.
//! - [`Pool::run`]: one operation on one connection, within time limits.
//!   The modules that own tables (the Application registry, later Resources,
//!   Grants, the Operation log) write their own queries against it.
//! - [`DbError`]: what went wrong, with nothing secret in it.

mod address;
mod pool;
pub mod steps;

use std::time::Duration;

use tokio_postgres::error::SqlState;
use tokio_postgres::types::FromSql;
use tokio_postgres::{Client, Row};

pub use address::{AddressProblem, DatabaseAddress, FORM, Password, VARIABLE};
pub(crate) use pool::Connection;
pub use pool::{Pool, PoolLimits};

use crate::log;

/// The one major version of Postgres the platform runs on
/// (blackbox/CONTRACT.md, "One Postgres version").
pub const POSTGRES_MAJOR: u32 = 18;

/// `created_at` and the like as RFC 3339 in UTC, with microseconds, for
/// the tables' queries.
macro_rules! rfc3339 {
    ($column:literal) => {
        concat!(
            "to_char(",
            $column,
            " AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
        )
    };
}
pub(crate) use rfc3339;

/// Why a step on Postgres failed, as a value kept from where the failure
/// was seen (not read back out of a message).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// A time limit of the program's own passed: the whole time the step
    /// was given.
    TimedOut(Duration),
    /// The connection could not be opened, or was lost.
    Connection,
    /// The server answered with an error: its SQLSTATE, or `None` for an
    /// answer the program did not expect.
    Server(Option<SqlState>),
    /// The server (or the program that makes it) did not start, or ended.
    Ended,
    /// Something the program had to send could not be written as JSON (it
    /// holds text only, so not expected): nothing was sent.
    Unwritten,
}

impl Cause {
    /// Its fixed name: `timed-out`, `connection`, `server` or `ended`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::TimedOut(_) => "timed-out",
            Self::Connection => "connection",
            Self::Server(_) => "server",
            Self::Ended => "ended",
            Self::Unwritten => "unwritten",
        }
    }

    /// The limit that passed, with [`Cause::TimedOut`] only.
    pub fn limit(&self) -> Option<Duration> {
        match self {
            Self::TimedOut(limit) => Some(*limit),
            _ => None,
        }
    }

    /// The server's SQLSTATE, with [`Cause::Server`] only.
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::Server(Some(code)) => Some(code.code()),
            _ => None,
        }
    }

    /// The cause of `error`: the server's answer when it is one; a lost or
    /// refused connection when the error is about the connection (it was
    /// closed, or its socket failed); else an answer the program did not
    /// expect (a row of another form, a parameter it could not send).
    pub fn of(error: &tokio_postgres::Error) -> Self {
        if let Some(db) = error.as_db_error() {
            return Self::Server(Some(db.code().clone()));
        }
        let socket = std::error::Error::source(error)
            .is_some_and(|source| source.downcast_ref::<std::io::Error>().is_some());
        if error.is_closed() || socket {
            Self::Connection
        } else {
            Self::Server(None)
        }
    }
}

/// A whole number of seconds as a number, else with its fraction: `5`,
/// `2.5`.
pub fn seconds_text(limit: Duration) -> String {
    if limit.subsec_nanos() == 0 {
        limit.as_secs().to_string()
    } else {
        let text = format!("{:.3}", limit.as_secs_f64());
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// What went wrong talking to Postgres. Its text comes from Postgres's
/// own message or from this program; it never holds the password.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct DbError {
    cause: Cause,
    message: String,
}

impl DbError {
    pub fn timed_out(what: &str, limit: Duration) -> Self {
        Self {
            cause: Cause::TimedOut(limit),
            message: format!("{what} did not end within {} s", seconds_text(limit)),
        }
    }

    pub fn closed() -> Self {
        Self {
            cause: Cause::Connection,
            message: "the pool is closed".into(),
        }
    }

    /// A malformed or unexpected answer from the database.
    pub fn unexpected(what: &str) -> Self {
        Self {
            cause: Cause::Server(None),
            message: format!("unexpected answer from the platform database: {what}"),
        }
    }

    #[must_use]
    pub fn context(mut self, context: &str) -> Self {
        self.message = format!("{context}: {}", self.message);
        self
    }

    pub fn code(&self) -> Option<&SqlState> {
        match &self.cause {
            Cause::Server(code) => code.as_ref(),
            _ => None,
        }
    }

    pub fn is_timeout(&self) -> bool {
        matches!(self.cause, Cause::TimedOut(_))
    }

    /// Why it went wrong, as a value.
    pub fn cause(&self) -> &Cause {
        &self.cause
    }
}

/// Postgres's error, kept as its cause and its message.
impl From<tokio_postgres::Error> for DbError {
    fn from(error: tokio_postgres::Error) -> Self {
        let cause = Cause::of(&error);
        // A column a `FromSql` of ours refused (an enum reading itself): the
        // message is the one its reader made, not tokio-postgres's wrapping.
        if let Some(inner) =
            std::error::Error::source(&error).and_then(|source| source.downcast_ref::<Self>())
        {
            return Self {
                cause: inner.cause.clone(),
                message: inner.message.clone(),
            };
        }
        // A word outside a stored set of words (`words::Stored`).
        if let Some(word) = std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<crate::words::UnknownWord>())
        {
            return Self::unexpected(word.0);
        }
        match error.as_db_error() {
            Some(db) => Self {
                cause,
                message: format!("{}: {} ({})", db.severity(), db.message(), db.code().code()),
            },
            None => Self {
                cause,
                message: error.to_string(),
            },
        }
    }
}

/// Why the platform database (or the parts on it) could not be opened: a
/// message for the operator, and its cause when it is Postgres's (`None`:
/// something else of the program's, the platform database's structure
/// written by a newer program, the engine threads).
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct OpenError {
    pub cause: Option<Cause>,
    pub message: String,
    /// The server's version as it gives it, when the server is not a
    /// Postgres [`POSTGRES_MAJOR`] (then nothing was written to it).
    pub unsupported_version: Option<String>,
}

impl OpenError {
    pub fn new(cause: Option<Cause>, message: String) -> Self {
        Self {
            cause,
            message,
            unsupported_version: None,
        }
    }

    /// `message`, with the cause of `error`.
    pub fn of(error: &DbError, message: String) -> Self {
        Self::new(Some(error.cause().clone()), message)
    }
}

/// TRANSITIONAL: `main.rs` answers `Result<(), String>` and is being
/// rewritten (ADR 0024); this goes when it is retyped
/// (`blackbox/tests/structure_errors.rs` counts it).
impl From<OpenError> for String {
    fn from(error: OpenError) -> Self {
        error.message
    }
}

/// The platform database, open.
pub struct PlatformDatabase {
    pool: Pool,
}

impl PlatformDatabase {
    /// Connects, creating the database if it does not exist, and brings its
    /// structure up to date. The error is a message for the operator; it
    /// names the database, the server and the role, never the password.
    pub async fn open(address: &DatabaseAddress, limits: &PoolLimits) -> Result<Self, OpenError> {
        let database = Self::connect(address, limits).await?;
        let applied = steps::bring_up_to_date(&database.pool, steps::STEPS)
            .await
            .map_err(|e| {
                let cause = match &e {
                    steps::StepsError::Database(error) => Some(error.cause().clone()),
                    steps::StepsError::Newer { .. } => None,
                };
                OpenError::new(
                    cause,
                    format!("the platform database \"{}\": {e}", address.database()),
                )
            })?;
        database.close_to_public(address).await?;
        log::report(&PlatformDatabaseOpened {
            database: address.database(),
            server: &address.server(),
            steps_applied: &applied,
            structure_step: steps::STEPS.len(),
        });
        Ok(database)
    }

    /// Connects, creating the database if it does not exist; does not
    /// touch its structure. Every way of opening the platform database
    /// comes through here, and the server's version is looked at on the
    /// first connection, before anything is written to the server (the
    /// database made, a step of its structure, a role, an own database).
    pub async fn connect(
        address: &DatabaseAddress,
        limits: &PoolLimits,
    ) -> Result<Self, OpenError> {
        let config = config(address, limits);
        let first = match Connection::open(&config, limits.connect).await {
            Ok(connection) => {
                supported(&connection, address, limits.operation).await?;
                connection
            }
            Err(error) if error.code() == Some(&SqlState::INVALID_CATALOG_NAME) => {
                create_database(address, limits).await?;
                Connection::open(&config, limits.connect)
                    .await
                    .map_err(|e| cannot_connect(address, &e))?
            }
            Err(error) => return Err(cannot_connect(address, &error)),
        };
        Ok(Self {
            pool: Pool::new(config, limits.clone(), Some(first)),
        })
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Takes `CONNECT` on the platform database from `PUBLIC`, so that no
    /// role of an own database (which the platform's role creates, and
    /// which have it from `PUBLIC` alone) can connect to it and reach the
    /// Change history (blackbox/CONTRACT.md, "Where it is kept"). When the
    /// platform's role may not (IT made the database and owns it) and
    /// `PUBLIC` still has it, the program does not start: the
    /// `platform-database-open` record and the message say what to run.
    async fn close_to_public(&self, address: &DatabaseAddress) -> Result<(), OpenError> {
        let failed = |e: DbError| {
            OpenError::of(
                &e,
                format!(
                    "the platform database \"{}\": cannot take CONNECT from PUBLIC: {e}",
                    address.database()
                ),
            )
        };
        let still_open = self
            .pool
            .run(async |client: &mut Client| {
                if !public_may_connect(client).await? {
                    return Ok(false);
                }
                // Only a warning when the platform's role does not own the
                // database: then nothing is taken, and the second look says so.
                client
                    .batch_execute(
                        "DO $$ BEGIN
                             EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM PUBLIC',
                                                       pg_catalog.current_database());
                         END $$",
                    )
                    .await?;
                public_may_connect(client).await
            })
            .await
            .map_err(failed)?;
        if !still_open {
            return Ok(());
        }
        let statement = format!(
            "REVOKE CONNECT ON DATABASE {} FROM PUBLIC",
            quote_identifier(address.database())
        );
        log::report(&PlatformDatabaseOpen {
            database: address.database(),
            server: &address.server(),
            statement: &statement,
        });
        Err(OpenError::new(
            None,
            format!(
                "the platform database \"{}\" lets every role connect (PUBLIC has CONNECT on it), and the role \"{}\" may not take that away: the roles of Applications' own databases could read the Change history there. Have its owner run: {statement}",
                address.database(),
                address.role()
            ),
        ))
    }
}

/// What the server says of its version: `version` and `version_num`.
struct ServerVersion {
    version: String,
    number: String,
}

impl FromRow for ServerVersion {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            version: row
                .try_get("version")
                .map_err(|_| DbError::unexpected("the server's version"))?,
            number: row
                .try_get("version_num")
                .map_err(|_| DbError::unexpected("the server's version number"))?,
        })
    }
}

/// Whether `PUBLIC` has `CONNECT` on the database `client` is connected to.
async fn public_may_connect(client: &Client) -> Result<bool, DbError> {
    client
        .query_one(
            "SELECT pg_catalog.has_database_privilege('public', pg_catalog.current_database(), 'CONNECT') AS public_may_connect",
            &[],
        )
        .await
        .and_then(|row| row.try_get::<_, bool>("public_may_connect"))
        .map_err(DbError::from)
}

/// The startup option every connection of the program's own carries, so that
/// [`quote_literal`] is right: with `standard_conforming_strings` on, a
/// backslash in a literal is an ordinary character.
pub(crate) const CONFORMING_STRINGS: &str = "-c standard_conforming_strings=on";

/// What a connection of the program's own looks names up by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchPath {
    /// The database's and the role's own.
    Usual,
    /// Set in the startup packet to the catalog alone (`pg_catalog,
    /// pg_temp`), which no setting of the database's or the role's
    /// overrides.
    Pinned,
}

/// The startup options of a connection of the program's own: always the
/// conforming strings; the search path as `search_path` says; the server
/// ending a statement or a lock wait at `limit` when there is one.
pub(crate) fn startup_options(search_path: SearchPath, limit: Option<Duration>) -> String {
    let mut options = CONFORMING_STRINGS.to_owned();
    if search_path == SearchPath::Pinned {
        options.push_str(" -c search_path=pg_catalog,pg_temp");
    }
    if let Some(limit) = limit {
        let ms = limit.as_millis();
        options.push_str(&format!(" -c statement_timeout={ms} -c lock_timeout={ms}"));
    }
    options
}

fn config(address: &DatabaseAddress, limits: &PoolLimits) -> tokio_postgres::Config {
    let mut config = address.config(limits.connect);
    config.options(startup_options(SearchPath::Usual, Some(limits.operation)));
    config
}

/// Creates the platform database, through the maintenance database
/// `postgres` on the same server as the same role. Another program
/// creating it at the same moment is fine.
async fn create_database(address: &DatabaseAddress, limits: &PoolLimits) -> Result<(), OpenError> {
    let maintenance = address.with_database("postgres");
    let connection = Connection::open(&config(&maintenance, limits), limits.connect)
        .await
        .map_err(|e| cannot_connect(&maintenance, &e))?;
    supported(&connection, &maintenance, limits.operation).await?;
    let statement = format!("CREATE DATABASE {}", quote_identifier(address.database()));
    let created = tokio::time::timeout(
        limits.operation,
        connection_execute(&connection, &statement),
    )
    .await
    .map_err(|_| DbError::timed_out("creating the database", limits.operation))
    .and_then(|r| r);
    match created {
        Ok(()) => {
            log::report(&PlatformDatabaseCreated {
                database: address.database(),
                server: &address.server(),
            });
            Ok(())
        }
        Err(error)
            if error.code() == Some(&SqlState::DUPLICATE_DATABASE)
                || error.code() == Some(&SqlState::UNIQUE_VIOLATION) =>
        {
            Ok(())
        }
        Err(error) => Err(OpenError::of(
            &error,
            format!(
                "cannot create the platform database \"{}\" on Postgres at {} as the role \"{}\": {error}",
                address.database(),
                address.server(),
                address.role()
            ),
        )),
    }
}

/// That the server `connection` is open on is a Postgres
/// [`POSTGRES_MAJOR`] (any minor); else the start-up failure that says the
/// version it has, as it gives it. Reads only, within `limit`.
async fn supported(
    connection: &Connection,
    address: &DatabaseAddress,
    limit: Duration,
) -> Result<(), OpenError> {
    let read = tokio::time::timeout(limit, async {
        let row = connection
            .client()
            .query_one(
                "SELECT pg_catalog.current_setting('server_version') AS version, \
                        pg_catalog.current_setting('server_version_num') AS version_num",
                &[],
            )
            .await?;
        let ServerVersion { version, number } = ServerVersion::from_row(&row)?;
        let number = number
            .trim()
            .parse::<u32>()
            .map_err(|_| DbError::unexpected("the server's version number"))?;
        Ok::<_, DbError>((version, number))
    })
    .await
    .map_err(|_| DbError::timed_out("reading the server's version", limit))
    .and_then(|r| r);
    let (version, number) = read.map_err(|error| {
        OpenError::of(
            &error,
            format!(
                "cannot read the version of Postgres at {} (role \"{}\", platform database \"{}\"): {error}",
                address.server(),
                address.role(),
                address.database()
            ),
        )
    })?;
    // `server_version_num` is the major version times 10000 and the minor
    // (since Postgres 10).
    if number / 10_000 == POSTGRES_MAJOR {
        return Ok(());
    }
    Err(OpenError {
        cause: None,
        message: format!(
            "Postgres at {} is version {version}, and the platform needs Postgres {POSTGRES_MAJOR}: point {VARIABLE} at a Postgres {POSTGRES_MAJOR} server. Nothing was written to this one",
            address.server()
        ),
        unsupported_version: Some(version),
    })
}

async fn connection_execute(connection: &Connection, statement: &str) -> Result<(), DbError> {
    connection
        .client()
        .batch_execute(statement)
        .await
        .map_err(DbError::from)
}

fn cannot_connect(address: &DatabaseAddress, error: &DbError) -> OpenError {
    OpenError::of(error, cannot_connect_words(address, error))
}

fn cannot_connect_words(address: &DatabaseAddress, error: &DbError) -> String {
    let refused = matches!(
        error.code(),
        Some(c) if *c == SqlState::INVALID_PASSWORD || *c == SqlState::INVALID_AUTHORIZATION_SPECIFICATION
    );
    if refused {
        format!(
            "Postgres at {} refused the role \"{}\" for the platform database \"{}\": {error}",
            address.server(),
            address.role(),
            address.database()
        )
    } else if error.is_timeout() {
        format!(
            "cannot reach Postgres at {} (role \"{}\", platform database \"{}\"): it did not answer: {error}",
            address.server(),
            address.role(),
            address.database()
        )
    } else {
        format!(
            "cannot reach Postgres at {} (role \"{}\", platform database \"{}\"): {error}",
            address.server(),
            address.role(),
            address.database()
        )
    }
}

/// The longest a Postgres identifier (a role, a database, a schema, a table)
/// may be, in bytes: Postgres cuts longer ones.
pub(crate) const IDENTIFIER_BYTES: usize = 63;

/// `name` as a Postgres identifier in double quotes: the crate's own
/// `escape_identifier` (libpq's `PQescapeInternal`), which doubles each `"`
/// and leaves a backslash and a NUL as they are (read from
/// postgres-protocol 0.6.12, `escape/mod.rs`).
pub(crate) fn quote_identifier(name: &str) -> String {
    postgres_protocol::escape::escape_identifier(name)
}

/// `text` as a Postgres string literal, with each single quote doubled.
/// Right only on a connection whose `standard_conforming_strings` is on
/// (a backslash is then an ordinary character): every connection of the
/// program's own sets it as a startup option ([`CONFORMING_STRINGS`], in
/// `DatabaseAddress::config`, the platform pool's options, the own-database
/// provisioning and relay connections).
/// Ours, and not the crate's `escape_literal`, which for a text holding a
/// backslash writes ` E'..'` (a leading space, `E`, and each backslash
/// doubled) where this writes `'..'` (read from postgres-protocol 0.6.12,
/// `escape/mod.rs`): the statement's bytes would change.
pub(crate) fn quote_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// A `Row`'s column called `name` (its label in the statement's `SELECT`,
/// `AS` where it is an expression or would repeat in a join), with the
/// platform database's error type. A row is read by the names of its columns,
/// never by their position (AGENTS.md, rule 16): a reordered `SELECT` must not
/// read one column as another.
pub(crate) fn column<'a, T: FromSql<'a>>(row: &'a Row, name: &str) -> Result<T, DbError> {
    row.try_get(name).map_err(DbError::from)
}

/// A type read from one row of a statement, by the names of its columns.
/// Implemented beside the type, next to the statement (or the column-list
/// constant) that makes the row, so that the two are read together: every
/// body that reads two columns or more is the `from_row` of such an `impl`
/// (`blackbox/tests/structure_rows.rs`). Its error is `DbError` where the
/// reader is the platform database's, and Postgres's own error where the
/// caller maps it itself (the own databases' `Problem`).
pub(crate) trait FromRow: Sized {
    /// What a column that cannot be read, or a value that is no good, gives.
    type Error: From<tokio_postgres::Error>;

    /// The value `row` holds.
    fn from_row(row: &Row) -> Result<Self, Self::Error>;
}

/// A row of one column `count` (`SELECT count(*) AS count ..`).
pub(crate) struct Count(pub i64);

impl FromRow for Count {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        column(row, "count").map(Self)
    }
}

/// A row of one column `id` (`RETURNING id`, `nextval(..) AS id`).
pub(crate) struct Id(pub i64);

impl FromRow for Id {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        column(row, "id").map(Self)
    }
}

/// Every row of an answer read as a `T`, in the answer's order; the first row
/// that cannot be read ends it.
pub(crate) fn all<T: FromRow>(rows: &[Row]) -> Result<Vec<T>, T::Error> {
    rows.iter().map(T::from_row).collect()
}

#[cfg(test)]
pub(crate) mod testing {
    use super::{DatabaseAddress, PoolLimits};

    /// A platform database on the harness's private Postgres that no other
    /// test of this binary uses. It does not exist until it is connected to.
    pub fn fresh_address() -> DatabaseAddress {
        DatabaseAddress::parse(blackbox::postgres::Platform::fresh().url())
            .unwrap_or_else(|e| panic!("the harness's address cannot be read: {e}"))
    }

    pub fn limits() -> PoolLimits {
        PoolLimits::default()
    }
}

/// `SET LOCAL` of a statement and a lock timeout of `limit`, for a
/// transaction whose statements Postgres must end then.
pub(crate) fn statement_timeout(limit: Duration) -> String {
    let ms = limit.as_millis();
    format!("SET LOCAL statement_timeout = {ms}; SET LOCAL lock_timeout = {ms}")
}

/// A read-only transaction on `client` whose statements and lock waits
/// Postgres ends after `limit` (`statement_timeout`): the one way the
/// platform database is read within a bound set by the caller. The caller
/// reads, then commits.
pub(crate) async fn read_only_within<'a>(
    client: &'a mut Client,
    limit: Duration,
) -> Result<tokio_postgres::Transaction<'a>, DbError> {
    let transaction = client.build_transaction().read_only(true).start().await?;
    transaction.batch_execute(&statement_timeout(limit)).await?;
    Ok(transaction)
}

log::record_type! {
    /// The platform database was opened and its structure is in step.
    PlatformDatabaseOpened<'a> = "platform-database", Info {
        database: &'a str,
        server: &'a str,
        steps_applied: &'a [i32],
        structure_step: usize,
    }
}

log::record_type! {
    /// The platform database was closed to the public.
    PlatformDatabaseOpen<'a> = "platform-database-open", Info {
        database: &'a str,
        server: &'a str,
        statement: &'a str,
    }
}

log::record_type! {
    /// The platform database was created.
    PlatformDatabaseCreated<'a> = "platform-database-created", Info {
        database: &'a str,
        server: &'a str,
    }
}

log::record_type! {
    /// A statement against the platform database failed.
    PlatformDatabaseFailed = "platform-database-failed", Error { error: String }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_failed_record_is_written_as_the_by_name_callers_wrote_it() {
        crate::log::pin(
            &PlatformDatabaseFailed { error: "e".into() },
            crate::log::Severity::Error,
            r#"{"error":"e","event":"platform-database-failed","time_ms":0}"#,
        );
    }

    /// What `quote_identifier` was before it called the crate.
    fn old_quote_identifier(name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    #[test]
    fn quote_identifier_writes_what_the_hand_written_one_did() {
        let mut names: Vec<String> = [
            "",
            "a",
            "\"",
            "\"\"",
            "a\"b\"c",
            "back\\slash",
            "\\\"",
            "nul\0inside",
            "\0",
            "'single'",
            "ünï-日本語-🦀",
            "\"é\"日\"",
            "Vm-Platform",
            "with space and ; -- /* */",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
        for byte in 0..=u8::MAX {
            names.push(char::from(byte).to_string());
            names.push(format!("a{}\"{}", char::from(byte), char::from(byte)));
        }
        names.push("x".repeat(63));
        names.push("\"".repeat(63));
        for name in &names {
            assert_eq!(
                quote_identifier(name),
                old_quote_identifier(name),
                "{name:?}"
            );
            assert_eq!(
                postgres_protocol::escape::escape_identifier(name),
                old_quote_identifier(name),
                "the crate, {name:?}"
            );
        }
    }

    /// The texts the hand-written `Display`s gave (HEAD): the message.
    #[test]
    fn db_error_and_open_error_print_their_message() {
        assert_eq!(DbError::closed().to_string(), "the pool is closed");
        assert_eq!(
            DbError::closed().context("reading").to_string(),
            "reading: the pool is closed"
        );
        assert_eq!(
            DbError::unexpected("no row").to_string(),
            "unexpected answer from the platform database: no row"
        );
        assert_eq!(
            DbError::timed_out("the read", Duration::from_secs(2)).to_string(),
            "the read did not end within 2 s"
        );
        assert_eq!(
            OpenError::new(None, "the database cannot be opened".to_owned()).to_string(),
            "the database cannot be opened"
        );
    }

    #[test]
    fn identifiers_are_quoted() {
        assert_eq!(quote_identifier("Vm-Platform"), "\"Vm-Platform\"");
        assert_eq!(quote_identifier("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn literals_double_their_quotes() {
        assert_eq!(quote_literal("it's"), "'it''s'");
        assert_eq!(quote_literal(r"a\'b"), r"'a\''b'");
    }

    #[test]
    fn startup_options_always_set_conforming_strings() {
        let two = Duration::from_secs(2);
        assert_eq!(
            startup_options(SearchPath::Usual, Some(two)),
            "-c standard_conforming_strings=on -c statement_timeout=2000 -c lock_timeout=2000"
        );
        assert_eq!(
            startup_options(SearchPath::Pinned, None),
            "-c standard_conforming_strings=on -c search_path=pg_catalog,pg_temp"
        );
        assert_eq!(
            startup_options(SearchPath::Pinned, Some(two)),
            "-c standard_conforming_strings=on -c search_path=pg_catalog,pg_temp -c statement_timeout=2000 -c lock_timeout=2000"
        );
        assert_eq!(
            startup_options(SearchPath::Usual, None),
            "-c standard_conforming_strings=on"
        );
    }

    #[test]
    fn address_config_sets_conforming_strings() {
        let address = DatabaseAddress::parse("postgres://u:p@localhost:5432/d")
            .unwrap_or_else(|e| panic!("{e}"));
        let config = address.config(Duration::from_secs(1));
        assert_eq!(config.get_options(), Some(CONFORMING_STRINGS));
    }
}
