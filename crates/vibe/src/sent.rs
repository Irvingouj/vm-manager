//! A body the program sends to a client: whole in hand, or streamed.
//!
//! A streamed answer sends an unread request body, Storage file or outbound
//! answer, or a static file. All use the original bounded queue. The source
//! waits on that queue when the connection stops reading.
//!
//! **A body being sent is ended early, the connection closed without a clean
//! end**, when the client takes no byte for [`NO_BYTE`], when the Application
//! is disabled, when the client goes away (the connection's own write fails)
//! or when the program stops (the connection's task is dropped). A
//! [`SentStream`] owns the watchdog that watches the first two; the connection
//! is ended by [`SentControl::cut`], which [`crate::server`] selects on.
//!
//! The response owns its source and watchdog. Dropping it aborts both.
//! An Application stream holds at most 17 messages (the program queue
//! including the extra place), a static file four. Each piece is at
//! most 64 KiB.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::{Body, Frame, SizeHint};
#[cfg(test)]
use tokio::sync::mpsc;
use tokio::sync::watch;

use crate::body_streams::{BodyStreams, ResponseReader, StreamId};
use crate::boundary::BodyMessage;
use crate::registry::Stop;
use crate::static_serve::Streaming;
use crate::storage::bodies::{Bodies, Held};
use crate::task::OwnedTask;

/// How long a client may take no byte of a body being sent before its
/// connection is ended (blackbox/CONTRACT.md, "What an Application is
/// handed"). Counted from the last chunk handed to the connection's writes:
/// a client that has stopped reading stops taking chunks once the socket's
/// send buffer holds what was written, and the connection is cut [`NO_BYTE`]
/// after that.
pub const NO_BYTE: Duration = Duration::from_secs(30);

/// A body the program sends: whole, or streamed chunk by chunk.
#[derive(Debug)]
pub enum Sent {
    /// The whole body in hand: every answer but a host-fed one.
    Whole(Full<Bytes>),
    /// A body the host itself feeds, sent as its chunks come.
    Stream(SentStream),
}

impl From<Full<Bytes>> for Sent {
    fn from(whole: Full<Bytes>) -> Self {
        Sent::Whole(whole)
    }
}

impl Body for Sent {
    type Data = Bytes;
    // A whole body cannot fail (`Infallible`); a streamed one fails when its
    // source fails, and hyper then ends the connection without a clean end.
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match self.get_mut() {
            Sent::Whole(whole) => match Pin::new(whole).poll_frame(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Ready(Some(Ok(frame))) => Poll::Ready(Some(Ok(frame))),
                Poll::Ready(Some(Err(never))) => match never {},
            },
            Sent::Stream(stream) => Pin::new(stream).poll_frame(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Sent::Whole(whole) => whole.is_end_stream(),
            Sent::Stream(stream) => stream.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Sent::Whole(whole) => whole.size_hint(),
            // Unknown: the connection chunk-encodes the body when the
            // platform set no `content-length`, which is what the contract
            // asks for a request body that stated none.
            Sent::Stream(_) => SizeHint::default(),
        }
    }
}

/// Where a streamed body is in what it gives the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    /// Nothing is held by the connection that it has not flushed.
    Flushed,
    /// A data frame was given to the connection and the body has not been
    /// `Pending` since: the connection flushes what it holds (the head
    /// with it) when the body is pending, and not before, so a failure is
    /// given only after that.
    Unflushed,
    /// A failure was seen and is owed to the connection: given at the next
    /// poll whatever the channel says then (it may say `Pending`, or a
    /// closed end once its sender is gone, which must never read as a
    /// clean end).
    Failed,
    /// The source said the body's end: the body is over, whatever the
    /// channel says after.
    Ended,
}

/// One unread Application response. Only its own source can supply its
/// length. Its reader and source always move and end together.
#[derive(Debug)]
pub struct ResponseStream {
    chunks: ResponseReader,
    source: Source,
}

#[derive(Debug)]
enum Source {
    Request { length: Option<u64> },
    // The pump and length of a Storage file or outbound answer.
    Supplied(Held),
}

impl ResponseStream {
    pub(crate) fn take(
        streams: &Arc<BodyStreams>,
        stream: StreamId,
        bodies: &Bodies,
        request_length: Option<u64>,
    ) -> Option<Self> {
        let chunks = streams.take_response(stream)?;
        let source = if chunks.is_request() {
            Source::Request {
                length: request_length,
            }
        } else {
            Source::Supplied(bodies.take_for_sending(stream)?)
        };
        Some(Self { chunks, source })
    }

    pub fn length(&self) -> Option<u64> {
        match &self.source {
            Source::Request { length } => *length,
            Source::Supplied(held) => held.length,
        }
    }
}

#[derive(Debug)]
enum Sending {
    Application {
        stream: ResponseStream,
        // Only an echo still needs to read the client's input.
        _input: Option<OwnedTask>,
    },
    Static(Streaming),
    #[cfg(test)]
    Bare(mpsc::Receiver<BodyMessage>),
}

impl Sending {
    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<BodyMessage>> {
        match self {
            Self::Application { stream, .. } => stream.chunks.poll_recv(cx),
            Self::Static(file) => file.chunks.poll_recv(cx),
            #[cfg(test)]
            Self::Bare(chunks) => chunks.poll_recv(cx),
        }
    }
}

#[derive(Debug)]
struct Watching {
    progress: watch::Sender<Instant>,
    control: SentControl,
    _watchdog: OwnedTask,
}

impl Drop for Watching {
    fn drop(&mut self) {
        // The connection's life limit starts again.
        self.control.done();
    }
}

/// The original reader, its source and the connection watchdog.
#[derive(Debug)]
pub struct SentStream {
    sending: Sending,
    flow: Flow,
    watching: Option<Watching>,
}

impl SentStream {
    pub(crate) fn application(
        stream: ResponseStream,
        input: Option<OwnedTask>,
        control: Option<SentControl>,
        stop: Arc<Stop>,
    ) -> Self {
        let input = input.filter(|_| matches!(stream.source, Source::Request { .. }));
        Self::new(
            Sending::Application {
                stream,
                _input: input,
            },
            control,
            stop,
        )
    }

    pub(crate) fn static_file(
        file: Streaming,
        control: Option<SentControl>,
        stop: Arc<Stop>,
    ) -> Self {
        Self::new(Sending::Static(file), control, stop)
    }

    fn new(sending: Sending, control: Option<SentControl>, stop: Arc<Stop>) -> Self {
        let watching = control.map(|control| {
            let (progress, clock) = watch::channel(Instant::now());
            // Suspend the connection's life limit before handing it the body.
            control.sending();
            let task = watchdog(control.clone(), stop, clock);
            Watching {
                progress,
                control,
                _watchdog: task,
            }
        });
        Self {
            sending,
            flow: Flow::Flushed,
            watching,
        }
    }

    #[cfg(test)]
    fn unwatched(chunks: mpsc::Receiver<BodyMessage>) -> Self {
        Self {
            sending: Sending::Bare(chunks),
            flow: Flow::Flushed,
            watching: None,
        }
    }
}

impl Body for SentStream {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        match this.flow {
            Flow::Failed => {
                return Poll::Ready(Some(Err(io::Error::other(
                    "the body being sent ended early",
                ))));
            }
            Flow::Ended => return Poll::Ready(None),
            Flow::Flushed | Flow::Unflushed => {}
        }
        match this.sending.poll_recv(cx) {
            Poll::Pending => {
                this.flow = Flow::Flushed;
                Poll::Pending
            }
            Poll::Ready(Some(BodyMessage::Chunk(bytes))) => {
                this.flow = Flow::Unflushed;
                // A change the watchdog sees; nothing waits on the send.
                if let Some(watching) = &this.watching {
                    watching.progress.send_replace(Instant::now());
                }
                Poll::Ready(Some(Ok(Frame::data(bytes))))
            }
            // The source said the body ended whole: the one clean end.
            Poll::Ready(Some(BodyMessage::End)) => {
                this.flow = Flow::Ended;
                Poll::Ready(None)
            }
            // A failure, a source gone, or a channel closed with no word
            // (its feeder ended without saying the end): the body ended
            // early, never a clean end.
            Poll::Ready(Some(BodyMessage::Failure(_) | BodyMessage::Gone) | None) => {
                if this.flow == Flow::Unflushed {
                    // What came before the failure is in the connection's
                    // buffer, the head with it, and a body that fails now
                    // would lose them: be pending once, so the connection
                    // flushes, and fail when polled again.
                    this.flow = Flow::Failed;
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                this.flow = Flow::Failed;
                Poll::Ready(Some(Err(io::Error::other(
                    "the body being sent ended early",
                ))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        false
    }
}

impl std::fmt::Debug for SentControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SentControl")
    }
}

impl std::fmt::Debug for SentWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SentWatch")
    }
}

/// The connection's side of a body being sent, in the handler's hands (it
/// travels in the request's extensions; [`crate::server`] makes the pair per
/// connection). Both senders are `watch`es — one value, nothing queues.
#[derive(Clone)]
pub struct SentControl {
    /// A body of this connection is being sent.
    streaming: watch::Sender<bool>,
    /// A body being sent asked for the connection to end, now.
    cut: watch::Sender<u64>,
    /// An Application's code is answering a request of this connection.
    answering: watch::Sender<bool>,
}

/// What the connection's task watches (see [`crate::server`]).
pub struct SentWatch {
    /// A body of this connection is being sent (the life limit waits).
    pub streaming: watch::Receiver<bool>,
    /// An Application's code is answering a request of this connection (the
    /// life limit waits: the request's own limits bound that time).
    pub answering: watch::Receiver<bool>,
    /// A body being sent asked for the connection to end.
    pub cut: watch::Receiver<u64>,
}

/// The control a handler is given and the watch its connection keeps.
pub fn pair() -> SentPair {
    let (streaming, streaming_rx) = watch::channel(false);
    let (cut, cut_rx) = watch::channel(0_u64);
    let (answering, answering_rx) = watch::channel(false);
    SentPair {
        control: SentControl {
            streaming,
            cut,
            answering,
        },
        watch: SentWatch {
            streaming: streaming_rx,
            cut: cut_rx,
            answering: answering_rx,
        },
    }
}

/// Held while an Application's code answers a request on a connection
/// ([`SentControl::answering`]); its drop says the answer is decided.
pub struct Answering {
    answering: watch::Sender<bool>,
}

impl Drop for Answering {
    fn drop(&mut self) {
        self.answering.send_replace(false);
    }
}

/// The two ends of [`pair`].
pub struct SentPair {
    pub control: SentControl,
    pub watch: SentWatch,
}

impl SentControl {
    /// A body starts being sent on this connection.
    fn sending(&self) {
        self.streaming.send_replace(true);
    }

    /// The body being sent has ended (or its connection has).
    fn done(&self) {
        self.streaming.send_replace(false);
    }

    /// An Application's code begins answering a request of this connection:
    /// until the returned guard is dropped, the connection's life limit does
    /// not run (blackbox/CONTRACT.md, "A request is served up to its
    /// `request-time`": the request's own limits bound that time).
    pub fn answering(&self) -> Answering {
        self.answering.send_replace(true);
        Answering {
            answering: self.answering.clone(),
        }
    }

    /// Ends the connection without a clean end: the client can tell by the
    /// `content-length` it was promised.
    pub fn cut(&self) {
        self.cut.send_modify(|cuts| *cuts = cuts.wrapping_add(1));
    }
}

/// Watches a body being sent: ends the connection when the Application is
/// disabled, or when the client takes no byte for [`NO_BYTE`]. Owned by the
/// [`SentStream`] it watches.
fn watchdog(
    control: SentControl,
    stop: Arc<Stop>,
    mut clock: watch::Receiver<Instant>,
) -> OwnedTask {
    OwnedTask::spawn(async move {
        loop {
            let last = *clock.borrow_and_update();
            let wait = (last + NO_BYTE).saturating_duration_since(Instant::now());
            tokio::select! {
                () = stop.stopped() => {
                    control.cut();
                    return;
                }
                changed = clock.changed() => {
                    // A chunk went out; or the body ended and the sender is
                    // gone, which means nobody needs this watchdog.
                    if changed.is_err() {
                        return;
                    }
                }
                () = tokio::time::sleep(wait) => {
                    // A chunk may have gone out as the sleep ended.
                    if *clock.borrow_and_update() > last {
                        continue;
                    }
                    control.cut();
                    return;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn a_whole_body_is_the_whole_body() {
        let mut body = Sent::Whole(Full::new(Bytes::from_static(b"abc")));
        let collected = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(collected, Bytes::from_static(b"abc"));
        assert!(body.frame().await.is_none());
    }

    #[tokio::test]
    async fn a_streamed_body_sends_its_chunks_and_says_when_it_is_over() {
        let (tx, rx) = mpsc::channel(4);
        let stream = SentStream::unwatched(rx);
        tx.send(BodyMessage::Chunk(Bytes::from_static(b"one")))
            .await
            .unwrap();
        tx.send(BodyMessage::Chunk(Bytes::from_static(b"two")))
            .await
            .unwrap();
        tx.send(BodyMessage::End).await.unwrap();
        drop(tx);

        let mut body = Sent::Stream(stream);
        let one = body.frame().await.unwrap().unwrap().into_data().unwrap();
        let two = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(
            (one, two),
            (Bytes::from_static(b"one"), Bytes::from_static(b"two"))
        );
        assert!(body.frame().await.is_none());
        assert!(body.frame().await.is_none(), "and stays over");
    }

    #[tokio::test]
    async fn a_channel_that_closes_with_no_end_is_a_body_that_ended_early() {
        let (tx, rx) = mpsc::channel(4);
        let mut body = Sent::Stream(SentStream::unwatched(rx));
        tx.send(BodyMessage::Chunk(Bytes::from_static(b"one")))
            .await
            .unwrap();
        // The feeder ended without saying the end.
        drop(tx);
        assert!(body.frame().await.unwrap().unwrap().is_data());
        assert!(body.frame().await.unwrap().is_err(), "not a clean end");
    }

    #[tokio::test]
    async fn a_failed_source_fails_the_body() {
        let (tx, rx) = mpsc::channel(4);
        let mut body = Sent::Stream(SentStream::unwatched(rx));
        tx.send(BodyMessage::Failure(
            "the request's body stalled".to_owned(),
        ))
        .await
        .unwrap();
        let failed = body.frame().await.unwrap();
        assert!(failed.is_err());
    }

    #[tokio::test]
    async fn a_failure_right_behind_a_chunk_is_never_a_clean_end() {
        let (tx, rx) = mpsc::channel(4);
        let mut body = Sent::Stream(SentStream::unwatched(rx));
        tx.send(BodyMessage::Chunk(Bytes::from_static(b"one")))
            .await
            .unwrap();
        tx.send(BodyMessage::Failure("the source failed".to_owned()))
            .await
            .unwrap();
        // The source is gone at once, as a pump that ended is.
        drop(tx);
        assert!(body.frame().await.unwrap().unwrap().is_data());
        assert!(body.frame().await.unwrap().is_err(), "not a clean end");
        assert!(body.frame().await.unwrap().is_err(), "and still failed");
    }

    #[tokio::test]
    async fn a_task_still_running_when_its_wait_ends_is_aborted() {
        // A `JoinHandle` merely dropped detaches its task: the wait keeps
        // the handle so that `Drop` aborts a task that outlived the bound.
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        let task = OwnedTask::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        task.wait(Duration::from_millis(1)).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !ran.load(std::sync::atomic::Ordering::SeqCst),
            "a task still running when its owner's wait ended was aborted, not left detached"
        );
    }
}
