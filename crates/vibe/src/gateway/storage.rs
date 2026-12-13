//! The five Storage operations (blackbox/CONTRACT.md, "Storage: Through the
//! raw interface"), as the host runs them, in the contract's order:
//!
//! 1. the arguments are read ([`read`]): malformed is answered so, with
//!    nothing logged or touched. A put's `body` is one of the kinds the
//!    raw interface takes, as the platform's glue (`vibe-engine`'s
//!    `prelude.js`) hands it: a string, `null` (an empty file), or a
//!    marker naming a stream — one the host itself feeds (the request's
//!    own body, another file's) by its id, or one the glue pumps into
//!    (the code's own stream, bytes it held at once) with its length when
//!    known, or a note that the stream was locked, already read, or that
//!    the code may not have another stream of its own. A stream named is
//!    the put's from the call on: its receiver is taken inside the call,
//!    so the code can neither read it nor race the put for it. A list's
//!    `cursor` is opened with the key the platform database keeps
//!    (crate::storage::cursor);
//! 2. the Authorization decision, against Resources of kind `storage` only
//!    ([`PlatformGateway::decide_kind`]);
//! 3. in a task of its own (as every operation): a refusal's entry; then
//!    the key's rules (`invalid-key`, a whole `failed` entry, nothing
//!    touched), a put's body past the file bound before a byte is read
//!    (`limit` `bytes`, the same), a put that could not make the stream
//!    it pumps into (`unavailable`, the same); then the entry written
//!    `unfinished` (`log-unavailable` if it cannot be); then the
//!    backend's operation — head, get, delete and list within 10 seconds
//!    of the decision, given up if the Application is disabled meanwhile;
//!    a put part of its request, one write and the landing each within
//!    their own 10 seconds, given up (`request-ended`, or
//!    `application-disabled` at a disable) when the request ends — and
//!    the entry completed: a `get` when the file is open (the body is
//!    fed afterwards, a chunk a read job, its place among the bodies
//!    open at once held by the pump that feeds it), a `put` when it has
//!    landed or failed.
//!
//! The bounds of bodies open at once (16 a request, 128 an Application,
//! 512 the program)
//! are the request's [`Bodies`] (crate::runner::InFlight) and the
//! program's [`Open`] (crate::storage::Storage): an operation that opens
//! one waits up to [`WAIT`] for a place, then fails `unavailable`.
//!
//! The statement written in the entry is the operation's word and its key
//! (crate::storage::key::quoted); no entry holds a file's contents, content
//! type, size or the cursor.

use std::sync::Arc;
use std::time::{Duration, Instant};

use authz::AccessLevel;
use bytes::Bytes;
use tokio::sync::{mpsc, oneshot};

use super::Guard as CallGuard;
use super::args::{Args, Asked, PutBody, Shape, read_storage};
use super::transaction::ended_why;
use super::vocabulary::{FailureKind, HostCall, LimitWord};
use super::wire::{self, Stream};
use super::{
    APPLICATION_DISABLED, Activity, Busy, Decision, Dispatched, Failed, On, OperationLogFailed,
    OperationsBusy, PlatformGateway, Refusal, Said, Target, malformed,
};
use crate::application_name::ApplicationName;
use crate::body_streams::{BodyStreams, StreamId};
use crate::boundary::BodyMessage;
use crate::calendar::Seconds;
use crate::http_read::Taking;
use crate::log;
use crate::oplog::{Ending, Entry, Operation, OperationLog, Outcome};
use crate::resources::ResourceKind;
use crate::runner::InFlight;
use crate::storage::bodies::Place;
use crate::storage::{
    BODY_FAILED, Backend, Delimiter, FILE_BYTES, Failure, Got, Guard, Key, ListQuery, Metadata,
    OPERATION_TIME, Opened, Page, RangeFrom, Read, Reading, Source, Storage, Until, key as keys,
};
use crate::task::OwnedTask;
use crate::version_number::VersionNumber;

words! {
    /// One of the five operations; its word is the one its statement text
    /// says (`get <key>`).
    Op {
        Head => "head",
        Get => "get",
        Put => "put",
        Delete => "delete",
        List => "list",
    }
}

impl Op {
    /// The Storage operation a host call is, if it is one.
    pub(super) fn of_call(call: HostCall) -> Option<Self> {
        match call {
            HostCall::StorageHead => Some(Self::Head),
            HostCall::StorageGet => Some(Self::Get),
            HostCall::StoragePut => Some(Self::Put),
            HostCall::StorageDelete => Some(Self::Delete),
            HostCall::StorageList => Some(Self::List),
            _ => None,
        }
    }

    /// What the Operation log calls it.
    fn operation(self) -> Operation {
        match self {
            Self::Head => Operation::StorageHead,
            Self::Get => Operation::StorageGet,
            Self::Put => Operation::StoragePut,
            Self::Delete => Operation::StorageDelete,
            Self::List => Operation::StorageList,
        }
    }

    /// The shape of its arguments.
    fn shape(self) -> Shape {
        match self {
            Self::Head | Self::Delete => Shape::Key,
            Self::Get => Shape::Get,
            Self::Put => Shape::Put,
            Self::List => Shape::List,
        }
    }

    fn needed(self) -> AccessLevel {
        match self {
            Self::Head | Self::Get | Self::List => AccessLevel::Read,
            Self::Put | Self::Delete => AccessLevel::Write,
        }
    }

    /// Whether the operation opens a body: a place among those open at
    /// once is waited for, and `unavailable` when none is.
    pub(super) fn opens_a_body(self) -> bool {
        matches!(self, Self::Get | Self::Put)
    }
}

/// A storage operation refused before anything was touched: the answer
/// given to Application code, and the Operation log entry's `error` its
/// `entry_word`. A normal outcome, not an error: it is matched where
/// `check` is called, never passed up.
#[derive(Debug)]
struct NotChecked {
    failed: Failed,
}

impl NotChecked {
    fn new(failed: Failed) -> Self {
        Self { failed }
    }
}

/// The entry's statement: the word and the key, or the prefix and the
/// delimiter.
fn statement(op: Op, asked: &Asked) -> String {
    match asked {
        Asked::Key(key) | Asked::Get { file: key, .. } | Asked::Put { key, .. } => {
            format!("{} {}", op.word(), keys::quoted(key))
        }
        Asked::List {
            prefix, delimiter, ..
        } => {
            let mut statement = format!("list {}", keys::quoted(prefix));
            if *delimiter == Delimiter::Slash {
                statement.push_str(" delimiter \"/\"");
            }
            statement
        }
    }
}

impl PlatformGateway {
    /// A Storage operation: read, decided and dispatched as every
    /// operation is. The call's guard travels into the work, with its
    /// arguments; a call answered at once here drops it, holding nothing.
    pub(super) fn storage(
        &self,
        op: Op,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        args: Args,
        held: Option<CallGuard>,
        place: Option<Guard>,
    ) -> Decision {
        let read = match read_storage(op.shape(), args, &self.storage.cursors) {
            Ok(read) => read,
            // With no request in flight nothing is answered but that.
            Err(_) if activity.has_ended() => return Decision::refused(&Refusal::no_request()),
            Err(problem) => return malformed(problem.words()),
        };
        // A stream the arguments name must be one of this request's — a
        // host-fed stream, or one the glue made — and a name that is not
        // is none of the kinds a put takes: `malformed`, before anything is
        // decided, as the order has it (the code reaching past the glue
        // cannot make the host write from a stream it does not have).
        if activity.is_in_flight()
            && let Asked::Put { body, .. } = &read.asked
        {
            let streams = in_flight.streams.get();
            let known = match body {
                PutBody::Native(id) => streams.is_some_and(|streams| streams.is_program_fed(*id)),
                PutBody::Pumped { id, .. } => streams.is_some_and(|streams| streams.is_guest(*id)),
                PutBody::Empty | PutBody::Text(_) | PutBody::Busy => true,
            };
            if !known {
                return malformed(super::args::Problem::BodyKinds.words());
            }
        }
        let decided = Instant::now();
        let (on, refusal) = self.decide_kind(
            op.needed(),
            read.actor,
            Target::Resource(&read.resource),
            ResourceKind::Storage,
            in_flight,
            activity,
        );
        // A put holds its place among the bodies open at once from its
        // decision on, before its first byte ("Storage: Bounds"), and a
        // get takes its own in the order it is decided: taken here,
        // inside the code's call, so that the operations of one request
        // reach the registry in their own order; one that finds none free
        // waits in its task (up to [`WAIT`], ended by the request's end).
        // The place may have been taken when the call's head was admitted
        // ([`Gateway::body_place`]): a call refused here gives it back.
        let pre_taken = match (refusal.is_none(), op.opens_a_body()) {
            (true, true) => place.or_else(|| {
                in_flight
                    .bodies
                    .try_guard(&self.storage.open, &in_flight.facts.application)
            }),
            _ => None,
        };
        // A stream the glue named is the put's from here on, inside the
        // code's call, so the code can neither read it nor race the put
        // for it. Taken only when the put is allowed (a refused operation
        // touches nothing: the stream is dropped, and with it the code's
        // body — the glue had it locked or taken, so the code cannot read
        // it either way).
        let mut taken: Option<mpsc::Receiver<BodyMessage>> = None;
        if refusal.is_none()
            && let Asked::Put { body, .. } = &read.asked
        {
            let streams = in_flight.streams.get();
            match body {
                PutBody::Empty | PutBody::Text(_) | PutBody::Busy => {}
                PutBody::Native(id) => match streams.and_then(|streams| streams.take(*id)) {
                    Some(chunks) => taken = Some(chunks),
                    // Another put of this request took it first.
                    None => {
                        return malformed(
                            "`body` is a ReadableStream that was already given to another put of this request",
                        );
                    }
                },
                PutBody::Pumped { id, .. } => match streams.and_then(|streams| streams.take(*id)) {
                    Some(chunks) => taken = Some(chunks),
                    None => {
                        return malformed(
                            "`body` is a ReadableStream that was already given to another put of this request",
                        );
                    }
                },
            }
        }
        let work = StorageWork {
            op,
            in_flight: Arc::clone(in_flight),
            activity,
            actor: read.actor,
            target: on,
            statement: statement(op, &read.asked),
            refusal,
            asked: Some(read.asked),
            taken,
            pre_taken,
            _held: held,
            log: Arc::clone(&self.log),
            storage: Arc::clone(&self.storage),
            until: Until::new(decided + OPERATION_TIME),
        };
        if activity.has_ended() {
            return self.refused_unawaited_with(work, StorageWork::run);
        }
        let refused = work.refusal.as_ref().map(|r| r.reason);
        self.dispatch(work, refused, StorageWork::run)
    }
}

/// A Storage operation, decided, to be logged and run.
pub(super) struct StorageWork {
    op: Op,
    in_flight: Arc<InFlight>,
    activity: Activity,
    actor: authz::Actor,
    target: On,
    statement: String,
    refusal: Option<Refusal>,
    /// Taken by [`StorageWork::run`].
    asked: Option<Asked>,
    /// A put's body as a stream: the receiver taken in the code's call.
    taken: Option<mpsc::Receiver<BodyMessage>>,
    /// The place among the bodies open at once, taken at the decision
    /// when one was free then.
    pre_taken: Option<Guard>,
    /// The call's place among what its request and the program hold of
    /// calls not yet answered: read by no one, only held — given back
    /// with this work, here or in the task that runs the operation.
    _held: Option<CallGuard>,
    log: Arc<OperationLog>,
    storage: Arc<Storage>,
    /// 10 seconds from the decision: head, get, delete and list.
    until: Until,
}

impl Dispatched for StorageWork {
    fn refusal(&self) -> Option<&Refusal> {
        self.refusal.as_ref()
    }

    fn on(&self) -> &On {
        &self.target
    }

    fn busy(&self) -> Said {
        log::report(&OperationsBusy {
            what: Busy::Operation {
                application: &self.in_flight.facts.application,
                resource: self.target.name(),
                own_database: false,
            },
        });
        self.not_run()
    }

    fn not_run(&self) -> Said {
        match &self.refusal {
            Some(refusal) => Said::refusal(refusal),
            None => Failed::unavailable().into(),
        }
    }

    fn application(&self) -> &ApplicationName {
        &self.in_flight.facts.application
    }

    fn ended_by(&self) -> Option<super::transaction::RequestEnd<'_>> {
        Some(super::transaction::RequestEnd {
            in_flight: &self.in_flight,
            activity: self.activity,
        })
    }
}

/// What a backend's operation answered, by operation (a put is answered
/// in its own right, in [`StorageWork::run_put`]).
pub(super) enum Done {
    Head(Option<Metadata>),
    Get(Option<Got>),
    Delete,
    /// The page, and its cursor sealed.
    List(Page, Option<String>),
}

/// A put, its key taken and its body as the interface takes it.
struct PutWork {
    key: Key,
    source: Source,
    content_type: Option<String>,
}

/// What an operation asks once its key is taken.
enum Checked {
    Head(Key),
    Get(Key, Reading),
    Delete(Key),
    Put(PutWork),
    List(ListQuery),
}

/// A file's metadata as every answer gives it.
pub(super) fn info_of(metadata: &Metadata) -> wire::Info<'_> {
    wire::Info {
        key: metadata.key.as_str(),
        size: metadata.size,
        content_type: &metadata.content_type,
        last_modified: Seconds(metadata.modified),
        etag: &metadata.etag,
    }
}

impl StorageWork {
    fn entry(&self) -> Entry<'_> {
        Entry {
            request: self
                .activity
                .is_in_flight()
                .then_some(&*self.in_flight.facts.request),
            user: self
                .activity
                .is_in_flight()
                .then_some(&self.in_flight.facts.user.id),
            application: &self.in_flight.facts.application,
            version: VersionNumber::new(self.in_flight.facts.version).ok(),
            resource: self.target.name(),
            actor: self.actor.into(),
            operation: self.op.operation(),
            statement: Some(&self.statement),
            transaction: None,
            host: None,
            through: self.target.through(),
        }
    }

    /// An allowed operation that ends before the directory is touched: its
    /// whole entry, `failed` with `error`, and `answer`.
    async fn failed_unsent(&self, failure: Failed) -> Said {
        match self.log.failed(&self.entry(), failure.entry_word()).await {
            Ok(()) => Said::failure(&failure),
            Err(error) => {
                self.unlogged(&error);
                Said::refusal(&Refusal::log_unavailable(self.target.name()))
            }
        }
    }

    fn unlogged(&self, error: &crate::platform_db::DbError) {
        log::report(&OperationLogFailed {
            application: &self.in_flight.facts.application,
            resource: self.target.name(),
            own_database: false,
            error: error.to_string(),
        });
    }

    async fn finish(&self, id: i64, ending: &Ending<'_>) {
        if let Err(error) = self.log.finish(id, ending).await {
            self.unlogged(&error);
        }
    }

    /// The same, with the statement the operation found out only now.
    async fn finish_stating(&self, id: i64, statement: &str, ending: &Ending<'_>) {
        if let Err(error) = self.log.finish_stating(id, statement, ending).await {
            self.unlogged(&error);
        }
    }

    async fn run(mut self) -> Said {
        if let Some(refusal) = &self.refusal {
            if let Err(error) = self.log.refused(&self.entry(), refusal.reason).await {
                self.unlogged(&error);
            }
            return Said::refusal(refusal);
        }
        let resource = match &self.target {
            On::Resource {
                resource: Some(resource),
                ..
            } => Arc::clone(resource),
            // Allowed means registered as Storage: not reached.
            On::Resource { resource: None, .. } | On::Own => {
                return self.failed_unsent(Failed::unavailable()).await;
            }
        };
        let Some(asked) = self.asked.take() else {
            return self.failed_unsent(Failed::unavailable()).await;
        };
        // The key's rules, then a put's bound and its stream: before the
        // entry is begun, with nothing touched.
        let checked = match self.check(asked) {
            Ok(checked) => checked,
            Err(NotChecked { failed }) => return self.failed_unsent(failed).await,
        };
        let id = match self.log.begin(&self.entry()).await {
            Ok(id) => id,
            Err(error) => {
                self.unlogged(&error);
                return Said::refusal(&Refusal::log_unavailable(self.target.name()));
            }
        };
        // Handed to the directory: `duration_ms` runs from here, the
        // waits for a place and for a file thread included.
        let started = tokio::time::Instant::now();
        let elapsed = || Some(started.elapsed());
        // An operation that opens a body holds the place it took at its
        // decision, or waits for one among those open at once, up to
        // [`WAIT`], then fails `unavailable` and touches nothing — and is
        // given up at once when its request ends or its Application is
        // disabled meanwhile.
        let guard = match self.op.opens_a_body() {
            false => None,
            true => match self.pre_taken.take() {
                Some(guard) => Some(Arc::new(guard)),
                None => match self
                    .in_flight
                    .bodies
                    .guard(&self.storage.open, &self.in_flight.facts.application)
                    .await
                {
                    Place::Made(guard) => Some(Arc::new(guard)),
                    Place::Ended => {
                        let error = ended_why(&self.in_flight);
                        self.finish(id, &failed_ending(error, elapsed())).await;
                        return if self.in_flight.stop.is_stopped() {
                            Said::refusal(&Refusal::application_disabled())
                        } else {
                            Failed::unavailable().into()
                        };
                    }
                    Place::Waited => {
                        self.finish(
                            id,
                            &failed_ending(FailureKind::Unavailable.word(), elapsed()),
                        )
                        .await;
                        return Failed::unavailable().into();
                    }
                },
            },
        };
        match checked {
            Checked::Put(put) => self.run_put(resource, put, id, elapsed, guard).await,
            checked => {
                let Some(backend) = resource.storage() else {
                    self.finish(
                        id,
                        &failed_ending(FailureKind::Unavailable.word(), elapsed()),
                    )
                    .await;
                    return Failed::unavailable().into();
                };
                self.run_open(&backend, checked, id, elapsed, guard).await
            }
        }
    }

    /// The key's rules and a put's bound: `Err` is a failure before
    /// anything is touched, with its entry's `error` and its answer.
    fn check(&mut self, asked: Asked) -> Result<Checked, NotChecked> {
        let invalid = |rule: keys::Rule| NotChecked::new(Failed::invalid_key(rule));
        match (self.op, asked) {
            (op, Asked::Key(key)) => match Key::new(key) {
                Ok(key) => Ok(match op {
                    Op::Delete => Checked::Delete(key),
                    _ => Checked::Head(key),
                }),
                Err(rule) => Err(invalid(rule)),
            },
            (_, Asked::Get { file, reading }) => match Key::new(file) {
                Ok(key) => Ok(Checked::Get(key, reading)),
                Err(rule) => Err(invalid(rule)),
            },
            (
                _,
                Asked::Put {
                    key,
                    body,
                    content_type,
                },
            ) => match Key::new(key) {
                Err(rule) => Err(invalid(rule)),
                Ok(key) => {
                    // A put whose body was none of the kinds the glue
                    // could hand over, and one that could not make the
                    // stream it pumps into.
                    let (known, source) = match body {
                        PutBody::Busy => return Err(NotChecked::new(Failed::unavailable())),
                        PutBody::Empty => (None, Source::Whole(Bytes::new())),
                        PutBody::Text(text) => {
                            let known = u64::try_from(text.len()).unwrap_or(u64::MAX);
                            (Some(known), Source::Whole(Bytes::from(text)))
                        }
                        PutBody::Native(id) => {
                            // The request's own body when it stated a
                            // `content-length` is the one known length a
                            // native stream can have; a file's is never
                            // past the bound (the get that opened it
                            // refused to).
                            let known = self.request_body_length(id);
                            let Some(chunks) = self.taken.take() else {
                                return Err(NotChecked::new(Failed::unavailable()));
                            };
                            (
                                known,
                                Source::Stream {
                                    chunks,
                                    length: None,
                                },
                            )
                        }
                        PutBody::Pumped { id: _, length } => {
                            let Some(chunks) = self.taken.take() else {
                                return Err(NotChecked::new(Failed::unavailable()));
                            };
                            (length, Source::Stream { chunks, length })
                        }
                    };
                    // The file bound, before a byte is read, for a body
                    // whose length is known.
                    if known.is_some_and(|known| known > FILE_BYTES) {
                        return Err(NotChecked::new(Failed::limit(LimitWord::Bytes)));
                    }
                    Ok(Checked::Put(PutWork {
                        key,
                        source,
                        content_type,
                    }))
                }
            },
            (
                _,
                Asked::List {
                    prefix,
                    delimiter,
                    limit,
                    after,
                },
            ) => match keys::check_prefix(&prefix) {
                Ok(()) => Ok(Checked::List(ListQuery {
                    prefix,
                    delimiter,
                    after,
                    limit,
                })),
                Err(rule) => Err(invalid(rule)),
            },
        }
    }

    /// The length of the request's own body when it stated one, when
    /// `id` is that body's stream; a file's body has none that the put
    /// must check (the get that opened it already held the bound).
    fn request_body_length(&self, id: u64) -> Option<u64> {
        if self
            .in_flight
            .streams
            .get()
            .is_some_and(|streams| streams.request_body() == Some(id))
        {
            self.in_flight.facts.content_length
        } else {
            None
        }
    }

    /// Head, get, delete or list: the backend's operation within 10
    /// seconds of the decision, given up if the Application is disabled
    /// meanwhile. A get's entry ends when the file is open; its body is
    /// fed afterwards.
    async fn run_open(
        self,
        backend: &dyn Backend,
        checked: Checked,
        id: i64,
        elapsed: impl Fn() -> Option<Duration>,
        guard: Option<Arc<Guard>>,
    ) -> Said {
        let deadline = tokio::time::Instant::from_std(self.until.deadline());
        let stop = Arc::clone(&self.in_flight.stop);
        let activity = self.activity;
        let until = self.until.clone();
        let stopped = async move {
            if activity.is_in_flight() {
                stop.stopped().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let call = self.call(backend, checked, until);
        let ran = tokio::select! {
            biased;
            () = stopped => None,
            done = tokio::time::timeout_at(deadline, call) => Some(done.unwrap_or(Err(Failure::Time))),
        };
        let duration = elapsed();
        let Some(done) = ran else {
            // Disabled meanwhile: given up.
            self.until.give_up();
            self.finish(id, &failed_ending(APPLICATION_DISABLED, duration))
                .await;
            return Said::refusal(&Refusal::application_disabled());
        };
        match done {
            Ok(Done::Get(Some(Got::Opened(opened)))) => {
                // The file is open: the entry ends here, however much of
                // the body is read afterwards. The body is a stream the
                // host feeds, a chunk a read job on the file threads, its
                // place among the bodies open at once held by the pump
                // that feeds it — given back when it was read to its end
                // or cancelled, at the request's end, or, for a body
                // given back unread, when its sending ends.
                let Opened {
                    metadata,
                    reader,
                    taking,
                    span,
                    range_from,
                } = opened;
                let ended = Ending {
                    outcome: Outcome::Allowed,
                    error: None,
                    rows: Some(1),
                    duration,
                    began_nothing: false,
                };
                // A range is said in the statement as it was read,
                // resolved against the size.
                match taking {
                    Taking::Whole => self.finish(id, &ended).await,
                    Taking::Part(span) => {
                        let said =
                            format!("{} range {} {}", self.statement, span.offset, span.length);
                        self.finish_stating(id, &said, &ended).await;
                    }
                }
                // A get always opened a body and so always holds a place;
                // one without is answered `unavailable` rather than with a
                // body nobody holds.
                let Some(guard) = guard else {
                    return Failed::unavailable().into();
                };
                match self
                    .answer_of_open_body(metadata, taking, range_from, span, reader, guard)
                    .await
                {
                    Some(answer) => answer,
                    // No context to feed a stream through, which cannot
                    // happen while a request is in flight, or the request
                    // has the most streams open (`body_streams::MAX_OPEN`).
                    None => Failed::unavailable().into(),
                }
            }
            Ok(Done::Get(Some(Got::NotServed(metadata, why)))) => {
                // The file is there and its metadata answered: nothing was
                // opened for reading, and no place among the bodies open
                // at once is held (the guard goes with this call).
                let ended = Ending {
                    outcome: Outcome::Allowed,
                    error: None,
                    rows: Some(1),
                    duration,
                    began_nothing: false,
                };
                let said = format!("{} {}", self.statement, why.word());
                self.finish_stating(id, &said, &ended).await;
                Said::ok(&wire::Unserved {
                    info: info_of(&metadata),
                    not_served: why,
                })
            }
            Ok(Done::Get(Some(Got::NotSatisfiable(metadata)))) => {
                let failure = Failed::range_not_satisfiable(metadata.size);
                self.finish(id, &failed_ending(failure.entry_word(), duration))
                    .await;
                Said::failure(&failure)
            }
            Ok(done) => {
                let Answered { rows, said: answer } = Self::answer(done);
                let ending = Ending {
                    outcome: Outcome::Allowed,
                    error: None,
                    rows,
                    duration,
                    began_nothing: false,
                };
                self.finish(id, &ending).await;
                answer
            }
            Err(failure) => {
                let failed = failed(failure);
                self.finish(id, &failed_ending(failed.entry_word(), duration))
                    .await;
                Said::failure(&failed)
            }
        }
    }

    /// A get's answer: the file's metadata and its body as the stream the
    /// host feeds, and the pump that feeds it, owned by the request's
    /// registry of open bodies (a body given back unread is the
    /// response's: the runner takes the pump over to send it). `None`
    /// only with no context to feed a stream through, which cannot
    /// happen while a request is in flight.
    async fn answer_of_open_body(
        &self,
        metadata: Metadata,
        taking: Taking,
        range_from: RangeFrom,
        span: crate::http_read::Span,
        reader: std::sync::Arc<dyn crate::storage::Reader>,
        guard: Arc<Guard>,
    ) -> Option<Said> {
        let streams = self.in_flight.streams.get()?;
        let id = streams.create()?;
        streams.mark_program_fed(id);
        let pump = body_pump(
            reader,
            Arc::clone(streams),
            id,
            guard,
            Arc::clone(&self.in_flight.bodies),
        );
        // The length with the pump: the `content-length` the platform states
        // for a body it sends itself (the bytes of the range).
        self.in_flight.bodies.hold(id, pump, Some(span.length));
        // The glue turns the marker into the ReadableStream it names.
        Some(Said::ok(&wire::Opened {
            info: info_of(&metadata),
            range: wire::ByteRange {
                offset: span.offset,
                length: span.length,
            },
            // Said only of a request's `Range` header, which may have been
            // ignored: any other range is read as asked.
            taking: match (taking, range_from) {
                (_, RangeFrom::Explicit | RangeFrom::Nothing) => None,
                (Taking::Whole, RangeFrom::Header) => Some(wire::Extent::Whole),
                (Taking::Part(_), RangeFrom::Header) => Some(wire::Extent::Part),
            },
            body: Stream { stream: id },
        }))
    }

    /// A put: part of its request. The backend's put runs in a task of its
    /// own, so that giving it up (the request's end, a disable) lets the
    /// put end its own body — staging removed, nothing landed — instead of
    /// being cut off mid-flight; the entry is completed `failed` with
    /// `request-ended` (or `application-disabled`) at once, and the task
    /// is reaped after its own end, its answer landing nowhere.
    async fn run_put(
        self,
        resource: Arc<crate::resources::Resource>,
        put: PutWork,
        id: i64,
        elapsed: impl Fn() -> Option<Duration>,
        guard: Option<Arc<Guard>>,
    ) -> Said {
        let given_up = self.in_flight.bodies.given_up();
        let (answer_tx, answer_rx) = oneshot::channel();
        // The put's place is the task's too: a put given up still holds its
        // staging file until it has ended its body, and it counts among the
        // files open at once until then.
        let place = guard.as_ref().map(Arc::clone);
        let application = self.in_flight.facts.application.clone();
        let task = OwnedTask::spawn(async move {
            let Some(backend) = resource.storage() else {
                return;
            };
            // The put's own end removes its staging file on every failure
            // (crate::storage::directory), so this task needs no answer
            // waited for to clean up after it.
            let PutWork {
                key,
                source,
                content_type,
            } = put;
            let answer = backend
                .put(key, source, content_type, given_up, &application)
                .await;
            // Given back before the answer goes: the code's next operation
            // finds the place free.
            drop(place);
            drop(answer_tx.send(answer));
        });
        // The request's registry owns the task from here on, so that it is
        // ended in every case however this work ends — including this
        // future being dropped (the program stopping, the task cancelled):
        // the registry gives a put whose request ended its bound to remove
        // its staging file and ends it after.
        let Some(put_id) = self.in_flight.bodies.own_put(task) else {
            // The request was over before the put started: it never does.
            let error = ended_why(&self.in_flight);
            self.finish(id, &failed_ending(error, elapsed())).await;
            drop(guard);
            return Failed::unavailable().into();
        };
        let ended = self.in_flight.bodies.ended();
        let mut answer_rx = answer_rx;
        let answer = tokio::select! {
            biased;
            () = ended => None,
            answer = &mut answer_rx => Some(answer),
        };
        // A put that had landed and answered when the end came is not given
        // up: its file is there, and its entry says so. (The end and the
        // answer can both be ready in one poll, and the end is looked at
        // first.) Any other answer already there is the put given up.
        let answer = match answer {
            Some(answer) => Some(answer),
            None => match answer_rx.try_recv() {
                Ok(Ok(metadata)) => Some(Ok(Ok(metadata))),
                _ => None,
            },
        };
        let duration = elapsed();
        let Some(answer) = answer else {
            // The request ended (its own time, or a disable): the put is
            // given up, exactly as a statement still running then is
            // cancelled. Nothing lands, nothing is left in staging: the
            // task sees `given_up`, ends its body and removes its staging
            // file (or, if it cannot within the bound, is ended by the
            // registry and what is left is what the Resource's next load
            // clears).
            let error = ended_why(&self.in_flight);
            self.finish(id, &failed_ending(error, duration)).await;
            drop(guard);
            return Failed::unavailable().into();
        };
        // The task ended (its answer is here): the registry lets it go.
        self.in_flight.bodies.release_put(put_id);
        drop(guard);
        match answer {
            Ok(Ok(metadata)) => {
                let ending = Ending {
                    outcome: Outcome::Allowed,
                    error: None,
                    rows: Some(1),
                    duration,
                    began_nothing: false,
                };
                self.finish(id, &ending).await;
                Said::ok(&info_of(&metadata))
            }
            // The backend's `Stopped` is the put given up: its body saw
            // the request's end (or the Application's disable) and ended
            // without landing. That answer can be ready in the same poll
            // in which the end is set, before the `ended` arm above is
            // seen, though the request is over; the entry says what ended
            // it, whichever arm of the select came first.
            Ok(Err(Failure::Stopped)) => {
                let error = ended_why(&self.in_flight);
                self.finish(id, &failed_ending(error, duration)).await;
                Failed::unavailable().into()
            }
            Ok(Err(failure)) => {
                let failed = failed(failure);
                self.finish(id, &failed_ending(failed.entry_word(), duration))
                    .await;
                Said::failure(&failed)
            }
            // The put's task ended without its answer: aborted at the
            // request's end before it could send (its owner ends it),
            // which is the put given up. Any other way of ending
            // without an answer is its own code's, which cannot.
            Err(_) => {
                let error = if self.in_flight.bodies.is_ended() {
                    ended_why(&self.in_flight)
                } else {
                    FailureKind::Unavailable.word()
                };
                self.finish(id, &failed_ending(error, duration)).await;
                Failed::unavailable().into()
            }
        }
    }

    /// The backend's operation (head, get, delete, list).
    async fn call(
        &self,
        backend: &dyn Backend,
        checked: Checked,
        until: Until,
    ) -> Result<Done, Failure> {
        let application = &self.in_flight.facts.application;
        match checked {
            Checked::Head(key) => backend.head(key, until, application).await.map(Done::Head),
            Checked::Get(key, reading) => backend
                .get(key, reading, until, application)
                .await
                .map(Done::Get),
            Checked::Delete(key) => backend
                .delete(key, until, application)
                .await
                .map(|()| Done::Delete),
            Checked::List(query) => {
                let prefix = query.prefix.clone();
                let delimiter = query.delimiter;
                let page = backend.list(query, until, application).await?;
                // Sealed for this Resource, prefix and delimiter.
                let cursor = page.next.as_ref().map(|next| {
                    self.storage.cursors.seal(
                        self.target.name().unwrap_or_default(),
                        &prefix,
                        delimiter,
                        next,
                    )
                });
                Ok(Done::List(page, cursor))
            }
            // A put is run by [`StorageWork::run_put`].
            Checked::Put { .. } => Err(Failure::Unavailable),
        }
    }

    /// The answer and the entry's `rows`, for an operation that opens no
    /// body (a get that answered a file is answered in
    /// [`StorageWork::run_open`], its body a stream).
    pub(super) fn answer(done: Done) -> Answered {
        let (rows, said) = match done {
            Done::Head(None) | Done::Get(None) => (Some(0), Said::ok_null()),
            Done::Head(Some(metadata)) => (Some(1), Said::ok(&Some(info_of(&metadata)))),
            Done::Get(Some(_)) => {
                // Not reached: a get that found a file is answered in
                // [`StorageWork::run_open`], with its body as a stream.
                (Some(1), Failed::unavailable().into())
            }
            Done::Delete => (None, Said::ok_empty()),
            Done::List(page, cursor) => {
                let count = page.files.len() + page.folders.len();
                (
                    u64::try_from(count).ok(),
                    Said::ok(&wire::Listed {
                        files: page.files.iter().map(info_of).collect(),
                        folders: &page.folders,
                        cursor: cursor.as_deref(),
                    }),
                )
            }
        };
        Answered { rows, said }
    }
}

/// What an operation that opens no body answers: the entry's `rows`, and
/// the answer.
pub(super) struct Answered {
    pub rows: Option<u64>,
    pub said: Said,
}

/// Feeds a get's opened file into the stream the code reads: a chunk a
/// read job on the file threads, the stream bounded (`body_streams::QUEUE`), so
/// the file is read only as fast as the code (or the response sending it)
/// takes its bytes. Owned by the request's registry of open bodies (or,
/// for a body given back unread, by the response that sends it, once the
/// runner takes it over); the place the body holds among those open at
/// once is given back with this task's end, and so is its entry in the
/// registry and the request's record of the stream (`BodyStreams`) — a body that has
/// ended leaves nothing for its id.
fn body_pump(
    reader: std::sync::Arc<dyn crate::storage::Reader>,
    streams: Arc<BodyStreams>,
    id: StreamId,
    guard: Arc<Guard>,
    bodies: Arc<crate::storage::bodies::Bodies>,
) -> OwnedTask {
    OwnedTask::spawn(async move {
        loop {
            let chunk = match reader.read().await {
                // The file's exact end.
                Ok(Read::End) => {
                    drop(streams.write(id, BodyMessage::End).await);
                    break;
                }
                Ok(Read::Chunk(bytes)) => bytes,
                // The file was found shorter while it was read, or could
                // not be read: the stream fails, never ended as if whole.
                Ok(Read::Failed) | Err(_) => {
                    drop(
                        streams
                            .write(id, BodyMessage::Failure(BODY_FAILED.to_owned()))
                            .await,
                    );
                    break;
                }
            };
            // Waits for room when the channel is full (its owner ends it
            // when the request does, or the response when its sending
            // does; no timeout of its own is needed or wanted).
            if streams.write(id, BodyMessage::Chunk(chunk)).await.is_err() {
                // The stream was closed: cancelled, or the request over.
                break;
            }
        }
        // The body is whole in the stream. Its place is given back when
        // it was read to its end — the stream's channel, all of it, free
        // again — or at once when the stream is closed here (cancelled,
        // or the request over): the wait on every place of the channel
        // ends either way. A body being sent empties as the client (or
        // the response sending it) takes it, so its place ends with the
        // sending (blackbox/CONTRACT.md, "Storage: Bounds").
        if let Some(sender) = streams.feed(id) {
            drop(sender.reserve_many(sender.max_capacity()).await);
        }
        // The source is finished. Unless the engine took it for a possible
        // handoff to another Gateway call, the stream state is now removed;
        // any engine handoff is bounded by the request's call limit and is
        // cleared at request end.
        streams.source_finished(id);
        bodies.release(id);
        // The place the body holds is given back with this task's end.
        drop(guard);
    })
}

fn failed_ending(error: &str, duration: Option<Duration>) -> Ending<'_> {
    Ending {
        outcome: Outcome::Failed,
        error: Some(error),
        rows: None,
        duration,
        began_nothing: false,
    }
}

/// What Application code is told of a failure of the Storage backend; its
/// `entry_word` is the Operation log entry's `error`.
fn failed(failure: Failure) -> Failed {
    match failure {
        Failure::Bytes => Failed::limit(LimitWord::Bytes),
        Failure::Time => Failed::limit(LimitWord::Time),
        Failure::BodyFailed => Failed::body_failed(),
        Failure::KeyConflict => Failed::key_conflict(),
        Failure::NotReachable(why) => Failed::not_reachable(why),
        Failure::Full => Failed::full(),
        Failure::Unavailable | Failure::Stopped => Failed::unavailable(),
    }
}
