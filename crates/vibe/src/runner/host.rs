//! The program-side adapter for calls made by one request's engine.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};

use crate::body_streams::{self, BodyStreams};
use crate::boundary::{
    self, Activity, Admission, BindingCall, BodyFate, BodyHandoff, BodyMarkerKind, BodyMessage,
    BodyReceiver, CallAnswer, CallBody, CallDecision, CallHead, FetchCall, Given, HeldAnswer,
    HostCall, Permit, Program, ProgramFuture,
};
use crate::gateway::{
    Admit, Decision, Failed, FetchDecision, Gateway, Guard, LIMIT, LimitWord, Ready, Refusal, Said,
};
use crate::log;
use crate::open::Open;
use crate::oplog::{Operation, Outcome};
use crate::task::OwnedTask;

use super::InFlight;

/// What a [`RequestProgram`] is the program's side of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    /// A request: a call is in flight or not as the engine process says.
    Request,
    /// The load of a bundle with no request (blackbox/CONTRACT.md, "A
    /// Version is made only of a bundle that loads"): every call is one with
    /// no request, whatever the engine process says of it.
    Load,
}

pub struct RequestProgram {
    run: Run,
    in_flight: Arc<InFlight>,
    gateway: Arc<dyn Gateway>,
    body_tasks: Mutex<Vec<ProgramBodyTask>>,
    guest_streams: Mutex<HashMap<u64, u64>>,
    // At most one entry per source named by a call being decided (the
    // request's 1,024 bounded calls): an entry no call holds is forgotten
    // when a call is decided.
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
    fn of(streams: &BodyStreams, stream: u64) -> Self {
        if streams.was_taken(stream) {
            Self::Yes
        } else {
            Self::No
        }
    }
}

struct PendingCallBody {
    /// The body's index among the call's.
    index: usize,
    stream: u64,
    /// The code's number of its stream (a pumped body's), and whether this
    /// call made the program's stream for it.
    local: u64,
    made: Made,
    marker: BodyMarkerKind,
    chunks: Option<BodyReceiver>,
    sender: Option<mpsc::Sender<BodyMessage>>,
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
    /// The connection's channel (`crate::sent`): the body's end is said;
    /// anything else that ends it is a body that ended early.
    pub chunks: mpsc::Receiver<BodyMessage>,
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
            counter: self
                .activity(head)
                .is_in_flight()
                .then(|| Arc::clone(&self.decided)),
        }
    }

    /// What a call is, as the program decides it: for a load, one with no
    /// request, by the program's own word; for a request, as the engine
    /// process says.
    fn activity(&self, head: &CallHead) -> Activity {
        match self.run {
            Run::Request => head.active,
            Run::Load => Activity::Ended,
        }
    }

    /// The program's side of the load of a bundle: every call is refused
    /// `no-request`, whatever the engine process says of it.
    pub fn for_load(in_flight: Arc<InFlight>, gateway: Arc<dyn Gateway>) -> Self {
        Self::of(Run::Load, in_flight, gateway)
    }

    /// The program's side of a request.
    pub fn new(in_flight: Arc<InFlight>, gateway: Arc<dyn Gateway>) -> Self {
        Self::of(Run::Request, in_flight, gateway)
    }

    fn of(run: Run, in_flight: Arc<InFlight>, gateway: Arc<dyn Gateway>) -> Self {
        Self {
            run,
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
        let activity = self.activity(head);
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
                    Some(LimitWord::Operations) => limit(LimitWord::Operations),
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
            Admit::Refused(Decision {
                refused, answer, ..
            }) => {
                self.host_call(self.activity(head), &head.operation, refused);
                // A refusal holds nothing.
                Err(answer.await.answer)
            }
        }
    }

    /// `answer`, noted in the request's Logs entry when it names a limit
    /// (blackbox/CONTRACT.md, "Limits per request: What the logs say"): with
    /// the operation as its Operation log entry names it (`operation` when
    /// the gateway said it, else the call's name), none for a bound of the
    /// request's calls.
    fn noted(&self, head: &CallHead, answer: Open, operation: Option<Operation>) -> Open {
        if let Some(word) = crate::gateway::limit_answered(&answer) {
            let operation = if word.is_the_request_s() {
                None
            } else {
                operation.or_else(|| operation_of(head))
            };
            self.in_flight.collected.limit(word.into(), operation);
        }
        answer
    }

    async fn admit_call(&self, head: &CallHead) -> Admission {
        let mut decide = self.deciding(head);
        match self.settle(head) {
            Settled::Answered(answer) => {
                decide.done();
                Admission::Answer(self.noted(head, answer, None))
            }
            Settled::Fetch => Admission::Take(Some(Permit::new(decide))),
            Settled::Sized(size) => {
                // The place among the request's open bodies, now, in the
                // order the calls were made: before anything that waits.
                let place = match self.activity(head) {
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
                        Admission::Answer(self.noted(head, answer, None))
                    }
                }
            }
        }
    }

    async fn invoke_call(&self, call: BindingCall, bodies: Vec<CallBody>) -> HeldAnswer {
        let count = bodies.len();
        // Answered before any body was asked for: each is handed back.
        let never_asked =
            |answer| HeldAnswer::bare(CallAnswer::with_every(answer, count, BodyFate::HandedBack));
        let BindingCall {
            head,
            mut args,
            permit,
        } = call;
        let activity = self.activity(&head);
        let size = match self.settle(&head) {
            Settled::Answered(answer) => {
                // Counted as decided when the permit (if any) is dropped.
                return never_asked(self.noted(&head, answer, None));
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
                            answer,
                            ready,
                            ..
                        },
                    host,
                } = self.gateway.fetch(&self.in_flight, activity, &args);
                let bodies = self.finish_call_bodies(count, pending, ready);
                self.host_call_to(activity, FetchCall::Fetch.word(), refused, host.as_deref());
                decide.done();
                drop(body_locks);
                self.forget_idle_body_locks();
                // An outbound call's answer holds nothing of the results.
                return HeldAnswer::bare(CallAnswer {
                    answer: self.noted(&head, answer.await.answer, Some(Operation::Fetch)),
                    bodies,
                });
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
                    Err(answer) => return never_asked(self.noted(&head, answer, None)),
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
            answer,
            ready,
            operation,
        } = self.gateway.operate(
            &self.in_flight,
            activity,
            &head.operation,
            args,
            held,
            place,
        );
        let bodies = self.finish_call_bodies(count, pending, ready);
        self.host_call(activity, &head.operation, refused);
        decide.done();
        drop(body_locks);
        self.forget_idle_body_locks();
        let Given { answer, held } = answer.await;
        // What is held for the answer (a result's place) goes with it to the
        // engine process's writer, and is given back after the write.
        HeldAnswer {
            answer: CallAnswer {
                answer: self.noted(&head, answer, operation),
                bodies,
            },
            held,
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
        for (index, body) in bodies.into_iter().enumerate() {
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
                        let (pump, temporary) = mpsc::channel(body_streams::QUEUE + 1);
                        if streams.give_back(program_stream, temporary) {
                            chunks = Some(source);
                            sender = Some(pump);
                            receiver = Receiver::Temporary;
                        }
                    }
                    // Keep the decision channel even when a temporary
                    // receiver could not be installed: the Gateway may take
                    // the original program stream directly.
                    pending.push(PendingCallBody {
                        index,
                        stream: program_stream,
                        local: body.description.local_stream,
                        made: Made::Before,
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
                        None => match streams.create() {
                            Some(program_stream) if streams.mark_guest(program_stream) => {
                                self.guest_streams
                                    .lock()
                                    .insert(body.description.local_stream, program_stream);
                                (Some(program_stream), Made::Now)
                            }
                            // Past the most the code may make in a request
                            // (the engine refuses its own stream first): no
                            // stream, as when none can be made.
                            made => {
                                if let Some(program_stream) = made {
                                    streams.close(program_stream);
                                }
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
                    let local = body.description.local_stream;
                    let Some(chunks) = body.chunks else {
                        if closes {
                            streams.close(program_stream);
                            self.let_go_of_guest(&streams, local, program_stream, created);
                        }
                        continue;
                    };
                    let Some(handoff) = body.handoff else {
                        if closes {
                            streams.close(program_stream);
                            self.let_go_of_guest(&streams, local, program_stream, created);
                        }
                        continue;
                    };
                    if taken_before == TakenBefore::No && streams.has_chunks(program_stream) {
                        pending.push(PendingCallBody {
                            index,
                            stream: program_stream,
                            local,
                            made: created,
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
    /// has been made, and answers each body's fate (for the `count` bodies
    /// of the call, by index), said with the answer. `ready` is the kind of
    /// the decision: answered with no work (found malformed, or past a bound,
    /// as the call was made) or with work (an operation, a refusal with its
    /// entry). A body not taken by a call answered with no work is handed
    /// back (the engine process gives the code's stream back as a call never
    /// made leaves it); one not taken by a call that went on to work is
    /// released, and the code's stream stays the call's, locked
    /// (blackbox/CONTRACT.md, Storage, "a put that is refused"); a body taken
    /// is the call's. A body the call could not be given (no stream of the
    /// program's for it) was never asked for: handed back.
    fn finish_call_bodies(
        &self,
        count: usize,
        pending: Vec<PendingCallBody>,
        ready: Ready,
    ) -> Vec<BodyFate> {
        let mut fates = vec![BodyFate::HandedBack; count];
        let Some(streams) = self.in_flight.streams.get().map(Arc::clone) else {
            return fates;
        };
        for mut body in pending {
            let taken = streams.was_taken(body.stream) && body.taken_before == TakenBefore::No;
            if let Some(fate) = fates.get_mut(body.index) {
                let took = if taken { Took::Body } else { Took::Nothing };
                *fate = fate_of(took, ready);
            }
            if !taken {
                if body.receiver == Receiver::Temporary && !streams.was_taken(body.stream) {
                    streams.drop_given_back(body.stream);
                }
                // A stream this call made for the code's body and did not
                // take is nobody's: nothing of it stays in the program (a
                // later call that names the code's stream makes its own).
                if body.marker == BodyMarkerKind::Pumped {
                    self.let_go_of_guest(&streams, body.local, body.stream, body.made);
                }
                if let Some(handoff) = body.handoff.take()
                    && ready == Ready::Later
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
                        if !streams.has_feed(body.stream) {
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
        fates
    }

    /// Lets go of the program's stream `stream`, made for the code's own
    /// stream `local`, when this call made it: closed, forgotten as a stream
    /// of the code's, and no longer the one `local` names.
    fn let_go_of_guest(&self, streams: &BodyStreams, local: u64, stream: u64, made: Made) {
        if made != Made::Now {
            return;
        }
        streams.forget_guest(stream);
        let mut guest_streams = self.guest_streams.lock();
        if guest_streams.get(&local) == Some(&stream) {
            guest_streams.remove(&local);
        }
    }

    /// The locks of the code's streams that no call holds are forgotten: at
    /// most one entry a stream named by a call not yet decided.
    fn forget_idle_body_locks(&self) {
        self.body_locks
            .lock()
            .retain(|_, lock| Arc::strong_count(lock) > 1);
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

/// Whether a call took a body it named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Took {
    Body,
    Nothing,
}

/// What became of a body a call named, from whether the call took it and
/// the kind of its decision alone: a body taken, or named by a call that
/// went on to work, is the call's; one named by a call answered with no
/// work was never asked for, and is handed back.
fn fate_of(took: Took, ready: Ready) -> BodyFate {
    match (took, ready) {
        (Took::Body, _) | (Took::Nothing, Ready::Later) => BodyFate::Kept,
        (Took::Nothing, Ready::AtOnce) => BodyFate::HandedBack,
    }
}

/// Whether the program stream of a pumped body was made by this call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    Now,
    Before,
}

impl Program for RequestProgram {
    fn admit<'a>(&'a self, head: &'a CallHead) -> ProgramFuture<'a, Admission> {
        Box::pin(self.admit_call(head))
    }

    fn invoke<'a>(&'a self, call: BindingCall, bodies: Vec<CallBody>) -> ProgramFuture<'a, Open> {
        Box::pin(async move { self.invoke_call(call, bodies).await.answer.answer })
    }

    fn invoke_said<'a>(
        &'a self,
        call: BindingCall,
        bodies: Vec<CallBody>,
    ) -> ProgramFuture<'a, HeldAnswer> {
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
                return boundary::gone_body();
            };
            self.in_flight.bodies.retain_length_for_engine(stream);
            let Some(receiver) = streams.take_for_engine(stream) else {
                return boundary::gone_body();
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
            streams.close(stream);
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
        let receiver = streams.take(stream)?;
        Some(bytes_body(streams, stream, receiver))
    }
}

fn bytes_body(
    streams: Arc<BodyStreams>,
    stream: u64,
    mut source: mpsc::Receiver<BodyMessage>,
) -> TakenStream {
    let (sender, receiver) = mpsc::channel(body_streams::QUEUE);
    let pump = OwnedTask::spawn(async move {
        loop {
            // The table's messages are the connection's: a piece, the end,
            // a failure; a source gone (or a closed table stream) is said as
            // gone, which the connection takes as a body that ended early.
            let message = source.recv().await.unwrap_or(BodyMessage::Gone);
            let terminal = !matches!(message, BodyMessage::Chunk(_));
            if sender.send(message).await.is_err() || terminal {
                break;
            }
        }
        streams.close(stream);
    });
    TakenStream {
        chunks: receiver,
        pump,
    }
}

fn boundary_body(mut source: mpsc::Receiver<BodyMessage>) -> (BodyReceiver, OwnedTask) {
    let (sender, receiver) = mpsc::channel(body_streams::QUEUE + 1);
    let task = OwnedTask::spawn(async move {
        let mut ended = false;
        loop {
            let next = source.recv().await;
            let message = match next {
                Some(BodyMessage::Chunk(bytes)) => {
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
                Some(BodyMessage::End) => {
                    ended = true;
                    BodyMessage::End
                }
                Some(BodyMessage::Failure(error)) => {
                    ended = true;
                    BodyMessage::Failure(error)
                }
                Some(BodyMessage::Gone) | None => {
                    ended = true;
                    BodyMessage::Gone
                }
            };
            let _send = sender.send(message).await;
            break;
        }
        if !ended {
            let _send = sender.send(BodyMessage::Gone).await;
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
                streams.close(task.stream);
            }
        }
    }
}

fn pump_program_body(
    streams: Arc<BodyStreams>,
    stream: u64,
    mut chunks: BodyReceiver,
) -> OwnedTask {
    OwnedTask::spawn(async move {
        let mut source_ended = false;
        let mut terminal_sent = false;
        loop {
            match chunks.recv().await {
                // The engine's side went away without a word (its request
                // ended, its process did, the exchange broke): the reader is
                // told the source is gone, never that the body failed.
                Some(BodyMessage::Gone) | None => {
                    terminal_sent = streams.write(stream, BodyMessage::Gone).await.is_ok();
                    break;
                }
                Some(BodyMessage::Chunk(bytes)) => {
                    if streams
                        .write(stream, BodyMessage::Chunk(bytes))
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
                        .write(stream, BodyMessage::Failure(error))
                        .await
                        .is_ok();
                    break;
                }
            }
        }
        if source_ended {
            terminal_sent = streams.write(stream, BodyMessage::End).await.is_ok();
        }
        if terminal_sent && let Some(sender) = streams.feed(stream) {
            drop(sender.reserve_many(sender.max_capacity()).await);
        }
        streams.close(stream);
    })
}

fn pump_native_body(sender: mpsc::Sender<BodyMessage>, mut chunks: BodyReceiver) -> OwnedTask {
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
                    if sender.send(BodyMessage::Chunk(bytes)).await.is_err() {
                        break;
                    }
                    continue;
                }
                Some(BodyMessage::End) => BodyMessage::End,
                Some(BodyMessage::Failure(error)) => BodyMessage::Failure(error),
                Some(BodyMessage::Gone) | None => BodyMessage::Gone,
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
    Said::failure(&Failed::limit(word)).into_boundary().answer
}

/// The operation a call names, as its Operation log entry names it: `fetch`
/// for the fetch binding's, the host call's for the Application binding's.
fn operation_of(head: &CallHead) -> Option<Operation> {
    if head.binding == boundary::FETCH_BINDING {
        return Some(Operation::Fetch);
    }
    if head.binding != boundary::APPLICATION_BINDING {
        return None;
    }
    HostCall::of(&head.operation).and_then(Operation::of_call)
}

#[cfg(test)]
mod fate_tests {
    use super::{BodyFate, Ready, Took, fate_of};

    /// A body of the code's own a call named, begun or not (the program sees
    /// no difference: the code's stream is the engine's), is handed back
    /// only by a call answered with no work and that did not take it: a put
    /// or a `fetch` found `malformed`, or past a bound, as it was made. A
    /// refusal (with its entry), or any call that went on to work, keeps it;
    /// a body taken is the call's whatever the answer.
    #[test]
    fn a_body_is_handed_back_only_by_a_call_answered_with_no_work_that_did_not_take_it() {
        assert_eq!(fate_of(Took::Nothing, Ready::AtOnce), BodyFate::HandedBack);
        assert_eq!(fate_of(Took::Nothing, Ready::Later), BodyFate::Kept);
        assert_eq!(fate_of(Took::Body, Ready::AtOnce), BodyFate::Kept);
        assert_eq!(fate_of(Took::Body, Ready::Later), BodyFate::Kept);
    }
}
