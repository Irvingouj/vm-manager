//! One connection to a shared database, spoken to in Postgres's protocol
//! directly (messages from `postgres-protocol`, the crate tokio-postgres is
//! built on), because the executor needs what a general client hides:
//! results in text, as the server prints them; the extended protocol for
//! Application SQL, so that one string is one statement; a byte and row
//! count kept while the result arrives, with a message too large for what
//! is left of the byte limit refused from its header, before its body is
//! read; and the cancel key, to stop a statement from outside.
//!
//! Nothing here holds or reports the connection's host, port, database,
//! role or password: [`WireError`] is a kind, never a message.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::{Buf, BufMut, BytesMut};
use fallible_iterator::FallibleIterator;
use postgres_protocol::IsNull;
use postgres_protocol::authentication::md5_hash;
use postgres_protocol::authentication::sasl::{ChannelBinding, SCRAM_SHA_256, ScramSha256};
use postgres_protocol::message::backend::{
    DataRowBody, ErrorResponseBody, Header, Message, RowDescriptionBody,
};
use postgres_protocol::message::frontend;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::shares::Holding;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_postgres::error::SqlState;

use super::oid;
use super::{Cancelled, GRACE};
use super::{
    Failure, Finish, IdentityKey, Isolation, Label, LabelActor, Level, Limit, Param, Rows,
    RunLimits, Target, Values, identity,
};
use crate::open::Open;

/// The largest message other than a row that is read. A larger one is a
/// protocol error and the connection is closed.
const MAX_MESSAGE: usize = 1024 * 1024;

/// How much is read from the socket at a time, at most.
const READ_CHUNK: usize = 64 * 1024;

/// How a read-write transaction on an own database is committed
/// (blackbox/CONTRACT.md, "What a migration leaves behind: Checked before
/// every commit that could carry a change"; ADR 0017), in one simple query
/// so that nothing of the Application's can run between the check and the
/// commit: deferred constraints made immediate (their triggers run now, not
/// after the check), every cursor closed (one declared `WITH HOLD` would
/// run its query at the commit), then `vm.before_commit()`, which raises
/// `VM004` while the session holds a lock that only a change of structure
/// or capture takes. A statement that fails skips the rest, `COMMIT`
/// included: the transaction is left aborted and rolled back.
const CHECKED_COMMIT: &str =
    "SET CONSTRAINTS ALL IMMEDIATE; CLOSE ALL; SELECT vm.before_commit(); COMMIT";

/// What clears an own database's runtime session before its connection
/// returns to the pool. It is the sequence of `DISCARD ALL` except
/// `DISCARD PLANS`: settings and search path, temp tables, prepared
/// statements, cursors, session advisory locks, `LISTEN` and any role change
/// still go, while cached function plans stay. Shared Resource pools send
/// `DISCARD ALL`, which clears every cached plan too.
///
/// `DISCARD ALL` makes the next transaction re-plan every statement of
/// `vm.attached()` and its helpers (the first single-row verification);
/// schema changes still invalidate plans through Postgres's shared cache.
const RESET_SESSION: &str = "SET SESSION AUTHORIZATION DEFAULT; \
     RESET ALL; DEALLOCATE ALL; CLOSE ALL; UNLISTEN *; \
     SELECT pg_catalog.pg_advisory_unlock_all(); DISCARD TEMP; DISCARD SEQUENCES";

/// What went wrong with a connection. A kind only: it carries nothing of
/// the connection, so it can be logged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.describe())]
pub(super) enum WireError {
    /// The network failed, or the server closed the connection.
    Io,
    /// Waiting took longer than its limit.
    TimedOut,
    /// The server sent what the protocol does not allow here.
    Protocol,
    /// SQLSTATE 28P01 before AuthenticationOk.
    InvalidPassword,
    /// The server refused the role or its password, or the role may not
    /// connect to the database (SQLSTATE class 28, and 42501).
    Refused,
    /// The server answered the login with another error: too many
    /// connections, a server that is starting or stopping.
    NotNow,
    /// The database of the connection does not exist (SQLSTATE 3D000).
    NoSuchDatabase,
    /// The server asked for a way of signing in this client does not have.
    Unsupported,
}

impl WireError {
    /// For the program's log.
    pub(super) fn describe(self) -> &'static str {
        match self {
            Self::Io => "the connection failed or was closed",
            Self::TimedOut => "the shared database did not answer in time",
            Self::Protocol => "the shared database sent something unexpected",
            Self::Refused | Self::InvalidPassword => {
                "the shared database refused the Resource's login"
            }
            Self::NotNow => "the shared database did not take the connection now",
            Self::NoSuchDatabase => "the shared database has no database of that name",
            Self::Unsupported => {
                "the shared database asks for a way of signing in the platform does not support"
            }
        }
    }
}

fn io(_: std::io::Error) -> WireError {
    WireError::Io
}

fn protocol<E>(_: E) -> WireError {
    WireError::Protocol
}

/// A message read, or the header of one too large to read.
enum Incoming {
    Message(Message),
    /// Its body is being discarded as it arrives.
    Oversized {
        tag: u8,
    },
}

/// One operation: the Application's statement, its parameters, the level
/// of its transaction and its identity label; on an own database, the keys
/// its signed identity is attached with.
pub(super) struct Operation<'a> {
    pub(super) level: Level,
    pub(super) sql: &'a str,
    pub(super) params: &'a [Param],
    pub(super) values: Values,
    pub(super) label: Label<'a>,
    pub(super) own: Option<Keyed<'a>>,
    /// What the result is counted against as its rows arrive: an
    /// Application's share and the program's bound of results held
    /// (blackbox/CONTRACT.md, "What the program holds of results at once");
    /// `None` for a statement of the program's own.
    pub(super) results: Option<&'a Holding>,
}

/// The key exchange and the Application statement share this deadline,
/// including a retry before any reply on an idle connection.
pub(super) struct Keyed<'a> {
    pub(super) key: &'a IdentityKey,
    pub(super) deadline: Instant,
}

/// The begin of a transaction that stays open for statements sent one at a
/// time (blackbox/CONTRACT.md, "Transactions"): its level and isolation, its
/// label, and on an own database the keys its identity is attached with.
pub(super) struct Begin<'a> {
    pub(super) level: Level,
    pub(super) isolation: Option<Isolation>,
    pub(super) label: Label<'a>,
    pub(super) key: Option<&'a IdentityKey>,
}

/// One statement in a transaction already begun.
pub(super) struct Statement<'a> {
    pub(super) sql: &'a str,
    pub(super) params: &'a [Param],
    pub(super) values: Values,
    /// As [`Operation::results`].
    pub(super) results: Option<&'a Holding>,
}

/// Why the transaction's key, or a transaction's begin, could not be had.
#[derive(Debug, thiserror::Error)]
pub(super) enum Exchange {
    /// The connection closed before any reply to the host's setup.
    #[error("the connection failed before the server answered")]
    Stale,
    /// Only an explicit begin can replace this session within its deadline.
    #[error("the server closed the session before answering the begin")]
    Shutdown,
    /// The server answered with an error (its SQLSTATE is not read).
    #[error("the server answered with an error")]
    Refused,
    /// The begin did not end within its limit.
    #[error("the begin did not end within its limit")]
    TimedOut,
    /// Anything else: the connection is not to be used again.
    #[error("the connection is not to be used again")]
    Failed,
}

/// How reading an answer ended.
enum Answered {
    /// The server is ready again, with this transaction status.
    Ready(u8),
    /// The statement was stopped or the connection failed: the whole run.
    Over(Run),
}

/// How one operation went on the connection.
pub(super) struct Run {
    /// The answer, or why there is none.
    pub(super) result: Result<Rows, Failure>,
    /// When the Application's statement was sent; `None` if it was not.
    pub(super) sent: Option<Instant>,
    /// When it ended.
    pub(super) ended: Instant,
    /// What is left of the connection.
    pub(super) left: Left,
    /// The connection did not come back within the grace after a cancel:
    /// it must be ended from outside.
    pub(super) stuck: Option<Stuck>,
}

/// When a statement's time is up, and what its cancel is for then.
#[derive(Clone, Copy, Debug)]
struct Deadline {
    at: Instant,
    reason: Cancelled,
}

/// A statement that did not come back within [`GRACE`] after its cancel:
/// its backend, and why it was cancelled.
#[derive(Clone, Copy, Debug)]
pub(super) struct Stuck {
    pub(super) process_id: i32,
    pub(super) reason: Cancelled,
}

/// How a transaction ended, and what is left of its connection ([`Left::Closed`]
/// or [`Left::Reusable`]).
pub(super) struct TransactionEnded {
    pub result: Result<(), Failure>,
    pub left: Left,
}

/// What is left of a connection after an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Left {
    /// Not to be used again.
    Closed,
    /// The connection failed before the server answered anything: it was
    /// probably closed while idle, and the statement may be tried on a new
    /// one.
    Stale,
    /// Clean: it may serve another operation (a transaction left open, with
    /// its next statement).
    Reusable,
    /// In a transaction left open ([`Connection::statement`]): Postgres has
    /// it aborted, after a statement it refused; usable for the rest.
    Aborted,
}

impl Left {
    /// Whether the connection may serve another operation.
    pub(super) fn is_reusable(self) -> bool {
        matches!(self, Self::Reusable | Self::Aborted)
    }
}

/// Whether a transaction's ending is the host's own checked commit (a
/// read-write transaction on an own database, blackbox/CONTRACT.md, "What a
/// migration leaves behind").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Checking {
    Unchecked,
    Checked,
}

impl Checking {
    fn is_checked(self) -> bool {
        self == Self::Checked
    }
}

/// Whether the server has answered anything yet, so that a failure now is
/// not a stale connection's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Heard {
    Nothing,
    Something,
}

/// What a connection sends after ending a transaction before it may return
/// to its pool. Shared Resource pools discard every cached plan; an own
/// database's runtime pool keeps cached function plans and clears its
/// session state selectively.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reset {
    DiscardAll,
    KeepFunctionPlans,
}

pub(super) struct Connection {
    stream: TcpStream,
    /// The pool's session reset strategy for when a transaction ends.
    reset: Reset,
    /// Bytes read and not yet taken as a message. At most one message under
    /// its limit plus one [`READ_CHUNK`]: more is read only when the
    /// message at its front is incomplete.
    buffer: BytesMut,
    /// What is left of the body of an oversized message, to discard.
    skip: usize,
    /// Where the server is, for a cancel request.
    peer: SocketAddr,
    /// The cancel key.
    process_id: Option<i32>,
    secret_key: i32,
}

impl Connection {
    /// Connects and logs in, within `limit`.
    pub(super) async fn open(
        target: &Target,
        limit: Duration,
        reset: Reset,
    ) -> Result<Self, WireError> {
        timeout(limit, Self::open_now(target, reset))
            .await
            .map_err(|_| WireError::TimedOut)?
    }

    /// The pool supplies the outer deadline when a login can be repaired.
    pub(super) async fn open_now(target: &Target, reset: Reset) -> Result<Self, WireError> {
        let stream = TcpStream::connect((target.host.as_str(), target.port))
            .await
            .map_err(io)?;
        stream.set_nodelay(true).map_err(io)?;
        let peer = stream.peer_addr().map_err(io)?;
        let mut connection = Self {
            stream,
            reset,
            buffer: BytesMut::with_capacity(READ_CHUNK),
            skip: 0,
            peer,
            process_id: None,
            secret_key: 0,
        };
        let mut out = BytesMut::new();
        // The scanner assumes conforming strings. Keep TimeZone and the
        // database's input order (see HOST_FIRST_STATEMENT for DateStyle).
        frontend::startup_message(
            [
                ("user", target.role.as_str()),
                ("database", target.database.as_str()),
                ("client_encoding", "UTF8"),
                ("application_name", "vibe"),
                ("standard_conforming_strings", "on"),
            ],
            &mut out,
        )
        .map_err(protocol)?;
        connection.send(&mut out).await?;
        let password = target.password.expose().as_bytes();
        let mut scram: Option<ScramSha256> = None;
        let mut authenticated = false;
        loop {
            let Incoming::Message(message) = connection.receive(0).await? else {
                return Err(WireError::Protocol);
            };
            match message {
                Message::AuthenticationOk => authenticated = true,
                Message::ParameterStatus(_) | Message::NoticeResponse(_) => {}
                Message::AuthenticationCleartextPassword => {
                    frontend::password_message(password, &mut out).map_err(protocol)?;
                    connection.send(&mut out).await?;
                }
                Message::AuthenticationMd5Password(body) => {
                    let hash = md5_hash(target.role.as_bytes(), password, body.salt());
                    frontend::password_message(hash.as_bytes(), &mut out).map_err(protocol)?;
                    connection.send(&mut out).await?;
                }
                Message::AuthenticationSasl(body) => {
                    let offered = body
                        .mechanisms()
                        .any(|m| Ok(m == SCRAM_SHA_256))
                        .map_err(protocol)?;
                    if !offered {
                        return Err(WireError::Unsupported);
                    }
                    let exchange = ScramSha256::new(password, ChannelBinding::unsupported());
                    frontend::sasl_initial_response(SCRAM_SHA_256, exchange.message(), &mut out)
                        .map_err(protocol)?;
                    scram = Some(exchange);
                    connection.send(&mut out).await?;
                }
                Message::AuthenticationSaslContinue(body) => {
                    let exchange = scram.as_mut().ok_or(WireError::Protocol)?;
                    exchange.update(body.data()).map_err(protocol)?;
                    frontend::sasl_response(exchange.message(), &mut out).map_err(protocol)?;
                    connection.send(&mut out).await?;
                }
                Message::AuthenticationSaslFinal(body) => {
                    let exchange = scram.as_mut().ok_or(WireError::Protocol)?;
                    // Checks the server's signature: a server that does not
                    // know the password cannot pretend to.
                    exchange.finish(body.data()).map_err(protocol)?;
                }
                Message::BackendKeyData(body) => {
                    connection.process_id = Some(body.process_id());
                    connection.secret_key = body.secret_key();
                }
                Message::ReadyForQuery(_) => return Ok(connection),
                Message::ErrorResponse(body) => {
                    let state = error_code(&body).as_deref().map(SqlState::from_code);
                    return Err(match state {
                        Some(SqlState::INVALID_CATALOG_NAME) => WireError::NoSuchDatabase,
                        Some(SqlState::INVALID_PASSWORD) if !authenticated => {
                            WireError::InvalidPassword
                        }
                        // A role without CONNECT or any class 28 refusal.
                        Some(SqlState::INSUFFICIENT_PRIVILEGE) => WireError::Refused,
                        Some(code) if code.code().starts_with("28") => WireError::Refused,
                        _ => WireError::NotNow,
                    });
                }
                Message::AuthenticationGss
                | Message::AuthenticationKerberosV5
                | Message::AuthenticationScmCredential
                | Message::AuthenticationSspi
                | Message::AuthenticationGssContinue(_) => return Err(WireError::Unsupported),
                _ => return Err(WireError::Protocol),
            }
        }
    }

    /// Writes `out` whole and empties it.
    async fn send(&mut self, out: &mut BytesMut) -> Result<(), WireError> {
        self.stream.write_all(out).await.map_err(io)?;
        out.clear();
        Ok(())
    }

    /// The next message. A row (`D`) whose body is longer than `row_limit`,
    /// or any other message longer than [`MAX_MESSAGE`], is not read: its
    /// header is reported and its body discarded as it arrives.
    async fn receive(&mut self, row_limit: usize) -> Result<Incoming, WireError> {
        loop {
            while self.skip > 0 {
                if self.buffer.is_empty() {
                    self.fill().await?;
                }
                let dropped = self.skip.min(self.buffer.len());
                self.buffer.advance(dropped);
                self.skip -= dropped;
            }
            if let Some(header) = Header::parse(&self.buffer).map_err(protocol)? {
                let length = usize::try_from(header.len()).map_err(protocol)?;
                let body = length.checked_sub(4).ok_or(WireError::Protocol)?;
                let limit = if header.tag() == b'D' {
                    row_limit
                } else {
                    MAX_MESSAGE
                };
                if body > limit {
                    // The tag and the length: five bytes, all here.
                    self.buffer.advance(5);
                    self.skip = body;
                    return Ok(Incoming::Oversized { tag: header.tag() });
                }
                if let Some(message) = Message::parse(&mut self.buffer).map_err(protocol)? {
                    return Ok(Incoming::Message(message));
                }
            }
            self.fill().await?;
        }
    }

    /// Reads what has arrived, up to [`READ_CHUNK`] more than is held.
    async fn fill(&mut self) -> Result<(), WireError> {
        self.buffer.reserve(READ_CHUNK);
        let mut chunk = (&mut self.stream).take(u64::try_from(READ_CHUNK).unwrap_or(u64::MAX));
        let read = chunk.read_buf(&mut self.buffer).await.map_err(io)?;
        if read == 0 {
            return Err(WireError::Io);
        }
        Ok(())
    }

    /// Runs one operation as one transaction (ADR 0013), in one write
    /// on a shared database, two on an own database: `BEGIN READ ONLY`
    /// at [`Level::Read`] or `BEGIN READ WRITE` at [`Level::Write`];
    /// the host's own first statement,
    /// which sets the identity label (its values as parameters); then the
    /// Application's statement over the extended protocol. If the host's
    /// part fails, the Application's statement is skipped. Then, when the
    /// statement ended on its own, the transaction is ended, `COMMIT` if
    /// the statement succeeded and `ROLLBACK` if it failed, together with
    /// the pool's reset (`DISCARD ALL` for a shared Resource, or
    /// [`RESET_SESSION`] for an own database); the connection is reusable
    /// only if both were answered without error and it is idle again. A
    /// `COMMIT` that fails turns the answer into that failure.
    ///
    /// The limits of `limits` are kept here: rows and bytes are counted as
    /// the result arrives; the statement has `limits.statement` from when
    /// it is sent (from the key exchange on an own database). Past any
    /// limit the statement is cancelled, its transaction rolled back,
    /// and the connection is never reused (a
    /// cancel may still be on its way). If it does not come back within
    /// [`GRACE`], it is reported stuck. Nothing is committed unless
    /// the host sends `COMMIT`, so a connection dropped at any point rolls
    /// its transaction back.
    ///
    /// On an own database (a key, and a label with an actor) the host's
    /// part takes one more round trip, before the Application's statement:
    /// `BEGIN` and a first statement that sets the label and answers the
    /// transaction's key (`vm.transaction_key()`) are sent with a Sync; the
    /// host then signs the identity over that key ([`IdentityKey::attach`])
    /// and sends it as `vm.ctx`, as a parameter, together with the
    /// Application's statement. Nothing of the keys is sent.
    pub(super) async fn operate(&mut self, operation: &Operation<'_>, limits: &RunLimits) -> Run {
        let mut out = BytesMut::new();
        let host_left = if let Some(own) = &operation.own {
            let send = self.send_keyed(operation, own, &mut out);
            match timeout_at(own.deadline, send).await {
                Ok(Ok(())) => 1,
                Ok(Err(Exchange::Stale)) => {
                    return self.ended(Err(Failure::Unavailable), None, Left::Stale);
                }
                Ok(Err(Exchange::TimedOut)) => {
                    // Setup is idle in a transaction. Closing rolls it back.
                    return self.ended(Err(Failure::Limit(Limit::Time)), None, Left::Closed);
                }
                Err(_) => {
                    // No complete Application statement was sent. Cancel
                    // the setup and keep duration null in the Operation log.
                    let stuck = self.halt(Cancelled::Time).await;
                    return Run {
                        stuck,
                        ..self.ended(Err(Failure::Limit(Limit::Time)), None, Left::Closed)
                    };
                }
                Ok(Err(_)) => return self.ended(Err(Failure::Unavailable), None, Left::Closed),
            }
        } else {
            if encode_operation(operation, &mut out).is_err() {
                return self.ended(Err(Failure::Unavailable), None, Left::Closed);
            }
            if self.send(&mut out).await.is_err() {
                return self.ended(Err(Failure::Unavailable), None, Left::Stale);
            }
            2
        };
        let sent = Instant::now();
        let deadline = operation
            .own
            .as_ref()
            .map_or(sent + limits.statement, |own| own.deadline);
        let mut result = Reading::new(limits, host_left, operation.values, operation.results);
        // After the key's round trip, the server has answered already.
        let heard = if host_left < 2 {
            Heard::Something
        } else {
            Heard::Nothing
        };
        let status = match self
            .read_answer(
                &mut result,
                &mut out,
                sent,
                Deadline {
                    at: deadline,
                    reason: Cancelled::Time,
                },
                heard,
            )
            .await
        {
            Answered::Ready(status) => status,
            Answered::Over(run) => return run,
        };
        let statement_ended = Instant::now();
        // A buffered answer can complete without yielding to the timer.
        // Decide before sending COMMIT; its reply has its own grace.
        if operation.own.is_some()
            && deadline
                .saturating_duration_since(statement_ended)
                .is_zero()
        {
            return self.ended(Err(Failure::Limit(Limit::Time)), Some(sent), Left::Closed);
        }
        let result = result.finish();
        // The statement ran, or Postgres refused it: the connection is as
        // good as before, once its transaction is ended and its session
        // state discarded. Otherwise (the host's own part failed, or the
        // server is somewhere unexpected) it is closed, which rolls back.
        let ran_or_refused = matches!(result, Ok(_) | Err(Failure::Database { .. }));
        if !(matches!(status, b'T' | b'E' | b'I') && ran_or_refused) {
            return self.ended(result, Some(sent), Left::Closed);
        }
        let finish = if result.is_ok() {
            Finish::Commit
        } else {
            Finish::Rollback
        };
        // A write on an own database is committed only after the check
        // (blackbox/CONTRACT.md, "What a migration leaves behind").
        let checking = if operation.own.is_some() && operation.level == Level::Write {
            Checking::Checked
        } else {
            Checking::Unchecked
        };
        let ended = self.end_transaction(finish, checking, GRACE).await;
        let result = match (result, ended.result) {
            (Ok(_), Err(failure)) => Err(failure),
            (result, _) => result,
        };
        Run {
            ended: statement_ended,
            ..self.ended(result, Some(sent), ended.left)
        }
    }

    /// Reads the answer to what was sent at `sent`, until the server is
    /// ready again: its transaction status ([`Answered::Ready`]). Past `deadline`, or past the row
    /// or byte limit, the statement is stopped ([`Connection::stop`]); a
    /// connection that fails is given up. Either way the run is answered
    /// whole, as [`Answered::Over`]. `heard`: the server has answered something
    /// already (so a failure now is not a stale connection's).
    async fn read_answer(
        &mut self,
        result: &mut Reading<'_>,
        out: &mut BytesMut,
        sent: Instant,
        deadline: Deadline,
        heard: Heard,
    ) -> Answered {
        let Deadline {
            at: deadline,
            reason: at_deadline,
        } = deadline;
        let mut answered = heard == Heard::Something;
        loop {
            let row_limit = result.bytes_left();
            let incoming = match timeout_at(deadline, self.receive(row_limit)).await {
                Ok(Ok(incoming)) => incoming,
                Ok(Err(_)) => {
                    let failure = Err(Failure::Unavailable);
                    return Answered::Over(Run {
                        left: if answered { Left::Closed } else { Left::Stale },
                        ..self.ended(
                            failure,
                            if answered { Some(sent) } else { None },
                            Left::Closed,
                        )
                    });
                }
                Err(_) => {
                    return Answered::Over(
                        self.stop(Failure::Limit(Limit::Time), at_deadline, sent)
                            .await,
                    );
                }
            };
            answered = true;
            match result.take(incoming, out) {
                Step::Go => {}
                Step::Reply => {
                    if self.send(out).await.is_err() {
                        return Answered::Over(self.ended(
                            Err(Failure::Unavailable),
                            Some(sent),
                            Left::Closed,
                        ));
                    }
                }
                Step::Ready(status) => return Answered::Ready(status),
                Step::Limit(limit) => {
                    return Answered::Over(
                        self.stop(Failure::Limit(limit), Cancelled::of_limit(limit), sent)
                            .await,
                    );
                }
                // Cancelled as at a limit (its reason in the program's log
                // the bytes'), answered `unavailable`: no limit of the
                // request's.
                Step::Full => {
                    return Answered::Over(
                        self.stop(Failure::Unavailable, Cancelled::Bytes, sent)
                            .await,
                    );
                }
                Step::Broken => {
                    return Answered::Over(self.ended(
                        Err(Failure::Unavailable),
                        Some(sent),
                        Left::Closed,
                    ));
                }
            }
        }
    }

    /// Begins a transaction that stays open (blackbox/CONTRACT.md,
    /// "Transactions"), by `deadline`: `BEGIN` with its level and
    /// isolation, and the host's first statement, which sets the label. On
    /// an own database (a key, and a label with an actor) the identity is
    /// attached too, as in [`Connection::operate`]: it is transaction-local,
    /// so it holds until the transaction ends. Succeeds only when everything
    /// was answered without an error and the server is in the transaction.
    pub(super) async fn begin_transaction(
        &mut self,
        begin: &Begin<'_>,
        deadline: Instant,
    ) -> Result<Option<String>, Exchange> {
        let exchange = async {
            let mut out = BytesMut::new();
            let attached = match (begin.key, begin.label.actor) {
                (Some(key), Some(actor)) => {
                    let transaction_key = self
                        .transaction_key(begin.level, begin.isolation, begin.label)
                        .await?;
                    let label = begin.label;
                    let who = identity(
                        label.user,
                        label.application,
                        actor,
                        Some(label.request),
                        None,
                    )
                    .map_err(|_| Exchange::Failed)?;
                    let ctx = key.attach(&transaction_key, &who);
                    encode_host(HOST_ATTACH, &[ctx.as_str()], &mut out)
                        .map_err(|_| Exchange::Failed)?;
                    Some(transaction_key)
                }
                _ => {
                    encode_labelled_begin(begin.level, begin.isolation, begin.label, &mut out)
                        .map_err(|_| Exchange::Failed)?;
                    None
                }
            };
            let answered = attached.is_some();
            frontend::sync(&mut out);
            self.send(&mut out).await.map_err(|_| {
                if answered {
                    Exchange::Failed
                } else {
                    Exchange::Stale
                }
            })?;
            match self
                .host_answer(if answered {
                    Heard::Something
                } else {
                    Heard::Nothing
                })
                .await?
            {
                b'T' => Ok(attached),
                _ => Err(Exchange::Failed),
            }
        };
        timeout_at(deadline, exchange)
            .await
            .map_err(|_| Exchange::TimedOut)?
    }

    /// Begins a transaction at `level` and `isolation` with nothing else in
    /// it: the `BEGIN` alone, no label, within `limit`. Succeeds only when
    /// it was answered without an error and the server is in the
    /// transaction.
    pub(super) async fn begin_plain(
        &mut self,
        level: Level,
        isolation: Option<Isolation>,
        limit: Duration,
    ) -> Result<(), Exchange> {
        let exchange = async {
            let mut out = BytesMut::new();
            encode_host(begin_of(level, isolation), &[], &mut out).map_err(|_| Exchange::Failed)?;
            frontend::sync(&mut out);
            self.send(&mut out).await.map_err(|_| Exchange::Stale)?;
            match self.host_answer(Heard::Nothing).await? {
                b'T' => Ok(()),
                _ => Err(Exchange::Failed),
            }
        };
        timeout(limit, exchange)
            .await
            .map_err(|_| Exchange::Failed)?
    }

    /// Postgres can send a final ErrorResponse before closing an idle socket.
    /// Only recognize it before the first setup reply, while no Application
    /// statement or transaction ending has been sent.
    async fn setup_reply(&mut self, heard: &mut Heard) -> Result<Incoming, Exchange> {
        let incoming = match self.receive(MAX_MESSAGE).await {
            Ok(incoming) => incoming,
            Err(_) if *heard == Heard::Nothing => return Err(Exchange::Stale),
            Err(_) => return Err(Exchange::Failed),
        };
        if *heard == Heard::Nothing
            && let Incoming::Message(Message::ErrorResponse(body)) = &incoming
            && matches!(
                error_code(body).as_deref().map(SqlState::from_code),
                Some(
                    SqlState::ADMIN_SHUTDOWN
                        | SqlState::CRASH_SHUTDOWN
                        | SqlState::DATABASE_DROPPED
                        | SqlState::IDLE_SESSION_TIMEOUT
                )
            )
        {
            return Err(Exchange::Shutdown);
        }
        *heard = Heard::Something;
        Ok(incoming)
    }

    /// Reads the answer to statements of the host's own, up to the Sync:
    /// the transaction status, or `Failed` if any of them failed.
    async fn host_answer(&mut self, mut heard: Heard) -> Result<u8, Exchange> {
        let mut failed = false;
        loop {
            match self.setup_reply(&mut heard).await? {
                Incoming::Message(Message::ReadyForQuery(body)) if !failed => {
                    return Ok(body.status());
                }
                Incoming::Message(Message::ReadyForQuery(_)) => return Err(Exchange::Refused),
                Incoming::Message(Message::ErrorResponse(_)) | Incoming::Oversized { .. } => {
                    failed = true;
                }
                Incoming::Message(_) => {}
            }
        }
    }

    /// Runs one statement in the transaction begun on this connection
    /// ([`Connection::begin_transaction`]), under the limits of `limits`,
    /// its time cut at `cap` if that comes first. `reusable` in the answer
    /// means the transaction is still open and the connection usable for
    /// its next statement, `aborted` that Postgres has it aborted. Past a
    /// limit the statement is stopped as in [`Connection::operate`] (its
    /// transaction rolled back), and the connection is not to be used
    /// again.
    pub(super) async fn statement(
        &mut self,
        statement: &Statement<'_>,
        limits: &RunLimits,
        cap: Instant,
    ) -> Run {
        let mut out = BytesMut::new();
        if encode_statement(statement.sql, statement.params, &mut out).is_err() {
            return self.ended(Err(Failure::Unavailable), None, Left::Closed);
        }
        if self.send(&mut out).await.is_err() {
            return self.ended(Err(Failure::Unavailable), None, Left::Closed);
        }
        let sent = Instant::now();
        // Cut at the transaction's cap when that comes first: still the
        // answer `time`, cancelled for `transaction-time`.
        let own = sent + limits.statement;
        let at = own.min(cap);
        let deadline = Deadline {
            at,
            reason: if at == own {
                Cancelled::Time
            } else {
                Cancelled::TransactionTime
            },
        };
        let mut result = Reading::new(limits, 0, statement.values, statement.results);
        let status = match self
            .read_answer(&mut result, &mut out, sent, deadline, Heard::Something)
            .await
        {
            Answered::Ready(status) => status,
            Answered::Over(run) => return run,
        };
        let result = result.finish();
        // Still in the transaction, and the statement ran or Postgres
        // refused it. Anything else (no longer in a transaction, a message
        // the host cannot read) and the transaction is given up.
        let ran_or_refused = matches!(result, Ok(_) | Err(Failure::Database { .. }));
        let open = matches!(status, b'T' | b'E') && ran_or_refused;
        let left = match (open, status == b'E') {
            (false, _) => Left::Closed,
            (true, true) => Left::Aborted,
            (true, false) => Left::Reusable,
        };
        self.ended(result, Some(sent), left)
    }

    /// Stops what the connection is doing, as [`Connection::stop`] does,
    /// whatever state it was left in, for `reason`: cancels, waits up to
    /// [`GRACE`] for it to come back, and rolls back. Answers what to end
    /// from outside if it did not come back; the connection is not to be
    /// used again either way.
    pub(super) async fn halt(&mut self, reason: Cancelled) -> Option<Stuck> {
        self.stop(Failure::Limit(Limit::Time), reason, Instant::now())
            .await
            .stuck
    }

    /// Only a failure before the first setup reply can mean a stale
    /// connection. Once the key arrives, never retry a failed send.
    async fn send_keyed(
        &mut self,
        operation: &Operation<'_>,
        own: &Keyed<'_>,
        out: &mut BytesMut,
    ) -> Result<(), Exchange> {
        let label = operation.label;
        let actor = label.actor.ok_or(Exchange::Failed)?;
        let transaction_key = self.transaction_key(operation.level, None, label).await?;
        let who = identity(
            label.user,
            label.application,
            actor,
            Some(label.request),
            None,
        )
        .map_err(|_| Exchange::Failed)?;
        let ctx = own.key.attach(&transaction_key, &who);
        encode_attached(&ctx, operation, out).map_err(|_| Exchange::Failed)?;
        if own
            .deadline
            .saturating_duration_since(Instant::now())
            .is_zero()
        {
            return Err(Exchange::TimedOut);
        }
        self.send(out).await.map_err(|_| Exchange::Failed)
    }

    /// `BEGIN` and the label answer the transaction's key. Sync leaves
    /// the explicit transaction open and gives cancellation a ReadyForQuery
    /// to drain even when the key lookup is the statement cancelled.
    async fn transaction_key(
        &mut self,
        level: Level,
        isolation: Option<Isolation>,
        label: Label<'_>,
    ) -> Result<String, Exchange> {
        let mut out = BytesMut::new();
        encode_keyed_begin(level, isolation, label, &mut out).map_err(|_| Exchange::Failed)?;
        frontend::sync(&mut out);
        self.send(&mut out).await.map_err(|_| Exchange::Stale)?;
        let mut heard = Heard::Nothing;
        let mut completed = 0_u8;
        let mut key = None;
        loop {
            match self.setup_reply(&mut heard).await? {
                Incoming::Message(
                    Message::ParseComplete
                    | Message::BindComplete
                    | Message::NoticeResponse(_)
                    | Message::ParameterStatus(_),
                ) => {}
                Incoming::Message(Message::DataRow(body)) if completed == 1 && key.is_none() => {
                    key = Some(first_text(&body).ok_or(Exchange::Failed)?);
                }
                Incoming::Message(Message::CommandComplete(_)) if completed < 2 => {
                    completed += 1;
                }
                Incoming::Message(Message::ReadyForQuery(body))
                    if completed == 2 && body.status() == b'T' =>
                {
                    return key.ok_or(Exchange::Failed);
                }
                // An error or unexpected reply closes the connection.
                Incoming::Message(_) | Incoming::Oversized { .. } => {
                    return Err(Exchange::Failed);
                }
            }
        }
    }

    fn ended(&self, result: Result<Rows, Failure>, sent: Option<Instant>, left: Left) -> Run {
        Run {
            result,
            sent,
            ended: Instant::now(),
            left,
            stuck: None,
        }
    }

    /// `COMMIT` (or `ROLLBACK`) and the connection's reset, sent together,
    /// within `limit`. Answers how the transaction ended (a `COMMIT`
    /// Postgres refused is its failure; no answer is unavailable), and
    /// whether the connection is shown clean: everything answered, nothing
    /// after the ending with an error, and idle outside any transaction at
    /// the end. A shared Resource connection sends `DISCARD ALL`; an own
    /// database's runtime connection sends [`RESET_SESSION`], which ends
    /// settings and the search path, temporary tables, prepared statements,
    /// cursors (`WITH HOLD` too), session advisory locks, `LISTEN`, and any
    /// change of role while keeping cached function plans.
    ///
    /// `checked` (a read-write transaction on an own database,
    /// blackbox/CONTRACT.md, "What a migration leaves behind"): the commit
    /// is [`CHECKED_COMMIT`] instead, in the same flight, followed by a
    /// `ROLLBACK` that ends the transaction if the check refused it (and
    /// is only a warning after a commit).
    pub(super) async fn end_transaction(
        &mut self,
        finish: Finish,
        checking: Checking,
        limit: Duration,
    ) -> TransactionEnded {
        let checked = checking.is_checked();
        let mut out = BytesMut::new();
        let queries: &[&str] = match (finish, checking, self.reset) {
            (Finish::Commit, Checking::Checked, Reset::KeepFunctionPlans) => {
                &[CHECKED_COMMIT, "ROLLBACK", RESET_SESSION]
            }
            (Finish::Commit, Checking::Checked, Reset::DiscardAll) => {
                &[CHECKED_COMMIT, "ROLLBACK", "DISCARD ALL"]
            }
            (Finish::Commit, Checking::Unchecked, Reset::KeepFunctionPlans) => {
                &["COMMIT", RESET_SESSION]
            }
            (Finish::Commit, Checking::Unchecked, Reset::DiscardAll) => &["COMMIT", "DISCARD ALL"],
            (Finish::Rollback, _, Reset::KeepFunctionPlans) => &["ROLLBACK", RESET_SESSION],
            (Finish::Rollback, _, Reset::DiscardAll) => &["ROLLBACK", "DISCARD ALL"],
        };
        for query in queries {
            if frontend::query(query, &mut out).is_err() {
                return TransactionEnded {
                    result: Err(Failure::Unavailable),
                    left: Left::Closed,
                };
            }
        }
        let mut ending: Result<(), Failure> = Err(Failure::Unavailable);
        let mut clean = true;
        let exchange = async {
            self.send(&mut out).await?;
            let mut failed: Option<Failure> = None;
            let mut ready = 0;
            while ready < queries.len() {
                match self.receive(MAX_MESSAGE).await? {
                    Incoming::Message(Message::ReadyForQuery(body)) => {
                        if ready == 0 {
                            ending = failed.take().map_or(Ok(()), Err);
                            // A checked commit the check refused leaves the
                            // transaction aborted until the ROLLBACK after
                            // it; otherwise the first answer must be idle.
                            clean &= body.status() == b'I' || (checked && ending.is_err());
                        } else {
                            clean &= body.status() == b'I';
                        }
                        ready += 1;
                    }
                    Incoming::Message(Message::ErrorResponse(body)) => {
                        if ready == 0 {
                            failed = Some(database_error(&body));
                            clean &= checked;
                        } else {
                            clean = false;
                        }
                    }
                    Incoming::Oversized { .. } => clean = false,
                    Incoming::Message(_) => {}
                }
            }
            Ok::<(), WireError>(())
        };
        let answered = matches!(timeout(limit, exchange).await, Ok(Ok(())));
        TransactionEnded {
            result: ending,
            left: if answered && clean {
                Left::Reusable
            } else {
                Left::Closed
            },
        }
    }

    /// The one path that cancels a statement, for every reason (a limit,
    /// the transaction's time, the request's end, the disable): cancels it
    /// and waits up to [`GRACE`] for the connection to come back,
    /// discarding what arrives. The answer is `answer`; one that
    /// does not come back is answered [`Stuck`], with `reason`, to be ended
    /// from outside ([`Pool`](super::Pool)'s `end_from_outside`).
    async fn stop(&mut self, answer: Failure, reason: Cancelled, sent: Instant) -> Run {
        let ended = Instant::now();
        let grace = ended + GRACE;
        let stuck = self
            .process_id
            .map(|process_id| Stuck { process_id, reason });
        let cancelled = match self.process_id {
            Some(process_id) => timeout_at(grace, cancel(self.peer, process_id, self.secret_key))
                .await
                .is_ok_and(|sent| sent.is_ok()),
            None => false,
        };
        let back = cancelled
            && timeout_at(grace, self.drain())
                .await
                .is_ok_and(|r| r.is_ok());
        if back {
            // Its transaction rolled back now, rather than when the
            // connection is closed, so that what it holds is let go at
            // once. Not committed either way.
            let rolled_back = timeout_at(grace, self.simple("ROLLBACK")).await;
            if !matches!(rolled_back, Ok(Ok(true))) {
                return Run {
                    result: Err(answer),
                    sent: Some(sent),
                    ended,
                    left: Left::Closed,
                    stuck,
                };
            }
        }
        Run {
            result: Err(answer),
            sent: Some(sent),
            ended,
            left: Left::Closed,
            stuck: if back { None } else { stuck },
        }
    }

    /// Reads and discards until the server is ready again.
    async fn drain(&mut self) -> Result<(), WireError> {
        loop {
            if let Incoming::Message(Message::ReadyForQuery(_)) = self.receive(MAX_MESSAGE).await? {
                return Ok(());
            }
        }
    }

    /// Runs one statement of the host's own over the simple protocol and
    /// waits for its end; whether it succeeded.
    pub(super) async fn simple(&mut self, sql: &str) -> Result<bool, WireError> {
        let mut out = BytesMut::new();
        frontend::query(sql, &mut out).map_err(protocol)?;
        self.send(&mut out).await?;
        let mut succeeded = true;
        loop {
            match self.receive(MAX_MESSAGE).await? {
                Incoming::Message(Message::ReadyForQuery(_)) => return Ok(succeeded),
                Incoming::Message(Message::ErrorResponse(_)) => succeeded = false,
                Incoming::Message(_) | Incoming::Oversized { .. } => {}
            }
        }
    }
}

/// Sends a cancel request for `process_id` to the server at `peer`, on a
/// connection of its own, and waits for the server to close it.
async fn cancel(peer: SocketAddr, process_id: i32, secret_key: i32) -> Result<(), WireError> {
    let mut stream = TcpStream::connect(peer).await.map_err(io)?;
    let mut out = BytesMut::new();
    frontend::cancel_request(process_id, secret_key, &mut out);
    stream.write_all(&out).await.map_err(io)?;
    let mut nothing = [0_u8; 1];
    stream.read(&mut nothing).await.map_err(io)?;
    Ok(())
}

/// The messages of one operation, ending in one Sync: `BEGIN`, the label,
/// the Application's statement.
fn encode_operation(operation: &Operation<'_>, out: &mut BytesMut) -> Result<(), WireError> {
    encode_labelled_begin(operation.level, None, operation.label, out)?;
    encode_statement(operation.sql, operation.params, out)
}

/// `BEGIN` and the host's first statement, which sets the label. No Sync.
fn encode_labelled_begin(
    level: Level,
    isolation: Option<Isolation>,
    label: Label<'_>,
    out: &mut BytesMut,
) -> Result<(), WireError> {
    let shared = [label.user.as_str(), label.application, label.request];
    let own;
    let (first, values): (&str, &[&str]) = match label.actor {
        None => (HOST_FIRST_STATEMENT, &shared),
        Some(actor) => {
            own = [
                label.user.as_str(),
                label.application,
                label.request,
                actor.word(),
            ];
            (HOST_FIRST_STATEMENT_OWN, &own)
        }
    };
    encode_host(begin_of(level, isolation), &[], out)?;
    encode_host(first, values, out)
}

/// `BEGIN` and the host's first statement on an own database, which sets
/// the label and answers the transaction's key. No Sync.
fn encode_keyed_begin(
    level: Level,
    isolation: Option<Isolation>,
    label: Label<'_>,
    out: &mut BytesMut,
) -> Result<(), WireError> {
    let actor = label.actor.map_or("", LabelActor::word);
    let values = [label.user.as_str(), label.application, label.request, actor];
    encode_host(begin_of(level, isolation), &[], out)?;
    encode_host(HOST_FIRST_STATEMENT_KEYED, &values, out)
}

/// The rest of an operation on an own database, ending in one Sync:
/// `vm.ctx` set to `ctx`, then the Application's statement.
fn encode_attached(
    ctx: &str,
    operation: &Operation<'_>,
    out: &mut BytesMut,
) -> Result<(), WireError> {
    encode_host(HOST_ATTACH, &[ctx], out)?;
    encode_statement(operation.sql, operation.params, out)
}

/// The `BEGIN` of a transaction at `level`: read-only or read-write, at
/// `isolation` or the database's default. Fixed words only.
fn begin_of(level: Level, isolation: Option<Isolation>) -> &'static str {
    match (level, isolation) {
        (Level::Read, None) => "BEGIN READ ONLY",
        (Level::Write, None) => "BEGIN READ WRITE",
        (Level::Read, Some(Isolation::ReadCommitted)) => {
            "BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY"
        }
        (Level::Write, Some(Isolation::ReadCommitted)) => {
            "BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE"
        }
        (Level::Read, Some(Isolation::RepeatableRead)) => {
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"
        }
        (Level::Write, Some(Isolation::RepeatableRead)) => {
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE"
        }
        (Level::Read, Some(Isolation::Serializable)) => {
            "BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY"
        }
        (Level::Write, Some(Isolation::Serializable)) => {
            "BEGIN ISOLATION LEVEL SERIALIZABLE READ WRITE"
        }
    }
}

/// One statement of the host's own, its values as text parameters, its
/// result not described.
fn encode_host(sql: &str, values: &[&str], out: &mut BytesMut) -> Result<(), WireError> {
    frontend::parse("", sql, values.iter().map(|_| 0), out).map_err(protocol)?;
    frontend::bind(
        "",
        "",
        std::iter::empty(),
        values.iter(),
        |value, buf| {
            buf.put_slice(value.as_bytes());
            Ok(IsNull::No)
        },
        std::iter::empty(),
        out,
    )
    .map_err(protocol)?;
    frontend::execute("", 0, out).map_err(protocol)
}

/// The Application's statement over the extended protocol, then Sync.
fn encode_statement(sql: &str, params: &[Param], out: &mut BytesMut) -> Result<(), WireError> {
    // Types left for the server to infer (0), every parameter and every
    // result column in text (no format codes means text).
    frontend::parse("", sql, params.iter().map(|_| 0), out).map_err(protocol)?;
    frontend::bind(
        "",
        "",
        std::iter::empty(),
        params,
        |param, buf| match param {
            Param::Null => Ok(IsNull::Yes),
            Param::Text(text) => {
                buf.put_slice(text.as_bytes());
                Ok(IsNull::No)
            }
        },
        std::iter::empty(),
        out,
    )
    .map_err(protocol)?;
    frontend::describe(b'P', "", out).map_err(protocol)?;
    frontend::execute("", 0, out).map_err(protocol)?;
    frontend::sync(out);
    Ok(())
}

/// The first column of a row, as text.
fn first_text(body: &DataRowBody) -> Option<String> {
    let range = body.ranges().next().ok()??;
    let bytes = body.buffer().get(range?)?;
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// The host's own first statement in the transaction, before Application
/// SQL: it sets the identity label as transaction-local settings, gone
/// when the transaction ends (ADR 0013: on a shared database, with nothing
/// installed, a label Application SQL could overwrite). Its values are
/// parameters, never part of the text. Once a statement has run, a
/// read-only transaction can no longer be made read-write (`SET
/// TRANSACTION READ WRITE` fails with 25001).
///
/// Request ISO output here on every transaction. A startup parameter wins
/// before Postgres applies the database's DateStyle, losing e.g. DMY. Here
/// ISO alone keeps that order, including on reuse after [`RESET_SESSION`].
const HOST_FIRST_STATEMENT: &str = "SELECT pg_catalog.set_config('DateStyle', 'ISO', true), \
     set_config('vm.user', $1, true), \
     set_config('vm.application', $2, true), set_config('vm.request', $3, true)";

/// The same on an Application's own database, with the fourth setting
/// `vm.actor` (blackbox/CONTRACT.md, "Operations on the own database"). A
/// label still: the ticket on identity and Change history replaces it there
/// with one that cannot be forged.
const HOST_FIRST_STATEMENT_OWN: &str = "SELECT pg_catalog.set_config('DateStyle', 'ISO', true), \
     set_config('vm.user', $1, true), \
     set_config('vm.application', $2, true), set_config('vm.request', $3, true), \
     set_config('vm.actor', $4, true)";

/// The same on an own database with its keys known (blackbox/CONTRACT.md,
/// "Identity"), answering the transaction's key in its first column. Every
/// name is qualified: the runtime role may set its own `search_path` for
/// its future sessions.
const HOST_FIRST_STATEMENT_KEYED: &str = "SELECT vm.transaction_key(), \
     pg_catalog.set_config('DateStyle', 'ISO', true), \
     pg_catalog.set_config('vm.user', $1, true), \
     pg_catalog.set_config('vm.application', $2, true), \
     pg_catalog.set_config('vm.request', $3, true), \
     pg_catalog.set_config('vm.actor', $4, true)";

/// The host's second statement on an own database: attaches the signed
/// identity, valid in this transaction only, as the transaction-local
/// setting `vm.ctx`.
const HOST_ATTACH: &str = "SELECT pg_catalog.set_config('vm.ctx', $1, true)";

/// What to do after a message.
enum Step {
    Go,
    /// A message was written to `out` and must be sent.
    Reply,
    /// ReadyForQuery, with the transaction status.
    Ready(u8),
    Limit(Limit),
    /// The next row would pass the Application's share or the program's
    /// bound of results held: ended there, answered `unavailable`.
    Full,
    Broken,
}

/// The result of the Application's statement as it arrives.
struct Reading<'h> {
    /// Statements of the host's own still to complete.
    host_left: u8,
    columns: Option<Vec<(String, u32)>>,
    values: Values,
    rows: Vec<Open>,
    /// The count in the statement's command tag.
    affected: Option<u64>,
    bytes: usize,
    max_rows: usize,
    max_bytes: usize,
    outcome: Option<Result<(), Failure>>,
    /// Counted as `bytes` is, in the same place, so the two never disagree.
    results: Option<&'h Holding>,
}

impl<'h> Reading<'h> {
    /// `host_left`: the statements of the host's own still to be answered
    /// before the Application's.
    fn new(
        limits: &RunLimits,
        host_left: u8,
        values: Values,
        results: Option<&'h Holding>,
    ) -> Self {
        Self {
            host_left,
            columns: None,
            values,
            rows: Vec::new(),
            affected: None,
            bytes: 0,
            max_rows: limits.max_rows,
            max_bytes: limits.max_bytes,
            outcome: None,
            results,
        }
    }

    /// Counts `size` bytes of the result that arrived: against the
    /// statement's own `statement-size`, then against what the program
    /// holds of results.
    fn count(&mut self, size: usize) -> Step {
        self.bytes = self.bytes.saturating_add(size);
        if self.bytes > self.max_bytes {
            return Step::Limit(Limit::Bytes);
        }
        if let Some(results) = self.results
            && results
                .grow(u64::try_from(size).unwrap_or(u64::MAX))
                .is_err()
        {
            return Step::Full;
        }
        Step::Go
    }

    /// The longest row body that still fits the byte limit.
    fn bytes_left(&self) -> usize {
        self.max_bytes.saturating_sub(self.bytes)
    }

    fn take(&mut self, incoming: Incoming, out: &mut BytesMut) -> Step {
        let message = match incoming {
            Incoming::Message(message) => message,
            Incoming::Oversized { tag: b'D' } if self.host_left == 0 => {
                return Step::Limit(Limit::Bytes);
            }
            Incoming::Oversized { .. } => return Step::Broken,
        };
        match message {
            Message::ParseComplete
            | Message::BindComplete
            | Message::NoData
            | Message::ParameterDescription(_)
            | Message::ParameterStatus(_)
            | Message::NoticeResponse(_)
            | Message::NotificationResponse(_)
            | Message::CopyDone
            | Message::CopyOutResponse(_) => Step::Go,
            Message::CommandComplete(body) => {
                if self.host_left > 0 {
                    self.host_left -= 1;
                } else if self.outcome.is_none() {
                    self.affected = body.tag().ok().and_then(count_of);
                    self.outcome = Some(Ok(()));
                }
                Step::Go
            }
            Message::EmptyQueryResponse => {
                if self.host_left > 0 {
                    self.host_left -= 1;
                } else if self.outcome.is_none() {
                    self.outcome = Some(Ok(()));
                }
                Step::Go
            }
            Message::PortalSuspended => {
                self.outcome.get_or_insert(Ok(()));
                Step::Go
            }
            Message::RowDescription(body) => match columns_of(&body) {
                Ok(columns) => {
                    self.columns = Some(columns);
                    Step::Go
                }
                Err(_) => Step::Broken,
            },
            Message::DataRow(body) if self.host_left == 0 => self.row(&body),
            Message::DataRow(_) => Step::Go,
            // COPY ... TO STDOUT: nothing to answer, but it counts.
            Message::CopyData(body) => self.count(body.data().len()),
            Message::CopyInResponse(_) => {
                // COPY ... FROM STDIN: the program has nothing to send.
                match frontend::copy_fail("COPY from the client is not available", out) {
                    Ok(()) => Step::Reply,
                    Err(_) => Step::Broken,
                }
            }
            Message::ErrorResponse(body) => {
                if self.host_left > 0 {
                    // The host's own part failed: not the Application's
                    // statement, which was skipped.
                    self.outcome = Some(Err(Failure::Unavailable));
                } else {
                    self.outcome = Some(Err(database_error(&body)));
                }
                Step::Go
            }
            Message::ReadyForQuery(body) => Step::Ready(body.status()),
            _ => Step::Broken,
        }
    }

    fn row(&mut self, body: &DataRowBody) -> Step {
        if self.columns.is_none() {
            return Step::Broken;
        }
        if self.rows.len() >= self.max_rows {
            return Step::Limit(Limit::Rows);
        }
        match self.count(body.buffer().len()) {
            Step::Go => {}
            step => return step,
        }
        let Some(columns) = &self.columns else {
            return Step::Broken;
        };
        let mut values = Vec::with_capacity(columns.len());
        let mut ranges = body.ranges();
        for (_, oid) in columns {
            let value = match ranges.next() {
                Ok(Some(Some(range))) => match body.buffer().get(range) {
                    Some(text) => match self.values {
                        Values::Typed => decode(*oid, text),
                        // Copied out of the message buffer, as `decode` does:
                        // the answer outlives it.
                        Values::Text => Open::text(String::from_utf8_lossy(text).into_owned()),
                    },
                    None => return Step::Broken,
                },
                // SQL null.
                Ok(Some(None)) => Open::default(),
                Ok(None) | Err(_) => return Step::Broken,
            };
            values.push(value);
        }
        self.rows.push(Open::array(values));
        Step::Go
    }

    fn finish(self) -> Result<Rows, Failure> {
        match self.outcome {
            Some(Ok(())) => {
                let (columns, types) = self.columns.unwrap_or_default().into_iter().unzip();
                Ok(Rows {
                    columns,
                    types,
                    rows: self.rows,
                    affected: self.affected,
                })
            }
            Some(Err(failure)) => Err(failure),
            None => Err(Failure::Unavailable),
        }
    }
}

/// The count a command tag ends with: `INSERT 0 3`, `UPDATE 2`, `SELECT 5`.
fn count_of(tag: &str) -> Option<u64> {
    tag.rsplit(' ').next()?.parse().ok()
}

fn columns_of(body: &RowDescriptionBody) -> Result<Vec<(String, u32)>, std::io::Error> {
    body.fields()
        .map(|field| Ok((field.name().to_owned(), field.type_oid())))
        .collect()
}

/// The SQLSTATE of an error answer, and nothing else of it.
fn error_code(body: &ErrorResponseBody) -> Option<String> {
    let mut fields = body.fields();
    while let Ok(Some(field)) = fields.next() {
        if field.type_() == b'C' {
            return Some(String::from_utf8_lossy(field.value_bytes()).into_owned());
        }
    }
    None
}

/// Postgres's SQLSTATE and primary message. Its detail, hint and the rest
/// are not kept: they can name roles and values.
fn database_error(body: &ErrorResponseBody) -> Failure {
    let mut code = String::new();
    let mut message = String::new();
    let mut fields = body.fields();
    while let Ok(Some(field)) = fields.next() {
        match field.type_() {
            b'C' => code = String::from_utf8_lossy(field.value_bytes()).into_owned(),
            b'M' => message = String::from_utf8_lossy(field.value_bytes()).into_owned(),
            _ => {}
        }
    }
    Failure::Database { code, message }
}

words! {
    /// A `bool` as Postgres's text format writes it: the one reader of a
    /// boolean the server printed (a typed cell here, a catalog's flag in
    /// `structure::catalogs`).
    PgBool {
        True => "t",
        False => "f",
    }
}

/// A value as Postgres printed it, for Application code
/// (blackbox/CONTRACT.md, "Operations on a shared database"): `bool` as a
/// boolean; `int2`, `int4`, `float4` and `float8` as numbers; `json` and
/// `jsonb` parsed; anything else, or a value that does not read as its type
/// says (a float that is not finite), as the text itself.
fn decode(type_oid: u32, text: &[u8]) -> Open {
    let text = String::from_utf8_lossy(text);
    let typed = match type_oid {
        oid::BOOL => PgBool::of(&text).map(|read| match read {
            PgBool::True => Open::TRUE,
            PgBool::False => Open::FALSE,
        }),
        oid::INT2 | oid::INT4 => text.parse::<i64>().ok().map(Open::integer),
        oid::FLOAT4 | oid::FLOAT8 => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Open::number),
        oid::JSON | oid::JSONB => Open::read_str(&text).ok(),
        _ => None,
    };
    typed.unwrap_or_else(|| Open::text(text.into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_count_is_read_from_the_command_tag() {
        assert_eq!(count_of("INSERT 0 3"), Some(3));
        assert_eq!(count_of("UPDATE 12"), Some(12));
        assert_eq!(count_of("DELETE 0"), Some(0));
        assert_eq!(count_of("SELECT 10000"), Some(10_000));
        assert_eq!(count_of("COMMIT"), None);
    }

    #[test]
    fn values_are_decoded_as_the_contract_says() {
        let open = |value: serde_json::Value| Open::from(value);
        assert_eq!(decode(16, b"t"), open(serde_json::json!(true)));
        assert_eq!(decode(21, b"-12"), open(serde_json::json!(-12)));
        assert_eq!(decode(701, b"-0.25"), open(serde_json::json!(-0.25)));
        assert_eq!(decode(701, b"NaN"), open(serde_json::json!("NaN")));
        assert_eq!(
            decode(20, b"9007199254740993"),
            open(serde_json::json!("9007199254740993"))
        );
        assert_eq!(
            decode(3802, br#"{"a": 1}"#),
            open(serde_json::json!({ "a": 1 }))
        );
        assert_eq!(
            decode(25, "h\u{e9}".as_bytes()),
            open(serde_json::json!("h\u{e9}"))
        );
    }
}
