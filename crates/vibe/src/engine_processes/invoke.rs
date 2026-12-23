//! Operations channel. A call reserves at its head, receives its arguments
//! once, and keeps ownership of its answer through the last write.

use super::requests::RequestSlot;
use super::transfer::{Bodies, Progress, Source, Transfer};
use super::{Channel, EngineProcess, FIRST_WORD_WAIT, FaultKind, FirstWord, left};
use crate::boundary::{
    self, Admission, BindingCall, BodyMessage, CallBody, CallDecision, CallHead, HeldAnswer,
    Permit, Program,
};
use crate::open::Open;
use crate::task::OwnedTask;
use bytes::Bytes;
use h2::RecvStream;
use hyper::{Request, StatusCode};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};
use vibe_protocol::wire::{
    self, BodyHead, Control, EngineConfig, Frame, FrameReader, MAX_BODIES_PER_CALL, MAX_BODY_CHUNK,
    MAX_CONTROL_BYTES, Message, Part, Reply, Route, WireBody, Written,
};

pub(super) async fn serve_operations(
    mut connection: h2::server::Connection<Box<dyn Channel>, Bytes>,
    process: Arc<EngineProcess>,
    expected: Arc<EngineConfig>,
    hello: watch::Sender<FirstWord>,
) {
    let mut handlers = wire::Handlers::operations(&expected);
    // The order the streams were opened in, which is the order the calls
    // were made in: kept until each call is admitted.
    let line = wire::Line::default();
    loop {
        tokio::select! {
            accepted = connection.accept() => {
                let (request, sender) = match accepted {
                    Some(Ok(accepted)) => accepted,
                    Some(Err(error)) => {
                        process.fault(
                            FaultKind::ChannelFailed,
                            format!("the operations channel failed: {error}"),
                        );
                        break;
                    }
                    None => {
                        process.fault(
                            FaultKind::ChannelClosed,
                            "the operations channel ended",
                        );
                        break;
                    }
                };
                handlers.accept(sender, |sender| {
                    handle_operation(
                        request,
                        sender,
                        Arc::clone(&process),
                        Arc::clone(&expected),
                        hello.clone(),
                        line.join(),
                    )
                });
            }
            Some(()) = handlers.reap() => {}
        }
    }
    handlers.shutdown().await;
}

async fn handle_operation(
    request: Request<RecvStream>,
    mut response_sender: h2::server::SendResponse<Bytes>,
    process: Arc<EngineProcess>,
    expected: Arc<EngineConfig>,
    hello: watch::Sender<FirstWord>,
    turn: wire::Turn,
) {
    let route = Route::of(request.uri().path());
    let mut input = request.into_body();
    let mut reader = FrameReader::new(MAX_CONTROL_BYTES);
    let first = timeout(FIRST_WORD_WAIT, reader.next(&mut input)).await;
    let Ok(Ok(Some(Message {
        frame: Frame::Control(control),
        ..
    }))) = first
    else {
        let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        return;
    };

    if let Control::Invoke { call, bodies } = control {
        if route != Some(Route::Invoke) || bodies.len() > MAX_BODIES_PER_CALL {
            let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
            return;
        }
        let Some(slot) = process.requests.find(&call.request) else {
            let _sent = wire::send_status(&mut response_sender, StatusCode::NOT_FOUND);
            return;
        };
        let exchange = Exchange {
            input,
            reader,
            response_sender,
            bodies,
        };
        exchange.invoke(call, turn, &slot, &process.parsers).await;
        return;
    }
    // Every question but a call is small: it is read to its end before it is
    // answered, so that the answer never comes before its question has ended.
    if wire::read_end(&mut reader, &mut input, FIRST_WORD_WAIT)
        .await
        .is_err()
    {
        let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        return;
    }
    drop(turn);
    match control {
        Control::Hello { version } if route == Some(Route::Hello) => {
            if version != wire::PROTOCOL_VERSION {
                let _sent = wire::send_status(&mut response_sender, StatusCode::UPGRADE_REQUIRED);
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            // Said once, when the process begins: the one copy of the config.
            let reply = Message::reply(Reply::Hello(EngineConfig::clone(&expected)));
            if matches!(
                wire::respond(&mut response_sender, reply, deadline).await,
                Ok(Written::Done)
            ) {
                hello.send_replace(FirstWord::Said);
            }
        }
        Control::TakeBody {
            request,
            stream,
            remaining,
        } if route == Some(Route::TakeBody) => {
            let Some(slot) = process.requests.find(&request) else {
                let _sent = wire::send_status(&mut response_sender, StatusCode::NOT_FOUND);
                return;
            };
            let deadline = slot.deadline(remaining);
            let Ok(mut output) = wire::begin(&mut response_sender) else {
                return;
            };
            let take = slot.program().take_body(stream, left(deadline));
            let mut source = timeout_at(deadline, take)
                .await
                .unwrap_or_else(|_| boundary::gone_body());
            loop {
                // A source that closed without a word, or the request's time
                // past, is a source gone: never a failure of the body.
                let message = match timeout_at(deadline, source.recv()).await {
                    Ok(Some(message)) => message,
                    Ok(None) | Err(_) => BodyMessage::Gone,
                };
                let terminal = !matches!(message, BodyMessage::Chunk(_));
                if let BodyMessage::Chunk(bytes) = &message
                    && bytes.len() > MAX_BODY_CHUNK
                {
                    output.reset(h2::Reason::PROTOCOL_ERROR);
                    return;
                }
                // The body's end is the last message and ends the stream.
                let wire::BodyParts { head, bytes } = BodyHead::split(message);
                let message = Message::with(Frame::BodyMessage(head), bytes);
                let part = if terminal { Part::Last } else { Part::More };
                if !matches!(
                    output.put(&message, part, deadline).await,
                    Ok(Written::Done)
                ) || terminal
                {
                    return;
                }
            }
        }
        Control::CancelBody { request, stream } if route == Some(Route::CancelBody) => {
            if let Some(slot) = process.requests.find(&request) {
                slot.program().cancel_body(stream);
                let _written = wire::respond(
                    &mut response_sender,
                    Message::reply(Reply::Acknowledged),
                    slot.limit(),
                )
                .await;
            } else {
                let _sent = wire::send_status(&mut response_sender, StatusCode::NOT_FOUND);
            }
        }
        Control::EndPuts { request } if route == Some(Route::EndPuts) => {
            if let Some(slot) = process.requests.find(&request) {
                if timeout_at(slot.limit(), slot.program().end_puts())
                    .await
                    .is_err()
                {
                    let _sent =
                        wire::send_status(&mut response_sender, StatusCode::GATEWAY_TIMEOUT);
                    return;
                }
                let _written = wire::respond(
                    &mut response_sender,
                    Message::reply(Reply::Acknowledged),
                    slot.limit(),
                )
                .await;
            } else {
                let _sent = wire::send_status(&mut response_sender, StatusCode::NOT_FOUND);
            }
        }
        _ => {
            let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        }
    }
}

/// How long the exchange of a call whose request's time is over stays open
/// for its operation's answer: a bound on a fault of the program's own, not
/// on Application code. An operation still under way at its request's end
/// is given up then (blackbox/CONTRACT.md, "Limits per request: When a
/// request ends, what it left under way is ended"): a statement is
/// cancelled, ended from outside past the grace (`executor::GRACE`, 2 s),
/// which takes at most `executor::END_FROM_OUTSIDE` (5 s); a put and an
/// outbound call end at once. Its entry is written then. This is that, with
/// room: past it the exchange is let go (the operation's own task, which
/// holds what the call holds, is the gateway's and ends by itself). Until
/// stage B of the ticket on limits per request it was 60 seconds, the
/// operation's own time.
const OPERATION_GRACE: Duration = Duration::from_secs(15);

/// One set for the program, surviving process replacement. A parser owns
/// both the bytes and the admission until it stops reading the bytes.
#[derive(Default)]
pub(super) struct Parsers(Mutex<JoinSet<()>>);

struct Accepted {
    head: CallHead,
    permit: Option<Permit>,
}

struct Arguments {
    bytes: Bytes,
    accepted: Accepted,
}

impl Arguments {
    fn parse(self) -> Option<BindingCall> {
        let result = crate::open::read_any(&self.bytes);
        drop(self.bytes);
        Some(self.accepted.bind(result.ok()?))
    }
}

impl Parsers {
    async fn parse(&self, arguments: Arguments, deadline: Instant) -> Option<BindingCall> {
        const IN_PLACE: usize = 64 * 1024;
        // More large calls than fit in the program's entire 256 MiB
        // argument budget. Reject excess input without queuing a task.
        const MOST_PARSERS: usize = 4096;
        if arguments.bytes.len() <= IN_PLACE {
            return arguments.parse();
        }
        let (send, receive) = oneshot::channel();
        {
            let mut parsers = self.0.lock();
            while parsers.try_join_next().is_some() {}
            if parsers.len() >= MOST_PARSERS {
                return None;
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "owner: Parsers; bound: MOST_PARSERS including abandoned arguments"
            )]
            let _worker = parsers.spawn_blocking(move || {
                if !send.is_closed() {
                    let _delivered = send.send(arguments.parse());
                }
            });
        }
        timeout_at(deadline, receive).await.ok()?.ok()?
    }
}

impl Accepted {
    fn bind(self, args: Open) -> BindingCall {
        BindingCall {
            head: self.head,
            args,
            permit: self.permit,
        }
    }
}

struct Exchange {
    input: RecvStream,
    reader: FrameReader,
    response_sender: h2::server::SendResponse<Bytes>,
    bodies: Vec<WireBody>,
}

impl Exchange {
    async fn admit(
        &mut self,
        head: CallHead,
        mut turn: wire::Turn,
        program: &dyn Program,
        deadline: Instant,
    ) -> Option<Accepted> {
        // The first poll takes any immediate place in request order.
        // Later calls need not wait for the rest of this admission.
        turn.wait(deadline).await;
        let admitted = {
            let mut admission = std::pin::pin!(program.admit(&head));
            let first = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(admission.as_mut(), cx))
            })
            .await;
            drop(turn);
            match first {
                std::task::Poll::Ready(admitted) => Ok(admitted),
                std::task::Poll::Pending => timeout_at(deadline, admission).await,
            }
        };
        match admitted {
            Ok(Admission::Take(permit)) => Some(Accepted { head, permit }),
            Ok(Admission::Answer(answer)) => {
                let answer = boundary::CallAnswer::with_every(
                    answer,
                    self.bodies.len(),
                    boundary::BodyFate::HandedBack,
                );
                let _written = wire::respond(
                    &mut self.response_sender,
                    Message::reply(Reply::Answer(answer)),
                    deadline,
                )
                .await;
                None
            }
            Err(_) => {
                let _sent =
                    wire::send_status(&mut self.response_sender, StatusCode::GATEWAY_TIMEOUT);
                None
            }
        }
    }

    async fn arguments(
        &mut self,
        accepted: Accepted,
        output: &mut wire::Sink,
        parsers: &Parsers,
        deadline: Instant,
    ) -> Option<BindingCall> {
        if !matches!(
            output
                .put(&Message::reply(Reply::Go), Part::More, deadline)
                .await,
            Ok(Written::Done)
        ) {
            return None;
        }
        let call = match timeout_at(deadline, self.reader.next(&mut self.input)).await {
            Ok(Ok(Some(Message {
                frame: Frame::Arguments,
                bytes,
            }))) => parsers.parse(Arguments { bytes, accepted }, deadline).await,
            Ok(_) | Err(_) => None,
        };
        if call.is_none() {
            output.reset(h2::Reason::PROTOCOL_ERROR);
        }
        call
    }

    async fn invoke(
        mut self,
        mut head: CallHead,
        turn: wire::Turn,
        slot: &RequestSlot,
        parsers: &Parsers,
    ) {
        let program = slot.program();
        let deadline = slot.deadline(head.remaining);
        head.remaining = left(deadline);
        let Some(accepted) = self.admit(head, turn, program.as_ref(), deadline).await else {
            return;
        };
        let Ok(mut output) = wire::begin(&mut self.response_sender) else {
            return;
        };
        let (call, source) = match &accepted.head.decision {
            CallDecision::Size(_) | CallDecision::Missing => {
                let Some(call) = self
                    .arguments(accepted, &mut output, parsers, deadline)
                    .await
                else {
                    return;
                };
                (call, Some(Source::new(self.input, self.reader)))
            }
            CallDecision::Refused | CallDecision::WouldRefuse(_) => {
                (accepted.bind(Open::default()), None)
            }
        };
        let Transfer {
            bodies,
            calls,
            handoffs,
        } = Transfer::open(self.bodies, source);
        let mut operation = Operation::start(Arc::clone(program), call, calls);
        match timeout_at(
            deadline,
            operation.exchange(bodies, handoffs, &mut output, deadline),
        )
        .await
        {
            Ok(End::Answered) => {}
            Ok(End::Malformed) => output.reset(h2::Reason::PROTOCOL_ERROR),
            Ok(End::Gone) | Err(_) => {
                // The feeds have closed. Their consumers see a gone source.
                // The request ends the operation where it runs and records
                // it. No further interaction with this stream is needed.
                if let Operation::Running { mut answer, _owner } = operation {
                    let until = deadline.checked_add(OPERATION_GRACE).unwrap_or(deadline);
                    let _done = timeout_at(until, &mut answer).await;
                }
            }
        }
    }
}

enum End {
    Answered,
    Gone,
    Malformed,
}

enum Operation {
    Running {
        _owner: OwnedTask,
        answer: oneshot::Receiver<HeldAnswer>,
    },
    Ready(HeldAnswer),
    Written,
}

impl Operation {
    fn start(program: Arc<dyn Program>, call: BindingCall, bodies: Vec<CallBody>) -> Self {
        let (send, answer) = oneshot::channel();
        let owner = OwnedTask::spawn(async move {
            let _delivered = send.send(program.invoke_said(call, bodies).await);
        });
        Self::Running {
            _owner: owner,
            answer,
        }
    }

    async fn decide(&mut self, count: usize) {
        if let Self::Running { answer, .. } = self {
            // An interrupted operation cannot promise any body back.
            *self = Self::Ready(answer.await.unwrap_or_else(|_| {
                HeldAnswer::bare(boundary::CallAnswer::with_every(
                    boundary::unavailable_answer(),
                    count,
                    boundary::BodyFate::Kept,
                ))
            }));
        }
    }

    async fn exchange(
        &mut self,
        mut bodies: Bodies,
        mut handoffs: JoinSet<Option<Reply>>,
        output: &mut wire::Sink,
        deadline: Instant,
    ) -> End {
        let count = handoffs.len();
        loop {
            if handoffs.is_empty() && matches!(self, Self::Ready(_)) {
                let Self::Ready(HeldAnswer { answer, held }) =
                    std::mem::replace(self, Self::Written)
                else {
                    return End::Malformed;
                };
                let written = output
                    .put(&Message::reply(Reply::Answer(answer)), Part::Last, deadline)
                    .await;
                drop(held);
                if written.is_err() {
                    return End::Malformed;
                }
            }
            if matches!(self, Self::Written) && !bodies.wanted() {
                return End::Answered;
            }
            tokio::select! {
                progress = bodies.progress(deadline), if !bodies.ended() => match progress {
                    Progress::More => {}
                    Progress::Gone => return End::Gone,
                    Progress::Malformed => return End::Malformed,
                },
                () = self.decide(count), if matches!(self, Self::Running { .. }) => {}
                Some(reply) = handoffs.join_next(), if !handoffs.is_empty() => {
                    if let Ok(Some(reply)) = reply {
                        match output.put(&Message::reply(reply), Part::More, deadline).await {
                            Ok(Written::Done) => {}
                            Ok(Written::Closed) => return End::Gone,
                            Err(_) => return End::Malformed,
                        }
                    }
                }
            }
        }
    }
}
