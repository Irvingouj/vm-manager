//! A small bounded pool of Postgres connections.
//!
//! Written here rather than taken from a crate because the program needs
//! three things a general pool hides: each connection's background task
//! owned by the connection (ended when it is dropped, never detached); a
//! timeout on every wait (checkout, connect, and the whole operation); and,
//! for later tickets, a pool per database and Access level with the same
//! small interface. It is one type and one method, [`Pool::run`].
//!
//! A connection is handed back only when the operation finished within its
//! time and the connection is still open. One that timed out is dropped
//! (its task ends with it), since what it was in the middle of is unknown.

use std::time::Duration;

use crate::task::OwnedTask;
use parking_lot::Mutex;
use tokio::sync::Semaphore;
use tokio_postgres::{Config, NoTls};

use super::prepared::Client;

use super::DbError;
use crate::log;

/// How long a connection sits idle before the first keepalive probe goes out.
/// With [`KEEPALIVE_INTERVAL`] and [`KEEPALIVE_RETRIES`] a peer that went
/// away without a close or a reset (a dropped network path) is found at the
/// latest `15 + 3 * 5 = 30` seconds after its last answer, well inside a
/// minute; `tokio-postgres`'s default is 2 hours, so a pooled connection
/// that died quietly would be reused and its operation would wait the whole
/// operation limit (ADR 0038, "The pool stays ours").
const KEEPALIVE_IDLE: Duration = Duration::from_secs(15);
/// The time between keepalive probes once the first has gone unanswered.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// How many probes go unanswered before the kernel ends the connection.
const KEEPALIVE_RETRIES: u32 = 3;
/// How long sent data may stay unacknowledged before the kernel ends the
/// connection (Linux's `TCP_USER_TIMEOUT`; `tokio-postgres` ignores it
/// elsewhere): a connection with a request in flight on a dead path ends
/// inside this time and not at the operation's 20 seconds.
const TCP_USER_TIMEOUT: Duration = Duration::from_secs(30);

/// Has the kernel notice a peer that is gone: TCP keepalive probes on an idle
/// connection and a limit on unacknowledged data, so that the connection task
/// ends, `is_closed()` turns true and [`Pool`] does not hand the connection
/// out again. Every connection the program opens to a Postgres server goes
/// through here: the platform database (`DatabaseAddress::config`), an own
/// database's migration and platform roles (`own_db/provision.rs`) and the
/// relay's (`own_db/relay.rs`). The platform's address is a URL with no
/// query, so the operator has no setting of these to keep; they are chosen
/// here and are not a setting (a technical bound). They do nothing on a Unix
/// socket.
pub(crate) fn detect_dead_peers(config: &mut Config) -> &mut Config {
    config
        .keepalives(true)
        .keepalives_idle(KEEPALIVE_IDLE)
        .keepalives_interval(KEEPALIVE_INTERVAL)
        .keepalives_retries(KEEPALIVE_RETRIES)
        .tcp_user_timeout(TCP_USER_TIMEOUT)
}

/// The pool's bounds. Each is a bound on connections or on time.
#[derive(Clone, Debug)]
pub struct PoolLimits {
    /// Connections open at once, idle or in use.
    pub size: usize,
    /// The longest an operation waits for a free connection.
    pub checkout: Duration,
    /// The longest opening a connection may take, login included.
    pub connect: Duration,
    /// The longest one operation may take once it has its connection.
    pub operation: Duration,
}

impl Default for PoolLimits {
    fn default() -> Self {
        Self {
            size: 16,
            checkout: Duration::from_secs(5),
            connect: Duration::from_secs(5),
            operation: Duration::from_secs(20),
        }
    }
}

/// One open connection and the task that drives it.
pub(crate) struct Connection {
    /// Owned: aborted when the connection is dropped, before the client
    /// (a field is dropped in the order it is declared). It ends by itself
    /// when the client is dropped or the server closes the connection.
    _task: OwnedTask,
    client: Client,
}

impl Connection {
    /// Opens a connection within `limit`.
    pub(crate) async fn open(config: &Config, limit: Duration) -> Result<Self, DbError> {
        let (client, connection) = tokio::time::timeout(limit, config.connect(NoTls))
            .await
            .map_err(|_| DbError::timed_out("opening a connection", limit))?
            .map_err(|error| {
                // The socket's own connect timeout (the config's, the same
                // limit) is that limit passing too, not a lost connection.
                let socket_timed_out = std::error::Error::source(&error)
                    .and_then(|source| source.downcast_ref::<std::io::Error>())
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::TimedOut);
                if socket_timed_out {
                    DbError::timed_out("opening a connection", limit)
                } else {
                    DbError::from(error)
                }
            })?;
        let task = OwnedTask::spawn(async move {
            if let Err(error) = connection.await {
                log::report(&PlatformDatabaseConnectionEnded {
                    error: DbError::from(error).to_string(),
                });
            }
        });
        Ok(Self {
            _task: task,
            client: Client::new(client),
        })
    }

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    pub(crate) fn client_mut(&mut self) -> &mut Client {
        &mut self.client
    }
}

/// A bounded pool of connections to one database as one role.
pub struct Pool {
    /// Holds the password; never printed (no `Debug` on this type).
    config: Config,
    limits: PoolLimits,
    /// Bound: `limits.size` permits, one per connection open or being
    /// opened. When all are taken an operation waits up to
    /// `limits.checkout`, then fails.
    permits: Semaphore,
    /// Connections not in use. At most `limits.size`, since each one
    /// stands for a permit given back.
    idle: Mutex<Vec<Connection>>,
}

enum Reuse {
    Return,
    Disconnect,
}

impl Pool {
    /// The sole retention worker changes role outside a transaction for
    /// DROP DATABASE. Never return this connection to the idle pool.
    pub(crate) async fn maintenance(&self) -> Result<Connection, DbError> {
        Connection::open(&self.config, self.limits.connect).await
    }

    /// One disposable retirement connection, authenticated as the installer.
    /// Pin name resolution before executing anything in the own database.
    pub(crate) async fn retirement_target(
        &self,
        database: &str,
        limit: Duration,
    ) -> Result<Connection, DbError> {
        let mut config = self.config.clone();
        config.dbname(database).options(super::startup_options(
            super::SearchPath::Pinned,
            Some(limit),
        ));
        Connection::open(&config, self.limits.connect).await
    }

    pub(crate) fn new(config: Config, limits: PoolLimits, first: Option<Connection>) -> Self {
        let size = limits.size.max(1);
        let mut idle = Vec::with_capacity(size);
        idle.extend(first);
        Self {
            config,
            limits,
            permits: Semaphore::new(size),
            idle: Mutex::new(idle),
        }
    }

    /// Runs `operation` on a connection of the pool, within the pool's
    /// time limits, and hands the connection back if it is still good.
    pub async fn run<T>(
        &self,
        operation: impl AsyncFnOnce(&mut Client) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        self.run_with(Reuse::Return, operation).await
    }

    /// For session-level state (such as a lock around CREATE DATABASE):
    /// keep the same checkout and operation limits, always disconnect.
    pub(crate) async fn run_disposable<T>(
        &self,
        operation: impl AsyncFnOnce(&mut Client) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        self.run_with(Reuse::Disconnect, operation).await
    }

    async fn run_with<T>(
        &self,
        reuse: Reuse,
        operation: impl AsyncFnOnce(&mut Client) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let checkout = self.limits.checkout;
        let _permit = tokio::time::timeout(checkout, self.permits.acquire())
            .await
            .map_err(|_| DbError::timed_out("waiting for a free connection", checkout))?
            .map_err(|_| DbError::closed())?;
        let mut connection = match self.take_idle() {
            Some(connection) => connection,
            None => Connection::open(&self.config, self.limits.connect).await?,
        };
        let limit = self.limits.operation;
        match tokio::time::timeout(limit, operation(&mut connection.client)).await {
            Ok(result) => {
                if matches!(reuse, Reuse::Return) && !connection.client.is_closed() {
                    self.give_back(connection);
                }
                result
            }
            Err(_) => Err(DbError::timed_out("an operation", limit)),
        }
    }

    fn take_idle(&self) -> Option<Connection> {
        let mut idle = self.idle.lock();
        while let Some(connection) = idle.pop() {
            if !connection.client.is_closed() {
                return Some(connection);
            }
        }
        None
    }

    fn give_back(&self, connection: Connection) {
        self.idle.lock().push(connection);
    }
}

log::record_type! {
    /// A connection of the platform database's pool ended.
    PlatformDatabaseConnectionEnded = "platform-database-connection-ended", Warn { error: String }
}
