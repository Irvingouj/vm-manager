//! A connection's client and transaction, with a prepared statement kept for
//! each fixed text they send (ADR 0038, "Decided: prepared statements").
//!
//! `tokio_postgres::Client::query("text", ..)` prepares the text on every
//! call (Parse and Describe, then Bind and Execute: two round trips).
//! [`Client`] and [`Transaction`] answer the same four methods, `query`,
//! `query_one`, `query_opt` and `execute` (also as the trait [`Prepared`], for
//! a helper that runs on either), but take the text as a `&'static str`, a
//! literal or a `const`, prepare it once on the connection and send the
//! prepared statement after that (one round trip). A text built at run time
//! (a [`super::Statement`] or a [`super::Verbatim`], which may hold a
//! verifier) is not `'static` and does not compile here: it is sent, inside a
//! transaction, through [`Transaction::unprepared`], which prepares it for the
//! one call and keeps nothing (a [`Client`] has no production path for one). There
//! is no `Deref` to the inner client: what a caller may do besides the four
//! methods is written out below (`batch_execute`, `transaction`, ...), so
//! nothing reaches `tokio_postgres`'s own senders by accident.
//!
//! The cache belongs to the connection: [`Client`] holds it in an `Arc` and a
//! [`Transaction`] it makes holds the same one, so a statement prepared in a
//! transaction is there for the client afterwards (a prepared statement
//! outlives a rollback) and the other way round. It goes with the connection
//! when the connection is dropped or replaced, and no other connection sees
//! it. Its lock is held only to read or change the map, never across an
//! `await`.
//!
//! Bound: [`MOST_PREPARED`] texts. When it is full a further text is
//! prepared for the one call and not kept, as it was before this cache. Every
//! text is a `&'static str` of this program, so the number of texts that can
//! ever be asked for is the number of statements in the program.
//!
//! After a migration a prepared `SELECT *` may no longer have the columns it
//! had: Postgres answers `0A000` ("cached plan must not change result
//! type") at Bind, before anything ran. On a [`Client`], for a statement that has
//! result columns, the text is forgotten, prepared again and sent once more;
//! a second `0A000` is the caller's error, and when preparing again fails the
//! first error is the answer.
//! In a [`Transaction`] there is no second send: Postgres has ended the
//! transaction with that error (every later statement is refused until the
//! rollback), so the error is returned and the next transaction prepares
//! afresh. In both cases every statement of the connection is forgotten
//! (`Cache::forget_all`), so a connection fails at most one transaction. A prepare that fails in a transaction ends
//! it as an unprepared call would have.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Error, GenericClient, IsolationLevel, Row, Statement};

/// The most texts one connection keeps prepared.
pub(crate) const MOST_PREPARED: usize = 512;

type Params<'a> = &'a [&'a (dyn ToSql + Sync)];

/// What the statements prepared on one connection are.
struct Cache(Mutex<HashMap<&'static str, Statement>>);

impl Cache {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(HashMap::new())))
    }

    fn get(&self, text: &'static str) -> Option<Statement> {
        // A `Statement` is an `Arc` inside: the clone is a cheap handle.
        self.0.lock().get(text).cloned()
    }

    /// Keeps `made` for `text` when there is room.
    fn keep(&self, text: &'static str, made: &Statement) {
        let mut kept = self.0.lock();
        if kept.len() < MOST_PREPARED || kept.contains_key(text) {
            // A `Statement` is an `Arc` inside: the clone is a cheap handle.
            kept.insert(text, made.clone());
        }
    }

    /// Forgets every statement of the connection: after Postgres refused one
    /// for a changed table, the others may have been planned on the same
    /// catalog, and a connection should fail one transaction at most.
    fn forget_all(&self) {
        self.0.lock().clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().len()
    }
}

/// What to do when Postgres refuses a kept statement for its changed table.
#[derive(Clone, Copy)]
enum OnChanged {
    /// Prepare again and send once more (outside a transaction).
    SendAgain,
    /// Return the error: the transaction is over (inside one).
    Fail,
}

/// The statement for `text` on `wire`: the kept one, or a new one, kept when
/// there is room.
async fn statement<C: GenericClient>(
    wire: &C,
    cache: &Cache,
    text: &'static str,
) -> Result<Statement, Error> {
    if let Some(kept) = cache.get(text) {
        return Ok(kept);
    }
    let made = wire.prepare(text).await?;
    cache.keep(text, &made);
    Ok(made)
}

/// Postgres says a kept statement's answer no longer has the columns it had
/// (`0A000`, "cached plan must not change result type").
fn table_changed(error: &Error) -> bool {
    error.code() == Some(&SqlState::FEATURE_NOT_SUPPORTED)
}

/// Whether a refused statement is sent once more: outside a transaction, and
/// only when it has result columns (the refusal is about their type; for a
/// statement without any, `0A000` is something else and the same text would
/// be refused again).
fn send_again(on: OnChanged, error: &Error, kept: &Statement) -> bool {
    again(on, error.code(), kept.columns().len())
}

/// [`send_again`] on its parts.
fn again(on: OnChanged, code: Option<&SqlState>, columns: usize) -> bool {
    matches!(on, OnChanged::SendAgain)
        && code == Some(&SqlState::FEATURE_NOT_SUPPORTED)
        && columns > 0
}

/// The statement to send once more: the new one, or, when preparing it fails,
/// the error that refused the first (not the preparing's).
fn prepared_again(first: Error, again: Result<Statement, Error>) -> Result<Statement, Error> {
    again.map_err(|_| first)
}

/// One of the four ways to send a prepared statement.
trait Operation {
    type Answer;

    fn send<'a, C: GenericClient>(
        wire: &'a C,
        statement: &'a Statement,
        params: Params<'a>,
    ) -> impl Future<Output = Result<Self::Answer, Error>> + Send + 'a;
}

struct Rows;
struct One;
struct Opt;
struct Count;

impl Operation for Rows {
    type Answer = Vec<Row>;

    fn send<'a, C: GenericClient>(
        wire: &'a C,
        statement: &'a Statement,
        params: Params<'a>,
    ) -> impl Future<Output = Result<Self::Answer, Error>> + Send + 'a {
        wire.query(statement, params)
    }
}

impl Operation for One {
    type Answer = Row;

    fn send<'a, C: GenericClient>(
        wire: &'a C,
        statement: &'a Statement,
        params: Params<'a>,
    ) -> impl Future<Output = Result<Self::Answer, Error>> + Send + 'a {
        wire.query_one(statement, params)
    }
}

impl Operation for Opt {
    type Answer = Option<Row>;

    fn send<'a, C: GenericClient>(
        wire: &'a C,
        statement: &'a Statement,
        params: Params<'a>,
    ) -> impl Future<Output = Result<Self::Answer, Error>> + Send + 'a {
        wire.query_opt(statement, params)
    }
}

impl Operation for Count {
    type Answer = u64;

    fn send<'a, C: GenericClient>(
        wire: &'a C,
        statement: &'a Statement,
        params: Params<'a>,
    ) -> impl Future<Output = Result<Self::Answer, Error>> + Send + 'a {
        wire.execute(statement, params)
    }
}

/// `text` sent as `O` on `wire` with its kept statement. When Postgres
/// refuses that for a changed table (`0A000`, in a transaction or not), every
/// statement of the connection is forgotten, so that the connection fails at
/// most one transaction; outside a transaction, and for a statement with
/// result columns, the text is prepared again and sent once more.
async fn sent<O: Operation, C: GenericClient>(
    wire: &C,
    cache: &Cache,
    text: &'static str,
    params: Params<'_>,
    on: OnChanged,
) -> Result<O::Answer, Error> {
    let kept = statement(wire, cache, text).await?;
    match O::send(wire, &kept, params).await {
        Err(error) if table_changed(&error) => {
            cache.forget_all();
            if !send_again(on, &error, &kept) {
                return Err(error);
            }
            let made = prepared_again(error, statement(wire, cache, text).await)?;
            O::send(wire, &made, params).await
        }
        other => other,
    }
}

/// What a [`Client`] and a [`Transaction`] both do: a fixed text sent as a
/// statement prepared once a connection. A helper that runs on either takes
/// `&impl Prepared`.
pub trait Prepared: Sync {
    fn query(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> impl Future<Output = Result<Vec<Row>, Error>> + Send;

    fn query_one(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> impl Future<Output = Result<Row, Error>> + Send;

    fn query_opt(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> impl Future<Output = Result<Option<Row>, Error>> + Send;

    fn execute(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> impl Future<Output = Result<u64, Error>> + Send;
}

/// A `tokio_postgres::Client` and the statements prepared on its connection.
pub struct Client {
    inner: tokio_postgres::Client,
    cache: Arc<Cache>,
}

impl Client {
    pub(crate) fn new(inner: tokio_postgres::Client) -> Self {
        Self {
            inner,
            cache: Cache::new(),
        }
    }

    /// The client as `tokio_postgres` has it: a text sent through it is
    /// prepared for that call and not kept. For text built at run time; no
    /// caller sends one on a client today (the tests of the cache do), so it
    /// exists for tests until one does.
    #[cfg(test)]
    pub(crate) fn unprepared(&self) -> &tokio_postgres::Client {
        &self.inner
    }

    /// The kept statement for `text` (prepared if it was not).
    #[cfg(test)]
    pub(crate) async fn statement_for_test(&self, text: &'static str) -> Result<Statement, Error> {
        statement(&self.inner, &self.cache, text).await
    }

    /// How many texts are prepared on this connection.
    #[cfg(test)]
    pub(crate) fn prepared_count(&self) -> usize {
        self.cache.len()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    pub fn cancel_token(&self) -> tokio_postgres::CancelToken {
        self.inner.cancel_token()
    }

    /// Simple protocol, nothing prepared: for text that is several
    /// statements, or a command that takes no parameter.
    pub async fn batch_execute(&self, text: &str) -> Result<(), Error> {
        self.inner.batch_execute(text).await
    }

    /// Simple protocol, nothing prepared: the answer's messages.
    pub async fn simple_query(
        &self,
        text: &str,
    ) -> Result<Vec<tokio_postgres::SimpleQueryMessage>, Error> {
        self.inner.simple_query(text).await
    }

    /// A transaction on this connection, sharing its prepared statements.
    pub async fn transaction(&mut self) -> Result<Transaction<'_>, Error> {
        let inner = self.inner.transaction().await?;
        Ok(Transaction {
            inner,
            cache: Arc::clone(&self.cache),
        })
    }

    /// A transaction with the options `builder` sets.
    pub fn build_transaction(&mut self) -> TransactionBuilder<'_> {
        TransactionBuilder {
            client: self,
            isolation: None,
            writes: Writes::AsTheSessionHas,
        }
    }

    pub async fn query(&self, text: &'static str, params: Params<'_>) -> Result<Vec<Row>, Error> {
        sent::<Rows, _>(&self.inner, &self.cache, text, params, OnChanged::SendAgain).await
    }

    pub async fn query_one(&self, text: &'static str, params: Params<'_>) -> Result<Row, Error> {
        sent::<One, _>(&self.inner, &self.cache, text, params, OnChanged::SendAgain).await
    }

    pub async fn query_opt(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> Result<Option<Row>, Error> {
        sent::<Opt, _>(&self.inner, &self.cache, text, params, OnChanged::SendAgain).await
    }

    pub async fn execute(&self, text: &'static str, params: Params<'_>) -> Result<u64, Error> {
        sent::<Count, _>(&self.inner, &self.cache, text, params, OnChanged::SendAgain).await
    }
}

impl Prepared for Client {
    async fn query(&self, text: &'static str, params: Params<'_>) -> Result<Vec<Row>, Error> {
        Client::query(self, text, params).await
    }

    async fn query_one(&self, text: &'static str, params: Params<'_>) -> Result<Row, Error> {
        Client::query_one(self, text, params).await
    }

    async fn query_opt(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> Result<Option<Row>, Error> {
        Client::query_opt(self, text, params).await
    }

    async fn execute(&self, text: &'static str, params: Params<'_>) -> Result<u64, Error> {
        Client::execute(self, text, params).await
    }
}

/// What a transaction asks of Postgres about writing.
#[derive(Clone, Copy)]
enum Writes {
    /// Nothing: the session's `default_transaction_read_only` decides.
    AsTheSessionHas,
    ReadOnly,
}

/// How a transaction begins: its isolation level, and `READ ONLY` when asked.
pub struct TransactionBuilder<'a> {
    client: &'a mut Client,
    isolation: Option<IsolationLevel>,
    writes: Writes,
}

impl<'a> TransactionBuilder<'a> {
    pub fn isolation_level(mut self, level: IsolationLevel) -> Self {
        self.isolation = Some(level);
        self
    }

    /// `READ ONLY`; without it the transaction says nothing about writing.
    pub fn read_only(mut self) -> Self {
        self.writes = Writes::ReadOnly;
        self
    }

    pub async fn start(self) -> Result<Transaction<'a>, Error> {
        let cache = Arc::clone(&self.client.cache);
        let mut builder = self.client.inner.build_transaction();
        if matches!(self.writes, Writes::ReadOnly) {
            builder = builder.read_only(true);
        }
        if let Some(level) = self.isolation {
            builder = builder.isolation_level(level);
        }
        let inner = builder.start().await?;
        Ok(Transaction { inner, cache })
    }
}

/// A `tokio_postgres::Transaction` that prepares a fixed text once a
/// connection, in the cache of the connection it runs on.
pub struct Transaction<'a> {
    inner: tokio_postgres::Transaction<'a>,
    cache: Arc<Cache>,
}

impl Transaction<'_> {
    /// The transaction as `tokio_postgres` has it, for text built at run
    /// time (prepared for the one call, kept nowhere).
    pub(crate) fn unprepared(&self) -> &tokio_postgres::Transaction<'_> {
        &self.inner
    }

    /// Simple protocol, nothing prepared.
    pub async fn batch_execute(&self, text: &str) -> Result<(), Error> {
        self.inner.batch_execute(text).await
    }

    pub async fn commit(self) -> Result<(), Error> {
        self.inner.commit().await
    }

    pub async fn rollback(self) -> Result<(), Error> {
        self.inner.rollback().await
    }

    pub async fn query(&self, text: &'static str, params: Params<'_>) -> Result<Vec<Row>, Error> {
        sent::<Rows, _>(&self.inner, &self.cache, text, params, OnChanged::Fail).await
    }

    pub async fn query_one(&self, text: &'static str, params: Params<'_>) -> Result<Row, Error> {
        sent::<One, _>(&self.inner, &self.cache, text, params, OnChanged::Fail).await
    }

    pub async fn query_opt(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> Result<Option<Row>, Error> {
        sent::<Opt, _>(&self.inner, &self.cache, text, params, OnChanged::Fail).await
    }

    pub async fn execute(&self, text: &'static str, params: Params<'_>) -> Result<u64, Error> {
        sent::<Count, _>(&self.inner, &self.cache, text, params, OnChanged::Fail).await
    }
}

impl Prepared for Transaction<'_> {
    async fn query(&self, text: &'static str, params: Params<'_>) -> Result<Vec<Row>, Error> {
        Transaction::query(self, text, params).await
    }

    async fn query_one(&self, text: &'static str, params: Params<'_>) -> Result<Row, Error> {
        Transaction::query_one(self, text, params).await
    }

    async fn query_opt(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> Result<Option<Row>, Error> {
        Transaction::query_opt(self, text, params).await
    }

    async fn execute(&self, text: &'static str, params: Params<'_>) -> Result<u64, Error> {
        Transaction::execute(self, text, params).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform_db::{Connection, PlatformDatabase, testing};

    async fn database() -> PlatformDatabase {
        PlatformDatabase::connect(&testing::fresh_address(), &testing::limits())
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_text_sent_twice_is_prepared_once() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                assert_eq!(client.prepared_count(), 0);
                for _ in 0..3 {
                    let row = client
                        .query_one("SELECT $1::int8 + 1 AS n", &[&41i64])
                        .await?;
                    assert_eq!(row.try_get::<_, i64>("n")?, 42);
                }
                assert_eq!(client.prepared_count(), 1);
                client.execute("SELECT 1", &[]).await?;
                client.query("SELECT 2", &[]).await?;
                client.query_opt("SELECT 3", &[]).await?;
                assert_eq!(client.prepared_count(), 4);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_cache_stops_at_its_bound_and_a_text_past_it_is_still_answered() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                for number in 0..MOST_PREPARED + 8 {
                    // Test only: a leaked text stands for a distinct literal.
                    let text: &'static str = Box::leak(format!("SELECT {number} AS n").into());
                    let row = client.query_one(text, &[]).await?;
                    assert_eq!(
                        usize::try_from(row.try_get::<_, i32>("n")?).ok(),
                        Some(number)
                    );
                }
                assert_eq!(client.prepared_count(), MOST_PREPARED);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_text_made_at_run_time_is_not_kept() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                let built = format!("SELECT {} AS n", 5);
                let row = client.unprepared().query_one(built.as_str(), &[]).await?;
                assert_eq!(row.try_get::<_, i32>("n")?, 5);
                assert_eq!(client.prepared_count(), 0);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_cache_goes_with_its_connection() {
        let address = testing::fresh_address();
        // Connecting makes the database.
        let database = PlatformDatabase::connect(&address, &testing::limits())
            .await
            .unwrap();
        let config = address.config(std::time::Duration::from_secs(5));
        drop(database);
        let limit = std::time::Duration::from_secs(5);
        let first = Connection::open(&config, limit).await.unwrap();
        first.client().query("SELECT 1", &[]).await.unwrap();
        assert_eq!(first.client().prepared_count(), 1);
        drop(first);
        let second = Connection::open(&config, limit).await.unwrap();
        assert_eq!(second.client().prepared_count(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_table_that_gained_a_column_is_read_again_after_the_old_plan_is_refused() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                client
                    .batch_execute("CREATE TABLE widened (a int); INSERT INTO widened VALUES (1)")
                    .await?;
                const READ: &str = "SELECT * FROM widened";
                let before = client.query_one(READ, &[]).await?;
                assert_eq!(before.columns().len(), 1);
                client
                    .batch_execute("ALTER TABLE widened ADD COLUMN b int DEFAULT 2")
                    .await?;
                let after = client.query_one(READ, &[]).await?;
                assert_eq!(after.columns().len(), 2);
                assert_eq!(client.prepared_count(), 1);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_text_in_a_transaction_is_prepared_once_for_the_connection() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                let transaction = client.transaction().await?;
                for _ in 0..3 {
                    let row = transaction.query_one("SELECT 7::int8 AS n", &[]).await?;
                    assert_eq!(row.try_get::<_, i64>("n")?, 7);
                }
                transaction.rollback().await?;
                // The rollback does not take a prepared statement with it, and
                // the client sends the same one.
                assert_eq!(client.prepared_count(), 1);
                client.query_one("SELECT 7::int8 AS n", &[]).await?;
                assert_eq!(client.prepared_count(), 1);
                Ok(())
            })
            .await
            .unwrap();
    }

    /// A helper that runs on either a client or a transaction.
    async fn seven(on: &impl Prepared) -> Result<i64, Error> {
        on.query_one("SELECT 7::int8 AS n", &[]).await?.try_get("n")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_helper_over_the_trait_is_cached_on_a_client_and_in_a_transaction() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                assert_eq!(seven(&*client).await?, 7);
                assert_eq!(client.prepared_count(), 1);
                let transaction = client.transaction().await?;
                assert_eq!(seven(&transaction).await?, 7);
                transaction.commit().await?;
                assert_eq!(client.prepared_count(), 1);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_plan_in_a_transaction_is_not_sent_again_and_the_next_transaction_works() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                client
                    .batch_execute(
                        "CREATE TABLE widened_in (a int); INSERT INTO widened_in VALUES (1)",
                    )
                    .await?;
                const READ: &str = "SELECT * FROM widened_in";
                client.query_one(READ, &[]).await?;
                client
                    .batch_execute("ALTER TABLE widened_in ADD COLUMN b int DEFAULT 2")
                    .await?;
                let transaction = client.transaction().await?;
                let refused = transaction.query_one(READ, &[]).await.unwrap_err();
                assert!(table_changed(&refused));
                // Postgres ended the transaction with that error: nothing
                // more runs in it.
                let after = transaction.query_one("SELECT 1 AS n", &[]).await;
                assert!(after.is_err());
                transaction.rollback().await?;
                // READ was forgotten, and the prepare of SELECT 1 was refused in
                // the ended transaction.
                assert_eq!(client.prepared_count(), 0);
                let again = client.transaction().await?;
                assert_eq!(again.query_one(READ, &[]).await?.columns().len(), 2);
                again.commit().await?;
                Ok(())
            })
            .await
            .unwrap();
    }

    #[test]
    fn a_refused_statement_is_sent_again_only_outside_a_transaction_and_with_columns() {
        let changed = Some(&SqlState::FEATURE_NOT_SUPPORTED);
        assert!(again(OnChanged::SendAgain, changed, 2));
        assert!(
            !again(OnChanged::SendAgain, changed, 0),
            "no result columns"
        );
        assert!(!again(OnChanged::Fail, changed, 2), "in a transaction");
        assert!(!again(
            OnChanged::SendAgain,
            Some(&SqlState::UNDEFINED_TABLE),
            2
        ));
        assert!(!again(OnChanged::SendAgain, None, 2));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dropped_table_answers_its_own_error_and_is_not_sent_again() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                client
                    .batch_execute("CREATE TABLE gone (a int); INSERT INTO gone VALUES (1)")
                    .await?;
                const READ: &str = "SELECT * FROM gone";
                client.query_one(READ, &[]).await?;
                client.batch_execute("DROP TABLE gone").await?;
                let error = client.query_one(READ, &[]).await.unwrap_err();
                assert_eq!(error.code(), Some(&SqlState::UNDEFINED_TABLE));
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refusal_in_a_transaction_forgets_every_statement_of_the_connection() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                client
                    .batch_execute(
                        "CREATE TABLE changed_in (a int); INSERT INTO changed_in VALUES (1)",
                    )
                    .await?;
                const READ: &str = "SELECT * FROM changed_in";
                const OTHER: &str = "SELECT 5::int8 AS n";
                client.query_one(READ, &[]).await?;
                client.query_one(OTHER, &[]).await?;
                assert_eq!(client.prepared_count(), 2);
                client
                    .batch_execute("ALTER TABLE changed_in ADD COLUMN b int")
                    .await?;
                let transaction = client.transaction().await?;
                assert!(transaction.query_one(READ, &[]).await.is_err());
                transaction.rollback().await?;
                // Both are gone: the other one is prepared afresh, once.
                assert_eq!(client.prepared_count(), 0);
                client.query_one(OTHER, &[]).await?;
                client.query_one(OTHER, &[]).await?;
                assert_eq!(client.prepared_count(), 1);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_transaction_says_nothing_about_writing_unless_it_is_read_only() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                client
                    .batch_execute("SET default_transaction_read_only = on")
                    .await?;
                // No `READ WRITE` is sent: the session's default decides.
                let default = client.build_transaction().start().await?;
                let shown = default
                    .unprepared()
                    .query_one("SHOW transaction_read_only", &[])
                    .await?;
                assert_eq!(shown.try_get::<_, String>(0)?, "on");
                default.rollback().await?;
                client
                    .batch_execute("SET default_transaction_read_only = off")
                    .await?;
                let reading = client.build_transaction().read_only().start().await?;
                let refused = reading
                    .execute("CREATE TEMP TABLE nothing_here (a int)", &[])
                    .await
                    .unwrap_err();
                assert_eq!(refused.code(), Some(&SqlState::READ_ONLY_SQL_TRANSACTION));
                reading.rollback().await?;
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_transaction_dropped_without_a_commit_is_rolled_back() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                client.batch_execute("CREATE TABLE rolled (a int)").await?;
                {
                    let transaction = client.transaction().await?;
                    transaction
                        .execute("INSERT INTO rolled VALUES (1)", &[])
                        .await?;
                }
                let row = client
                    .query_one("SELECT count(*)::int8 AS n FROM rolled", &[])
                    .await?;
                assert_eq!(row.try_get::<_, i64>("n")?, 0);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn when_preparing_again_fails_the_first_error_is_the_answer() {
        let database = database().await;
        database
            .pool()
            .run(async |client| {
                client
                    .batch_execute("CREATE TABLE twice (a int); INSERT INTO twice VALUES (1)")
                    .await?;
                const READ: &str = "SELECT * FROM twice";
                client.query_one(READ, &[]).await?;
                client
                    .batch_execute("ALTER TABLE twice ADD COLUMN b int")
                    .await?;
                // A real first error, `0A000`, from the kept statement; a real
                // second one, from a text that cannot be prepared.
                let kept = client.statement_for_test(READ).await?;
                let first = client.unprepared().query_one(&kept, &[]).await.unwrap_err();
                assert!(table_changed(&first));
                let second = client.unprepared().prepare("SELECT * FROM nowhere").await;
                let answer = prepared_again(first, second);
                let error = answer.err().unwrap();
                assert!(
                    table_changed(&error),
                    "the first error, not the preparing's"
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}
