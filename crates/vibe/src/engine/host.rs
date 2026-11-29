//! The engine's native adapter. Calls and log messages leave through the
//! boundary; it has no platform request state of its own.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use openworkers_core::{
    HttpRequest, HttpResponse, InvokeResult, LogLevel, OpFuture, OperationsHandler,
};
use openworkers_runtime_v8::runtime::call_args;
use openworkers_runtime_v8::runtime::stream_manager::{
    DEFAULT_HIGH_WATER_MARK, StreamChunk, StreamClaim, StreamId, StreamManager,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::RequestCallBounds;
use crate::boundary::{
    self, BindingCall, BodyDescription, BodyHandoff, BodyMarkerKind, BodyMessage, CallBody,
    CallDecision, EngineEventSender, EngineMessage, PrintPhase,
};

pub const EVENT_SEND_TIMEOUT: Duration = Duration::from_secs(30);

pub struct EngineHostOps {
    request: String,
    user_id: String,
    groups: Vec<String>,
    program: Arc<dyn boundary::Program>,
    events: EngineEventSender,
    call_bounds: Arc<RequestCallBounds>,
    request_body_stream: Option<StreamId>,
    active: AtomicBool,
    ended: AtomicBool,
    begun: AtomicBool,
    failed: AtomicBool,
    output_failed: AtomicBool,
    ends: tokio::time::Instant,
    streams: OnceLock<Arc<StreamManager>>,
    stream_map: Arc<Mutex<HashMap<StreamId, StreamId>>>,
    fillers: Mutex<Vec<EngineTask>>,
}

struct EngineTask(JoinHandle<()>);

impl Drop for EngineTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl EngineTask {
    fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

impl EngineHostOps {
    pub fn new(
        head: &boundary::RequestHead,
        program: Arc<dyn boundary::Program>,
        events: EngineEventSender,
        call_bounds: Arc<RequestCallBounds>,
        request_body_stream: Option<StreamId>,
        ends: tokio::time::Instant,
    ) -> Self {
        Self {
            request: head.request.clone(),
            user_id: head.user_id.clone(),
            groups: head.groups.clone(),
            program,
            events,
            call_bounds,
            request_body_stream,
            active: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            begun: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            output_failed: AtomicBool::new(false),
            ends,
            streams: OnceLock::new(),
            stream_map: Arc::new(Mutex::new(HashMap::new())),
            fillers: Mutex::new(Vec::new()),
        }
    }

    pub fn set_stream_manager(&self, streams: Arc<StreamManager>) {
        drop(self.streams.set(streams));
    }

    pub fn begin(&self) {
        self.active.store(true, Ordering::SeqCst);
    }

    pub fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst) || self.output_failed.load(Ordering::SeqCst)
    }

    pub(super) fn remaining_ms(&self) -> u64 {
        remaining_ms(self.ends)
    }

    pub fn output_failed(&self) -> bool {
        self.output_failed.load(Ordering::SeqCst)
    }

    pub async fn uncaught(&self, reason: &str) {
        if !boundary::send_engine_event(
            &self.events,
            EngineMessage::Uncaught {
                reason: reason.to_owned(),
            },
            tokio::time::Instant::now() + EVENT_SEND_TIMEOUT,
        )
        .await
        {
            self.output_failed.store(true, Ordering::SeqCst);
        }
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    fn begin_answer(&self) -> Value {
        json!({
            "ok": {
                "user": {
                    "id": &self.user_id,
                    "groups": &self.groups,
                }
            }
        })
    }

    /// Looks up the program stream corresponding to an engine-side stand-in.
    /// Keep the translation for the request: a second use must reach the
    /// Gateway as the same stream the code named.
    pub fn program_stream_for(&self, local: StreamId) -> Option<StreamId> {
        self.stream_map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&local)
            .copied()
    }

    pub fn map_program_stream(&self, local: StreamId, program: StreamId) {
        self.stream_map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(local, program);
    }

    fn rewrite_stream_answer(&self, binding: &str, operation: &str, mut answer: Value) -> Value {
        let is_stream_answer = (binding == boundary::APPLICATION_BINDING
            && operation == "storage.get")
            || (binding == boundary::FETCH_BINDING && operation == "fetch");
        if !is_stream_answer {
            return answer;
        }
        let Some(program_stream) = answer.pointer("/ok/body/$stream").and_then(Value::as_u64)
        else {
            return answer;
        };
        let Some(streams) = self.streams.get().map(Arc::clone) else {
            self.program.cancel_body(program_stream);
            return unavailable_stream_answer();
        };
        let Some(local_stream) = streams.create_stream("program-fed body".to_owned()) else {
            self.program.cancel_body(program_stream);
            // A request cannot exhaust the 64-bit stream-id space; checked
            // allocation keeps NO_STREAM_ID reserved as a non-stream value.
            return unavailable_stream_answer();
        };
        streams.mark_host_fed(local_stream);
        let Some(first_read) = streams.watch_host_fed_read(local_stream) else {
            streams.close_stream(local_stream);
            self.program.cancel_body(program_stream);
            return unavailable_stream_answer();
        };
        self.stream_map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(local_stream, program_stream);
        let program = Arc::clone(&self.program);
        let ends = self.ends;
        let task = tokio::spawn(fill_host_fed_stream(
            Arc::clone(&streams),
            local_stream,
            program_stream,
            program,
            first_read,
            ends,
        ));
        self.own_task(task);
        replace_stream_answer(&mut answer, local_stream);
        answer
    }

    fn prepare_binding_bodies(
        &self,
        binding: &str,
        operation: &str,
        args: &mut Value,
    ) -> Vec<CallBody> {
        let accepts_body = (binding == boundary::APPLICATION_BINDING && operation == "storage.put")
            || (binding == boundary::FETCH_BINDING && operation == "fetch");
        if !accepts_body {
            return Vec::new();
        }
        let Some(streams) = self.streams.get() else {
            return Vec::new();
        };
        let mut bodies = Vec::new();
        if let Some(local) = args.pointer("/body/$native").and_then(Value::as_u64) {
            if let Some(program_stream) = self.program_stream(streams, local) {
                let was_taken = streams.was_taken(local);
                let ended_before_handoff = streams.host_fed_ended(local)
                    && !was_taken
                    && self.request_body_stream != Some(program_stream);
                if ended_before_handoff {
                    replace_body_marker_value(args, "$native", boundary::NO_STREAM_ID);
                    bodies.push(CallBody {
                        description: BodyDescription {
                            local_stream: local,
                            program_stream: Some(program_stream),
                            marker: BodyMarkerKind::Native,
                            finished: true,
                        },
                        chunks: None,
                        handoff: None,
                    });
                } else {
                    replace_body_marker_value(args, "$native", program_stream);
                    match streams.host_fed_read(local) {
                        Some(false) => {
                            if let Some(claim) = streams.claim_host_fed_for_call(local) {
                                // The Gateway can take the program-side
                                // source directly. The claim holds code reads
                                // until that take or a refusal is reported.
                                bodies.push(self.deferred_call_body(
                                    streams,
                                    BodyDescription {
                                        local_stream: local,
                                        program_stream: Some(program_stream),
                                        marker: BodyMarkerKind::Native,
                                        finished: false,
                                    },
                                    false,
                                    Some(claim),
                                ));
                            }
                        }
                        Some(true) => {
                            if let Some(claim) = streams.claim_host_fed_for_call(local) {
                                let transfer = streams.has_receiver(local);
                                bodies.push(self.deferred_call_body(
                                    streams,
                                    BodyDescription {
                                        local_stream: local,
                                        program_stream: Some(program_stream),
                                        marker: BodyMarkerKind::Native,
                                        finished: false,
                                    },
                                    transfer,
                                    Some(claim),
                                ));
                            }
                        }
                        None => {}
                    }
                }
            } else {
                replace_body_marker_value(args, "$native", boundary::NO_STREAM_ID);
            }
        }
        if let Some(local) = args.pointer("/body/$pumped").and_then(Value::as_u64)
            && streams.is_guest_stream(local)
        {
            let body = if streams.has_receiver(local) {
                self.deferred_call_body(
                    streams,
                    BodyDescription {
                        local_stream: local,
                        program_stream: None,
                        marker: BodyMarkerKind::Pumped,
                        finished: false,
                    },
                    true,
                    None,
                )
            } else {
                CallBody {
                    description: BodyDescription {
                        local_stream: local,
                        program_stream: None,
                        marker: BodyMarkerKind::Pumped,
                        finished: false,
                    },
                    chunks: None,
                    handoff: None,
                }
            };
            bodies.push(body);
        } else if args
            .pointer("/body/$pumped")
            .and_then(Value::as_u64)
            .is_some()
        {
            replace_body_marker_value(args, "$pumped", boundary::NO_STREAM_ID);
        }
        bodies
    }

    fn deferred_call_body(
        &self,
        streams: &Arc<StreamManager>,
        description: BodyDescription,
        transfer: bool,
        claim: Option<StreamClaim>,
    ) -> CallBody {
        let (handoff, requested) = oneshot::channel();
        let (chunks, output) = if transfer {
            let (sender, receiver) = mpsc::channel(DEFAULT_HIGH_WATER_MARK + 1);
            (Some(receiver), Some(BodyChannelOutput::new(sender)))
        } else {
            (None, None)
        };
        let streams = Arc::clone(streams);
        let local_stream = description.local_stream;
        let task = tokio::spawn(async move {
            let handoff = requested.await.ok();
            let taken = matches!(handoff, Some(BodyHandoff::Taken));
            if let Some(claim) = claim {
                if taken {
                    claim.taken();
                } else {
                    claim.release();
                }
            }
            if !taken {
                return;
            }
            let Some(mut output) = output else {
                // An unread native body is already in the program-side
                // StreamManager. Once the Gateway takes it, release only
                // the engine's unused stand-in.
                streams.close_stream(local_stream);
                return;
            };
            let Some(mut source) = streams.take_receiver(local_stream) else {
                output
                    .fail("the body's source was already taken".to_owned())
                    .await;
                return;
            };
            loop {
                match source.recv().await {
                    Some(StreamChunk::Data(bytes)) => {
                        if !output.send_data(bytes).await {
                            output
                                .fail("the body's receiver ended before its end".to_owned())
                                .await;
                            break;
                        }
                    }
                    Some(StreamChunk::Done) => {
                        output.end().await;
                        break;
                    }
                    Some(StreamChunk::Error(error)) => {
                        output.fail(error).await;
                        break;
                    }
                    None => {
                        output
                            .fail("the body's source ended without its end".to_owned())
                            .await;
                        break;
                    }
                }
            }
        });
        self.own_task(task);
        CallBody {
            description,
            chunks,
            handoff: Some(handoff),
        }
    }

    fn program_stream(&self, streams: &StreamManager, local: StreamId) -> Option<StreamId> {
        let mapped_stream = self
            .stream_map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&local)
            .copied();
        mapped_stream.or_else(|| {
            (streams.request_body() == Some(local))
                .then_some(self.request_body_stream)
                .flatten()
        })
    }

    fn own_task(&self, task: JoinHandle<()>) {
        let mut fillers = self.fillers.lock().unwrap_or_else(PoisonError::into_inner);
        fillers.retain(|task| !task.is_finished());
        fillers.push(EngineTask(task));
    }
}

struct BodyChannelOutput {
    sender: boundary::BodySender,
    terminal: bool,
}

impl BodyChannelOutput {
    fn new(sender: boundary::BodySender) -> Self {
        Self {
            sender,
            terminal: false,
        }
    }

    async fn send_data(&self, bytes: bytes::Bytes) -> bool {
        if self.sender.capacity() <= 1 {
            let count = self.sender.max_capacity().saturating_sub(1);
            if count == 0 || self.sender.reserve_many(count).await.is_err() {
                return false;
            }
        }
        self.sender.send(BodyMessage::Chunk(bytes)).await.is_ok()
    }

    async fn end(&mut self) {
        self.terminal = true;
        let _send = self.sender.send(BodyMessage::End).await;
    }

    async fn fail(&mut self, error: String) {
        self.terminal = true;
        let _send = self.sender.send(BodyMessage::Failure(error)).await;
    }
}

impl Drop for BodyChannelOutput {
    fn drop(&mut self) {
        if !self.terminal {
            let _send = self.sender.try_send(BodyMessage::Failure(
                "the body's source ended without its end".to_owned(),
            ));
        }
    }
}

fn replace_body_marker_value(args: &mut Value, marker: &str, stream: StreamId) {
    if let Some(body) = args.pointer_mut("/body").and_then(Value::as_object_mut)
        && let Some(value) = body.get_mut(marker)
        && value.as_u64().is_some()
    {
        *value = Value::from(stream);
    }
}

fn replace_stream_answer(answer: &mut Value, stream: StreamId) {
    if let Some(body) = answer
        .pointer_mut("/ok/body")
        .and_then(Value::as_object_mut)
        && let Some(value) = body.get_mut("$stream")
        && value.as_u64().is_some()
    {
        *value = Value::from(stream);
    }
}

fn unavailable_stream_answer() -> Value {
    json!({ "error": { "kind": "unavailable" } })
}

async fn fill_host_fed_stream(
    streams: Arc<StreamManager>,
    local_stream: StreamId,
    program_stream: StreamId,
    program: Arc<dyn boundary::Program>,
    mut first_read: watch::Receiver<bool>,
    ends: tokio::time::Instant,
) {
    if !*first_read.borrow() && first_read.changed().await.is_err() {
        streams.close_stream(local_stream);
        return;
    }
    if !streams.has_sender(local_stream) {
        program.cancel_body(program_stream);
        return;
    }
    let mut source = program.take_body(program_stream, remaining_ms(ends)).await;
    let mut source_ended = false;
    let mut terminal_sent = false;
    loop {
        match source.recv().await {
            None => {
                terminal_sent = streams
                    .write_chunk(
                        local_stream,
                        StreamChunk::Error("the program body ended without its end".to_owned()),
                    )
                    .await
                    .is_ok();
                break;
            }
            Some(BodyMessage::Chunk(bytes)) => {
                if streams
                    .write_chunk(local_stream, StreamChunk::Data(bytes))
                    .await
                    .is_err()
                {
                    program.cancel_body(program_stream);
                    break;
                }
            }
            Some(BodyMessage::End) => {
                source_ended = true;
                break;
            }
            Some(BodyMessage::Failure(error)) => {
                terminal_sent = streams
                    .write_chunk(local_stream, StreamChunk::Error(error))
                    .await
                    .is_ok();
                break;
            }
        }
    }
    if source_ended {
        terminal_sent = streams
            .write_chunk(local_stream, StreamChunk::Done)
            .await
            .is_ok();
    }
    // Keep the stream manager's sender until the guest has taken the terminal
    // marker. Otherwise a read holding the receiver out of the table can lose
    // it between two chunks when `close_stream` wins the race.
    if terminal_sent && let Some(sender) = streams.sender(local_stream) {
        drop(sender.reserve_many(sender.max_capacity()).await);
    }
    let consumed_without_handoff =
        streams.host_fed_ended(local_stream) && !streams.was_taken(local_stream);
    streams.finish_engine_host_fed_source(local_stream);
    if consumed_without_handoff {
        program.cancel_body(program_stream);
    }
}

fn level_name(level: &LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "error",
        LogLevel::Warn => "warn",
        LogLevel::Info => "info",
        LogLevel::Log => "log",
        LogLevel::Debug => "debug",
        LogLevel::Trace => "trace",
    }
}

impl OperationsHandler for EngineHostOps {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn handle_binding_invoke(
        &self,
        binding: &str,
        name: &str,
        mut args: Value,
    ) -> OpFuture<'_, InvokeResult> {
        let active = self.is_active();
        let (decision, hold) = call_decision(call_args::take(), &self.call_bounds);
        if binding == boundary::PLATFORM_BINDING && name == "begin" {
            if !active {
                return Box::pin(std::future::ready(InvokeResult::Value(no_request_answer())));
            }
            if !self.begun.swap(true, Ordering::SeqCst) {
                return Box::pin(std::future::ready(InvokeResult::Value(self.begin_answer())));
            }
        }

        if binding == boundary::PLATFORM_BINDING && name == "uncaught" {
            if !active {
                return Box::pin(std::future::ready(InvokeResult::Value(no_request_answer())));
            }
            self.failed.store(true, Ordering::SeqCst);
            let reason = args
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("a thrown value that cannot be shown")
                .to_owned();
            let host = self;
            return Box::pin(async move {
                host.uncaught(&reason).await;
                InvokeResult::Value(json!({ "ok": Value::Null }))
            });
        }
        let binding_bodies = if active {
            self.prepare_binding_bodies(binding, name, &mut args)
        } else {
            Vec::new()
        };
        // The message owns a request id and call names across the boundary;
        // the handler keeps its own request id for other calls. Keep local
        // binding and operation copies across the await to rewrite the answer.
        let call = BindingCall {
            request: self.request.clone(),
            remaining_ms: self.remaining_ms(),
            active,
            binding: binding.to_owned(),
            operation: name.to_owned(),
            decision,
            args,
        };
        let binding = binding.to_owned();
        let operation = name.to_owned();
        let host = self;
        let program = Arc::clone(&self.program);
        Box::pin(async move {
            let answer = program.invoke(call, binding_bodies).await;
            // The engine's request-call bound counts pending answers, not
            // Gateway work that continues feeding or writing a body. On
            // `main`, a Storage file's body pump could keep its call's place
            // after the answer (bounded by the 16 open files per request);
            // the former Gateway guard held that request share through work
            // completion. Here the request-side call ends at its answer.
            drop(hold);
            InvokeResult::Value(host.rewrite_stream_answer(&binding, &operation, answer))
        })
    }

    fn handle_fetch(&self, _request: HttpRequest) -> OpFuture<'_, Result<HttpResponse, String>> {
        Box::pin(std::future::ready(Err(
            "outbound fetch is not available to Applications on this platform".to_owned(),
        )))
    }

    fn handle_log(&self, level: LogLevel, message: String) {
        let phase = if self.is_active() {
            PrintPhase::Request
        } else if !self.ended.load(Ordering::SeqCst) {
            PrintPhase::Loading
        } else {
            PrintPhase::Ended
        };
        let mut event = EngineMessage::Printed {
            level: level_name(&level).to_owned(),
            message,
            phase,
        };
        loop {
            match self.events.try_send(event) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.output_failed.store(true, Ordering::SeqCst);
                    return;
                }
                Err(mpsc::error::TrySendError::Full(back)) => {
                    if tokio::time::Instant::now() >= self.ends {
                        self.output_failed.store(true, Ordering::SeqCst);
                        return;
                    }
                    event = back;
                    // This callback is synchronous. Park between bounded
                    // retries until the program drains the queue or the
                    // request's own deadline ends.
                    thread::park_timeout(Duration::from_millis(1));
                }
            }
        }
    }
}

fn remaining_ms(ends: tokio::time::Instant) -> u64 {
    u64::try_from(
        ends.saturating_duration_since(tokio::time::Instant::now())
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn no_request_answer() -> Value {
    json!({
        "refused": {
            "refusal": { "reason": boundary::NO_REQUEST_REASON },
            "fix": boundary::NO_REQUEST_FIX,
        }
    })
}

fn call_decision(
    call: Option<call_args::Call>,
    call_bounds: &Arc<RequestCallBounds>,
) -> (CallDecision, Option<super::RequestCallHold>) {
    match call {
        Some(call_args::Call::Refused) => (CallDecision::Refused, None),
        Some(call_args::Call::WouldRefuse(word)) => {
            (CallDecision::WouldRefuse(word.to_owned()), None)
        }
        Some(call_args::Call::Size { size, reservation }) => (
            CallDecision::Size(size),
            reservation.and_then(|token| call_bounds.take_hold(size, token)),
        ),
        None => (CallDecision::Missing, None),
    }
}
