//! A connection's client, with a prepared statement kept for each fixed text
//! it sends (ADR 0038, "Prepared statements").
//!
//! `tokio_postgres::Client::query("text", ..)` prepares the text on every
//! call (Parse and Describe, then Bind and Execute: two round trips).
//! [`Client`] answers the same four methods, `query`, `query_one`,
//! `query_opt` and `execute`, but takes the text as a `&'static str`, a
//! literal or a `const`, prepares it once on this connection and sends the
//! prepared statement after that (one round trip). A text built at run time
//! (a [`super::Statement`] or a [`super::Verbatim`], which may hold a
//! verifier) is not `'static` and does not compile here: it is sent through
//! [`Client::unprepared`], which prepares it for the one call and keeps
//! nothing. Everything else of `tokio_postgres::Client` is reached by
//! `Deref`.
//!
//! The cache is the client's own field: it goes with the connection when the
//! connection is dropped or replaced, and no other connection sees it.
//!
//! Bound: [`MOST_PREPARED`] texts. When it is full a further text is
//! prepared for the one call and not kept, as it was before this cache.
//! Every text is a `&'static str` of this program, so the number of texts
//! that can ever be asked for is the number of statements in the program.
//!
//! After a migration a prepared `SELECT *` may no longer have the columns it
//! had: Postgres answers `0A000` ("cached plan must not change result
//! type"). The text is then forgotten, prepared again and sent once more; the
//! error came at Bind, before anything was run, so the second send cannot do
//! a thing twice. A second `0A000` is the caller's error.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};

use parking_lot::Mutex;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Error, Row, Statement};

/// The most texts one connection keeps prepared.
pub(crate) const MOST_PREPARED: usize = 512;

type Params<'a> = &'a [&'a (dyn ToSql + Sync)];

/// A `tokio_postgres::Client` and the statements prepared on it.
pub struct Client {
    inner: tokio_postgres::Client,
    /// At most [`MOST_PREPARED`] entries. Never held across an `await`.
    prepared: Mutex<HashMap<&'static str, Statement>>,
}

impl Client {
    pub(crate) fn new(inner: tokio_postgres::Client) -> Self {
        Self {
            inner,
            prepared: Mutex::new(HashMap::new()),
        }
    }

    /// The client as `tokio_postgres` has it: a text sent through it is
    /// prepared for that call and not kept. For text built at run time.
    pub(crate) fn unprepared(&self) -> &tokio_postgres::Client {
        &self.inner
    }

    /// How many texts are prepared on this connection.
    #[cfg(test)]
    pub(crate) fn prepared_count(&self) -> usize {
        self.prepared.lock().len()
    }

    /// The statement for `text`: the kept one, or a new one, kept when there
    /// is room.
    async fn statement(&self, text: &'static str) -> Result<Statement, Error> {
        if let Some(kept) = self.prepared.lock().get(text) {
            return Ok(kept.clone());
        }
        let made = self.inner.prepare(text).await?;
        self.keep(text, &made);
        Ok(made)
    }

    fn keep(&self, text: &'static str, made: &Statement) {
        let mut prepared = self.prepared.lock();
        if prepared.len() < MOST_PREPARED || prepared.contains_key(text) {
            // A cheap handle on the same statement (an `Arc` inside).
            prepared.insert(text, made.clone());
        }
    }

    /// A new statement for `text`, after the kept one no longer fits the
    /// table (see the module's text).
    async fn replaced(&self, text: &'static str) -> Result<Statement, Error> {
        self.prepared.lock().remove(text);
        let made = self.inner.prepare(text).await?;
        self.keep(text, &made);
        Ok(made)
    }

    pub async fn query(&self, text: &'static str, params: Params<'_>) -> Result<Vec<Row>, Error> {
        let statement = self.statement(text).await?;
        match self.inner.query(&statement, params).await {
            Err(error) if table_changed(&error) => {
                let made = self.replaced(text).await?;
                self.inner.query(&made, params).await
            }
            other => other,
        }
    }

    pub async fn query_one(&self, text: &'static str, params: Params<'_>) -> Result<Row, Error> {
        let statement = self.statement(text).await?;
        match self.inner.query_one(&statement, params).await {
            Err(error) if table_changed(&error) => {
                let made = self.replaced(text).await?;
                self.inner.query_one(&made, params).await
            }
            other => other,
        }
    }

    pub async fn query_opt(
        &self,
        text: &'static str,
        params: Params<'_>,
    ) -> Result<Option<Row>, Error> {
        let statement = self.statement(text).await?;
        match self.inner.query_opt(&statement, params).await {
            Err(error) if table_changed(&error) => {
                let made = self.replaced(text).await?;
                self.inner.query_opt(&made, params).await
            }
            other => other,
        }
    }

    pub async fn execute(&self, text: &'static str, params: Params<'_>) -> Result<u64, Error> {
        let statement = self.statement(text).await?;
        match self.inner.execute(&statement, params).await {
            Err(error) if table_changed(&error) => {
                let made = self.replaced(text).await?;
                self.inner.execute(&made, params).await
            }
            other => other,
        }
    }
}

/// Postgres says a kept statement's answer no longer has the columns it had
/// (`0A000`, "cached plan must not change result type").
fn table_changed(error: &Error) -> bool {
    error.code() == Some(&SqlState::FEATURE_NOT_SUPPORTED)
}

impl Deref for Client {
    type Target = tokio_postgres::Client;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Client {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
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
}
