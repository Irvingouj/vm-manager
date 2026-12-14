//! One process's registration table, its exchanges and event delivery.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use h2::RecvStream;
use hyper::StatusCode;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};
use vibe_protocol::wire::{
    self, Control, ExchangeError, Frame, FrameReader, LIMIT_GRACE, MAX_CONTROL_BYTES,
    MAX_FRAME_BYTES, MAX_INLINE_BODY, Message, Reply, Route, request_head,
};

use super::{End, EngineProcess, FaultKind, Lease, Manager, left, request_deadline, retry_seconds};
use crate::boundary::{
    self, EngineEnd, EngineEventReceiver, EngineEventSender, EngineMessage, EngineRequest, Program,
    SubmitError, VersionCode,
};
use crate::task::OwnedTask;

/// The most requests in flight in one engine process.
pub(super) const MAX_ACTIVE_REQUESTS: usize = 1024;
/// How long the end of a request waits for the calls it made to be decided,
/// at most (chosen by the agent: the engine process sends their heads before
/// it ends the request, so they come in milliseconds; this is for a process
/// that lost one, and the request's own limit is a bound too).
const LATE_CALLS_WAIT: Duration = Duration::from_secs(5);

/// A request in flight in an engine process. Two places in the events queue
/// are reserved for it when it is made, for the two messages that must reach
/// the runner whatever the queue holds: how the request ended, and, when the
/// process fell, why. Every other message waits for room.
pub(super) struct RequestSlot {
    request: String,
    events: EngineEventSender,
    program: Arc<dyn Program>,
    terminal: Mutex<Option<Terminal>>,
    /// When the request is over for good: its limit, and a moment for the
    /// engine process to say how it ended.
    limit: Instant,
}

struct Terminal {
    uncaught: mpsc::OwnedPermit<EngineMessage>,
    ended: mpsc::OwnedPermit<EngineMessage>,
}

impl RequestSlot {
    pub(super) fn program(&self) -> &Arc<dyn Program> {
        &self.program
    }

    pub(super) fn limit(&self) -> Instant {
        self.limit
    }

    pub(super) fn deadline(&self, remaining: Duration) -> Instant {
        request_deadline(remaining).min(self.limit)
    }

    fn is_terminal(&self) -> bool {
        self.terminal.lock().is_none()
    }

    /// Reserve room without holding a lock, then order this event against
    /// the watcher. Nothing may be sent after the one terminal event.
    async fn deliver(&self, message: EngineMessage) -> Delivery {
        let permit = match timeout_at(self.limit, self.events.reserve()).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => return Delivery::RunnerGone,
            Err(_) => return Delivery::Limit,
        };
        let terminal = self.terminal.lock();
        if terminal.is_none() {
            return Delivery::RunnerGone;
        }
        permit.send(message);
        Delivery::Sent
    }

    fn end(&self, message: EngineMessage) {
        if let Some(last) = self.terminal.lock().take() {
            last.ended.send(message);
        }
    }

    fn lost(&self, end: End) -> bool {
        let Some(last) = self.terminal.lock().take() else {
            return false;
        };
        let reason = match end.lost() {
            Some(text) => {
                last.uncaught.send(EngineMessage::Uncaught {
                    reason: text.to_owned(),
                    cut: boundary::Cut::Whole,
                });
                EngineEnd::ProcessEnded(if end == End::Memory {
                    boundary::ProcessEnd::Memory
                } else {
                    boundary::ProcessEnd::Fault
                })
            }
            None => EngineEnd::Failed,
        };
        last.ended.send(EngineMessage::Ended(reason));
        true
    }
}

enum Delivery {
    Sent,
    RunnerGone,
    Limit,
}

/// The table bounds the receivers too. Each entry has at most one, from
/// acceptance until removal or process exit.
#[derive(Default)]
pub(super) struct Table(Mutex<HashMap<String, Entry>>);

struct Entry {
    slot: Arc<RequestSlot>,
    receiver: Option<OwnedTask>,
}

impl Table {
    pub(super) fn find(&self, request: &str) -> Option<Arc<RequestSlot>> {
        let slot = Arc::clone(&self.0.lock().get(request)?.slot);
        (!slot.is_terminal()).then_some(slot)
    }

    pub(super) fn end_all(&self, end: End) -> usize {
        let entries = std::mem::take(&mut *self.0.lock());
        let mut lost = 0;
        for entry in entries.into_values() {
            lost += usize::from(entry.slot.lost(end));
        }
        lost
    }
}

enum Cleanup {
    /// Submission interrupted. The process may already be running the request.
    Cancel,
    /// Refused or finished. No more messages to the process.
    Remove,
    /// A broken exchange. The watcher delivers the process's cause of death.
    Watcher,
}

struct Registration {
    process: Arc<EngineProcess>,
    slot: Arc<RequestSlot>,
    cleanup: Cleanup,
}

impl Registration {
    fn attach(
        process: &Arc<EngineProcess>,
        request: &str,
        program: Arc<dyn Program>,
        deadline: Instant,
    ) -> Result<(Self, EngineEventReceiver), SubmitError> {
        let (events, receiver) = mpsc::channel(boundary::EVENT_CHANNEL_CAPACITY);
        let reserve = || {
            events
                .clone()
                .try_reserve_owned()
                .map_err(|_| SubmitError::Stopped)
        };
        let terminal = Terminal {
            uncaught: reserve()?,
            ended: reserve()?,
        };
        // The request stays whole in case of refusal. Its short id is
        // needed independently by the slot and the table key.
        let slot = Arc::new(RequestSlot {
            request: request.to_owned(),
            events,
            program,
            terminal: Mutex::new(Some(terminal)),
            limit: deadline + LIMIT_GRACE,
        });
        let mut requests = process.requests.0.lock();
        if requests.len() >= MAX_ACTIVE_REQUESTS
            || requests.contains_key(request)
            || process.is_ending()
        {
            return Err(SubmitError::Busy);
        }
        requests.insert(
            request.to_owned(),
            Entry {
                slot: Arc::clone(&slot),
                receiver: None,
            },
        );
        Ok((
            Self {
                process: Arc::clone(process),
                slot,
                cleanup: Cleanup::Cancel,
            },
            receiver,
        ))
    }

    fn accepted(mut self, lease: Lease, stream: RecvStream) {
        self.process.served.store(true, Ordering::Release);
        self.cleanup = Cleanup::Remove;
        let process = Arc::clone(&self.process);
        let mut requests = process.requests.0.lock();
        if let Some(entry) = requests.get_mut(&self.slot.request)
            && Arc::ptr_eq(&entry.slot, &self.slot)
        {
            entry.receiver = Some(OwnedTask::spawn(self.receive(lease, stream)));
        }
    }

    /// Keep the process claimed until the receiver finishes.
    async fn receive(mut self, _lease: Lease, mut stream: RecvStream) {
        let slot = &self.slot;
        let until = slot.limit;
        enum Over {
            Ended,
            RunnerGone,
            Broken,
            Limit,
        }
        let mut reported = None;
        let mut reader = FrameReader::new(MAX_FRAME_BYTES);
        let over = loop {
            match timeout_at(until, reader.next(&mut stream)).await {
                Ok(Ok(Some(Message {
                    frame: Frame::Event(event),
                    bytes,
                }))) => {
                    if let Some(calls) = event.calls() {
                        reported = Some(calls);
                        continue;
                    }
                    // An answer's body made whole follows its head in pieces,
                    // bounded as a request's body is.
                    let bytes = match event.body_length() {
                        None => bytes,
                        Some(length) if !bytes.is_empty() || length > MAX_INLINE_BODY => {
                            break Over::Broken;
                        }
                        Some(length) => {
                            match timeout_at(
                                until,
                                wire::read_pieces(&mut reader, &mut stream, length),
                            )
                            .await
                            {
                                Ok(Ok(body)) => body,
                                Ok(Err(_)) => break Over::Broken,
                                Err(_) => break Over::Limit,
                            }
                        }
                    };
                    let Ok(event) = event.join(bytes) else {
                        break Over::Broken;
                    };
                    if matches!(event, EngineMessage::Ended(_)) {
                        // The request's end is said when the program has decided
                        // every call the request made while it was in flight, so
                        // that each has its record before the request's own
                        // (blackbox/CONTRACT.md, "A call the code made is
                        // decided, awaited or not"). A call the code awaited is
                        // decided already; nothing is waited for then.
                        if let Some(calls) = reported {
                            let due = until.min(Instant::now() + LATE_CALLS_WAIT);
                            let _done = timeout_at(due, slot.program.calls_decided(calls)).await;
                        }
                        slot.end(event);
                        break Over::Ended;
                    }
                    match slot.deliver(event).await {
                        Delivery::Sent => {}
                        Delivery::RunnerGone => break Over::RunnerGone,
                        Delivery::Limit => break Over::Limit,
                    }
                }
                Ok(_) => break Over::Broken,
                Err(_) => break Over::Limit,
            }
        };
        match over {
            Over::Ended | Over::RunnerGone => {}
            Over::Limit => slot.end(EngineMessage::Ended(EngineEnd::Failed)),
            Over::Broken if !slot.is_terminal() => {
                self.cleanup = Cleanup::Watcher;
                self.process.fault(
                    FaultKind::ExchangeFailed,
                    "the request's events ended without saying how the request ended",
                );
            }
            Over::Broken => {}
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if matches!(self.cleanup, Cleanup::Watcher) {
            return;
        }
        let mut requests = self.process.requests.0.lock();
        if requests
            .get(&self.slot.request)
            .is_some_and(|entry| Arc::ptr_eq(&entry.slot, &self.slot))
        {
            let entry = requests.remove(&self.slot.request);
            drop(requests);
            drop(entry);
            if matches!(self.cleanup, Cleanup::Cancel) {
                // The asynchronous end message owns the short id.
                self.process.end_request(self.slot.request.clone());
            }
        }
    }
}

impl Manager {
    pub(super) async fn submit(
        self: &Arc<Self>,
        request: &EngineRequest,
        program: Arc<dyn Program>,
    ) -> Result<EngineEventReceiver, SubmitError> {
        let deadline = request_deadline(request.head.limits.deadline);
        // A request that was told "not loaded" and has had its Version
        // loaded since comes back to the process it kept its claim on.
        let lease = match self.take_loan(&request.head.request, &request.head.version.application) {
            Some(lease) => lease,
            None => self
                .ensure(&request.head.version.application, deadline)
                .await
                .map_err(|error| error.submit_error())?,
        };

        let (mut registration, receiver) =
            Registration::attach(&lease.process, &request.head.request, program, deadline)?;
        match send_run(&lease.process, request, deadline).await {
            Ok(stream) => {
                registration.accepted(lease, stream);
                Ok(receiver)
            }
            Err(RunFailure::Refused(reason)) => {
                registration.cleanup = Cleanup::Remove;
                drop(registration);
                if reason == SubmitError::NotLoaded {
                    self.lend(&request.head.request, lease, deadline);
                }
                Err(reason)
            }
            Err(RunFailure::Broken(ExchangeError::TimedOut)) => Err(SubmitError::Stopped),
            Err(RunFailure::Broken(error)) => {
                let process = &lease.process;
                process.fault(FaultKind::ExchangeFailed, format!("exchange /run: {error}"));
                if process.served.load(Ordering::Acquire) {
                    registration.cleanup = Cleanup::Watcher;
                    return Ok(receiver);
                }
                // No code ran on a process that failed its first exchange.
                registration.cleanup = Cleanup::Remove;
                drop(registration);
                let wait = self.failed_start_wait(process, deadline).await;
                Err(SubmitError::RetryAfter(retry_seconds(wait)))
            }
        }
    }
}

enum RunFailure {
    /// The process said no, for a reason the request is answered with.
    Refused(SubmitError),
    /// The exchange failed or timed out: the process is not right.
    Broken(ExchangeError),
}

impl From<ExchangeError> for RunFailure {
    fn from(error: ExchangeError) -> Self {
        Self::Broken(error)
    }
}

pub(super) async fn load_version(
    process: &Arc<EngineProcess>,
    code: VersionCode,
    deadline: Instant,
) -> Result<(), ExchangeError> {
    let mut sender = process.client().ok_or(ExchangeError::NoChannel)?;
    // The Version's code is the message's bytes, moved and not copied.
    let question = Message::with(
        Frame::Control(Control::LoadVersion { key: code.key }),
        Bytes::from(code.code.into_bytes()),
    );
    let reply = wire::ask_one(
        &mut sender,
        Route::Version,
        question,
        MAX_CONTROL_BYTES,
        deadline,
    )
    .await?;
    match reply.frame {
        Frame::Reply(Reply::Acknowledged) => Ok(()),
        _ => Err(ExchangeError::Malformed),
    }
}

async fn send_run(
    process: &Arc<EngineProcess>,
    request: &EngineRequest,
    deadline: Instant,
) -> Result<RecvStream, RunFailure> {
    let mut sender = process.client().ok_or(ExchangeError::NoChannel)?;
    let mut head = request_head(request);
    // What the process is told is the time the request has left.
    head.head.limits.deadline = left(deadline);
    let mut messages = vec![Message::control(Control::Run(head))];
    if let boundary::RequestBody::Bytes(bytes) = &request.body {
        if bytes.len() > MAX_INLINE_BODY {
            return Err(RunFailure::Refused(SubmitError::Stopped));
        }
        // The pieces share the request's bytes: `Bytes` is counted, not copied.
        messages.extend(wire::pieces(bytes));
    }
    let response = wire::ask(&mut sender, Route::Run, messages, deadline).await?;
    match response.status() {
        StatusCode::OK => Ok(response.into_body()),
        StatusCode::CONFLICT => Err(RunFailure::Refused(SubmitError::NotLoaded)),
        StatusCode::SERVICE_UNAVAILABLE => {
            let retry_after = response
                .headers()
                .get(hyper::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            Err(RunFailure::Refused(match retry_after {
                Some(seconds) => SubmitError::RetryAfter(seconds),
                None => SubmitError::Busy,
            }))
        }
        status => Err(ExchangeError::Refused(status).into()),
    }
}
