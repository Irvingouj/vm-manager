//! The program-side adapter for calls made by one request's engine.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use openworkers_runtime_v8::runtime::stream_manager::{
    DEFAULT_HIGH_WATER_MARK, StreamChunk, StreamManager,
};
use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};

use crate::boundary::{
    self, Activity, Admission, BindingCall, BodyHandoff, BodyMarkerKind, BodyMessage, BodyReceiver,
    CallBody, CallDecision, CallHead, FetchCall, HostCall, Permit, Program, ProgramFuture,
};
use crate::gateway::{
    Admit, Decision, Failed, FetchDecision, Gateway, Guard, LIMIT, LimitWord, Refusal, Said,
};
use crate::log;
use crate::open::Open;
use crate::oplog::Outcome;
use crate::task::OwnedTask;

use super::InFlight;

pub struct RequestProgram {
    in_flight: Arc<InFlight>,
    gateway: Arc<dyn Gateway>,
    body_tasks: Mutex<Vec<ProgramBodyTask>>,
    guest_streams: Mutex<HashMap<u64, u64>>,
    // At most one entry per source named by the request's 1,024 bounded
    // calls, plus its one request-body stream.
    // Serializing its short handoff decision prevents concurrent calls from
    // taking a temporary receiver installed by a call that will be refused.
    body_locks: Mutex<HashMap<u64, Arc<tokio::sync::Mutex<()>>>>,
    /// How many of the calls made in flight have been decided (their
    /// `host-call` record is written, or they were answered at their head):
    /// at most the request's calls, a number.
    decided: Arc<watch::Sender<u64>>,
}

/// One call made in flight, not yet decided. It counts as decided once, when
/// [`Decide::done`] is called or, if the call never gets that far (the engine
/// process let go of it), when it is dropped. A call made with no request in
/// flight counts for nothing.
struct Decide {
    counter: Option<Arc<watch::Sender<u64>>>,
}

impl Decide {
    fn done(&mut self) {
        if let Some(counter) = self.counter.take() {
            counter.send_modify(|n| *n = n.saturating_add(1));
        }
    }
}

impl Drop for Decide {
    fn drop(&mut self) {
        self.done();
    }
}

/// What a call's head said to the program.
enum Settled {
    /// The call is answered; its arguments are not needed.
    Answered(Open),
    /// A `fetch`: a call to take whose arguments are needed, and whose place
    /// in the program's bounds is not taken at its size.
    Fetch,
    /// A call of an Application operation of this many bytes of arguments.
    Sized(u64),
}

/// A task that moves a body of the stream `stream`, ended with its owner.
struct ProgramBodyTask {
    stream: u64,
    task: OwnedTask,
}

/// Whose receiver the program stream has while a call decides on its body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Receiver {
    /// Its own.
    Original,
    /// One installed for this call, fed from the engine's chunks, removed
    /// again when the call does not take the body.
    Temporary,
}

/// Whether the program stream had been taken before this call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TakenBefore {
    Yes,
    No,
}

impl TakenBefore {
    fn of(streams: &StreamManager, stream: u64) -> Self {
        if streams.was_taken(stream) {
            Self::Yes
        } else {
            Self::No
        }
    }
}

struct PendingCallBody {
    stream: u64,
    marker: BodyMarkerKind,
    chunks: Option<BodyReceiver>,
    sender: Option<mpsc::Sender<StreamChunk>>,
    handoff: Option<tokio::sync::oneshot::Sender<BodyHandoff>>,
    receiver: Receiver,
    taken_before: TakenBefore,
}

/// What the program takes for a call when its head is admitted, and holds
/// until the call is answered: its place among the calls not yet answered
/// and, for an operation that opens a body, its place among the bodies the
/// request has open.
struct Held {
    call: Guard,
    place: Option<crate::storage::Guard>,
    decide: Decide,
}

/// A stream an answer gave back unread, as the connection takes it: its
/// bytes, and the task that feeds them, which outlives the request.
pub struct TakenStream {
    /// The connection's byte channel (`crate::sent`): a failure is the text
    /// a reader of a failed body is told.
    pub chunks: mpsc::Receiver<boundary::VendorChunk>,
    pub pump: OwnedTask,
}

log::record_type! {
    /// One host call of Application code, decided: `request` and `user` only
    /// while the request is in flight; `reason` when refused; `host`, the
    /// host of an outbound call and no more of its address.
    HostCallRecord<'a> = "host-call", Info {
        request: Option<&'a str>,
        application: &'a str,
        user: Option<&'a str>,
        operation: &'a str,
        outcome: Outcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        host: Option<&'a str>,
    }
}

impl RequestProgram {
    /// A call made now, to be counted as decided.
    fn deciding(&self, head: &CallHead) -> Decide {
        Decide {
            counter: head
                .active
                .is_in_flight()
                .then(|| Arc::clone(&self.decided)),
        }
    }

    pub fn new(in_flight: Arc<InFlight>, gateway: Arc<dyn Gateway>) -> Self {
        Self {
            in_flight,
            gateway,
            body_tasks: Mutex::new(Vec::new()),
            guest_streams: Mutex::new(HashMap::new()),
            body_locks: Mutex::new(HashMap::new()),
            decided: Arc::new(watch::channel(0).0),
        }
    }

    /// What a call's head alone says to the program: whatever needs no
    /// arguments is answered here, and what is left is a call to take.
    fn settle(&self, head: &CallHead) -> Settled {
        self.set_request_ends(head.remaining);
        let activity = head.active;
        if head.binding == boundary::PLATFORM_BINDING {
            return Settled::Answered(self.platform_call(&head.operation, activity));
        }
        let size = match &head.decision {
            CallDecision::Refused => {
                self.host_call(activity, &head.operation, Some(LIMIT));
                return Settled::Answered(limit(LimitWord::Arguments));
            }
            CallDecision::WouldRefuse(word) => {
                let answer = match LimitWord::of(word) {
                    Some(LimitWord::Calls) => limit(LimitWord::Calls),
                    _ => limit(LimitWord::Arguments),
                };
                self.host_call(activity, &head.operation, Some(LIMIT));
                return Settled::Answered(answer);
            }
            CallDecision::Missing => None,
            CallDecision::Size(size) => Some(*size),
        };

        if head.binding == boundary::FETCH_BINDING
            && FetchCall::of(&head.operation) == Some(FetchCall::Fetch)
        {
            return Settled::Fetch;
        }

        if head.binding != boundary::APPLICATION_BINDING {
            let refusal = match activity {
                Activity::InFlight => Refusal::unknown_operation(&head.operation),
                Activity::Ended => Refusal::no_request(),
            };
            self.host_call(activity, &head.operation, Some(refusal.reason));
            return Settled::Answered(refusal.to_wire());
        }

        match size {
            Some(size) => Settled::Sized(size),
            None => {
                self.host_call(activity, &head.operation, Some(LIMIT));
                Settled::Answered(limit(LimitWord::Arguments))
            }
        }
    }

    /// Takes a call's place in the Application's share and the program's
    /// 256 MiB at its size, before its arguments are read (ADR 0024).
    async fn take_place(&self, head: &CallHead, size: u64) -> Result<Guard, Open> {
        match self.gateway.admit(&self.in_flight, size) {
            Admit::Taken(guard) => Ok(guard),
            Admit::Refused(Decision { refused, answer }) => {
                self.host_call(head.active, &head.operation, refused);
                Err(answer.await)
            }
        }
    }

    async fn admit_call(&self, head: &CallHead) -> Admission {
        let mut decide = self.deciding(head);
        match self.settle(head) {
            Settled::Answered(answer) => {
                decide.done();
                Admission::Answer(answer)
            }
            Settled::Fetch => Admission::Take(Some(Permit::new(decide))),
            Settled::Sized(size) => {
                // The place among the request's open bodies, now, in the
                // order the calls were made: before anything that waits.
                let place = match head.active {
                    Activity::InFlight => self.gateway.body_place(&self.in_flight, &head.operation),
                    Activity::Ended => None,
                };
                match self.take_place(head, size).await {
                    Ok(call) => Admission::Take(Some(Permit::new(Held {
                        call,
                        place,
                        decide,
                    }))),
                    Err(answer) => {
                        decide.done();
                        Admission::Answer(answer)
                    }
                }
            }
        }
    }

    async fn invoke_call(&self, call: BindingCall, bodies: Vec<CallBody>) -> Open {
        let BindingCall {
            head,
            mut args,
            permit,
        } = call;
        let activity = head.active;
        let size = match self.settle(&head) {
            Settled::Answered(answer) => {
                // Counted as decided when the permit (if any) is dropped.
                return answer;
            }
            Settled::Fetch => {
                let mut decide = match permit.and_then(Permit::into_held::<Decide>) {
                    Some(decide) => decide,
                    None => self.deciding(&head),
                };
                let (pending, body_locks) = match activity {
                    Activity::InFlight => {
                        let body_locks = self.lock_call_bodies(&bodies).await;
                        (self.prepare_call_bodies(&mut args, bodies), body_locks)
                    }
                    Activity::Ended => (Vec::new(), Vec::new()),
                };
                // The gateway's reader of a fetch reads the arguments as its
                // types (`outbound::request::read`).
                let FetchDecision {
                    decision:
                        Decision {
                            refused,
                            mut answer,
                        },
                    host,
                } = self.gateway.fetch(&self.in_flight, activity, &args);
                let at_once = answered_at_once(&mut answer);
                self.finish_call_bodies(pending, AnswerReady::of(at_once.as_ref()));
                self.host_call_to(activity, FetchCall::Fetch.word(), refused, host.as_deref());
                decide.done();
                drop(body_locks);
                return match at_once {
                    Some(answer) => answer,
                    None => answer.await,
                };
            }
            Settled::Sized(size) => size,
        };
        // The place was taken when the head came, before the arguments were
        // sent; a program that was not asked takes it now.
        let Held {
            call: held,
            place,
            mut decide,
        } = match permit.and_then(Permit::into_held::<Held>) {
            Some(held) => held,
            None => {
                let decide = self.deciding(&head);
                match self.take_place(&head, size).await {
                    Ok(call) => Held {
                        call,
                        place: None,
                        decide,
                    },
                    Err(answer) => return answer,
                }
            }
        };
        let takes_body =
            activity.is_in_flight() && HostCall::of(&head.operation) == Some(HostCall::StoragePut);
        let (pending, body_locks) = if takes_body {
            let body_locks = self.lock_call_bodies(&bodies).await;
            (self.prepare_call_bodies(&mut args, bodies), body_locks)
        } else {
            (Vec::new(), Vec::new())
        };
        // The gateway's readers read the arguments as their types
        // (`gateway::Args`), a put's body moved, not copied.
        let Decision {
            refused,
            mut answer,
        } = self.gateway.operate(
            &self.in_flight,
            activity,
            &head.operation,
            args,
            held,
            place,
        );
        let at_once = answered_at_once(&mut answer);
        self.finish_call_bodies(pending, AnswerReady::of(at_once.as_ref()));
        self.host_call(activity, &head.operation, refused);
        decide.done();
        drop(body_locks);
        match at_once {
            Some(answer) => answer,
            None => answer.await,
        }
    }

    async fn lock_call_bodies(&self, bodies: &[CallBody]) -> Vec<tokio::sync::OwnedMutexGuard<()>> {
        let mut ids: Vec<u64> = bodies
            .iter()
            .map(|body| body.description.local_stream)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let locks = {
            let mut known = self.body_locks.lock();
            ids.into_iter()
                .map(|id| {
                    Arc::clone(
                        known
                            .entry(id)
                            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
                    )
                })
                .collect::<Vec<_>>()
        };
        loop {
            let mut guards = Vec::with_capacity(locks.len());
            let mut blocked = None;
            for lock in &locks {
                match Arc::clone(lock).try_lock_owned() {
                    Ok(guard) => guards.push(guard),
                    Err(_) => {
                        blocked = Some(Arc::clone(lock));
                        break;
                    }
                }
            }
            let Some(blocked) = blocked else {
                return guards;
            };
            // Never wait while holding another stream's lock. Recheck all
            // locks in id order after the contended one becomes available.
            drop(guards);
            drop(blocked.lock_owned().await);
        }
    }

    fn prepare_call_bodies(&self, args: &mut Open, bodies: Vec<CallBody>) -> Vec<PendingCallBody> {
        let Some(streams) = self.in_flight.streams.get().map(Arc::clone) else {
            return Vec::new();
        };
        let mut pending = Vec::new();
        for body in bodies {
            match body.description.marker {
                BodyMarkerKind::Native => {
                    let Some(program_stream) = body.description.program_stream else {
                        continue;
                    };
                    if body.description.finished {
                        replace_marker(args, BodyMarkerKind::Native, boundary::NO_STREAM_ID);
                        continue;
                    }
                    let taken_before = TakenBefore::of(&streams, program_stream);
                    let Some(handoff) = body.handoff else {
                        continue;
                    };
                    let mut chunks = body.chunks;
                    let mut sender = None;
                    let mut receiver = Receiver::Original;
                    if taken_before == TakenBefore::No
                        && let Some(source) = chunks.take()
                    {
                        let (pump, temporary) = mpsc::channel(DEFAULT_HIGH_WATER_MARK + 1);
                        if streams.replace_host_fed_receiver(program_stream, temporary) {
                            chunks = Some(source);
                            sender = Some(pump);
                            receiver = Receiver::Temporary;
                        }
                    }
                    // Keep the decision channel even when a temporary
                    // receiver could not be installed: the Gateway may take
                    // the original program stream directly.
                    pending.push(PendingCallBody {
                        stream: program_stream,
                        marker: BodyMarkerKind::Native,
                        chunks,
                        sender,
                        handoff: Some(handoff),
                        receiver,
                        taken_before,
                    });
                }
                BodyMarkerKind::Pumped => {
                    let existing = self
                        .guest_streams
                        .lock()
                        .get(&body.description.local_stream)
                        .copied();
                    let (program_stream, created) = match existing {
                        Some(program_stream) => (Some(program_stream), Made::Before),
                        None => match streams.create_stream("engine body".to_owned()) {
                            Some(program_stream) => {
                                streams.mark_guest_stream(program_stream);
                                self.guest_streams
                                    .lock()
                                    .insert(body.description.local_stream, program_stream);
                                (Some(program_stream), Made::Now)
                            }
                            None => {
                                self.guest_streams
                                    .lock()
                                    .insert(body.description.local_stream, boundary::NO_STREAM_ID);
                                (None, Made::Now)
                            }
                        },
                    };
                    let Some(program_stream) = program_stream else {
                        replace_marker(args, BodyMarkerKind::Pumped, boundary::NO_STREAM_ID);
                        continue;
                    };
                    replace_marker(args, BodyMarkerKind::Pumped, program_stream);
                    let taken_before = TakenBefore::of(&streams, program_stream);
                    let closes = created == Made::Now || taken_before == TakenBefore::No;
                    let Some(chunks) = body.chunks else {
                        if closes {
                            streams.close_stream(program_stream);
                        }
                        continue;
                    };
                    let Some(handoff) = body.handoff else {
                        if closes {
                            streams.close_stream(program_stream);
                        }
                        continue;
                    };
                    if taken_before == TakenBefore::No && streams.has_receiver(program_stream) {
                        pending.push(PendingCallBody {
                            stream: program_stream,
                            marker: BodyMarkerKind::Pumped,
                            chunks: Some(chunks),
                            sender: None,
                            handoff: Some(handoff),
                            receiver: Receiver::Original,
                            taken_before,
                        });
                    }
                }
            }
        }
        pending
    }

    /// Settles what the program did with each body of a call whose decision
    /// has been made. `ready` says whether the answer needs no work (the call
    /// was refused or found malformed as it was made). A body not taken by such a
    /// call is not spoken of at all (the engine process gives the code's
    /// stream back as a call never made leaves it); one not taken by a call
    /// that went on to work is released, and the code's stream stays the
    /// call's, locked (blackbox/CONTRACT.md, Storage, "a put that is refused").
    fn finish_call_bodies(&self, pending: Vec<PendingCallBody>, ready: AnswerReady) {
        let Some(streams) = self.in_flight.streams.get().map(Arc::clone) else {
            return;
        };
        for mut body in pending {
            let taken = streams.was_taken(body.stream) && body.taken_before == TakenBefore::No;
            if !taken {
                if body.receiver == Receiver::Temporary && !streams.was_taken(body.stream) {
                    streams.remove_deferred_host_fed_receiver(body.stream);
                }
                if let Some(handoff) = body.handoff.take()
                    && ready == AnswerReady::Later
                {
                    let _sent = handoff.send(BodyHandoff::Released);
                }
                continue;
            }
            if let Some(chunks) = body.chunks.take() {
                let task = match body.marker {
                    BodyMarkerKind::Native => body
                        .sender
                        .take()
                        .map(|sender| pump_native_body(sender, chunks)),
                    BodyMarkerKind::Pumped => {
                        if !streams.has_sender(body.stream) {
                            None
                        } else {
                            Some(pump_program_body(Arc::clone(&streams), body.stream, chunks))
                        }
                    }
                };
                if let Some(task) = task {
                    self.own_body_task(body.stream, task);
                }
            }
            if let Some(handoff) = body.handoff.take() {
                let _sent = handoff.send(BodyHandoff::Taken);
            }
        }
    }

    fn own_body_task(&self, stream: u64, task: OwnedTask) {
        let mut tasks = self.body_tasks.lock();
        tasks.retain(|task| !task.task.is_finished());
        tasks.push(ProgramBodyTask { stream, task });
    }

    fn platform_call(&self, name: &str, activity: Activity) -> Open {
        if activity.has_ended() {
            return Refusal::no_request().to_wire();
        }
        let refusal = Refusal::unknown_operation(name);
        self.host_call(activity, name, Some(refusal.reason));
        refusal.to_wire()
    }

    fn set_request_ends(&self, remaining: Duration) {
        let now = tokio::time::Instant::now();
        let ends = now.checked_add(remaining).unwrap_or(now);
        let _set = self.in_flight.ends.set(ends);
    }

    fn host_call(&self, activity: Activity, operation: &str, refused: Option<&str>) {
        self.host_call_to(activity, operation, refused, None);
    }

    /// A `host-call` record; `host` is the host of an outbound call, and no
    /// more of its address.
    fn host_call_to(
        &self,
        activity: Activity,
        operation: &str,
        refused: Option<&str>,
        host: Option<&str>,
    ) {
        let in_flight = activity.is_in_flight();
        log::report(&HostCallRecord {
            request: in_flight.then_some(&*self.in_flight.request),
            application: &self.in_flight.application,
            user: in_flight.then_some(self.in_flight.user.id.as_str()),
            operation,
            outcome: if refused.is_some() {
                Outcome::Refused
            } else {
                Outcome::Allowed
            },
            reason: refused,
            host,
        });
    }
}

/// Whether the program stream of a pumped body was made by this call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    Now,
    Before,
}

/// Whether a call's answer was ready as the call was decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnswerReady {
    /// Ready at once: the call was refused or found malformed as it was made.
    AtOnce,
    /// The answer takes work, and is awaited.
    Later,
}

impl AnswerReady {
    fn of(at_once: Option<&Open>) -> Self {
        match at_once {
            Some(_) => Self::AtOnce,
            None => Self::Later,
        }
    }
}

/// The answer of a call, when it is ready at once (polled once, with no
/// waker: a call decided with no work to wait for); otherwise `None`, and
/// the answer is awaited as it was.
fn answered_at_once(answer: &mut crate::gateway::Answer) -> Option<Open> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match answer.as_mut().poll(&mut context) {
        std::task::Poll::Ready(value) => Some(value),
        std::task::Poll::Pending => None,
    }
}

impl Program for RequestProgram {
    fn admit<'a>(&'a self, head: &'a CallHead) -> ProgramFuture<'a, Admission> {
        Box::pin(self.admit_call(head))
    }

    fn invoke<'a>(&'a self, call: BindingCall, bodies: Vec<CallBody>) -> ProgramFuture<'a, Open> {
        Box::pin(self.invoke_call(call, bodies))
    }

    fn calls_decided(&self, calls: u64) -> ProgramFuture<'_, ()> {
        Box::pin(async move {
            let mut count = self.decided.subscribe();
            // The caller bounds the wait.
            let _reached = count.wait_for(|decided| *decided >= calls).await;
        })
    }

    fn take_body(&self, stream: u64, remaining: Duration) -> ProgramFuture<'_, BodyReceiver> {
        Box::pin(async move {
            self.set_request_ends(remaining);
            let Some(streams) = self.in_flight.streams.get().map(Arc::clone) else {
                return failed_body("the program stream is unavailable");
            };
            self.in_flight.bodies.retain_length_for_engine(stream);
            let Some(receiver) = streams.take_receiver_for_engine(stream) else {
                return failed_body("the program stream is unavailable");
            };
            let (body, task) = boundary_body(receiver);
            self.own_body_task(stream, task);
            body
        })
    }

    fn cancel_body(&self, stream: u64) {
        let mut body_tasks = self.body_tasks.lock();
        // Each task of the stream is ended as it is dropped.
        body_tasks.retain(|task| task.stream != stream);
        drop(body_tasks);
        if let Some(streams) = self.in_flight.streams.get() {
            streams.close_stream(stream);
        }
    }

    fn end_puts(&self) -> ProgramFuture<'_, ()> {
        Box::pin(async move {
            self.in_flight.bodies.end_puts();
        })
    }
}

impl RequestProgram {
    /// Takes a stream the answer gave back unread. Its source pump, and this
    /// conversion to the connection's byte channel, outlive the request.
    pub fn take_stream(&self, stream: u64) -> Option<TakenStream> {
        let streams = Arc::clone(self.in_flight.streams.get()?);
        let receiver = streams.take_receiver(stream)?;
        Some(bytes_body(streams, stream, receiver))
    }
}

fn bytes_body(
    streams: Arc<StreamManager>,
    stream: u64,
    mut source: mpsc::Receiver<StreamChunk>,
) -> TakenStream {
    let (sender, receiver) = mpsc::channel(DEFAULT_HIGH_WATER_MARK);
    let pump = OwnedTask::spawn(async move {
        loop {
            match source.recv().await {
                Some(StreamChunk::Data(bytes)) => {
                    if sender.send(Ok(bytes)).await.is_err() {
                        break;
                    }
                }
                Some(StreamChunk::Done) => break,
                Some(StreamChunk::Error(error)) => {
                    let _send = sender.send(Err(error)).await;
                    break;
                }
                None => {
                    let _send = sender
                        .send(Err("the body's source ended without its end".to_owned()))
                        .await;
                    break;
                }
            }
        }
        streams.close_stream(stream);
    });
    TakenStream {
        chunks: receiver,
        pump,
    }
}

fn failed_body(reason: &str) -> BodyReceiver {
    let (sender, receiver) = mpsc::channel(1);
    let _send = sender.try_send(BodyMessage::Failure(reason.to_owned()));
    receiver
}

fn boundary_body(mut source: mpsc::Receiver<StreamChunk>) -> (BodyReceiver, OwnedTask) {
    let (sender, receiver) = mpsc::channel(DEFAULT_HIGH_WATER_MARK + 1);
    let task = OwnedTask::spawn(async move {
        let mut ended = false;
        loop {
            let next = source.recv().await;
            let message = match next {
                Some(StreamChunk::Data(bytes)) => {
                    if sender.capacity() <= 1 {
                        let count = sender.max_capacity().saturating_sub(1);
                        if count == 0 || sender.reserve_many(count).await.is_err() {
                            break;
                        }
                    }
                    if sender.send(BodyMessage::Chunk(bytes)).await.is_err() {
                        break;
                    }
                    continue;
                }
                Some(StreamChunk::Done) => {
                    ended = true;
                    BodyMessage::End
                }
                Some(StreamChunk::Error(error)) => {
                    ended = true;
                    BodyMessage::Failure(error)
                }
                None => {
                    ended = true;
                    BodyMessage::Failure("the body's source ended without its end".to_owned())
                }
            };
            let _send = sender.send(message).await;
            break;
        }
        if !ended {
            let _send = sender
                .send(BodyMessage::Failure(
                    "the body's source ended without its end".to_owned(),
                ))
                .await;
        }
        // Keep the host-fed program stream available: the code may pass its
        // unread remainder to a Gateway call after this engine-side read.
        // The Gateway's body pump or request-end cleanup closes it.
    });
    (receiver, task)
}

impl Drop for RequestProgram {
    fn drop(&mut self) {
        let body_tasks = self.body_tasks.get_mut();
        if let Some(streams) = self.in_flight.streams.get() {
            for task in body_tasks.iter() {
                streams.close_stream(task.stream);
            }
        }
    }
}

fn pump_program_body(
    streams: Arc<StreamManager>,
    stream: u64,
    mut chunks: BodyReceiver,
) -> OwnedTask {
    OwnedTask::spawn(async move {
        let mut source_ended = false;
        let mut terminal_sent = false;
        loop {
            match chunks.recv().await {
                None => {
                    terminal_sent = streams
                        .write_chunk(
                            stream,
                            StreamChunk::Error(
                                "the body's source ended without its end".to_owned(),
                            ),
                        )
                        .await
                        .is_ok();
                    break;
                }
                Some(BodyMessage::Chunk(bytes)) => {
                    if streams
                        .write_chunk(stream, StreamChunk::Data(bytes))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Some(BodyMessage::End) => {
                    source_ended = true;
                    break;
                }
                Some(BodyMessage::Failure(error)) => {
                    terminal_sent = streams
                        .write_chunk(stream, StreamChunk::Error(error))
                        .await
                        .is_ok();
                    break;
                }
            }
        }
        if source_ended {
            terminal_sent = streams.write_chunk(stream, StreamChunk::Done).await.is_ok();
        }
        if terminal_sent && let Some(sender) = streams.sender(stream) {
            drop(sender.reserve_many(sender.max_capacity()).await);
        }
        streams.close_stream(stream);
    })
}

fn pump_native_body(sender: mpsc::Sender<StreamChunk>, mut chunks: BodyReceiver) -> OwnedTask {
    OwnedTask::spawn(async move {
        loop {
            let message = match chunks.recv().await {
                Some(BodyMessage::Chunk(bytes)) => {
                    if sender.capacity() <= 1 {
                        let count = sender.max_capacity().saturating_sub(1);
                        // Backpressure ends when Storage's request-end
                        // signal drops the Gateway receiver, or when fetch's
                        // bounded exchange deadline drops its upload body.
                        if count == 0 || sender.reserve_many(count).await.is_err() {
                            break;
                        }
                    }
                    // The Gateway is the only consumer. Its Storage put is
                    // ended by request teardown; fetch has its own deadline
                    // for the exchange. Either path drops this receiver and
                    // wakes a send held by backpressure.
                    if sender.send(StreamChunk::Data(bytes)).await.is_err() {
                        break;
                    }
                    continue;
                }
                Some(BodyMessage::End) => StreamChunk::Done,
                Some(BodyMessage::Failure(error)) => StreamChunk::Error(error),
                None => StreamChunk::Error("the body's source ended without its end".to_owned()),
            };
            // Storage drops its body receiver when request teardown gives up
            // the put; fetch ends the upload on wire::STALL, its 30-second
            // exchange cap, or the request deadline.
            let _sent = sender.send(message).await;
            break;
        }
    })
}

fn replace_marker(args: &mut Open, marker: BodyMarkerKind, stream: u64) {
    args.replace_number(&["body", marker.word()], stream);
}

/// `{ error: { kind: "limit", limit } }`: a bound refused the call.
fn limit(word: LimitWord) -> Open {
    Said::failure(&Failed::limit(word)).into_boundary()
}

#[cfg(test)]
mod tests {
    //! The counting scan of the call's own bound (vendor/VENDORED.md,
    //! patch 17) is pinned against a walk of the parsed `Value`.
    use openworkers_runtime_v8::runtime::call_args::{BYTES_A_VALUE, VALUES, count_values};
    use serde_json::{Value, json};

    /// The values of `value`, as the contract counts them: each string,
    /// number, boolean, `null`, array and object, and each key.
    fn walk(value: &Value) -> u64 {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 1,
            Value::Array(items) => 1 + items.iter().map(walk).sum::<u64>(),
            Value::Object(fields) => {
                1 + fields.iter().map(|(_, field)| 1 + walk(field)).sum::<u64>()
            }
        }
    }

    fn assert_counted(value: &Value) {
        let text = serde_json::to_string(value).unwrap_or_default();
        assert_eq!(count_values(&text), walk(value), "scan of {text}");
    }

    #[test]
    fn the_scan_counts_what_the_walk_counts() {
        assert_counted(&json!({ "resource": "devops", "sql": "select 1" }));
        assert_eq!(walk(&json!({ "resource": "devops", "sql": "select 1" })), 5);
        assert_counted(&json!([
            "a[1]{b},c",
            "before \" inside",
            "backslash \\\" after",
            "[{},]",
        ]));
        assert_counted(&json!([[], {}, [[], {}], { "a": [] }]));
        assert_counted(&json!([
            1e10,
            -2.5E+3,
            0.5e-1,
            0,
            -0.0,
            true,
            false,
            null,
            "",
            "é",
            "\u{1F600}",
            "\u{FFFD}",
        ]));
        assert_counted(&json!({
            "k\"y": 1,
            "k\\y": 2,
            "k,y": 3,
            "é": 4,
            "": 5
        }));
        assert_eq!(count_values(""), 0);
    }

    #[test]
    fn the_scan_never_recurses_however_deep_the_text() {
        let depth = 200_000;
        let mut text = String::with_capacity(2 * depth);
        for _ in 0..depth {
            text.push('[');
        }
        for _ in 0..depth {
            text.push(']');
        }
        assert_eq!(
            count_values(&text),
            u64::try_from(depth).unwrap_or(u64::MAX),
        );
    }

    #[test]
    fn the_bounds_are_the_contracts_numbers() {
        assert_eq!(BYTES_A_VALUE * VALUES, 8_388_608);
    }
}
