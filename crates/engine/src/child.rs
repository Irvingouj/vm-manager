//! Hidden child-process entry point and the engine side of the wire protocol.

use std::collections::HashMap;
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::task::{Context, Poll};
use std::time::Duration;

#[cfg(unix)]
use async_io::Async;
use bytes::{Bytes, BytesMut};
use h2::RecvStream;
use h2::client::SendRequest;
use hyper::{Request, StatusCode};
use parking_lot::Mutex;
#[cfg(unix)]
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};

use crate::local::LocalEngine;
use vibe_protocol::boundary::{
    self, BodyMessage, CallBody, CallDecision, Engine as EngineInterface, EngineEventReceiver,
    EngineMessage, EngineRequest, PoolLimits, Program, ProgramFuture, RequestBody, SubmitError,
    VersionCode,
};
use vibe_protocol::open::Open;
use vibe_protocol::task::OwnedTask;

use vibe_protocol::wire::{
    self, BodyHead, Control, EngineConfig, Event, ExchangeError, Frame, FrameReader, LIMIT_GRACE,
    MAX_BODIES_PER_CALL, MAX_BODY_CHUNK, MAX_CONTROL_BYTES, MAX_FRAME_BYTES, MAX_INLINE_BODY,
    Message, Opened, Part, Reply, Route, Sink, VERSION_LOAD_WAIT, WireBody, WireError, WireRequest,
    WireRequestBody, Written,
};

const CHILD_START_WAIT: Duration = Duration::from_secs(2);
/// How long a question's first message, and the rest of a small question, is
/// waited for.
const FIRST_MESSAGE_WAIT: Duration = Duration::from_secs(5);

/// Why an engine process ends. It ends only by one of these: the program ends
/// it from outside (a signal), and so every way out of [`run`] says
/// what happened on standard error and leaves with a code that is not 0
/// (CONTRACT.md, "An engine process that leaves by itself says why").
#[derive(Debug, thiserror::Error)]
pub enum EngineProcessError {
    #[error("cannot prepare the engine process's CPU signal handling: {0}")]
    Signals(#[source] std::io::Error),
    #[error("cannot start the engine process runtime: {0}")]
    Runtime(#[source] std::io::Error),
    #[error("cannot take the engine request channel: {0}")]
    RequestChannel(#[source] std::io::Error),
    #[error("cannot take the engine operations channel: {0}")]
    OperationsChannel(#[source] std::io::Error),
    #[error("the program did not open the engine channels in time")]
    ChannelsTimedOut,
    #[error("the engine channels failed: {0}")]
    Channels(#[source] h2::Error),
    #[error("the engine handshake failed: {0}")]
    Handshake(#[source] ExchangeError),
    #[error("the program sent invalid engine limits")]
    InvalidLimits,
    #[error("cannot start the Application's engine: {0}")]
    Engine(String),
    #[error("the requests channel ended: the program closed it")]
    RequestsChannelEnded,
    #[error("the requests channel failed: {0}")]
    RequestsChannelFailed(#[source] h2::Error),
    #[error("the operations channel ended: the program closed it")]
    OperationsChannelEnded,
    #[error("the operations channel failed: {0}")]
    OperationsChannelFailed(#[source] h2::Error),
    #[cfg(not(unix))]
    #[error("engine processes require Unix socket channels")]
    Unsupported,
}

/// The engine process: what the executable runs when the program starts it
/// with the engine flag (ADR 0024). It takes its two channels on standard
/// input and output, serves the program until the program ends it, and
/// answers only with why it could not go on; the caller says that on
/// standard error and leaves with a code that is not 0.
pub fn run() -> Result<(), EngineProcessError> {
    openworkers_runtime_v8::security::prepare_cpu_signal_handling()
        .map_err(EngineProcessError::Signals)?;
    set_oom_score_adj();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(EngineProcessError::Runtime)?;
    runtime.block_on(run_unix())
}

#[cfg(target_os = "linux")]
fn set_oom_score_adj() {
    let _written = std::fs::write("/proc/self/oom_score_adj", "1000");
}

#[cfg(not(target_os = "linux"))]
fn set_oom_score_adj() {}

/// Async I/O over an inherited standard descriptor without duplicating it.
/// The parent has already made these Unix sockets nonblocking.
#[cfg(unix)]
struct StandardChannel<D: AsFd> {
    descriptor: Async<D>,
}

#[cfg(unix)]
fn input_channel() -> io::Result<StandardChannel<impl AsFd>> {
    Ok(StandardChannel {
        descriptor: Async::new_nonblocking(io::stdin())?,
    })
}

#[cfg(unix)]
fn output() -> io::Result<StandardChannel<impl AsFd>> {
    Ok(StandardChannel {
        descriptor: Async::new_nonblocking(io::stdout())?,
    })
}

#[cfg(unix)]
impl<D: AsFd> AsyncRead for StandardChannel<D> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let this = self.as_ref().get_ref();
            match rustix::io::read(
                this.descriptor.get_ref().as_fd(),
                output.initialize_unfilled(),
            )
            .map_err(io::Error::from)
            {
                Ok(bytes) => {
                    output.advance(bytes);
                    return Poll::Ready(Ok(()));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    match this.descriptor.poll_readable(context) {
                        Poll::Ready(Ok(())) => {}
                        Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                        Poll::Pending => return Poll::Pending,
                    }
                }
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }
}

#[cfg(unix)]
impl<D: AsFd> AsyncWrite for StandardChannel<D> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            let this = self.as_ref().get_ref();
            match rustix::io::write(this.descriptor.get_ref().as_fd(), bytes)
                .map_err(io::Error::from)
            {
                Ok(bytes) => return Poll::Ready(Ok(bytes)),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    match this.descriptor.poll_writable(context) {
                        Poll::Ready(Ok(())) => {}
                        Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                        Poll::Pending => return Poll::Pending,
                    }
                }
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[cfg(unix)]
async fn run_unix() -> Result<(), EngineProcessError> {
    let request_socket = input_channel().map_err(EngineProcessError::RequestChannel)?;
    let operation_socket = output().map_err(EngineProcessError::OperationsChannel)?;

    let connections = tokio::time::timeout(CHILD_START_WAIT, async {
        let request_connection =
            vibe_protocol::wire::requests_server_builder().handshake(request_socket);
        let operation_connection =
            vibe_protocol::wire::client_builder().handshake(operation_socket);
        tokio::try_join!(request_connection, operation_connection)
    })
    .await
    .map_err(|_| EngineProcessError::ChannelsTimedOut)?
    .map_err(EngineProcessError::Channels)?;
    let (request_connection, (operations, operation_connection)) = connections;

    // How the operations channel ended, for the one place that waits on it.
    let (operations_ended, mut operations_over) = oneshot::channel::<Result<(), h2::Error>>();
    let operation_task = OwnedTask::spawn(async move {
        let _sent = operations_ended.send(operation_connection.await);
    });

    let (config, operations) = handshake(operations)
        .await
        .map_err(EngineProcessError::Handshake)?;
    let threads =
        std::num::NonZeroUsize::new(config.threads).ok_or(EngineProcessError::InvalidLimits)?;
    let engine = Arc::new(
        LocalEngine::start(PoolLimits {
            threads,
            requests_per_thread: config.requests_per_thread.max(1),
            queue_per_thread: config.queue_per_thread.max(1),
        })
        .await
        .map_err(|error| EngineProcessError::Engine(error.to_string()))?,
    );
    let state = Arc::new(ChildState {
        config,
        engine,
        operations,
        handle: tokio::runtime::Handle::current(),
    });
    // The program ends this process from outside; a channel that ends or
    // breaks while it has not is the way out, and it is never `Ok`.
    let over = tokio::select! {
        over = serve_requests(request_connection, Arc::clone(&state)) => over,
        over = &mut operations_over => match over {
            Ok(Ok(())) | Err(_) => EngineProcessError::OperationsChannelEnded,
            Ok(Err(error)) => EngineProcessError::OperationsChannelFailed(error),
        },
    };
    // A channel that ended or broke without the program asking for a stop
    // (a stop is a signal, which the process's runtime does not wait for) is
    // a program that is gone: the process says why and leaves at once, with
    // no wait for code in flight, which may be a loop that never yields and
    // would be waited for to its limit (CONTRACT.md, "Its only parent": each
    // engine process ends by itself within 5 seconds).
    drop(operation_task);
    Err(over)
}

#[cfg(not(unix))]
async fn run_unix() -> Result<(), EngineProcessError> {
    Err(EngineProcessError::Unsupported)
}

struct ChildState {
    config: EngineConfig,
    engine: Arc<LocalEngine>,
    operations: SendRequest<Bytes>,
    /// The engine process's own runtime. What crosses the channels is done on
    /// it and not on an isolate's thread, whose CPU time is the code's: a
    /// call's arguments are encoded here, outside what the request is charged
    /// for.
    handle: tokio::runtime::Handle,
}

impl ChildState {
    fn client(&self) -> SendRequest<Bytes> {
        self.operations.clone()
    }
}

/// Why a call's arguments or bodies did not go up to the program.
#[derive(Debug, thiserror::Error)]
enum UploadError {
    #[error(transparent)]
    Exchange(#[from] ExchangeError),
    #[error("a body's source ended without its terminal message")]
    SourceEnded,
    #[error("a body's source task ended abnormally")]
    SourceTask,
}

impl From<WireError> for UploadError {
    fn from(error: WireError) -> Self {
        Self::Exchange(ExchangeError::from(error))
    }
}

struct ProxyProgram {
    request: String,
    state: Arc<ChildState>,
    /// The program's tasks on the engine process's own runtime: they end
    /// with it.
    tasks: Mutex<JoinSet<()>>,
    /// The stand-ins (their streams) of the pumped bodies the program said
    /// what it did with, before it answered a call. An entry is taken out when
    /// it is asked ([`Program::take_told_of_body`], once the call is
    /// answered), so the set holds at most the pumped bodies (each a number)
    /// of the calls not yet answered: the request's calls in flight.
    told: Arc<Mutex<std::collections::HashSet<u64>>>,
    /// The order the request's calls were made in: their heads are sent in
    /// it, though each call is sent by a task of its own.
    line: wire::Line,
    /// How many calls the request made while it was in flight: said to the
    /// program when the request ends, so that it knows how many heads to
    /// wait for.
    calls: AtomicU64,
    /// How many call exchanges are still under way (a call's head, its
    /// arguments, its answer): at most the request's calls in flight, each
    /// ended by the program's answer or by the request's limit.
    exchanging: Arc<watch::Sender<usize>>,
}

/// One call's exchange under way; the count of them goes down when it is over,
/// however it is over.
struct Exchanging(Arc<watch::Sender<usize>>);

impl Exchanging {
    fn begin(count: &Arc<watch::Sender<usize>>) -> Self {
        count.send_modify(one_more);
        Self(Arc::clone(count))
    }

    fn end(&self) {
        self.0.send_modify(one_less);
    }
}

fn one_more(count: &mut usize) {
    *count = count.saturating_add(1);
}

fn one_less(count: &mut usize) {
    *count = count.saturating_sub(1);
}

impl Drop for Exchanging {
    fn drop(&mut self) {
        self.end();
    }
}

impl ProxyProgram {
    fn new(request: String, state: Arc<ChildState>) -> Self {
        Self {
            request,
            state,
            tasks: Mutex::new(JoinSet::new()),
            told: Arc::new(Mutex::new(std::collections::HashSet::new())),
            line: wire::Line::default(),
            calls: AtomicU64::new(0),
            exchanging: Arc::new(watch::channel(0).0),
        }
    }

    /// How many calls were made in flight so far.
    fn calls(&self) -> u64 {
        self.calls.load(Ordering::Acquire)
    }

    /// Waits until every call the request made has been delivered and
    /// answered, or `until`. A call is delivered whether or not the code that
    /// made it still waits for the answer: the request's end ends the code's
    /// waiting, never a call already made (blackbox/CONTRACT.md, "A call the
    /// code made is decided, awaited or not"). The tasks of the exchanges are
    /// this program's own and end with it, so it is kept until they are done.
    async fn delivered(&self, until: Instant) {
        let mut count = self.exchanging.subscribe();
        let _done = timeout_at(until, count.wait_for(|n| *n == 0)).await;
    }

    /// Starts `task` on the engine process's own runtime, as this program's:
    /// it ends with the program at the latest. The tasks that ended are let
    /// go of first.
    fn own_task(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock();
        while tasks.try_join_next().is_some() {}
        tasks.spawn_on(task, &self.state.handle);
    }

    fn send_one_way(&self, route: Route, control: Control) {
        let mut client = self.state.client();
        self.own_task(async move {
            let deadline = Instant::now() + Duration::from_secs(1);
            let _answered =
                wire::ask(&mut client, route, [Message::control(control)], deadline).await;
        });
    }

    async fn invoke_remote(&self, call: boundary::BindingCall, bodies: Vec<CallBody>) -> Open {
        if bodies.len() > MAX_BODIES_PER_CALL {
            return unavailable();
        }
        if call.head.active.is_in_flight() {
            self.calls.fetch_add(1, Ordering::AcqRel);
        }
        let mut handoffs = HashMap::new();
        let mut locals: Vec<Option<u64>> = Vec::with_capacity(bodies.len());
        let mut wire_bodies = Vec::with_capacity(bodies.len());
        let mut sources = Vec::new();
        for (index, mut body) in bodies.into_iter().enumerate() {
            // Only a pumped body is asked about afterwards: only it is noted.
            locals.push(
                matches!(body.description.marker, boundary::BodyMarkerKind::Pumped)
                    .then_some(body.description.local_stream),
            );
            wire_bodies.push(WireBody {
                // A description is a few numbers.
                description: body.description.clone(),
                carries_chunks: body.chunks.is_some(),
            });
            if let Some(handoff) = body.handoff.take() {
                handoffs.insert(index, handoff);
            }
            if let Some(chunks) = body.chunks.take() {
                sources.push(BodySource { index, chunks });
            }
        }
        let deadline = request_deadline(call.head.remaining);
        let exchange = Invocation {
            client: self.state.client(),
            call,
            bodies: wire_bodies,
            handoffs,
            sources,
            deadline,
            locals,
            told: Arc::clone(&self.told),
            turn: self.line.join(),
        };
        // The exchange runs in a task of the engine process's own runtime,
        // not of the isolate's thread: what it costs is not the code's CPU
        // time. The isolate's side only waits for the answer.
        // The call is delivered even if the code stops waiting for it (its
        // request ended): the task is this program's, not the waiter's, and
        // ends at the call's deadline at the latest.
        let (done, answered) = oneshot::channel();
        let exchanging = Exchanging::begin(&self.exchanging);
        self.own_task(async move {
            let _exchanging = exchanging;
            let _sent = done.send(exchange.run().await.unwrap_or_else(|_| unavailable()));
        });
        match timeout_at(deadline, answered).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) | Err(_) => unavailable(),
        }
    }

    async fn take_body_remote(&self, stream: u64, remaining: Duration) -> boundary::BodyReceiver {
        // What the code that reads the body is told says why it cannot.
        fn unavailable_because(cause: impl std::fmt::Display) -> boundary::BodyReceiver {
            failed_body(&format!("the program stream is unavailable: {cause}"))
        }
        let mut client = self.state.client();
        let deadline = request_deadline(remaining);
        // The request's id is a few bytes, owned by the message.
        let control = Control::TakeBody {
            request: self.request.clone(),
            stream,
            remaining,
        };
        // The program may answer, and have the question's stream closed
        // behind its answer, before the last of the question is sent (a body
        // that is ready is answered at once): `ask` reads the answer then.
        let response = match wire::ask(
            &mut client,
            Route::TakeBody,
            [Message::control(control)],
            deadline,
        )
        .await
        {
            Ok(response) if response.status() == StatusCode::OK => response,
            Ok(response) => {
                return unavailable_because(format!("the program answered {}", response.status()));
            }
            Err(error) => return unavailable_because(error),
        };

        let (sender, receiver) = mpsc::channel(17);
        let mut stream = response.into_body();
        self.own_task(async move {
            let mut reader = FrameReader::new(MAX_FRAME_BYTES);
            loop {
                let message = match reader.next(&mut stream).await {
                    Ok(Some(Message {
                        frame: Frame::BodyMessage(head),
                        bytes,
                    })) => head.join(bytes).unwrap_or_else(|_| {
                        BodyMessage::Failure("the program body channel failed".to_owned())
                    }),
                    Ok(None) => {
                        BodyMessage::Failure("the program body ended without its end".to_owned())
                    }
                    Ok(Some(_)) | Err(_) => {
                        BodyMessage::Failure("the program body channel failed".to_owned())
                    }
                };
                if let BodyMessage::Chunk(bytes) = &message
                    && bytes.len() > MAX_BODY_CHUNK
                {
                    let _sent = sender
                        .send(BodyMessage::Failure(
                            "the program sent a body chunk past its bound".to_owned(),
                        ))
                        .await;
                    return;
                }
                let terminal = !matches!(message, BodyMessage::Chunk(_));
                if sender.send(message).await.is_err() || terminal {
                    return;
                }
            }
        });
        receiver
    }
}

impl Program for ProxyProgram {
    fn invoke<'a>(
        &'a self,
        call: boundary::BindingCall,
        bodies: Vec<CallBody>,
    ) -> ProgramFuture<'a, Open> {
        Box::pin(self.invoke_remote(call, bodies))
    }

    fn take_told_of_body(&self, local_stream: u64) -> bool {
        self.told.lock().remove(&local_stream)
    }

    fn take_body(
        &self,
        stream: u64,
        remaining: Duration,
    ) -> ProgramFuture<'_, boundary::BodyReceiver> {
        Box::pin(self.take_body_remote(stream, remaining))
    }

    fn cancel_body(&self, stream: u64) {
        self.send_one_way(
            Route::CancelBody,
            Control::CancelBody {
                // The request's id is a few bytes, owned by the message.
                request: self.request.clone(),
                stream,
            },
        );
    }

    fn end_puts(&self) -> ProgramFuture<'_, ()> {
        Box::pin(async move {
            let mut client = self.state.client();
            let deadline = Instant::now() + Duration::from_secs(1);
            let control = Control::EndPuts {
                // The request's id is a few bytes, owned by the message.
                request: self.request.clone(),
            };
            let _answered = wire::ask(
                &mut client,
                Route::EndPuts,
                [Message::control(control)],
                deadline,
            )
            .await;
        })
    }
}

/// One host call's exchange with the program: its head, then, when the
/// program takes the call, its arguments and the bodies it names.
struct Invocation {
    client: SendRequest<Bytes>,
    call: boundary::BindingCall,
    bodies: Vec<WireBody>,
    handoffs: HashMap<usize, oneshot::Sender<boundary::BodyHandoff>>,
    sources: Vec<BodySource>,
    deadline: Instant,
    /// The stream of each body, by its index.
    locals: Vec<Option<u64>>,
    /// Where the bodies the program has said something of are noted.
    told: Arc<Mutex<std::collections::HashSet<u64>>>,
    /// This call's place in the order the request's calls were made in.
    turn: wire::Turn,
}

impl Invocation {
    async fn run(self) -> Result<Open, ExchangeError> {
        let Self {
            mut client,
            call,
            bodies,
            mut handoffs,
            sources,
            deadline,
            locals,
            told,
            mut turn,
        } = self;
        let boundary::BindingCall { head, args, .. } = call;
        // Calls the engine process refused have no arguments to send.
        let sends_arguments =
            matches!(head.decision, CallDecision::Size(_) | CallDecision::Missing);
        turn.wait(deadline).await;
        let Opened { mut sink, response } =
            wire::open(&mut client, Route::Invoke, deadline).await?;
        let question = Message::control(Control::Invoke { call: head, bodies });
        let part = if sends_arguments {
            Part::More
        } else {
            Part::Last
        };
        sink.put(&question, part, deadline).await?;
        turn.pass();
        let response = wire::answer(response, &mut sink, deadline).await?;
        if response.status() != StatusCode::OK {
            return Err(ExchangeError::Refused(response.status()));
        }
        let mut stream = response.into_body();
        let mut reader = FrameReader::new(MAX_FRAME_BYTES);

        let mut upload = None;
        if sends_arguments {
            // The program says whether it takes the call before the
            // arguments are sent: it decides its bounds on the size the
            // head gave. Either it answers, or it says go on.
            match next_reply(&mut reader, &mut stream, deadline).await? {
                Reply::Go => {}
                Reply::Answer(answer) => {
                    sink.end();
                    return Ok(answer);
                }
                Reply::Hello(_) | Reply::Handoff { .. } | Reply::Acknowledged => {
                    return Err(ExchangeError::Malformed);
                }
            }
            upload = Some(Upload::start(upload_call(sink, args, sources, deadline)));
        }
        loop {
            match next_reply(&mut reader, &mut stream, deadline).await? {
                Reply::Handoff { index, handoff } => {
                    let sender = handoffs.remove(&index).ok_or(ExchangeError::Malformed)?;
                    if let Some(Some(local)) = locals.get(index) {
                        told.lock().insert(*local);
                    }
                    let _sent = sender.send(handoff);
                }
                Reply::Answer(answer) => {
                    drop(handoffs);
                    if let Some(upload) = upload
                        && upload.finished(deadline).await.is_err()
                    {
                        return Err(ExchangeError::Malformed);
                    }
                    return Ok(answer);
                }
                Reply::Hello(_) | Reply::Acknowledged | Reply::Go => {
                    return Err(ExchangeError::Malformed);
                }
            }
        }
    }
}

/// The next reply of an exchange.
async fn next_reply(
    reader: &mut FrameReader,
    stream: &mut RecvStream,
    deadline: Instant,
) -> Result<Reply, ExchangeError> {
    let message = timeout_at(deadline, reader.next(stream))
        .await
        .map_err(|_| ExchangeError::TimedOut)??
        .ok_or(ExchangeError::Malformed)?;
    match message.frame {
        Frame::Reply(reply) if message.bytes.is_empty() => Ok(reply),
        _ => Err(ExchangeError::Malformed),
    }
}

/// A call's arguments, encoded once (the one place they are written as
/// text), and its bodies after them. The last message of the question ends
/// its stream. Ends quietly when the program let go of the exchange: what it
/// answered decides.
async fn upload_call(
    mut sink: Sink,
    args: Open,
    sources: Vec<BodySource>,
    deadline: Instant,
) -> Result<(), UploadError> {
    let text = serde_json::to_vec(&args).map_err(WireError::Encode)?;
    drop(args);
    let part = if sources.is_empty() {
        Part::Last
    } else {
        Part::More
    };
    let arguments = Message::with(Frame::Arguments, Bytes::from(text));
    if sink.put(&arguments, part, deadline).await? == Written::Closed || part == Part::Last {
        return Ok(());
    }
    send_body_streams(&mut sink, sources, deadline).await
}

async fn send_body_streams(
    sink: &mut Sink,
    sources: Vec<BodySource>,
    deadline: Instant,
) -> Result<(), UploadError> {
    let (body_sender, mut body_receiver) = mpsc::channel::<IndexedMessage>(17);
    let mut body_tasks = JoinSet::new();
    for BodySource { index, mut chunks } in sources {
        let sender = body_sender.clone();
        body_tasks.spawn(async move {
            loop {
                let message = match chunks.recv().await {
                    Some(message) => message,
                    None => {
                        BodyMessage::Failure("the body's source ended without its end".to_owned())
                    }
                };
                let terminal = !matches!(message, BodyMessage::Chunk(_));
                if let BodyMessage::Chunk(bytes) = &message
                    && bytes.len() > MAX_BODY_CHUNK
                {
                    let _sent = sender
                        .send(IndexedMessage {
                            index,
                            message: BodyMessage::Failure(
                                "the engine sent a body chunk past its bound".to_owned(),
                            ),
                        })
                        .await;
                    return;
                }
                if sender
                    .send(IndexedMessage { index, message })
                    .await
                    .is_err()
                    || terminal
                {
                    return;
                }
            }
        });
    }
    drop(body_sender);

    let mut active = body_tasks.len();
    let outcome = loop {
        if active == 0 {
            break Ok(());
        }
        tokio::select! {
            item = body_receiver.recv() => {
                let Some(IndexedMessage { index, message }) = item else {
                    break Err(UploadError::SourceEnded);
                };
                let terminal = !matches!(message, BodyMessage::Chunk(_));
                let part = if terminal && active == 1 {
                    Part::Last
                } else {
                    Part::More
                };
                let wire::BodyParts { head, bytes } = BodyHead::split(message);
                let message = Message::with(Frame::Body { index, message: head }, bytes);
                match sink.put(&message, part, deadline).await {
                    Ok(Written::Done) => {}
                    // The program let go of the exchange: it answered.
                    Ok(Written::Closed) => break Ok(()),
                    Err(error) => break Err(error.into()),
                }
                if terminal {
                    active = active.saturating_sub(1);
                }
            }
            Some(result) = body_tasks.join_next() => {
                if result.is_err() {
                    break Err(UploadError::SourceTask);
                }
            }
            () = tokio::time::sleep_until(deadline) => {
                break Err(UploadError::Exchange(ExchangeError::TimedOut));
            }
        }
    };
    body_tasks.abort_all();
    body_tasks.shutdown().await;
    outcome
}

/// A body a call sends, by its index among the call's bodies, and where its
/// messages come from.
struct BodySource {
    index: usize,
    chunks: boundary::BodyReceiver,
}

/// A message of one of a call's bodies, by the body's index.
struct IndexedMessage {
    index: usize,
    message: BodyMessage,
}

/// A call's arguments and bodies on their way up: a task of the exchange's,
/// ended with it (an exchange that is dropped ends its upload), whose outcome
/// is read when the program has answered.
struct Upload {
    task: JoinSet<Result<(), UploadError>>,
}

impl Upload {
    fn start(
        upload: impl std::future::Future<Output = Result<(), UploadError>> + Send + 'static,
    ) -> Self {
        let mut task = JoinSet::new();
        task.spawn(upload);
        Self { task }
    }

    /// Waits for the upload to end, at most until `deadline`.
    async fn finished(mut self, deadline: Instant) -> Result<(), UploadError> {
        match timeout_at(deadline, self.task.join_next()).await {
            Ok(Some(Ok(outcome))) => outcome,
            Ok(Some(Err(_)) | None) => Err(UploadError::SourceTask),
            Err(_) => Err(UploadError::Exchange(ExchangeError::TimedOut)),
        }
    }
}

async fn handshake(
    mut operations: SendRequest<Bytes>,
) -> Result<(EngineConfig, SendRequest<Bytes>), ExchangeError> {
    let deadline = Instant::now() + CHILD_START_WAIT;
    let hello = Message::control(Control::Hello {
        version: wire::PROTOCOL_VERSION,
    });
    let reply = wire::ask_one(
        &mut operations,
        Route::Hello,
        hello,
        MAX_CONTROL_BYTES,
        deadline,
    )
    .await?;
    match reply.frame {
        Frame::Reply(Reply::Hello(config)) => Ok((config, operations)),
        _ => Err(ExchangeError::Malformed),
    }
}

#[cfg(unix)]
async fn serve_requests<T>(
    mut connection: h2::server::Connection<T, Bytes>,
    state: Arc<ChildState>,
) -> EngineProcessError
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut handlers = JoinSet::new();
    let over = loop {
        tokio::select! {
            accepted = connection.accept() => {
                match accepted {
                    Some(Ok((request, sender))) => {
                        let state = Arc::clone(&state);
                        handlers.spawn(async move {
                            handle_request(request, sender, state).await;
                        });
                    }
                    Some(Err(error)) => break EngineProcessError::RequestsChannelFailed(error),
                    None => break EngineProcessError::RequestsChannelEnded,
                }
            }
            Some(_) = handlers.join_next(), if !handlers.is_empty() => {}
        }
    };
    handlers.shutdown().await;
    over
}

async fn handle_request(
    request: Request<RecvStream>,
    mut response_sender: h2::server::SendResponse<Bytes>,
    state: Arc<ChildState>,
) {
    let route = Route::of(request.uri().path());
    let mut input = request.into_body();
    let mut reader = FrameReader::new(MAX_FRAME_BYTES);
    let first = timeout(FIRST_MESSAGE_WAIT, reader.next(&mut input)).await;
    let Ok(Ok(Some(Message {
        frame: Frame::Control(control),
        bytes,
    }))) = first
    else {
        let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        return;
    };
    // Every question but a request's is small: it is read to its end before
    // it is answered, so that the answer never comes before its question
    // has ended.
    if !matches!(control, Control::Run(_))
        && wire::read_end(&mut reader, &mut input, FIRST_MESSAGE_WAIT)
            .await
            .is_err()
    {
        let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        return;
    }
    match control {
        Control::LoadVersion { key } if route == Some(Route::Version) => {
            if key.application != state.config.application {
                let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
                return;
            }
            // The engine owns its Version's code as a `String`: the bytes
            // of the message are copied once into it.
            let Ok(code) = std::str::from_utf8(&bytes).map(str::to_owned) else {
                let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
                return;
            };
            let wait = Instant::now() + VERSION_LOAD_WAIT;
            let load = timeout_at(
                wait,
                state.engine.load_version(VersionCode { key, code }, wait),
            )
            .await;
            match load {
                Ok(Ok(())) => {
                    let _written = wire::respond(
                        &mut response_sender,
                        Message::reply(Reply::Acknowledged),
                        wait,
                    )
                    .await;
                }
                // The process cannot take the Version now (its table stayed
                // full, it is stopping, its own wait passed): it is a wait
                // for the request, not a process that is not right, and the
                // program is told so, with its own status.
                Ok(Err(_)) | Err(_) => {
                    wire::send_retry_after(&mut response_sender, Duration::from_secs(1));
                }
            }
        }
        Control::Run(request) if route == Some(Route::Run) => {
            if request.head.version.application != state.config.application {
                let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
                return;
            }
            let request = match read_request(request, &mut input, &mut reader).await {
                Ok(request) => request,
                Err(status) => {
                    let _sent = wire::send_status(&mut response_sender, status);
                    return;
                }
            };
            // The request's id, a few bytes, owned by the program the
            // engine is given.
            let request_id = request.head.request.clone();
            // The request's limit, which the program told in its head: every
            // wait made for the request ends there.
            let ends = request_deadline(request.head.limits.deadline);
            let proxy = Arc::new(ProxyProgram::new(request_id, Arc::clone(&state)));
            let program: Arc<dyn Program> = Arc::clone(&proxy) as Arc<dyn Program>;
            match state.engine.run(request, program).await {
                Ok(events) => {
                    let until = ends.checked_add(LIMIT_GRACE).unwrap_or(ends);
                    stream_events(events, &mut response_sender, until, &proxy).await;
                    // The request's end is said; the calls it made are still
                    // on their way, and are delivered before this goes.
                    proxy.delivered(until).await;
                }
                Err(failure) => {
                    let status = match failure.reason {
                        SubmitError::NotLoaded => StatusCode::CONFLICT,
                        SubmitError::Busy | SubmitError::Stopped => StatusCode::SERVICE_UNAVAILABLE,
                        SubmitError::RetryAfter(seconds) => {
                            wire::send_retry_after(
                                &mut response_sender,
                                Duration::from_secs(seconds),
                            );
                            return;
                        }
                    };
                    let _sent = wire::send_status(&mut response_sender, status);
                }
            }
        }
        Control::End { request } if route == Some(Route::End) => {
            state.engine.end(request);
            let _written = wire::respond(
                &mut response_sender,
                Message::reply(Reply::Acknowledged),
                Instant::now() + Duration::from_secs(1),
            )
            .await;
        }
        _ => {
            let _sent = wire::send_status(&mut response_sender, StatusCode::BAD_REQUEST);
        }
    }
}

async fn read_request(
    request: WireRequest,
    input: &mut RecvStream,
    reader: &mut FrameReader,
) -> Result<EngineRequest, StatusCode> {
    let body = match request.body {
        WireRequestBody::None => RequestBody::None,
        WireRequestBody::ProgramStream(stream) => RequestBody::ProgramStream(stream),
        WireRequestBody::Inline { length } => {
            if length > MAX_INLINE_BODY {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            let mut bytes = BytesMut::with_capacity(length);
            while bytes.len() < length {
                let message = reader
                    .next(input)
                    .await
                    .map_err(|_| StatusCode::BAD_REQUEST)?
                    .ok_or(StatusCode::BAD_REQUEST)?;
                let Message {
                    frame: Frame::RequestBytes,
                    bytes: part,
                } = message
                else {
                    return Err(StatusCode::BAD_REQUEST);
                };
                if part.is_empty()
                    || part.len() > MAX_BODY_CHUNK
                    || bytes.len().saturating_add(part.len()) > length
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
                bytes.extend_from_slice(&part);
            }
            RequestBody::Bytes(bytes.freeze())
        }
    };
    // The request is read to its end before it is answered.
    wire::read_end(reader, input, FIRST_MESSAGE_WAIT)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(EngineRequest {
        head: request.head,
        body,
    })
}

/// Says a request's events to the program, until `deadline`: the request's
/// limit and the grace after it, which the program waits for them to (the
/// engine process ends a request at its limit and says how it ended long
/// before this).
async fn stream_events(
    mut events: EngineEventReceiver,
    response_sender: &mut h2::server::SendResponse<Bytes>,
    deadline: Instant,
    proxy: &ProxyProgram,
) {
    let Ok(mut sink) = wire::begin(response_sender) else {
        return;
    };
    loop {
        let event = match timeout_at(deadline, events.recv()).await {
            Ok(Some(event)) => event,
            _ => break,
        };
        let ended = matches!(event, EngineMessage::Ended(_));
        if ended {
            // How many calls the request made, before the message that ends
            // it: every one was made before it ended.
            let calls = Message::bare(Frame::Event(Event::Calls(proxy.calls())));
            if !matches!(
                sink.put(&calls, Part::More, deadline).await,
                Ok(Written::Done)
            ) {
                return;
            }
        }
        // The message that says how the request ended is the last, and ends
        // the stream with it.
        let part = if ended { Part::Last } else { Part::More };
        if !matches!(
            sink.put(&Event::split(event), part, deadline).await,
            Ok(Written::Done)
        ) {
            return;
        }
        if ended {
            return;
        }
    }
    sink.end();
}

/// The deadline of a request that has `remaining` left, by this process's
/// clock.
fn request_deadline(remaining: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(remaining).unwrap_or(now)
}

fn failed_body(reason: &str) -> boundary::BodyReceiver {
    let (sender, receiver) = mpsc::channel(1);
    let _sent = sender.try_send(BodyMessage::Failure(reason.to_owned()));
    receiver
}

fn unavailable() -> Open {
    boundary::unavailable_answer()
}
