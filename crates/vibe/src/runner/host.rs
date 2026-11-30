//! The program-side adapter for calls made by one request's engine.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use openworkers_runtime_v8::runtime::stream_manager::{
    DEFAULT_HIGH_WATER_MARK, StreamChunk, StreamManager,
};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::boundary::{
    self, Activity, BindingCall, BodyHandoff, BodyMarkerKind, BodyMessage, BodyReceiver, CallBody,
    CallDecision, FetchCall, HostCall, Program, ProgramFuture,
};
use crate::gateway::{Decision, Failed, FetchDecision, Gateway, LIMIT, LimitWord, Refusal, Said};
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

/// A stream an answer gave back unread, as the connection takes it: its
/// bytes, and the task that feeds them, which outlives the request.
pub struct TakenStream {
    /// The connection's byte channel (`crate::sent`): a failure is the text
    /// a reader of a failed body is told.
    pub chunks: mpsc::Receiver<Result<Bytes, String>>,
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
    pub fn new(in_flight: Arc<InFlight>, gateway: Arc<dyn Gateway>) -> Self {
        Self {
            in_flight,
            gateway,
            body_tasks: Mutex::new(Vec::new()),
            guest_streams: Mutex::new(HashMap::new()),
            body_locks: Mutex::new(HashMap::new()),
        }
    }

    async fn invoke_call(&self, mut call: BindingCall, bodies: Vec<CallBody>) -> Open {
        self.set_request_ends(call.remaining);
        let activity = call.active;
        if call.binding == boundary::PLATFORM_BINDING {
            return self.platform_call(&call.operation, activity);
        }
        let size = match call.decision {
            CallDecision::Refused => {
                self.host_call(activity, &call.operation, Some(LIMIT));
                return limit(LimitWord::Arguments);
            }
            CallDecision::WouldRefuse(word) => {
                let answer = match LimitWord::of(&word) {
                    Some(LimitWord::Calls) => limit(LimitWord::Calls),
                    _ => limit(LimitWord::Arguments),
                };
                self.host_call(activity, &call.operation, Some(LIMIT));
                return answer;
            }
            CallDecision::Missing => None,
            CallDecision::Size(size) => Some(size),
        };

        if call.binding == boundary::FETCH_BINDING
            && FetchCall::of(&call.operation) == Some(FetchCall::Fetch)
        {
            let (pending, body_locks) = match activity {
                Activity::InFlight => {
                    let body_locks = self.lock_call_bodies(&bodies).await;
                    (self.prepare_call_bodies(&mut call.args, bodies), body_locks)
                }
                Activity::Ended => (Vec::new(), Vec::new()),
            };
            // The gateway's reader of a fetch takes the arguments as the
            // value they are (`outbound::request::read`).
            let args = call.args.into_value();
            let FetchDecision {
                decision: Decision { refused, answer },
                host,
            } = self.gateway.fetch(&self.in_flight, activity, &args);
            self.finish_call_bodies(pending);
            self.host_call_to(activity, FetchCall::Fetch.word(), refused, host.as_deref());
            drop(body_locks);
            return Open::from(answer.await);
        }

        if call.binding != boundary::APPLICATION_BINDING {
            let refusal = match activity {
                Activity::InFlight => Refusal::unknown_operation(&call.operation),
                Activity::Ended => Refusal::no_request(),
            };
            self.host_call(activity, &call.operation, Some(refusal.reason));
            return Open::from(refusal.to_wire());
        }

        let Some(size) = size else {
            self.host_call(activity, &call.operation, Some(LIMIT));
            return limit(LimitWord::Arguments);
        };
        let takes_body =
            activity.is_in_flight() && HostCall::of(&call.operation) == Some(HostCall::StoragePut);
        let (pending, body_locks) = if takes_body {
            let body_locks = self.lock_call_bodies(&bodies).await;
            (self.prepare_call_bodies(&mut call.args, bodies), body_locks)
        } else {
            (Vec::new(), Vec::new())
        };
        // The program's 256 MiB and the Application's 64 MiB share are
        // decided here, after the engine has copied its bounded arguments.
        // There is no synchronous budget question across this boundary;
        // until a size-first protocol, each engine thread can copy at most
        // one call whose program-side share is already full.
        // The gateway's readers take the arguments as the value they are
        // (`gateway::Args`).
        let Decision { refused, answer } = self.gateway.operate(
            &self.in_flight,
            activity,
            &call.operation,
            call.args.into_value(),
            size,
        );
        self.finish_call_bodies(pending);
        self.host_call(activity, &call.operation, refused);
        drop(body_locks);
        Open::from(answer.await)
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

    fn finish_call_bodies(&self, pending: Vec<PendingCallBody>) {
        let Some(streams) = self.in_flight.streams.get().map(Arc::clone) else {
            return;
        };
        for mut body in pending {
            let taken = streams.was_taken(body.stream) && body.taken_before == TakenBefore::No;
            if !taken {
                if body.receiver == Receiver::Temporary && !streams.was_taken(body.stream) {
                    streams.remove_deferred_host_fed_receiver(body.stream);
                }
                if let Some(handoff) = body.handoff.take() {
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
            return Open::from(Refusal::no_request().to_wire());
        }
        let refusal = Refusal::unknown_operation(name);
        self.host_call(activity, name, Some(refusal.reason));
        Open::from(refusal.to_wire())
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

impl Program for RequestProgram {
    fn invoke<'a>(&'a self, call: BindingCall, bodies: Vec<CallBody>) -> ProgramFuture<'a, Open> {
        Box::pin(self.invoke_call(call, bodies))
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
    Open::from(Said::failure(&Failed::limit(word)).into_boundary())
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
