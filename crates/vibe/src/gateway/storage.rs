//! The five Storage operations (blackbox/CONTRACT.md, "Storage: Through the
//! raw interface"), as the host runs them, in the contract's order:
//!
//! 1. the arguments are read ([`read_storage_for`]): malformed is answered so, with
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
//! 2. select private files from the request subject or check shared access
//!    against Resources of kind `storage` only ([`ResourceCalls::decide_kind`]);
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
//! are the request's [`crate::storage::bodies::Bodies`] (crate::gateway::InFlight) and the
//! program's [`crate::storage::bodies::Open`] (crate::storage::Storage): an operation that opens
//! one waits up to [`crate::storage::bodies::WAIT`] for a place, then fails `unavailable`.
//!
//! The statement written in the entry is the operation's word and its key
//! (crate::storage::key::quoted); no entry holds a file's contents, content
//! type, size or the cursor.

use std::sync::Arc;
use std::time::{Duration, Instant};

use authz::AccessLevel;
use bytes::Bytes;
use tokio::sync::oneshot;

use super::Guard as CallGuard;
use super::accounting::{Audit, Intent};
use super::args::{Args, Asked, PutBody, Shape, read_storage_for};
use super::request::{InFlight, ended_why};
use super::vocabulary::{FailureKind, LimitWord};
use super::wire::{self, Stream};
use super::{
    APPLICATION_DISABLED, Activity, Decision, Failed, On, Refusal, ResourceCalls, Said, malformed,
};
use crate::body_streams::{Taken, Writer};
use crate::boundary::BodyMessage;
use crate::calendar::Seconds;
use crate::http_read::Taking;
use crate::oplog::{Ending, Operation, Outcome};
use crate::storage::bodies::Place;
use crate::storage::cursor::Binding;
use crate::storage::directory::FileBackend;
use crate::storage::{
    BODY_FAILED, Backend, Delimiter, FILE_BYTES, Failure, Got, Guard, Key, ListQuery, Metadata,
    OPERATION_TIME, Opened, Page, RangeFrom, Read, Reading, Source, Storage, Until, key as keys,
};
use crate::task::OwnedTask;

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
            Self::Head => Shape::Key,
            Self::Delete => Shape::Delete,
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

impl Asked {
    fn operation(&self) -> Op {
        match self {
            Self::Head(_) => Op::Head,
            Self::Delete(_) => Op::Delete,
            Self::Get { .. } => Op::Get,
            Self::Put { .. } => Op::Put,
            Self::List { .. } => Op::List,
        }
    }
}

/// The entry's statement: the word and the key, or the prefix and the
/// delimiter.
fn statement(op: Op, asked: &Asked) -> String {
    match asked {
        Asked::Head(key)
        | Asked::Delete(key)
        | Asked::Get { file: key, .. }
        | Asked::Put { key, .. } => {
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

pub(super) struct Files {
    pub(super) shared: ResourceCalls,
    pub(super) storage: Arc<Storage>,
}

impl Files {
    pub(super) fn body_place(&self, in_flight: &InFlight) -> Option<Guard> {
        in_flight
            .bodies
            .try_guard(&self.storage.open, in_flight.facts.application())
    }

    /// A Storage operation: read, decided and dispatched as every
    /// operation is. The call's guard travels into the work, with its
    /// arguments; a call answered at once here drops it, holding nothing.
    pub(super) fn operate(
        &self,
        op: Op,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        args: Args,
        held: CallGuard,
        place: Option<Guard>,
    ) -> Decision {
        let read = match read_storage_for(
            op.shape(),
            args,
            &self.storage.cursors,
            Some(&in_flight.facts),
        ) {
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
            let streams = in_flight.streams();
            let known = match body {
                PutBody::Native(id) => streams.is_some_and(|streams| streams.is_program_fed(*id)),
                PutBody::Pumped { id, .. } => streams.is_some_and(|streams| streams.is_guest(*id)),
                PutBody::Empty | PutBody::Text(_) | PutBody::Busy => true,
            };
            if !known {
                return malformed(super::args::Problem::BodyKinds.words());
            }
        }
        let op = read.asked.operation();
        let decided = Instant::now();
        let authorized = match self.shared.authorize(
            in_flight,
            activity,
            Intent {
                actor: read.actor,
                target: read.target.resolved(),
                needed: op.needed(),
                operation: op.operation(),
                statement: statement(op, &read.asked),
                transaction: None,
            },
            held,
        ) {
            Ok(authorized) => authorized,
            Err(decision) => return decision,
        };
        // A put holds its place among the bodies open at once from its
        // decision on, before its first byte ("Storage: Bounds"), and a
        // get takes its own in the order it is decided: taken here,
        // inside the code's call, so that the operations of one request
        // reach the registry in their own order; one that finds none free
        // waits in its task (up to [`crate::storage::bodies::WAIT`], ended by the request's end).
        // The place may have been taken when the call's head was admitted
        // ([`super::Gateway::body_place`]): a call refused here gives it back.
        let pre_taken = if op.opens_a_body() {
            place.or_else(|| self.body_place(in_flight))
        } else {
            None
        };
        // Transfer the stream only after authorization. Another put may
        // already have taken it since the initial body check.
        let taken = if let Asked::Put {
            body: body @ (PutBody::Native(id) | PutBody::Pumped { id, .. }),
            ..
        } = &read.asked
        {
            let Some(taken) = in_flight.streams().and_then(|streams| {
                let length = match body {
                    PutBody::Pumped { length, .. } => *length,
                    PutBody::Native(_) if streams.request_body() == Some(*id) => {
                        in_flight.facts.content_length
                    }
                    _ => None,
                };
                streams.take_for_call(*id, length)
            }) else {
                return malformed(
                    "`body` is a ReadableStream that was already given to another put of this request",
                );
            };
            Some(taken)
        } else {
            None
        };
        let storage = Arc::clone(&self.storage);
        let until = Until::new(decided + OPERATION_TIME);
        self.shared.run_authorized(authorized, move |audit| {
            StorageWork {
                audit,
                storage,
                until,
            }
            .run(read.asked, taken, pre_taken)
        })
    }
}

/// The operation retains only its audit and backend handles after moving
/// the decoded arguments and any reserved body into execution.
pub(super) struct StorageWork {
    audit: Audit,
    storage: Arc<Storage>,
    until: Until,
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
    async fn run(self, asked: Asked, taken: Option<Taken>, pre_taken: Option<Guard>) -> Said {
        // The key's rules, then a put's bound and its stream: before the
        // entry is begun, with nothing touched.
        let opens_a_body = asked.operation().opens_a_body();
        let checked = match self.check(asked, taken) {
            Ok(checked) => checked,
            Err(NotChecked { failed }) => return self.audit.failed_unsent(failed).await,
        };
        let id = match self.audit.begin().await {
            Ok(id) => id,
            Err(said) => return said,
        };
        // Handed to the directory: `duration_ms` runs from here, the
        // waits for a place and for a file thread included.
        let started = tokio::time::Instant::now();
        let elapsed = || Some(started.elapsed());
        // An operation that opens a body holds the place it took at its
        // decision, or waits for one among those open at once, up to
        // [`crate::storage::bodies::WAIT`], then fails `unavailable` and touches nothing — and is
        // given up at once when its request ends or its Application is
        // disabled meanwhile.
        let guard = match opens_a_body {
            false => None,
            true => match pre_taken {
                Some(guard) => Some(Arc::new(guard)),
                None => match self
                    .audit
                    .in_flight
                    .bodies
                    .guard(&self.storage.open, self.audit.in_flight.facts.application())
                    .await
                {
                    Place::Made(guard) => Some(Arc::new(guard)),
                    Place::Ended => {
                        let error = ended_why(&self.audit.in_flight.stop);
                        self.audit
                            .finish(id, &failed_ending(error, elapsed()))
                            .await;
                        return if self.audit.in_flight.stop.is_stopped() {
                            Said::refusal(&Refusal::application_disabled())
                        } else {
                            Failed::unavailable().into()
                        };
                    }
                    Place::Waited => {
                        self.audit
                            .finish(
                                id,
                                &failed_ending(FailureKind::Unavailable.word(), elapsed()),
                            )
                            .await;
                        return Failed::unavailable().into();
                    }
                },
            },
        };
        let private_base = if matches!(&self.audit.target, On::Private(_)) {
            let deadline = tokio::time::Instant::from_std(self.until.deadline());
            let ready = tokio::time::timeout_at(
                deadline,
                self.storage
                    .private_root
                    .ready_for_operation(self.audit.in_flight.facts.application()),
            )
            .await;
            match ready {
                Ok(Some(base)) => Some(base),
                _ => {
                    self.audit
                        .finish(
                            id,
                            &failed_ending(FailureKind::Unavailable.word(), elapsed()),
                        )
                        .await;
                    return Failed::unavailable().into();
                }
            }
        } else {
            None
        };
        let backend = match &self.audit.target {
            On::Private(namespace) => private_base
                .as_ref()
                .map(|base| FileBackend::private(&self.storage, base, namespace)),
            On::Resource {
                resource: Some(resource),
                ..
            } => resource.storage().map(|directory| directory.backend()),
            On::Resource { resource: None, .. } | On::Own => None,
        };
        let Some(backend) = backend else {
            self.audit
                .finish(
                    id,
                    &failed_ending(FailureKind::Unavailable.word(), elapsed()),
                )
                .await;
            return Failed::unavailable().into();
        };
        match checked {
            Checked::Put(put) => self.run_put(backend, put, id, elapsed, guard).await,
            checked => self.run_open(&backend, checked, id, elapsed, guard).await,
        }
    }

    /// The key's rules and a put's bound: `Err` is a failure before
    /// anything is touched, with its entry's `error` and its answer.
    fn check(&self, asked: Asked, taken: Option<Taken>) -> Result<Checked, NotChecked> {
        let invalid = |rule: keys::Rule| NotChecked::new(Failed::invalid_key(rule));
        match asked {
            Asked::Head(key) => Key::new(key).map(Checked::Head).map_err(invalid),
            Asked::Delete(key) => Key::new(key).map(Checked::Delete).map_err(invalid),
            Asked::Get { file, reading } => Key::new(file)
                .map(|key| Checked::Get(key, reading))
                .map_err(invalid),
            Asked::Put {
                key,
                body,
                content_type,
            } => match Key::new(key) {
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
                        PutBody::Native(_) | PutBody::Pumped { .. } => {
                            let Some(taken) = taken else {
                                return Err(NotChecked::new(Failed::unavailable()));
                            };
                            // The client's declared length is an early bound.
                            // Only guest-pumped bytes carry an exact length
                            // into the backend's stream reader.
                            let known = taken.length();
                            let length = if matches!(body, PutBody::Pumped { .. }) {
                                known
                            } else {
                                None
                            };
                            (
                                known,
                                Source::Stream {
                                    chunks: taken.into_chunks(),
                                    length,
                                },
                            )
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
            Asked::List {
                prefix,
                delimiter,
                limit,
                after,
            } => match keys::check_prefix(&prefix) {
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
        let stop = &self.audit.in_flight.stop;
        let until = self.until.clone();
        let call = self.call(backend, checked, until);
        let ran = tokio::select! {
            biased;
            () = stop.stopped() => None,
            done = tokio::time::timeout_at(deadline, call) => Some(done.unwrap_or(Err(Failure::Time))),
        };
        let duration = elapsed();
        let Some(done) = ran else {
            // Disabled meanwhile: given up.
            self.until.give_up();
            self.audit
                .finish(id, &failed_ending(APPLICATION_DISABLED, duration))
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
                    Taking::Whole => self.audit.finish(id, &ended).await,
                    Taking::Part(span) => {
                        let said = format!(
                            "{} range {} {}",
                            self.audit.statement, span.offset, span.length
                        );
                        self.audit.finish_stating(id, &said, &ended).await;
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
                let said = format!("{} {}", self.audit.statement, why.word());
                self.audit.finish_stating(id, &said, &ended).await;
                Said::ok(&wire::Unserved {
                    info: info_of(&metadata),
                    not_served: why,
                })
            }
            Ok(Done::Get(Some(Got::NotSatisfiable(metadata)))) => {
                let failure = Failed::range_not_satisfiable(metadata.size);
                self.audit
                    .finish(id, &failed_ending(failure.entry_word(), duration))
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
                self.audit.finish(id, &ending).await;
                answer
            }
            Err(failure) => {
                let failed = failed(failure);
                self.audit
                    .finish(id, &failed_ending(failed.entry_word(), duration))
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
        let streams = self.audit.in_flight.streams()?;
        let writer = streams.writer()?;
        let id = writer.id();
        let pump = body_pump(
            reader,
            writer,
            guard,
            Arc::downgrade(&self.audit.in_flight.bodies),
        );
        // The length with the pump: the `content-length` the platform states
        // for a body it sends itself (the bytes of the range).
        self.audit
            .in_flight
            .bodies
            .hold(id, pump, Some(span.length));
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
        backend: FileBackend,
        put: PutWork,
        id: i64,
        elapsed: impl Fn() -> Option<Duration>,
        guard: Option<Arc<Guard>>,
    ) -> Said {
        let given_up = self.audit.in_flight.bodies.given_up();
        let (answer_tx, answer_rx) = oneshot::channel();
        // The put's place is the task's too: a put given up still holds its
        // staging file until it has ended its body, and it counts among the
        // files open at once until then.
        let place = guard.as_ref().map(Arc::clone);
        let application = self.audit.in_flight.facts.application().clone();
        let task = OwnedTask::spawn(async move {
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
        let Some(put_id) = self.audit.in_flight.bodies.own_put(task) else {
            // The request was over before the put started: it never does.
            let error = ended_why(&self.audit.in_flight.stop);
            self.audit
                .finish(id, &failed_ending(error, elapsed()))
                .await;
            drop(guard);
            return Failed::unavailable().into();
        };
        let ended = self.audit.in_flight.bodies.ended();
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
            let error = ended_why(&self.audit.in_flight.stop);
            self.audit.finish(id, &failed_ending(error, duration)).await;
            drop(guard);
            return Failed::unavailable().into();
        };
        // The task ended (its answer is here): the registry lets it go.
        self.audit.in_flight.bodies.release_put(put_id);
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
                self.audit.finish(id, &ending).await;
                Said::ok(&info_of(&metadata))
            }
            // The backend's `Stopped` is the put given up: its body saw
            // the request's end (or the Application's disable) and ended
            // without landing. That answer can be ready in the same poll
            // in which the end is set, before the `ended` arm above is
            // seen, though the request is over; the entry says what ended
            // it, whichever arm of the select came first.
            Ok(Err(Failure::Stopped)) => {
                let error = ended_why(&self.audit.in_flight.stop);
                self.audit.finish(id, &failed_ending(error, duration)).await;
                Failed::unavailable().into()
            }
            Ok(Err(failure)) => {
                let failed = failed(failure);
                self.audit
                    .finish(id, &failed_ending(failed.entry_word(), duration))
                    .await;
                Said::failure(&failed)
            }
            // The put's task ended without its answer: aborted at the
            // request's end before it could send (its owner ends it),
            // which is the put given up. Any other way of ending
            // without an answer is its own code's, which cannot.
            Err(_) => {
                let error = if self.audit.in_flight.bodies.is_ended() {
                    ended_why(&self.audit.in_flight.stop)
                } else {
                    FailureKind::Unavailable.word()
                };
                self.audit.finish(id, &failed_ending(error, duration)).await;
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
        let application = self.audit.in_flight.facts.application();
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
                let binding = match &self.audit.target {
                    On::Resource { name, .. } => Binding::Shared(name),
                    On::Private(namespace) => Binding::Private(namespace),
                    On::Own => return Err(Failure::Unavailable),
                };
                // Sealed for this namespace, prefix and delimiter.
                let cursor = page
                    .next
                    .as_ref()
                    .map(|next| self.storage.cursors.seal(binding, &prefix, delimiter, next));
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
    writer: Writer,
    guard: Arc<Guard>,
    bodies: std::sync::Weak<crate::storage::bodies::Bodies>,
) -> OwnedTask {
    OwnedTask::spawn(async move {
        loop {
            let chunk = match reader.read().await {
                // The file's exact end.
                Ok(Read::End) => {
                    drop(writer.feed.send(BodyMessage::End).await);
                    break;
                }
                Ok(Read::Chunk(bytes)) => bytes,
                // The file was found shorter while it was read, or could
                // not be read: the stream fails, never ended as if whole.
                Ok(Read::Failed) | Err(_) => {
                    drop(
                        writer
                            .feed
                            .send(BodyMessage::Failure(BODY_FAILED.to_owned()))
                            .await,
                    );
                    break;
                }
            };
            // Waits for room when the channel is full (its owner ends it
            // when the request does, or the response when its sending
            // does; no timeout of its own is needed or wanted).
            if writer.feed.send(BodyMessage::Chunk(chunk)).await.is_err() {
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
        let sender = &writer.feed;
        drop(sender.reserve_many(sender.max_capacity()).await);
        // The source is finished. Unless the engine took it for a possible
        // handoff to another Gateway call, the stream state is now removed;
        // any engine handoff is bounded by the request's call limit and is
        // cleared at request end.
        let id = writer.id();
        writer.finished();
        if let Some(bodies) = bodies.upgrade() {
            bodies.release(id);
        }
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
